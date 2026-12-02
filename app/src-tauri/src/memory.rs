//! Long-term memory, all local files under `<app data>/memory/`:
//!
//! - `profile.md`: stable facts about the user (preferences, habits, tool chain), one
//!   `- ` line each. Sent with every question (quick path and agent), written by the
//!   model (`remember`), and meant to be read and edited by hand.
//! - `cards.jsonl`: one card per finished conversation (title, summary, workspace,
//!   files, a trimmed transcript), written by a cheap model call when the conversation
//!   is archived. Searched by `recall`, scoped to the current workspace first.
//!
//! Conversations from before memory existed are not carded (`since`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;

/// Profile lines beyond this are not sent (keeps every request small).
const PROFILE_MAX_CHARS: usize = 4000;
/// Per-turn answer text kept in a card's transcript.
const CARD_ANSWER_CHARS: usize = 1200;
const RECALL_LIMIT: usize = 5;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CardTurn {
    pub question: String,
    pub answer: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    /// The conversation's id.
    pub id: String,
    pub updated_at: u64,
    pub app: String,
    pub workspace: String,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Files, folders and URLs the conversation was about (pointers, not copies).
    #[serde(default)]
    pub refs: Vec<String>,
    pub turn_count: usize,
    pub transcript: Vec<CardTurn>,
}

/// One memory operation, shown in the card as a small chip and kept with the turn.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryOp {
    /// "remember" (a fact was saved) or "recall" (past conversations were searched).
    pub kind: String,
    pub text: String,
}

pub struct Memory {
    dir: PathBuf,
    /// Conversations last updated before this (unix secs) are never carded.
    since: u64,
    lock: Mutex<()>,
}

impl Memory {
    pub fn new(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let since_path = dir.join("since");
        let since = std::fs::read_to_string(&since_path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or_else(|| {
            let now = crate::session::now_secs();
            let _ = std::fs::write(&since_path, now.to_string());
            now
        });
        let profile = dir.join("profile.md");
        if !profile.exists() {
            let _ = std::fs::write(
                &profile,
                "# 关于我\n\n<!-- RikkaAgent 的长期记忆：每行一条。助手会自动增改，你也可以直接编辑或删除。 -->\n\n",
            );
        }
        Self { dir, since, lock: Mutex::new(()) }
    }

    pub fn profile_path(&self) -> PathBuf {
        self.dir.join("profile.md")
    }

    fn cards_path(&self) -> PathBuf {
        self.dir.join("cards.jsonl")
    }

    pub fn since(&self) -> u64 {
        self.since
    }

    /// The profile's facts (the `- ` lines), for the system prompt. Empty: none yet.
    pub fn profile(&self) -> String {
        let text = std::fs::read_to_string(self.profile_path()).unwrap_or_default();
        let mut out = String::new();
        for line in text.lines().map(str::trim).filter(|l| l.starts_with("- ")) {
            if out.len() + line.len() > PROFILE_MAX_CHARS {
                break;
            }
            out += line;
            out.push('\n');
        }
        out
    }

    /// Save a fact. When `replaces` matches an existing line, that line is rewritten
    /// (a changed preference), so old and new never both reach the model.
    pub fn remember(&self, fact: &str, replaces: Option<&str>) -> Option<String> {
        let fact = fact.trim().trim_start_matches("- ").replace('\n', " ");
        if fact.is_empty() {
            return None;
        }
        let _g = self.lock.lock().unwrap();
        let path = self.profile_path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let new_line = format!("- {fact}");
        if lines.iter().any(|l| l.trim() == new_line) {
            return None;
        }
        let old = replaces.map(str::trim).filter(|r| !r.is_empty()).and_then(|r| {
            let r = r.trim_start_matches("- ");
            lines.iter().position(|l| l.trim().starts_with("- ") && l.contains(r))
        });
        match old {
            Some(i) => lines[i] = new_line,
            None => {
                while lines.last().is_some_and(|l| l.trim().is_empty()) {
                    lines.pop();
                }
                lines.push(new_line);
            }
        }
        let _ = std::fs::write(&path, lines.join("\n") + "\n");
        crate::log!("memory: remembered {fact:?}{}", if old.is_some() { " (replaced)" } else { "" });
        Some(fact)
    }

    fn load_cards(&self) -> Vec<Card> {
        let text = std::fs::read_to_string(self.cards_path()).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn save_cards(&self, cards: &[Card]) {
        let body: String = cards.iter().filter_map(|c| serde_json::to_string(c).ok()).map(|l| l + "\n").collect();
        let _ = std::fs::write(self.cards_path(), body);
    }

    /// True when `id` has no card yet, or its card is older than `turn_count` turns.
    pub fn needs_card(&self, id: &str, turn_count: usize) -> bool {
        let _g = self.lock.lock().unwrap();
        !self.load_cards().iter().any(|c| c.id == id && c.turn_count >= turn_count)
    }

    pub fn put_card(&self, card: Card) {
        let _g = self.lock.lock().unwrap();
        let mut cards = self.load_cards();
        cards.retain(|c| c.id != card.id);
        crate::log!("memory: card {:?} ({} turns)", card.title, card.turn_count);
        cards.push(card);
        self.save_cards(&cards);
    }

    pub fn delete_card(&self, id: &str) {
        let _g = self.lock.lock().unwrap();
        let mut cards = self.load_cards();
        let n = cards.len();
        cards.retain(|c| c.id != id);
        if cards.len() != n {
            self.save_cards(&cards);
        }
    }

    /// Past conversations matching `query`, best first: keyword hits (words and CJK
    /// bigrams) weighted by field, a boost for the current workspace, and a mild
    /// recency decay. `everywhere` lifts the workspace preference.
    pub fn recall(&self, query: &str, workspace: &str, everywhere: bool) -> Vec<Card> {
        let cards = {
            let _g = self.lock.lock().unwrap();
            self.load_cards()
        };
        let terms = terms(query);
        let now = crate::session::now_secs();
        let mut scored: Vec<(f64, Card)> = cards
            .into_iter()
            .filter_map(|c| {
                let same_ws = !workspace.is_empty() && c.workspace == workspace;
                let mut hits = 0.0;
                let head = format!("{} {} {}", c.title, c.tags.join(" "), c.refs.join(" ")).to_lowercase();
                let summary = c.summary.to_lowercase();
                let body: String = c
                    .transcript
                    .iter()
                    .map(|t| format!("{} {}", t.question, t.answer))
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                for t in &terms {
                    if head.contains(t.as_str()) {
                        hits += 3.0;
                    }
                    if summary.contains(t.as_str()) {
                        hits += 2.0;
                    }
                    if body.contains(t.as_str()) {
                        hits += 1.0;
                    }
                }
                // No query terms ("what was I doing here?"): rank by recency alone.
                if hits == 0.0 && !terms.is_empty() {
                    return None;
                }
                let days = now.saturating_sub(c.updated_at) as f64 / 86400.0;
                let mut score = (hits + 1.0) / (1.0 + days / 14.0);
                if same_ws && !everywhere {
                    score *= 3.0;
                }
                Some((score, c))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().take(RECALL_LIMIT).map(|(_, c)| c).collect()
    }

    pub fn card(&self, id: &str) -> Option<Card> {
        let _g = self.lock.lock().unwrap();
        self.load_cards().into_iter().find(|c| c.id == id)
    }
}

/// Search terms: lowercase ASCII words (identifiers, file names, error codes kept
/// whole) and overlapping bigrams of CJK runs (Chinese has no spaces).
fn terms(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_cjk = |cjk: &mut Vec<char>, out: &mut Vec<String>| {
        if cjk.len() == 1 {
            out.push(cjk[0].to_string());
        }
        for w in cjk.windows(2) {
            out.push(w.iter().collect());
        }
        cjk.clear();
    };
    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/') {
            flush_cjk(&mut cjk, &mut out);
            word.push(ch.to_ascii_lowercase());
        } else if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            if word.len() > 1 {
                out.push(std::mem::take(&mut word));
            }
            word.clear();
            cjk.push(ch);
        } else {
            if word.len() > 1 {
                out.push(std::mem::take(&mut word));
            }
            word.clear();
            flush_cjk(&mut cjk, &mut out);
        }
    }
    if word.len() > 1 {
        out.push(word);
    }
    flush_cjk(&mut cjk, &mut out);
    // Question filler matches everything and ranks nothing.
    const STOP: &[&str] = &["之前", "上次", "那个", "什么", "怎么", "我们", "一下", "the", "what", "how"];
    out.retain(|t| !STOP.contains(&t.as_str()) && t.trim_matches(|c: char| c == '.' || c == '/' || c == '-').len() > 0);
    out.sort();
    out.dedup();
    out
}

/// The recall tool's answer for the model: matching cards, briefly.
pub fn recall_result(cards: &[Card]) -> String {
    if cards.is_empty() {
        return "没有找到相关的过往对话。".into();
    }
    let mut s = String::new();
    for c in cards {
        s += &format!(
            "[{}] {}（{}，{}）\n{}\n",
            c.id,
            c.title,
            ago(c.updated_at),
            if c.workspace.is_empty() { c.app.clone() } else { c.workspace.clone() },
            c.summary
        );
        if !c.refs.is_empty() {
            s += &format!("涉及：{}\n", c.refs.join("、"));
        }
        s.push('\n');
    }
    s += "需要某段对话的原文时，用 recall 的 id 参数取回。";
    s
}

/// A card's full (trimmed) transcript for the model.
pub fn transcript_result(card: &Card) -> String {
    let mut s = format!("{}（{}）\n\n", card.title, ago(card.updated_at));
    for t in &card.transcript {
        s += &format!("用户：{}\n助手：{}\n\n", t.question, t.answer);
    }
    s
}

pub fn ago(secs: u64) -> String {
    let d = crate::session::now_secs().saturating_sub(secs);
    match d {
        0..=3599 => format!("{} 分钟前", (d / 60).max(1)),
        3600..=86399 => format!("{} 小时前", d / 3600),
        _ => format!("{} 天前", d / 86400),
    }
}

/// Tool definitions offered on the quick path.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "remember",
                "description": "把关于用户的长期稳定事实存进记忆（偏好、习惯、常用工具链和技术栈、身份背景、对回答方式的要求）。\
用户明确说“记住…”“以后…”“我习惯/我喜欢…”，或者从对话中能确定一条以后反复有用的事实时调用。\
一次性的任务细节、临时状态、屏幕上的内容不要存。和已有记忆冲突时，用 replaces 指出要替换的旧条目。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "fact": {"type": "string", "description": "一句话的事实，第三人称或无主语，例如“回答默认用中文，结论先行”"},
                        "replaces": {"type": "string", "description": "被这条新事实取代的旧记忆原文（可选）"}
                    },
                    "required": ["fact"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "recall",
                "description": "搜索用户和你过去的对话记录（每段对话有标题、摘要、涉及的文件）。\
用户提到以前的事（“上次”“之前那个”“我前天怎么修好的”“又出现了”），或者问题明显接着过去的工作时调用。\
默认优先当前工作区的对话。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "关键词：专有名词、文件名、报错、主题，空格分隔"},
                        "everywhere": {"type": "boolean", "description": "不限于当前工作区"},
                        "id": {"type": "string", "description": "取回某段对话原文时填它的 id（来自上一次 recall 的结果）"}
                    }
                }
            }
        }),
    ]
}

/// Prompt asking a cheap model to card a finished conversation.
pub fn card_prompt(transcript: &str) -> Vec<Value> {
    vec![
        json!({"role": "system", "content": "你给用户和桌面助手的一段对话写档案卡片，供以后检索。只输出 JSON 对象：\
{\"title\": 不超过 20 字的标题, \"summary\": 2-4 句话：用户在做什么、问了什么、结论或解决办法、是否解决, \
\"tags\": 3-6 个检索关键词（专有名词、技术、报错码）, \"refs\": 对话涉及的文件路径、文件夹、URL（原样，没有就空数组）}"}),
        json!({"role": "user", "content": transcript}),
    ]
}

/// Build a card from the model's JSON and the conversation.
pub fn card_from(id: &str, conv: &crate::session::Conversation, workspace: &str, v: &Value) -> Option<Card> {
    let strs = |k: &str| -> Vec<String> {
        v[k].as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).map(str::to_string).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    };
    let title = v["title"].as_str()?.trim().to_string();
    Some(Card {
        id: id.to_string(),
        updated_at: conv.updated_at,
        app: conv.app_key.clone(),
        workspace: workspace.to_string(),
        title,
        summary: v["summary"].as_str().unwrap_or_default().trim().to_string(),
        tags: strs("tags"),
        refs: strs("refs"),
        turn_count: conv.turns.len(),
        transcript: conv
            .turns
            .iter()
            .map(|t| CardTurn { question: t.question.clone(), answer: t.answer.chars().take(CARD_ANSWER_CHARS).collect() })
            .collect(),
    })
}

/// Pull `<remember>…</remember>` notes out of an agent reply (the agent cannot be
/// given our tools, so it marks facts inline). Returns the cleaned text and the facts.
pub fn take_remember_tags(text: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut facts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<remember>") {
        let Some(len) = rest[start..].find("</remember>") else { break };
        out += &rest[..start];
        let fact = rest[start + "<remember>".len()..start + len].trim();
        if !fact.is_empty() {
            facts.push(fact.to_string());
        }
        rest = &rest[start + len + "</remember>".len()..];
    }
    out += rest;
    (out.trim().to_string(), facts)
}

/// The profile block for a system prompt or agent hand-off.
pub fn profile_block(profile: &str) -> String {
    if profile.trim().is_empty() {
        String::new()
    } else {
        format!("<user_profile>\n关于用户（长期记忆）：\n{profile}</user_profile>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_split_cjk_and_words() {
        let t = terms("上次 pnpm tauri dev 报错 E0425 怎么修");
        assert!(t.contains(&"pnpm".to_string()));
        assert!(t.contains(&"e0425".to_string()));
        assert!(t.contains(&"报错".to_string()));
        assert!(!t.contains(&"上次".to_string()));
    }

    #[test]
    fn remember_tags_are_stripped() {
        let (text, facts) = take_remember_tags("搞定了。\n<remember>用户用 pnpm</remember>");
        assert_eq!(text, "搞定了。");
        assert_eq!(facts, vec!["用户用 pnpm"]);
    }

    #[test]
    fn remember_replaces_old_fact() {
        let dir = std::env::temp_dir().join(format!("rikka-mem-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = Memory::new(dir.clone());
        m.remember("包管理器用 npm", None);
        m.remember("包管理器用 pnpm", Some("包管理器用 npm"));
        assert_eq!(m.profile(), "- 包管理器用 pnpm\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
