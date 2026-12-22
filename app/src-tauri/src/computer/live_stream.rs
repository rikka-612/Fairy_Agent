//! Overlap the chosen model's token stream with the existing single-writer
//! dispatcher. Only that dispatcher owns the desktop and the receipt ledger.
use super::{App, AppHandle, Manager, Value, computer_step, live_batch};
use crate::{
    live::trace::Trace,
    llm::{self, Outcome, ToolCall},
};
use serde_json::json;
use std::time::Instant;
use tokio::{sync::watch, task::JoinHandle};

/// The driver's timing and expansion budget span all prefixes of one UI call.
#[derive(Default)]
pub(super) struct Cadence {
    pub deadline: Option<tokio::time::Instant>,
    pub sent: Option<tokio::time::Instant>,
    pub count: usize,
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

    pub async fn next(&mut self, tools: &Value, only_final: bool, trace: Trace<'_>) -> Outcome {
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
                    let Some(call) = live_batch::stream_prefix(prefix.call.clone(), tools, prefix.has_next) else {continue};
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
    pub plan: Option<Value>,
}

pub(super) fn extend(
    out: Outcome,
    prior: &ToolCall,
    tools: &Value,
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
    let steps = live_batch::dispatch(&calls, tools, true);
    if steps.get(done.checked_sub(1)?)?.number != done {
        return None;
    }
    // An observe-only prefix hasn't applied its plan yet.
    let plan = steps.first()?.plan().filter(|_| {
        prior.json()["plan"].is_null() || steps[..done].iter().all(|s| s.call.name == "observe")
    });
    let message = llm::tool_call_message_with_items(&calls, &content, &reasoning, &response_items);
    Some(Extension {
        calls,
        steps,
        message,
        plan,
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
    fn pure_ui_releases_at_comma_and_keeps_final_readback_and_plan() {
        let tools = json!([]);
        let key = json!({"press_key":{"key":"left"}});
        let click = json!({"tool":"click","args":{"x":123,"y":80}});
        let first = batch(json!({"interval_ms":80,"steps":[key]}));
        assert!(live_batch::stream_prefix(first.clone(), &tools, false).is_none());
        let head = live_batch::stream_prefix(first, &tools, true).unwrap();
        let full = batch(json!({"interval_ms":80,"steps":[key,click],
            "observe":{"include_screenshot":true},"plan":{"items":["a"]}}));
        let held = live_batch::stream_prefix(
            batch(json!({"interval_ms":80,"steps":[key,click]})),
            &tools,
            false,
        )
        .unwrap();
        assert_eq!(held.json(), head.json());
        let complete = live_batch::dispatch(std::slice::from_ref(&full), &tools, true);
        let ext = extend(
            Outcome::Tools {
                calls: vec![full],
                content: String::new(),
                reasoning: String::new(),
                response_items: vec![],
            },
            &head,
            &tools,
            1,
        )
        .unwrap();
        assert!(ext.plan.is_some());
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
            &batch(json!({"interval_ms":80,"steps":[click,key]}))
        ));
    }

    #[test]
    fn streamed_observations_can_finish_only_as_part_of_an_action_batch() {
        let view = json!({"observe":{}});
        let plan = json!({"done":[1]});
        let report = json!({"done":[2],"summary":"完成"});
        let extend_view = |prior, steps| {
            let call = batch(json!({"steps":steps,"plan":plan,"on_success":report}));
            extend(Outcome::Tools {
                calls: vec![call], content: String::new(), reasoning: String::new(), response_items: vec![],
            }, &prior, &json!([]), 1).unwrap()
        };
        let only = extend_view(batch(json!({"steps":[view]})), json!([view, view]));
        assert!(only.plan.is_none() && only.steps[1].success().is_none());
        let mixed = extend_view(batch(json!({"steps":[view],"plan":plan})),
            json!([view, {"click":{"x":400,"y":500}}, view]));
        assert_eq!(mixed.plan, Some(plan));
        assert_eq!(mixed.steps[2].success(), Some(report));
    }

    #[test]
    fn late_metadata_and_suffix_are_accepted_without_replaying_the_prefix() {
        let step = json!({"tool":"sheet_update","args":{"rows":[["a"]] }});
        let old = batch(json!({"steps":[step]}));
        let new = batch(
            json!({"steps":[step,{"tool":"office_save","args":{}}],"plan":{"items":[]},"on_success":{"summary":"ok"}}),
        );
        let tools =
            json!([{"function":{"name":"sheet_update"}},{"function":{"name":"office_save"}}]);
        let complete = live_batch::dispatch(std::slice::from_ref(&new), &tools, true);
        let ext = extend(
            Outcome::Tools {
                calls: vec![new],
                content: "".into(),
                reasoning: "".into(),
                response_items: vec![],
            },
            &old,
            &tools,
            1,
        )
        .unwrap();
        assert!(ext.plan.is_some());
        assert_eq!(complete.len(), 2);
        assert_eq!(complete.len(), ext.steps.len());
        for (a, b) in complete.iter().zip(&ext.steps) {
            assert_eq!(a.args(&[]).unwrap(), b.args(&[]).unwrap());
            assert_eq!((a.number, a.total), (b.number, b.total));
        }
        let mut tail = ext.steps.into_iter().skip(1);
        let save = tail.next().unwrap();
        assert_eq!(save.call.name, "office_save");
        assert_eq!(save.success().unwrap()["summary"], "ok");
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
        assert!(extend(Outcome::Failed, &old, &json!([]), 1).is_none());
    }
}
