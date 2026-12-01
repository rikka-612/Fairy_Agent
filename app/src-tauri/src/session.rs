//! Conversation state and the follow-up rule:
//! re-summoning within `resume_minutes` in the same app continues the conversation;
//! otherwise a new one starts and the old one stays resumable (↑ in the panel).

use crate::context::Snapshot;
use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const SYSTEM_PROMPT: &str = "你是用户桌面上的悬浮助手。用户按热键呼出你时，系统会在问题前附上 <screen_context>：\
前台应用、窗口标题和用户选中的文本。结合这些上下文直接回答，简洁优先，不要复述上下文。\
默认用中文回答；代码用 Markdown 代码块；数学公式用 $...$ 或 $$...$$。\
如果请求必须实际操作电脑才能完成（读写文件、运行命令、查代码或网页等），调用 delegate_to_agent 交给 agent，不要假装做过。";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub question: String,
    pub answer: String,
    pub model: String,
    /// The context attached to this turn, if any (None when unchanged from the previous turn).
    pub context: Option<Snapshot>,
    /// Agent turns: what the agent did, one entry per step.
    pub steps: Vec<Step>,
}

/// One agent step: a tool call (with its outcome once known) or a line of narration.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// The tool call id, or a generated id for narration.
    pub id: String,
    /// "tool" or "note".
    pub kind: &'static str,
    pub text: String,
    /// Tool calls: whether the result was a success (None while running / for notes).
    pub ok: Option<bool>,
    /// Milliseconds from the start of the turn to this step, and how long it took.
    pub at_ms: u64,
    pub dur_ms: Option<u64>,
}

/// The dsh session a conversation was handed to. Once set, every follow-up in the
/// conversation goes to the agent ("sticky") until a new conversation starts.
#[derive(Clone)]
pub struct AgentSession {
    pub id: String,
    pub workspace: std::path::PathBuf,
}

pub struct Conversation {
    pub app_key: String,
    pub last_active: Instant,
    pub turns: Vec<Turn>,
    pub agent: Option<AgentSession>,
    last_context: Option<Snapshot>,
}

impl Conversation {
    pub fn new(app_key: &str) -> Self {
        Self { app_key: app_key.to_string(), last_active: Instant::now(), turns: Vec::new(), agent: None, last_context: None }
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
    pub fn messages_with(&self, question: &str, context: Option<&Snapshot>) -> Vec<Value> {
        let mut msgs = vec![json!({"role": "system", "content": SYSTEM_PROMPT})];
        for t in &self.turns {
            msgs.push(json!({"role": "user", "content": user_content(&t.question, t.context.as_ref())}));
            msgs.push(json!({"role": "assistant", "content": t.answer}));
        }
        msgs.push(json!({"role": "user", "content": user_content(question, context)}));
        msgs
    }

    /// Prompt for the agent's first turn: the routed task plus what the user saw and
    /// said so far (the agent's own session keeps everything after that).
    pub fn agent_handoff(&self, task: &str, question: &str, context: Option<&Snapshot>) -> String {
        let mut s = String::new();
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
        s
    }

    pub fn push(&mut self, turn: Turn) {
        if turn.context.is_some() {
            self.last_context = turn.context.clone();
        }
        self.turns.push(turn);
        self.last_active = Instant::now();
    }
}

fn user_content(question: &str, context: Option<&Snapshot>) -> String {
    match context {
        Some(c) => format!("{}\n\n{}", c.to_prompt_block(), question),
        None => question.to_string(),
    }
}
