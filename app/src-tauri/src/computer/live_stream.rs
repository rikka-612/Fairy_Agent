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
pub(super) struct Cadence {
    pub deadline: Option<tokio::time::Instant>,
    pub sent: Option<tokio::time::Instant>,
    pub previous_click: Option<Value>,
}

// A switch has a checkable postcondition. A pointer receipt only confirms
// delivery, so its plan stays text until the executor sees the actual screen.
pub(super) struct Parallel {
    request: Flight,
    destination: Option<String>,
    started: Instant,
}

impl Parallel {
    pub fn start(app: &AppHandle, run: &crate::live::Run, current: &str) -> Self {
        let checkpoint = &run.checkpoint;
        let pending = Value::Array(run.direct.calls.iter()
            .map(|c| json!({"tool":c.name,"args":c.args})).collect());
        let destination = match run.direct.calls.as_slice() {
            [call] => call.args["app_name"].as_str(),
            _ => None,
        };
        let (mut input, mut tools) = desktop_request(destination.unwrap_or(current), &run.goal,
            DesktopMode::Live { shared: crate::kit::shared_builtins() });
        input.push(json!({"role":"user","content":run.goal}));
        let (menu, prompt) = if let Some(target) = destination {
            checkpoint.todo.remind(&mut input, target, "（以下以切换成功为条件）");
            (live_context::menu(&mut tools, &checkpoint.loaded_tools),
             format!("本轮预先生成下一步可直接执行的操作。千问正在执行 {pending}。不要重复这些动作。\
                      框架负责确认切换成功、目标窗口在前台并自动读取控件和截图。只有上述条件成立，你给出的调用才会执行。\
                      以此为前提，若从用户的完整任务已经能确定不依赖新画面的下一步，请给出推进任务的实际工具调用。\
                      如果还需要新画面才能确定，用文字指出缺少的信息。"))
        } else {
            checkpoint.todo.remind(&mut input, current, "（操作前）");
            (json!([]), format!("千问正在执行 {pending}，尚无操作后的画面和回执。不要重复这些动作。假设上述动作已完成，只简述余下的操作目标。"))
        };
        input.push(json!({"role":"user","content":prompt}));
        let started = Instant::now();
        Trace::run(Some(&run.key)).record("executor_parallel_started",
            json!({"actions":run.direct.calls.len()}), || json!({"messages":input}));
        let request = Flight::start(app.clone(), run.key.clone(), checkpoint.generation + 1, 0,
            input, menu, ModelErrors::default().channel(), checkpoint.todo.responsive);
        Self { request, destination: destination.map(live_window::key), started }
    }

    pub async fn join(mut self, trace: Trace<'_>, target: &str, window: Option<super::WindowTarget>,
        messages: &mut Vec<Value>) -> Option<Outcome>
    {
        // Only a switch can yield an executable call. A fresh frame supersedes
        // unfinished text-only planning for the other actions.
        if self.destination.is_none() && !self.request.job.is_finished() {
            trace.event("executor_parallel_superseded", json!({"elapsed_ms":self.started.elapsed().as_millis()}));
            return None;
        }
        let waiting = Instant::now();
        let out = self.request.next(true, trace).await;
        let reuse = match &out {
            Outcome::Tools { calls, .. } => self.destination.as_deref() == Some(&live_window::key(target))
                && window.is_some_and(live_window::visible) && independent(calls, target),
            Outcome::Answer(plan) => {
                messages.push(json!({"role":"user","content":format!("依据操作前信息预估的剩余工作：{plan}")}));
                false
            }
            Outcome::Failed => false,
        };
        trace.event("executor_parallel_joined", json!({"reused":reuse,
            "elapsed_ms":self.started.elapsed().as_millis(),"wait_ms":waiting.elapsed().as_millis()}));
        reuse.then_some(out)
    }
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

    #[tokio::test]
    async fn only_an_app_switch_waits_for_a_late_parallel_result() {
        for destination in [Some("chrome"), None] {
            // On the current-thread runtime this job cannot finish before join yields.
            let request = Flight {
                rx: watch::channel(None).1,
                job: tokio::spawn(async { (Outcome::Answer("需要新画面".into()), Instant::now()) }),
                released: 0,
                first: None,
                done: false,
            };
            let early = Parallel {
                request,
                destination: destination.map(str::to_owned),
                started: Instant::now(),
            };
            let mut messages = Vec::new();
            assert!(early.join(Trace::run(None), "Chrome", None, &mut messages).await.is_none());
            assert_eq!(messages.len(), usize::from(destination.is_some()));
        }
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
