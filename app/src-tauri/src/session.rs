//! Conversation state and the follow-up rule:
//! re-summoning within `resume_minutes` in the same app continues the conversation;
//! otherwise a new one starts and past ones stay resumable (↑ last, ↓ history list).

use crate::context::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SYSTEM_PROMPT: &str = "你是用户桌面上的悬浮助手。用户按热键呼出你时，系统会在问题前附上 <screen_context>：\
前台应用、窗口标题和用户选中的文本。结合这些上下文直接回答，简洁优先，不要复述上下文。\
默认用中文回答；代码用 Markdown 代码块；数学公式用 $...$ 或 $$...$$。\
如果请求必须实际操作电脑才能完成（读写文件、运行命令、查代码或网页等），调用 delegate_to_agent 交给 agent，不要假装做过。\
用户问的内容在屏幕上、而上下文里的文字不够时（比如“这个报错”“图里这个按钮”），调用 look_at_screen 看一眼用户前台窗口的截图。\
你有长期记忆：<user_profile> 里是已知的用户事实，按它调整回答，但不要主动提起它；\
用户提到以前的事时用 recall 查过去的对话；了解到值得长期记住的用户事实时用 remember 存下来（顺手存，不用征求同意，存完照常回答）。";

/// Added to the agent's first prompt: the agent cannot call our memory tools, so it
/// marks facts to remember inline (stripped from the reply by `memory::take_remember_tags`).
const AGENT_MEMORY_NOTE: &str = "如果这次了解到值得长期记住的用户事实（偏好、习惯、常用工具链），\
在回复最后单独写一行 <remember>事实</remember>（每条一个标签，不要解释）；没有就不写。";

const MAX_HISTORY: usize = 30;

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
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
}

/// Lightweight metadata shown in the Compact mode ↓ history picker.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub app: String,
    pub turn_count: usize,
    pub is_agent: bool,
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
        }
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

    pub fn summary(&self) -> ConversationSummary {
        let title = self
            .turns
            .first()
            .map(|t| t.question.lines().next().unwrap_or_default().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未命名对话".into());
        ConversationSummary {
            id: self.id.clone(),
            title,
            app: self.app_key.clone(),
            turn_count: self.turns.len(),
            is_agent: self.agent.is_some(),
            updated_at: self.updated_at,
        }
    }

    /// Context to attach to the next question: only when it changed, so history stays
    /// append-only and the provider's prefix cache keeps hitting.
    pub fn context_for_next(&self, snap: &Snapshot, include: bool) -> Option<Snapshot> {
        (include && !snap.is_empty() && self.last_context.as_ref() != Some(snap)).then(|| snap.clone())
    }

    /// API messages for the history plus a new question.
    pub fn messages_with(&self, question: &str, context: Option<&Snapshot>, profile: &str) -> Vec<Value> {
        let block = crate::memory::profile_block(profile);
        let system = if block.is_empty() { SYSTEM_PROMPT.to_string() } else { format!("{SYSTEM_PROMPT}\n\n{block}") };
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
    if conv.turns.is_empty() {
        return;
    }
    history.retain(|c| c.id != conv.id);
    history.insert(0, conv);
    history.truncate(MAX_HISTORY);
}

/// Load persisted conversations (newest first). Missing or corrupt file yields empty.
pub fn load_history(path: &Path) -> Vec<Conversation> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut list: Vec<Conversation> = serde_json::from_str(&text).unwrap_or_default();
    list.retain(|c| !c.turns.is_empty());
    list.truncate(MAX_HISTORY);
    list
}

/// Persist `current` (if non-empty) plus `history` to disk (newest first).
pub fn save_history(path: &Path, current: Option<&Conversation>, history: &[Conversation]) {
    let mut all: Vec<&Conversation> = Vec::with_capacity(history.len() + 1);
    if let Some(c) = current.filter(|c| !c.turns.is_empty()) {
        all.push(c);
    }
    for c in history {
        if !c.turns.is_empty() && all.iter().all(|x| x.id != c.id) {
            all.push(c);
        }
        if all.len() >= MAX_HISTORY {
            break;
        }
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&all) {
        let _ = std::fs::write(path, json);
    }
}

/// Attach an image (data URL) to the last user message of an API request.
pub fn attach_image(msgs: &mut [Value], data_url: &str) {
    if let Some(last) = msgs.last_mut() {
        let text = last["content"].as_str().unwrap_or_default().to_string();
        last["content"] = json!([
            {"type": "text", "text": text},
            {"type": "image_url", "image_url": {"url": data_url}}
        ]);
    }
}

fn user_content(question: &str, context: Option<&Snapshot>) -> String {
    match context {
        Some(c) => format!("{}\n\n{}", c.to_prompt_block(), question),
        None => question.to_string(),
    }
}
