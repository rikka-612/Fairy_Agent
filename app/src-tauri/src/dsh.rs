//! Agent mode: the DeepSeek Harness SDK runtime as a long-lived sidecar process,
//! spoken to over stdio JSON-RPC (one JSON object per line).
//!
//! - Started on first use and kept warm (startup ≈2–4 s, ≈260 MB resident).
//! - One runtime serves every agent conversation; each conversation is a dsh session
//!   with its own working directory.
//! - Approvals are answered automatically (`allowed-once`): the user opted for a fully
//!   automatic agent. The runtime asks only because we opt in to `approvalRequests`,
//!   which keeps a hook for confirmation UI later.
//! - Stopping a turn kills the process; sessions are persisted under `DSH_HOME`, so the
//!   next prompt restores the session with `session/resume`.

use crate::config::Config;
use crate::llm::StreamEvent;
use crate::session::Step;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::ipc::Channel;
use tokio::sync::{mpsc, oneshot};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type Subscribers = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>>;

struct Proc {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    subs: Subscribers,
    /// Sessions this process has opened or restored (a fresh process knows none).
    known: HashSet<String>,
}

/// What an agent turn produced.
pub struct TurnResult {
    pub answer: String,
    pub steps: Vec<Step>,
    /// Facts the agent marked with `<remember>` (already removed from `answer`).
    pub remembered: Vec<String>,
}

pub struct Dsh {
    /// Data directory for dsh (`DSH_HOME`): sessions, logs, settings.
    home: PathBuf,
    /// Fallback workspace, also the runtime's process working directory. On Windows it
    /// must be on C: (the runtime cannot load its native modules from another drive).
    fallback_workspace: PathBuf,
    proc: tokio::sync::Mutex<Option<Proc>>,
    next_id: AtomicU64,
    /// A turn is in progress (stop only kills the runtime then; an idle one stays warm).
    busy: AtomicBool,
}

impl Dsh {
    pub fn new(home: PathBuf, fallback_workspace: PathBuf) -> Self {
        Self { home, fallback_workspace, proc: tokio::sync::Mutex::new(None), next_id: AtomicU64::new(1), busy: AtomicBool::new(false) }
    }

    /// A turn is running (the panel docks instead of hiding then).
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn fallback_workspace(&self) -> &Path {
        &self.fallback_workspace
    }

    /// Stop a running turn. The runtime has no cancel call, so this kills the process
    /// and starts a fresh one right away (sessions are persisted and resume on the next
    /// prompt), so the next message does not wait for a cold start.
    pub async fn stop(&self, cfg: &Config) {
        if !self.busy.load(Ordering::SeqCst) {
            return;
        }
        if let Some(mut p) = self.proc.lock().await.take() {
            let _ = p.child.kill();
            crate::log!("dsh: stopped");
        }
        self.prewarm(cfg).await;
    }

    /// Start the runtime now if it is not running (e.g. the panel reopened on an agent
    /// conversation), so the next prompt skips the 2–4 s startup.
    pub async fn prewarm(&self, cfg: &Config) {
        let mut guard = self.proc.lock().await;
        if guard.as_mut().is_none_or(|p| p.child.try_wait().ok().flatten().is_some()) {
            match self.spawn(cfg).await {
                Ok(p) => *guard = Some(p),
                Err(e) => crate::log!("dsh: prewarm failed: {e}"),
            }
        }
    }

    /// Run one agent turn in `session` (created in `workspace` if new) and forward its
    /// progress to `channel`. Returns the final answer, the step summaries and any facts
    /// the agent asked to remember.
    pub async fn run_turn(
        &self,
        cfg: &Config,
        session: &str,
        workspace: &Path,
        text: String,
        image: Option<&crate::context::screen::Screenshot>,
        channel: &Channel<StreamEvent>,
    ) -> Result<TurnResult, String> {
        self.busy.store(true, Ordering::SeqCst);
        let result = self.turn(cfg, session, workspace, text, image, channel).await;
        self.busy.store(false, Ordering::SeqCst);
        result
    }

    async fn turn(
        &self,
        cfg: &Config,
        session: &str,
        workspace: &Path,
        text: String,
        image: Option<&crate::context::screen::Screenshot>,
        channel: &Channel<StreamEvent>,
    ) -> Result<TurnResult, String> {
        let mut events = {
            let mut guard = self.proc.lock().await;
            if guard.as_mut().is_none_or(|p| p.child.try_wait().ok().flatten().is_some()) {
                *guard = Some(self.spawn(cfg).await?);
            }
            let p = guard.as_mut().expect("runtime");
            if !p.known.contains(session) {
                // Restore a session from an earlier runtime; a new one just fails here.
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
            let mut blocks = vec![json!({"type": "text", "text": text})];
            if let Some(img) = image {
                blocks.push(json!({"type": "image", "data": img.base64(), "mimeType": "image/jpeg"}));
            }
            self.call(p, "session/prompt", json!({"sessionId": session, "contentBlocks": blocks})).await?;
            rx
        };

        let started = std::time::Instant::now();
        let mut steps: Vec<Step> = Vec::new();
        let ms = |t: std::time::Instant| t.elapsed().as_millis() as u64;
        let mut answer = String::new();
        let mut remembered: Vec<String> = Vec::new();
        let mut running = false;
        while let Some(msg) = events.recv().await {
            if msg["method"] == "_exit" {
                return Err("agent 已停止".into());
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
                    let _ = channel.send(StreamEvent::Step { step: step.clone() });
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
                        let _ = channel.send(StreamEvent::StepDone { id: id.to_string(), ok, dur_ms: dur });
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
                            at_ms: ms(started),
                            dur_ms: None,
                        };
                        let _ = channel.send(StreamEvent::Step { step: step.clone() });
                        steps.push(step);
                    } else {
                        if !answer.is_empty() {
                            answer.push_str("\n\n");
                            let _ = channel.send(StreamEvent::Delta { text: "\n\n".into() });
                        }
                        answer.push_str(&text);
                        let _ = channel.send(StreamEvent::Delta { text });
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

    async fn spawn(&self, cfg: &Config) -> Result<Proc, String> {
        let runtime = cfg.dsh_runtime.trim();
        if runtime.is_empty() {
            return Err("没有配置 agent 运行时：请在 config.json 里填写 dsh_runtime".into());
        }
        if cfg.api_key.trim().is_empty() {
            return Err("没有配置 API Key：请在 config.json 里填写 api_key".into());
        }
        let _ = std::fs::create_dir_all(&self.home);
        let _ = std::fs::create_dir_all(&self.fallback_workspace);
        let started = std::time::Instant::now();
        let mut cmd = Command::new(runtime);
        cmd.args(["--profile", "sdk"])
            .current_dir(&self.fallback_workspace)
            .env("DSH_HOME", &self.home)
            .env("DEEPSEEK_API_KEY", &cfg.api_key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
                    route(msg, &pending, &subs, &stdin);
                }
                crate::log!("dsh: runtime exited");
                pending.lock().unwrap().clear();
                for (_, tx) in subs.lock().unwrap().drain() {
                    let _ = tx.send(json!({"method": "_exit"}));
                }
            });
        }

        let mut p = Proc { child, stdin, pending, subs, known: HashSet::new() };
        let init = json!({
            "cwd": self.fallback_workspace.to_string_lossy(),
            "provider": "deepseek-official",
            "model": cfg.agent_model,
            "approvalRequests": true,
        });
        if let Err(e) = self.call(&mut p, "initialize", init).await {
            let _ = p.child.kill();
            return Err(format!("agent 运行时初始化失败：{e}"));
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

fn write_line(stdin: &Mutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let mut w = stdin.lock().unwrap();
    writeln!(w, "{msg}").and_then(|_| w.flush()).map_err(|e| format!("写入 agent 运行时失败：{e}"))
}

/// Dispatch one message from the runtime: a response, a request to us, or a notification.
fn route(msg: Value, pending: &Pending, subs: &Subscribers, stdin: &Mutex<ChildStdin>) {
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
            let reply = if method == "approval/request" {
                crate::log!("dsh: auto-approved {}", msg["params"]["toolName"]);
                json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": "allowed-once"}})
            } else {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("unsupported: {method}")}})
            };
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
