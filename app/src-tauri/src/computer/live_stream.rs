//! Overlap the chosen model's token stream with the existing single-writer
//! dispatcher. Only that dispatcher owns the desktop and the receipt ledger.
use super::{App, AppHandle, DesktopMode, Manager, ModelErrors, Value, computer_step,
    desktop_request, live_batch, live_context, live_window};
use crate::{
    live::trace::Trace,
    llm::{self, Outcome, ToolCall},
};
use serde_json::json;
use std::time::Instant;
use tokio::{sync::watch, task::JoinHandle};

/// The driver's timing spans all prefixes of one UI call.
#[derive(Default)]
pub(super) struct Cadence<'a> {
    pub goal: &'a str,
    pub deadline: Option<tokio::time::Instant>,
    pub sent: Option<tokio::time::Instant>,
    pub previous_click: Option<Value>,
    #[cfg(windows)]
    pub controls: Option<super::live_vision::ControlRead>,
}

// Planning owns only a model request. The desktop stays with Qwen until handoff.
pub(super) struct Parallel {
    request: Flight,
    destination: Option<String>,
    started: Instant,
    pub(super) for_review: bool,
}

impl Parallel {
    pub fn start(app: &AppHandle, run: &crate::live::Run, current: &str) -> Self {
        let checkpoint = &run.checkpoint;
        let pending = Value::Array(run.direct.calls.iter()
            .map(|c| json!({"tool":c.name,"args":c.recorded_args()})).collect());
        let destination = run.direct.calls.first().and_then(|c| c.args["app_name"].as_str());
        let target = destination.unwrap_or(current);
        let (mut input, mut tools) = desktop_request(target, &run.goal,
            DesktopMode::Live { shared: crate::kit::shared_builtins() });
        input.push(json!({"role":"user","content":run.goal}));
        let origin = if run.direct.calls.is_empty() {
            "实时模型正在看当前窗口，从本轮操作前开始。".into()
        } else if destination.is_some() {
            format!("实时模型正在执行 {pending}。假设第一步已成功且目标窗口已在前台，从切换后开始，不重复该切换。")
        } else {
            format!("实时模型正在执行 {pending}。从本轮操作前开始，包含实时模型正在尝试的动作。")
        };
        checkpoint.todo.remind(&mut input, Some(target), "");
        let menu = live_context::menu(&mut tools, &checkpoint.loaded_tools);
        let prompt = format!("你是执行 Agent。{origin}交接时框架会自动读取最新窗口画面和控件。\
            请预先给出以此为起点可以确定且不依赖新画面的实际工具调用。可以预写一系列操作，包含实时模型可能做的部分和交接后的部分。\
            交接时会根据实际回执移除已完成的前缀，直接发送余下步骤。实时模型操作失败时，预写和回执会交给你判断。run_steps 中每个动作可单独列为一步。\
            若需要新画面才能确定，用文字说明。");
        input.push(json!({"role":"user","content":prompt}));
        let started = Instant::now();
        Trace::run(Some(&run.key)).record("executor_parallel_started",
            json!({"actions":run.direct.calls.len()}), || json!({"messages":input}));
        let request = Flight::start(app.clone(), run.key.clone(), checkpoint.generation + 1, 0,
            input, menu, ModelErrors::default().channel(), checkpoint.todo.responsive);
        Self { request, destination: destination.map(live_window::key), started, for_review: false }
    }

    pub fn ready(&mut self, trace: Trace<'_>) -> bool {
        if self.request.job.is_finished() {
            return true;
        }
        // The executor can act before this draft arrives. Keep it for the
        // next model turn as context, without dispatching it over newer work.
        self.for_review = true;
        trace.event("executor_parallel_pending", json!({"elapsed_ms":self.started.elapsed().as_millis()}));
        false
    }

    pub async fn join(mut self, trace: Trace<'_>, target: &str, window: Option<super::WindowTarget>,
        messages: &mut Vec<Value>, history: &[Value]) -> Option<Outcome>
    {
        let waiting = Instant::now();
        let mut out = self.request.next(true, trace).await;
        if let Outcome::Tools { calls, content, .. } = &out {
            let draft = json!({"text":content,
                "calls":calls.iter().map(|c| json!({"tool":c.name,"args":c.json()})).collect::<Vec<_>>()});
            if self.for_review {
                messages.push(json!({"role":"user","content":format!(
                    "（系统）这是你收到实时模型回执前的预写，框架未发送这些调用。请结合实际回执和当前状态判断哪些步骤仍适用。\n{draft}")}));
            }
            trace.record("executor_parallel_draft", json!({"calls":calls.len()}), || draft);
        }
        let skipped = match &mut out {
            Outcome::Tools { calls, response_items, .. } if !self.for_review && window.is_some_and(live_window::visible) => {
                let matched = remaining(calls, self.destination.as_deref(), target, history);
                if matched.is_some_and(|n| n > 0) {
                    // The provider's original envelope still contains the completed prefix.
                    response_items.clear();
                }
                matched
            }
            Outcome::Answer(plan) => {
                messages.push(json!({"role":"user","content":format!("依据操作前信息预估的剩余工作：{plan}")}));
                None
            }
            _ => None,
        };
        trace.event("executor_parallel_joined", json!({"reused":skipped.is_some(),
            "skipped":skipped,"receipts":history.len(),"for_review":self.for_review,
            "elapsed_ms":self.started.elapsed().as_millis(),"wait_ms":waiting.elapsed().as_millis()}));
        skipped.is_some().then_some(out)
    }
}

// Only an exact, ordered prefix can be removed without another model turn.
// A different path (including a partially completed action) needs the live view.
fn remaining(calls: &mut Vec<ToolCall>, destination: Option<&str>, target: &str, history: &[Value]) -> Option<usize> {
    if history.iter().any(|r| r["ok"] != true) { return None; }
    let done = if let Some(app) = destination {
        let (first, rest) = history.split_first()?;
        if first["tool"] != "switch_app" || live_window::key(first["args"]["app_name"].as_str()?) != app {
            return None;
        }
        rest
    } else { history };
    if let Some(app) = history.iter().rev().find_map(|r| r["args"]["app_name"].as_str())
        && live_window::key(app) != live_window::key(target) { return None; }
    if !done.is_empty() {
        let steps = live_batch::dispatch(calls, true);
        let next = steps.get(done.len())?;
        if !steps.iter().zip(done).all(|(step, r)| step.matches_receipt(r)) { return None; }
        calls.drain(..next.index);
        if next.number > 1 {
            // A cut changes the numbering of batch-local $ref outputs.
            for step in steps[done.len()..].iter().take_while(|s| s.index == next.index) {
                step.args(&[]).ok()?;
            }
            let mut args = calls[0].json();
            args["steps"].as_array_mut()?.drain(..next.number - 1);
            calls[0].args = args.to_string();
        }
    }
    independent(calls, target).then_some(done.len())
}

// Inspect the whole proposed batch before releasing even its first action.
fn independent(calls: &[ToolCall], target: &str) -> bool {
    live_batch::dispatch(calls, true).iter().all(|step| {
        let args = step.call.json();
        !live_batch::uses_view(&args) && step.call.name != "finish"
            && !(step.call.name == "switch_app" && args["app_name"].as_str()
                .is_some_and(|app| live_window::key(app) == live_window::key(target)))
    })
}

pub(super) struct Flight {
    rx: watch::Receiver<Option<llm::live_steps::Prefix>>,
    released: usize,
    job: JoinHandle<(Outcome, Instant)>,
    first: Option<Instant>,
    done: bool,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.job.abort();
    }
}

impl Flight {
    pub fn start(
        app: AppHandle,
        task: String,
        generation: u64,
        round: usize,
        input: Vec<Value>,
        tools: Value,
        sink: tauri::ipc::Channel<crate::StreamEvent>,
        responsive: bool,
    ) -> Self {
        let (feed, rx) = llm::live_steps::channel();
        let job = tokio::spawn(async move {
            let st = app.state::<App>();
            let trace = Trace::run(Some(&task)).round(generation, round);
            trace.event(
                "observer_route",
                json!({"route":"unguided","parallel":false,"stream_steps":true}),
            );
            let model =
                llm::LIVE_RESPONSIVE.scope(responsive, computer_step(&st, input, tools, &sink));
            let idle = std::time::Duration::from_secs(30);
            let model = llm::live_steps::with_idle_timeout(model, idle);
            let outcome = trace
                .model(llm::COMPUTER_MODEL_RETRIES.scope((), llm::live_steps::FEED.scope(feed, model)))
                .await
                .unwrap_or_else(|| {
                    trace.event("model_idle_timeout", json!({"idle_ms":idle.as_millis()}));
                    let _ = sink.send(crate::StreamEvent::Error {
                        message: format!("执行模型连续 {} 秒未返回数据，请求超时", idle.as_secs()),
                    });
                    Outcome::Failed
                });
            (outcome, Instant::now())
        });
        Self {
            rx,
            released: 0,
            job,
            first: None,
            done: false,
        }
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub async fn next(&mut self, only_final: bool, trace: Trace<'_>) -> Outcome {
        loop {
            tokio::select! {
                biased;
                result=&mut self.job=>{
                    self.done=true;
                    let Ok((out,end))=result else {return Outcome::Failed};
                    if let Some(first)=self.first {
                        trace.event("stream_joined",json!({"head_start_ms":end.saturating_duration_since(first).as_millis()}));
                    }
                    return out
                }
                ready=self.rx.changed(),if !only_final=>{
                    if ready.is_err() {
                        self.done=true;
                        return (&mut self.job).await.map_or(Outcome::Failed,|(out,_)|out)
                    }
                    let slot = self.rx.borrow_and_update();
                    let Some(prefix) = slot.as_ref() else {continue};
                    let Some(call) = live_batch::stream_prefix(prefix.call.clone(), prefix.has_next) else {continue};
                    // A closing bracket after a comma may describe exactly the
                    // same released UI prefix. Never finalize it twice.
                    let count = call.json()["steps"].as_array().map_or(0, Vec::len);
                    if count <= self.released {continue;}
                    self.released = count;
                    self.first.get_or_insert_with(Instant::now);
                    return Outcome::Tools{calls:vec![call],content:String::new(),reasoning:String::new(),response_items:vec![]}
                }
            }
        }
    }
}

/// Check the actual completed children, including any $ref, before accepting
/// an extended prefix or a provider's final replacement arguments.
fn extends(old: &ToolCall, new: &ToolCall) -> bool {
    if old.id != new.id || old.name != new.name {
        return false;
    }
    let (a, b) = (old.json(), new.json());
    let (Some(prev), Some(next)) = (a["steps"].as_array(), b["steps"].as_array()) else {
        return false;
    };
    next.starts_with(prev)
        && a.as_object()
            .is_some_and(|m| m.iter().all(|(k, v)| k == "steps" || b.get(k) == Some(v)))
}

pub(super) struct Extension {
    pub calls: Vec<ToolCall>,
    pub steps: Vec<live_batch::Step>,
    pub message: Value,
}

impl Extension {
    // A streamed wait may already have run when its parent's observe options arrive.
    pub fn readback(&self, completed: usize) -> Option<Value> {
        let last = self.steps.last().filter(|_| self.steps.len() == completed)?;
        last.readback(&mut last.call.json())
    }
}

pub(super) fn extend(
    out: Outcome,
    prior: &ToolCall,
    done: usize,
) -> Option<Extension> {
    let Outcome::Tools {
        calls,
        content,
        reasoning,
        response_items,
    } = out
    else {
        return None;
    };
    let first = calls.first()?;
    if !extends(prior, first) {
        return None;
    }
    let steps = live_batch::dispatch(&calls, true);
    if steps.get(done.checked_sub(1)?)?.number != done {
        return None;
    }
    let message = llm::tool_call_message_with_items(&calls, &content, &reasoning, &response_items);
    Some(Extension {
        calls,
        steps,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn batch(args: Value) -> ToolCall {
        ToolCall {
            id: "req".into(),
            name: "run_steps".into(),
            args: args.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn handoff_removes_only_the_completed_occurrences_and_preserves_batch_options() {
        let switch = json!({"tool":"switch_app","args":{"app_name":"Chrome"},"ok":true});
        let click = json!({"tool":"click","args":{"name":"Button 下一页"},"ok":true,
            "control":{"label":"下一页","role":"Button"}});
        let mut positioned = click.clone();
        positioned["args"] = json!({"name":"Button 下一页","x":810,"y":750,"coordinate_space":"画面归一化 0..1000"});
        let history = [switch, positioned, click];
        let steps = [
            json!({"tool":"click","name":"下一页"}),
            json!({"click":{"name":"下一页","role":"Button"}}),
            json!({"tool":"press_key","key":"Home"}),
        ];
        for n in 0..=2 {
            let mut calls = vec![batch(json!({"steps":steps,"observe":false,"interval_ms":80}))];
            assert_eq!(remaining(&mut calls, Some("chrome"), "Google Chrome", &history[..=n]), Some(n));
            assert_eq!(calls[0].json(), json!({"steps":&steps[n..],"observe":false,"interval_ms":80}));
        }
    }

    #[test]
    fn handoff_requires_the_actual_ordered_actions_and_a_remaining_step() {
        let done = json!({"tool":"click","args":{"name":"详情"},"ok":true,"control":{"label":"详情"}});
        let first = json!({"tool":"click","args":{"name":"详情"}});
        let second = json!({"tool":"click","name":"下载"});
        let mut plan = vec![batch(json!({"steps":[first,second]}))];
        assert_eq!(remaining(&mut plan, None, "窗口", std::slice::from_ref(&done)), Some(1));
        assert_eq!(plan[0].json()["steps"], json!([second]));
        for history in [
            vec![json!({"tool":"click","args":{"name":"详情"},"ok":false})],
            vec![json!({"tool":"click","args":{"name":"详情"},"ok":true,"control":{"label":"返回"}})],
            vec![done.clone(),done.clone()],
            vec![done.clone(),json!({"tool":"click","args":{"name":"下载"},"ok":true})],
        ] {
            let mut plan = vec![batch(json!({"steps":[first,second]}))];
            assert_eq!(remaining(&mut plan, None, "窗口", &history), None);
        }
        for next in [json!({"click":{"ref_id":7}}), json!({"tool":"type_text","text":{"$ref":"1.text"}})] {
            let mut plan = vec![batch(json!({"steps":[first,next]}))];
            assert_eq!(remaining(&mut plan, None, "窗口", std::slice::from_ref(&done)), None);
        }
    }

    #[test]
    fn equal_numbers_in_a_pixel_draft_and_a_normalized_click_are_different_positions() {
        let history = [json!({"tool":"click","args":{"x":500,"y":500,"coordinate_space":"画面归一化 0..1000"},"ok":true})];
        let mut calls = vec![batch(json!({"steps":[{"click":{"x":500,"y":500}},{"click":{"name":"详情"}}]}))];
        assert_eq!(remaining(&mut calls, None, "窗口", &history), None);
    }

    #[test]
    fn progress_can_span_calls_but_cannot_move_to_an_unplanned_window() {
        let history = [json!({"tool":"switch_app","args":{"app_name":"Word"},"ok":true}),
            json!({"tool":"scroll","args":{"direction":"down","amount":2},"ok":true})];
        let mut plan = vec![ToolCall { name:"switch_app".into(), args:history[0]["args"].to_string(),
            ..Default::default() }, batch(json!({"steps":[{"scroll":history[1]["args"]},{"click":{"name":"详情"}}]}))];
        assert_eq!(remaining(&mut plan, None, "Excel", &history), None);
        assert_eq!(remaining(&mut plan, None, "Word", &history), Some(2));
        assert_eq!(plan.len(),1);
        assert_eq!(plan[0].json()["steps"], json!([{"click":{"name":"详情"}}]));
    }

    #[test]
    fn handoff_preserves_later_occurrences_and_checks_the_switch_receipt() {
        let history = [
            json!({"tool":"switch_app","args":{"app_name":"Word"},"ok":true}),
            json!({"tool":"click","args":{"name":"查找"},"ok":true,"control":{"label":"查找","role":"Button"}}),
        ];
        let click = json!({"click":{"name":"查找","role":"Button"}});
        let steps = [click.clone(), json!({"press_key":{"key":"Escape"}}), click];
        let mut calls = vec![batch(json!({"steps":steps}))];
        assert_eq!(remaining(&mut calls, Some("excel"), "Word", &history), None);
        assert_eq!(remaining(&mut calls, Some("word"), "Word", &history), Some(1));
        assert_eq!(calls[0].json()["steps"], json!(&steps[1..]));
    }

    // On the current-thread runtime this job cannot finish before the test yields.
    fn pending_draft(destination: Option<&str>, out: Outcome) -> Parallel {
        Parallel {
            request: Flight {
                rx: watch::channel(None).1,
                job: tokio::spawn(async move { (out, Instant::now()) }),
                released: 0,
                first: None,
                done: false,
            },
            destination: destination.map(str::to_owned),
            started: Instant::now(),
            for_review: false,
        }
    }

    #[tokio::test]
    async fn handoff_never_waits_for_a_draft_even_after_a_switch() {
        for destination in [Some("chrome"), None] {
            let mut early = pending_draft(destination, Outcome::Answer("需要新画面".into()));
            assert!(!early.ready(Trace::run(None)));
            assert!(early.for_review);
            tokio::task::yield_now().await;
            assert!(early.ready(Trace::run(None)));
            let mut messages = Vec::new();
            assert!(early.join(Trace::run(None), "Chrome", None, &mut messages, &[]).await.is_none());
            assert_eq!(messages.len(), 1);
        }
    }

    #[tokio::test]
    async fn failed_handoff_gives_the_agent_the_receipts_and_whole_late_draft_without_dispatch() {
        let mut cp = super::super::LiveCheckpoint::default();
        cp.receive("查找并打开记录", None);
        cp.todo.omni_receipts = vec![
            json!({"tool":"click","args":{"name":"查找"},"ok":true,"result":"已点击"}),
            json!({"tool":"click","args":{"name":"打开"},"ok":false,"result":"没有匹配的控件"}),
        ];
        cp.prepare(vec![json!({"role":"system","content":"rules"})]);
        let args = json!({"steps":[{"click":{"name":"查找"}},{"click":{"name":"打开"}}],"observe":true});
        let mut early = pending_draft(None, Outcome::Tools {
            calls: vec![batch(args.clone())],
            content: "操作草稿".into(),
            reasoning: String::new(),
            response_items: vec![],
        });
        early.for_review = true;
        assert!(!early.ready(Trace::run(None)));
        assert_eq!(cp.messages[5]["content"], cp.todo.omni_receipts[1].to_string());
        tokio::task::yield_now().await;
        assert!(early.ready(Trace::run(None)));
        assert!(early.join(Trace::run(None), "桌面", None, &mut cp.messages, &cp.todo.omni_receipts).await.is_none());
        let input = super::super::live_prompt::project(&cp.messages, Default::default(), None, false, None);
        assert_eq!(input[3]["content"], cp.todo.omni_receipts[0].to_string());
        assert_eq!(input[5]["content"], cp.todo.omni_receipts[1].to_string());
        assert_eq!(input[6]["role"], "user");
        let draft = input[6]["content"].as_str().unwrap();
        assert!(draft.contains("未发送"));
        assert!(draft.contains(&json!({"text":"操作草稿","calls":[{"tool":"run_steps","args":args}]}).to_string()));
    }

    #[test]
    fn parallel_turn_never_releases_a_repeat_or_a_view_from_before_the_switch() {
        let app = "Chrome";
        let open = json!({"tool":"open_url","url":"https://www.rust-lang.org/"});
        let replay = json!({"tool":"switch_app","app_name":"Google Chrome"});
        assert!(independent(&[batch(json!({"steps":[open]}))], app));
        for bad in [replay, json!({"tool":"click","ref_id":2}), json!({"click":{"x":35,"y":14}}),
                    json!({"tool":"finish","result":"完成"})] {
            assert!(!independent(&[batch(json!({"steps":[open,bad]}))],app));
        }
        let switch = ToolCall { name:"switch_app".into(), args:json!({"app_name":"chrome"}).to_string(),
            ..Default::default() };
        assert!(!independent(&[switch],app));
    }

    #[test]
    fn pure_ui_releases_at_comma_and_keeps_final_readback() {
        let drag = json!({"tool":"drag","points":[[10,20],[20,30],[40,50]]});
        let click = json!({"tool":"click","args":{"x":123,"y":80}});
        let first = batch(json!({"interval_ms":80,"steps":[drag]}));
        assert!(live_batch::stream_prefix(first.clone(), false).is_none());
        let head = live_batch::stream_prefix(first, true).unwrap();
        let full = batch(json!({"interval_ms":80,"steps":[drag,click],
            "observe":{"include_screenshot":true}}));
        let held = live_batch::stream_prefix(
            batch(json!({"interval_ms":80,"steps":[drag,click]})),
            false,
        )
        .unwrap();
        assert_eq!(held.json(), head.json());
        let complete = live_batch::dispatch(std::slice::from_ref(&full), true);
        let ext = extend(
            Outcome::Tools {
                calls: vec![full],
                content: String::new(),
                reasoning: String::new(),
                response_items: vec![],
            },
            &head,
            1,
        )
        .unwrap();
        assert_eq!(complete.len(), 2);
        assert_eq!(complete.len(), ext.steps.len());
        assert_eq!(ext.readback(1), None);
        for (a, b) in complete.iter().zip(&ext.steps) {
            assert_eq!(a.args(&[]).unwrap(), b.args(&[]).unwrap());
            assert_eq!((a.number, a.total), (b.number, b.total));
        }
        let mut tail = ext.steps.into_iter().skip(1);
        let last = tail.next().unwrap();
        let args = last.args(&[]).unwrap();
        assert_eq!(args["steps"], json!([click]));
        assert_eq!(args["interval_ms"], 80);
        assert_eq!(args["observe"]["include_screenshot"], true);
        assert_eq!(last.number, 2);
        assert!(tail.next().is_none());
        assert!(!extends(
            &head,
            &batch(json!({"interval_ms":80,"steps":[click,drag]}))
        ));
    }

    #[test]
    fn completed_wait_uses_the_final_observation_options_without_replay() {
        let wait = json!({"tool":"wait","ms":5000});
        let head = live_batch::stream_prefix(batch(json!({"steps":[wait]})), false).unwrap();
        for observe in [json!({}), json!({"include_controls":true}), json!(false)] {
            let full = batch(json!({"steps":[wait],"observe":observe}));
            let ext = extend(
                Outcome::Tools {
                    calls: vec![full],
                    content: String::new(),
                    reasoning: String::new(),
                    response_items: vec![],
                },
                &head,
                1,
            ).unwrap();
            assert_eq!(ext.readback(1), observe.is_object().then_some(observe));
            assert_eq!(ext.steps.into_iter().skip(1).count(), 0);
        }
    }

    #[test]
    fn late_metadata_and_suffix_are_accepted_without_replaying_the_prefix() {
        let step = json!({"tool":"sheet_update","args":{"rows":[["a"]] }});
        let old = batch(json!({"steps":[step]}));
        let new = batch(
            json!({"steps":[step,{"tool":"office_save","args":{}}],"interval_ms":80}),
        );
        let complete = live_batch::dispatch(std::slice::from_ref(&new), true);
        let ext = extend(
            Outcome::Tools {
                calls: vec![new],
                content: "".into(),
                reasoning: "".into(),
                response_items: vec![],
            },
            &old,
            1,
        )
        .unwrap();
        assert_eq!(complete.len(), 2);
        assert_eq!(complete.len(), ext.steps.len());
        for (a, b) in complete.iter().zip(&ext.steps) {
            assert_eq!(a.args(&[]).unwrap(), b.args(&[]).unwrap());
            assert_eq!((a.number, a.total), (b.number, b.total));
        }
        let mut tail = ext.steps.into_iter().skip(1);
        let save = tail.next().unwrap();
        assert_eq!(save.call.name, "office_save");
        assert!(tail.next().is_none());
    }
    #[test]
    fn provider_replacement_and_missing_final_cannot_reissue_edits() {
        let old = batch(json!({"steps":[{"tool":"a","args":{"value":1}}]}));
        let different = batch(json!({"steps":[{"tool":"a","args":{"value":2}}]}));
        assert!(!extends(&old, &different));
        assert!(!extends(
            &old,
            &ToolCall {
                id: "other".into(),
                ..old.clone()
            }
        ));
        assert!(extend(Outcome::Failed, &old, 1).is_none());
    }
}
