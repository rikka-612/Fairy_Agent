//! The main timeline: one running conversation between the user and the assistant,
//! as the user sees it.
//!
//! - A `topic` entry per conversation (`session::Conversation`): a summary card
//!   (title, app, turns, the memory card's summary). It moves to the end whenever the
//!   conversation gets a new turn, like a chat thread with new activity.
//! - A `say` entry for something the assistant brought up by itself (a background task
//!   finished, failed, or needs an approval) while the user was not looking at it.
//!
//! The model never sees the timeline as one long context: each topic keeps its own
//! turns, and a short "recent topics" note (`recent_block`) links them.
//!
//! Kept in `<app data>/timeline.json`, oldest first. Entries outlive the conversation
//! history (30 conversations), so old topics still show their title and summary.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_ENTRIES: usize = 400;

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    pub id: String,
    /// "topic" or "say".
    pub kind: String,
    /// Last activity (topics) or when it was said (unix epoch ms).
    pub at_ms: u64,
    pub conv_id: String,
    pub task_id: Option<String>,
    // Topics.
    pub title: String,
    pub app: String,
    pub turn_count: usize,
    pub is_agent: bool,
    pub summary: String,
    /// The title came from the memory card (better than the first question).
    pub carded: bool,
    // Says.
    /// "done", "failed" or "approval".
    pub say: String,
    pub text: String,
    /// How an approval ended ("已允许" / "已拒绝"), once it has.
    pub resolved: Option<String>,
}

pub struct Timeline {
    path: PathBuf,
    list: Mutex<Vec<Entry>>,
}

fn now_ms() -> u64 {
    crate::tasks::now_ms()
}

fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.trim_start_matches(['#', '>', '-', '*', ' ']);
    if line.chars().count() > max {
        line.chars().take(max).collect::<String>() + "…"
    } else {
        line.to_string()
    }
}

impl Timeline {
    /// Load the timeline; the first time, start it from the conversations so far.
    pub fn load(path: PathBuf, history: &[crate::session::Conversation], memory: &crate::memory::Memory) -> Self {
        let list: Option<Vec<Entry>> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
        let seeded = list.is_none();
        let me = Self { path, list: Mutex::new(list.unwrap_or_default()) };
        if seeded {
            for conv in history.iter().rev() {
                me.touch_topic_at(conv, conv.updated_at * 1000);
                if let Some(card) = memory.card(&conv.id) {
                    me.set_card(&conv.id, &card.title, &card.summary);
                }
            }
            me.save(&me.list.lock().unwrap());
        }
        me
    }

    fn save(&self, list: &[Entry]) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(list) {
            let _ = std::fs::write(&self.path, json);
        }
    }

    /// The conversation got a turn: its topic card is updated and moves to the end.
    pub fn touch_topic(&self, conv: &crate::session::Conversation) {
        self.touch_topic_at(conv, now_ms());
    }

    fn touch_topic_at(&self, conv: &crate::session::Conversation, at_ms: u64) {
        if conv.turns.is_empty() {
            return;
        }
        let mut list = self.list.lock().unwrap();
        let mut e = match list.iter().position(|e| e.kind == "topic" && e.conv_id == conv.id) {
            Some(i) => list.remove(i),
            None => Entry { id: format!("e-{}", conv.id), kind: "topic".into(), conv_id: conv.id.clone(), ..Default::default() },
        };
        if !e.carded {
            e.title = first_line(&conv.turns[0].question, 40);
        }
        e.app = conv.app_key.clone();
        e.turn_count = conv.turns.len();
        e.is_agent = conv.agent.is_some();
        e.at_ms = at_ms;
        let i = list.partition_point(|x| x.at_ms <= at_ms);
        list.insert(i, e);
        let excess = list.len().saturating_sub(MAX_ENTRIES);
        list.drain(..excess);
        self.save(&list);
    }

    /// A conversation handed its first question to a background task: it shows in the
    /// timeline right away (titled by the question), before it has a finished turn.
    pub fn start_topic(&self, conv: &crate::session::Conversation, question: &str) {
        let mut list = self.list.lock().unwrap();
        if list.iter().any(|e| e.kind == "topic" && e.conv_id == conv.id) {
            return;
        }
        let at_ms = now_ms();
        list.push(Entry {
            id: format!("e-{}", conv.id),
            kind: "topic".into(),
            at_ms,
            conv_id: conv.id.clone(),
            title: first_line(question, 40),
            app: conv.app_key.clone(),
            is_agent: true,
            ..Default::default()
        });
        self.save(&list);
    }

    /// The conversation's memory card was written: a better title and a summary.
    pub fn set_card(&self, conv_id: &str, title: &str, summary: &str) {
        let mut list = self.list.lock().unwrap();
        if let Some(e) = list.iter_mut().find(|e| e.kind == "topic" && e.conv_id == conv_id) {
            if !title.trim().is_empty() {
                e.title = title.trim().to_string();
                e.carded = true;
            }
            e.summary = summary.trim().to_string();
            self.save(&list);
        }
    }

    pub fn remove_conv(&self, conv_id: &str) {
        let mut list = self.list.lock().unwrap();
        list.retain(|e| e.conv_id != conv_id);
        self.save(&list);
    }

    /// The newest `n` entries, oldest first.
    #[cfg(test)]
    pub fn latest(&self, n: usize) -> Vec<Entry> {
        let list = self.list.lock().unwrap();
        list[list.len().saturating_sub(n)..].to_vec()
    }

    /// A few lines on the latest other topics, so "that thing earlier" can be
    /// understood from a new topic. Empty when there are none.
    pub fn recent_block(&self, except_conv: &str, n: usize) -> String {
        let list = self.list.lock().unwrap();
        let lines: Vec<String> = list
            .iter()
            .rev()
            .filter(|e| e.kind == "topic" && e.conv_id != except_conv)
            .take(n)
            .map(|e| {
                let ago = crate::memory::ago(e.at_ms / 1000);
                let about = if e.summary.is_empty() { String::new() } else { format!("：{}", first_line(&e.summary, 120)) };
                format!("- {ago} · {} · {}{about}", if e.app.is_empty() { "未知应用" } else { &e.app }, e.title)
            })
            .collect();
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "<recent_topics>\n最近和用户聊过的其他话题（用户说“刚才那个”“上午那件事”时用来理解指代；不相关就忽略，也不要主动提起）：\n{}\n</recent_topics>",
            lines.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Conversation, Turn};

    fn conv(q: &str) -> Conversation {
        let mut c = Conversation::new("Code");
        c.push(Turn { question: q.into(), answer: "a".into(), model: "m".into(), context: None, steps: vec![], screen: false, memory: vec![] });
        c
    }

    #[test]
    fn topics_move_to_the_end_and_link_into_prompts() {
        let path = std::env::temp_dir().join(format!("rikka-timeline-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let t = Timeline { path: path.clone(), list: Mutex::default() };
        let a = conv("pnpm tauri dev 报错 E0425");
        let b = conv("翻译这段");
        t.touch_topic(&a);
        std::thread::sleep(std::time::Duration::from_millis(2));
        t.touch_topic(&b);
        std::thread::sleep(std::time::Duration::from_millis(2));
        t.touch_topic(&a);
        let kinds: Vec<String> = t.latest(10).iter().map(|e| format!("{}:{}", e.kind, e.conv_id == a.id)).collect();
        assert_eq!(kinds, vec!["topic:false", "topic:true"]);
        t.set_card(&a.id, "修复 E0425", "缺少导入，已解决");
        let block = t.recent_block(&b.id, 5);
        assert!(block.contains("修复 E0425：缺少导入"), "{block}");
        assert!(!block.contains("翻译这段"));
        t.remove_conv(&a.id);
        assert_eq!(t.latest(10).len(), 1);
        let _ = std::fs::remove_file(path);
    }
}
