//! A single producer per selected Live model stream. The consumer can
//! always catch up from the latest complete prefix without buffering deltas.
use super::ToolCall;
use serde_json::Value;
use std::cell::RefCell;
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

tokio::task_local! {
    pub(crate) static FEED: RefCell<Feed>;
}

pub(crate) struct Feed {
    parser: Parser,
    tx: watch::Sender<Option<Prefix>>,
    last_event: Option<Instant>,
}

pub(crate) struct Prefix {
    pub call: ToolCall,
    pub has_next: bool,
}

pub(crate) fn channel() -> (RefCell<Feed>, watch::Receiver<Option<Prefix>>) {
    let (tx, rx) = watch::channel(None);
    (
        RefCell::new(Feed {
            parser: Parser::default(),
            tx,
            last_event: None,
        }),
        rx,
    )
}

// Count parsed model events, not SSE comments or TCP keepalives.
pub(super) fn received(started: std::time::Instant) {
    let _ = FEED.try_with(|feed| {
        if feed.borrow_mut().last_event.replace(Instant::now()).is_none() {
            crate::live::trace::transport("model_first_event", || {
                serde_json::json!({"elapsed_ms":started.elapsed().as_millis()})
            });
        }
    });
}

pub(crate) async fn with_idle_timeout<F: std::future::Future>(
    model: F,
    idle: Duration,
) -> Option<F::Output> {
    tokio::pin!(model);
    let mut deadline = Instant::now() + idle;
    loop {
        if let Ok(out) = tokio::time::timeout_at(deadline, &mut model).await {
            return Some(out);
        }
        // Only rearm on expiry, without a new timer for every token.
        let last = FEED.with(|feed| feed.borrow().last_event);
        deadline = last? + idle;
        if deadline <= Instant::now() {
            return None;
        }
    }
}

pub(super) fn active() -> bool {
    FEED.try_with(|_| ()).is_ok()
}

pub(super) fn published() -> bool {
    FEED.try_with(|feed| feed.borrow().tx.borrow().is_some())
        .unwrap_or(false)
}

pub(super) fn accept(index: usize, call: &ToolCall) {
    if index != 0 || call.name != "run_steps" || call.id.is_empty() {
        return;
    }
    let _ = FEED.try_with(|feed| {
        let mut feed = feed.borrow_mut();
        if let Some(prefix) = feed.parser.push(&call.args) {
            feed.tx.send_replace(Some(Prefix {
                call: ToolCall { args: prefix, ..call.clone() },
                has_next: !feed.parser.done,
            }));
        }
    });
}

#[derive(Default)]
struct Parser {
    read: usize,
    depth: usize,
    string: bool,
    escape: bool,
    in_steps: bool,
    done: bool,
}

// Track only structure between SSE events. serde validates each complete
// child and the enclosing header. Never synthesize a missing child delimiter.
impl Parser {
    fn push(&mut self, args: &str) -> Option<String> {
        if self.done || args.len() < self.read || args.len() > 512 * 1024 {
            self.done = true;
            return None;
        }
        let mut result = None;
        for &byte in &args.as_bytes()[self.read..] {
            let pos = self.read;
            self.read += 1;
            if self.string {
                if self.escape {
                    self.escape = false
                } else if byte == b'\\' {
                    self.escape = true
                } else if byte == b'"' {
                    self.string = false
                }
                continue;
            }
            if self.depth == 2 && self.in_steps && matches!(byte, b',' | b']') {
                let mut prefix = args[..pos].to_owned();
                prefix.push_str("]}");
                let Ok(value) = serde_json::from_str::<Value>(&prefix) else {
                    self.done = true;
                    break;
                };
                if !value["steps"].as_array().is_some_and(|list| {
                    !list.is_empty()
                        && list.len() <= 64
                        && list.last().is_some_and(Value::is_object)
                }) {
                    self.done = true;
                    break;
                }
                result = Some(prefix);
                if byte == b']' {
                    self.done = true;
                    break;
                }
            }
            match byte {
                b'"' => self.string = true,
                b'[' | b'{' => {
                    if self.depth == 1 && byte == b'[' {
                        let header = format!("{}null]}}", &args[..=pos]);
                        self.in_steps = serde_json::from_str::<Value>(&header).is_ok_and(|v| {
                            v["steps"]
                                .as_array()
                                .is_some_and(|a| a.len() == 1 && a[0].is_null())
                        });
                    }
                    self.depth += 1;
                }
                b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn times_out_before_and_during_a_stream() {
        let idle = Duration::from_millis(30);
        for partial in [false, true] {
            let (feed, _rx) = channel();
            let model = async {
                if partial {
                    received(std::time::Instant::now());
                }
                std::future::pending::<()>().await
            };
            assert_eq!(FEED.scope(feed, with_idle_timeout(model, idle)).await, None);
        }
    }

    #[tokio::test]
    async fn ongoing_output_can_exceed_the_idle_limit() {
        let (feed, _rx) = channel();
        let model = async {
            let start = std::time::Instant::now();
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                received(start);
            }
        };
        let timed = with_idle_timeout(model, Duration::from_millis(60));
        assert_eq!(FEED.scope(feed, timed).await, Some(()));
    }

    #[test]
    fn parses_only_whole_children_across_arbitrary_deltas() {
        let args=serde_json::json!({"plan":{"steps":[{}]},"steps":[{"tool":"write","args":{"a":"中文 \"} ],\\","b":[{"c":[1,2]}]}},{"tool":"save","args":{"path":{"$ref":"1.path"}}}],"on_success":{"summary":"ok"}}).to_string();
        let mut parser = Parser::default();
        let mut seen = Vec::new();
        for (i, c) in args.char_indices() {
            if let Some(prefix) = parser.push(&args[..i + c.len_utf8()]) {
                seen.push(
                    serde_json::from_str::<Value>(&prefix).unwrap()["steps"]
                        .as_array()
                        .unwrap()
                        .len(),
                );
            }
        }
        assert_eq!(seen, [1, 2]);
    }
    #[test]
    fn partial_strings_and_unrelated_arrays_do_not_publish() {
        for args in [
            r#"{"steps":[{"tool":"open","args":{"path":"abc"#,
            r#"{"plan":{"steps":[{},{}]},"other":[{}]}"#,
            r#"{"steps":[{"tool":"open","args":{foo}}, "#,
        ] {
            assert!(Parser::default().push(args).is_none());
        }
    }
}
