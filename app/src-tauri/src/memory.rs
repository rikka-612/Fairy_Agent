//! Long-term memory, all local files under `<app data>/memory/`:
//!
//! - `profile.md`: stable facts about the user, one `- ` line each under four sections
//!   (`SECTIONS`). Sent with every question (quick path, agent, Fairy) and meant to be
//!   read and edited by hand. Written two ways: what the user says to remember goes in
//!   at once (`remember`); what can be inferred about them is added, confirmed and
//!   faded by a background reflection over many conversations (reflect.rs), marked
//!   "（推测）" until a second conversation backs it up.
//!   Life changes, so every line carries when it was last mentioned (`LineMeta`):
//!   "在做的事" not mentioned for a month is shown to the model as possibly changed and
//!   Fairy asks about it once; facts that stop being true (changed or ended) move to
//!   `fact_history` in the database, so "you used to…" is still known; facts that were
//!   simply wrong are deleted outright.
//! - `cards.jsonl`: one card per finished conversation (title, summary, workspace,
//!   files, a trimmed transcript), written by a cheap model call when the conversation
//!   is archived. Searched by `recall`, scoped to the current workspace first.
//!
//! Conversations from before memory existed are not carded (`since`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;

/// The profile's sections, in order.
pub const SECTIONS: [&str; 4] = ["身份背景", "在做的事", "偏好习惯", "工具链"];
/// Where a fact goes when no section is given.
pub const DEFAULT_SECTION: &str = "偏好习惯";
/// Marks a fact the reflection inferred but has not seen confirmed yet.
pub const TENTATIVE: &str = "（推测）";

const PROFILE_HEAD: &str = "# 关于我\n\n<!-- RikkaAgent 的长期记忆，每行一条。你让它记住的会马上写进来；它从对话里看出来的会在后台整理进来，\
没把握的标着（推测）。你可以直接编辑或删除；你写的条目，只有你后来亲口说情况变了它才会改。 -->\n";

/// Profile lines beyond this are not sent (keeps every request small).
const PROFILE_MAX_CHARS: usize = 4000;
/// Per-turn answer text kept in a card's transcript.
const CARD_ANSWER_CHARS: usize = 1200;
const RECALL_LIMIT: usize = 5;
/// Past facts shown with the profile.
const PAST_IN_PROMPT: usize = 8;

/// Days without a mention after which a line may no longer hold, by section (None: it
/// does not go stale, e.g. what someone studied).
pub fn stale_after(section: &str) -> Option<u64> {
    match section {
        "在做的事" => Some(30),
        "偏好习惯" | "工具链" => Some(180),
        _ => None,
    }
}

/// When a profile line was first and last mentioned (unix secs), and when Fairy last
/// asked whether it still holds (0: never).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LineMeta {
    pub first_seen: u64,
    pub last_seen: u64,
    pub asked: u64,
}

/// A line without the guess mark: the key it is known by.
pub fn plain(line: &str) -> &str {
    line.trim_start_matches(TENTATIVE)
}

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
    db: std::sync::Arc<crate::db::Db>,
    embedder: std::sync::Arc<crate::embed::Embedder>,
    /// `LineMeta` by line (without the guess mark).
    meta: crate::db::DocStore,
    /// Conversations last updated before this (unix secs) are never carded.
    since: u64,
    lock: Mutex<()>,
}

impl Memory {
    pub fn new(dir: PathBuf, db: std::sync::Arc<crate::db::Db>, embedder: std::sync::Arc<crate::embed::Embedder>) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let since_path = dir.join("since");
        let since = std::fs::read_to_string(&since_path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or_else(|| {
            let now = crate::session::now_secs();
            let _ = std::fs::write(&since_path, now.to_string());
            now
        });
        let meta = crate::db::DocStore::new(db.clone(), "profile_meta");
        let me = Self { dir, db, embedder, meta, since, lock: Mutex::new(()) };
        me.ensure_sections();
        me.import_cards();
        me
    }

    /// Earlier versions kept the cards in cards.jsonl: import them once.
    fn import_cards(&self) {
        let path = self.dir.join("cards.jsonl");
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let cards: Vec<Card> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        for c in &cards {
            self.store_card(c);
        }
        crate::db::retire(&path);
        crate::log!("db: imported cards.jsonl ({} cards)", cards.len());
    }

    /// Give the profile its sections (older ones were a flat list: those facts go
    /// under the default section).
    fn ensure_sections(&self) {
        let path = self.profile_path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if SECTIONS.iter().all(|s| text.contains(&format!("## {s}"))) {
            return;
        }
        let facts: Vec<String> = text.lines().map(str::trim).filter(|l| l.starts_with("- ")).map(|l| l[2..].to_string()).collect();
        let sections: Vec<(String, Vec<String>)> = SECTIONS
            .iter()
            .map(|s| (s.to_string(), if *s == DEFAULT_SECTION { facts.clone() } else { Vec::new() }))
            .collect();
        let _ = std::fs::write(&path, render_profile(&sections));
    }

    /// The profile as (section, facts) in file order. Facts outside a known section
    /// count under the default one.
    pub fn sections(&self) -> Vec<(String, Vec<String>)> {
        parse_profile(&std::fs::read_to_string(self.profile_path()).unwrap_or_default())
    }

    fn write_sections(&self, sections: &[(String, Vec<String>)]) {
        let _ = std::fs::write(self.profile_path(), render_profile(sections));
    }

    /// Change the profile under the lock (the reflection's edits).
    pub fn edit_profile<R>(&self, f: impl FnOnce(&mut Vec<(String, Vec<String>)>) -> R) -> R {
        let _g = self.lock.lock().unwrap();
        let mut sections = self.sections();
        let r = f(&mut sections);
        self.write_sections(&sections);
        r
    }

    pub fn profile_path(&self) -> PathBuf {
        self.dir.join("profile.md")
    }

    pub fn since(&self) -> u64 {
        self.since
    }

    /// The profile's facts (the `- ` lines), for the system prompt. Empty: none yet.
    /// Lines not mentioned for longer than their section allows are marked, and the
    /// latest past facts follow.
    pub fn profile(&self) -> String {
        let meta = self.line_meta();
        let now = crate::session::now_secs();
        let mut out = String::new();
        'outer: for (section, facts) in self.sections() {
            if facts.is_empty() {
                continue;
            }
            out += &format!("{section}：\n");
            for f in facts {
                if out.len() + f.len() > PROFILE_MAX_CHARS {
                    break 'outer;
                }
                let days = meta.get(plain(&f)).map(|m| now.saturating_sub(m.last_seen) / 86400).unwrap_or(0);
                let note = match stale_after(&section) {
                    Some(limit) if days > limit => format!("（{days} 天没提到，可能已变）"),
                    _ => String::new(),
                };
                out += &format!("- {f}{note}\n");
            }
        }
        let past = self.db.history(PAST_IN_PROMPT);
        if !past.is_empty() {
            out += "过往（已经不成立，只作背景）：\n";
            for (_, text, since, until, now_is) in past {
                let then = now_is.map(|n| format!("，后来：{n}")).unwrap_or_default();
                out += &format!("- {text}（{} 到 {}{then}）\n", month(since), month(until));
            }
        }
        out
    }

    /// Every current line's `LineMeta` (lines added by hand count from when they were
    /// first noticed; lines gone from the profile are dropped).
    pub fn line_meta(&self) -> std::collections::BTreeMap<String, LineMeta> {
        let mut m: std::collections::BTreeMap<String, LineMeta> = self.meta.load(None).unwrap_or_default();
        let present: Vec<String> = self.sections().into_iter().flat_map(|(_, fs)| fs).map(|f| plain(&f).to_string()).collect();
        let now = crate::session::now_secs();
        let before = m.len();
        m.retain(|k, _| present.contains(k));
        let mut changed = m.len() != before;
        for p in present {
            m.entry(p).or_insert_with(|| {
                changed = true;
                LineMeta { first_seen: now, last_seen: now, asked: 0 }
            });
        }
        if changed {
            self.meta.save(&m);
        }
        m
    }

    fn update_meta(&self, line: &str, f: impl FnOnce(&mut LineMeta)) {
        let mut m = self.line_meta();
        if let Some(x) = m.get_mut(plain(line)) {
            f(x);
            self.meta.save(&m);
        }
    }

    /// The line came up again, still true.
    pub fn touch(&self, line: &str) {
        let now = crate::session::now_secs();
        self.update_meta(line, |m| {
            m.last_seen = now;
            m.asked = 0;
        });
    }

    /// Fairy was asked to check whether the line still holds.
    pub fn mark_asked(&self, line: &str) {
        let now = crate::session::now_secs();
        self.update_meta(line, |m| m.asked = now);
    }

    /// Lines not mentioned for longer than their section allows: (section, line as
    /// written, days since last mentioned, meta), longest-silent first.
    pub fn stale(&self) -> Vec<(String, String, u64, LineMeta)> {
        let meta = self.line_meta();
        let now = crate::session::now_secs();
        let mut out: Vec<(String, String, u64, LineMeta)> = Vec::new();
        for (section, facts) in self.sections() {
            let Some(limit) = stale_after(&section) else { continue };
            for f in facts {
                let Some(m) = meta.get(plain(&f)) else { continue };
                let days = now.saturating_sub(m.last_seen) / 86400;
                if days > limit {
                    out.push((section.clone(), f.clone(), days, m.clone()));
                }
            }
        }
        out.sort_by(|a, b| b.2.cmp(&a.2));
        out
    }

    /// Rewrite (`new`) or drop the line whose text without the guess mark is `old`.
    /// `history`: the old line was true and has stopped being so (a change, not a
    /// mistake): keep it as the past. Guesses never become history. Returns the old
    /// line as it was written.
    pub fn change_line(&self, old: &str, new: Option<&str>, history: bool) -> Option<String> {
        let meta = self.line_meta();
        let (section, line) = self.edit_profile(|sections| {
            for (sec, fs) in sections.iter_mut() {
                if let Some(i) = fs.iter().position(|f| plain(f) == old) {
                    let line = match new {
                        Some(n) => std::mem::replace(&mut fs[i], n.to_string()),
                        None => fs.remove(i),
                    };
                    return Some((sec.clone(), line));
                }
            }
            None
        })?;
        if history && !line.starts_with(TENTATIVE) {
            let since = meta.get(plain(&line)).map(|m| m.first_seen).unwrap_or_else(crate::session::now_secs);
            self.db.put_history(&section, plain(&line), since, new.map(plain));
        }
        crate::log!("memory: {line:?} -> {new:?}{}", if history { " (kept as history)" } else { "" });
        Some(line)
    }

    /// The line `text` names: exactly (without the guess mark), else the first that
    /// contains it, else one it contains (the model may quote a line with the notes
    /// the prompt adds, like "（40 天没提到，可能已变）").
    fn find_line(&self, text: &str) -> Option<String> {
        let text = plain(text.trim().trim_start_matches("- "));
        if text.is_empty() {
            return None;
        }
        let lines: Vec<String> = self.sections().into_iter().flat_map(|(_, fs)| fs).map(|f| plain(&f).to_string()).collect();
        lines
            .iter()
            .find(|f| *f == text)
            .or_else(|| lines.iter().find(|f| f.contains(text)))
            .or_else(|| lines.iter().filter(|f| text.contains(f.as_str())).max_by_key(|f| f.len()))
            .cloned()
    }

    /// Take a fact off the profile. `ended`: it was true and no longer is (kept as the
    /// past); otherwise it was wrong or is to be forgotten (gone, from the past too).
    pub fn retire(&self, text: &str, ended: bool) -> Option<String> {
        let text = text.trim().trim_start_matches("- ");
        let text = plain(text);
        if text.is_empty() {
            return None;
        }
        let removed = self.find_line(text).and_then(|old| self.change_line(&old, None, ended));
        let erased = if ended { 0 } else { self.db.delete_history(removed.as_deref().map(plain).unwrap_or(text)) };
        // The same thing in the facts layer: ended, or gone.
        let now = crate::session::now_secs();
        let mut facts = 0;
        for f in self.db.facts(&self.db.find_facts(removed.as_deref().map(plain).unwrap_or(text))) {
            if ended {
                if f.until.is_none() {
                    self.db.end_fact(f.id, now, None);
                    facts += 1;
                }
            } else {
                self.db.delete_fact(f.id);
                facts += 1;
            }
        }
        if facts > 0 && !ended {
            self.embedder.reload(&self.db);
        }
        removed.or_else(|| (erased + facts > 0).then(|| text.to_string()))
    }

    /// Something the user asked to remember (or said about themselves), saved at once
    /// under `section`. When `replaces` matches an existing fact, that one is rewritten
    /// (a changed preference), so old and new never both reach the model.
    pub fn remember(&self, fact: &str, replaces: Option<&str>, section: Option<&str>) -> Option<String> {
        let fact = fact.trim().trim_start_matches("- ").replace('\n', " ");
        if fact.is_empty() {
            return None;
        }
        let section = section.filter(|s| SECTIONS.contains(s)).unwrap_or(DEFAULT_SECTION).to_string();
        let replaces = replaces.map(|r| r.trim().trim_start_matches("- ").to_string()).filter(|r| !r.is_empty());
        let known = self.edit_profile(|sections| {
            if sections.iter().any(|(_, fs)| fs.iter().any(|f| plain(f) == fact)) {
                // Already known (maybe as a guess: now the user said it, so it is certain).
                for (_, fs) in sections.iter_mut() {
                    for f in fs.iter_mut().filter(|f| plain(f) == fact) {
                        *f = fact.clone();
                    }
                }
                return true;
            }
            false
        });
        if known {
            // Said again: still true.
            self.touch(&fact);
            return None;
        }
        // A change: the old line becomes the past.
        if let Some(old) = replaces.and_then(|r| self.find_line(&r)) {
            if self.change_line(&old, Some(&fact), true).is_some() {
                crate::log!("memory: remembered {fact:?} (replaced)");
                return Some(fact);
            }
        }
        self.edit_profile(|sections| match sections.iter_mut().find(|(s, _)| *s == section) {
            Some((_, fs)) => fs.push(fact.clone()),
            None => sections.push((section.clone(), vec![fact.clone()])),
        });
        crate::log!("memory: remembered {fact:?}");
        Some(fact)
    }

    /// Memory cards updated after `after_secs` (oldest first).
    pub fn cards_since(&self, after_secs: u64) -> Vec<Card> {
        let mut cards: Vec<Card> = self.load_cards().into_iter().filter(|c| c.updated_at > after_secs).collect();
        cards.sort_by_key(|c| c.updated_at);
        cards
    }

    fn load_cards(&self) -> Vec<Card> {
        self.db.cards().iter().filter_map(|j| serde_json::from_str(j).ok()).collect()
    }

    /// Save a card and make it searchable (its title, tags, files and summary).
    fn store_card(&self, c: &Card) {
        if let Ok(j) = serde_json::to_string(c) {
            self.db.put_card(&c.id, c.updated_at, &j);
        }
        let text = format!("{}\n{}\n{}\n{}", c.title, c.tags.join(" "), c.refs.join(" "), c.summary);
        self.db.index(&c.id, &[crate::db::Piece { part: "card".into(), text }]);
    }

    /// True when `id` has no card yet, or its card is older than `turn_count` turns.
    pub fn needs_card(&self, id: &str, turn_count: usize) -> bool {
        !self.card(id).is_some_and(|c| c.turn_count >= turn_count)
    }

    pub fn put_card(&self, card: Card) {
        crate::log!("memory: card {:?} ({} turns)", card.title, card.turn_count);
        self.store_card(&card);
    }

    /// Forget a conversation: its text, card, facts, index rows and vectors.
    pub fn forget(&self, id: &str) {
        self.db.delete_conversation(id);
        self.embedder.reload(&self.db);
    }

    pub fn db(&self) -> &crate::db::Db {
        &self.db
    }

    /// Facts related to `query`, best first: full text and meaning merged by rank
    /// (as `recall`), facts that still hold ahead of ended ones.
    pub fn related_facts(&self, query: &str, limit: usize) -> Vec<crate::facts::Group> {
        const K: f64 = 60.0;
        if !crate::facts::enabled() {
            return Vec::new();
        }
        let mut score: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        let words = concepts(query);
        let mut by_meaning: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(q) = self.embedder.query(query) {
            for (rank, (id, sim)) in self.embedder.nearest_facts(&q, 30).into_iter().enumerate() {
                if sim < crate::facts::min_sim() {
                    break;
                }
                by_meaning.insert(id.clone());
                *score.entry(id).or_default() += 1.0 / (K + rank as f64);
            }
        }
        for (rank, (id, _)) in self.db.search_facts(&terms(query), 30).into_iter().enumerate() {
            // One shared word ("made", "thinking") is no sign of relevance: a fact found
            // only by its words must share two of the question's.
            if !by_meaning.contains(&id) && words.len() >= 2 {
                let Some(f) = id.strip_prefix("fact:").and_then(|x| x.parse().ok()).and_then(|x: i64| self.db.facts(&[x]).pop()) else { continue };
                if concepts(&f.search_text()).intersection(&words).count() < 2 {
                    continue;
                }
            }
            *score.entry(id).or_default() += 1.0 / (K + rank as f64);
        }
        let mut ranked: Vec<(f64, i64)> = score.into_iter().filter_map(|(k, s)| k.strip_prefix("fact:")?.parse().ok().map(|id| (s, id))).collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let ids: Vec<i64> = ranked.into_iter().take(limit * 3).map(|(_, id)| id).collect();
        // Each hit stands for its whole group (every telling of the same thing), once,
        // in the order of its best-ranked member.
        let mut roots: Vec<i64> = Vec::new();
        for f in self.db.facts(&ids) {
            if !roots.contains(&f.root()) {
                roots.push(f.root());
            }
        }
        let mut groups: Vec<crate::facts::Group> =
            roots.into_iter().map(|r| crate::facts::Group(self.db.group(r))).filter(|g| !g.0.is_empty()).collect();
        // Stable: relevance order within what still holds, then what ended.
        groups.sort_by_key(|g| !g.current());
        groups.truncate(limit);
        groups
    }

    /// Current facts very close in meaning (or sharing many words) to `text`: the
    /// candidates a new fact may repeat or update.
    pub fn similar_facts(&self, text: &str, min_sim: f32) -> Vec<crate::facts::Fact> {
        let mut ids: Vec<i64> = Vec::new();
        if let Some(q) = self.embedder.embed_passage(text) {
            ids.extend(
                self.embedder.nearest_facts(&q, 5).into_iter().filter(|(_, s)| *s >= min_sim).filter_map(|(k, _)| k.strip_prefix("fact:")?.parse::<i64>().ok()),
            );
        }
        for (k, _) in self.db.search_facts(&terms(text), 3) {
            if let Some(id) = k.strip_prefix("fact:").and_then(|x| x.parse().ok()) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        self.db.facts(&ids).into_iter().filter(|f| f.until.is_none()).take(5).collect()
    }

    /// Past conversations matching `query`, best first. Two searches merged by rank
    /// (reciprocal rank fusion): full text (words and CJK bigrams, BM25) over every
    /// turn and card, and meaning (local embeddings) when the model is ready; then a
    /// boost for the current workspace and a mild recency decay. With no usable
    /// terms ("what was I doing here?"), the latest conversations. `everywhere`
    /// lifts the workspace preference.
    pub fn recall(&self, query: &str, workspace: &str, everywhere: bool) -> Vec<Card> {
        const K: f64 = 60.0;
        let terms = terms(query);
        let mut score: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        for (rank, (conv, _)) in self.db.search_text(&terms, 30).into_iter().enumerate() {
            *score.entry(conv).or_default() += 1.0 / (K + rank as f64);
        }
        let mut by_meaning = 0;
        if let Some(q) = self.embedder.query(query) {
            for (rank, (conv, sim)) in self.embedder.nearest(&q, 30).into_iter().enumerate() {
                // Below this, bge-small-zh's matches are mostly unrelated.
                if sim < 0.55 {
                    break;
                }
                by_meaning += 1;
                *score.entry(conv).or_default() += 1.0 / (K + rank as f64);
            }
        }
        let now = crate::session::now_secs();
        let mut found: Vec<(f64, Card)> = if score.is_empty() {
            if !terms.is_empty() {
                return Vec::new();
            }
            self.load_cards().into_iter().map(|c| (1.0, c)).collect()
        } else {
            score.into_iter().filter_map(|(id, s)| self.card_or_conversation(&id).map(|c| (s, c))).collect()
        };
        for (s, c) in found.iter_mut() {
            let days = now.saturating_sub(c.updated_at) as f64 / 86400.0;
            *s /= 1.0 + days / 30.0;
            if !everywhere && !workspace.is_empty() && c.workspace == workspace {
                *s *= 1.5;
            }
        }
        found.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        crate::log!("memory: recall {query:?}: {} found ({by_meaning} by meaning)", found.len());
        found.into_iter().take(RECALL_LIMIT).map(|(_, c)| c).collect()
    }

    /// A conversation's card, or one made from the conversation itself when it has
    /// none yet (still open, or never carded).
    pub fn card_or_conversation(&self, id: &str) -> Option<Card> {
        if let Some(c) = self.card(id) {
            return Some(c);
        }
        let conv: crate::session::Conversation = serde_json::from_str(&self.db.conversation(id)?).ok()?;
        let first = conv.turns.first()?;
        Some(Card {
            id: conv.id.clone(),
            updated_at: conv.updated_at,
            app: conv.app_key.clone(),
            workspace: conv.workspace().unwrap_or_default(),
            title: conv.title.clone().unwrap_or_else(|| first.question.lines().next().unwrap_or_default().chars().take(40).collect()),
            summary: String::new(),
            tags: Vec::new(),
            refs: Vec::new(),
            turn_count: conv.turns.len(),
            transcript: conv
                .turns
                .iter()
                .map(|t| CardTurn { question: t.question.clone(), answer: t.answer.chars().take(CARD_ANSWER_CHARS).collect() })
                .collect(),
        })
    }

    pub fn card(&self, id: &str) -> Option<Card> {
        serde_json::from_str(&self.db.card(id)?).ok()
    }
}

/// The distinct words of a text, a word and its stem counted once (what "sharing two
/// words" means).
fn concepts(text: &str) -> std::collections::HashSet<String> {
    let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
    terms(text)
        .into_iter()
        .map(|t| if t.bytes().all(|b| b.is_ascii_alphabetic()) { stemmer.stem(&t).into_owned() } else { t })
        .collect()
}

/// Search terms: lowercase ASCII words (identifiers, file names, error codes kept
/// whole) and overlapping bigrams of CJK runs (Chinese has no spaces). Plain English
/// words also give their stem (Snowball), so "graduated" finds "graduate";
/// the word itself is kept too, so indexes made before stemming still match.
pub fn terms(query: &str) -> Vec<String> {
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
    const STOP: &[&str] = &[
        "之前", "上次", "那个", "什么", "怎么", "我们", "一下", "the", "what", "how", "a", "an", "and", "or", "of", "to", "in", "on",
        "at", "for", "with", "from", "by", "as", "is", "are", "was", "were", "be", "been", "do", "did", "does", "have", "has", "had",
        "my", "me", "you", "your", "it", "its", "this", "that", "these", "those", "which", "who", "when", "where", "any", "some",
        "can", "could", "would", "should", "will", "about", "if", "so", "not", "there", "their", "they", "them", "than", "then",
    ];
    out.retain(|t| !STOP.contains(&t.as_str()) && t.trim_matches(|c: char| c == '.' || c == '/' || c == '-').len() > 0);
    let stemmer = rust_stemmers::Stemmer::create(rust_stemmers::Algorithm::English);
    let stems: Vec<String> = out
        .iter()
        .filter(|t| t.len() >= 3 && t.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(|t| stemmer.stem(t).into_owned())
        .filter(|st| st.len() >= 3 && !out.contains(st))
        .collect();
    out.extend(stems);
    out.sort();
    out.dedup();
    out
}

fn parse_profile(text: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = SECTIONS.iter().map(|s| (s.to_string(), Vec::new())).collect();
    let mut current = DEFAULT_SECTION.to_string();
    for line in text.lines().map(str::trim) {
        if let Some(h) = line.strip_prefix("## ") {
            current = h.trim().to_string();
            if !sections.iter().any(|(s, _)| *s == current) {
                sections.push((current.clone(), Vec::new()));
            }
        } else if let Some(f) = line.strip_prefix("- ") {
            let f = f.trim();
            if !f.is_empty() {
                sections.iter_mut().find(|(s, _)| *s == current).expect("section").1.push(f.to_string());
            }
        }
    }
    sections
}

fn render_profile(sections: &[(String, Vec<String>)]) -> String {
    let mut s = String::from(PROFILE_HEAD);
    for (name, facts) in sections {
        s += &format!("\n## {name}\n");
        for f in facts {
            s += &format!("- {f}\n");
        }
    }
    s
}

/// The recall tool's answer for the model: matching cards, briefly.
pub fn recall_result(cards: &[Card]) -> String {
    if cards.is_empty() {
        return "没有找到相关的过往对话。".into();
    }
    let mut s = String::new();
    for c in cards {
        s += &format!(
            "[{}] {}（{}，{}，{}）\n{}\n",
            c.id,
            c.title,
            day(c.updated_at),
            ago(c.updated_at),
            if c.workspace.is_empty() { c.app.clone() } else { c.workspace.clone() },
            c.summary
        );
        if !c.refs.is_empty() {
            s += &format!("涉及：{}\n", c.refs.join("、"));
        }
        s.push('\n');
    }
    s += "这些是当时的情况，可能已经变了；和用户档案冲突时以档案为准。需要某段对话的原文时，用 recall 的 id 参数取回。";
    s
}

/// A card's full (trimmed) transcript for the model.
pub fn transcript_result(card: &Card) -> String {
    let mut s = format!("{}（{}，{}；当时的情况，可能已经变了）\n\n", card.title, day(card.updated_at), ago(card.updated_at));
    for t in &card.transcript {
        s += &format!("用户：{}\n助手：{}\n\n", t.question, t.answer);
    }
    s
}

fn local(secs: u64, fmt: &str) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0).map(|d| d.with_timezone(&chrono::Local).format(fmt).to_string()).unwrap_or_default()
}

/// "2026-09-12"
pub fn day(secs: u64) -> String {
    local(secs, "%Y-%m-%d")
}

/// "2026-09"
pub fn month(secs: u64) -> String {
    local(secs, "%Y-%m")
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
                "description": "马上把用户让你记住的事存进长期记忆：用户说“记住…”“以后都…”，或者直接告诉你关于他自己的事（身份、专业、在做的项目、偏好、习惯、常用工具）。\
从对话里间接看出来的（比如从他问的问题推测他的职业）不用你存，后台会定期整理。\
不要存电脑环境、系统信息、目录、命令结果和一次性任务细节。\
用户的情况变了（换了工作、换了工具、改了习惯），存新的事实并用 replaces 指出被取代的旧条目，旧的会作为过往保留。\
用户说档案里某条仍然成立时，把那条原文再存一次（刷新它的时间）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "fact": {"type": "string", "description": "一句话的事实，第三人称或无主语，例如“回答默认用中文，结论先行”"},
                        "section": {"type": "string", "enum": SECTIONS, "description": "放进哪一栏（默认 偏好习惯）"},
                        "replaces": {"type": "string", "description": "被这条新事实取代的旧记忆原文（可选）"}
                    },
                    "required": ["fact"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "forget_fact",
                "description": "把长期记忆（用户档案）里的一条拿掉。用户说某件事结束了、不再成立、但没有新情况可替代（项目做完了、不再用某个工具）时 ended=true，它会作为过往保留；\
用户说记错了、或让你忘掉它时 ended=false，彻底删除（过往里也删）。有新情况替代旧条目时改用 remember 的 replaces。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "fact": {"type": "string", "description": "档案里那条的原文"},
                        "ended": {"type": "boolean", "description": "true：曾经成立、现在结束了；false：记错了或要忘掉"}
                    },
                    "required": ["fact", "ended"]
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

/// A conversation as the card prompt reads it.
pub fn card_text(conv: &crate::session::Conversation, workspace: &str) -> String {
    let when = if crate::facts::enabled() { format!("时间：{}\n", local(conv.updated_at, "%Y-%m-%d %H:%M（%a）")) } else { String::new() };
    let mut text = format!("{when}应用：{}\n工作区：{}\n\n", conv.app_key, if workspace.is_empty() { "未知" } else { workspace });
    for t in &conv.turns {
        let answer: String = t.answer.chars().take(2000).collect();
        text += &format!("用户：{}\n", t.question);
        for st in t.steps.iter().filter(|st| st.kind == "tool") {
            text += &format!("  [agent] {}\n", st.text);
        }
        text += &format!("助手：{answer}\n\n");
    }
    text
}

/// Prompt asking a cheap model to card a finished conversation.
pub fn card_prompt(transcript: &str) -> Vec<Value> {
    vec![
        json!({"role": "system", "content": format!("你给用户和桌面助手的一段对话写档案卡片，供以后检索。只输出 JSON 对象：\
{{\"title\": 不超过 20 字的标题, \"summary\": 2-4 句话：用户在做什么、问了什么、结论或解决办法、是否解决, \
\"tags\": 3-6 个检索关键词（专有名词、技术、报错码）, \"refs\": 对话涉及的文件路径、文件夹、URL（原样，没有就空数组）{}}}",
            if crate::facts::enabled() {
                format!(", {}", crate::facts::EXTRACT.replace("\"facts\": ", "\"facts\": [{\"text\", \"entities\", \"happened\", \"kind\"}]："))
            } else {
                String::new()
            }
        )}),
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
        format!(
            "<user_profile>\n关于用户（长期记忆）：\n{profile}\
这是用户现在的情况。过往对话里的说法可能已经过时，和这里冲突时以这里为准；标着“可能已变”的不要当成确定的事来说；“过往”里的只在聊到时作为背景。\n</user_profile>"
        )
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
    fn english_words_share_a_stem() {
        // Inflections meet (derivations like subscribe/subscription do not: Snowball).
        let shared = |x: &str, y: &str| terms(x).iter().any(|t| terms(y).contains(t));
        assert!(shared("my colleagues at work", "a colleague's going-away party"));
        assert!(shared("What degree did I graduate with?", "Graduated with a Business Administration degree"));
        let a = terms("How many magazine subscriptions do I currently have?");
        assert!(!a.contains(&"do".to_string()) && !a.contains(&"have".to_string()));
        // Identifiers are not stemmed.
        assert!(terms("pnpm tauri dev E0425").contains(&"e0425".to_string()));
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
        let m = Memory::new(dir.clone(), crate::db::temp("memory"), std::sync::Arc::new(crate::embed::Embedder::new(dir.join("models"))));
        m.remember("包管理器用 npm", None, Some("工具链"));
        m.remember("包管理器用 pnpm", Some("包管理器用 npm"), None);
        m.remember("物理方向博士生", None, Some("身份背景"));
        let p = m.profile();
        assert!(p.starts_with("身份背景：\n- 物理方向博士生\n工具链：\n- 包管理器用 pnpm\n过往（已经不成立，只作背景）：\n- 包管理器用 npm（"), "{p}");
        assert!(p.contains("后来：包管理器用 pnpm"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ended_facts_become_history_and_wrong_ones_vanish() {
        let dir = std::env::temp_dir().join(format!("rikka-mem-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = Memory::new(dir.clone(), crate::db::temp("memory2"), std::sync::Arc::new(crate::embed::Embedder::new(dir.join("models"))));
        m.remember("在写 ARPES 数据处理脚本", None, Some("在做的事"));
        m.remember("住在北京", None, Some("身份背景"));
        assert!(m.stale().is_empty());
        // A month and more of silence.
        m.update_meta("在写 ARPES 数据处理脚本", |x| x.last_seen -= 40 * 86400);
        assert_eq!(m.stale().len(), 1);
        assert!(m.profile().contains("40 天没提到，可能已变"));
        // Said again: fresh.
        assert!(m.remember("在写 ARPES 数据处理脚本", None, None).is_none());
        // Replaced, quoted with the prompt's note.
        m.remember("在写 ARPES 数据处理脚本 v2", Some("在写 ARPES 数据处理脚本（40 天没提到，可能已变）"), Some("在做的事"));
        assert!(!m.profile().contains("- 在写 ARPES 数据处理脚本\n"));
        m.remember("在写 ARPES 数据处理脚本", Some("在写 ARPES 数据处理脚本 v2"), Some("在做的事"));
        assert!(m.stale().is_empty());
        assert!(m.retire("ARPES 数据处理", true).is_some());
        assert!(m.profile().contains("过往"));
        assert!(m.retire("住在北京", false).is_some());
        assert!(m.retire("在写 ARPES 数据处理脚本", false).is_some(), "erasing the past too");
        assert!(m.retire("在写 ARPES 数据处理脚本 v2", false).is_some());
        assert_eq!(m.profile(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
