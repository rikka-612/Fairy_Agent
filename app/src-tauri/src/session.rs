//! Conversation state and the follow-up rule:
//! re-summoning within `resume_minutes` in the same app continues the conversation;
//! otherwise a new one starts and past ones stay resumable (↑ last, ↓ history list).

use crate::context::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SYSTEM_PROMPT: &str = concat!(
    "你是用户桌面上的悬浮助手。用户按热键呼出你时，系统会在问题前附上 <screen_context>：\
前台应用、窗口标题、用户选中的文本，以及（可用时静默附带的）当前打开的本地文件路径 <file_path> 或当前网页地址 <url>。结合这些上下文直接回答，简洁优先，不要复述上下文，也不要特意报出文件路径或网址除非用户问起。\
当用户的问题涉及当前文件或网页的上下文（例如前文定义、前后段落、表格/公式含义、整篇总结或原文细节）且选中文字不够时：有 <file_path> 就直接调用 read_file 读取（长文件可用 keyword 定位或按 offset 续读），有 <url> 就直接调用 web_fetch 抓取原文，不用猜也不用为此委派 agent。\
默认用中文回答；代码用 Markdown 代码块；数学公式用 $...$ 或 $$...$$。\
回答问题时，只要配图能帮助用户更直观地理解（如函数性质、几何关系、物理过程、算法/架构流程、概念对比等），主动画图辅助说明（每条回复最多 2–3 张）。\
画函数图像时，输出 ```plot 代码块（不要自己算点），内容为 JSON，例如：{\"title\":\"sinc\",\"x\":[-10,10],\"functions\":[{\"expr\":\"sin(x)/x\",\"label\":\"sinc\"}],\"points\":[{\"x\":0,\"y\":1,\"label\":\"极大值\"}]}；y 可省略（自动范围），参数曲线可用 {\"param\":[\"cos(t)\",\"sin(t)\"],\"t\":[0,6.283]}，自然对数写 ln、常用对数写 log，最多 6 条曲线。\
",
    figure_guide!(),
    "\n如果请求必须实际操作电脑才能完成（读写文件、运行命令、查代码或网页等），调用 delegate_to_agent 交给 agent，不要假装做过。\
用户问的内容在屏幕上、而上下文里的文字不够时（比如“这个报错”“图里这个按钮”），调用 look_at_screen 看一眼用户前台窗口的截图。\
你有长期记忆：<user_profile> 里是已知的用户事实，按它调整回答，但不要主动提起它；\
用户提到以前的事时用 recall 查过去的对话。remember 只在用户自己说出长期偏好或习惯（如“以后都…”“我习惯…”），或明确叫你记住时才用；不要从屏幕内容、任务结果或电脑环境里推测用户的事实来存。拿不准就不存。");

/// Added to the agent's first prompt: the agent cannot call our memory tools, so it
/// marks facts to remember inline (stripped from the reply by `memory::take_remember_tags`).
pub const AGENT_MEMORY_NOTE: &str = "只有当用户在原话里亲口说出长期偏好或习惯（如“以后都用 pnpm”），或明确要求记住某件事时，\
才在回复最后单独写一行 <remember>事实</remember>；电脑环境、系统信息、目录、命令输出和这次任务本身的细节都不要写。绝大多数情况下不写。";

const MAX_HISTORY: usize = 30;

/// A fixed "now" for replaying history (the memory benchmarks); 0: the real clock.
static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn set_clock(secs: u64) {
    CLOCK.store(secs, std::sync::atomic::Ordering::SeqCst);
}

pub fn now_secs() -> u64 {
    match CLOCK.load(std::sync::atomic::Ordering::SeqCst) {
        0 => SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        t => t,
    }
}

fn new_conv_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    format!("c-{nanos:x}-{n}")
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub question: String,
    pub answer: String,
    pub model: String,
    /// The context attached to this turn, if any (None when unchanged from the previous turn).
    pub context: Option<Snapshot>,
    /// Agent turns: what the agent did, one entry per step.
    #[serde(default)]
    pub steps: Vec<Step>,
    /// A screenshot of the frontmost window went with this turn (not kept afterwards).
    #[serde(default)]
    pub screen: bool,
    /// Memory saved or searched while answering.
    #[serde(default)]
    pub memory: Vec<crate::memory::MemoryOp>,
}

/// One agent step: a tool call (with its outcome once known) or a line of narration.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// The tool call id, or a generated id for narration.
    pub id: String,
    /// "tool" or "note".
    pub kind: String,
    pub text: String,
    /// Tool calls: whether the result was a success (None while running / for notes).
    pub ok: Option<bool>,
    /// Milliseconds from the start of the turn to this step, and how long it took.
    pub at_ms: u64,
    pub dur_ms: Option<u64>,
}

/// The dsh session a conversation was handed to. Once set, every follow-up in the
/// conversation goes to the agent ("sticky") until a new conversation starts.
#[derive(Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    pub workspace: std::path::PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_source: Option<crate::tasks::MailSource>,
}

/// A short conversation in the ← history list.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub app: String,
    pub turn_count: usize,
    pub is_agent: bool,
    pub by_fairy: bool,
    pub updated_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    #[serde(default = "new_conv_id")]
    pub id: String,
    pub app_key: String,
    #[serde(skip, default = "Instant::now")]
    pub last_active: Instant,
    #[serde(default = "now_secs")]
    pub updated_at: u64,
    pub turns: Vec<Turn>,
    pub agent: Option<AgentSession>,
    last_context: Option<Snapshot>,
    /// Other recent topics, noted once when this one starts (`Timeline::recent_block`);
    /// fixed afterwards so the system prompt (and the provider's prefix cache) stays put.
    #[serde(default)]
    pub recent: Option<String>,
    /// Started by Fairy for a task it dispatched.
    #[serde(default)]
    pub by_fairy: bool,
    /// A title given when it was started (Fairy's tasks); else its first question.
    #[serde(default)]
    pub title: Option<String>,
}

impl Conversation {
    pub fn new(app_key: &str) -> Self {
        Self {
            id: new_conv_id(),
            app_key: app_key.to_string(),
            last_active: Instant::now(),
            updated_at: now_secs(),
            turns: Vec::new(),
            agent: None,
            last_context: None,
            recent: None,
            by_fairy: false,
            title: None,
        }
    }

    /// Results may contain raw third-party mail data; keep them out of memory.
    pub fn has_mail_attachment(&self) -> bool {
        self.agent.as_ref().is_some_and(|a| a.mail_source.is_some())
    }

    /// The folder this conversation was about: the agent's, else the latest known one.
    pub fn workspace(&self) -> Option<String> {
        if let Some(a) = &self.agent {
            return Some(a.workspace.to_string_lossy().into_owned());
        }
        self.turns
            .iter()
            .rev()
            .filter_map(|t| t.context.as_ref())
            .chain(self.last_context.iter())
            .map(|c| c.workspace.clone())
            .find(|w| !w.is_empty())
    }

    pub fn continues(&self, snap: &Snapshot, window: Duration) -> bool {
        !self.turns.is_empty() && self.app_key == snap.app_key() && self.last_active.elapsed() < window
    }

    /// Context to attach to the next question: only when it changed, so history stays
    /// append-only and the provider's prefix cache keeps hitting.
    pub fn context_for_next(&self, snap: &Snapshot, include: bool) -> Option<Snapshot> {
        (include && !snap.is_empty() && self.last_context.as_ref() != Some(snap)).then(|| snap.clone())
    }

    /// API messages for the history plus a new question.
    pub fn messages_with(&self, question: &str, context: Option<&Snapshot>, profile: &str) -> Vec<Value> {
        let mut system = SYSTEM_PROMPT.to_string();
        for block in [crate::memory::profile_block(profile), self.recent.clone().unwrap_or_default()] {
            if !block.is_empty() {
                system += "\n\n";
                system += &block;
            }
        }
        let mut msgs = vec![json!({"role": "system", "content": system})];
        for t in &self.turns {
            let mut content = user_content(&t.question, t.context.as_ref());
            if t.screen {
                // Images are not re-sent with the history; say that there was one.
                content += "\n\n（这一轮附带了当时的屏幕截图）";
            }
            msgs.push(json!({"role": "user", "content": content}));
            msgs.push(json!({"role": "assistant", "content": t.answer}));
        }
        msgs.push(json!({"role": "user", "content": user_content(question, context)}));
        msgs
    }

    /// Prompt for the agent's first turn: the routed task plus what the user saw and
    /// said so far (the agent's own session keeps everything after that).
    pub fn agent_handoff(&self, task: &str, question: &str, context: Option<&Snapshot>, profile: &str, related: &str) -> String {
        let mut s = String::new();
        let block = crate::memory::profile_block(profile);
        if !block.is_empty() {
            s += &block;
            s += "\n\n";
        }
        if let Some(recent) = self.recent.as_deref().filter(|r| !r.is_empty()) {
            s += recent;
            s += "\n\n";
        }
        if !related.is_empty() {
            s += &format!("<related_past_conversations>\n{related}\n</related_past_conversations>\n\n");
        }
        if let Some(c) = context.or(self.last_context.as_ref()) {
            s += &c.to_prompt_block();
            s += "\n\n";
        }
        if !self.turns.is_empty() {
            s += "<earlier_conversation>\n";
            for t in self.turns.iter().rev().take(6).collect::<Vec<_>>().into_iter().rev() {
                let answer: String = t.answer.chars().take(1500).collect();
                s += &format!("用户：{}\n助手：{}\n\n", t.question, answer);
            }
            s += "</earlier_conversation>\n\n";
        }
        s += &format!("用户的原话：{question}\n");
        if !task.is_empty() && task != question {
            s += &format!("任务：{task}\n");
        }
        s += "\n完成后用中文简洁地汇报结果。";
        s += AGENT_MEMORY_NOTE;
        s
    }

    pub fn summary(&self) -> ConversationSummary {
        let title = self
            .title
            .clone()
            .or_else(|| self.turns.first().map(|t| t.question.clone()))
            .as_deref()
            .map(|q| q.lines().next().unwrap_or_default().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未命名对话".into());
        ConversationSummary {
            id: self.id.clone(),
            title,
            app: self.app_key.clone(),
            turn_count: self.turns.len(),
            is_agent: self.agent.is_some(),
            by_fairy: self.by_fairy,
            updated_at: self.updated_at,
        }
    }

    /// Worth keeping in the history: it has turns, or an agent task working on its
    /// first one (the answer comes back to it).
    pub fn worth_keeping(&self) -> bool {
        !self.turns.is_empty() || self.agent.is_some() || self.by_fairy
    }

    pub fn push(&mut self, turn: Turn) {
        if turn.context.is_some() {
            self.last_context = turn.context.clone();
        }
        self.turns.push(turn);
        self.last_active = Instant::now();
        self.updated_at = now_secs();
    }
}

/// Push a non-empty conversation to the front of `history`, deduplicating by id.
pub fn archive(history: &mut Vec<Conversation>, conv: Conversation) {
    if !conv.worth_keeping() {
        return;
    }
    history.retain(|c| c.id != conv.id);
    history.insert(0, conv);
    history.truncate(MAX_HISTORY);
}

/// Load persisted conversations (newest first). Missing or corrupt file yields empty.
/// The latest conversations from the database (newest first). The first time, the
/// history.json of earlier versions is imported (and indexed for recall).
pub fn load_history(db: &crate::db::Db, legacy: &Path) -> Vec<Conversation> {
    if db.conversation_count() == 0 {
        if let Some(old) = std::fs::read_to_string(legacy).ok().and_then(|t| serde_json::from_str::<Vec<Conversation>>(&t).ok()) {
            let old: Vec<Conversation> = old.into_iter().filter(Conversation::worth_keeping).collect();
            save_all(db, old.iter());
            crate::db::retire(legacy);
            crate::log!("db: imported history.json ({} conversations)", old.len());
        }
    }
    let mut list: Vec<Conversation> = db.latest_conversations(MAX_HISTORY).iter().filter_map(|j| serde_json::from_str(j).ok()).collect();
    list.retain(Conversation::worth_keeping);
    list
}

/// Save `current` and `history` (all turns, in full). Conversations that dropped out
/// of the in-memory history stay in the database until the user deletes them.
pub fn save_history(db: &crate::db::Db, current: Option<&Conversation>, history: &[Conversation]) {
    save_all(db, current.into_iter().chain(history.iter()));
}

fn save_all<'a>(db: &crate::db::Db, convs: impl Iterator<Item = &'a Conversation>) {
    let convs: Vec<&Conversation> = convs.filter(|c| c.worth_keeping()).collect();
    let rows: Vec<(String, u64, String)> = convs
        .iter()
        .filter_map(|c| serde_json::to_string(c).ok().map(|j| (c.id.clone(), c.updated_at, j)))
        .collect();
    db.put_conversations(&rows);
    for c in convs {
        index_turns(db, c);
    }
}

/// Make the conversation's turns searchable (each once; a turn never changes).
pub(crate) fn index_turns(db: &crate::db::Db, c: &Conversation) {
    if c.has_mail_attachment() {
        return;
    }
    let done = db.indexed_parts(&c.id);
    let pieces: Vec<crate::db::Piece> = c
        .turns
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("t{i}"), t))
        .filter(|(part, _)| !done.contains(part))
        .map(|(part, t)| {
            let answer: String = t.answer.chars().take(400).collect();
            crate::db::Piece { part, text: format!("{}\n{answer}", t.question) }
        })
        .collect();
    if !pieces.is_empty() {
        db.index(&c.id, &pieces);
    }
}

/// Attach an image (data URL) to the last user message of an API request.
pub fn attach_image(msgs: &mut [Value], data_url: &str) {
    if let Some(last) = msgs.last_mut() {
        let part = json!({"type": "image_url", "image_url": {"url": data_url}});
        if let Some(arr) = last["content"].as_array_mut() {
            arr.push(part);
        } else {
            let text = last["content"].as_str().unwrap_or_default().to_string();
            last["content"] = json!([
                {"type": "text", "text": text},
                part
            ]);
        }
    }
}

fn user_content(question: &str, context: Option<&Snapshot>) -> String {
    match context {
        Some(c) => format!("{}\n\n{}", c.to_prompt_block(), question),
        None => question.to_string(),
    }
}
