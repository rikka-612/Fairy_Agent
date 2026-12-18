//! Optional redundant inference on *this* frame. Candidate futures cannot
//! reach the desktop. Only the selected Outcome goes to the normal evidence
//! checks, progress guards and executor. No speculation, no cross-turn state.
use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};

const READ: &[&str] = &[
    "observe",
    "list_windows",
    "list_apps",
    "browser_observe",
    "browser_read_text",
];

#[cfg(windows)]
pub(in crate::computer) fn initial_read(target: &str, tools: &Value) -> Option<Outcome> {
    // Only the host-supplied application name qualifies. Normal scope,
    // PID pinning, step accounting and cancellation happen in execute_loop.
    let name = target.trim();
    if name.is_empty()
        || name.len() > 192
        || name.chars().any(char::is_control)
        || crate::computer::is_desktop_name(name)
        || !tools
            .as_array()?
            .iter()
            .any(|t| t["function"]["name"] == "observe")
    {
        return None;
    }
    Some(Outcome::Tools {
        calls: vec![llm::ToolCall {
            id: "call_fairy_bound_read".into(),
            name: "observe".into(),
            args: json!({"app_name":name,"include_screenshot":false}).to_string(),
            ..Default::default()
        }],
        content: String::new(),
        reasoning: String::new(),
        response_items: vec![],
    })
}
fn opening(messages: &[Value], tools: &Value) -> bool {
    let Some(available) = tools.as_array() else {
        return false;
    };
    // Once a bound operation is available, a competing reader cannot
    // authorize it. Avoid duplicating large documents on those turns.
    if messages.len() == 4
        && messages[2]["role"] == "assistant"
        && messages[2]["tool_calls"][0]["id"] == "call_fairy_bound_read"
        && messages[3]["role"] == "tool"
        && messages[3]["tool_call_id"] == "call_fairy_bound_read"
    {
        return available.iter().any(|t| t["function"]["name"] == "observe")
            && !available.iter().any(|t| {
                matches!(
                    t["function"]["name"].as_str(),
                    Some(
                        "document_replace"
                            | "illustrator_update"
                            | "photoshop_update"
                            | "word_update"
                            | "pdf_pages"
                            | "editor_patch"
                            | "sheet_update"
                            | "folder_copy"
                            | "slides_update"
                            | "editor_update"
                            | "form_fill"
                    )
                )
            });
    }
    messages
        .iter()
        .all(|m| matches!(m["role"].as_str(), Some("system" | "user" | "developer")))
        && tools.as_array().is_some_and(|items| {
            items.iter().any(|v| {
                v["function"]["name"]
                    .as_str()
                    .is_some_and(|n| READ.contains(&n))
            })
        })
}

fn read_only(output: &Outcome, tools: &Value) -> bool {
    let Outcome::Tools { calls, .. } = output else {
        return false;
    };
    (1..=4).contains(&calls.len())
        && calls.iter().all(|call| {
            READ.contains(&call.name.as_str())
                && call.json().is_object()
                && tools
                    .as_array()
                    .is_some_and(|items| items.iter().any(|v| v["function"]["name"] == call.name))
        })
}
async fn choose<F: Future<Output = Outcome>>(tools: &Value, requests: [F; 3]) -> (usize, Outcome) {
    let mut pending = FuturesUnordered::new();
    for (idx, request) in requests.into_iter().enumerate() {
        pending.push(async move { (idx, request.await) });
    }
    while let Some((idx, out)) = pending.next().await {
        if (idx == 0 && !matches!(&out, Outcome::Failed)) || read_only(&out, tools) {
            return (idx, out);
        }
    }
    (0, Outcome::Failed)
}
pub(super) async fn plan(
    st: &App,
    messages: Vec<Value>,
    tools: Value,
    sink: &Channel<crate::StreamEvent>,
    clients: Option<&[Llm; 2]>,
) -> Outcome {
    let Some(clients) = clients.filter(|_| opening(&messages, &tools)) else {
        return computer_step(st, messages, tools, sink).await;
    };
    // Preserve the same slot, policy, original context, tool order and cache prefix.
    // Never forward unselected streams as assistant output. Dropping FuturesUnordered
    // cancels the losing HTTP futures including when the observer interrupts the plan.
    let quiet = Channel::new(|_| Ok(()));
    let start = Instant::now();
    let mut cfg = st.turn_cfg.lock().unwrap().clone();
    cfg.agent_fallback_key = false;
    let effort = if Llm::chatgpt_ready() || cfg.agent_effort.trim().is_empty() {
        &cfg.computer_effort
    } else {
        &cfg.agent_effort
    };
    // Cloning Llm would share its cancellation generation, making the
    // second inference cancel the first. The two extras own distinct clients.
    let [left, right] = clients;
    let primary = computer_step(st, messages.clone(), tools.clone(), &quiet);
    let requests = [
        primary,
        Box::pin(left.stream_slot(
            &cfg,
            llm::Slot::Agent,
            effort,
            messages.clone(),
            Some(tools.clone()),
            &quiet,
        )),
        Box::pin(right.stream_slot(
            &cfg,
            llm::Slot::Agent,
            effort,
            messages,
            Some(tools.clone()),
            &quiet,
        )),
    ];
    let (index, result) = choose(&tools, requests).await;
    crate::log!(
        "computer planner: opening winner={} elapsed_ms={}",
        index,
        start.elapsed().as_millis()
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;
    fn output(name: &str, value: Value) -> Outcome {
        Outcome::Tools {
            calls: vec![llm::ToolCall {
                name: name.to_owned(),
                args: value.to_string(),
                ..Default::default()
            }],
            content: String::new(),
            reasoning: String::new(),
            response_items: vec![],
        }
    }
    fn tools() -> Value {
        json!([{"function":{"name":"observe"}},{"function":{"name":"document_replace"}},{"function":{"name":"finish"}}])
    }
    #[test]
    #[cfg(windows)]
    fn scoped_bootstrap_is_one_read_and_never_broadens_access() {
        let t = tools();
        for app in ["", "桌面", "screen", "bad\napp", "desktop"] {
            assert!(initial_read(app, &t).is_none());
        }
        assert!(initial_read("Designer", &json!([])).is_none());
        let Some(Outcome::Tools { calls, .. }) = initial_read("Designer", &t) else {
            panic!("missing read")
        };
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "observe");
        assert_eq!(
            calls[0].json(),
            json!({"app_name":"Designer","include_screenshot":false})
        );
        let msg = crate::llm::tool_call_message_with_items(&calls, "", "", &[]);
        let messages = vec![
            json!({"role":"system"}),
            json!({"role":"user"}),
            msg,
            json!({"role":"tool","tool_call_id":calls[0].id}),
        ];
        assert!(!opening(&messages, &t));
        assert!(opening(
            &messages,
            &json!([{"function":{"name":"observe"}}])
        ));
    }
    #[test]
    fn only_available_reads_can_outrun_primary() {
        let t = tools();
        for name in [
            "finish",
            "browser_observe",
            "document_replace",
            "type_text",
            "run_steps",
        ] {
            assert!(!read_only(&output(name, json!({})), &t));
        }
        assert!(read_only(&output("observe", json!({})), &t));
        assert!(opening(&[json!({"role":"user"})], &t));
        assert!(!opening(&[json!({"role":"tool"})], &t));
    }
    #[tokio::test]
    async fn backup_writes_never_accepted() {
        let write = || output("document_replace", json!({"text":"a","save":true}));
        let (_, out) = choose(
            &tools(),
            [ready(Outcome::Failed), ready(write()), ready(write())],
        )
        .await;
        assert!(matches!(out, Outcome::Failed));
    }
    #[tokio::test]
    async fn opening_drops_an_unfinished_primary() {
        async fn slow(k: usize) -> Outcome {
            if k != 1 {
                return std::future::pending().await;
            }
            output("observe", json!({"app_name":"Text editor"}))
        }
        let t = tools();
        let future = choose(&t, [slow(0), slow(1), slow(2)]);
        let (k, _) = tokio::time::timeout(Duration::from_secs(1), future)
            .await
            .unwrap();
        assert_eq!(k, 1);
    }
}
