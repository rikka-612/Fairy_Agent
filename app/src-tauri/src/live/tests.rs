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
fn replace(s: &mut Session, old: usize, input: &str, requirement: &str) {
    let turn = s.hear("keyboard", input.into(), None).unwrap();
    let changes = json!({"task":1,"withdraw":[old],"add":[requirement]}).to_string();
    s.resolve_voice(turn.id, Ok(&changes));
}

fn phase(s: &Session, i: usize) -> Phase {
    s.view().tasks[i].phase
}

#[test]
fn direct_todo_survives_interruption_but_a_completed_turn_releases_it() {
    let mut s = Session::new(9, "PowerPoint".into());

    s.enqueue("在报告里放一张图".into()).unwrap();
    let first = s.poll().unwrap();
    replace(&mut s, 1, "改到最后一页", "在报告的最后一页放一张图");
    assert!(first.stop.load(Ordering::SeqCst));
    s.finish(first, Err("interrupted".into()));
    let second = s.poll().unwrap();
    let state = json!(second.checkpoint.todo);
    assert!(state.get("requests").is_none());
    assert_eq!(second.goal, "在报告的最后一页放一张图");
    assert_eq!(state["items"][0]["status"], "withdraw");
    second.checkpoint.todo.update(&json!({"done":[2]})).unwrap();
    s.finish(second, Ok("图片已添加到末页".into()));
    s.enqueue("找另一份文档".into()).unwrap();
    let third = s.poll().unwrap();
    assert_eq!(third.goal, "找另一份文档");
}

#[test]
fn incomplete_deliveries_keep_the_users_goal() {
    let (mut s, first) = begin();
    s.finish(first, Err("还缺出处".into()));
    assert_eq!(phase(&s, 0), Phase::Failed);
    assert_eq!(s.view().feedback, "还缺出处");
    let turn = s.hear("mic", "继续".into(), None).unwrap();
    s.resolve_voice(turn.id, Ok(r#"{"action":"resume"}"#));
    assert_eq!(s.poll().unwrap().goal, "编辑报告");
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
    replace(&mut s, 1, "改成蓝色", "报告改成蓝色");
    replace(&mut s, 2, "只把标题改成蓝色", "只把标题改成蓝色");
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
    assert_eq!(view.feedback, "报告已修改");
    let turn = s.hear("keyboard", "继续查找资料".into(), None).unwrap();
    s.resolve_voice(turn.id, Ok(r#"{"task":1,"add":["查找资料"]}"#));
    let next = s.poll().unwrap();
    assert_eq!(next.goal, "查找资料");
    assert!(s.view().tasks[0].steps.is_empty());
}


#[test]
fn interruption_keeps_progress_until_the_user_resumes() {
    let (mut s, mut run) = begin();
    run.checkpoint.record_reply("已校对第一节");
    let a = s.hear("mic", "暂停编辑，先查找资料".into(), None).unwrap();
    s.resolve_voice(a.id, Ok(r#"{"action":"pause","create":["查找资料"]}"#));
    s.step(&run.key, "旧操作回执", Some(true));
    s.finish(run, Err("已中断".into()));
    let next = s.poll().unwrap();
    assert_eq!(next.goal, "查找资料");
    assert_eq!(next.checkpoint.todo.other_tasks, ["编辑报告"]);
    assert!(!s.view().tasks[0].steps.iter().any(|x| x.contains("旧操作")));
    assert!(next.checkpoint.todo.update(&json!({"done":[2]})).is_err());
    next.checkpoint.todo.update(&json!({"done":[1]})).unwrap();
    s.finish(next, Ok("查到资料".into()));
    assert!(s.poll().is_none());
    let a = s.hear("mic", "继续编辑报告".into(), None).unwrap();
    s.resolve_voice(a.id, Ok(r#"{"action":"resume"}"#));
    let resumed = s.poll().unwrap();
    assert_eq!(resumed.goal, "编辑报告");
    assert_eq!(resumed.checkpoint.todo.task, 1);
    assert_eq!(resumed.checkpoint.todo.items.pending(), "编辑报告");
    resumed.checkpoint.todo.update(&json!({"done":[1]})).unwrap();
    s.finish(resumed, Ok("报告已完成".into()));
    assert!(s.poll().is_none());
    assert!(s.view().current.is_none());
}

#[test]
fn new_and_resumed_tasks_keep_their_own_target() {
    let (mut s, old) = begin();
    let input = s.hear("mic", "另开一个任务".into(), None).unwrap();
    s.resolve_voice(input.id, Ok(r#"{"create":["准备材料"],"order":[1,2],"reply":"好的"}"#));
    s.finish(old, Err("中断".into()));
    let new = s.poll().unwrap();
    assert_eq!(new.goal, "准备材料");
    s.enqueue("查资料".into()).unwrap();
    s.finish(new, Err("中断".into()));
    let other = s.poll().unwrap();
    other.checkpoint.todo.update(&json!({"done":[1]})).unwrap();
    s.finish(other, Ok("查完".into()));
    assert_eq!(s.view().order, ["2", "1"]);
    let input = s.hear("mic", "继续编辑报告".into(), None).unwrap();
    s.resolve_voice(input.id, Ok(r#"{"action":"resume","task":1}"#));
    assert_eq!(s.poll().unwrap().goal, "编辑报告");
    assert_eq!(s.view().order, ["1", "2"]);
}

#[test]
fn background_edit_and_reorder_keep_the_right_checkpoint() {
    let (mut s, old) = begin();
    s.enqueue("准备材料".into()).unwrap();
    s.finish(old, Err("中断".into()));
    let current = s.poll().unwrap();
    let turn = s.hear("mic", "报告加个摘要".into(), None).unwrap();
    s.resolve_voice(turn.id,Ok(r#"{"task":1,"add":["补充摘要"]}"#));
    assert_eq!(s.dispatch_ready(&current.key),Ok(true));
    let turn = s.hear("mic", "先写报告".into(), None).unwrap();
    s.resolve_voice(turn.id,Ok(r#"{"order":[1,2]}"#));
    assert!(current.stop.load(Ordering::SeqCst));
    s.finish(current,Err("中断".into()));
    let resumed = s.poll().unwrap();
    assert_eq!(resumed.goal,"编辑报告\n补充摘要");
    assert_eq!(s.view().order,["1","2"]);
}

#[test]
fn stopping_the_new_job_leaves_the_earlier_question_pending() {
    let (mut s, mut run) = begin();
    run.checkpoint.question = Some("用哪份报告？".into());
    s.finish(run, Ok("等待回复".into()));
    s.enqueue("查资料".into()).unwrap();
    let second = s.poll().unwrap();
    s.stop();
    s.finish(second, Err("已停止".into()));
    assert!(s.poll().is_none());
    assert_eq!(phase(&s, 0), Phase::Cancelled);
    assert_eq!(phase(&s, 1), Phase::Question);
    assert_eq!(s.view().question, "用哪份报告？");
}
