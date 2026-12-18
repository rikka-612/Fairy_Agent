use super::*;
use std::future::{pending, ready};
use tokio::time::sleep;

const FRAME: Stamp = Stamp {
    task_run: 7,
    target: Target::Window { pid: 31, window: 18 },
    snapshot_id: 6,
    epoch: 9,
};
const Q: Question<'static> = Question { id: 12, target_description: "second section's address" };
const BUDGET: Budget = Budget {
    observer: Duration::from_millis(600),
    max_extra_wait: Duration::from_millis(40),
};
const MATCH: &str = r#"{"status":"located","ref_id":8}"#;

fn evidence() -> Evidence<'static> {
    Evidence { candidate_refs: &[3, 8], excerpt: "3 address · Billing / 8 address · Delivery", crop: None }
}

fn bind() -> Plan<&'static str> {
    Plan::Bind { question: Q.id, intent: "focus" }
}

fn candidate() -> Next<&'static str> {
    Next::Revalidate { stamp: FRAME, ref_id: 8, intent: "focus" }
}

async fn timed(p_ms: u64, o_ms: u64) -> (Next<&'static str>, Duration) {
    let (_owner, live) = watch::channel(Live::Current(FRAME));
    let start = Instant::now();
    let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| async move { sleep(Duration::from_millis(p_ms)).await; bind() },
        |_, _| async move { sleep(Duration::from_millis(o_ms)).await; Some(MATCH.into()) },
    ).await;
    (result.take(), start.elapsed())
}

#[tokio::test(start_paused = true)]
async fn models_overlap_in_both_arrival_orders() {
    assert_eq!(timed(450, 180).await, (candidate(), Duration::from_millis(450)));
    assert_eq!(timed(180, 205).await, (candidate(), Duration::from_millis(205)));
}

#[tokio::test(start_paused = true)]
async fn slow_observer_is_capped_from_both_start_and_planner_finish() {
    assert_eq!(timed(180, 500).await, (Next::Standard, Duration::from_millis(220)));
    assert_eq!(timed(590, 800).await, (Next::Standard, Duration::from_millis(600)));
    assert_eq!(timed(800, 900).await, (Next::Standard, Duration::from_millis(800)));
}

#[tokio::test(start_paused = true)]
async fn read_only_plan_never_waits_for_an_unneeded_answer() {
    let (_owner, live) = watch::channel(Live::Current(FRAME));
    let start = Instant::now();
    let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| ready(Plan::<()>::Inspect), |_, _| pending(),
    ).await;
    assert_eq!(result.take(), Next::Inspect);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test]
async fn no_query_or_no_evidence_starts_neither_lane() {
    for (q, data) in [(None, evidence()), (Some(Q), Evidence { excerpt: "", ..evidence() })] {
        let (_owner, live) = watch::channel(Live::Current(FRAME));
        let result = schedule(FRAME, live, q, data, BUDGET,
            |_| async { panic!("unexpected plan") }, |_, _| async { panic!("unexpected observation") },
        ).await;
        assert_eq!(result.take(), Next::<()>::Standard);
    }
}

#[tokio::test]
async fn no_model_can_invent_a_tool_or_a_target() {
    for reply in [
        r#"{"status":"located","ref_id":7}"#,
        r#"{"status":"located","ref_id":8,"action":"click"}"#,
        r#"{"status":"located","ref_id":8,"epoch":9}"#,
        r#"{"status":"unknown"}"#,
        r#"{"status":"done"}"#,
        "not json",
    ] {
        let (_owner, live) = watch::channel(Live::Current(FRAME));
        let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
            |_| ready(bind()), |_, _| ready(Some(reply.into())),
        ).await;
        assert_eq!(result.take(), Next::Standard);
    }
}

#[tokio::test]
async fn disagreement_and_duplicate_ids_cannot_bind() {
    let (_owner, live) = watch::channel(Live::Current(FRAME));
    let suggest = |_: Question<'_>, _: Evidence<'_>| ready(Some(MATCH.into()));
    let mismatch = schedule(FRAME, live.clone(), Some(Q), evidence(), BUDGET,
        |_| ready(Plan::Bind { question: 99, intent: "focus" }), suggest,
    ).await;
    assert_eq!(mismatch.take(), Next::Standard);
    let duplicate = Evidence { candidate_refs: &[8, 8], ..evidence() };
    let repeated = schedule(FRAME, live, Some(Q), duplicate, BUDGET,
        |_| ready(bind()), suggest,
    ).await;
    assert_eq!(repeated.take(), Next::Standard);
}

#[tokio::test]
async fn blocked_means_read_only() {
    let (_owner, live) = watch::channel(Live::Current(FRAME));
    let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| ready(bind()), |_, _| ready(Some(r#"{"status":"blocked"}"#.into())),
    ).await;
    assert_eq!(result.take(), Next::Inspect);
}

#[tokio::test(start_paused = true)]
async fn a_possible_effect_cannot_authorize_a_repeat_or_finish() {
    let (_owner, live) = watch::channel(Live::Current(FRAME));
    for (reference, expected) in [
        (8, Next::Verify { stamp: FRAME, ref_id: 8 }),
        (99, Next::Inspect),
    ] {
        let reply = serde_json::json!({"status": "possible_effect", "ref_id": reference});
        let result = schedule(FRAME, live.clone(), Some(Q), evidence(), BUDGET,
            |_| ready(Plan::Bind { question: Q.id, intent: "submit again" }),
            |_, _| ready(Some(reply.to_string())),
        ).await;
        assert_eq!(result.take(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn script_invalidation_drops_an_early_answer_while_the_planner_is_running() {
    let (owner, live) = watch::channel(Live::Current(FRAME));
    let run = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| async { sleep(Duration::from_secs(1)).await; bind() },
        |_, _| ready(Some(MATCH.into())),
    );
    let invalidate = async {
        sleep(Duration::from_millis(50)).await;
        owner.send_replace(Live::Current(Stamp { epoch: 10, ..FRAME }));
    };
    let start = Instant::now();
    let (result, _) = tokio::join!(run, invalidate);
    assert_eq!(result.take(), Next::Discard);
    assert_eq!(start.elapsed(), Duration::from_millis(50));
}

#[tokio::test(start_paused = true)]
async fn takeover_drops_both_model_calls() {
    struct Marker<'a>(&'a std::cell::Cell<u8>);
    impl Drop for Marker<'_> {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }
    let (owner, live) = watch::channel(Live::Current(FRAME));
    let dropped = std::cell::Cell::new(0);
    let run = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| async { let _guard = Marker(&dropped); pending::<Plan<()>>().await },
        |_, _| async { let _guard = Marker(&dropped); pending().await },
    );
    let cancel = async { sleep(Duration::from_millis(1)).await; owner.send_replace(Live::Stopped); };
    let (result, _) = tokio::join!(run, cancel);
    assert_eq!(result.take(), Next::Stop);
    assert_eq!(dropped.get(), 2);
}

#[tokio::test]
async fn invalidation_between_merge_and_dispatch_always_wins() {
    for changed in [
        Live::Invalidated,
        Live::Current(Stamp { epoch: 10, ..FRAME }),
        Live::Current(Stamp { snapshot_id: 7, ..FRAME }),
        Live::Current(Stamp { task_run: 8, ..FRAME }),
        Live::Current(Stamp { target: Target::Window { pid: 31, window: 19 }, ..FRAME }),
        Live::Current(Stamp { target: Target::Tab { session: 1, tab: 1, document: 2 }, ..FRAME }),
    ] {
        let (owner, live) = watch::channel(Live::Current(FRAME));
        let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
            |_| ready(bind()), |_, _| ready(Some(MATCH.into())),
        ).await;
        owner.send_replace(changed);
        assert_eq!(result.take(), Next::Discard);
    }
}

#[tokio::test]
async fn state_returning_to_old_value_does_not_revive_the_proposal() {
    let (owner, live) = watch::channel(Live::Current(FRAME));
    let result = schedule(FRAME, live, Some(Q), evidence(), BUDGET,
        |_| ready(bind()), |_, _| ready(Some(MATCH.into())),
    ).await;
    owner.send_replace(Live::Invalidated);
    owner.send_replace(Live::Current(FRAME));
    assert_eq!(result.take(), Next::Discard);
}
