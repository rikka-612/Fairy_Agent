//! Opt-in speculative first proposal. Only a native adapter can mint the
//! document fingerprint. No cached coordinates, tool calls or approvals.
use crate::llm::{Outcome, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) fn enabled() -> bool {
    std::env::var("FAIRY_LIVE_PARALLEL").as_deref() == Ok("1")
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Source {
    pub pid: i64,
    pub window: i64,
    pub digest: String,
    pub name: String,
    pub declaration: Value,
    pub facts: String,
    #[serde(skip, default = "Instant::now")]
    pub at: Instant,
}
impl Source {
    pub fn current(&self) -> bool {
        self.at.elapsed() <= Duration::from_secs(30)
    }
    pub fn offer(&self) -> Value {
        json!({"name":self.name,"schema":self.declaration,"state":self.facts})
    }
    pub fn matches_window(&self, w: Option<super::WindowTarget>) -> bool {
        w.is_some_and(|w| w.pid == self.pid && w.id == self.window)
    }
    /// Agreement is strict JSON equality. No fuzzy comparison, string
    /// containment, action aliases, or mutation of model arguments.
    pub fn agree(&self, confirmation: &Value, candidate: &Value) -> Option<Opening> {
        if !self.current()
            || !confirmation.as_object().is_some_and(|o| !o.is_empty())
            || confirmation != candidate
            || confirmation.to_string().len() > 4096
        {
            return None;
        }
        Some(Opening {
            digest: self.digest.clone(),
            name: self.name.clone(),
            args: candidate.clone(),
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Opening {
    digest: String,
    name: String,
    args: Value,
}
impl Opening {
    /// Last gate, after re-observing the bound foreground window. The
    /// resulting call follows the same observer, approval and dispatch path.
    pub(super) fn consume(self, fresh: Option<&Source>, tools: &Value) -> Option<Outcome> {
        let source = fresh?;
        if !source.current()
            || source.digest != self.digest
            || source.name != self.name
            || !tools
                .as_array()?
                .iter()
                .any(|t| t["function"]["name"] == self.name)
        {
            return None;
        }
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Some(Outcome::Tools {
            calls: vec![ToolCall {
                id: format!(
                    "call_live_parallel_{}",
                    IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ),
                name: self.name,
                args: self.args.to_string(),
                ..Default::default()
            }],
            content: String::new(),
            reasoning: String::new(),
            response_items: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Source {
        Source {
            pid: 1,
            window: 2,
            digest: "capture-A".into(),
            name: "adjust".into(),
            declaration: json!({}),
            facts: "exposure 2".into(),
            at: Instant::now(),
        }
    }
    #[test]
    fn independent_proposals_must_agree_on_every_argument() {
        let s = scope();
        let a = json!({"changes":[{"level":3,"target":2}],"commit":true});
        let b = json!({"commit":true,"changes":[{"target":2,"level":3}]});
        assert!(s.agree(&a, &b).is_some());
        let ts = json!([{"function":{"name":"adjust"}}]);
        assert!(s.agree(&a, &b).unwrap().consume(Some(&s), &ts).is_some());
        for bad in [
            Value::Null,
            json!({}),
            json!({"changes":[{"level":3,"target":1}],"commit":true}),
            json!({"changes":[{"level":3,"target":2}],"commit":true,"extra":1}),
        ] {
            assert!(s.agree(&a, &bad).is_none());
        }
    }
    #[test]
    fn expired_changed_unbound_or_unavailable_never_replay() {
        let mut s = scope();
        let a = json!({"gain":10});
        let tools = json!([{"function":{"name":"adjust"}}]);
        assert!(!s.matches_window(None));
        assert!(!s.matches_window(Some(super::super::WindowTarget { pid: 1, id: 3 })));
        let draft = || s.agree(&a, &a).unwrap();
        let mut other = scope();
        other.digest = "capture-B".into();
        assert!(draft().consume(Some(&other), &tools).is_none());
        assert!(draft().consume(Some(&s), &json!([])).is_none());
        assert!(draft().consume(None, &tools).is_none());
        s.at -= Duration::from_secs(31);
        assert!(s.agree(&a, &a).is_none());
    }
}
