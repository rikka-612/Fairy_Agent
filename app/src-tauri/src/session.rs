//! Conversation state and the follow-up rule:
//! re-summoning within `resume_minutes` in the same app continues the conversation;
//! otherwise a new one starts and the old one stays resumable (↑ in the panel).

use crate::context::Snapshot;
use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const SYSTEM_PROMPT: &str = "你是用户桌面上的悬浮助手。用户按热键呼出你时，系统会在问题前附上 <screen_context>：\
前台应用、窗口标题和用户选中的文本。结合这些上下文直接回答，简洁优先，不要复述上下文。\
默认用中文回答；代码用 Markdown 代码块；数学公式用 $...$ 或 $$...$$。";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub question: String,
    pub answer: String,
    pub model: String,
    /// The context attached to this turn, if any (None when unchanged from the previous turn).
    pub context: Option<Snapshot>,
}

pub struct Conversation {
    pub app_key: String,
    pub last_active: Instant,
    pub turns: Vec<Turn>,
    last_context: Option<Snapshot>,
}

impl Conversation {
    pub fn new(app_key: &str) -> Self {
        Self { app_key: app_key.to_string(), last_active: Instant::now(), turns: Vec::new(), last_context: None }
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
