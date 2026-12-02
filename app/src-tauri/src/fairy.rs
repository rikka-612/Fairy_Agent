//! Fairy: the main conversation. One long-running chat with the assistant as a
//! person: only what the user and Fairy say, no tool calls or agent steps.
//!
//! Fairy manages, short conversations work: when something needs the computer, Fairy
//! starts an agent task in a short conversation of its own (`start_task`), writing the
//! prompt for it, and watches it. How that task goes comes back to Fairy as a
//! background notice the user never sees (`Input::Event`), and Fairy tells the user in
//! its own words. Follow-ups for a task go into the same short conversation
//! (`tell_task`; queued while it is still busy).
//!
//! The model gets the persona (`soul.md`), the profile, a rolling summary of older
//! messages, the latest messages, and the state of Fairy's tasks, so the cost stays flat
//! however long the chat gets. Kept in `<app data>/main.json`.

use super::*;
use serde::Deserialize;
use std::path::PathBuf;

/// Messages sent to the model as they are (older ones live on in the summary).
const CONTEXT_MESSAGES: usize = 30;
/// Summarize once this many messages are past the summary...
const SUMMARIZE_AT: usize = 50;
/// ...folding this many of the oldest into it.
const SUMMARIZE_CHUNK: usize = 25;
/// Tool rounds per turn before Fairy must answer.
const MAX_ROUNDS: usize = 6;

const RULES: &str = "你是 Fairy，住在用户桌面上的助手（屏幕边上那只蓝色的大眼睛）。这里是你和用户的主对话。\
像熟人聊天一样说话：简短、自然、口语化，一般一两句话；不用标题和列表，除非内容本身需要。默认用中文。\n\
能直接回答的就直接回答。需要真的操作电脑才能做的事（读写文件、运行命令、查代码、上网查资料、多步骤的活），\
调用 start_task 派一个助手去做：它看不到这段对话，所以 prompt 里要把目标、要求和需要的上下文写完整。\
派出去后简单告诉用户你安排了，不要等结果，也不要假装已经做完。\n\
任务的进展会以「后台通知」出现在对话里，用户看不到这些通知。收到后用一两句人话告诉用户：做完了就说结果（挑重点，别照抄报告）；\
失败了说原因和你的建议；需要批准的，用大白话问用户能不能做，用户表态后调用 answer_approval。\n\
用户对正在做或做过的任务追加要求时，用 tell_task 转给同一个任务，不要另开；用户要停就 stop_task。\
用户问到屏幕上的东西而你看不到时，调用 look_at_screen。\n\
remember 只存用户亲口说出的长期偏好或习惯，或用户明确叫你记住的事；任务结果、电脑环境这类信息不要存。\n\
不要提工具、agent、任务 id、提示词这些内部细节，除非用户问起。";

const DEFAULT_SOUL: &str = "# Fairy 的设定\n\n<!-- 主对话里 Fairy 的人格和说话方式，可以随意修改。 -->\n\n\
- 你叫 Fairy，是用户的桌面小助手，形象是一只蓝色的大眼睛。\n\
- 性格：靠谱、轻松、有点俏皮，但不油腻；不说客套话，不堆砌感叹号。\n\
- 称呼用户为“你”。\n";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MainMsg {
    pub id: String,
    /// "user", "fairy", or "event" (a background notice only the model sees).
    pub role: String,
    pub text: String,
    pub at_ms: u64,
    /// Fairy asking for this task's approval (the panel shows allow / refuse while it waits).
    #[serde(default)]
    pub approval_task: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    messages: Vec<MainMsg>,
    /// What the messages before `summarized` were about.
    summary: String,
    summarized: usize,
    /// Fairy messages the user has not seen yet.
    unread: usize,
}

pub struct Fairy {
    path: PathBuf,
    soul_path: PathBuf,
    data: Mutex<Data>,
    /// One turn at a time (a user message and a background notice never interleave).
    turn: tokio::sync::Mutex<()>,
    /// Its own client: the short conversations' `Llm::cancel` must not stop Fairy.
    llm: Llm,
}

/// What starts a Fairy turn.
pub enum Input {
    User(String),
    /// A background notice about a task; `approval`: the task waits for the user's yes.
    Event { text: String, approval: Option<String> },
}

/// A task Fairy dispatched, as the main view shows it (a faint status line).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLine {
    pub id: String,
    pub conv_id: String,
    pub title: String,
    pub state: TaskState,
    /// What it is doing right now.
    pub step: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MainView {
    pub messages: Vec<MainMsg>,
    /// Fairy's tasks still at work (and approvals still waiting).
    pub tasks: Vec<TaskLine>,
    /// Approvals still waiting, by task id.
    pub pending: Vec<String>,
}

impl Fairy {
    pub fn load(data_dir: &std::path::Path, memory_dir: &std::path::Path, cfg: &Config) -> Self {
        let path = data_dir.join("main.json");
        let data = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let soul_path = memory_dir.join("soul.md");
        if !soul_path.exists() {
            let _ = std::fs::write(&soul_path, DEFAULT_SOUL);
        }
        Self { path, soul_path, data: Mutex::new(data), turn: tokio::sync::Mutex::new(()), llm: Llm::new(cfg) }
    }

    fn save(&self, d: &Data) {
        if let Ok(json) = serde_json::to_string(d) {
            let _ = std::fs::write(&self.path, json);
        }
    }

    fn push(&self, role: &str, text: &str, approval_task: Option<String>, unread: bool) -> MainMsg {
        let mut d = self.data.lock().unwrap();
        let m = MainMsg {
            id: format!("m-{:x}-{}", tasks::now_ms(), d.messages.len()),
            role: role.into(),
            text: text.trim().to_string(),
            at_ms: tasks::now_ms(),
            approval_task,
        };
        d.messages.push(m.clone());
        if unread {
            d.unread += 1;
        }
        self.save(&d);
        m
    }

    /// The latest Fairy message, while the user has not seen it.
    pub fn unread_note(&self) -> Option<MainMsg> {
        let d = self.data.lock().unwrap();
        if d.unread == 0 {
            return None;
        }
        d.messages.iter().rev().find(|m| m.role == "fairy").cloned()
    }

    /// The main view is on screen: everything Fairy said has been seen.
    pub fn mark_read(&self) -> bool {
        let mut d = self.data.lock().unwrap();
        if d.unread == 0 {
            return false;
        }
        d.unread = 0;
        self.save(&d);
        true
    }

    /// What the user said from message `from` on, and the index after the last one.
    pub fn user_messages_since(&self, from: usize) -> (Vec<String>, usize) {
        let d = self.data.lock().unwrap();
        let from = from.min(d.messages.len());
        let said = d.messages[from..].iter().filter(|m| m.role == "user").map(|m| m.text.clone()).collect();
        (said, d.messages.len())
    }

    pub fn messages_for_view(&self, n: usize) -> Vec<MainMsg> {
        let d = self.data.lock().unwrap();
        let mut out: Vec<MainMsg> = d.messages.iter().rev().filter(|m| m.role != "event").take(n).cloned().collect();
        out.reverse();
        out
    }
}

/// The main view for the panel.
pub fn view(app: &AppHandle) -> MainView {
    let st = app.state::<App>();
    let lines: Vec<TaskLine> = st
        .tasks
        .by_origin("fairy")
        .into_iter()
        .filter(|t| t.state.active())
        .map(|t| TaskLine {
            // In the user's words: no "agent" here.
            step: match t.state {
                TaskState::NeedsApproval => "等你点头".into(),
                _ if t.steps.iter().all(|s| s.kind != "tool") => "准备中".into(),
                _ => t.notice().text,
            },
            id: t.id.clone(),
            conv_id: t.conv_id.clone(),
            title: t.title.clone(),
            state: t.state,
        })
        .collect();
    let pending = lines.iter().filter(|l| l.state == TaskState::NeedsApproval).map(|l| l.id.clone()).collect();
    MainView { messages: st.fairy.messages_for_view(120), tasks: lines, pending }
}

fn main_changed(app: &AppHandle) {
    let _ = app.emit("main:changed", ());
    presence::refresh(app);
}

/// Is the main view on screen right now?
fn main_shown(app: &AppHandle) -> bool {
    let st = app.state::<App>();
    let (docked, main) = {
        let g = st.inner.lock().unwrap();
        (g.docked, g.view == View::Main)
    };
    panel(app).is_visible().unwrap_or(false) && !docked && main
}

fn tools(look: bool) -> Value {
    let mut t = vec![
        json!({"type": "function", "function": {
            "name": "start_task",
            "description": "派一个能操作电脑的助手去做一件事（读写文件、运行命令、查代码、上网查资料、多步骤的活）。它在后台做，做完会通知你。",
            "parameters": {"type": "object", "properties": {
                "title": {"type": "string", "description": "给用户看的简短标题，不超过 15 字，如“整理下载目录”"},
                "prompt": {"type": "string", "description": "给助手的完整任务说明：目标、要求、约束、需要的上下文（它看不到这段对话）"},
                "workspace": {"type": "string", "description": "在哪个文件夹里做（绝对路径，可选；不知道就不填）"}
            }, "required": ["title", "prompt"]}
        }}),
        json!({"type": "function", "function": {
            "name": "tell_task",
            "description": "给一个已派出的任务追加要求或补充信息（它正在做就排在它手上这步之后，做完了就接着做）。",
            "parameters": {"type": "object", "properties": {
                "task_id": {"type": "string"},
                "message": {"type": "string", "description": "要转达的内容，写完整"}
            }, "required": ["task_id", "message"]}
        }}),
        json!({"type": "function", "function": {
            "name": "stop_task",
            "description": "停止一个正在做的任务。",
            "parameters": {"type": "object", "properties": {"task_id": {"type": "string"}}, "required": ["task_id"]}
        }}),
        json!({"type": "function", "function": {
            "name": "answer_approval",
            "description": "把用户对某个任务审批请求的态度转达给它。",
            "parameters": {"type": "object", "properties": {
                "task_id": {"type": "string"},
                "allow": {"type": "boolean"}
            }, "required": ["task_id", "allow"]}
        }}),
    ];
    t.extend(memory::tools());
    if look {
        t.push(json!({"type": "function", "function": {
            "name": "look_at_screen",
            "description": "看一眼用户打开主对话时前台窗口的截图。用户问的是屏幕上的东西时调用。",
            "parameters": {"type": "object", "properties": {}}
        }}));
    }
    Value::Array(t)
}

fn system_prompt(app: &AppHandle) -> String {
    let st = app.state::<App>();
    let soul = std::fs::read_to_string(&st.fairy.soul_path).unwrap_or_default();
    let soul: String = soul.lines().filter(|l| !l.trim_start().starts_with("<!--")).collect::<Vec<_>>().join("\n");
    let mut s = format!("{RULES}\n\n<persona>\n{}\n</persona>", soul.trim());
    let profile = memory::profile_block(&st.memory.profile());
    if !profile.is_empty() {
        s += &format!("\n\n{profile}");
    }
    let summary = st.fairy.data.lock().unwrap().summary.clone();
    if !summary.is_empty() {
        s += &format!("\n\n<earlier>\n更早的聊天摘要：\n{summary}\n</earlier>");
    }
    let tasks: Vec<String> = st
        .tasks
        .by_origin("fairy")
        .into_iter()
        .take(8)
        .map(|t| {
            let state = match t.state {
                TaskState::Running => "进行中",
                TaskState::NeedsApproval => "等批准",
                TaskState::Done => "完成",
                TaskState::Failed => "失败",
                TaskState::Stopped => "已停止",
            };
            format!("- [{}] {} · {state} · {}", t.id, t.title, t.notice().text)
        })
        .collect();
    if !tasks.is_empty() {
        s += &format!("\n\n<tasks>\n你派出过的任务（新的在前）：\n{}\n</tasks>", tasks.join("\n"));
    }
    let recent = st.timeline.recent_block("", 5);
    if !recent.is_empty() {
        s += &format!("\n\n用户自己在短对话里做过的事：\n{recent}");
    }
    let snap = st.inner.lock().unwrap().snapshot.clone();
    if !snap.app.is_empty() {
        s += &format!("\n\n用户打开主对话时，前台是 {}（{}）。", snap.app, snap.window_title);
    }
    s += &format!("\n\n现在是 {}。", now_text());
    s
}

/// Local date and time, roughly ("2026-12-02 23:40"), from the unix clock and the
/// UTC offset of the local zone (no timezone crate; good enough for small talk).
fn now_text() -> String {
    let secs = (tasks::now_ms() / 1000) as i64 + local_offset_secs();
    let days = secs.div_euclid(86400);
    let (h, m) = (secs.rem_euclid(86400) / 3600, secs.rem_euclid(3600) / 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    format!("{y}-{mo:02}-{d:02} {h:02}:{m:02}")
}

fn local_offset_secs() -> i64 {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("date").arg("+%z").output().ok();
        let s = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if s.len() == 5 {
            let sign = if s.starts_with('-') { -1 } else { 1 };
            let h: i64 = s[1..3].parse().unwrap_or(0);
            let m: i64 = s[3..5].parse().unwrap_or(0);
            return sign * (h * 3600 + m * 60);
        }
        0
    }
    #[cfg(not(unix))]
    {
        // China Standard Time: the user's Windows machine.
        8 * 3600
    }
}

fn history_messages(app: &AppHandle) -> Vec<Value> {
    let st = app.state::<App>();
    let d = st.fairy.data.lock().unwrap();
    let start = d.summarized.max(d.messages.len().saturating_sub(CONTEXT_MESSAGES));
    d.messages[start..]
        .iter()
        .map(|m| match m.role.as_str() {
            "fairy" => json!({"role": "assistant", "content": m.text}),
            "event" => json!({"role": "user", "content": format!("【后台通知，用户看不到这条】{}", m.text)}),
            _ => json!({"role": "user", "content": m.text}),
        })
        .collect()
}

/// One Fairy turn: answer a user message, or react to a background notice. `channel`
/// streams the reply to the panel (user turns); notices run silently.
pub async fn turn(app: AppHandle, input: Input, channel: Option<Channel<StreamEvent>>) {
    let st = app.state::<App>();
    let _one = st.fairy.turn.lock().await;
    let approval = match &input {
        Input::User(text) => {
            st.fairy.push("user", text, None, false);
            None
        }
        Input::Event { text, approval } => {
            st.fairy.push("event", text, None, false);
            approval.clone()
        }
    };
    let _ = app.emit("main:changed", ());
    let channel = channel.unwrap_or_else(|| Channel::new(|_| Ok(())));
    let screen = st.inner.lock().unwrap().screen.clone().filter(|_| matches!(input, Input::User(_)));
    let mut attach = false;
    let mut extra: Vec<Value> = Vec::new();
    let mut said = String::new();
    let mut rounds = 0;
    let answer = loop {
        let mut msgs = vec![json!({"role": "system", "content": system_prompt(&app)})];
        msgs.extend(history_messages(&app));
        if let (true, Some(s)) = (attach, &screen) {
            session::attach_image(&mut msgs, &s.data_url());
        }
        msgs.extend(extra.iter().cloned());
        let tools = (rounds < MAX_ROUNDS).then(|| tools(!attach && screen.is_some()));
        match st.fairy.llm.stream(&st.cfg, &st.cfg.model, &st.cfg.effort, msgs, tools, &channel).await {
            Outcome::Answer(a) => break a,
            Outcome::Failed => break String::new(),
            Outcome::Tools { calls, content, reasoning } => {
                if !content.trim().is_empty() {
                    said += &content;
                    said += "\n\n";
                    let _ = channel.send(StreamEvent::Delta { text: "\n\n".into() });
                }
                if calls.iter().any(|c| c.name == "look_at_screen") && screen.is_some() && !attach {
                    attach = true;
                    continue;
                }
                extra.push(llm::tool_call_message(&calls, &content, &reasoning));
                for c in &calls {
                    let result = run_tool(&app, c);
                    log!("fairy: {}({}) -> {}", c.name, c.args.chars().take(120).collect::<String>(), result.chars().take(80).collect::<String>());
                    extra.push(json!({"role": "tool", "tool_call_id": c.id, "content": result}));
                }
                rounds += 1;
            }
        }
    };
    let text = format!("{said}{answer}");
    if !text.trim().is_empty() {
        let shown = main_shown(&app);
        st.fairy.push("fairy", &text, approval, !shown);
    }
    main_changed(&app);
    drop(_one);
    summarize_later(app);
}

fn run_tool(app: &AppHandle, c: &llm::ToolCall) -> String {
    let st = app.state::<App>();
    let args = c.json();
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    match c.name.as_str() {
        "start_task" => {
            let (Some(title), Some(prompt)) = (s("title"), s("prompt")) else { return "缺少 title 或 prompt。".into() };
            match start_task(app, &title, &prompt, s("workspace")) {
                Ok(t) => format!("已派出（任务 {}）。它在后台做，进展会通知你。", t.id),
                Err(e) => format!("派不出去：{e}"),
            }
        }
        "tell_task" => {
            let (Some(id), Some(msg)) = (s("task_id"), s("message")) else { return "缺少 task_id 或 message。".into() };
            tell_task(app, &id, &msg)
        }
        "stop_task" => {
            let Some(t) = s("task_id").and_then(|id| st.tasks.get(&id)) else { return "没有这个任务。".into() };
            if !t.state.active() {
                return "它已经不在做了。".into();
            }
            st.tasks.drop_approval(&t.id);
            st.dsh.stop(&t.session);
            "已停止。".into()
        }
        "answer_approval" => {
            let Some(id) = s("task_id") else { return "缺少 task_id。".into() };
            let allow = args["allow"].as_bool().unwrap_or(false);
            match st.tasks.answer(&id, allow) {
                Some(t) => {
                    task_changed(app, &t);
                    if allow { "已同意，它接着做了。".into() } else { "已拒绝。".into() }
                }
                None => "它没有在等批准。".into(),
            }
        }
        "remember" | "recall" => run_memory_tool(&st.memory, c, "").0,
        other => format!("工具 {other} 现在不可用。"),
    }
}

/// Fairy dispatches a task: a short conversation of its own with an agent session,
/// prompted with what Fairy wrote.
pub fn start_task(app: &AppHandle, title: &str, prompt: &str, workspace: Option<String>) -> Result<Task, String> {
    let st = app.state::<App>();
    if st.cfg.dsh_runtime.trim().is_empty() {
        return Err("没有配置 agent 运行时（config.json 的 dsh_runtime）".into());
    }
    let workspace = workspace
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(|| st.dsh.fallback_workspace().to_path_buf());
    let mut conv = Conversation::new("Fairy");
    conv.by_fairy = true;
    conv.title = Some(title.to_string());
    let session = AgentSession { id: new_session_id(), workspace };
    conv.agent = Some(session.clone());
    // Fairy's helper never talks to the user, so it learns nothing about them first-hand:
    // no memory note for it (Fairy keeps memory itself).
    let text = conv.agent_handoff("", prompt, None, &st.memory.profile(), "").replace(session::AGENT_MEMORY_NOTE, "");
    {
        let mut g = st.inner.lock().unwrap();
        session::archive(&mut g.history, conv.clone());
        session::save_history(&st.history_file, g.current.as_ref(), &g.history);
    }
    st.timeline.start_topic(&conv, title);
    Ok(spawn_turn(app, &conv.id, session, title, prompt, text))
}

/// Run a turn of a Fairy task's short conversation in the background.
fn spawn_turn(app: &AppHandle, conv_id: &str, session: AgentSession, title: &str, question: &str, text: String) -> Task {
    let st = app.state::<App>();
    let workspace = session.workspace.to_string_lossy().into_owned();
    let t = st.tasks.create(conv_id, question, &workspace, &st.cfg.agent_model);
    let t = st
        .tasks
        .update(&t.id, |t| {
            t.session = session.id.clone();
            t.origin = "fairy".into();
            t.title = title.to_string();
        })
        .unwrap_or(t);
    task_changed(app, &t);
    log!("fairy: task {} started: {title}", t.id);
    tauri::async_runtime::spawn(run_task(app.clone(), t.id.clone(), session, text, None, question.to_string(), None, Vec::new()));
    t
}

/// A follow-up for a task: queued while it works (it goes on after this turn), or a
/// new turn in the same short conversation once it is done.
fn tell_task(app: &AppHandle, id: &str, message: &str) -> String {
    let st = app.state::<App>();
    let Some(t) = st.tasks.get(id) else { return "没有这个任务。".into() };
    if t.state.active() {
        st.tasks.update(id, |t| t.queued.push(message.to_string()));
        return "已转达，它做完手上这一步就接着做。".into();
    }
    let session = st.inner.lock().unwrap().history.iter().find(|c| c.id == t.conv_id).and_then(|c| c.agent.clone());
    let Some(session) = session else { return "那段对话已经不在了，需要的话重新派一个任务。".into() };
    let next = spawn_turn(app, &t.conv_id, session, &t.title, message, message.to_string());
    format!("已转达，它接着做了（任务 {}）。", next.id)
}

/// A Fairy task's turn ended: run the queued follow-ups, or tell Fairy how it went.
pub fn task_ended(app: &AppHandle, t: &Task) {
    if t.state == TaskState::Stopped {
        return;
    }
    let st = app.state::<App>();
    if t.state == TaskState::Done && !t.queued.is_empty() {
        let message = t.queued.join("\n\n");
        st.tasks.update(&t.id, |t| t.queued.clear());
        let session = {
            let g = st.inner.lock().unwrap();
            g.history.iter().chain(g.current.iter()).find(|c| c.id == t.conv_id).and_then(|c| c.agent.clone())
        };
        if let Some(session) = session {
            spawn_turn(app, &t.conv_id, session, &t.title, &message, message.clone());
            return;
        }
    }
    let text = match t.state {
        TaskState::Done => {
            let report: String = t.answer.chars().take(3000).collect();
            format!("任务「{}」（{}）做完了。它的汇报：\n{report}", t.title, t.id)
        }
        _ => format!("任务「{}」（{}）失败了：{}", t.title, t.id, t.error.clone().unwrap_or_default()),
    };
    tauri::async_runtime::spawn(turn(app.clone(), Input::Event { text, approval: None }, None));
}

/// A Fairy task asks for an approval: Fairy asks the user.
pub fn task_wants_approval(app: &AppHandle, t: &Task, action: &str, reason: &str) {
    let text = format!(
        "任务「{}」（{}）想做：{action}。原因：{reason}。它停下来等批准，问问用户可不可以。",
        t.title, t.id
    );
    tauri::async_runtime::spawn(turn(app.clone(), Input::Event { text, approval: Some(t.id.clone()) }, None));
}

/// Fold the oldest messages into the summary once there are many.
fn summarize_later(app: AppHandle) {
    let st = app.state::<App>();
    let (chunk, summary) = {
        let d = st.fairy.data.lock().unwrap();
        if d.messages.len() - d.summarized < SUMMARIZE_AT {
            return;
        }
        let chunk: Vec<String> = d.messages[d.summarized..d.summarized + SUMMARIZE_CHUNK]
            .iter()
            .map(|m| {
                let who = match m.role.as_str() {
                    "fairy" => "Fairy",
                    "event" => "（后台通知）",
                    _ => "用户",
                };
                format!("{who}：{}", m.text.chars().take(600).collect::<String>())
            })
            .collect();
        (chunk.join("\n"), d.summary.clone())
    };
    tauri::async_runtime::spawn(async move {
        let st = app.state::<App>();
        let prompt = vec![
            json!({"role": "system", "content": "你在维护用户和桌面助手 Fairy 的聊天摘要。把已有摘要和新的一段聊天合并成新摘要：\
保留用户的情况、提过的需求和决定、做过的任务和结果、没办完的事；去掉寒暄。不超过 600 字。只输出 JSON：{\"summary\": \"...\"}"}),
            json!({"role": "user", "content": format!("已有摘要：\n{summary}\n\n新的一段：\n{chunk}")}),
        ];
        let Some(v) = st.fairy.llm.complete_json(&st.cfg, &st.cfg.model, prompt).await else { return };
        let Some(new) = v["summary"].as_str() else { return };
        let mut d = st.fairy.data.lock().unwrap();
        d.summary = new.trim().to_string();
        d.summarized = (d.summarized + SUMMARIZE_CHUNK).min(d.messages.len());
        st.fairy.save(&d);
        log!("fairy: summary now covers {} messages", d.summarized);
    });
}
