//! One desktop writer. A new instruction supersedes the previous one after it stops.
use crate::computer::LiveCheckpoint;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Running,
    Paused,
    Question,
    Done,
    Failed,
    Cancelled,
}

/// Only an explicit host close ends a session. A completed task is idle.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activity {
    Working,
    Waiting,
}

#[derive(Serialize, Clone)]
pub(crate) struct View {
    pub board_version: u64,
    pub feedback: String,
    pub activity: Activity,
    pub session: u64,
    pub sequence: u64,
    pub objective: String,
    pub phase: Option<Phase>,
    pub result: String,
    pub dispatch_held: bool,
    pub question: String,
}

#[derive(Default)]
struct Utterance {
    operator: Option<Operator>,
    goal: String,
    user_turns: usize,
    resume: bool,
    direct: Vec<speech::realtime::DirectCall>,
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    window: Option<crate::computer::WindowTarget>,
}
pub(crate) struct Operator {
    pub ticket: u64,
    pub socket: Option<speech::realtime::Socket>,
    pub review: bool,
}

pub(crate) struct Run {
    pub operator: Option<Operator>,
    pub key: String,
    pub started: Instant,
    pub omni: bool,
    pub direct: Vec<speech::realtime::DirectCall>,
    pub goal: String,
    pub stop: Arc<AtomicBool>,
    pub checkpoint: LiveCheckpoint,
}

impl Run {
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn handoff(&mut self, app: &tauri::AppHandle) -> Result<(), String> {
        use tauri::Manager;
        let service = app.state::<super::Service>();
        let mut host = service.0.lock().unwrap();
        let session = host.session.as_mut().ok_or("协作会话已结束")?;
        session.dispatch_ready(&self.key)?;
        session.omni = false;
        self.omni = false;
        service.1.notify_waiters();
        Ok(())
    }

    pub(super) fn status(&self, result: &Result<String, String>) -> Phase {
        if self.stop.load(Ordering::SeqCst) {
            return Phase::Cancelled;
        }
        if self.checkpoint.question.is_some() {
            return Phase::Question;
        }
        if result.is_err() {
            return Phase::Failed;
        }
        Phase::Done
    }
}

#[path = "speech.rs"]
pub(super) mod speech;

pub(super) struct InFlight {
    operator: Option<u64>,
    facts: Option<Vec<serde_json::Value>>,
    details: Vec<String>,
    pub(super) review: bool,
    key: String,
    user_turns: usize,
    stop: Arc<AtomicBool>,
}

pub(super) struct Session {
    #[cfg(any(windows, target_os = "macos"))]
    edits: crate::computer::SharedEdits,
    pub board: super::ink::Board,
    pub interactive: bool,
    pub(super) microphone: Option<String>,
    pub(super) speaking: bool,
    pub(super) dialogue: speech::Dialogue,
    pub id: u64,
    foreground: String,
    feedback: String,
    serial: u64,
    sequence: u64,
    goal: String,
    phase: Option<Phase>,
    question: String,
    result: String,
    last_step: String,
    omni: bool,
    checkpoint: LiveCheckpoint,
    visited: std::collections::HashMap<String, crate::computer::WindowTarget>,
    inbox: Option<Utterance>,
    duo: speech::duo::Duo,
    pub(super) running: Option<InFlight>,
}

impl Session {
    pub fn new(id: u64, foreground: String) -> Self {
        Self {
            id,
            board: Default::default(),
            #[cfg(any(windows, target_os = "macos"))]
            edits: Default::default(),
            interactive: false,
            microphone: None,
            speaking: false,
            dialogue: Default::default(),
            foreground,
            feedback: String::new(),
            serial: 0,
            sequence: 0,
            goal: String::new(),
            phase: None,
            question: String::new(),
            result: String::new(),
            last_step: String::new(),
            omni: true,
            checkpoint: Default::default(),
            visited: Default::default(),
            inbox: None,
            duo: Default::default(),
            running: None,
        }
    }

    pub fn view(&self) -> View {
        let dispatch_held = (self.running.is_none() && self.voice_busy()) || self.inbox.is_some();
        View {
            board_version: self.board.version,
            feedback: self.feedback.clone(),
            activity: if self.running.is_some() || dispatch_held {
                Activity::Working
            } else {
                Activity::Waiting
            },
            session: self.id,
            sequence: self.sequence,
            objective: self.goal.clone(),
            phase: self.phase,
            question: self.question.clone(),
            result: self.result.clone(),
            dispatch_held,
        }
    }

    #[cfg(test)]
    pub fn enqueue(&mut self, message: String) -> Result<(), String> {
        self.enqueue_at(message, None)
    }

    #[cfg(test)]
    pub fn enqueue_at(&mut self, message: String, window: Option<crate::computer::WindowTarget>) -> Result<(), String> {
        if message.trim().is_empty() { return Err("请输入指令".into()); }
        self.submit(Utterance { goal: message, window, ..Default::default() });
        Ok(())
    }

    fn submit(&mut self, input: Utterance) {
        self.interrupt();
        self.feedback.clear();
        self.question.clear();
        self.board.expire();
        self.inbox = Some(input);
    }

    pub fn poll(&mut self) -> Option<Run> {
        self.sequence += 1;
        if self.interactive || self.running.is_some() { return None; }
        if self.duo.pending.is_some() { return None; }
        let input = self.inbox.take().or_else(|| self.duo.queue.pop_front())?;
        let facts = input.operator.as_ref().map(|_| {
            let prior = self.duo.facts.clone();
            self.duo.record(json!({"用户原话":input.goal}));
            prior
        });
        self.serial += 1;
        if !input.resume {
            self.checkpoint = LiveCheckpoint::default();
            self.checkpoint.context.responsive = true;
            self.omni = true;
            self.last_step.clear();
        }
        self.goal = input.goal;
        self.phase = Some(Phase::Running);
        self.result.clear();
        let mut checkpoint = self.checkpoint.take_for_run();
        checkpoint.visited = std::mem::take(&mut self.visited);
        checkpoint.receive(&self.goal, input.window);
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            if !input.resume { checkpoint.use_resources(self.serial as usize); }
            checkpoint.context.shared = match &facts {
                Some(prior) => format!("此前原始记录　{}\n本轮用户原话　{}", json!(prior), self.goal),
                None => speech::realtime::user_lines(
                    &self.dialogue.user_history[..input.user_turns], &self.goal,
                ).join("\n"),
            };
            checkpoint.warmup = input.warmup;
        }
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        self.running = Some(InFlight {
            details: Vec::new(), operator: input.operator.as_ref().map(|o| o.ticket),
            review: input.operator.as_ref().is_some_and(|o| o.review),
            facts, key: key.clone(), user_turns: input.user_turns, stop: stop.clone(),
        });
        super::Trace::run(Some(&key)).record("run_scheduled",
            json!({"direct":!input.direct.is_empty(),"target":super::trace::window(input.window)}),
            || json!({"input":self.goal}));
        Some(Run {
            operator: input.operator,
            key, started: Instant::now(), omni: self.omni, direct: input.direct,
            goal: self.goal.clone(), stop, checkpoint,
        })
    }

    fn interrupt(&mut self) {
        self.duo.waiting = None;
        if let Some(run) = &self.running { run.stop.store(true, Ordering::SeqCst); }
    }

    fn park(&mut self, phase: Phase) {
        self.cancel_pending_voice();
        self.duo.queue.clear();
        self.park_current(phase);
    }

    fn park_current(&mut self, phase: Phase) {
        self.interrupt();
        self.inbox = None;
        self.feedback.clear();
        self.question.clear();
        self.phase = Some(phase);
        if phase == Phase::Cancelled { self.checkpoint = LiveCheckpoint::default(); }
    }

    pub fn stop(&mut self) {
        self.interactive = false;
        self.microphone = None;
        self.speaking = false;
        self.dialogue.reset_queue();
        self.park(Phase::Cancelled);
    }

    pub fn observed(&mut self, key: &str, name: &str) {
        if self.matches_run(key) && !name.is_empty() { self.foreground = name.into(); }
    }
    pub(super) fn details(&self, key: &str) -> Option<&[String]> {
        let run = self.running.as_ref().filter(|run| run.key == key)?;
        (!run.details.is_empty()).then_some(&run.details)
    }

    pub fn matches_run(&self, key: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.key == key)
    }

    pub fn dispatch_ready(&self, key: &str) -> Result<bool, String> {
        if !self
            .running
            .as_ref()
            .is_some_and(|r| r.key == key && !r.stop.load(Ordering::SeqCst))
        {
            return Err("执行计划已失效".into());
        }
        Ok(!self.interactive && self.inbox.is_none())
    }

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        if self.matches_run(key) {
            if !label.is_empty() { self.last_step = label.into(); }
            if let Some(ok) = result {
                if self.running.as_ref().is_some_and(|r| r.facts.is_some()) {
                    self.duo.record_receipt(self.checkpoint.receipt());
                }
                self.last_step.push_str(if ok { "（工具返回成功）" } else { "（未确认）" });
            }
        }
    }

    pub fn finish(&mut self, run: Run, outcome: Result<String, String>) {
        if !self.matches_run(&run.key) { return; }
        if run.operator.is_some() { let _ = self.duo.receipts.send(()); }
        self.running = None;
        self.duo.waiting = None;
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        self.visited = std::mem::take(&mut checkpoint.visited);
        if status == Phase::Cancelled {
            if self.phase == Some(Phase::Paused) { self.checkpoint = checkpoint; }
            return;
        }
        if run.operator.is_some() && run.omni && status == Phase::Done {
            self.phase = Some(status);
            return;
        }
        let text = checkpoint.question.take().unwrap_or_else(|| outcome.unwrap_or_else(|error| error));
        self.phase = Some(status);
        if status == Phase::Question {
            self.question = text.clone();
        } else {
            self.feedback = text.clone();
            self.result = text.clone();
        }
        if status != Phase::Done {
            checkpoint.record_reply(&text);
            self.checkpoint = checkpoint;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.interrupt();
    }
}
