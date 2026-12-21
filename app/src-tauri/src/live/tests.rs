use super::*;
use serde_json::Value;
use session::Phase;
use std::sync::atomic::Ordering;

fn begin() -> (Session, Run) {
    let mut s = Session::new(7, "Writer".into());
    s.enqueue("编辑报告".into()).unwrap();
    let run = s.poll().unwrap();
    (s, run)
}
fn phase(s: &Session, i: usize) -> Phase {
    s.view().tasks[i].phase
}

#[test]
fn direct_todo_survives_interruption_but_a_completed_turn_releases_it() {
    let mut s = Session::new(9, "PowerPoint".into());

    s.enqueue("在报告里放一张图".into()).unwrap();
    let first = s.poll().unwrap();
    s.enqueue("改到最后一页".into()).unwrap();
    assert!(first.stop.load(Ordering::SeqCst));
    s.finish(first, Err("interrupted".into()));
    let mut second = s.poll().unwrap();
    let state = json!(second.checkpoint.todo);
    assert!(state.get("requests").is_none());
    assert_eq!(state["goal"], "改到最后一页");
    second.checkpoint.report = Some(Phase::Done);
    s.finish(second, Ok("图片已添加到末页".into()));
    s.enqueue("找另一份文档".into()).unwrap();
    let third = s.poll().unwrap();
    assert_eq!(json!(third.checkpoint.todo)["goal"], "找另一份文档");
}

#[test]
fn incomplete_deliveries_keep_the_users_goal() {
    for status in [Phase::Partial, Phase::Blocked] {
        let mut s = Session::new(9, "Writer".into());

        s.enqueue("给报告补上数据和出处".into()).unwrap();
        let mut first = s.poll().unwrap();
        first.checkpoint.report = Some(status);
        s.finish(first, Ok("还缺出处".into()));
        assert_eq!(phase(&s, 0), status);
        assert_eq!(s.view().feedback, "还缺出处");
        s.enqueue("查找出处并补全报告的数据和出处".into()).unwrap();
        let second = s.poll().unwrap();
        assert_eq!(json!(second.checkpoint.todo)["goal"], "查找出处并补全报告的数据和出处");
    }
}

fn ink_edit(v: Value) -> ink::Edit {
    serde_json::from_value(v).unwrap()
}
fn sample_ink() -> Value {
    json!({"op":"add","shape":{"kind":"arrow","points":[[90,200],[800,780]],"text":"仅作数据","color":"blue","pin":true}})
}
const FIRST: computer::WindowTarget = computer::WindowTarget { pid: 21, id: 41 };
const SECOND: computer::WindowTarget = computer::WindowTarget { pid: 21, id: 42 };

#[test]
fn ink_batch_is_atomic_and_ids_cannot_cross_windows() {
    let mut b = ink::Board::default();
    b.apply(Some(FIRST), vec![ink_edit(sample_ink())], true)
        .unwrap();
    let before = b.snapshot(Some(FIRST));
    assert!(
        b.apply(
            Some(SECOND),
            vec![ink_edit(json!({"op":"remove","id":"m1"}))],
            true
        )
        .is_err()
    );
    assert!(
        b.apply(
            Some(FIRST),
            vec![
                ink::Edit::Clear,
                ink_edit(json!({"op":"add","shape":{"kind":"box","points":[[0,0],[2000,20]]}}))
            ],
            false
        )
        .is_err()
    );
    assert_eq!(b.snapshot(Some(FIRST)), before);
    assert!(
        serde_json::from_value::<ink::Edit>(
            json!({"op":"add","shape":{"kind":"html","points":[[0,0]]}})
        )
        .is_err()
    );
    b.apply(Some(FIRST),vec![ink_edit(json!({"op":"replace","id":"m1","shape":{"kind":"list","points":[[5,16]],"text":"[x] ok"}}))],false).unwrap();
    assert_eq!(b.snapshot(Some(FIRST))["marks"][0]["kind"], "list");
    assert!(b.snapshot(Some(FIRST))["marks"][0]["until"].is_number());
    b.apply(
        Some(FIRST),
        vec![ink_edit(json!({"op":"pin","id":"m1"}))],
        true,
    )
    .unwrap();
    assert!(b.snapshot(Some(FIRST))["marks"][0]["until"].is_null());
}
#[test]
fn drawing_or_composing_holds_dispatch_without_terminating_live() {
    let (mut s, run) = begin();
    s.interactive = true;
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    s.interactive = false;
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    s.stop();
    assert!(s.dispatch_ready(&run.key).is_err());
    assert_eq!(s.view().session, 7);
}

#[test]
fn dispatch_rechecks_the_arrow_after_scrolling_and_keeps_notes() {
    let mut s = Session::new(3, "Writer".into());
    let note = ink_edit(
        json!({"op":"add","shape":{"kind":"list","points":[[50,90]],"pin":true,"text":"正文"}}),
    );
    s.board
        .apply(Some(FIRST), vec![ink_edit(sample_ink()), note], true)
        .unwrap();
    s.enqueue_at("移动圈中的对象".into(), Some(FIRST)).unwrap();
    let _run = s.poll().unwrap();
    s.board.scrolled(FIRST);
    assert_eq!(s.board.for_window(Some(FIRST)).len(), 1);
    assert_eq!(s.board.snapshot(Some(FIRST))["marks"][0]["kind"], "list");
}

#[test]
fn speech_detection_holds_the_executor_without_enqueuing_partial_text() {
    let (mut s, run) = begin();
    s.microphone = Some("first".into());
    s.speaking = true;
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    assert_eq!(s.view().pending, 0);
    assert!(s.poll().is_none());
    s.speaking = false;
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    s.stop();
    assert!(s.microphone.is_none());
    assert!(s.dispatch_ready(&run.key).is_err());
}

#[test]
fn default_session_serializes_corrections_and_ignores_stale_conclusions() {
    let (mut s, run) = begin();
    s.enqueue("改成蓝色".into()).unwrap();
    s.enqueue("只把标题改成蓝色".into()).unwrap();
    assert!(s.poll().is_none());
    assert!(s.dispatch_ready(&run.key).is_err());
    s.finish(run, Ok("已经完成".into()));
    let next = s.poll().unwrap();
    assert_eq!(next.goal, "只把标题改成蓝色");
    assert!(s.view().tasks[0].result.is_empty());
    s.stop();
    s.finish(next, Ok("late".into()));
    assert_eq!(phase(&s, 0), Phase::Cancelled);
}

#[test]
fn final_answer_closes_only_the_task_and_preserves_dialogue() {
    let (mut s, run) = begin();
    s.finish(run, Ok("报告已修改".into()));
    let view = s.view();
    assert_eq!(phase(&s, 0), Phase::Done);
    assert!(view.current.is_none());
    assert!(view.recent.back().unwrap().contains("报告已修改"));
    s.enqueue("查找资料".into()).unwrap();
    let next = s.poll().unwrap();
    assert_eq!(json!(next.checkpoint.todo)["goal"], "查找资料");
    assert!(s.view().tasks[0].steps.is_empty());
}

#[test]
fn recommendations_follow_the_current_intent_only() {
    let mut advice = super::ToolAdvice::default();
    let state = serde_json::json!({"todo":{"goal":"first"},"app":"A","tools":{"one":"","two":""}});
    let first = advice.refresh(state.clone()).unwrap();
    assert!(advice.refresh(state.clone()).is_none());
    first.send(vec!["one".into(), "two".into()]).unwrap();
    let mut next = state.clone();
    next["tools"] = serde_json::json!({"two":""});
    let second = advice.refresh(next.clone()).unwrap();
    assert_eq!(*advice.reply.as_ref().unwrap().borrow(), ["two"]);
    assert!(first.send(vec!["one".into()]).is_err());
    next["todo"]["goal"] = "changed".into();
    let third = advice.refresh(next.clone()).unwrap();
    assert!(second.send(vec!["two".into()]).is_err());
    assert!(advice.reply.as_ref().unwrap().borrow().is_empty());
    third.send(vec!["two".into()]).unwrap();
    next["app"] = "B".into();
    let _ = advice.refresh(next);
    assert!(advice.reply.unwrap().borrow().is_empty());
}
