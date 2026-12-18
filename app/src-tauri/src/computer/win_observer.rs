//! Test-only transport for the second model. The planner still uses win_e2e::bench_model.
use super::{Outcome, anticipate, observer};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

pub(super) struct Worker {
    child: Child,
    input: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
    ahead: Option<Arc<Mutex<Worker>>>,
}

impl Worker {
    pub(super) fn launch(task_id: u64) -> Result<Self, String> {
        let script = if matches!(
            std::env::var("FAIRY_COMPUTER_OBSERVER").as_deref(),
            Ok("evidence" | "parallel" | "bound" | "routed" | "adaptive" | "lean")
        ) {
            "v4/monitor.py"
        } else if std::env::var("FAIRY_COMPUTER_OBSERVER").as_deref() == Ok("supervise") {
            "v3/supervised.py"
        } else {
            "v2/observer.py"
        };
        Self::open(task_id, script)
    }
    fn open(task_id: u64, file: &str) -> Result<Self, String> {
        let python = std::env::var_os("FAIRY_B1_PYTHON").ok_or("missing FAIRY_B1_PYTHON")?;
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/win11-long")
            .join(file);
        let mut child = Command::new(python)
            .args(["-B", "-u"])
            .arg(script)
            .env("FAIRY_OBSERVER_CASE", task_id.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|e| e.to_string())?;
        let input = child.stdin.take().ok_or("observer missing stdin")?;
        let replies = BufReader::new(child.stdout.take().ok_or("observer missing stdout")?).lines();
        Ok(Self {
            child,
            input,
            replies,
            ahead: None,
        })
    }

    pub(super) fn start(
        &mut self,
        lane: &mut observer::Lane,
        task: u64,
        round: usize,
        messages: &[Value],
        calls: &[crate::llm::ToolCall],
        tools: &Value,
    ) {
        if !lane.ahead.enabled() {
            return;
        }
        lane.ahead.begin(calls, messages, tools, |q| {
            if self.ahead.is_none() {
                self.ahead = Self::open(task, "v3/draft.py")
                    .ok()
                    .map(|p| Arc::new(Mutex::new(p)));
            }
            let pipe = self.ahead.clone();
            async move {
                let Some(pipe) = pipe else {
                    return Outcome::Failed;
                };
                pipe.lock()
                    .await
                    .predict(round, q)
                    .await
                    .unwrap_or(Outcome::Failed)
            }
        });
    }
    async fn predict(&mut self, round: usize, req: anticipate::Request) -> Option<Outcome> {
        struct Cancel(usize);
        impl Drop for Cancel {
            fn drop(&mut self) {
                let _ = std::fs::write(format!("discard-{}", self.0), b"discard");
            }
        }
        let _cancel = Cancel(round);
        self.send(json!({"id":round,"messages":req.messages,"tools":req.tools}))
            .await?;
        loop {
            let line = self.replies.next_line().await.ok()??;
            let pkt: Value = serde_json::from_str(&line).ok()?;
            if pkt["id"] != round {
                continue;
            }
            let list = pkt["calls"].as_array()?;
            if !(1..=16).contains(&list.len()) {
                return None;
            }
            let mut calls = Vec::new();
            for c in list {
                calls.push(crate::llm::ToolCall {
                    name: c["name"].as_str()?.to_owned(),
                    args: json!(c["arguments"].as_object()?).to_string(),
                    ..Default::default()
                });
            }
            return Some(Outcome::Tools {
                calls,
                content: String::new(),
                reasoning: String::new(),
                response_items: vec![],
            });
        }
    }

    async fn send(&mut self, packet: Value) -> Option<()> {
        let line = format!("{packet}\n");
        self.input.write_all(line.as_bytes()).await.ok()?;
        self.input.flush().await.ok()
    }

    async fn read(&mut self, round: usize, frame: &observer::Frame) -> Option<String> {
        self.send(json!({"id":round,"messages":frame.messages()}))
            .await?;
        loop {
            let line = self.replies.next_line().await.ok()??;
            let pkt: Value = serde_json::from_str(&line).ok()?;
            if pkt["id"].as_u64() == Some(round as u64) {
                return (!pkt["report"].is_null()).then(|| pkt["report"].to_string());
            }
        }
    }

    pub(super) async fn step(
        &mut self,
        lane: &mut observer::Lane,
        round: usize,
        msgs: Vec<Value>,
        tools: Value,
    ) -> Result<Result<Outcome, String>, String> {
        let Some(mut frame) = lane.take(&tools) else {
            lane.ahead.discard("no_evidence");
            return super::win_e2e::bench_model(round, &msgs, &tools).map(|o| lane.unguided(o));
        };
        let draft = lane.draft(&tools);
        let mut planner =
            tokio::task::spawn_blocking(move || super::win_e2e::bench_model(round, &msgs, &tools));
        let prepared = if frame.answer_review() {
            let answer = (&mut planner).await.map_err(|e| e.to_string())??;
            frame.attach_answer(&answer);
            if !observer::is_close(&answer) {
                return Ok(lane.unguided(answer));
            }
            Some(answer)
        } else {
            None
        };
        let (result, mut judgment) = observer::race_with(
            lane.mode,
            &frame,
            async {
                match prepared {
                    Some(o) => Ok(Ok(o)),
                    None => (&mut planner).await,
                }
            },
            self.read(round, &frame),
            draft,
            |p| {
                p.as_ref()
                    .ok()
                    .and_then(|r| r.as_ref().ok())
                    .map_or(Duration::ZERO, observer::review_wait)
            },
        )
        .await;
        // No cancel write on the critical path. The adapter supersedes a late
        // frame on the next request. Only this round's ID can ever be used.
        let out = match result {
            Some(answer) => answer.map_err(|e| e.to_string())??,
            None => {
                // Drain the outstanding stdio read before releasing the test.
                // The test adapter notices this signal and interrupts that turn.
                std::fs::write(format!("stop-{round}"), b"superseded")
                    .map_err(|e| e.to_string())?;
                let _ = planner.await;
                judgment.proposed.take().unwrap_or_else(|| {
                    if lane.supervised() {
                        Outcome::Failed
                    } else {
                        observer::early_result()
                    }
                })
            }
        };
        let result = lane.judged(&frame, &judgment, out);
        judgment.metrics["round"] = json!(round);
        judgment.metrics["reconsider"] = json!(result.is_err());
        println!("V2_METRIC {}", judgment.metrics);
        Ok(result)
    }

    pub(super) async fn close(mut self) {
        if let Some(pipe) = self.ahead.take()
            && let Ok(m) = Arc::try_unwrap(pipe)
        {
            let mut p = m.into_inner();
            drop(p.input);
            let _ = tokio::time::timeout(Duration::from_secs(8), p.child.wait()).await;
        }
        drop(self.input);
        let _ = tokio::time::timeout(Duration::from_secs(6), self.child.wait()).await;
    }
}
