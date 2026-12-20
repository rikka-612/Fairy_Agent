//! A single producer per selected Live model stream. The consumer can
//! always catch up from the latest complete prefix without buffering deltas.
use super::ToolCall;
use serde_json::Value;
use std::cell::RefCell;
use tokio::sync::watch;

tokio::task_local! {
    pub(crate) static FEED: RefCell<Feed>;
}

pub(crate) struct Feed {
    parser: Parser,
    tx: watch::Sender<Option<Prefix>>,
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
        }),
        rx,
    )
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
