//! Evidence is checked against the displayed user turns and active observations.
//! Model summaries, old profile rows, window titles and search results are never user quotes.

use crate::companion::JournalEntry;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Said,
    Observed,
}

#[derive(Debug)]
pub struct Evidence {
    pub source: String,
    pub origin: Origin,
    pub text: String,
    pub at: u64,
    pub event: String,
}

pub fn key(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

fn meaningful(text: &str) -> bool {
    !key(text).is_empty() && text.trim().chars().count() >= 2
}

impl Evidence {
    pub fn said(source: &str, text: &str, at: u64, event: String) -> Self {
        Self { source: source.into(), origin: Origin::Said, text: text.into(), at, event }
    }

    pub fn observed(entry: &JournalEntry) -> Option<Self> {
        if entry.active_secs < 60 { return None; }
        // A generic browser title cannot establish what the user did on the page.
        let text = match entry.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None if entry.active_secs >= 180 => format!("使用{}", entry.app),
            _ => return None,
        };
        Some(Self {
            source: "desktop".into(), origin: Origin::Observed, text,
            at: entry.end_secs, event: format!("d:{}", entry.start_secs),
        })
    }

    pub fn contains(&self, quote: &str) -> bool {
        meaningful(quote) && self.text.contains(quote.trim())
    }
}

// Retain qualifiers and negation. A quote must start at a clause boundary, so
// clipping a third-party statement or a negated verb cannot manufacture a fact.
fn whole_clause(text: &str, quote: &str) -> bool {
    text.match_indices(quote).any(|(i, _)| {
        let left = text[..i].trim_end().chars().next_back();
        let right = text[i + quote.len()..].trim_start().chars().next();
        left.is_none_or(|c| !c.is_alphanumeric() && !"“‘「『\"'".contains(c))
            && right.is_none_or(|c| !c.is_alphanumeric())
    })
}

/// Require the fact itself, not just its subject, in a first-hand excerpt.
/// "在读 ARPES 论文" can confirm reading, never a profession or a liking.
pub fn direct<'a>(rows: &'a [Evidence], op: &Value, fact: &str) -> Option<&'a Evidence> {
    let quote = op["quote"].as_str()?.trim();
    let origin = match op["basis"].as_str()? {
        "said" => Origin::Said,
        "observed" => Origin::Observed,
        _ => return None,
    };
    let sources = op["evidence"].as_array()?;
    // Keep the source language and the entire claim. The reflection prompt
    // allows omitting the Chinese first-person subject in a profile bullet.
    let claim = |text: &str| name(text.trim_end_matches(['。', '.', '!', '！', '，', ',']));
    let quote_key = claim(quote);
    let fact_key = claim(fact);
    if !meaningful(fact) || (quote_key != fact_key && quote_key.strip_prefix('我') != Some(&fact_key)) {
        return None;
    }
    rows.iter().filter(|e| e.origin == origin && sources.iter().any(|id| id == &e.source)
        && e.contains(quote) && whole_clause(&e.text, quote)).max_by_key(|e| e.at)
}

#[cfg(test)]
mod evidence_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_direct_utterance_is_enough_but_not_a_report_or_guess() {
        let rows = [Evidence::said("main", "我喜欢陈奕迅", 1, "m1".into())];
        let mut op = json!({"basis":"said", "quote":"我喜欢陈奕迅", "evidence":["main"]});
        assert!(direct(&rows, &op, "喜欢陈奕迅").is_some());
        assert!(direct(&rows, &op, "常去演唱会").is_none());
        op["evidence"] = json!(["other"]);
        assert!(direct(&rows, &op, "喜欢陈奕迅").is_none());
        let rows = [Evidence::said("other", "朋友说我喜欢陈奕迅", 1, "c1".into())];
        assert!(direct(&rows, &op, "喜欢陈奕迅").is_none());
    }

    #[test]
    fn any_activity_can_be_grounded_without_an_action_dictionary() {
        for action in ["在为古籍做校勘", "Tuning a modular synth", "加工陶瓷釉料", "小説を推敲中", "在玩一款新游戏"] {
            let e = JournalEntry { active_secs: 90, summary: Some(action.into()), ..Default::default() };
            let op = json!({"basis":"observed","evidence":["desktop"],"quote":action});
            assert!(direct(&[Evidence::observed(&e).unwrap()], &op, action).is_some());
        }
        let rows = [Evidence::said("main", "我不喜欢跑步", 1, "m".into())];
        let op = json!({"basis":"said","evidence":["main"],"quote":"喜欢跑步"});
        assert!(direct(&rows, &op, "喜欢跑步").is_none());
    }

    #[test]
    fn observed_action_is_not_a_preference_or_job() {
        let mut e = JournalEntry {
            app: "Preview".into(), label: "我喜欢游戏".into(), duration_secs: 7200,
            summary: Some("在读 ARPES 论文".into()), ..Default::default()
        };
        assert!(Evidence::observed(&e).is_none());
        e.active_secs = 130;
        let rows = [Evidence::observed(&e).unwrap()];
        let mut op = json!({"basis":"observed","evidence":["desktop"],"quote":"在读 ARPES 论文"});
        assert!(direct(&rows, &op, "在读 ARPES 论文").is_some());
        assert!(direct(&rows, &op, "物理博士").is_none());
        op["quote"] = json!("我喜欢游戏");
        assert!(direct(&rows, &op, "喜欢游戏").is_none());
        e.summary = None;
        assert!(Evidence::observed(&e).is_none());
    }
}

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const DAY: u64 = 86_400;
const CAPACITY: usize = 96;
const RECENT_EVENTS: usize = 32;

// Keep punctuation significant: C, C++ and C# need independent histories.
fn name(s: &str) -> String {
    s.split_whitespace().collect::<String>().to_lowercase()
}

pub fn grounded_topic(rows: &[Evidence], topic: &str, proof: &str) -> bool {
    label(topic).is_some() && name(proof).contains(&name(topic)) && rows.iter().any(|e| e.contains(proof))
}

fn label(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty() && s.chars().count() <= 60 && s.chars().any(char::is_alphanumeric)
        && !s.contains(['\n', '\r', '<', '>', '/', '\\', '@'])).then_some(s)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Curious,
    Engaged,
    Declared,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Event {
    id: String,
    at: u64,
    kind: Kind,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Interest {
    topic: String,
    first: u64,
    last: u64,
    // An explicit preference survives inactivity. Activity alone never becomes a declaration.
    declared: bool,
    established: bool,
    focus: Vec<String>,
    recent: Vec<Event>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Book(BTreeMap<String, Interest>);

impl Interest {
    fn days(&self, now: u64) -> usize {
        self.recent.iter()
            .filter(|e| e.kind != Kind::Curious && now.saturating_sub(e.at) <= 30 * DAY)
            .filter_map(|e| chrono::DateTime::from_timestamp(e.at as i64, 0))
            .map(|t| t.with_timezone(&chrono::Local).date_naive())
            .collect::<std::collections::BTreeSet<_>>().len()
    }

    fn dormant(&self, now: u64) -> bool {
        now.saturating_sub(self.last) >= if self.declared || self.established { 30 } else { 7 } * DAY
    }

    fn stage(&self, now: u64) -> &'static str {
        if self.dormant(now) { "沉寂" }
        else if self.established { "持续" }
        else if self.declared || self.recent.iter().any(|e| e.kind == Kind::Engaged) { "近期投入" }
        else { "初次了解" }
    }

    fn description(&self, now: u64) -> String {
        let relation = if self.declared { "本人表达喜好" }
            else if self.established { "多次投入" } else { "有接触，喜好未明" };
        format!("{} · {} · {relation} · 近30天投入{}天 · {}天前 · {}",
            self.topic, self.stage(now), self.days(now), now.saturating_sub(self.last) / DAY, self.focus.join("、"))
    }

    fn record(&mut self, e: &Evidence, kind: Kind, focus: Option<&str>) -> bool {
        if self.recent.iter().any(|old| old.id == e.event) { return false; }
        self.first = if self.first == 0 { e.at } else { self.first.min(e.at) };
        self.last = self.last.max(e.at);
        self.declared |= kind == Kind::Declared;
        self.recent.push(Event { id: e.event.clone(), at: e.at, kind });
        self.recent.sort_by_key(|event| event.at);
        self.recent.drain(..self.recent.len().saturating_sub(RECENT_EVENTS));
        self.established |= self.days(self.last) >= 3;
        // Only retain a short, quoted aspect. No full conversation or window titles.
        if let Some(f) = focus.filter(|f| !self.focus.iter().any(|x| name(x) == name(f))) {
            if self.focus.len() == 4 { self.focus.remove(0); }
            self.focus.push(f.into());
        }
        true
    }
}

impl Book {
    pub fn get(&self, topic: &str) -> Option<&Interest> {
        self.0.get(&name(topic))
    }

    pub fn ingest(&mut self, proposals: &Value, rows: &[Evidence], now: u64) -> usize {
        let mut count = 0;
        for p in proposals.as_array().into_iter().flatten().take(16) {
            let Some(topic) = p["topic"].as_str().and_then(label) else { continue };
            let Some(quote) = p["quote"].as_str().map(str::trim) else { continue };
            let Some(e) = direct(rows, p, quote) else { continue };
            if e.at == 0 || e.at > now || !name(quote).contains(&name(topic)) { continue; }
            let kind = match p["kind"].as_str() {
                Some("declared") if e.origin == Origin::Said => Kind::Declared,
                Some("engaged") => Kind::Engaged,
                Some("curious") => Kind::Curious,
                _ => continue,
            };
            let focus = p["focus"].as_str().and_then(label)
                .filter(|f| quote.contains(f) && name(f) != name(topic));
            let item = self.0.entry(name(topic)).or_insert_with(|| Interest {
                topic: topic.into(), ..Default::default()
            });
            count += usize::from(item.record(e, kind, focus));
        }
        self.prune(now);
        count
    }

    fn prune(&mut self, now: u64) {
        self.0.retain(|_, i| i.established || i.declared || now.saturating_sub(i.last) < 60 * DAY);
        while self.0.len() > CAPACITY {
            let Some((key, _)) = self.0.iter().min_by_key(|(_, i)| (i.declared, i.established, i.last)) else { break };
            let id = key.clone();
            self.0.remove(&id);
        }
    }

    pub fn repeated(&self, topic: &str, now: u64) -> bool {
        self.get(topic).is_some_and(|i| i.days(now) >= 2)
    }

    pub fn context(&self, now: u64) -> String {
        let mut items: Vec<_> = self.0.values().collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.last));
        items.iter().take(16).map(|i| i.description(now)).collect::<Vec<_>>().join("\n")
    }

    // Runtime pacing only. Never rewrite a user's chosen interval.
    pub fn cadence(&self, topic: &str, automatic: bool, hours: u64, now: u64) -> u64 {
        let Some(i) = self.get(topic).filter(|_| automatic) else { return hours };
        if i.dormant(now) { hours.saturating_mul(4).min(336) }
        else if now.saturating_sub(i.last) >= 7 * DAY { hours.saturating_mul(2).min(336) }
        else { hours }
    }
}

pub const RULES: &str = r#"同时输出 interests 数组，记录近期兴趣和持续参与。任何领域、语言都用同一判断方式，按参与意图和具体行为判断，不凭领域、软件类别或停留时长猜喜好。每项格式：
{"topic":"证据中的主题原名","kind":"declared | engaged | curious","basis":"said | observed","evidence":["材料 id"],"quote":"本轮原文完整分句或活跃时的动作摘要","focus":"原文里具体在意的方面，可省略"}
declared 仅限本人主动明确表达的喜好；engaged 是实际投入、创作、研究、学习、参与；curious 是本人主动了解但尚未投入。被动接触、转述、示例、代办、一次性工具、私人敏感信息、自动化产生的活动不要写入。按每个独立事件记录，topic 与 focus 沿用证据中的词，优先复用已有主题名。新的主动参与也要给已有兴趣写记录。仅对长期稳定的事实另写 ops，勿把短期活动写成长期偏好。兴趣记录本身不代表要求联网。watches 或 explorations 的主题尽量复用 topic，把具体角度放在 keywords 或 context。"#;

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use serde_json::json;
    const T: u64 = 1_800_000_000;

    fn note(book: &mut Book, topic: &str, quote: &str, kind: &str, event: &str, at: u64) -> usize {
        let rows = [Evidence::said("main", quote, at, event.into())];
        let input = json!([{"topic":topic,"kind":kind,"basis":"said","quote":quote,
            "evidence":["main"],"focus":"framing"}]);
        book.ingest(&input, &rows, at)
    }

    #[test]
    fn one_observation_never_claims_a_like_and_replayed_events_do_not_count_twice() {
        let mut book = Book::default();
        let e = Evidence::observed(&JournalEntry {
            active_secs: 100, summary: Some("手工制作小提琴".into()), start_secs: T-200,
            end_secs: T, ..Default::default()
        }).unwrap();
        let mut v = json!([{"topic":"小提琴","quote":e.text,"kind":"declared","basis":"observed",
            "evidence":["desktop"],"focus":"不存在"}]);
        assert_eq!(book.ingest(&v, std::slice::from_ref(&e), T), 0);
        v[0]["kind"] = json!("engaged");
        assert_eq!(book.ingest(&v, std::slice::from_ref(&e), T), 1);
        assert_eq!(book.ingest(&v, &[e], T+DAY), 0);
        let i = book.get("小提琴").unwrap();
        assert!(!i.declared && i.focus.is_empty());
        assert!(!book.repeated("小提琴", T+DAY));
    }

    #[test]
    fn activity_lifecycle_is_topic_independent_and_survives_reload() {
        for topic in ["天体摄影", "弦乐四重奏", "Marathon training", "古籍", "言語学", "C++", "星布谷地"] {
            let mut book = Book::default();
            let text = format!("Learning {topic}");
            for (day, id) in [(0,"a"), (0,"b"), (1,"c"), (2,"d")] {
                assert_eq!(note(&mut book, topic, &text, "engaged", id, T+day*DAY), 1);
                assert_eq!(book.repeated(topic, T+day*DAY), day >= 1);
            }
            let mut book: Book = serde_json::from_str(&serde_json::to_string(&book).unwrap()).unwrap();
            assert_eq!(book.get(topic).unwrap().stage(T+2*DAY), "持续");
            assert_eq!(book.get(topic).unwrap().stage(T+50*DAY), "沉寂");
            assert_eq!(book.cadence(topic, true, 24, T+50*DAY), 96);
            assert_eq!(book.cadence(topic, false, 24, T+50*DAY), 24);
            note(&mut book, topic, &text, "engaged", "back", T+51*DAY);
            assert_eq!(book.cadence(topic, true, 24, T+51*DAY), 24);
            assert!(!book.get(topic).unwrap().declared);
        }
    }

    #[test]
    fn explicit_affinity_persists_but_one_off_curiosity_fades() {
        let mut book = Book::default();
        note(&mut book, "film", "I love film framing", "declared", "m", T);
        note(&mut book, "C#", "Tell me about C#", "curious", "n", T);
        assert!(book.get("C++").is_none());
        book.prune(T + 90 * DAY);
        let i = book.get("Film").unwrap();
        assert!(i.declared && i.dormant(T+90*DAY));
        assert_eq!(i.focus, ["framing"]);
        assert!(book.get("C#").is_none());
    }
}
