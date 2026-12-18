use super::super::{Evidence, Lane, Mode, llm, race_with, review_wait};
use super::*;
use std::future::{pending, ready};

#[test]
fn adaptive_batches_quiet_progress_but_never_a_verified_receipt_or_retry() {
    let lane = Lane::new(Mode::parse("adaptive"), "review");
    assert!(lane.mode.routes() && lane.mode.is_parallel());
    assert!(!lane.ahead.enabled());
    assert_eq!(lane.mode.label(), "B8");
    let mut l = Ledger::new(true);
    l.action = 1;
    assert!(!l.checkpoint(0, false));
    assert!(l.checkpoint(0, true));
    l.action = 5;
    assert!(l.checkpoint(1, false));
    l.defers = 1;
    assert!(l.checkpoint(5, false));
}

#[test]
fn parallel_local_proof_resolves_only_an_unspecified_partial() {
    let mut l = Ledger::new(true);
    focus(&mut l, 20, "doc", "first", "ax_set_value");
    let f = frame(&l, 1);
    let r = f
        .parse(&verdict(&f, "partial", "confirmed", "修改"))
        .unwrap();
    l.objects.get_mut(&l.key).unwrap().native = true;
    assert!(l.review(Some((&f, &r)), done()).is_ok());
    let f = frame(&l, 2);
    let r = f.parse(&verdict(&f, "partial", "pending", "保存")).unwrap();
    assert!(l.review(Some((&f, &r)), done()).is_err());
}

#[test]
fn dispatch_is_mutation_scoped_and_keeps_valid_row_numbers() {
    let mut l = Ledger::new(true);
    let mut e = Evidence {
        source: Source::Window(1, 2),
        rows: vec![
            json!([0, "ui:button", "OK", "", 2]),
            json!([1, "readback", "", "body"]),
        ],
        verified: false,
    };
    focus(&mut l, 20, "doc", "first", "observe");
    assert!(!l.dispatch(&mut e));
    focus(&mut l, 20, "doc", "second", "ax_set_value");
    assert!(l.dispatch(&mut e));
    assert_eq!(e.rows[0][0], 0);
    assert_eq!(e.rows[0][1], "readback");
    assert!(!l.dispatch(&mut e));
    l.record("click", false, &json!({}), None);
    assert!(!l.dispatch(&mut e));
}
#[tokio::test]
async fn parallel_admits_progress_without_waiting_for_a_full_side_budget() {
    let mut l = Ledger::new(true);
    focus(&mut l, 20, "doc", "first", "ax_set_value");
    let f = frame(&l, 1);
    let (o, j) = tokio::time::timeout(
        std::time::Duration::from_millis(180),
        race_with(
            Mode::Parallel,
            &f,
            ready(next("observe")),
            pending(),
            None,
            review_wait,
        ),
    )
    .await
    .unwrap();
    assert!(o.is_some() && j.metrics["status"] == "late");
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn batch_receipt_uses_the_executor_grammar_and_does_not_mutate_plans() {
    for steps in [
        json!([{"set_value":{"ref_id":3,"value":"content"}},{"hotkey":{"keys":["ctrl","s"]}}]),
        json!([{"tool":"ax_set_value","args":{"ref_id":1,"value":"content"}},{"tool":"send_hotkey","args":{"modifiers":["mod"],"key":"S"}}]),
        json!([{"ax_set_value":{"ref_id":2,"value":"content"}},{"expect":[{"label":"saved"}]}]),
    ] {
        let plan = json!({"steps":steps});
        let original = plan.clone();
        assert_eq!(value("run_steps", &plan), Some(print("content")));
        assert_eq!(plan, original);
    }
}
#[cfg(any(target_os = "macos", windows))]
#[test]
fn multi_edit_unclear_or_sensitive_batches_cannot_mint_file_receipts() {
    for steps in [
        json!([{"tool":"set_value","args":{"value":"old"}},{"set_value":{"value":"new"}}]),
        json!([{"set_value":{"value":"hello"}},{"hotkey":{"keys":["ctrl","z"]}}]),
        json!([{"set_value":{"value":"hello"}},{"type_text":{"text":"world"}}]),
        json!([{"set_value":{"value":"password"}}]),
        json!([{"action":"set_value","value":"not a driver step"}]),
    ] {
        assert_eq!(value("run_steps", &json!({"steps":steps})), None);
    }
}
#[cfg(any(target_os = "macos", windows))]
#[test]
fn successful_batch_does_not_prove_persistence() {
    let mut l = Ledger::default();
    let name = format!(
        "b4-batch-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = test_temp_dir().join(&name);
    std::fs::File::create_new(&path).unwrap();
    l.bind(10, 20, path.clone());
    focus(&mut l, 20, &name, "old", "observe");
    l.begin();
    let plan = json!({"steps":[{"tool":"set_value","args":{"value":"new"}},{"hotkey":{"keys":["ctrl","s"]}}]});
    l.record("run_steps", true, &plan, None);
    assert_eq!(l.disk(), "unchanged");
    focus(&mut l, 20, &name, "new", "read_text");
    assert!(l.review(None, done()).is_err());
    std::fs::write(&path, "new").unwrap();
    assert_eq!(l.disk(), "matched");
    assert!(l.review(None, done()).is_ok());
    std::fs::remove_file(&path).unwrap();
}

fn done() -> Outcome {
    Outcome::Answer("done".into())
}
fn next(n: &str) -> Outcome {
    Outcome::Tools {
        calls: vec![llm::ToolCall {
            name: n.into(),
            args: "{}".into(),
            ..Default::default()
        }],
        content: String::new(),
        reasoning: String::new(),
        response_items: vec![],
    }
}
fn focus(l: &mut Ledger, win: i64, name: &str, text: &str, tool: &str) {
    l.begin();
    l.window(10, win, name, std::iter::once(print(text)));
    let view = Evidence {
        source: Source::Window(10, win),
        rows: vec![json!([0, "ui:edit", "label", text, 8])],
        verified: false,
    };
    l.record(tool, true, &json!({"value":text}), Some(&view));
}
fn frame(l: &Ledger, n: u64) -> Frame {
    Frame {
        source: Source::Window(10, 20),
        goal: "先检查，再修改并保存".into(),
        turn: n,
        verified: false,
        data: json!({"turn":n,"delivered":true,"last_action":"ax_set_value","progress":l.data(),
        "rows":[[0,"ui:edit","label","first",8],[1,"ui:edit","second","ok",9]]}),
    }
}
fn verdict(f: &Frame, status: &str, state: &str, goal: &str) -> String {
    json!({"status":status,"turn":f.turn,"confidence":98,"refs":[0],"findings":[{"goal":goal,"row":0,"state":state}],"undo_row":null}).to_string()
}
#[test]
fn b4_is_opt_in_and_does_not_bypass_review_in_a_batch() {
    let l = Lane::new(Mode::parse("evidence"), "save");
    assert_eq!(l.mode.label(), "B4");
    assert!(l.hold("finish", 1));
    assert!(!l.hold("finish", 0));
    assert!(!l.ahead.enabled());
    assert_eq!(Mode::parse("supervise").label(), "B3");
}
#[test]
fn scope_retains_observed_events_and_invalidates_only_affected_state() {
    let mut l = Ledger::default();
    focus(&mut l, 20, "A", "first", "observe");
    let f = frame(&l, 1);
    let r = f
        .parse(&verdict(&f, "partial", "observed", "先检查"))
        .unwrap();
    assert!(l.review(Some((&f, &r)), next("observe")).is_ok());
    let f = frame(&l, 2);
    let r = f
        .parse(&verdict(&f, "partial", "confirmed", "修改"))
        .unwrap();
    assert!(l.review(Some((&f, &r)), next("observe")).is_ok());
    focus(&mut l, 21, "B", "other", "observe");
    focus(&mut l, 21, "B", "altered", "ax_set_value");
    assert_eq!(l.facts().len(), 2);
    focus(&mut l, 20, "A", "first", "observe");
    focus(&mut l, 20, "*A", "different", "ax_set_value");
    assert_eq!(l.facts().len(), 1);
    assert_eq!(l.facts()[0][1], "先检查");
}
#[test]
fn stale_cross_scope_or_replayed_claim_cannot_close() {
    let mut l = Ledger::default();
    focus(&mut l, 20, "A", "first", "observe");
    let f = frame(&l, 1);
    let r = f
        .parse(&verdict(&f, "complete", "confirmed", "保存"))
        .unwrap();
    focus(&mut l, 21, "B", "other", "observe");
    assert!(l.review(Some((&f, &r)), done()).is_err());
    focus(&mut l, 20, "A", "first", "observe");
    let f = frame(&l, 2);
    let r = f.parse(&verdict(&f, "partial", "pending", "保存")).unwrap();
    assert!(l.review(Some((&f, &r)), next("read_text")).is_ok());
    assert!(l.review(Some((&f, &r)), done()).is_err());
}
#[test]
fn repeated_close_without_evidence_stops_instead_of_looping() {
    let mut l = Ledger::default();
    focus(&mut l, 20, "A", "first", "read_text");
    assert!(l.review(None, done()).is_err());
    assert!(!l.halt);
    assert!(l.review(None, done()).is_err());
    assert!(l.halt);
    assert_eq!(l.defers, 1);
}
#[test]
fn persistence_blocks_ui_only_success_and_rechecks_disk() {
    let mut l = Ledger::default();
    let name = format!(
        "b4-test-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let p = test_temp_dir().join(&name);
    std::fs::File::create_new(&p).unwrap();
    l.bind(10, 20, p.clone());
    assert_eq!(l.files.len(), 1);
    focus(&mut l, 20, &name, "old", "observe");
    focus(&mut l, 20, &name, "first", "ax_set_value");
    assert!(l.data()["ui_match"] == true && l.disk() == "unchanged");
    let f = frame(&l, 1);
    let r = f
        .parse(&verdict(&f, "complete", "confirmed", "保存"))
        .unwrap();
    assert!(l.review(Some((&f, &r)), done()).is_err());
    std::fs::write(&p, b"\xef\xbb\xbffirst").unwrap();
    assert_eq!(l.disk(), "matched");
    assert!(l.review(None, done()).is_ok());
    focus(&mut l, 21, "different", "first", "observe");
    assert!(l.review(None, done()).is_err());
    std::fs::remove_file(&p).unwrap();
}
#[test]
fn no_paths_from_untrusted_ui_and_no_excess_file_reads() {
    assert!(local_text(std::path::Path::new("../not-authorized")).is_none());
    let mut l = Ledger::default();
    focus(&mut l, 20, "C:\\test\\test.txt", "first", "observe");
    assert_eq!(l.disk(), "unbound");
    assert!(!l.data().to_string().contains("test.txt"));
    assert_eq!(print("\u{feff}a\r\nb"), print("a\nb"));
    assert_ne!(print("a\nb"), print("a\nb "));
}
#[test]
fn pending_persists_until_fresh_confirmation() {
    let mut l = Ledger::default();
    focus(&mut l, 20, "A", "first", "observe");
    let f = frame(&l, 1);
    let r = f.parse(&verdict(&f, "partial", "pending", "保存")).unwrap();
    assert!(l.review(Some((&f, &r)), done()).is_err());
    focus(&mut l, 20, "A", "first", "read_text");
    let f = frame(&l, 2);
    let r = f
        .parse(&verdict(&f, "complete", "confirmed", "保存"))
        .unwrap();
    assert!(l.review(Some((&f, &r)), done()).is_ok());
}
#[tokio::test]
async fn reads_do_not_wait_for_a_slow_side_and_a_verified_conflict_interrupts() {
    let mut l = Ledger::default();
    focus(&mut l, 20, "A", "first", "observe");
    let f = frame(&l, 1);
    let (out, j) = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        race_with(
            Mode::Evidence,
            &f,
            ready(next("read_text")),
            pending(),
            None,
            review_wait,
        ),
    )
    .await
    .unwrap();
    assert!(out.is_some());
    assert_eq!(j.metrics["status"], "late");
    let s = verdict(&f, "mismatch", "violated", "保存");
    let (out, j) = race_with(
        Mode::Evidence,
        &f,
        pending(),
        ready(Some(s)),
        None,
        review_wait,
    )
    .await;
    assert!(out.is_none());
    assert_eq!(j.metrics["interrupted"], true);
}
#[tokio::test]
async fn terminal_review_waits_and_rejects_malformed_references() {
    let l = Ledger::default();
    let f = frame(&l, 1);
    assert!(
        f.parse(&verdict(&f, "complete", "confirmed", "made up"))
            .is_none()
    );
    let s = verdict(&f, "complete", "confirmed", "保存");
    let (_, j) = race_with(
        Mode::Evidence,
        &f,
        ready(done()),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Some(s)
        },
        None,
        review_wait,
    )
    .await;
    assert!(j.report.is_some() && j.metrics["grace_ms"].as_u64().unwrap() >= 10);
}

fn test_temp_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir();
    // macOS exposes /var as a symlink. Keep production symlink checks intact.
    #[cfg(target_os = "macos")]
    let dir = dir.canonicalize().unwrap();
    dir
}
