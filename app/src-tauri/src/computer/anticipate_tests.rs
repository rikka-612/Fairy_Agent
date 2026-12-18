use super::*;
fn call(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: "real".into(),
        name: name.into(),
        args: args.to_string(),
        extra_content: None,
    }
}
fn view(sid: u64) -> View {
    View {
        target: Target::Window(3, 17, "editor".into(), "Document".into()),
        sid,
        fields: vec![
            Field {
                id: 1,
                role: "Edit".into(),
                label: "First".into(),
                value: if sid > 1 { "A".into() } else { "".into() },
            },
            Field {
                id: if sid > 1 { 9 } else { 2 },
                role: "Edit".into(),
                label: "Second".into(),
                value: "".into(),
            },
        ],
    }
}
fn tools() -> Value {
    json!(
        [
            "ax_set_value",
            "observe",
            "read_text",
            "finish",
            "click",
            "run_steps"
        ]
        .map(|s| json!({"function":{"name":s}}))
    )
}
fn branch() -> Lane {
    let mut lane = Lane {
        enabled: true,
        view: Some(view(1)),
        ..Default::default()
    };
    let calls = [
        call("ax_set_value", json!({"ref_id":1,"value":"A"})),
        call("observe", json!({})),
    ];
    let msgs = vec![
        json!({"role":"user","content":"First A Second B"}),
        llm::tool_call_message(&calls, "", ""),
    ];
    let original = msgs.clone();
    lane.begin(&calls, &msgs, &tools(), |req| {
        assert_eq!(req.messages[..2], msgs);
        assert_eq!(req.messages.len(), 5);
        async {
            Outcome::Tools {
                calls: vec![call("read_text", json!({}))],
                content: "".into(),
                reasoning: "".into(),
                response_items: vec![],
            }
        }
    });
    assert_eq!(msgs, original);
    lane
}
pub(super) fn ready() -> Draft {
    let mut lane = branch();
    lane.record("ax_set_value", true);
    lane.update(view(2));
    lane.record("observe", true);
    lane.take(&tools(), "First A Second B").unwrap()
}
#[tokio::test]
async fn speculation_needs_success_freshness_and_unchanged_scope() {
    for n in 0..5 {
        let mut l = branch();
        l.record("ax_set_value", n != 0);
        let mut v = view(if n == 1 { 1 } else { 2 });
        if n == 2 {
            v.target = Target::Window(3, 18, "editor".into(), "Document".into())
        }
        l.update(v);
        if n != 4 {
            l.record(if n == 3 { "finish" } else { "observe" }, true);
        }
        assert!(l.take(&tools(), "goal").is_none());
    }
}
#[tokio::test]
async fn bind_rejects_side_effects_or_ambiguous_destination() {
    let mut d = ready();
    for n in [
        "finish",
        "send_hotkey",
        "run_steps",
        "click",
        "wait_for_user",
        "browser_open_url",
    ] {
        assert!(d.bind(&[call(n, json!({}))]).is_none())
    }
    assert!(
        d.bind(&[call("observe", json!({"app_name":"desktop"}))])
            .is_none()
    );
    let next = call(
        "ax_set_value",
        json!({"ref_id":2,"value":"B","snapshot_id":1}),
    );
    assert_eq!(
        d.bind(std::slice::from_ref(&next)).unwrap().json(),
        json!({"ref_id":9,"value":"B","snapshot_id":2})
    );
    d.after.fields[0].value = "wrong".into();
    assert!(d.bind(std::slice::from_ref(&next)).is_none());
    d.after.fields[0].value = "A".into();
    d.after.fields.push(d.after.fields[1].clone());
    assert!(d.bind(&[next]).is_none());
}
#[tokio::test]
async fn early_branch_has_no_authority_without_current_tool_permission() {
    let mut d = ready();
    d.tools = json!([]);
    assert!(d.resolve().await.is_none());
}
#[tokio::test]
async fn abort_on_task_drop() {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let mut lane = Lane {
        enabled: true,
        view: Some(view(1)),
        ..Default::default()
    };
    lane.begin(
        &[call("click", json!({}))],
        &[],
        &tools(),
        move |_| async move {
            let _hold = tx;
            std::future::pending::<Outcome>().await
        },
    );
    drop(lane);
    assert!(rx.await.is_err());
}
#[tokio::test]
async fn read_plan_is_ready_without_importing_future_actions() {
    let mut d = ready();
    let Some(Outcome::Tools {
        calls,
        content,
        response_items,
        ..
    }) = d.resolve().await
    else {
        panic!()
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "read_text");
    assert!(content.is_empty() && response_items.is_empty());
}

#[tokio::test]
async fn route_boundaries_are_distinct_even_when_both_channels_are_active() {
    let mut d = ready();
    d.tools
        .as_array_mut()
        .unwrap()
        .push(json!({"function":{"name":"browser_observe"}}));
    assert!(d.bind(&[call("browser_observe", json!({}))]).is_none());
    d.after.target = Target::Page("test".into(), "Page".into());
    d.ticket.before.target = d.after.target.clone();
    assert!(d.bind(&[call("observe", json!({}))]).is_none());
    assert!(d.bind(&[call("read_text", json!({}))]).is_none());
    assert!(d.bind(&[call("browser_observe", json!({}))]).is_some());
}
