//! Exercise actual session scheduling with an inert executor. The ignored
//! JSON-lines harness accepts model responses from the Windows evaluator.
use super::*;
use serde_json::Value;
use session::Phase;
use std::sync::atomic::Ordering;

fn send(s: &mut Session, msg: &str, p: Value) {
    s.enqueue(msg.into()).unwrap();
    let (req, run) = s.poll();
    assert!(run.is_none());
    let req = req.unwrap();
    assert_eq!(req.input["message"], msg);
    s.decided(req.id, Plan::parse(&p.to_string()));
}
fn doc(id: &str, description: &str) -> Value {
    json!({"id":id,"app":"Writer","objective":"整理手册","requirements":[description],
        "preserve":["保留正文"],"acceptance":[format!("核对{description}")]})
}
fn web() -> Value {
    json!({"id":"+weather","app":"Edge","objective":"查询周末天气","acceptance":["报告当地降水预报"]})
}
fn begin() -> (Session, Run) {
    let mut s = Session::new(7, "Writer".into());
    send(
        &mut s,
        "帮忙整一下那个手册",
        json!({"tasks":[doc("+doc","蓝色标题，28号")],"order":["+doc"]}),
    );
    assert_eq!(phase(&s, 0), Phase::Ready);
    let run = s.poll().1.unwrap();
    assert!(!run.goal.contains("整一下"));
    (s, run)
}
fn phase(s: &Session, i: usize) -> Phase {
    s.view().tasks[i].phase
}

#[test]
fn direct_todo_survives_interruption_but_a_completed_turn_releases_it() {
    let mut s = Session::new(9, "PowerPoint".into());
    s.direct = true;
    s.enqueue("在报告里放一张图".into()).unwrap();
    let first = s.poll().1.unwrap();
    s.enqueue("改到最后一页".into()).unwrap();
    assert!(first.stop.load(Ordering::SeqCst));
    s.finish(first, Err("interrupted".into()));
    let second = s.poll().1.unwrap();
    let state = json!(second.checkpoint.todo);
    assert_eq!(state["requests"], json!(["在报告里放一张图","改到最后一页"]));
    assert_eq!(state["goal"], "改到最后一页");
    assert_eq!(state["needs_revision"], true);
    s.finish(second, Ok("图片已添加到末页".into()));
    s.enqueue("找另一份文档".into()).unwrap();
    let third = s.poll().1.unwrap();
    assert_eq!(json!(third.checkpoint.todo)["requests"], json!(["找另一份文档"]));
}

#[test]
fn replies_and_incomplete_deliveries_keep_the_users_goal() {
    for status in [Phase::Partial, Phase::Blocked, Phase::Replied] {
        let mut s = Session::new(9, "Writer".into());
        s.direct = true;
        s.enqueue("给报告补上数据和出处".into()).unwrap();
        let mut first = s.poll().1.unwrap();
        first.checkpoint.report = Some(status);
        s.finish(first, Ok("还缺出处".into()));
        assert_eq!(phase(&s, 0), status);
        assert_eq!(s.view().feedback, "还缺出处");
        s.enqueue("你去查一下".into()).unwrap();
        let second = s.poll().1.unwrap();
        assert_eq!(json!(second.checkpoint.todo)["requests"], json!(["给报告补上数据和出处","你去查一下"]));
    }
}

#[test]
fn blocked_window_waits_and_continues_in_the_same_session() {
    let (mut s, mut run) = begin();
    run.checkpoint.blocked = Some("请切回原窗口后告诉我继续。".into());
    s.finish(run, Err("窗口不在前台".into()));
    assert_eq!(s.view().activity, session::Activity::Waiting);
    assert_eq!(phase(&s, 0), Phase::Paused);
    assert!(s.view().question.contains("切回"));
    assert!(s.poll().1.is_none());
    send(&mut s, "已经切回去了，继续吧", json!({"order":["work-1"]}));
    assert!(s.view().question.is_empty());
    assert!(s.poll().1.is_some());
    assert_eq!(s.view().session, 7);
}

#[test]
fn pending_words_hold_dispatch_without_classifying_or_stopping_the_plan() {
    let (mut s, run) = begin();
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    s.enqueue("进度怎样".into()).unwrap();
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    let first = s.poll().0.unwrap();
    s.enqueue("等等".into()).unwrap();
    s.decided(first.id, Plan::parse(r#"{"reply":"正在排版"}"#));
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    assert!(!run.stop.load(Ordering::SeqCst));
    let second = s.poll().0.unwrap();
    s.decided(second.id, Plan::parse(r#"{"order":[]}"#));
    assert!(s.dispatch_ready(&run.key).is_err());
    assert!(run.stop.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reply_releases_dispatch_and_explicit_exit_wakes_a_waiting_executor() {
    let (mut s, run) = begin();
    s.enqueue("排到哪了".into()).unwrap();
    let req = s.poll().0.unwrap();
    let service = Service::default();
    service.0.lock().unwrap().session = Some(s);
    let respond = async {
        tokio::task::yield_now().await;
        service
            .0
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .decided(req.id, Plan::parse(r#"{"reply":"开始排版了"}"#));
        service.1.notify_waiters();
    };
    let (res, _) = tokio::join!(service.wait_dispatch(&run.key), respond);
    assert!(res.is_ok());
    service
        .0
        .lock()
        .unwrap()
        .session
        .as_mut()
        .unwrap()
        .enqueue("等一下".into())
        .unwrap();
    let close = async {
        tokio::task::yield_now().await;
        service.0.lock().unwrap().close(7).unwrap();
        service.1.notify_waiters();
    };
    let (res, _) = tokio::join!(service.wait_dispatch(&run.key), close);
    assert!(res.is_err());
}

#[test]
fn no_input_classification_or_early_interruption() {
    let (mut s, run) = begin();
    s.step(&run.key, "排版", None);
    s.enqueue("暂停是不是会丢工作？".into()).unwrap();
    let r = s.poll().0.unwrap();
    assert_eq!(r.input["tasks"][0]["steps"][0], "进行中 排版");
    assert!(!run.stop.load(Ordering::SeqCst));
    s.decided(r.id, Plan::parse(r#"{"reply":"会保留进度。"}"#));
    assert!(!run.stop.load(Ordering::SeqCst));
    assert!(s.poll().1.is_none());
    assert!(Plan::parse(r#"{"intent":"pause"}"#).is_err());
}

#[test]
fn latest_brief_is_the_only_goal_even_when_old_completion_is_late() {
    let (mut s, run) = begin();
    s.enqueue("换大点，42".into()).unwrap();
    let a = s.poll().0.unwrap();
    s.enqueue("不不不，还是三十六".into()).unwrap();
    assert!(s.poll().0.is_none());
    s.decided(
        a.id,
        Plan::parse(&json!({"tasks":[doc("work-1","蓝色标题，42号")]}).to_string()),
    );
    assert!(run.stop.load(Ordering::SeqCst));
    let b = s.poll().0.unwrap();
    assert!(
        b.input["tasks"][0]["requirements"][0]
            .as_str()
            .unwrap()
            .contains("42")
    );
    s.finish(run, Ok("旧计划结果".into()));
    assert!(s.poll().1.is_none());
    s.decided(
        b.id,
        Plan::parse(&json!({"tasks":[doc("work-1","蓝色标题，36号")]}).to_string()),
    );
    let update = s.poll().1.unwrap();
    for v in ["蓝色", "36", "保留正文", "验收条件"] {
        assert!(update.goal.contains(v));
    }
    for v in ["28", "42", "不不不"] {
        assert!(!update.goal.contains(v));
    }
    assert!(s.view().tasks[0].result.is_empty());
}

#[test]
fn update_suspended_job_and_switch_back_in_one_request() {
    let (mut s, first) = begin();
    send(
        &mut s,
        "查天气",
        json!({"tasks":[web()],"order":["+weather"]}),
    );
    assert!(s.poll().1.is_none());
    s.finish(first, Ok("已中断".into()));
    let second = s.poll().1.unwrap();
    send(
        &mut s,
        "回到手册，换黑色",
        json!({"tasks":[doc("work-1","黑色标题，28号")],"order":["work-1"]}),
    );
    assert!(second.stop.load(Ordering::SeqCst));
    assert!(s.poll().1.is_none());
    s.finish(second, Ok("过期结果".into()));
    let resumed = s.poll().1.unwrap();
    assert_eq!(resumed.app, "Writer");
    assert!(resumed.goal.contains("黑色") && !resumed.goal.contains("蓝色"));
    assert_eq!(phase(&s, 1), Phase::Paused);
}

#[test]
fn multiple_updates_new_work_and_three_step_schedule_are_applied_atomically() {
    let (mut s, run) = begin();
    send(
        &mut s,
        "先查天气，另做说明，最后回到手册改成黑色",
        json!({"tasks":[web(),doc("+notes","说明用灰色"),doc("work-1","黑色标题")],
            "order":["+weather","+notes","work-1"],"reply":"我会按这个顺序处理。"}),
    );
    assert_eq!(s.view().order, ["work-2", "work-3", "work-1"]);
    assert_eq!(phase(&s, 0), Phase::Paused);
    assert_eq!(phase(&s, 1), Phase::Ready);
    s.finish(run, Err("退出".into()));
    for (id, word) in [("work-2", "天气"), ("work-3", "灰色")] {
        let r = s.poll().1.unwrap();
        assert_eq!(s.view().executing.as_deref(), Some(id));
        assert!(r.goal.contains(word));
        s.finish(r, Ok("完成".into()));
    }
    assert!(s.poll().1.unwrap().goal.contains("黑色"));
}

#[test]
fn editing_only_a_suspended_brief_does_not_stop_current_execution() {
    let (mut s, run) = begin();
    send(
        &mut s,
        "查天气",
        json!({"tasks":[web()],"order":["+weather","work-1"]}),
    );
    s.finish(run, Err("退出".into()));
    let side = s.poll().1.unwrap();
    send(
        &mut s,
        "等下记得换黑色",
        json!({"tasks":[doc("work-1","黑色标题")]}),
    );
    assert!(!side.stop.load(Ordering::SeqCst));
    s.finish(side, Ok("查询完成".into()));
    assert!(s.poll().1.unwrap().goal.contains("黑色"));
}

#[test]
fn invalid_late_reference_never_applies_part_of_a_plan() {
    for bad in [
        json!({"order":["+weather","work-404"],"tasks":[doc("work-1","黑色"),web()]}),
        json!({"order":["work-1","work-1"],"tasks":[doc("work-1","黑色")]}),
        json!({"retire":["work-1"],"order":["work-1"]}),
        json!({"tasks":[doc("work-1","黑色"),web()]}),
        json!({"tasks":[{"id":"work-404","app":"Else","objective":"X","acceptance":["done"]}]}),
        json!({"tasks":[{"id":"work-1","acceptance":[]}]}),
    ] {
        let (mut s, run) = begin();
        send(&mut s, "混合指令", bad);
        assert!(run.stop.load(Ordering::SeqCst));
        let v = s.view();
        assert_eq!(v.tasks.len(), 1);
        assert!(v.tasks[0].task.render().contains("蓝色"));
        assert!(!v.question.is_empty());
        assert!(v.order.is_empty());
    }
}

#[test]
fn revision_keeps_the_bound_document_and_allows_a_second_application() {
    let (mut s, run) = begin();
    send(&mut s, "从浏览器取图插入手册", json!({"tasks":[
        {"id":"work-1","app":"Chrome","objective":"手册配图","acceptance":["插图"]}
    ],"order":["work-1"]}));
    assert!(run.stop.load(Ordering::SeqCst));
    let view = s.view();
    assert_eq!(view.tasks[0].task.app, "Writer");
    assert!(view.tasks[0].task.render().contains("Chrome"));
}

#[test]
fn follow_up_question_leaves_current_execution_running() {
    let (mut s, run) = begin();
    send(&mut s, "我还要改另一个", json!({"ask":"改哪一段？"}));
    assert!(!run.stop.load(Ordering::SeqCst));
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    assert_eq!(s.view().feedback, "改哪一段？");
}

#[test]
fn manual_edits_wait_for_a_new_schedule() {
    let (mut s, run) = begin();
    send(
        &mut s,
        "我自己挪一下",
        json!({"order":[],"handoff":"由用户调整标题位置"}),
    );
    s.finish(run, Err("已停".into()));
    assert!(s.poll().1.is_none());
    send(&mut s, "在干嘛", json!({"reply":"等你调整位置。"}));
    assert_eq!(phase(&s, 0), Phase::Manual);
    send(&mut s, "好了", json!({"order":["work-1"]}));
    assert!(s.poll().1.unwrap().checkpoint.handoff.contains("标题位置"));
}

#[test]
fn executor_question_and_user_clarification_use_same_state() {
    let (mut s, mut run) = begin();
    run.checkpoint.question = Some("改哪个标题？".into());
    s.finish(run, Err("等待用户".into()));
    assert_eq!(phase(&s, 0), Phase::Question);
    send(&mut s, "那个", json!({"ask":"请说明对象和方向。"}));
    assert!(s.poll().1.is_none());
    assert_eq!(s.view().question, "请说明对象和方向。");
    send(
        &mut s,
        "第二个往左",
        json!({"tasks":[doc("work-1","第二个标题左移")],"order":["work-1"]}),
    );
    assert!(s.poll().1.unwrap().goal.contains("第二个"));
    assert_eq!(s.view().question, "");
}

#[test]
fn late_edit_at_completion_stays_on_the_same_work() {
    let (mut s, run) = begin();
    s.enqueue("另存一份".into()).unwrap();
    let a = s.poll().0.unwrap();
    s.finish(run, Ok("刚完成".into()));
    s.decided(
        a.id,
        Plan::parse(&json!({"tasks":[doc("work-1","另存一份")]}).to_string()),
    );
    assert!(s.poll().1.unwrap().goal.contains("另存一份"));
    assert_eq!(s.view().tasks.len(), 1);
}

#[test]
fn cancellation_failure_or_pause_at_completion_suppresses_auto_return() {
    for exit in ["cancel", "failure", "pause"] {
        let (mut s, run) = begin();
        send(
            &mut s,
            "插入工作",
            json!({"tasks":[web()],"order":["+weather","work-1"]}),
        );
        s.finish(run, Err("退出".into()));
        if exit == "cancel" {
            send(&mut s, "取消这件事", json!({"retire":["work-2"]}));
            assert_eq!(phase(&s, 1), Phase::Cancelled);
        } else {
            let side = s.poll().1.unwrap();
            if exit == "pause" {
                s.enqueue("等一下".into()).unwrap();
                let r = s.poll().0.unwrap();
                s.finish(side, Ok("完成".into()));
                assert!(s.poll().1.is_none());
                s.decided(r.id, Plan::parse(r#"{"order":[]}"#));
            } else {
                s.finish(side, Err("网络异常".into()));
            }
        }
        assert!(s.poll().1.is_none());
        assert_eq!(phase(&s, 0), Phase::Paused);
    }
}

#[test]
fn stop_and_close_drop_stale_plans_and_results() {
    let (mut s, run) = begin();
    s.enqueue("插入工作".into()).unwrap();
    s.enqueue("改个颜色".into()).unwrap();
    let req = s.poll().0.unwrap();
    s.stop();
    s.decided(
        req.id,
        Plan::parse(&json!({"tasks":[web()],"order":["+weather"]}).to_string()),
    );
    assert!(run.stop.load(Ordering::SeqCst));
    assert_eq!(phase(&s, 0), Phase::Cancelled);
    assert_eq!(s.view().pending, 0);
    assert_eq!(s.view().tasks.len(), 1);
    drop(s);
    let mut new = Session::new(8, "Writer".into());
    new.finish(run, Ok("旧结果".into()));
    assert!(new.view().tasks.is_empty());
}

#[test]
fn scene_is_scoped_to_the_window_and_only_attached_after_inspection() {
    use crate::computer::WindowTarget;
    let (mut s, run) = begin();
    let frame = |id, label: &str| visual::Frame {
        target: WindowTarget { pid: 44, id },
        at: std::time::Instant::now(),
        facts: json!({"text":label}),
        image: Some(format!("data:image/png;base64,{label}")),
    };
    s.observed(&run.key, frame(201, "unrelated"));
    s.observed(&run.key, frame(202, "before"));
    s.observed(&run.key, frame(202, "after"));
    s.enqueue("选中的这个".into()).unwrap();
    s.invalidate_view(&run.key);
    let r = s.poll().0.unwrap();
    assert_eq!(r.input["view_available"], true);
    assert!(!r.input.to_string().contains("data:image"));
    let content = r.views.unwrap().content(&r.input, "选中项").to_string();
    assert!(
        content.contains("before") && content.contains("after") && !content.contains("unrelated")
    );
    s.decided(r.id, Plan::parse(r#"{"reply":"已查看。"}"#));
    s.enqueue("现在呢".into()).unwrap();
    let r = s.poll().0.unwrap();
    assert!(r.views.is_none());
    s.decided(r.id, Plan::parse(r#"{"inspect":"所选元素"}"#));
    assert_eq!(phase(&s, 0), Phase::Question);
    assert!(
        !serde_json::to_string(&s.view())
            .unwrap()
            .contains("data:image")
    );
}
#[test]
#[ignore = "Opt-in JSON-lines model harness, never touches a desktop"]
fn model_dialogue() {
    use std::io::{self, Write};
    let mut host = Host::default();
    let mut running: Option<Run> = None;
    loop {
        let mut line = String::new();
        if io::stdin().read_line(&mut line).unwrap() == 0 {
            break;
        }
        let event: Value = serde_json::from_str(&line).unwrap();
        if event["close"] == true {
            host.close(1).unwrap();
            println!("LIVE_JSON {}", json!({"closed":host.session.is_none()}));
            io::stdout().flush().unwrap();
            break;
        }
        if host.session.is_none() {
            host.open(event["foreground"].as_str().unwrap_or("WINWORD.EXE").into());
        }
        let s = host.session.as_mut().unwrap();
        if let Some(run) = &running {
            if let Some(label) = event["begin_step"].as_str() {
                s.step(&run.key, label, None);
                if event["invalidate"] == true {
                    s.invalidate_view(&run.key);
                }
            }
            if let Some(ok) = event["end_step"].as_bool() {
                s.step(&run.key, "", Some(ok));
            }
            if let Some(facts) = event["frame"]["facts"].as_str() {
                let f = &event["frame"];
                s.observed(
                    &run.key,
                    visual::Frame {
                        target: computer::WindowTarget {
                            pid: f["pid"].as_i64().unwrap(),
                            id: f["id"].as_i64().unwrap(),
                        },
                        at: std::time::Instant::now(),
                        facts: json!({"text":facts}),
                        image: None,
                    },
                );
            }
        }
        if let Some(src) = event.get("native_source")
            && let Some(active) = running.as_mut()
        {
            active.checkpoint.source = serde_json::from_value(src.clone()).ok();
        }
        if let Some(app) = event["active_app"].as_str() {
            s.set_focus(app.to_owned(), event["same_window"] != false);
        }
        let mut refresh = None;
        if let Some(message) = event["message"].as_str() {
            let target = event["active_target"]
                .as_array()
                .map(|a| computer::WindowTarget {
                    pid: a[0].as_i64().unwrap(),
                    id: a[1].as_i64().unwrap(),
                });
            s.enqueue_at(message.into(), target).unwrap();
            refresh = s.refresh_ticket();
        }
        if let Some(id) = event["decision_id"].as_u64() {
            s.decided_with(
                id,
                Plan::parse(&event["decision"].to_string()),
                event.get("draft"),
            );
        }
        if let Some(step) = event["step"].as_str() {
            let key = &running.as_ref().unwrap().key;
            s.step(key, step, None);
            s.step(key, "", Some(true));
        }
        if let Some(result) = event["failed"].as_str() {
            s.finish(running.take().unwrap(), Err(result.into()));
        }
        if let Some(result) = event["finish"].as_str() {
            s.finish(running.take().unwrap(), Ok(result.into()));
        }
        let replacement = event
            .get("refresh")
            .and_then(|ticket| serde_json::from_value(ticket.clone()).ok())
            .and_then(|ticket| s.refresh(ticket));
        let (decision, run) = match replacement {
            Some(req) => (Some(req), None),
            None => s.poll(),
        };
        if let Some(run) = run {
            assert!(running.replace(run).is_none());
        }
        let request = decision.map(|d| {
            let input = if event["live_payload"] == true {d.model_input()} else {d.input};
            json!({"id":d.id,"replaces":d.replaces,"input":input,"pin":d.preview_window.map(|w|[w.pid,w.id]),
                "observations":d.views.as_ref().map(|v| v.content(&input,"核对用户所指对象"))})
        });
        let output = json!({"view":s.view(),"refresh":refresh,"request":request,
            "dispatch_ready":running.as_ref().is_some_and(|r|s.dispatch_ready(&r.key)==Ok(true)),
            "stopped":running.as_ref().is_some_and(|r|r.stop.load(Ordering::SeqCst)),
            "run_key":running.as_ref().map(|r|&r.key),
            "contract":running.as_ref().map(|r|json!({"acceptance":r.acceptance,"opening":r.checkpoint.opening})),
            "goal":running.as_ref().map(|r|&r.goal)});
        println!("LIVE_JSON {output}");
        io::stdout().flush().unwrap();
    }
}

#[test]
fn only_explicit_close_ends_live_and_cancels_the_outstanding_run() {
    use session::Activity;
    let mut host = Host::default();
    let initial = host.open("Writer".into());
    // send() feeds Director responses explicitly. The interactive default now
    // runs without the Director.
    host.session.as_mut().unwrap().direct = false;
    assert_eq!(initial.activity, Activity::Waiting);
    for (i, exit) in [
        "done",
        "failed",
        "cancel",
        "stop",
        "pause",
        "takeover",
        "ask",
        "exit_text",
        "close",
    ]
    .iter()
    .enumerate()
    {
        let s = host.session.as_mut().unwrap();
        send(
            s,
            "下一件事",
            json!({"tasks":[doc("+doc","标题")],"order":["+doc"]}),
        );
        let id = format!("work-{}", i + 1);
        let run = s.poll().1.unwrap();
        assert_eq!(s.view().activity, Activity::Working);
        match *exit {
            "done" => s.finish(run, Ok("完成".into())),
            "failed" => s.finish(run, Err("窗口不可用".into())),
            "close" => {
                assert!(host.close(initial.session + 1).is_err());
                assert!(host.session.is_some());
                host.close(initial.session).unwrap();
                assert!(host.session.is_none());
                assert!(run.stop.load(Ordering::SeqCst));
                let next = host.open("Writer".into());
                assert_ne!(initial.session, next.session);
                assert!(next.tasks.is_empty());
                return;
            }
            _ => {
                match *exit {
                    "stop" => s.stop(),
                    "cancel" => send(s, "放弃这一个", json!({"retire":[id]})),
                    "takeover" => send(s, "我自己来", json!({"order":[],"handoff":"用户接手"})),
                    "ask" => send(s, "改那个", json!({"ask":"哪一个？"})),
                    "exit_text" => send(s, "退出", json!({"close":true})),
                    _ => send(s, "暂停", json!({"order":[]})),
                }
                s.finish(run, Err("本轮已中断".into()));
            }
        }
        assert!(s.poll().1.is_none());
        let idle = host.open("Else".into());
        assert_eq!(idle.session, initial.session);
        assert_eq!(idle.activity, Activity::Waiting);
        assert_eq!(idle.tasks.len(), i + 1);
    }
}

#[test]
fn queued_speech_keeps_order_and_gates_until_the_whole_batch_resolves() {
    let (mut s, run) = begin();
    s.enqueue("换一个图例".into()).unwrap();
    let first = s.poll().0.unwrap();
    let lines = ["下面，算了", "等等", "放左边", "别动另一张", "就这样"];
    for word in lines {
        s.enqueue(word.into()).unwrap();
        assert!(s.view().dispatch_held);
        assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    }
    assert_eq!(s.view().pending, 6);
    s.decided(
        first.id,
        Ok(Plan::parse(r#"{"reply":"先核对。"}"#).unwrap()),
    );
    let next = s.poll().0.unwrap();
    assert_eq!(next.input["messages"], json!(lines));
    assert_eq!(next.input["message"], lines[4]);
    assert_eq!(s.view().pending, 5);
    s.decided(first.id, Ok(Plan::default()));
    assert_eq!(s.view().pending, 5);
    s.decided(next.id, Plan::parse(r#"{"order":[]}"#));
    assert!(!s.view().dispatch_held);
    assert!(run.stop.load(Ordering::SeqCst));
    assert_eq!(s.view().pending, 0);
    assert!(s.poll().0.is_none());
}

#[test]
fn prior_receipts_are_not_evidence_for_a_revised_job() {
    let (mut s, first) = begin();
    s.step(&first.key, "修改图例", None);
    s.step(&first.key, "", Some(true));
    s.finish(first, Ok("图例已修改".into()));
    s.enqueue("坐标轴也换一下".into()).unwrap();
    let req = s.poll().0.unwrap();
    s.enqueue("单位也要".into()).unwrap();
    s.decided(
        req.id,
        Plan::parse(&json!({"tasks":[doc("work-1","坐标轴")]}).to_string()),
    );
    let req = s.poll().0.unwrap();
    let task = &req.input["tasks"][0];
    assert_eq!(task["revision"], 2);
    assert_eq!(task["phase"], "ready");
    assert_eq!(task["steps"], json!([]));
    assert_eq!(task["result"], "");
    assert_eq!(task["previous_execution"]["result"], "图例已修改");
    assert!(req.input["last_output"].is_null());
    s.decided(
        req.id,
        Plan::parse(&json!({"tasks":[doc("work-1","坐标轴和单位")]}).to_string()),
    );
    assert!(s.poll().1.unwrap().goal.contains("坐标轴和单位"));
}

#[test]
fn late_tool_completion_does_not_pollute_the_new_job_revision() {
    let (mut s, first) = begin();
    s.step(&first.key, "修改", None);
    send(&mut s, "算了", json!({"tasks":[doc("work-1","核对记录")]}));
    s.step(&first.key, "", Some(true));
    s.finish(first, Ok("旧任务反馈".into()));
    assert!(s.view().tasks[0].steps.is_empty());
    assert!(s.view().tasks[0].result.is_empty());
    assert_eq!(phase(&s, 0), Phase::Ready);
}

#[test]
fn switch_to_another_window_drops_visuals_but_retains_the_source_result() {
    let (mut s, run) = begin();
    s.observed(
        &run.key,
        visual::Frame {
            target: computer::WindowTarget { pid: 70, id: 145 },
            at: std::time::Instant::now(),
            facts: json!({"application":"Laboratory", "title":"Experiment", "text":"control text"}),
            image: None,
        },
    );
    s.finish(run, Ok("最大读数为 31.8".into()));
    s.enqueue("写进备忘录".into()).unwrap();
    let mut r = s.poll().0.unwrap();
    assert_eq!(r.input["foreground"], "Laboratory");
    assert_eq!(r.input["document"]["title"], "Experiment");
    assert!(!r.input.to_string().contains("control text"));
    r.focus("Notes", Some(computer::WindowTarget { pid: 70, id: 146 }));
    assert!(r.views.is_none());
    assert!(r.input["document"].is_null());
    assert_eq!(r.input["foreground"], "Notes");
    assert_eq!(r.input["last_output"]["result"], "最大读数为 31.8");
    s.decided(r.id, Plan::parse(r#"{"retire":["work-1"]}"#));
    s.enqueue("下一步".into()).unwrap();
    assert!(s.poll().0.unwrap().input["last_output"].is_null());
}

#[test]
fn legacy_read_only_label_does_not_limit_a_revised_task() {
    let mut s = Session::new(8, "Journal".into());
    let mut read = doc("+a", "查看目录");
    read["read_only"] = json!(true);
    send(&mut s, "看看目录", json!({"tasks":[read],"order":["+a"]}));
    let run = s.poll().1.unwrap();
    assert!(!run.goal.contains("只读委托"));
    s.finish(run, Ok("目录有五项".into()));
    send(
        &mut s,
        "排一下序",
        json!({"tasks":[doc("work-1","重排目录")]}),
    );
    assert_eq!(phase(&s, 0), Phase::Ready);
    assert!(s.poll().1.is_some());
}

#[test]
fn transport_failure_replays_exactly_the_outstanding_lines_with_newer_input() {
    let (mut s, run) = begin();
    for word in ["换单位", "算了先别"] {
        s.enqueue(word.into()).unwrap();
    }
    let req = s.poll().0.unwrap();
    s.enqueue("我来处理".into()).unwrap();
    s.decided(req.id, Err("network".into()));
    assert!(s.view().dispatch_held);
    assert_eq!(s.view().pending, 3);
    let retry = s.poll().0.unwrap();
    assert_eq!(
        retry.input["messages"],
        json!(["换单位", "算了先别", "我来处理"])
    );
    assert_eq!(retry.input["replayed"], 2);
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    s.decided(
        retry.id,
        Plan::parse(r#"{"order":[],"handoff":"用户接手"}"#),
    );
    assert_eq!(phase(&s, 0), Phase::Manual);
    assert!(run.stop.load(Ordering::SeqCst));
    assert_eq!(
        s.view()
            .recent
            .iter()
            .filter(|l| l.contains("换单位"))
            .count(),
        1
    );
}
#[test]
fn transport_failure_without_later_input_never_retries_on_its_own() {
    let (mut s, run) = begin();
    s.enqueue("换单位".into()).unwrap();
    let req = s.poll().0.unwrap();
    s.decided(req.id, Err("network".into()));
    assert!(s.poll().0.is_none());
    assert!(run.stop.load(Ordering::SeqCst));
    assert_eq!(s.view().pending, 0);
}

#[tokio::test]
async fn extra_speech_keeps_a_live_decision_but_stop_cancels_it() {
    let (mut s, _run) = begin();
    s.enqueue("我还有个想法".into()).unwrap();
    let request = s.poll().0.unwrap();
    s.enqueue("等下".into()).unwrap();
    let service = Service::default();
    service.0.lock().unwrap().session = Some(s);
    let mut wait = std::pin::pin!(service.decision_cancelled(7, request.id));
    assert!(futures_util::poll!(&mut wait).is_pending());
    service.0.lock().unwrap().session.as_mut().unwrap().stop();
    service.1.notify_waiters();
    assert!(futures_util::poll!(&mut wait).is_ready());
}

#[test]
fn switching_documents_while_waiting_invalidates_even_a_recent_frame() {
    let (mut s, run) = begin();
    s.observed(
        &run.key,
        visual::Frame {
            target: computer::WindowTarget { pid: 80, id: 452 },
            at: std::time::Instant::now(),
            facts: json!({"title":"First"}),
            image: None,
        },
    );
    s.finish(run, Ok("经核实的读数".into()));
    s.sample_focus(
        "Writer".into(),
        Some(computer::WindowTarget { pid: 80, id: 503 }),
    );
    s.enqueue("这里也看看".into()).unwrap();
    let r = s.poll().0.unwrap();
    assert!(r.views.is_none());
    assert!(r.input["document"].is_null());
    assert_eq!(r.input["last_output"]["result"], "经核实的读数");
}

#[test]
fn compact_briefs_keep_user_values_and_do_not_duplicate_the_checklist() {
    let mut s = Session::new(4, "Lab".into());
    send(
        &mut s,
        "调整",
        json!({"tasks":[{"id":"+a","app":"Lab","acceptance":["采集间隔 8 秒","低温时通知"],"preserve":["保留往期记录"]}],"order":["+a"]}),
    );
    let card = &s.view().tasks[0];
    assert!(card.task.objective.contains("采集间隔"));
    s.enqueue("还有".into()).unwrap();
    let req = s.poll().0.unwrap();
    assert!(req.input["tasks"][0].get("objective").is_none());
    assert_eq!(req.input["tasks"][0]["acceptance"][1], "低温时通知");
    s.decided(req.id, Plan::parse(r#"{"reply":"等你补充"}"#));
    let run = s.poll().1.unwrap();
    assert_eq!(run.goal.matches("采集间隔 8 秒").count(), 1);
    assert!(run.goal.contains("保留往期记录"));
    assert_eq!(run.acceptance.len(), 2);
}

#[test]
fn compact_task_still_requires_concrete_acceptance() {
    let mut s = Session::new(2, "Lab".into());
    for a in [json!([]), json!(["  "])] {
        send(
            &mut s,
            "执行",
            json!({"tasks":[{"id":"+a","app":"Lab","acceptance":a}],"order":["+a"]}),
        );
        assert!(s.view().tasks.is_empty());
        assert!(!s.view().question.is_empty());
    }
}

#[test]
fn revisions_keep_only_the_address_and_do_not_replay_a_replaced_value() {
    let mut s = Session::new(11, "Mixer".into());
    send(
        &mut s,
        "调整",
        json!({"tasks":[{"id":"+a","app":"Mixer","target":"第二轨左声道","acceptance":["音量 -9dB"]}],"order":["+a"]}),
    );
    send(
        &mut s,
        "再改",
        json!({"tasks":[{"id":"work-1","acceptance":["音量 -14dB"]}]}),
    );
    s.enqueue("加一项".into()).unwrap();
    let req = s.poll().0.unwrap();
    assert_eq!(req.input["tasks"][0]["target"], "第二轨左声道");
    s.decided(
        req.id,
        Plan::parse(r#"{"tasks":[{"id":"work-1","acceptance":["音量 -14dB","淡出"]}]}"#),
    );
    let run = s.poll().1.unwrap();
    assert!(run.goal.contains("第二轨左声道") && run.goal.contains("-14dB"));
    assert!(!run.goal.contains("-9dB"));
    assert_eq!(run.acceptance.len(), 2);
}

#[test]
fn target_replacement_is_explicit_and_isolated_by_task() {
    let mut s = Session::new(12, "Lab".into());
    send(
        &mut s,
        "准备",
        json!({"tasks":[{"id":"+a","app":"Lab","target":"试样一","acceptance":["每小时采样"]}],"order":["+a"]}),
    );
    send(
        &mut s,
        "换一个",
        json!({"tasks":[{"id":"work-1","target":"试样二","acceptance":["每分钟采样"]},
            {"id":"+b","app":"Lab","acceptance":["生成报告"]}],"order":["work-1","+b"]}),
    );
    assert_eq!(s.view().tasks[0].task.target.as_deref(), Some("试样二"));
    assert!(s.view().tasks[1].task.target.is_none());
    send(
        &mut s,
        "无效",
        json!({"tasks":[{"id":"work-1","target":" ","acceptance":["每分钟采样"]}]}),
    );
    assert!(!s.view().question.is_empty());
    assert_eq!(s.view().tasks[0].task.target.as_deref(), Some("试样二"));
}

#[test]
fn opening_is_consumed_by_its_own_revision_only() {
    fn prepared() -> (Session, u64) {
        let (mut s, mut run) = begin();
        run.checkpoint.source = Some(computer::live_opening::Source {
            pid: 7,
            window: 3,
            name: "gain_update".into(),
            digest: "v0".into(),
            declaration: json!({}),
            facts: "reading".into(),
            at: std::time::Instant::now(),
        });
        s.finish(run, Ok("已完成".into()));
        s.enqueue("再改一点".into()).unwrap();
        let id = s.poll().0.unwrap().id;
        (s, id)
    }
    let args = json!({"setting":3});
    let proposal = || {
        Plan::parse(
            &json!({"tasks":[{"id":"work-1","acceptance":["新值"]}],
        "order":["work-1"],"confirm_args":args})
            .to_string(),
        )
    };
    let (mut s, id) = prepared();
    s.decided_with(id, proposal(), Some(&args));
    let mut r = s.poll().1.unwrap();
    assert!(r.checkpoint.opening.is_some());
    s.finish(r, Ok("保存".into()));
    let (mut s, id) = prepared();
    s.enqueue("等等".into()).unwrap();
    s.decided_with(id, proposal(), Some(&args));
    let next = s.poll().0.unwrap().id;
    s.decided(next, proposal());
    r = s.poll().1.unwrap();
    assert!(r.checkpoint.opening.is_none());
    let (mut s, id) = prepared();
    s.decided_with(id, proposal(), Some(&json!({"setting":4})));
    assert!(s.poll().1.unwrap().checkpoint.opening.is_none());
    let (mut s, id) = prepared();
    s.stop();
    s.decided_with(id, proposal(), Some(&args));
    assert!(s.poll().1.is_none());
}

#[tokio::test]
async fn selector_takes_first_full_match_even_if_leader_was_faster() {
    use futures_util::stream;
    let confirm = json!({"pan":0.3,"gain":5});
    let plan = Plan::parse(&json!({"confirm_args":confirm}).to_string());
    let results = vec![
        (0, Some(json!({"pan":0.3}))),
        (2, Some(confirm.clone())),
        (1, Some(confirm.clone())),
    ];
    let delayed = async {
        tokio::time::sleep(Duration::from_millis(3)).await;
        plan
    };
    let (_, chosen) = select_opening(delayed, &mut stream::iter(results)).await;
    assert_eq!(chosen, Some((2, confirm)));
}

#[tokio::test]
async fn selector_declines_mismatched_majority_and_stalled_candidates() {
    use futures_util::stream::{self, StreamExt};
    let plan = || std::future::ready(Plan::parse(r#"{"confirm_args":{"pan":1}}"#));
    let wrong = Some(json!({"pan":0}));
    let mut responses = stream::iter([(0, wrong.clone()), (1, wrong), (2, None)]);
    assert!(select_opening(plan(), &mut responses).await.1.is_none());
    let mut stalled = stream::iter([(0, None)]).chain(stream::pending());
    assert!(
        tokio::time::timeout(Duration::from_secs(1), select_opening(plan(), &mut stalled))
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert!(parse_args(r#"{"args":[]}"#).is_none());
    assert!(parse_args("wrong").is_none());
}

#[test]
fn refresh_replaces_only_uncommitted_input_and_ignores_obsolete_callbacks() {
    let (mut s, run) = begin();
    s.enqueue("把横轴单位换一下".into()).unwrap();
    assert!(s.refresh_ticket().is_none());
    let first = s.poll().0.unwrap();
    s.enqueue("换成分钟".into()).unwrap();
    let early = s.refresh_ticket().unwrap();
    s.enqueue("再单开一份汇总".into()).unwrap();
    assert!(s.refresh(early).is_none());
    let ticket = s.refresh_ticket().unwrap();
    let fresh = s.refresh(ticket).unwrap();
    assert_eq!(fresh.replaces, Some(first.id));
    assert_eq!(
        fresh.input["messages"],
        json!(["把横轴单位换一下", "换成分钟", "再单开一份汇总"])
    );
    assert!(fresh.input.get("replayed").is_none());
    assert_eq!(s.view().pending, 3);
    assert!(s.refresh(ticket).is_none());
    s.decided(first.id, Plan::parse(r#"{"retire":["work-1"]}"#));
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    assert!(!run.stop.load(Ordering::SeqCst));
    s.decided(
        fresh.id,
        Plan::parse(
            &json!({
                "tasks":[doc("work-1","改用分钟"), doc("+a","单开汇总")],
                "order":["work-1","+a"]
            })
            .to_string(),
        ),
    );
    assert!(run.stop.load(Ordering::SeqCst));
    assert_eq!(s.view().order, ["work-1", "work-2"]);
    assert_eq!(s.view().pending, 0);
    assert_eq!(
        s.view()
            .recent
            .iter()
            .filter(|x| x.contains("换成分钟"))
            .count(),
        1
    );
    s.finish(run, Ok("旧结果".into()));
    assert!(s.poll().1.unwrap().goal.contains("改用分钟"));
}

#[test]
fn a_real_decision_stop_or_window_change_beats_the_timer() {
    let mut s = Session::new(3, "Archive".into());
    let t1 = computer::WindowTarget { pid: 5, id: 18 };
    let t2 = computer::WindowTarget { pid: 5, id: 19 };
    s.enqueue_at("标这个".into(), Some(t1)).unwrap();
    let req = s.poll().0.unwrap();
    s.enqueue_at("也看这里".into(), Some(t2)).unwrap();
    assert!(s.refresh_ticket().is_none());
    s.decided(req.id, Plan::parse(r#"{"reply":"收到"}"#));
    let next = s.poll().0.unwrap();
    s.enqueue_at("检查一下".into(), Some(t2)).unwrap();
    let waiting = s.refresh_ticket().unwrap();
    s.decided(next.id, Plan::parse(r#"{"reply":"好"}"#));
    assert!(s.refresh(waiting).is_none());
    assert_eq!(s.poll().0.unwrap().input["message"], "检查一下");
    s.enqueue_at("我自己来".into(), Some(t2)).unwrap();
    let late = s.refresh_ticket().unwrap();
    s.stop();
    assert!(s.refresh(late).is_none());
    assert_eq!(s.view().pending, 0);
}

#[test]
fn refresh_budget_bounds_work_and_transport_retry_preserves_every_line() {
    let mut s = Session::new(5, "Atlas".into());
    s.enqueue("a".into()).unwrap();
    let mut req = s.poll().0.unwrap();
    for word in ["b", "c", "d"] {
        s.enqueue(word.into()).unwrap();
        req = s.refresh(s.refresh_ticket().unwrap()).unwrap();
    }
    s.enqueue("e".into()).unwrap();
    assert!(s.refresh_ticket().is_none());
    s.decided(req.id, Err("transport".into()));
    let r = s.poll().0.unwrap();
    assert_eq!(r.input["replayed"], 4);
    assert_eq!(r.input["messages"], json!(["a", "b", "c", "d", "e"]));
    s.enqueue("f".into()).unwrap();
    assert!(s.refresh_ticket().is_none());
    assert!(s.view().dispatch_held);
}

#[tokio::test]
async fn replacement_wakes_the_old_inference_without_unlocking_the_writer() {
    let (mut s, run) = begin();
    s.enqueue("展示摘要".into()).unwrap();
    let req = s.poll().0.unwrap();
    s.enqueue("只要结论".into()).unwrap();
    let ticket = s.refresh_ticket().unwrap();
    let service = Service::default();
    service.0.lock().unwrap().session = Some(s);
    let mut old = std::pin::pin!(service.decision_cancelled(7, req.id));
    assert!(futures_util::poll!(&mut old).is_pending());
    assert!(service.refresh(8, ticket).is_none());
    let (v, new) = service.refresh(7, ticket).unwrap();
    service.1.notify_waiters();
    assert!(futures_util::poll!(&mut old).is_ready());
    assert!(v.dispatch_held);
    let mut write = std::pin::pin!(service.wait_dispatch(&run.key));
    assert!(futures_util::poll!(&mut write).is_pending());
    service
        .0
        .lock()
        .unwrap()
        .session
        .as_mut()
        .unwrap()
        .decided(new.id, Plan::parse(r#"{"reply":"正在准备"}"#));
    service.1.notify_waiters();
    assert_eq!(write.await, Ok(()));
}

#[test]
fn both_models_receive_each_unsettled_line_once_after_context() {
    let mut s = Session::new(6, "Archive".into());
    s.enqueue("把笔记转到新清单".into()).unwrap();
    let first = s.poll().0.unwrap();
    assert_eq!(first.model_input(), first.input);
    s.enqueue("第三项先略过".into()).unwrap();
    s.enqueue("确认".into()).unwrap();
    let mut r = s.refresh(s.refresh_ticket().unwrap()).unwrap();
    r.input["preview"] = json!({"name":"edit"});
    let body = r.model_input();
    assert!(body.get("message").is_none());
    assert!(body["context"].get("message").is_none());
    assert!(body["context"].get("messages").is_none());
    assert_eq!(body["context"]["preview"]["name"], "edit");
    assert_eq!(
        body["messages"],
        json!(["把笔记转到新清单", "第三项先略过", "确认"])
    );
    assert_eq!(body.to_string().matches("确认").count(), 1);
    r.drop_preview();
    assert!(r.model_input()["context"].get("preview").is_none());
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
fn ink_only_does_not_schedule_or_modify_a_document() {
    let mut s = Session::new(2, "Writer".into());
    s.enqueue_at("在这里写个公式".into(), Some(FIRST)).unwrap();
    let r = s.poll().0.unwrap();
    assert_eq!(r.model_input()["canvas"], true);
    let plan = json!({"draw":[{"op":"add","shape":{"kind":"formula","points":[[420,210]],"text":"a^2+b^2=c^2","pin":true}}]});
    s.decided(r.id, Plan::parse(&plan.to_string()));
    assert!(s.poll().1.is_none());
    assert!(s.view().tasks.is_empty());
    assert_eq!(s.board.snapshot(Some(FIRST))["marks"][0]["kind"], "formula");
    assert!(s.board.for_window(Some(SECOND)).is_empty());
}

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
        Plan::parse(r#"{"draw":[{"op":"add","shape":{"kind":"html","points":[[0,0]]}}]}"#).is_err()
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
fn user_arrow_is_bound_to_the_window_and_delivered_to_the_planner() {
    let mut s = Session::new(4, "Writer".into());
    s.board
        .apply(Some(FIRST), vec![ink_edit(sample_ink())], true)
        .unwrap();
    s.enqueue_at("把这个移到那里".into(), Some(FIRST)).unwrap();
    let r = s.poll().0.unwrap();
    assert_eq!(r.model_input()["marks"][0]["user"], true);
    let p = json!({"tasks":[{"id":"+a","app":"Writer","marks":["m1"],"acceptance":["移动对象"]}],"order":["+a"]});
    s.decided(r.id, Plan::parse(&p.to_string()));
    assert_eq!(phase(&s, 0), Phase::Ready);
    let (bound, geom) = s.poll().1.unwrap().reference.unwrap();
    assert_eq!(bound, FIRST);
    assert!(geom.contains("[90,200],[800,780]") && !geom.contains("仅作数据"));
}
#[test]
fn submitted_ink_is_not_reinterpreted_when_a_window_or_stroke_changes() {
    let mut s = Session::new(3, "Writer".into());
    s.board
        .apply(Some(FIRST), vec![ink_edit(sample_ink())], true)
        .unwrap();
    s.enqueue_at("把它改一下".into(), Some(FIRST)).unwrap();
    let mut r = s.poll().0.unwrap();
    r.focus("Writer", Some(SECOND));
    assert!(r.model_input().get("marks").is_none());
    s.board
        .apply(Some(FIRST), vec![ink::Edit::Clear], true)
        .unwrap();
    s.decided(
        r.id,
        Plan::parse(&json!({"draw":[sample_ink()]}).to_string()),
    );
    assert!(s.board.for_window(Some(FIRST)).is_empty());
    assert!(!s.view().question.is_empty());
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
    let r = s.poll().0.unwrap();
    let p = json!({"tasks":[{"id":"+a","app":"Writer","marks":["m1"],"acceptance":["移动对象"]}],"order":["+a"]});
    s.decided(r.id, Plan::parse(&p.to_string()));
    s.board.scrolled(FIRST);
    assert!(s.poll().1.is_none());
    assert_eq!(phase(&s, 0), Phase::Question);
    assert!(s.view().question.contains("标注"));
    assert!(s.view().order.is_empty());
    assert_eq!(s.board.snapshot(Some(FIRST))["marks"][0]["kind"], "list");
}

#[test]
fn speech_detection_holds_the_executor_without_enqueuing_partial_text() {
    let (mut s, run) = begin();
    s.microphone = Some("first".into());
    s.speaking = true;
    assert_eq!(s.dispatch_ready(&run.key), Ok(false));
    assert_eq!(s.view().pending, 0);
    assert!(s.poll().0.is_none());
    s.speaking = false;
    assert_eq!(s.dispatch_ready(&run.key), Ok(true));
    s.stop();
    assert!(s.microphone.is_none());
    assert!(s.dispatch_ready(&run.key).is_err());
}
