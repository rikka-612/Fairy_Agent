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
    key(text).chars().count() >= 2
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
    let quote_key = key(quote);
    let fact_key = key(fact);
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
