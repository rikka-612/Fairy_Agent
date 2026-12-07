//! Agent mode: the DeepSeek Harness SDK runtime as sidecar processes, spoken to over
//! stdio JSON-RPC (one JSON object per line).
//!
//! - A small pool: each running turn has a runtime process of its own (the runtime has
//!   no cancel call, so stopping a turn kills its process, and that must not take other
//!   tasks with it). One idle process is kept warm (startup ≈2–4 s, ≈260 MB resident).
//! - Each conversation is a dsh session with its own working directory; sessions are
//!   persisted under `DSH_HOME`, so any process can pick one up with `session/resume`.
//! - The runtime runs in its "workspace-write" sandbox and asks (`approval/request`)
//!   only for operations that leave it. Those go to the user through the turn's sink
//!   (`TurnSink::approval`: auto review, then the user), unless `approvals` is "auto".

use crate::config::Config;
use crate::llm::StreamEvent;
use crate::session::Step;
use futures_util::future::{select, Either};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type Subscribers = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>>;

/// Turns running at once (each holds a runtime process).
pub const MAX_RUNNING: usize = 3;

struct Proc {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    subs: Subscribers,
    /// Sessions this process has opened or restored (a fresh process knows none).
    known: HashSet<String>,
}

impl Proc {
    fn alive(&self) -> bool {
        self.child.lock().unwrap().try_wait().ok().flatten().is_none()
    }
    fn kill(&self) {
        let _ = self.child.lock().unwrap().kill();
    }
}

/// Where a turn reports to (the task that owns it).
pub trait TurnSink: Send + Sync {
    /// Progress: `Step`, `StepDone` and `Delta` events.
    fn event(&self, ev: StreamEvent);
    fn is_active(&self) -> bool;
    /// The runtime wants to do something outside its sandbox: ask the user. The
    /// receiver yields the answer, or an error if the task is stopped meanwhile.
    /// `detail`: the full command / arguments, for auto review.
    fn approval(&self, action: String, reason: String, detail: String) -> oneshot::Receiver<bool>;
}

/// What an agent turn produced.
pub struct TurnResult {
    pub answer: String,
    pub steps: Vec<Step>,
    /// Facts the agent marked with `<remember>` (already removed from `answer`).
    pub remembered: Vec<String>,
}

#[derive(Default)]
struct TurnControl {
    cancelled: AtomicBool,
    child: Mutex<Option<Arc<Mutex<Child>>>>,
    stopped: tokio::sync::Notify,
}

impl TurnControl {
    fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            Err("agent 已停止".into())
        } else {
            Ok(())
        }
    }

    fn attach(&self, proc: &Proc) -> Result<(), String> {
        let mut child = self.child.lock().unwrap();
        self.check()?;
        *child = Some(proc.child.clone());
        Ok(())
    }

    fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(child) = self.child.lock().unwrap().take() {
            let _ = child.lock().unwrap().kill();
        }
        self.stopped.notify_one();
    }
}

pub struct Dsh {
    /// Data directory for dsh (`DSH_HOME`): sessions, logs, settings.
    home: PathBuf,
    /// Fallback workspace, also the runtime's process working directory. On Windows it
    /// must be on C: (the runtime cannot load its native modules from another drive).
    fallback_workspace: PathBuf,
    /// Warm processes waiting for a turn (at most one is kept).
    idle: Mutex<Vec<Proc>>,
    /// Turns that have entered the runtime, including queueing and initialization.
    turns: Mutex<HashMap<String, Arc<TurnControl>>>,
    /// Sessions holding one of the `MAX_RUNNING` places (starting or running).
    slots: Mutex<Vec<String>>,
    /// Fairy session id -> Codex CLI thread_id for follow-up `tell_task` resume.
    codex_threads: Mutex<HashMap<String, String>>,
    next_id: AtomicU64,
    warming: AtomicBool,
}

impl Dsh {
    pub fn new(home: PathBuf, fallback_workspace: PathBuf) -> Self {
        Self {
            home,
            fallback_workspace,
            idle: Mutex::default(),
            turns: Mutex::default(),
            slots: Mutex::default(),
            codex_threads: Mutex::default(),
            next_id: AtomicU64::new(1),
            warming: AtomicBool::new(false),
        }
    }

    /// Turns holding a place now (at most `MAX_RUNNING`; more wait for one).
    pub fn running_count(&self) -> usize {
        self.slots.lock().unwrap().len()
    }

    pub fn fallback_workspace(&self) -> &Path {
        &self.fallback_workspace
    }

    /// Stop the turn running in `session` by killing its process (the runtime has no
    /// cancel call); the turn then ends with "agent 已停止". Other turns are untouched.
    pub fn stop(&self, session: &str) {
        if let Some(turn) = self.turns.lock().unwrap().get(session) {
            turn.stop();
            crate::log!("dsh: stopped {session}");
        }
    }

    /// Start a warm process now if none is idle, so the next turn skips the 2–4 s startup.
    pub async fn prewarm(&self, cfg: &Config) {
        {
            let mut idle = self.idle.lock().unwrap();
            idle.retain(Proc::alive);
            if !idle.is_empty() {
                return;
            }
        }
        if self.warming.swap(true, Ordering::SeqCst) {
            return;
        }
        match self.spawn(cfg, None).await {
            Ok(p) => self.idle.lock().unwrap().push(p),
            Err(e) => crate::log!("dsh: prewarm failed: {e}"),
        }
        self.warming.store(false, Ordering::SeqCst);
    }

    async fn take_proc(&self, cfg: &Config, control: &TurnControl) -> Result<Proc, String> {
        let warm = {
            let mut idle = self.idle.lock().unwrap();
            idle.retain(Proc::alive);
            idle.pop()
        };
        match warm {
            Some(p) => {
                if let Err(e) = control.attach(&p) {
                    self.give_back(p);
                    return Err(e);
                }
                Ok(p)
            }
            None => self.spawn(cfg, Some(control)).await,
        }
    }

    /// A process whose turn ended: keep one warm, let the rest go.
    fn give_back(&self, p: Proc) {
        let mut idle = self.idle.lock().unwrap();
        if p.alive() && idle.is_empty() {
            idle.push(p);
        } else {
            p.kill();
        }
    }

    /// Run one agent turn in `session` (created in `workspace` if new), reporting its
    /// progress to `sink`. Returns the final answer, the step summaries and any facts
    /// the agent asked to remember.
    pub async fn run_turn(
        &self,
        cfg: &Config,
        session: &str,
        workspace: &Path,
        text: String,
        images: &[crate::context::screen::Screenshot],
        sink: &dyn TurnSink,
    ) -> Result<TurnResult, String> {
        let control = Arc::new(TurnControl::default());
        {
            let mut turns = self.turns.lock().unwrap();
            if turns.contains_key(session) {
                return Err("agent 还在做上一件事".into());
            }
            turns.insert(session.to_string(), control.clone());
        }
        let result = async {
            if !sink.is_active() {
                return Err("agent 已停止".into());
            }
            let _slot = self.take_slot(session, &control).await?;
            let mut proc = self.take_proc(cfg, &control).await?;
            let result = self.turn(cfg, &mut proc, session, workspace, text, images, sink, &control).await;
            proc.subs.lock().unwrap().remove(session);
            // Detach before pooling so a late stop can't kill the next turn's process.
            control.child.lock().unwrap().take();
            let result = control.check().and(result);
            if result.is_err() {
                proc.kill();
            } else {
                self.give_back(proc);
            }
            result
        }.await;
        self.turns.lock().unwrap().remove(session);
        result
    }

    /// Run one agent turn through the local Codex CLI (`codex exec --json`), with
    /// automatic proxy detection, TLS CA cleanup, live step streaming, and session resume.
    pub async fn run_codex_turn(
        &self,
        cfg: &Config,
        session: &str,
        workspace: &Path,
        text: String,
        images: &[crate::context::screen::Screenshot],
        sink: &dyn TurnSink,
    ) -> Result<TurnResult, String> {
        let control = Arc::new(TurnControl::default());
        {
            let mut turns = self.turns.lock().unwrap();
            if turns.contains_key(session) {
                return Err("agent 还在做上一件事".into());
            }
            turns.insert(session.to_string(), control.clone());
        }
        let result = async {
            if !sink.is_active() {
                return Err("agent 已停止".into());
            }
            let _slot = self.take_slot(session, &control).await?;
            self.codex_turn(cfg, session, workspace, text, images, sink, &control).await
        }.await;
        self.turns.lock().unwrap().remove(session);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn codex_turn(
        &self,
        cfg: &Config,
        session: &str,
        workspace: &Path,
        text: String,
        images: &[crate::context::screen::Screenshot],
        sink: &dyn TurnSink,
        control: &TurnControl,
    ) -> Result<TurnResult, String> {
        let bin = find_codex_bin().ok_or_else(|| "本机未找到 codex CLI，请先安装并登录 Codex CLI。".to_string())?;
        let ws = if workspace.is_dir() { workspace } else { self.fallback_workspace.as_path() };
        let _ = std::fs::create_dir_all(ws);
        let ws_str = ws.to_string_lossy().into_owned();

        // Save any attached screenshots to temporary files for `codex exec -i`.
        let mut temp_images: Vec<PathBuf> = Vec::new();
        for (idx, img) in images.iter().enumerate() {
            let path = std::env::temp_dir().join(format!(
                "fairy-codex-{}-{}-{idx}.jpg",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
            ));
            if std::fs::write(&path, img.jpeg.as_slice()).is_ok() {
                temp_images.push(path);
            }
        }

        let existing_thread = self.codex_threads.lock().unwrap().get(session).cloned();
        let mut args: Vec<String> = Vec::new();
        if let Some(tid) = existing_thread.as_deref() {
            // `exec resume` takes no -s: pass the sandbox as config, like the network grant.
            args.extend(["exec", "resume", tid, "--json", "--skip-git-repo-check",
                "-c", "sandbox_mode=\"workspace-write\"", "-c", CODEX_SANDBOX_NETWORK].into_iter().map(String::from));
            for img_path in &temp_images {
                args.push("-i".into());
                args.push(img_path.to_string_lossy().into_owned());
            }
            args.push("-".into());
        } else {
            args.extend([
                "exec", "--json", "--skip-git-repo-check",
                "-s", "workspace-write",
                "-c", CODEX_SANDBOX_NETWORK,
                "-C", &ws_str,
            ].into_iter().map(String::from));
            for img_path in &temp_images {
                args.push("-i".into());
                args.push(img_path.to_string_lossy().into_owned());
            }
            args.push("-".into());
        }

        let mut cmd = {
            #[cfg(windows)]
            {
                let bin_str = bin.to_string_lossy().into_owned();
                let lower = bin_str.to_ascii_lowercase();
                if lower.ends_with(".cmd") || lower.ends_with(".bat") {
                    let mut c = Command::new("cmd.exe");
                    c.args(["/d", "/c", &bin_str]);
                    c
                } else {
                    Command::new(&bin)
                }
            }
            #[cfg(not(windows))]
            {
                Command::new(&bin)
            }
        };
        cmd.args(&args)
            .current_dir(ws)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Prevent custom CA bundle env vars from causing UnknownIssuer TLS errors on Codex WebSocket.
            .env_remove("SSL_CERT_FILE")
            .env_remove("CURL_CA_BUNDLE")
            .env_remove("REQUESTS_CA_BUNDLE")
            .env_remove("AWS_CA_BUNDLE")
            .env_remove("NODE_EXTRA_CA_CERTS");

        if let Some(proxy) = resolve_codex_proxy(cfg) {
            crate::log!("dsh/codex: using proxy {proxy}");
            cmd.env("HTTP_PROXY", &proxy)
                .env("HTTPS_PROXY", &proxy)
                .env("http_proxy", &proxy)
                .env("https_proxy", &proxy);
            // Commands in the sandbox now reach the network with these variables; local
            // servers they start or test must not be sent through the proxy.
            let no_proxy = with_local_no_proxy(&std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).unwrap_or_default());
            cmd.env("NO_PROXY", &no_proxy).env("no_proxy", &no_proxy);
        }
        #[cfg(not(windows))]
        {
            let cur_path = std::env::var("PATH").unwrap_or_default();
            let home = std::env::var("HOME").unwrap_or_default();
            let extra = format!("{home}/.local/bin:{home}/.npm-global/bin:/opt/homebrew/bin:/usr/local/bin:{cur_path}");
            cmd.env("PATH", extra);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }

        let started = std::time::Instant::now();
        crate::log!(
            "dsh/codex: starting turn in {} (resume={})",
            ws.display(),
            existing_thread.is_some()
        );
        let mut child = cmd.spawn().map_err(|e| format!("启动 codex 失败：{e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
            let _ = stdin.flush();
        }
        let stdout = child.stdout.take().ok_or("codex stdout 不可用")?;
        let stderr = child.stderr.take();
        let child_arc = Arc::new(Mutex::new(child));
        {
            let mut slot = control.child.lock().unwrap();
            if let Err(e) = control.check() {
                let _ = child_arc.lock().unwrap().kill();
                for p in &temp_images { let _ = std::fs::remove_file(p); }
                return Err(e);
            }
            *slot = Some(child_arc.clone());
        }

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        if let Some(err_stream) = stderr {
            let buf = stderr_buf.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err_stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let mut g = buf.lock().unwrap();
                    if g.len() < 4000 {
                        g.push_str(&line);
                    }
                    line.clear();
                }
            });
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let mut steps: Vec<Step> = Vec::new();
        let mut answer = String::new();
        let mut last_error: Option<String> = None;
        let mut turn_failed = false;
        let mut item_starts: HashMap<String, std::time::Instant> = HashMap::new();

        loop {
            let next = select(
                Box::pin(rx.recv()),
                Box::pin(control.stopped.notified()),
            ).await;
            let line = match next {
                Either::Left((Some(l), _)) => l,
                Either::Left((None, _)) => break,
                Either::Right((_, _)) => {
                    let _ = child_arc.lock().unwrap().kill();
                    for p in &temp_images { let _ = std::fs::remove_file(p); }
                    return Err("agent 已停止".into());
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else { continue };
            match v["type"].as_str().unwrap_or_default() {
                "thread.started" => {
                    if let Some(tid) = v["thread_id"].as_str().filter(|s| !s.is_empty()) {
                        self.codex_threads.lock().unwrap().insert(session.to_string(), tid.to_string());
                    }
                }
                "item.started" => {
                    let item = &v["item"];
                    let id = item["id"].as_str().unwrap_or_default().to_string();
                    let kind = item["type"].as_str().unwrap_or_default();
                    if kind == "command_execution" {
                        let cmd_text = item["command"].as_str().unwrap_or_default();
                        let short = cmd_text.lines().next().unwrap_or(cmd_text).chars().take(72).collect::<String>();
                        let step = Step {
                            id: id.clone(),
                            kind: "tool".into(),
                            text: format!("运行 {short}"),
                            ok: None,
                            at_ms: started.elapsed().as_millis() as u64,
                            dur_ms: None,
                        };
                        item_starts.insert(id, std::time::Instant::now());
                        sink.event(StreamEvent::Step { step: step.clone() });
                        steps.push(step);
                    }
                }
                "item.completed" => {
                    let item = &v["item"];
                    let id = item["id"].as_str().unwrap_or_default().to_string();
                    match item["type"].as_str().unwrap_or_default() {
                        "command_execution" => {
                            let ok = item["exit_code"].as_i64().unwrap_or(0) == 0;
                            let dur_ms = item_starts.remove(&id).map(|t| t.elapsed().as_millis() as u64).unwrap_or(0);
                            if let Some(s) = steps.iter_mut().find(|s| s.id == id) {
                                s.ok = Some(ok);
                                s.dur_ms = Some(dur_ms);
                            }
                            sink.event(StreamEvent::StepDone { id, ok, dur_ms });
                        }
                        "file_change" => {
                            let files = item["changes"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|c| c["path"].as_str().map(|p| short_path(p, ws)))
                                        .take(3)
                                        .collect::<Vec<_>>()
                                        .join("、")
                                })
                                .unwrap_or_default();
                            if !files.is_empty() {
                                let step = Step {
                                    id: if id.is_empty() { format!("edit-{}", steps.len()) } else { id },
                                    kind: "tool".into(),
                                    text: format!("修改 {files}"),
                                    ok: Some(true),
                                    at_ms: started.elapsed().as_millis() as u64,
                                    dur_ms: Some(0),
                                };
                                sink.event(StreamEvent::Step { step: step.clone() });
                                steps.push(step);
                            }
                        }
                        "agent_message" => {
                            if let Some(msg) = item["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                if !answer.is_empty() {
                                    answer.push_str("\n\n");
                                    sink.event(StreamEvent::Delta { text: "\n\n".into() });
                                }
                                answer.push_str(msg);
                                sink.event(StreamEvent::Delta { text: msg.to_string() });
                            }
                        }
                        _ => {}
                    }
                }
                "error" => {
                    if let Some(m) = v["message"].as_str().filter(|s| !s.is_empty()) {
                        last_error = Some(m.to_string());
                    }
                }
                "turn.failed" => {
                    turn_failed = true;
                    if let Some(m) = v["error"]["message"].as_str().filter(|s| !s.is_empty()) {
                        last_error = Some(m.to_string());
                    }
                }
                _ => {}
            }
        }

        let status = child_arc.lock().unwrap().wait().ok();
        control.child.lock().unwrap().take();
        for p in &temp_images {
            let _ = std::fs::remove_file(p);
        }
        control.check()?;

        let success = status.is_some_and(|s| s.success());
        if turn_failed || !success {
            let err_tail = stderr_buf.lock().unwrap().trim().to_string();
            let reason = last_error
                .or_else(|| (!err_tail.is_empty()).then(|| err_tail.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")))
                .unwrap_or_else(|| "Codex 执行失败".into());
            // The turn failed, but what it already said is still worth showing.
            let partial: String = answer.trim().chars().take(2000).collect();
            return Err(if partial.is_empty() {
                format!("Codex 失败：{reason}")
            } else {
                format!("Codex 失败：{reason}\n\n失败前已输出：\n{partial}")
            });
        }

        crate::log!(
            "dsh/codex: turn done in {:?}, {} steps, answer {} chars",
            started.elapsed(),
            steps.len(),
            answer.chars().count()
        );
        Ok(TurnResult { answer, steps, remembered: Vec::new() })
    }

    async fn take_slot(&self, session: &str, control: &TurnControl) -> Result<Slot<'_>, String> {
        loop {
            control.check()?;
            {
                let mut slots = self.slots.lock().unwrap();
                if slots.len() < MAX_RUNNING {
                    slots.push(session.to_string());
                    return Ok(Slot(&self.slots, session.to_string()));
                }
            }
            let _ = select(
                Box::pin(control.stopped.notified()),
                Box::pin(tokio::time::sleep(std::time::Duration::from_millis(500))),
            ).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn turn(
        &self,
        cfg: &Config,
        p: &mut Proc,
        session: &str,
        workspace: &Path,
        text: String,
        images: &[crate::context::screen::Screenshot],
        sink: &dyn TurnSink,
        control: &TurnControl,
    ) -> Result<TurnResult, String> {
        let mut events = {
            if !p.known.contains(session) {
                // Restore a session from an earlier process; a new one just fails here.
                let restored = self.call(p, "session/resume", json!({"sessionId": session})).await.is_ok();
                if !restored {
                    let dir = workspace.to_string_lossy();
                    self.call(p, "session/working-directory/set", json!({"sessionId": session, "path": dir})).await?;
                }
                crate::log!("dsh: session {session} {} in {}", if restored { "resumed" } else { "opened" }, workspace.display());
                p.known.insert(session.to_string());
            }
            let (tx, rx) = mpsc::unbounded_channel();
            p.subs.lock().unwrap().insert(session.to_string(), tx);
            let blocks = prompt_blocks(text, images);
            control.check()?;
            self.call(p, "session/prompt", json!({"sessionId": session, "contentBlocks": blocks})).await?;
            rx
        };

        let started = std::time::Instant::now();
        let mut steps: Vec<Step> = Vec::new();
        let ms = |t: std::time::Instant| t.elapsed().as_millis() as u64;
        let mut answer = String::new();
        let mut remembered: Vec<String> = Vec::new();
        let mut running = false;
        // Tool calls seen so far (call id → summary), to describe approval requests.
        let mut calls: HashMap<String, String> = HashMap::new();
        while let Some(msg) = events.recv().await {
            control.check()?;
            if msg["method"] == "_exit" {
                return Err("agent 已停止".into());
            }
            if msg["method"] == "_approval" {
                let params = &msg["params"];
                let tool = params["toolName"].as_str().unwrap_or("tool");
                let action = params["callId"]
                    .as_str()
                    .and_then(|id| calls.get(id).cloned())
                    .unwrap_or_else(|| describe_tool(tool, &params["arguments"], workspace));
                let reason = params["reason"].as_str().filter(|r| !r.trim().is_empty()).unwrap_or("超出了工作区的权限").to_string();
                let detail: String = match &params["arguments"] {
                    Value::String(s) => s.clone(),
                    v => v.to_string(),
                }
                .chars()
                .take(4000)
                .collect();
                let outcome = if cfg.approvals == "auto" {
                    "allowed-once"
                } else {
                    crate::log!("dsh: approval needed: {action} ({reason})");
                    let answer = match select(
                        Box::pin(control.stopped.notified()),
                        sink.approval(action, reason, detail),
                    ).await {
                        Either::Left(_) => return Err("agent 已停止".into()),
                        Either::Right((answer, _)) => answer,
                    };
                    match answer {
                        Ok(true) => "allowed-once",
                        Ok(false) => "rejected",
                        Err(_) => "cancelled",
                    }
                };
                crate::log!("dsh: approval {tool} -> {outcome}");
                let reply = json!({"jsonrpc": "2.0", "id": msg["id"], "result": {"outcome": outcome}});
                let _ = write_line(&p.stdin, &reply);
                continue;
            }
            if msg["method"] == "session.status" {
                match msg["params"]["status"].as_str() {
                    Some("running") => running = true,
                    Some("idle") if running => break,
                    _ => {}
                }
                continue;
            }
            let ev = &msg["params"]["event"];
            let data = &ev["data"];
            match ev["type"].as_str().unwrap_or_default() {
                "tool/call" => {
                    let step = Step {
                        id: data["callId"].as_str().unwrap_or_default().to_string(),
                        kind: "tool".into(),
                        text: describe_tool(data["name"].as_str().unwrap_or("tool"), &data["arguments"], workspace),
                        ok: None,
                        at_ms: ms(started),
                        dur_ms: None,
                    };
                    calls.insert(step.id.clone(), step.text.clone());
                    sink.event(StreamEvent::Step { step: step.clone() });
                    steps.push(step);
                }
                "tool/result" => {
                    let id = data["message"]["toolCallId"].as_str().unwrap_or_default();
                    let text = data["message"]["content"][0]["text"].as_str().unwrap_or_default();
                    let ok = !text.trim_start().starts_with("Error");
                    if let Some(step) = steps.iter_mut().find(|s| s.id == id) {
                        let dur = ms(started).saturating_sub(step.at_ms);
                        step.ok = Some(ok);
                        step.dur_ms = Some(dur);
                        sink.event(StreamEvent::StepDone { id: id.to_string(), ok, dur_ms: dur });
                    }
                }
                "assistant/message" => {
                    let content = data["message"]["content"].as_array().cloned().unwrap_or_default();
                    let text: String = content
                        .iter()
                        .filter(|c| c["type"] == "text")
                        .filter_map(|c| c["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("");
                    let calls_tools = content.iter().any(|c| c["type"] == "tool-call");
                    let (text, facts) = crate::memory::take_remember_tags(&text);
                    remembered.extend(facts);
                    if text.trim().is_empty() {
                        continue;
                    }
                    if calls_tools {
                        // Narration between steps ("I'll read the file.").
                        let step = Step {
                            id: format!("note-{}", steps.len()),
                            kind: "note".into(),
                            text: text.trim().to_string(),
                            ok: None,
                            at_ms: started.elapsed().as_millis() as u64,
                            dur_ms: None,
                        };
                        sink.event(StreamEvent::Step { step: step.clone() });
                        steps.push(step);
                    } else {
                        if !answer.is_empty() {
                            answer.push_str("\n\n");
                            sink.event(StreamEvent::Delta { text: "\n\n".into() });
                        }
                        answer.push_str(&text);
                        sink.event(StreamEvent::Delta { text });
                    }
                }
                "turn/end" => {
                    let reason = &data["reason"];
                    if reason["kind"] == "completed" {
                        break;
                    }
                    let message = reason["error"]["message"].as_str().unwrap_or("agent 出错").to_string();
                    return Err(message);
                }
                _ => {}
            }
        }
        crate::log!("dsh: turn done in {:?}, {} steps, answer {} chars", started.elapsed(), steps.len(), answer.chars().count());
        Ok(TurnResult { answer, steps, remembered })
    }

    async fn spawn(&self, cfg: &Config, control: Option<&TurnControl>) -> Result<Proc, String> {
        let runtime = cfg.dsh_runtime.trim();
        if runtime.is_empty() {
            return Err("没有配置 agent 运行时：请在 config.json 里填写 dsh_runtime".into());
        }
        let route = cfg.route_for_slot("agent");
        if route.api_key.trim().is_empty() {
            return Err("没有配置 API Key：请在 config.json 里填写 api_key".into());
        }
        let _ = std::fs::create_dir_all(&self.home);
        let _ = std::fs::create_dir_all(&self.fallback_workspace);
        let started = std::time::Instant::now();
        let mut cmd = Command::new(runtime);
        let provider = if route.provider.trim().is_empty() { "deepseek-official" } else { route.provider.trim() };
        let base_url = route.base_url.trim().trim_end_matches('/');
        cmd.args(["--profile", "sdk"])
            .current_dir(&self.fallback_workspace)
            .env("DSH_HOME", &self.home)
            .env("DEEPSEEK_API_KEY", &route.api_key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !base_url.is_empty() && !base_url.starts_with("https://api.deepseek.com") {
            cmd.env("DEEPSEEK_BASE_URL", base_url);
        } else {
            cmd.env_remove("DEEPSEEK_BASE_URL");
        }
        if !route.use_proxy {
            if let Ok(url) = reqwest::Url::parse(base_url) {
                if let Some(host) = url.host_str() {
                    // Bypass the proxy for the model host while preserving it for agent tools.
                    let mut no_proxy = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).unwrap_or_default();
                    if !no_proxy.is_empty() {
                        no_proxy.push(',');
                    }
                    no_proxy.push_str(host);
                    cmd.env("NO_PROXY", &no_proxy).env("no_proxy", &no_proxy);
                }
            }
        }
        match provider {
            "openai" => {
                cmd.env("OPENAI_API_KEY", &route.api_key);
                if !base_url.is_empty() {
                    cmd.env("OPENAI_BASE_URL", base_url);
                }
            }
            "google" => {
                cmd.env("GEMINI_API_KEY", &route.api_key)
                    .env("GOOGLE_API_KEY", &route.api_key);
            }
            "openrouter" => {
                cmd.env("OPENROUTER_API_KEY", &route.api_key);
            }
            "groq" => {
                cmd.env("GROQ_API_KEY", &route.api_key);
            }
            "xai" => {
                cmd.env("XAI_API_KEY", &route.api_key);
            }
            "mistral" => {
                cmd.env("MISTRAL_API_KEY", &route.api_key);
            }
            _ => {}
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| format!("启动 agent 运行时失败（{runtime}）：{e}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().expect("stdin")));
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let pending: Pending = Arc::default();
        let subs: Subscribers = Arc::default();

        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                crate::log!("dsh stderr: {}", line.chars().take(300).collect::<String>());
            }
        });
        {
            let (pending, subs, stdin) = (pending.clone(), subs.clone(), stdin.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                    route_message(msg, &pending, &subs, &stdin);
                }
                crate::log!("dsh: runtime exited");
                pending.lock().unwrap().clear();
                for (_, tx) in subs.lock().unwrap().drain() {
                    let _ = tx.send(json!({"method": "_exit"}));
                }
            });
        }

        let mut p = Proc { child: Arc::new(Mutex::new(child)), stdin, pending, subs, known: HashSet::new() };
        if let Some(control) = control {
            if let Err(e) = control.attach(&p) {
                p.kill();
                return Err(e);
            }
        }
        let init = json!({
            "cwd": self.fallback_workspace.to_string_lossy(),
            "provider": provider,
            "model": cfg.agent_model,
            "approvalRequests": true,
        });
        if let Err(e) = self.call(&mut p, "initialize", init).await {
            let fallback_ok = if provider != "deepseek-official" {
                crate::log!("dsh: provider {provider} init failed ({e}), falling back to deepseek-official with custom base_url");
                let fb = json!({
                    "cwd": self.fallback_workspace.to_string_lossy(),
                    "provider": "deepseek-official",
                    "model": cfg.agent_model,
                    "approvalRequests": true,
                });
                self.call(&mut p, "initialize", fb).await.is_ok()
            } else {
                false
            };
            if !fallback_ok {
                p.kill();
                if let Some(control) = control {
                    control.check()?;
                }
                return Err(format!("agent 运行时初始化失败：{e}"));
            }
        }
        crate::log!("dsh: runtime ready in {:?}", started.elapsed());
        Ok(p)
    }

    async fn call(&self, p: &mut Proc, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        p.pending.lock().unwrap().insert(id, tx);
        write_line(&p.stdin, &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        match tokio::time::timeout(std::time::Duration::from_secs(60), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("agent 运行时已退出".into()),
            Err(_) => {
                p.pending.lock().unwrap().remove(&id);
                Err(format!("{method} 超时"))
            }
        }
    }
}

fn prompt_blocks(text: String, images: &[crate::context::screen::Screenshot]) -> Vec<Value> {
    let mut blocks = vec![json!({"type": "text", "text": text})];
    blocks.extend(images.iter().map(|image| {
        json!({"type": "image", "data": image.base64(), "mimeType": "image/jpeg"})
    }));
    blocks
}

/// A place among the MAX_RUNNING, given back when dropped.
struct Slot<'a>(&'a Mutex<Vec<String>>, String);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut v = self.0.lock().unwrap();
        if let Some(i) = v.iter().position(|x| *x == self.1) {
            v.remove(i);
        }
    }
}

fn write_line(stdin: &Mutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let mut w = stdin.lock().unwrap();
    writeln!(w, "{msg}").and_then(|_| w.flush()).map_err(|e| format!("写入 agent 运行时失败：{e}"))
}

/// Dispatch one message from the runtime: a response, a request to us, or a notification.
fn route_message(msg: Value, pending: &Pending, subs: &Subscribers, stdin: &Mutex<ChildStdin>) {
    let id = msg.get("id").cloned();
    match (msg["method"].as_str(), id) {
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return };
            if let Some(tx) = pending.lock().unwrap().remove(&id) {
                let result = match msg.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("error").to_string()),
                    None => Ok(msg["result"].clone()),
                };
                let _ = tx.send(result);
            }
        }
        (Some(method), Some(id)) => {
            if method == "approval/request" {
                // The turn of that session decides (it may ask the user).
                let session = msg["params"]["sessionId"].as_str().unwrap_or_default().to_string();
                let forwarded = json!({"method": "_approval", "id": id, "params": msg["params"]});
                if subs.lock().unwrap().get(&session).is_some_and(|tx| tx.send(forwarded).is_ok()) {
                    return;
                }
                crate::log!("dsh: approval with no turn to ask, rejected: {}", msg["params"]["toolName"]);
                let _ = write_line(stdin, &json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": "rejected"}}));
                return;
            }
            let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("unsupported: {method}")}});
            let _ = write_line(stdin, &reply);
        }
        (Some(_), None) => {
            let session = msg["params"]["sessionId"].as_str().unwrap_or_default().to_string();
            let mut subs = subs.lock().unwrap();
            if let Some(tx) = subs.get(&session) {
                if tx.send(msg).is_err() {
                    subs.remove(&session);
                }
            }
        }
        (None, None) => {}
    }
}

/// One-line, human-readable summary of a tool call ("读取 src/main.rs").
fn describe_tool(name: &str, arguments: &Value, workspace: &Path) -> String {
    let args: Value = match arguments {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    let pick = |keys: &[&str]| keys.iter().find_map(|k| args[*k].as_str().map(str::to_string));
    let detail = pick(&["description", "command", "file_path", "path", "pattern", "query", "url", "name"]).unwrap_or_default();
    let label = match name {
        "read" => "读取",
        "write" => "写入",
        "edit" | "multi_edit" => "编辑",
        "glob" => "查找文件",
        "grep" => "搜索",
        "bash" | "pwsh" | "shell" => "运行",
        "web_search" | "websearch" => "搜索网页",
        "web_fetch" | "webfetch" | "fetch" => "打开网页",
        other => other,
    };
    let detail = short_path(detail.lines().next().unwrap_or_default(), workspace);
    let detail: String = detail.chars().take(80).collect();
    if detail.is_empty() { label.to_string() } else { format!("{label} {detail}") }
}

/// Paths read better short: relative to the workspace, else the last three components.
fn short_path(text: &str, workspace: &Path) -> String {
    let p = Path::new(text);
    if !p.is_absolute() {
        return text.to_string();
    }
    if let Ok(rel) = p.strip_prefix(workspace) {
        let rel = rel.to_string_lossy();
        return if rel.is_empty() { ".".into() } else { rel.into_owned() };
    }
    let parts: Vec<_> = p.components().collect();
    if parts.len() <= 4 {
        return text.to_string();
    }
    let tail: PathBuf = parts[parts.len() - 3..].iter().collect();
    format!("…/{}", tail.to_string_lossy())
}

/// Locate the local `codex` CLI binary across PATH and common install directories.
pub fn find_codex_bin() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["codex.cmd", "codex.exe", "codex"]
    } else {
        &["codex"]
    };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(appdata) = std::env::var("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("pnpm"));
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            let h = PathBuf::from(home);
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join(".cargo").join("bin"));
        }
        for dir in dirs {
            for name in names {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let mut dirs: Vec<PathBuf> = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            dirs.insert(0, h.join(".local").join("bin"));
            dirs.insert(1, h.join(".npm-global").join("bin"));
        }
        for dir in dirs {
            let p = dir.join("codex");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Commands Codex runs in its workspace-write sandbox may use the network (installing
/// packages, fetching docs); file access stays limited to the workspace.
const CODEX_SANDBOX_NETWORK: &str = "sandbox_workspace_write.network_access=true";

/// `existing` NO_PROXY plus the local addresses, each once.
fn with_local_no_proxy(existing: &str) -> String {
    let mut hosts: Vec<String> = existing.split(',').map(str::trim).filter(|h| !h.is_empty()).map(String::from).collect();
    for local in ["localhost", "127.0.0.1", "::1"] {
        if !hosts.iter().any(|h| h.eq_ignore_ascii_case(local)) {
            hosts.push(local.into());
        }
    }
    hosts.join(",")
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chosen = if trimmed.contains('=') {
        trimmed
            .split(';')
            .find_map(|part| part.trim().strip_prefix("https=").or_else(|| part.trim().strip_prefix("http=")))
            .unwrap_or(trimmed)
            .trim()
    } else {
        trimmed
    };
    if chosen.is_empty() {
        return None;
    }
    if chosen.contains("://") {
        Some(chosen.to_string())
    } else {
        Some(format!("http://{chosen}"))
    }
}

/// Resolve the proxy URL for Codex CLI: explicit config -> env vars -> OS system proxy.
pub fn resolve_codex_proxy(cfg: &Config) -> Option<String> {
    if let Some(p) = normalize_proxy_url(&cfg.codex_proxy) {
        return Some(p);
    }
    for var in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy", "ALL_PROXY"] {
        if let Ok(val) = std::env::var(var) {
            if let Some(p) = normalize_proxy_url(&val) {
                return Some(p);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(out) = Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"])
            .creation_flags(0x08000000)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let enabled = text.lines().any(|l| l.contains("ProxyEnable") && (l.contains("0x1") || l.trim_end().ends_with(" 1")));
            if enabled {
                if let Some(server) = text.lines().find_map(|l| {
                    if !l.contains("ProxyServer") {
                        return None;
                    }
                    l.split("REG_SZ").nth(1).map(str::trim)
                }) {
                    if let Some(p) = normalize_proxy_url(server) {
                        return Some(p);
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("/usr/sbin/scutil").arg("--proxy").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let get = |key: &str| -> Option<String> {
                text.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    (k.trim() == key).then(|| v.trim().to_string())
                })
            };
            if get("HTTPSEnable").as_deref() == Some("1") {
                if let (Some(host), Some(port)) = (get("HTTPSProxy"), get("HTTPSPort")) {
                    if !host.is_empty() && !port.is_empty() {
                        return Some(format!("http://{host}:{port}"));
                    }
                }
            }
            if get("HTTPEnable").as_deref() == Some("1") {
                if let (Some(host), Some(port)) = (get("HTTPProxy"), get("HTTPPort")) {
                    if !host.is_empty() && !port.is_empty() {
                        return Some(format!("http://{host}:{port}"));
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn local_addresses_bypass_the_proxy_once() {
        assert_eq!(with_local_no_proxy(""), "localhost,127.0.0.1,::1");
        assert_eq!(with_local_no_proxy("corp.internal, LOCALHOST"), "corp.internal,LOCALHOST,127.0.0.1,::1");
    }

    #[test]
    fn agent_prompt_preserves_all_image_blocks_in_order() {
        let image = |byte| crate::context::screen::Screenshot {
            jpeg: Arc::new(vec![byte]), thumb_url: String::new(),
        };
        let prompt = prompt_blocks("Compare".into(), &[image(1), image(2), image(3)]);
        assert_eq!(prompt[0]["text"], "Compare");
        assert_eq!(prompt[1]["data"], "AQ==");
        assert_eq!(prompt[2]["data"], "Ag==");
        assert_eq!(prompt[3]["data"], "Aw==");
    }

    #[test]
    fn stop_is_remembered_before_a_child_is_attached() {
        let d = Dsh::new(std::env::temp_dir(), std::env::temp_dir());
        let control = Arc::new(TurnControl::default());
        d.turns.lock().unwrap().insert("starting".into(), control.clone());
        d.stop("starting");
        assert_eq!(control.check(), Err("agent 已停止".into()));
    }

    #[test]
    fn a_fourth_turn_waits_for_a_place_and_can_be_stopped_while_it_waits() {
        tauri::async_runtime::block_on(async {
            let d = Arc::new(Dsh::new(std::env::temp_dir().join("dsh-queue-test"), std::env::temp_dir()));
            let control = TurnControl::default();
            let a = d.take_slot("a", &control).await.unwrap();
            let _b = d.take_slot("b", &control).await.unwrap();
            let _c = d.take_slot("c", &control).await.unwrap();
            let fourth = TurnControl::default();
            assert!(tokio::time::timeout(
                std::time::Duration::from_millis(20), d.take_slot("d", &fourth)
            ).await.is_err());
            fourth.stop();
            assert_eq!(d.take_slot("d", &fourth).await.err().as_deref(), Some("agent 已停止"));
            drop(a);
            let _e = d.take_slot("e", &control).await.unwrap();
            assert_eq!(d.running_count(), 3);
        });
    }
}
