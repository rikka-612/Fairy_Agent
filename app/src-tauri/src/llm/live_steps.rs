//! A single producer per selected Live model stream. The consumer can
//! always catch up from the latest complete prefix without buffering deltas.
use super::ToolCall;
use std::cell::RefCell;
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

tokio::task_local! {
    pub(crate) static FEED: RefCell<Feed>;
}

pub(crate) struct Feed {
    tx: watch::Sender<Vec<ToolCall>>,
    last_event: Option<Instant>,
}

pub(crate) fn channel() -> (RefCell<Feed>, watch::Receiver<Vec<ToolCall>>) {
    let (tx, rx) = watch::channel(Vec::new());
    (
        RefCell::new(Feed {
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
    FEED.try_with(|feed| !feed.borrow().tx.borrow().is_empty())
        .unwrap_or(false)
}

// Both APIs can interleave argument fragments. Only a contiguous prefix of
// complete calls can be executed in the model's order.
pub(super) fn accept(calls: &[ToolCall]) {
    let _ = FEED.try_with(|feed| {
        let feed = feed.borrow();
        let sent = feed.tx.borrow().len();
        let Some(rest) = calls.get(sent..) else { return };
        let ready = rest.iter().take_while(|c| {
            !c.id.is_empty() && !c.name.is_empty()
                && c.args.trim_end().ends_with('}') && c.json().is_object()
        }).count();
        if ready > 0 {
            feed.tx.send_replace(calls[..sent + ready].to_vec());
        }
    });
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

    #[tokio::test]
    async fn waits_for_complete_calls_in_order_across_interleaved_fragments() {
        let (feed, mut rx) = channel();
        FEED.scope(feed, async {
            let mut calls = [
                ToolCall { id:"a".into(), name:"type_text".into(), ..Default::default() },
                ToolCall { id:"b".into(), name:"right_click".into(), args:r#"{"name":"图片"}"#.into(), ..Default::default() },
                ToolCall { id:"c".into(), name:"observe".into(), ..Default::default() },
            ];
            let text = serde_json::json!({"text":"中文 \"} ],\\","other":[{"n":42}]}).to_string();
            for ch in text.chars() {
                assert!(!published());
                calls[0].args.push(ch);
                accept(&calls);
            }
            assert_eq!(rx.borrow_and_update().len(), 2);
            accept(&calls);
            assert!(!rx.has_changed().unwrap());
            calls[2].args = "{}".into();
            accept(&calls);
            assert_eq!(rx.borrow().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a","b","c"]);
        }).await;
    }

    #[tokio::test]
    async fn incomplete_identity_and_invalid_json_do_not_publish() {
        let (feed, _rx) = channel();
        FEED.scope(feed, async {
            for (id, name, args) in [("", "click", "{}"), ("a", "", "{}"), ("a", "click", "{x}"), ("a", "click", "[]")] {
                accept(&[ToolCall {id:id.into(), name:name.into(), args:args.into(), ..Default::default()}]);
                assert!(!published());
            }
        }).await;
    }
}
