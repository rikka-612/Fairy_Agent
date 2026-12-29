//! A Live session owns one desktop writer. Only user input enters its inbox.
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
    pub stream: Option<speech::realtime::ActionStream>,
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
    operator: bool,
    // Positions of this run's receipts in the notebook, in action order.
    receipts: Vec<usize>,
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
        let dispatch_held = self.running.is_none() && (self.voice_busy() || self.inbox.is_some());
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
        let input = self.inbox.take()?;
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
        let line = if input.operator.is_some() {
            format!("开始操作时的用户原话　{}", self.goal)
        } else {
            speech::realtime::goal_line(&self.goal)
        };
        checkpoint.receive(line, input.window);
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            if !input.resume { checkpoint.use_resources(self.serial as usize); }
            if input.operator.is_none() {
                checkpoint.context.shared = speech::realtime::user_lines(
                    &self.dialogue.user_history[..input.user_turns], &self.goal,
                ).join("\n");
            }
            checkpoint.warmup = input.warmup;
        }
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        self.running = Some(InFlight {
            operator: input.operator.is_some(),
            receipts: Vec::new(), key: key.clone(), user_turns: input.user_turns, stop: stop.clone(),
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

    pub(super) fn executor_context(&self, key: &str) -> Option<String> {
        self.running.as_ref().filter(|r| r.key == key && r.operator)?;
        Some(format!("记事本　{}\n当前用户原话　{}", json!(self.duo.memory()), self.goal))
    }

    // A new utterance is consumed either here by the current writer or by
    // poll() if the writer finished concurrently. It is never re-enqueued.
    pub(super) fn review(&mut self, key: &str, take: bool) -> bool {
        if !self.running.as_ref().is_some_and(|r| r.key == key && r.operator && !r.stop.load(Ordering::SeqCst)) {
            return false;
        }
        if !take { return self.inbox.is_some(); }
        let Some(input) = self.inbox.take() else { return false };
        self.goal = input.goal;
        true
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
        Ok(!self.interactive)
    }

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        if self.matches_run(key) {
            if !label.is_empty() { self.last_step = label.into(); }
            if let Some(ok) = result {
                if let Some(run) = self.running.as_mut().filter(|r| r.operator) {
                    self.duo.record(json!({"工具回执":self.checkpoint.receipt()}));
                    run.receipts.push(self.duo.facts.len());
                }
                self.last_step.push_str(if ok { "（工具返回成功）" } else { "（未确认）" });
            }
        }
    }

    pub(super) fn analysis(&mut self, inputs: usize, message: &str) {
        if self.running.as_ref().is_some_and(|r| r.operator) {
            self.duo.record(json!({"依据步骤":inputs,"执行端分析":message}));
        }
    }

    pub fn finish(&mut self, run: Run, outcome: Result<String, String>) {
        if !self.matches_run(&run.key) { return; }
        self.running = None;
        self.duo.waiting = None;
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        self.visited = std::mem::take(&mut checkpoint.visited);
        if status == Phase::Cancelled {
            if self.phase == Some(Phase::Paused) { self.checkpoint = checkpoint; }
            return;
        }
        if run.operator.is_some() {
            match &outcome {
                Ok(text) if !text.is_empty() => self.duo.record(json!({"执行报告":text})),
                Err(error) => self.duo.record(json!({"执行错误":error})),
                _ => {}
            }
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
