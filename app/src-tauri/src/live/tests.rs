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
fn replace(s: &mut Session, input: &str, goal: &str) {
    let turn = s.hear("keyboard", input.into(), None).unwrap();
    s.resolve_voice(turn.id, Ok(&json!({"goal":goal}).to_string()));
}

#[test]
fn exiting_live_releases_the_model_and_the_next_session_has_fresh_context() {
    let mut host = Host::default();
    let first = host.open("编辑器".into());
    host.video = Some(Ok(settings::VideoKey { model: settings::Video::Qwen, secret: "test".into() }));
    host.session.as_mut().unwrap().enqueue("查看文稿".into()).unwrap();
    assert_eq!(host.open("桌面".into()).session, first.session);
    host.close(first.session).unwrap();
    assert!(host.video.is_none());
    let next = host.open("桌面".into());
    assert_ne!(next.session, first.session);
    assert!(next.objective.is_empty() && host.session.as_mut().unwrap().poll().is_none());
}

#[test]
fn corrected_goal_supersedes_the_old_request() {
    let mut s = Session::new(9, "PowerPoint".into());
    s.enqueue("在报告里放一张图".into()).unwrap();
    let first = s.poll().unwrap();
    replace(&mut s, "改到最后一页", "在报告的最后一页放一张图");
    assert!(first.stop.load(Ordering::SeqCst));
    s.finish(first, Err("interrupted".into()));
    let second = s.poll().unwrap();
    assert_eq!(second.goal, "在报告的最后一页放一张图");
    s.finish(second, Ok("图片已添加到末页".into()));
    assert_eq!(s.view().feedback,"图片已添加到末页");
    s.enqueue("找另一份文档".into()).unwrap();
    let third = s.poll().unwrap();
    assert_eq!(third.goal, "找另一份文档");
    assert!(!json!(s.view()).to_string().contains("图片已添加"));
}

#[test]
fn incomplete_deliveries_keep_the_users_goal() {
    let (mut s, first) = begin();
    s.finish(first, Err("还缺出处".into()));
    assert_eq!(s.view().phase, Some(Phase::Failed));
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
fn speech_alone_does_not_pause_the_writer_or_start_another_run() {
    let (mut s, run) = begin();
    s.microphone = Some("first".into());
    s.speaking = true;
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    assert!(!s.view().dispatch_held);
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
    replace(&mut s, "改成蓝色", "报告改成蓝色");
    replace(&mut s, "只把标题改成蓝色", "只把标题改成蓝色");
    assert!(s.poll().is_none());
    assert!(s.dispatch_ready(&run.key).is_err());
    s.finish(run, Ok("已经完成".into()));
    let next = s.poll().unwrap();
    assert_eq!(next.goal, "只把标题改成蓝色");
    assert!(s.view().result.is_empty());
    s.stop();
    s.finish(next, Ok("late".into()));
    assert_eq!(s.view().phase, Some(Phase::Cancelled));
}

#[test]
fn a_followup_uses_the_latest_dialogue_without_reopening_a_list() {
    let (mut s, mut run) = begin();
    run.checkpoint.question = Some("用哪份报告？".into());
    s.finish(run, Ok(String::new()));
    let turn = s.hear("keyboard", "就这份".into(), None).unwrap();
    assert_eq!(turn.context["waiting_for"], "用哪份报告？");
    assert_eq!(turn.context["goal"], "编辑报告");
    assert!(turn.context.get("other_tasks").is_none());
    s.resolve_voice(turn.id, Ok(r#"{"goal":"编辑当前窗口中的报告"}"#));
    let next = s.poll().unwrap();
    assert_eq!(next.goal, "编辑当前窗口中的报告");
    assert!(s.view().question.is_empty());
    s.finish(next, Ok("已编辑".into()));
    let view = s.view();
    assert_eq!(view.phase, Some(Phase::Done));
    assert_eq!(view.result, "已编辑");
    assert!(json!(view).get("tasks").is_none());
}
