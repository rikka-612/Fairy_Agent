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
//! however long the chat gets. Kept in the database (db.rs).

use super::*;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;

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
用户要你在某个时间提醒，或者定期做某件事，用 schedule_add；问有哪些安排用 schedule_list，取消用 schedule_remove。\
建好后用一句话确认时间。时间都按用户本地时间写。凌晨（0–5 点）用户说的“明天”一般指天亮以后的今天，拿不准就问一句。\n\
用户提到将来某个时间的事（会议、出行、截止日期、考试、要交的东西），但没让你提醒时，可以用 plan_followup 给自己安排一个跟进：\
比如会议当天早上告诉他值得关注的报告（用 prepare_prompt 提前派人查），截止前几个小时问问做完没有。\
一件事最多一个跟进，只在真的有帮助时才安排；安排了就在回复里顺口说一句（如“明早我帮你看看议程”），用户说不用就取消。\
用户说过某类事不用提醒的，记住并照做。\n\
说“安排好了”“取消了”“派人去做了”之前，这一轮必须真的调用了对应的工具并看到成功的结果；没调用就不要这么说。\
已有的日程和用户这次要的不完全一样（时间、内容不同），就新建或修改，不要当成已经有了。\n\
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
    /// A reminder that fired (the panel shows "later" / "got it" until answered).
    #[serde(default)]
    pub reminder: Option<String>,
    #[serde(default)]
    pub acked: bool,
}

/// Everything but the messages (saved as one small document).
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    summary: String,
    summarized: usize,
    unread: usize,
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
    db: Arc<crate::db::Db>,
    /// The summary, how far it reaches, and the unread count (messages have a table).
    meta: crate::db::DocStore,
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
    /// `reminder`: a reminder that fired (its message gets "later" / "got it").
    Event { text: String, approval: Option<String>, reminder: Option<String> },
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
    pub fn load(db: Arc<crate::db::Db>, data_dir: &std::path::Path, memory_dir: &std::path::Path, cfg: &Config) -> Self {
        let meta_store = crate::db::DocStore::new(db.clone(), "main_meta");
        let mut messages: Vec<MainMsg> = db.main_messages().iter().filter_map(|j| serde_json::from_str(j).ok()).collect();
        let mut meta: Meta = meta_store.load(None).unwrap_or_default();
        // Earlier versions kept the whole conversation in main.json: import it once.
        let legacy = data_dir.join("main.json");
        if messages.is_empty() {
            if let Some(old) = std::fs::read_to_string(&legacy).ok().and_then(|t| serde_json::from_str::<Data>(&t).ok()) {
                for m in &old.messages {
                    if let Ok(j) = serde_json::to_string(m) {
                        db.put_main_message(&m.id, &j);
                    }
                }
                meta = Meta { summary: old.summary, summarized: old.summarized, unread: old.unread };
                meta_store.save(&meta);
                messages = old.messages;
                crate::db::retire(&legacy);
                log!("db: imported main.json ({} messages)", messages.len());
            }
        }
        let soul_path = memory_dir.join("soul.md");
        if !soul_path.exists() {
            let _ = std::fs::write(&soul_path, DEFAULT_SOUL);
        }
        let data = Data { messages, summary: meta.summary, summarized: meta.summarized, unread: meta.unread };
        Self { db, meta: meta_store, soul_path, data: Mutex::new(data), turn: tokio::sync::Mutex::new(()), llm: Llm::new(cfg) }
    }

    /// Save the summary and unread count (not the messages).
    fn save(&self, d: &Data) {
        self.meta.save(&Meta { summary: d.summary.clone(), summarized: d.summarized, unread: d.unread });
    }

    fn save_message(&self, m: &MainMsg) {
        if let Ok(j) = serde_json::to_string(m) {
            self.db.put_main_message(&m.id, &j);
        }
    }

    fn push(&self, role: &str, text: &str, approval_task: Option<String>, reminder: Option<String>, unread: bool) -> MainMsg {
        let mut d = self.data.lock().unwrap();
        let m = MainMsg {
            id: format!("m-{:x}-{}", tasks::now_ms(), d.messages.len()),
            role: role.into(),
            text: text.trim().to_string(),
            at_ms: tasks::now_ms(),
            approval_task,
            reminder,
            acked: false,
        };
        d.messages.push(m.clone());
        self.save_message(&m);
        if unread {
            d.unread += 1;
            self.save(&d);
        }
        m
    }

    /// The user answered a reminder message; returns it (None: not found or already).
    pub fn ack(&self, msg_id: &str) -> Option<MainMsg> {
        let mut d = self.data.lock().unwrap();
        let m = d.messages.iter_mut().find(|m| m.id == msg_id && !m.acked)?;
        m.acked = true;
        let m = m.clone();
        self.save_message(&m);
        Some(m)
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
    t.extend(schedule_tools());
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
    let upcoming = schedule::list_text(&st);
    if !upcoming.is_empty() {
        s += &format!("\n\n<schedule>\n接下来的日程：\n{upcoming}\n</schedule>");
    }
    s += &format!("\n\n现在是 {}。", schedule::fmt(schedule::now()));
    s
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
    let (approval, reminder) = match &input {
        Input::User(text) => {
            st.fairy.push("user", text, None, None, false);
            (None, None)
        }
        Input::Event { text, approval, reminder } => {
            st.fairy.push("event", text, None, None, false);
            (approval.clone(), reminder.clone())
        }
    };
    let _ = app.emit("main:changed", ());
    let channel = channel.unwrap_or_else(|| Channel::new(|_| Ok(())));
    let screen = st.inner.lock().unwrap().screen.clone().filter(|_| matches!(input, Input::User(_)));
    // Facts that may bear on what the user said go with it (not with background notices).
    let related = match &input {
        Input::User(text) => crate::facts::block(&st.memory.related_facts(text, crate::facts::RELATED)),
        Input::Event { .. } => String::new(),
    };
    let mut attach = false;
    let mut extra: Vec<Value> = Vec::new();
    let mut said = String::new();
    let mut rounds = 0;
    let answer = loop {
        let mut msgs = vec![json!({"role": "system", "content": system_prompt(&app)})];
        msgs.extend(history_messages(&app));
        if let (false, Some(last)) = (related.is_empty(), msgs.last_mut()) {
            let text = last["content"].as_str().unwrap_or_default().to_string();
            last["content"] = json!(format!("{text}\n\n{related}"));
        }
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
    // A follow-up that turned out not worth saying.
    let silent = text.trim().trim_matches(['[', ']', '【', '】']).trim() == "静默" || text.contains("[静默]");
    if silent {
        log!("fairy: stayed silent");
    } else if !text.trim().is_empty() {
        let shown = main_shown(&app);
        st.fairy.push("fairy", &text, approval, reminder, !shown);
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
        "remember" | "recall" | "forget_fact" => run_memory_tool(&st.memory, c, "").0,
        "schedule_add" | "plan_followup" | "schedule_list" | "schedule_remove" => run_schedule_tool(&st, &c.name, &args, "fairy"),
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
        session::save_history(&st.db, g.current.as_ref(), &g.history);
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
    // Preparation for a scheduled follow-up: kept for it, not reported now.
    if let Some(item) = &t.followup {
        schedule::prepared(app, item, t);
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
    tauri::async_runtime::spawn(turn(app.clone(), Input::Event { text, approval: None, reminder: None }, None));
}

/// A Fairy task asks for an approval: Fairy asks the user.
pub fn task_wants_approval(app: &AppHandle, t: &Task, action: &str, reason: &str) {
    let text = format!(
        "任务「{}」（{}）想做：{action}。原因：{reason}。它停下来等批准，问问用户可不可以。",
        t.title, t.id
    );
    tauri::async_runtime::spawn(turn(app.clone(), Input::Event { text, approval: Some(t.id.clone()), reminder: None }, None));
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

fn schedule_tools() -> Vec<Value> {
    let when = json!({
        "at": {"type": "string", "description": "一次性：本地时间 YYYY-MM-DD HH:MM"},
        "every": {"type": "string", "enum": ["daily", "weekdays", "weekly", "monthly"], "description": "重复：频率"},
        "time": {"type": "string", "description": "重复：本地时间 HH:MM"},
        "days": {"type": "array", "items": {"type": "integer"}, "description": "weekly：周几（1=周一 … 7=周日）；monthly：几号"}
    });
    let mut add = json!({"type": "object", "properties": {
        "kind": {"type": "string", "enum": ["remind", "routine"], "description": "remind：到点提醒用户；routine：到点派人做一件事并汇报"},
        "title": {"type": "string", "description": "简短标题"},
        "text": {"type": "string", "description": "remind：到时要提醒的内容"},
        "prompt": {"type": "string", "description": "routine：每次要做的事，完整写清楚（会交给能操作电脑的助手）"},
        "workspace": {"type": "string", "description": "routine：在哪个文件夹做（可选）"}
    }, "required": ["kind", "title"]});
    let mut follow = json!({"type": "object", "properties": {
        "title": {"type": "string", "description": "简短标题，如“APS 会议第一天”"},
        "about": {"type": "string", "description": "背景：用户说了什么、你打算到时做什么（到时你会凭这段话判断要不要说）"},
        "prepare_prompt": {"type": "string", "description": "可选：到点前先派人准备的事，写完整（如查会议议程里和用户方向相关的报告）"},
        "prepare_minutes": {"type": "integer", "description": "提前多少分钟开始准备，默认 60"}
    }, "required": ["title", "about", "at"]});
    for (k, v) in when.as_object().unwrap() {
        add["properties"][k] = v.clone();
        if k == "at" {
            follow["properties"][k] = v.clone();
        }
    }
    vec![
        json!({"type": "function", "function": {"name": "schedule_add", "description": "按用户的要求安排一个提醒（remind）或例行任务（routine）。一次性给 at；重复给 every + time（+ days）。", "parameters": add}}),
        json!({"type": "function", "function": {"name": "plan_followup", "description": "用户提到将来某个时间的事但没让你提醒时，给自己安排一次跟进（到时先判断还值不值得说）。", "parameters": follow}}),
        json!({"type": "function", "function": {"name": "schedule_list", "description": "列出接下来的提醒、例行任务和跟进。", "parameters": {"type": "object", "properties": {}}}}),
        json!({"type": "function", "function": {"name": "schedule_remove", "description": "取消一个日程。", "parameters": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}}}),
    ]
}

/// Run a schedule tool (Fairy's, or the short conversations' `remind`). `by`: who asked.
pub fn run_schedule_tool(st: &App, name: &str, args: &Value, by: &str) -> String {
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let rule = schedule::Rule {
        at: s("at"),
        every: s("every"),
        time: s("time"),
        days: args["days"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default(),
    };
    let item = |kind: &str, title: String, text: String, prompt: Option<String>, prepare: u32, by: &str| schedule::Item {
        id: schedule::new_id(),
        kind: kind.into(),
        title,
        text,
        rule: rule.clone(),
        prompt,
        workspace: s("workspace"),
        prepare_minutes: prepare,
        prepared: None,
        prep_task: None,
        by: by.into(),
        created: schedule::now(),
        next_run: None,
        last_run: None,
    };
    match name {
        "schedule_add" | "remind" => {
            let kind = if name == "remind" { "remind".to_string() } else { s("kind").unwrap_or_else(|| "remind".into()) };
            let Some(title) = s("title").or_else(|| s("text")) else { return "缺少 title。".into() };
            if kind == "routine" && s("prompt").is_none() {
                return "例行任务要写 prompt。".into();
            }
            // Asked by the user (through Fairy or a short conversation).
            let it = item(&kind, title, s("text").unwrap_or_default(), s("prompt"), 0, "user");
            match st.schedule.add(it) {
                Ok(it) => format!("已安排（{}）：下次 {}。", it.id, schedule::fmt(it.next_run.unwrap_or_default())),
                Err(e) => format!("没安排上：{e}"),
            }
        }
        "plan_followup" => {
            let (Some(title), Some(about)) = (s("title"), s("about")) else { return "缺少 title 或 about。".into() };
            let prepare = args["prepare_minutes"].as_u64().unwrap_or(60).min(24 * 60) as u32;
            let it = item("followup", title, about, s("prepare_prompt"), prepare, by);
            match st.schedule.add(it) {
                Ok(it) => format!("跟进已安排（{}）：{}。", it.id, schedule::fmt(it.next_run.unwrap_or_default())),
                Err(e) => format!("没安排上：{e}"),
            }
        }
        "schedule_list" => {
            let t = schedule::list_text(st);
            if t.is_empty() { "现在没有任何日程。".into() } else { t }
        }
        "schedule_remove" => match s("id").and_then(|id| st.schedule.remove(&id)) {
            Some(it) => format!("已取消「{}」。", it.title),
            None => "没有这个日程。".into(),
        },
        other => format!("工具 {other} 不可用。"),
    }
}
