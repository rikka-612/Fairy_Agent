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

pub(super) struct Flight {
    rx: watch::Receiver<Option<ToolCall>>,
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
            let model = llm::LIVE_RESPONSIVE.scope(responsive, computer_step(&st, input, tools, &sink));
            let outcome = trace
                .model(
                    llm::COMPUTER_MODEL_RETRIES.scope((), llm::live_steps::FEED.scope(feed, model)),
                )
                .await;
            (outcome, Instant::now())
        });
        Self {
            rx,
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
                    let Some(call)=self.rx.borrow_and_update().clone() else {continue};
                    if !live_batch::streamable(&call,tools) {continue;}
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
    let plan = prior.json()["plan"]
        .is_null()
        .then(|| first.json().get("plan").filter(|v| !v.is_null()).cloned())
        .flatten();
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
    fn late_metadata_and_suffix_are_accepted_without_replaying_the_prefix() {
        let step = json!({"tool":"sheet_update","args":{"rows":[["a"]] }});
        let old = batch(json!({"steps":[step]}));
        let new = batch(
            json!({"steps":[step,{"tool":"office_save","args":{}}],"plan":{"items":[]},"on_success":{"summary":"ok"}}),
        );
        let tools =
            json!([{"function":{"name":"sheet_update"}},{"function":{"name":"office_save"}}]);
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
