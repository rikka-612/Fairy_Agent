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

const COLLABORATION: &str = "你和实时模型共同完成用户任务。实时模型响应较快，能连续观察最新画面，但桌面操作能力相对有限。
你可以结合双方的工具能力和任务进展判断如何分工。如果你拥有更适合当前工作的操作手段，可以主动提出接手，说明你能完成哪些工作、具备哪些优势以及方案成立的条件。
你的思考需要时间。如果画面变化可能使具体操作失效，可以提供仍然适用的思路，交由实时模型结合最新画面判断。";

fn share_plan() -> Value {
    json!({"type":"function","function":{
        "name":"share_plan","description":"给实时模型发送建议或提出接手。消息本身不执行操作，也不改变桌面控制权。",
        "parameters":{"type":"object","properties":{
            "message":{"type":"string","description":"给实时模型的消息，可说明方案、适用条件或能接手的部分。"},
            "request_next_frame":{"type":"boolean","description":"是否在实时模型继续操作时，再接收一次窗口画面和操作记录进行分析。"}
        },"required":["message"]}
    }})
}

fn planning_message(text: String, image: Option<&str>) -> Value {
    let content = match image {
        Some(jpeg) => json!([{"type":"text","text":text},
            {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{jpeg}")}}]),
        None => Value::String(text),
    };
    json!({"role":"user","content":content})
}

// Only the public reply and proposed calls cross the model boundary.
fn preview(out: &Outcome) -> Value {
    match out {
        Outcome::Tools { calls, content, .. } => json!({"text":content,
            "calls":calls.iter().map(|c| json!({"tool":c.name,"args":c.json()})).collect::<Vec<_>>()}),
        Outcome::Answer(text) => json!({"text":text}),
        Outcome::Failed => Value::Null,
    }
}

// Planning owns only a model request. The desktop stays with the realtime model.
pub(super) struct Parallel {
    request: Flight,
    draft: Option<(Instant, Outcome)>,
    generation: u64,
    responsive: bool,
    destination: Option<String>,
    started: Instant,
    pub(super) for_review: bool,
}

impl Parallel {
    pub fn start(app: &AppHandle, run: &crate::live::Run, current: &str, image: Option<&str>) -> Self {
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
        let mut menu = live_context::menu(&mut tools, &checkpoint.loaded_tools);
        menu.as_array_mut().unwrap().push(share_plan());
        let mut prompt = format!("你是执行 Agent（Terra）。{COLLABORATION}\n{origin}交接时框架会自动读取最新窗口画面和控件。\
            实时模型逐轮看画面，可点击、两点拖动、按键、输入、滚动和切换应用。你的回复会随新画面提供给它。\
            你可以通过 share_plan 发消息或请求新画面，也可以预写工具调用。\
            思考期间实时模型仍在操作，画面也可能自行变化。交接时能与回执衔接的预写步骤可直接执行，其余作为参考。");
        if image.is_some() { prompt.push_str("\n附图为本轮操作前的窗口画面。"); }
        input.push(planning_message(prompt, image));
        let started = Instant::now();
        Trace::run(Some(&run.key)).record("executor_parallel_started",
            json!({"actions":run.direct.calls.len(),"has_image":image.is_some()}),
            || json!({"messages":crate::live::trace::model_messages(&input)}));
        let request = Flight::start(app.clone(), run.key.clone(), checkpoint.generation + 1, 0,
            input, menu, ModelErrors::default().channel(), checkpoint.todo.responsive);
        Self { request, draft: None, generation: checkpoint.generation + 1, responsive: checkpoint.todo.responsive,
            destination: destination.map(live_window::key), started, for_review: false }
    }

    // A visual turn never waits for planning. Keep the last reply while the requested
    // follow-up is in flight, including if the realtime model hands off meanwhile.
    async fn collect(&mut self, trace: Trace<'_>) -> Option<bool> {
        if self.request.done() || !self.request.job.is_finished() { return None; }
        let out = self.request.next(true, trace).await;
        if matches!(out, Outcome::Failed) { return None; }
        let mut next = false;
        if let Outcome::Tools { calls, .. } = &out {
            for call in calls.iter().filter(|c| c.name == "share_plan") {
                self.for_review = true;
                next |= call.json()["request_next_frame"] == true;
            }
        }
        self.draft = Some((self.started, out));
        Some(next)
    }

    async fn update(&mut self, trace: Trace<'_>, state: &mut Value) -> bool {
        let next = self.collect(trace).await;
        if !self.request.done() {
            state["执行 Agent 正在并行分析（毫秒）"] = json!(self.started.elapsed().as_millis());
        }
        let Some((at, out)) = &self.draft else { return false };
        let age = at.elapsed().as_millis();
        let draft = preview(out);
        if let Some(next) = next {
            trace.record("executor_parallel_shared", json!({"age_ms":age,"request_next_frame":next}), || draft.clone());
        }
        state["执行 Agent 的消息和预写（尚未执行）"] = json!({"请求发起距今毫秒":age,"内容":draft});
        next == Some(true)
    }

    pub async fn share(&mut self, app: &AppHandle, key: &str, state: &mut Value, image: &str) {
        if self.update(Trace::run(Some(key)), state).await {
            let input = vec![
                json!({"role":"system","content":format!("你是并行分析的执行 Agent（Terra）。{COLLABORATION}\n实时模型正在操作，你可以根据这次画面和回执更新建议、提出接手或再请求画面。{}",
                    live_context::AGENT)}),
                planning_message(state.to_string(), Some(image)),
            ];
            self.started = Instant::now();
            self.request = Flight::start(app.clone(), key.into(), self.generation, 0, input,
                json!([share_plan()]), ModelErrors::default().channel(), self.responsive);
        }
    }

    pub fn ready(&mut self, trace: Trace<'_>) -> bool {
        if self.request.job.is_finished() {
            return true;
        }
        // The executor can act before this draft arrives. Keep it for the
        // next model turn as context, without dispatching it over newer work.
        self.for_review = true;
        trace.event("executor_parallel_pending", json!({"elapsed_ms":self.started.elapsed().as_millis()}));
        self.draft.is_some()
    }

    pub async fn join(mut self, trace: Trace<'_>, target: &str, window: Option<super::WindowTarget>,
        messages: &mut Vec<Value>, history: &[Value]) -> Option<Outcome>
    {
        let waiting = Instant::now();
        self.collect(trace).await;
        let (at, mut out) = self.draft?;
        let draft = preview(&out);
        trace.record("executor_parallel_draft", json!({"age_ms":at.elapsed().as_millis(),
            "calls":draft["calls"].as_array().map_or(0, Vec::len)}), || draft.clone());
        let skipped = match &mut out {
            Outcome::Tools { calls, response_items, .. } if !self.for_review && window.is_some_and(live_window::visible) => {
                let matched = remaining(calls, self.destination.as_deref(), target, history);
                if matched.is_some_and(|n| n > 0) {
                    // The provider's original envelope still contains the completed prefix.
                    response_items.clear();
                }
                matched
            }
            _ => None,
        };
        if skipped.is_none() {
            messages.push(json!({"role":"user","content":format!(
                "（系统）这是你在交接前发起的预写，距今 {} 毫秒，框架未发送这些调用。请结合实际回执和当前状态判断哪些步骤仍适用。\n{draft}", at.elapsed().as_millis())}));
        }
        trace.event("executor_parallel_joined", json!({"reused":skipped.is_some(),
            "skipped":skipped,"receipts":history.len(),"for_review":self.for_review,
            "elapsed_ms":at.elapsed().as_millis(),"wait_ms":waiting.elapsed().as_millis()}));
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
            draft: None, generation: 1, responsive: true,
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

    #[test]
    fn planning_sends_the_frame_to_the_model_but_omits_pixels_from_the_log() {
        let message = planning_message("操作前".into(), Some("YWJj"));
        assert_eq!(message["content"][0]["text"], "操作前");
        assert_eq!(message["content"][1]["image_url"]["url"], "data:image/jpeg;base64,YWJj");
        let logged = crate::live::trace::model_messages(&[message]);
        assert_eq!(logged[0]["content"][1], json!({"attachment_omitted":true,"type":"image_url"}));
        assert_eq!(planning_message("目标".into(), None)["content"], "目标");
    }

    #[tokio::test]
    async fn a_plan_can_request_a_frame_without_acting_or_blocking_the_live_turn() {
        let message = json!({"message":"可以接手后半段，目标还在变化。","request_next_frame":true});
        let mut plan = pending_draft(None, Outcome::Tools {
            calls: vec![ToolCall { name:"share_plan".into(), args:message.to_string(), ..Default::default() }],
            content: String::new(), reasoning: "private".into(), response_items: vec![json!("opaque")],
        });
        let trace = Trace::run(None);
        let mut state = json!({});
        assert!(!plan.update(trace, &mut state).await);
        assert!(state["执行 Agent 正在并行分析（毫秒）"].is_number());
        assert!(!plan.for_review);
        tokio::task::yield_now().await;
        state = json!({});
        assert!(plan.update(trace, &mut state).await);
        assert!(state.get("执行 Agent 正在并行分析（毫秒）").is_none());
        let note = &state["执行 Agent 的消息和预写（尚未执行）"];
        assert_eq!(note["内容"], json!({"text":"","calls":[{"tool":"share_plan","args":message}]}));
        assert!(note["请求发起距今毫秒"].is_number());
        assert!(plan.for_review);
        assert!(!plan.update(trace, &mut state).await);

        // The next frame has gone to the planner but the realtime model hands off now.
        plan.request = pending_draft(None, Outcome::Answer("稍后才到".into())).request;
        assert!(plan.ready(trace));
        let mut messages = Vec::new();
        assert!(plan.join(trace, "当前窗口", None, &mut messages, &[]).await.is_none());
        assert!(messages[0]["content"].as_str().unwrap().contains("可以接手后半段"));
    }

    #[tokio::test]
    async fn a_fresh_plan_replaces_the_old_one_and_the_original_calls_survive_handoff() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, Outcome::Answer("第一次建议".into()));
        tokio::task::yield_now().await;
        let mut state = json!({});
        assert!(!plan.update(trace, &mut state).await);
        assert!(state.to_string().contains("第一次建议"));
        let args = json!({"steps":[{"tool":"click","x":35,"y":52}]});
        plan.request = pending_draft(None, Outcome::Tools {
            calls:vec![batch(args.clone())], content:String::new(), reasoning:String::new(), response_items:vec![],
        }).request;
        tokio::task::yield_now().await;
        assert!(!plan.update(trace, &mut state).await);
        assert!(!state.to_string().contains("第一次建议"));
        assert!(!plan.for_review);
        let mut messages = Vec::new();
        assert!(plan.join(trace, "当前窗口", None, &mut messages, &[]).await.is_none());
        assert!(messages[0]["content"].as_str().unwrap().contains(&args.to_string()));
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
