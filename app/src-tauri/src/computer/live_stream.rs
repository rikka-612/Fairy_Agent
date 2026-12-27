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

const COLLABORATION: &str = "你是 Fairy 的执行 Agent，与实时模型共同完成用户的任务。当前由实时模型操作桌面，你负责并行分析、提供协助并决定由谁执行剩余任务。目标是高效、准确地完成用户的要求。

双方的能力与局限
实时模型响应快，能持续观察画面，擅长快速反应、连续操作和把握时机。它可以按控件名称、文字、图标或画面坐标点击，也能按键、输入文字、滚动和切换应用。它的精细定位可能有偏差，拖动仅支持两点间的直线，可用工具较少，可能在复杂规划、长步骤执行和纠错上遇到困难。
你擅长复杂任务理解、规划、推理和错误分析。接手后可以读取控件、放大局部画面，通过控件标识或截图像素精确定位，沿连续多点轨迹拖动，批量执行操作。你还可以用专用工具处理 Word、Excel、PowerPoint 文档、网页、文件和图片，有时能用更少的步骤完成任务。
你每轮观察和思考通常需要数秒，期间画面和环境可能变化。需要连续反馈或把握操作时机时，你的响应速度可能不足。

如何协助实时模型
你可以在 message 中说明当前场景、界面状态和对象之间的关系，用可见特征、相对位置或参照物定位目标。实时模型的点击和拖动坐标按整幅画面归一化，左上角 (0,0)，右下角 (1000,1000)。你自己的工具仍使用截图像素。
你可以给出操作方法、策略和预期的画面变化，也可以对照操作目标、实际落点、回执和后续画面，说明哪里偏离了预期、可能的原因和调整办法。工具可用时还可以预写后续步骤。
结合用户要求和更正、当前画面、执行时间线、操作及回执、求助和复核结果判断实际效果。时间线从本次任务开始计时，第 0 帧对应连续看图前的操作。输入已发送不代表取得了预期效果。任务目标、操作方法和界面布局可能持续有效，对象位置和界面状态可能已经变化。结合信息产生的时间和此后的操作判断哪些信息仍适用。

如何决定是否接手
每轮分析都用 decide_execution 明确选择执行者。综合考虑任务所需的理解、规划、精度和工具，操作的实时性要求和你的响应延迟，以及双方完成剩余任务各自需要的时间、步骤和成功可能性。
实时模型是否取得了有效进展，是否反复遇到相同的困难，能否识别和纠正错误？继续指导与直接接手相比，哪种方式更有利于完成任务？
你可以从一开始就接手，也可以随进展重新判断。即使实时模型能够完成任务，你也可以基于效率、准确性或工具优势接手。画面过时后，任务性质和能力需求仍可能不变，你可以据此决定分工，接手后再结合最新画面和回执确定具体操作。
每轮独立判断，在 reason 中简要说明为什么所选执行者适合完成剩余任务。选择 realtime 表示实时模型继续操作，message 给出建议或协助。选择 executor 表示由你接手，message 说明交接事项。求助不改变操作权。交接前实时模型仍可继续操作，双方不会同时操作桌面。";

const AUTO_PROGRESS: &str = "实时模型继续操作时，新操作或进度报告变化会触发新一轮分析，届时会收到最新画面和操作记录。";
const ADVICE: &str = "执行 Agent 的消息和预写（尚未执行）";
const ANALYSIS_AGE: &str = "执行 Agent 正在并行分析（毫秒）";

fn decide_execution() -> Value {
    json!({"type":"function","function":{
        "name":"decide_execution","description":"决定由谁执行剩余任务，分别说明选择理由和协作事项。",
        "parameters":{"type":"object","properties":{
            "executor":{"type":"string","enum":["realtime","executor"],"description":"realtime 由实时模型继续操作。executor 由你在当前操作结束后接手。"},
            "reason":{"type":"string","description":"结合当前任务和实际进展，简要说明为什么选择该执行者。"},
            "message":{"type":"string","description":"发给实时模型的协作消息，可提供场景理解、目标定位、操作指导、策略或错误分析。接手时说明交接事项。"},
            "request_next_frame":{"type":"boolean","description":"实时模型继续操作时，即使没有新操作或进度，也再接收一次新画面和操作记录。"}
        },"required":["executor","reason","message"]}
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

// Times are relative to the run, not to the most recent parallel request.
pub(crate) struct Timeline {
    started: Instant,
    last_sent_ms: Option<u128>,
    events: Vec<Value>,
}

impl Timeline {
    fn new(started: Instant) -> Self {
        Self { started, last_sent_ms: None, events: Vec::new() }
    }

    pub(crate) fn record(&mut self, frame: usize, inputs: usize, event: &str) -> u128 {
        let ms = self.started.elapsed().as_millis();
        self.events.push(json!({"毫秒":ms,"帧":frame,"操作记录数":inputs,"事件":event}));
        ms
    }

    pub(crate) fn input(&mut self, frame: usize, inputs: usize, sent: bool) {
        let ms = self.record(frame, inputs, if sent { "输入已发送" } else { "输入未发送" });
        if sent { self.last_sent_ms = Some(ms); }
    }

    // The same frame can already carry advice addressed to the realtime model.
    fn decision_message(&self, state: &Value, image: &str) -> Value {
        let mut input = state.clone();
        let fields = input.as_object_mut().unwrap();
        fields.remove(ADVICE);
        fields.remove(ANALYSIS_AGE);
        let ms = self.started.elapsed().as_millis();
        input["执行时间线"] = json!({"任务已用毫秒":ms, "距上次发送输入毫秒":self.last_sent_ms.map(|t| ms-t),
            "事件（时间正序）":self.events});
        planning_message(input.to_string(), Some(image))
    }
}

// Only the public reply and proposed calls cross the model boundary.
fn preview(out: &Outcome) -> Value {
    match out {
        Outcome::Tools { calls, content, .. } => json!({"text":content,
            "calls":calls.iter().map(|c| {
                let mut args = c.json();
                if c.name == "decide_execution" && let Some(fields) = args.as_object_mut() {
                    fields.remove("reason");
                }
                json!({"tool":c.name,"args":args})
            }).collect::<Vec<_>>()}),
        Outcome::Answer(text) => json!({"text":text}),
        Outcome::Failed => Value::Null,
    }
}

// Planning owns only a model request. The desktop stays with the realtime model.
pub(crate) struct Parallel {
    request: Option<Flight>,
    frame: usize,
    inputs: usize,
    pub(crate) timeline: Timeline,
    // (report, reviewed) is only a change signal. Never include the text in a model request.
    last_report: Option<(String, bool)>,
    pending_report: Option<(String, bool)>,
    next_frame: bool,
    pub(super) questions: Vec<String>,
    sent: usize,
    draft: Option<(Instant, usize, Outcome)>,
    generation: u64,
    responsive: bool,
    destination: Option<String>,
    started: Instant,
    pub(super) for_review: bool,
}

impl Parallel {
    pub fn start(app: &AppHandle, run: &crate::live::Run, current: &str, image: Option<&str>) -> Self {
        let checkpoint = &run.checkpoint;
        let mut plan = Self {
            frame: 0, inputs: 0, timeline: Timeline::new(run.started),
            last_report: None, pending_report: None,
            request: None, next_frame: false, questions: Vec::new(), sent: 0, draft: None,
            generation: checkpoint.generation + 1, responsive: checkpoint.todo.responsive,
            destination: None, started: Instant::now(), for_review: false,
        };
        let pending = Value::Array(run.direct.iter()
            .map(|c| json!({"tool":c.name,"args":c.recorded_args()})).collect());
        let destination = run.direct.first().and_then(|c| c.args["app_name"].as_str());
        let target = destination.unwrap_or(current);
        let (mut input, mut tools) = desktop_request(target, &run.goal,
            DesktopMode::Live { shared: crate::kit::shared_builtins() });
        input.push(json!({"role":"user","content":run.goal}));
        let origin = if run.direct.is_empty() {
            "实时模型正在看当前窗口，从本轮操作前开始。".into()
        } else if destination.is_some() {
            format!("实时模型正在执行 {pending}。假设第一步已成功且目标窗口已在前台，从切换后开始，不重复该切换。")
        } else {
            format!("实时模型正在执行 {pending}。从本轮操作前开始，包含实时模型正在尝试的动作。")
        };
        checkpoint.todo.remind(&mut input, Some(target), "");
        let mut menu = live_context::menu(&mut tools, &checkpoint.loaded_tools);
        menu.as_array_mut().unwrap().push(decide_execution());
        let mut prompt = format!("{COLLABORATION}\n{AUTO_PROGRESS}\n{origin}交接时框架会自动读取最新窗口画面和控件。\
            你的公开回复和预写工具调用会提供给实时模型。预写本身不接手。\
            接手时能与回执衔接的预写步骤可直接执行，其余作为参考。");
        if image.is_some() { prompt.push_str("\n附图为本轮操作前的窗口画面。"); }
        input.push(planning_message(prompt, image));
        plan.started = Instant::now();
        Trace::run(Some(&run.key)).record("executor_parallel_started",
            json!({"actions":run.direct.len(),"has_image":image.is_some()}),
            || json!({"messages":crate::live::trace::model_messages(&input)}));
        plan.request = Some(Flight::start(app.clone(), run.key.clone(), plan.generation, 0,
            input, menu, ModelErrors::default().channel(), plan.responsive));
        plan.destination = destination.map(live_window::key);
        plan
    }

    pub(crate) fn ask(&mut self, question: String) {
        self.questions.push(question);
    }

    pub(crate) fn progress(&mut self, frame: usize, inputs: usize, text: String) {
        self.timeline.record(frame, inputs, "报告进度");
        self.pending_report = Some((text, false));
    }

    pub(crate) fn incomplete(&mut self, frame: usize, inputs: usize, text: String) {
        self.timeline.record(frame, inputs, "SystemOne 复核未完成");
        self.pending_report = Some((text, true));
    }

    // Polled alongside the visual socket. Only the dispatcher can act on this decision.
    pub(crate) async fn receive(&mut self, trace: Trace<'_>) -> Option<String> {
        let Some(request) = &mut self.request else { return std::future::pending().await };
        let out = request.next(true, trace).await;
        self.request = None;
        let mut decision = Value::Null;
        let mut takeover = None;
        if let Outcome::Tools { calls, .. } = &out {
            for call in calls.iter().filter(|c| c.name == "decide_execution") {
                let args = call.json();
                match (args["executor"].as_str(), args["reason"].as_str(), args["message"].as_str()) {
                    (Some("executor"), Some(reason), Some(_)) => {
                        takeover = Some(reason.to_owned());
                        decision = args;
                        self.next_frame = false;
                        break;
                    }
                    (Some("realtime"), Some(_), Some(_)) => {
                        self.next_frame |= args["request_next_frame"] == true;
                        decision = args;
                    }
                    _ => {}
                }
            }
        }
        trace.record("executor_parallel_received", json!({"age_ms":self.started.elapsed().as_millis(),
            "frame":self.frame,"based_on_inputs":self.inputs,
            "executor":decision["executor"],"request_next_frame":self.next_frame,"failed":matches!(out, Outcome::Failed)}),
            || decision);
        self.draft = Some((self.started, self.inputs, out));
        takeover
    }

    // Also check at action boundaries, including between calls from one response.
    pub(crate) async fn collect(&mut self, trace: Trace<'_>) -> Option<String> {
        if self.request.as_ref().is_some_and(|r| r.job.is_finished()) {
            return self.receive(trace).await;
        }
        None
    }

    fn update(&self, state: &mut Value) {
        if let Some((at, inputs, out)) = &self.draft {
            state[ADVICE] = json!({
                "发起分析时已有的操作记录数":inputs,
                "请求发起距今毫秒":at.elapsed().as_millis(),
                "内容":if matches!(out, Outcome::Failed) { json!({"error":"执行 Agent 并行分析未返回结果"}) } else { preview(out) }
            });
        }
        if self.request.is_some() {
            state[ANALYSIS_AGE] = json!(self.started.elapsed().as_millis());
        } else {
            state.as_object_mut().unwrap().remove(ANALYSIS_AGE);
        }
    }

    // The same frame is available both at capture and when the executor finishes mid-turn.
    // Advance the cursor only when starting a request, coalescing intervening work.
    fn follow_up(&mut self, state: &mut Value, frame: usize) -> bool {
        if self.request.is_some() || self.frame == frame { return false; }
        let inputs = state["输入记录（时间正序）"].as_array().map_or(0, Vec::len);
        let report_changed = self.pending_report.is_some() && self.pending_report != self.last_report;
        let changed = inputs != self.inputs || report_changed;
        if !changed && !self.next_frame && self.sent == self.questions.len() { return false; }
        self.frame = frame;
        self.inputs = inputs;
        if self.pending_report.is_some() { self.last_report = self.pending_report.take(); }
        if self.sent < self.questions.len() {
            state["实时模型给执行 Agent 的求助"] = json!(self.questions[self.sent..]);
            self.sent = self.questions.len();
        }
        self.next_frame = false;
        true
    }

    pub(crate) fn share(&mut self, app: &AppHandle, key: &str, state: &mut Value, image: &str, frame: usize) {
        if self.follow_up(state, frame) {
            let input = vec![
                json!({"role":"system","content":format!("{COLLABORATION}\n本轮是并行分析，只提供 decide_execution。{AUTO_PROGRESS}\n{}", live_context::AGENT)}),
                self.timeline.decision_message(state, image),
            ];
            self.started = Instant::now();
            Trace::run(Some(key)).record("executor_parallel_followup", json!({"questions":self.sent,
                "frame":frame,"inputs":self.inputs}),
                || json!({"messages":crate::live::trace::model_messages(&input)}));
            self.request = Some(Flight::start(app.clone(), key.into(), self.generation, 0, input,
                json!([decide_execution()]), ModelErrors::default().channel(), self.responsive));
        }
        self.update(state);
    }

    pub fn ready(&mut self, trace: Trace<'_>) -> bool {
        if self.request.as_ref().is_none_or(|r| r.job.is_finished()) {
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
        let (at, inputs, mut out) = self.draft?;
        if matches!(out, Outcome::Failed) { return None; }
        let draft = preview(&out);
        trace.record("executor_parallel_draft", json!({"age_ms":at.elapsed().as_millis(),
            "calls":draft["calls"].as_array().map_or(0, Vec::len)}), || draft.clone());
        let skipped = match &mut out {
            Outcome::Tools { calls, response_items, .. } if !self.for_review && window.is_some_and(live_window::visible) => {
                // The coordination tool has already been consumed, never dispatch it as a desktop step.
                let count = calls.len();
                calls.retain(|c| c.name != "decide_execution");
                if calls.len() != count { response_items.clear(); }
                let matched = if calls.is_empty() { None } else { remaining(calls, self.destination.as_deref(), target, history) };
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
                "（系统）这是你在交接前发起的预写，距今 {} 毫秒，当时有 {inputs} 条操作记录，当前有 {} 条，框架未发送这些调用。请结合实际回执和当前状态判断哪些步骤仍适用。\n{draft}", at.elapsed().as_millis(), history.len())}));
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
            frame: 0, inputs: 0, timeline: Timeline::new(Instant::now()),
            last_report: None, pending_report: None,
            draft: None, generation: 1, responsive: true, next_frame: false, questions: vec![], sent: 0,
            request: Some(Flight {
                rx: watch::channel(None).1,
                job: tokio::spawn(async move { (out, Instant::now()) }),
                released: 0,
                first: None,
                done: false,
            }),
            destination: destination.map(str::to_owned),
            started: Instant::now(),
            for_review: false,
        }
    }

    #[test]
    fn execution_decision_requires_role_reason_and_message() {
        let tools = llm::tools_to_responses(&json!([decide_execution()]));
        let tool = &tools[0];
        assert_eq!(tool["name"], "decide_execution");
        let params = &tool["parameters"];
        assert_eq!(params["required"], json!(["executor","reason","message"]));
        assert_eq!(params["properties"]["executor"]["enum"], json!(["realtime","executor"]));
        assert_eq!(params["properties"]["reason"]["type"], "string");
        assert_eq!(params["properties"]["message"]["type"], "string");
        assert_eq!(params["properties"]["request_next_frame"]["type"], "boolean");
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
        let message = json!({"executor":"realtime","reason":"目标还在变化。","message":"可以接手后半段。","request_next_frame":true});
        let mut plan = pending_draft(None, Outcome::Tools {
            calls: vec![ToolCall { name:"decide_execution".into(), args:message.to_string(), ..Default::default() }],
            content: String::new(), reasoning: "private".into(), response_items: vec![json!("opaque")],
        });
        let trace = Trace::run(None);
        let mut state = json!({});
        assert!(plan.collect(trace).await.is_none());
        plan.update(&mut state);
        assert!(state["执行 Agent 正在并行分析（毫秒）"].is_number());
        assert!(!plan.for_review);
        tokio::task::yield_now().await;
        state = json!({});
        assert!(plan.collect(trace).await.is_none());
        plan.update(&mut state);
        assert!(plan.follow_up(&mut state, 1));
        assert!(state.get("执行 Agent 正在并行分析（毫秒）").is_none());
        let note = &state["执行 Agent 的消息和预写（尚未执行）"];
        assert_eq!(note["内容"], json!({"text":"","calls":[{"tool":"decide_execution",
            "args":{"executor":"realtime","message":"可以接手后半段。","request_next_frame":true}}]}));
        assert!(note["请求发起距今毫秒"].is_number());
        assert!(!plan.follow_up(&mut state, 1));

        // A transport failure can still end the session before the follow-up returns.
        plan.request = pending_draft(None, Outcome::Answer("稍后才到".into())).request;
        assert!(plan.ready(trace));
        let mut messages = Vec::new();
        assert!(plan.join(trace, "当前窗口", None, &mut messages, &[]).await.is_none());
        assert!(messages[0]["content"].as_str().unwrap().contains("可以接手后半段"));
    }

    fn coordination(args: Value) -> Outcome {
        Outcome::Tools {
            calls: vec![ToolCall {name:"decide_execution".into(),args:args.to_string(),..Default::default()}],
            content: String::new(), reasoning: String::new(), response_items: vec![],
        }
    }

    #[tokio::test]
    async fn a_decision_sees_receipts_help_and_review_without_the_previous_choice_or_progress() {
        let mut plan = pending_draft(None, coordination(json!({
            "executor":"realtime","reason":"需要实时观察","message":"上一轮建议"
        })));
        let hit = json!({"tool":"click","args":{"name":"目标"},"ok":true,"实际目标":"其他控件"});
        let mut state = json!({
            "本轮目标":"更改选项","用户原话（时间正序）":["更改选项","请改第二项"],
            "输入记录（时间正序）":[hit,hit],"当前操作记录数":2,"上次操作回执":hit,
            "SystemOne 最近一次完成复核":{"结果":"未完成","复核时的操作记录数":1},
            "上轮工具错误":[{"error":"参数缺失"}]
        });
        // The same frame was already sent while a previous analysis was running.
        plan.update(&mut state);
        assert!(state[ANALYSIS_AGE].is_number());
        assert!(plan.receive(Trace::run(None)).await.is_none());
        plan.incomplete(1, 1, "已完成".into());
        plan.progress(2, 2, "已选好".into());
        plan.ask("该怎么选？".into());
        assert!(plan.follow_up(&mut state, 2));
        let before = plan.timeline.decision_message(&state, "YWJj");
        assert!(!before.to_string().contains(ANALYSIS_AGE));
        plan.update(&mut state);
        let message = plan.timeline.decision_message(&state, "YWJj");
        assert_eq!(message["content"][1]["image_url"]["url"], "data:image/jpeg;base64,YWJj");
        let mut input: Value = serde_json::from_str(message["content"][0]["text"].as_str().unwrap()).unwrap();
        let timeline = input.as_object_mut().unwrap().remove("执行时间线").unwrap();
        assert_eq!(timeline["事件（时间正序）"][0]["事件"], "SystemOne 复核未完成");
        assert_eq!(input, json!({
            "本轮目标":"更改选项","用户原话（时间正序）":["更改选项","请改第二项"],
            "输入记录（时间正序）":[hit,hit],"当前操作记录数":2,"上次操作回执":hit,
            "上轮工具错误":[{"error":"参数缺失"}],"实时模型给执行 Agent 的求助":["该怎么选？"],
            "SystemOne 最近一次完成复核":{"结果":"未完成","复核时的操作记录数":1}
        }));
        assert!(state.get("执行时间线").is_none());
        assert!(!state.to_string().contains("已选好"));
        assert!(!state.to_string().contains("需要实时观察"));
        assert_eq!(state[ADVICE]["内容"]["calls"][0]["args"]["message"], "上一轮建议");
    }

    #[tokio::test]
    async fn timeline_preserves_empty_turns_and_repeated_reviews_at_the_same_input_count() {
        let mut plan = pending_draft(None, Outcome::Answer("继续".into()));
        plan.receive(Trace::run(None)).await;
        let mut state = json!({"输入记录（时间正序）":[{"ok":true},{"ok":false}]});
        plan.timeline.input(0, 1, true);
        let sent = plan.timeline.last_sent_ms;
        plan.timeline.input(1, 2, false);
        assert_eq!(plan.timeline.last_sent_ms, sent);
        assert!(plan.follow_up(&mut state, 2));
        plan.timeline.record(2, 2, "空响应");
        assert!(!plan.follow_up(&mut state, 3));
        for (frame, report) in [(3, "我已完成"), (4, "完成了")] {
            plan.timeline.record(frame, 2, "文字报告完成");
            plan.incomplete(frame, 2, report.into());
            assert!(plan.follow_up(&mut state, frame + 1));
        }
        let message = plan.timeline.decision_message(&state, "YWJj");
        let input: Value = serde_json::from_str(message["content"][0]["text"].as_str().unwrap()).unwrap();
        let timing = &input["执行时间线"];
        assert_eq!(timing["距上次发送输入毫秒"], timing["任务已用毫秒"].as_u64().unwrap() - sent.unwrap() as u64);
        let events = timing["事件（时间正序）"].as_array().unwrap();
        assert_eq!(events.len(), 7);
        assert_eq!(events[2]["事件"], "空响应");
        for (index, frame) in [(4, 3), (6, 4)] {
            assert_eq!(events[index]["帧"], frame);
            assert_eq!(events[index]["操作记录数"], 2);
            assert_eq!(events[index]["事件"], "SystemOne 复核未完成");
        }
        assert!(!message.to_string().contains("完成了"));
        plan.incomplete(5, 2, "完成了".into());
        assert!(!plan.follow_up(&mut state, 6));
    }

    #[tokio::test]
    async fn progress_accumulates_while_busy_and_the_returned_advice_keeps_its_basis() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, Outcome::Answer("首轮建议".into()));
        let mut state = json!({"输入记录（时间正序）":[{"ok":true}]});
        assert!(!plan.follow_up(&mut state, 1));
        state["输入记录（时间正序）"] = json!([{"ok":true},{"ok":false},{"ok":true}]);
        assert!(!plan.follow_up(&mut state, 2));
        assert!(plan.receive(trace).await.is_none());
        plan.update(&mut state);
        assert!(plan.follow_up(&mut state, 2));
        assert_eq!(plan.inputs, 3);
        assert_eq!(state["执行 Agent 的消息和预写（尚未执行）"]["发起分析时已有的操作记录数"], 0);

        plan.request = pending_draft(None, Outcome::Answer("第二轮建议".into())).request;
        state["输入记录（时间正序）"].as_array_mut().unwrap().push(json!({"ok":false}));
        assert!(!plan.follow_up(&mut state, 3));
        assert!(plan.receive(trace).await.is_none());
        plan.update(&mut state);
        assert!(plan.follow_up(&mut state, 3));
        assert_eq!(plan.inputs, 4);
        assert_eq!(state["执行 Agent 的消息和预写（尚未执行）"]["发起分析时已有的操作记录数"], 3);
        assert!(!plan.follow_up(&mut state, 4));
    }

    #[tokio::test]
    async fn progress_only_wakes_once_and_an_explicit_frame_request_needs_a_new_frame() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, Outcome::Answer("建议".into()));
        assert!(plan.receive(trace).await.is_none());
        let mut state = json!({});
        plan.progress(0, 0, "正在读取".into());
        assert!(plan.follow_up(&mut state, 1));
        plan.progress(1, 0, "正在读取".into());
        assert!(!plan.follow_up(&mut state, 2));
        plan.progress(2, 0, "读取完毕".into());
        assert!(plan.follow_up(&mut state, 3));
        plan.request = pending_draft(None, coordination(json!({"executor":"realtime","reason":"画面仍在变化","message":"继续观察","request_next_frame":true}))).request;
        assert!(plan.receive(trace).await.is_none());
        assert!(!plan.follow_up(&mut state, 3));
        assert!(plan.follow_up(&mut state, 4));
        assert!(!plan.follow_up(&mut state, 5));
    }

    #[tokio::test]
    async fn a_direct_action_and_failed_review_trigger_follow_up_without_asking() {
        let mut plan = pending_draft(None, Outcome::Answer("建议".into()));
        assert!(plan.receive(Trace::run(None)).await.is_none());
        let mut state = json!({"输入记录（时间正序）":[{"ok":true}]});
        assert!(plan.follow_up(&mut state, 1));
        plan.incomplete(1, 1, "已打开".into());
        assert!(plan.follow_up(&mut state, 2));
        assert!(!plan.follow_up(&mut state, 3));
        assert!(plan.questions.is_empty());
    }

    #[tokio::test]
    async fn ending_realtime_work_aborts_unfinished_analysis() {
        let mut plan = pending_draft(None, Outcome::Answer("尚未返回".into()));
        let job = &mut plan.request.as_mut().unwrap().job;
        *job = tokio::spawn(std::future::pending());
        let analysis = job.abort_handle();
        assert!(!analysis.is_finished());
        drop(plan);
        tokio::task::yield_now().await;
        assert!(analysis.is_finished());
    }

    #[tokio::test]
    async fn incomplete_or_unknown_choices_cannot_transfer_control_or_request_a_frame() {
        for args in [
            json!({"reason":"需要精确操作","message":"我来","request_next_frame":true}),
            json!({"executor":"executor","reason":"需要精确操作"}),
            json!({"executor":"executor","message":"我来"}),
            json!({"executor":"realtime","message":"继续","request_next_frame":true}),
            json!({"executor":"unknown","reason":"需要精确操作","message":"我来","request_next_frame":true}),
        ] {
            let mut plan = pending_draft(None, coordination(args));
            assert!(plan.receive(Trace::run(None)).await.is_none());
            assert!(!plan.next_frame);
        }
    }

    #[tokio::test]
    async fn only_an_explicit_choice_transfers_control_while_the_visual_turn_is_pending() {
        let trace = Trace::run(None);
        let mut advice = pending_draft(None, coordination(json!({"executor":"realtime","reason":"需要快速响应","message":"我可以接手"})));
        assert!(advice.receive(trace).await.is_none());
        let mut state = json!({});
        advice.update(&mut state);
        assert!(state.to_string().contains("我可以接手"));
        let mut plan = pending_draft(None, coordination(json!({"executor":"executor","reason":"需要精确操作","message":"接下来的部分由我来做","request_next_frame":true})));
        let decision = tokio::select! {
            reason = plan.receive(trace) => reason,
            _ = std::future::pending::<()>() => unreachable!(),
        };
        assert_eq!(decision.as_deref(), Some("需要精确操作"));
        assert!(plan.collect(trace).await.is_none());
        assert!(!plan.follow_up(&mut state, 1));
        let mut messages = Vec::new();
        assert!(plan.join(trace, "窗口", None, &mut messages, &[]).await.is_none());
        assert!(messages[0]["content"].as_str().unwrap().contains("接下来的部分由我来做"));
        assert!(!messages[0]["content"].as_str().unwrap().contains("需要精确操作"));
    }

    #[tokio::test]
    async fn help_during_analysis_survives_until_a_new_frame_and_is_forwarded_once() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, coordination(json!({"executor":"realtime","reason":"需要实时观察","message":"我的第一条建议","request_next_frame":true})));
        plan.ask("这里怎么继续？".into());
        plan.ask("还有其他办法吗？".into());
        let mut state = json!({});
        assert!(!plan.follow_up(&mut state, 1));
        assert!(plan.receive(trace).await.is_none());
        state["上次操作回执"] = json!({"ok":true});
        plan.update(&mut state);
        assert!(plan.follow_up(&mut state, 1));
        assert_eq!(state["实时模型给执行 Agent 的求助"], json!(["这里怎么继续？","还有其他办法吗？"]));
        assert!(state.to_string().contains("我的第一条建议"));
        assert_eq!(state["上次操作回执"]["ok"], true);
        assert!(!plan.follow_up(&mut json!({}), 2));
        plan.ask("后来的问题".into());
        assert!(plan.follow_up(&mut state, 3));
        assert_eq!(state["实时模型给执行 Agent 的求助"], json!(["后来的问题"]));
    }

    #[tokio::test]
    async fn a_ready_transfer_is_observed_between_actions_even_after_a_cancelled_poll() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, coordination(json!({"executor":"executor","reason":"需要多点操作","message":"我来"})));
        tokio::select! {
            biased;
            _ = plan.receive(trace) => unreachable!(),
            _ = std::future::ready(()) => (),
        }
        tokio::task::yield_now().await;
        assert_eq!(plan.collect(trace).await.as_deref(), Some("需要多点操作"));
        assert!(plan.collect(trace).await.is_none());
    }

    #[tokio::test]
    async fn a_fresh_plan_replaces_the_old_one_and_the_original_calls_survive_handoff() {
        let trace = Trace::run(None);
        let mut plan = pending_draft(None, Outcome::Answer("第一次建议".into()));
        tokio::task::yield_now().await;
        let mut state = json!({});
        assert!(plan.collect(trace).await.is_none());
        plan.update(&mut state);
        assert!(state.to_string().contains("第一次建议"));
        let args = json!({"steps":[{"tool":"click","x":35,"y":52}]});
        plan.request = pending_draft(None, Outcome::Tools {
            calls:vec![batch(args.clone())], content:String::new(), reasoning:String::new(), response_items:vec![],
        }).request;
        tokio::task::yield_now().await;
        assert!(plan.collect(trace).await.is_none());
        plan.update(&mut state);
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
