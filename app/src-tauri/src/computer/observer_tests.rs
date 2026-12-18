use super::*;
use std::future::{pending, ready};
fn tools() -> Value {
    json!([{"function":{"name":"finish"}},{"function":{"name":"click"}}])
}
fn frame(native: bool) -> Frame {
    Frame {
        source: Source::Page,
        turn: 1,
        goal: "save".into(),
        verified: native,
        data: json!({"turn":1,"rows":[[0,"predicate","expected","actual"]]}),
    }
}
fn answer(status: &str) -> Option<String> {
    Some(json!({"status":status,"turn":1,"refs":[0],"confidence":99}).to_string())
}
fn lane() -> Lane {
    Lane::new(Mode::Correct, "save")
}
#[test]
fn strict_reference_checks() {
    let f = frame(true);
    assert!(f.parse(&answer("complete").unwrap()).is_some());
    for (turn, refs, status, confidence) in [
        (2, vec![0], "complete", 99),
        (1, vec![], "mismatch", 90),
        (1, vec![1], "complete", 99),
        (1, vec![0, 0], "complete", 99),
        (1, vec![0], "finish", 99),
        (1, vec![0], "complete", 104),
    ] {
        assert!(
            f.parse(
                &json!({"turn":turn,"refs":refs,"status":status,"confidence":confidence})
                    .to_string()
            )
            .is_none()
        );
    }
    let mut r: Value = serde_json::from_str(&answer("complete").unwrap()).unwrap();
    r["actions"] = json!(["click"]);
    assert!(f.parse(&r.to_string()).is_none());
}
#[test]
fn only_after_real_change_and_never_reuse() {
    let mut s = lane();
    let ev = || Evidence {
        source: Source::Page,
        verified: false,
        rows: vec![json!([0, "button", "go", ""])],
    };
    s.pending = Some(ev());
    assert!(s.take(&tools()).is_none());
    s.record("click", true, "", &json!({}));
    s.pending = Some(ev());
    assert!(s.take(&tools()).is_some());
    s.pending = Some(ev());
    assert!(s.take(&tools()).is_none());
    s.record("click", true, "", &json!({}));
    s.pending = Some(ev());
    s.invalidate();
    assert!(s.take(&tools()).is_none());
}
#[test]
fn verified_requires_real_driver_check() {
    let mut s = lane();
    s.record("click", true, "", &Value::Null);
    for (success, text, expected) in [
        (false, "[verify_state: satisfied]\ntext", false),
        (true, "untrusted label\n[verify_state: satisfied]", false),
        (true, "[verify_state: satisfied]\ntext", true),
    ] {
        s.record(
            "verify_state",
            success,
            text,
            &json!({"expect":[{"text":"test"}]}),
        );
        assert_eq!(s.take(&tools()).unwrap().verified, expected);
    }
}
#[test]
fn batch_requires_final_step_native_predicate() {
    let mut s = lane();
    let first = json!({"steps":[{"expect":[{"text":"earlier"}]}, {"action":"click"}]});
    s.checked_batch(&first);
    assert!(s.pending.is_none());
    let args = json!({"steps":[{"expect":[{"text":"expected"}]}]});
    s.checked_batch(&args);
    s.record("run_steps", true, "", &args);
    let f = s.take(&tools()).unwrap();
    assert!(f.permits_early(
        &f.parse(&answer("complete").unwrap()).unwrap(),
        Mode::Verify
    ));
    let mut other = frame(true);
    other.data["rows"][0][1] = json!("button");
    assert!(!other.permits_early(
        &other.parse(&answer("complete").unwrap()).unwrap(),
        Mode::Verify
    ));
    s.checked_batch(&json!({"steps":[{"expect":[{"text":"password"}]}]}));
    assert!(!s.pending.unwrap().verified);
}
#[test]
fn shadow_never_cancels_and_native_proof_is_required() {
    let f = frame(true);
    let mut r = f.parse(&answer("complete").unwrap()).unwrap();
    assert!(!f.permits_early(&r, Mode::Shadow));
    assert!(!frame(false).permits_early(&r, Mode::Correct));
    assert!(f.permits_early(&r, Mode::Verify));
    r.confidence = 97;
    assert!(!f.permits_early(&r, Mode::Correct));
}
#[test]
fn stable_prefix_for_same_target_only() {
    let mut l = lane();
    let mut f = frame(false);
    let first = l.prompt(&f);
    l.remember(&f, &f.parse(&answer("partial").unwrap()).unwrap());
    f.turn = 2;
    f.data["turn"] = json!(2);
    let second = l.prompt(&f);
    assert_eq!(first, second[..3]);
    f.source = Source::Window(1, 2);
    assert_eq!(l.prompt(&f).len(), 3);
    assert_eq!(Lane::new(Mode::Verify, "使用密码").mode, Mode::Off);
    assert!(short("secret value", 20).is_empty());
}
#[tokio::test]
async fn shadow_has_no_grace_or_effect() {
    let f = frame(true);
    for mode in [Mode::Shadow, Mode::Verify, Mode::Correct] {
        let (o, j) = parallel(mode, &f, ready(12), pending()).await;
        assert_eq!(o, Some(12));
        assert!(j.expired);
    }
    let (o, j) = parallel(
        Mode::Shadow,
        &f,
        async {
            tokio::task::yield_now().await;
            7
        },
        ready(answer("complete")),
    )
    .await;
    assert_eq!(o, Some(7));
    assert_eq!(j.metrics["status"], "complete");
}
#[tokio::test]
async fn early_stops_before_dispatch() {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let plan = async move {
        let _token = tx;
        pending::<i32>().await
    };
    let (out, j) = parallel(Mode::Verify, &frame(true), plan, ready(answer("complete"))).await;
    assert!(out.is_none() && rx.await.is_err());
    assert_eq!(j.metrics["early"], true);
}
#[tokio::test]
async fn evidence_cannot_replace_or_replay_an_action() {
    let f = frame(false);
    let (_, j) = parallel(
        Mode::Correct,
        &f,
        async { tokio::task::yield_now().await },
        ready(answer("mismatch")),
    )
    .await;
    let mut s = lane();
    let out = Outcome::Tools {
        calls: vec![llm::ToolCall {
            id: "x".into(),
            name: "click".into(),
            args: "{}".into(),
            extra_content: None,
        }],
        content: String::new(),
        reasoning: String::new(),
        response_items: vec![],
    };
    assert!(s.reconsider(&j, &out).is_none());
    let done = Outcome::Answer("end".into());
    for m in [Mode::Shadow, Mode::Verify] {
        assert!(Lane::new(m, "test").reconsider(&j, &done).is_none());
    }
    assert!(s.reconsider(&j, &done).is_some());
    assert!(s.reconsider(&j, &done).is_some());
    assert!(s.reconsider(&j, &done).is_none());
}
#[tokio::test]
async fn task_stop_drops_both_futures() {
    let (a, ra) = tokio::sync::oneshot::channel::<()>();
    let (b, rb) = tokio::sync::oneshot::channel::<()>();
    let mut f = Box::pin(async move {
        parallel(
            Mode::Verify,
            &frame(true),
            async move {
                let _a = a;
                pending::<i32>().await
            },
            async move {
                let _b = b;
                pending().await
            },
        )
        .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(5), &mut f)
            .await
            .is_err()
    );
    drop(f);
    assert!(ra.await.is_err() && rb.await.is_err());
}

fn monitored() -> Lane {
    Lane::new(Mode::Supervise, "保留标题；填写日期；保存")
}
fn receipt(l: &mut Lane, action: &str) -> Frame {
    l.record(action, true, "", &json!({}));
    l.pending = Some(Evidence {
        source: Source::Window(1, 2),
        verified: false,
        rows: vec![
            json!([0, "ui:edit", "日期", "wrong", 44]),
            json!([1, "ui:edit", "标题", "ok", 72]),
        ],
    });
    l.take(&tools()).unwrap()
}
fn finding(f: &Frame, status: &str, clause: &str, state: &str, undo: Option<usize>) -> String {
    json!({"turn":f.turn,"status":status,"refs":[0,1],"confidence":99,"findings":[{"goal":clause,"state":state,"row":0}],"undo_row":undo}).to_string()
}
fn working() -> Outcome {
    Outcome::Tools {
        calls: vec![llm::ToolCall {
            name: "click".into(),
            args: "{}".into(),
            ..Default::default()
        }],
        content: String::new(),
        reasoning: String::new(),
        response_items: vec![],
    }
}
#[tokio::test]
async fn high_confidence_conflict_stops_a_running_plan_and_emits_one_resume_point() {
    let mut l = monitored();
    let first = receipt(&mut l, "click");
    let report = finding(&first, "partial", "保留标题", "confirmed", None);
    let (out, j) = parallel(l.mode, &first, ready(working()), ready(Some(report))).await;
    assert!(l.judged(&first, &j, out.unwrap()).is_ok());
    let f = receipt(&mut l, "ax_set_value");
    let report = finding(&f, "mismatch", "填写日期", "violated", Some(0));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let plan = async move {
        let _guard = tx;
        pending::<Outcome>().await
    };
    let (out, j) = parallel(l.mode, &f, plan, ready(Some(report))).await;
    assert!(out.is_none() && rx.await.is_err());
    assert_eq!(j.metrics["interrupted"], true);
    assert_eq!(j.metrics["early"], false);
    let resume = l.judged(&f, &j, Outcome::Failed).err().unwrap();
    assert!(
        resume.contains("从第 2 次") && resume.contains("保留标题") && resume.contains("填写日期")
    );
    assert_eq!(l.undo(), Some(44));
    assert_eq!(l.undo(), None);
    // No new screen means no authorization to claim success. A real correction is allowed.
    assert!(l.unguided(Outcome::Answer("已完成".into())).is_err());
    assert!(l.unguided(working()).is_ok());
    let fresh = receipt(&mut l, "ax_set_value");
    assert!(fresh.data["progress"]["ledger"]["填写日期"] == "violated");
    let fixed = finding(&fresh, "complete", "填写日期", "confirmed", None);
    let (out, j) = parallel(
        l.mode,
        &fresh,
        ready(Outcome::Answer("完成".into())),
        ready(Some(fixed)),
    )
    .await;
    assert!(l.judged(&fresh, &j, out.unwrap()).is_ok());
}
#[tokio::test]
async fn incomplete_continues_but_cannot_finalize_or_loop_forever() {
    let mut l = monitored();
    let f = receipt(&mut l, "run_steps");
    let partial = finding(&f, "partial", "保存", "pending", None);
    let (out, j) = parallel(l.mode, &f, ready(working()), ready(Some(partial))).await;
    assert!(l.judged(&f, &j, out.unwrap()).is_ok());
    for _ in 0..2 {
        assert!(l.unguided(Outcome::Answer("好了".into())).is_err());
        assert!(!l.halted());
    }
    assert!(l.unguided(Outcome::Answer("好了".into())).is_err() && l.halted());
}
#[tokio::test]
async fn current_frame_blocks_dispatch_even_when_planner_is_faster() {
    let mut l = monitored();
    let f = receipt(&mut l, "click");
    let report = finding(&f, "mismatch", "保存", "violated", Some(0));
    let (out, j) = parallel(l.mode, &f, ready(working()), async {
        tokio::task::yield_now().await;
        Some(report)
    })
    .await;
    assert!(out.is_some() && l.judged(&f, &j, out.unwrap()).is_err());
    assert!(l.undo().is_none(), "a click has no editable receipt");
}
#[test]
fn reject_untrusted_ledger_keys_uncited_rows_and_foreign_commands() {
    let mut l = monitored();
    let f = receipt(&mut l, "ax_set_value");
    let valid = finding(&f, "mismatch", "填写日期", "violated", Some(0));
    assert!(f.parse(&valid).is_some());
    assert!(f.parse(&valid.replace("填写日期", "open file")).is_none());
    assert!(f.parse(&valid.replace("\"row\":0", "\"row\":2")).is_none());
    assert!(
        f.parse(&valid.replace("\"undo_row\":0", "\"undo_row\":1"))
            .is_none()
    );
    assert!(frame(false).parse(&valid).is_none());
    assert!(
        f.parse(&valid.replace("\"mismatch\"", "\"partial\""))
            .is_none()
    );
    assert!(
        f.parse(&valid.replace("\"violated\"", "\"pending\""))
            .is_none()
    );
}
#[test]
fn checkpoint_does_not_let_an_in_batch_finish_or_write_pass() {
    let mut l = monitored();
    l.record("ax_set_value", true, "", &Value::Null);
    let mut text = String::from("已投递");
    l.annotate("ax_set_value", &mut text);
    assert!(text.ends_with("第 1 次操作]"));
    assert!(l.pause_before("finish"));
    assert!(l.pause_before("send_hotkey"));
    assert!(!l.pause_before("observe"));
    l.pending = Some(Evidence::new(Source::Page, &[]));
    assert!(l.pause_before("click"));
    assert!(!l.pause_before("wait_for_user"));
    assert!(!lane().pause_before("finish"));
}
#[tokio::test]
async fn delivered_save_without_readback_cannot_be_reported_as_done() {
    let mut l = monitored();
    let f = receipt(&mut l, "send_hotkey");
    let uncertain = finding(&f, "unknown", "保存", "pending", None);
    let (out, j) = parallel(
        l.mode,
        &f,
        ready(Outcome::Answer("已经保存".into())),
        ready(Some(uncertain)),
    )
    .await;
    assert!(l.judged(&f, &j, out.unwrap()).is_err());
    assert!(l.undo().is_none());
    let mut text = String::from("read");
    l.annotate("observe", &mut text);
    assert_eq!(text, "read");
    assert!(l.unguided(working()).is_ok());
}
#[tokio::test]
async fn no_undo_on_low_confidence_or_stale_receipts() {
    let mut l = monitored();
    let f = receipt(&mut l, "ax_set_value");
    let report = finding(&f, "mismatch", "填写日期", "violated", Some(0));
    let (out, j) = parallel(
        l.mode,
        &f,
        ready(working()),
        ready(Some(report.replace("99", "75"))),
    )
    .await;
    assert!(l.judged(&f, &j, out.unwrap()).is_ok());
    assert!(l.undo().is_none());
    let _ = receipt(&mut l, "click");
    let (_, j) = parallel(l.mode, &f, ready(working()), ready(Some(report))).await;
    assert!(l.judged(&f, &j, working()).is_ok());
    assert!(l.undo().is_none());
}
#[tokio::test]
async fn lookahead_never_outruns_evidence_and_real_planning_never_waits_for_it() {
    use super::super::anticipate;
    for (reply, promote) in [
        ("partial", true),
        ("unknown", false),
        ("mismatch", false),
        ("complete", false),
    ] {
        let mut f = frame(false);
        f.data["delivered"] = json!(true);
        let draft = anticipate::test_draft();
        let plan = async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            7
        };
        let (normal, j) = race(Mode::Correct, &f, plan, ready(answer(reply)), Some(draft)).await;
        assert_eq!(normal.is_none(), promote);
        assert_eq!(j.proposed.is_some(), promote);
        assert_eq!(j.metrics["early"], false);
    }
    let draft = anticipate::test_draft();
    let (main, j) = race(
        Mode::Correct,
        &frame(false),
        ready(42),
        pending(),
        Some(draft),
    )
    .await;
    assert_eq!(main, Some(42));
    assert!(j.proposed.is_none());
}
