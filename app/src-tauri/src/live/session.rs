//! One serial desktop writer per session. Only the latest resolved goal is pending.
use crate::computer::LiveCheckpoint;
use serde::Serialize;
use serde_json::{Value, json};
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
    Partial,
    Blocked,
    Done,
    Failed,
    Cancelled,
}

impl Phase {
    fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct Brief {
    pub id: String,
    pub app: String,
    pub objective: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct Card {
    #[serde(flatten)]
    pub task: Brief,
    pub revision: u64,
    pub phase: Phase,
    pub question: String,
    pub result: String,
    pub steps: VecDeque<String>,
}

struct Job {
    card: Card,
    history: LiveCheckpoint,
}

impl Job {
    fn new(task: Brief) -> Self {
        let card = Card {
            task,
            revision: 1,
            phase: Phase::Paused,
            question: String::new(),
            result: String::new(),
            steps: VecDeque::new(),
        };
        Self {
            card,
            history: LiveCheckpoint::default(),
        }
    }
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
    pub foreground: String,
    pub current: Option<String>,
    pub order: Vec<String>,
    pub tasks: Vec<Card>,
    pub pending: usize,
    /// True synchronously on input, before the network can respond.
    pub dispatch_held: bool,
    pub executing: Option<String>,
    pub recent: VecDeque<String>,
    pub question: String,
}

struct Utterance {
    responsive: Option<bool>,
    fresh: bool,
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    supplement: bool,
    window: Option<crate::computer::WindowTarget>,
    text: String,
}
pub(crate) struct Run {
    pub key: String,
    pub app: String,
    pub goal: String,
    pub stop: Arc<AtomicBool>,
    pub checkpoint: LiveCheckpoint,
}

impl Run {
    pub(super) fn status(&self, result: &Result<String, String>) -> Phase {
        if self.stop.load(Ordering::SeqCst) {
            return Phase::Cancelled;
        }
        if self.checkpoint.blocked.is_some() {
            return Phase::Blocked;
        }
        if self.checkpoint.question.is_some() {
            return Phase::Question;
        }
        if result.is_err() {
            return Phase::Failed;
        }
        self.checkpoint.report.unwrap_or(Phase::Done)
    }
}

#[path = "speech.rs"]
pub(super) mod speech;

struct InFlight {
    plan: Value,
    key: String,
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
    job: Option<Job>,
    recent: VecDeque<String>,
    question: String,
    inbox: Option<Utterance>,
    running: Option<InFlight>,
}

fn short(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}
fn remember(lines: &mut VecDeque<String>, line: String) {
    if lines.len() == 8 {
        lines.pop_front();
    }
    lines.push_back(short(&line, 480));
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
            job: None,
            recent: VecDeque::new(),
            inbox: None,
            running: None,
            question: String::new(),
        }
    }

    pub fn has_context(&self) -> bool {
        self.job.is_some() || self.inbox.is_some() || !self.recent.is_empty() || self.voice_busy()
    }

    fn question(&self) -> &str {
        if !self.question.is_empty() {
            &self.question
        } else {
            self.job
                .as_ref()
                .map(|j| j.card.question.as_str())
                .unwrap_or("")
        }
    }
    pub fn view(&self) -> View {
        let current = self
            .job
            .as_ref()
            .filter(|j| !j.card.phase.terminal())
            .map(|j| j.card.task.id.clone());
        View {
            board_version: self.board.version,
            feedback: self.feedback.clone(),
            activity: if self.running.is_some() || self.inbox.is_some() {
                Activity::Working
            } else {
                Activity::Waiting
            },
            session: self.id,
            sequence: self.sequence,
            foreground: self.foreground.clone(),
            order: current
                .iter()
                .filter(|_| self.running.is_some())
                .cloned()
                .collect(),
            current: current.clone(),
            tasks: self.job.iter().map(|j| j.card.clone()).collect(),
            recent: self.recent.clone(),
            pending: usize::from(self.inbox.is_some()),
            dispatch_held: self.voice_busy() || self.inbox.iter().any(|u| !u.supplement),
            executing: self.running.as_ref().and(current),
            question: self.question().into(),
        }
    }
    #[cfg(test)]
    pub fn enqueue(&mut self, message: String) -> Result<(), String> {
        self.enqueue_at(message, None)
    }

    pub fn enqueue_at(
        &mut self,
        message: String,
        window: Option<crate::computer::WindowTarget>,
    ) -> Result<(), String> {
        let text = message.trim();
        if text.is_empty() {
            return Err("请输入指令".into());
        }
        self.queue_goal(text.to_owned(), window, false, false, None);
        Ok(())
    }

    fn queue_goal(&mut self, text: String, window: Option<crate::computer::WindowTarget>,
                  fresh: bool, supplement: bool, responsive: Option<bool>) {
        if !supplement { self.interrupt(); }
        self.question.clear();
        self.feedback.clear();
        self.board.expire();
        let pending = self.inbox.take();
        self.inbox = Some(Utterance {
            fresh: fresh || pending.as_ref().is_some_and(|u| u.fresh),
            responsive: responsive.or_else(|| pending.and_then(|u| u.responsive)),
            #[cfg(any(windows, target_os = "macos"))]
            warmup: None,
            supplement,
            window,
            text,
        });
    }

    pub fn poll(&mut self) -> Option<Run> {
        self.sequence += 1;
        if self.interactive || self.voice_busy() || self.running.is_some() { return None; }
        let input = self.inbox.take()?;
        let window = input.window;
        let goal = input.text;
        remember(&mut self.recent, format!("你 · {goal}"));
        if self
            .job
            .as_ref()
            .is_some_and(|j| j.card.phase == Phase::Cancelled)
        {
            self.job = None;
        }
        let j = self.job.get_or_insert_with(|| {
            Job::new(Brief {
                id: "live".into(),
                app: String::new(),
                objective: String::new(),
            })
        });
        let mut checkpoint = std::mem::take(&mut j.history);
        if input.fresh {
            checkpoint.release_task();
            j.card.steps.clear();
        }
        let continuing = !input.fresh && matches!(j.card.phase, Phase::Running | Phase::Paused)
            && !j.card.task.objective.is_empty();
        if j.card.phase.terminal() {
            j.card.steps.clear();
        }
        checkpoint.receive(&goal, window, continuing, input.responsive);
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            checkpoint.warmup = input.warmup;
        }
        self.serial += 1;
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        j.card.task.objective = goal.clone();
        j.card.revision = self.serial;
        j.card.task.app = self.foreground.clone();
        j.card.phase = Phase::Running;
        j.card.result.clear();
        j.card.question.clear();
        self.running = Some(InFlight {
            plan: checkpoint.todo.plan(),
            key: key.clone(),
            stop: stop.clone(),
        });
        super::Trace::run(Some(&key)).record("run_scheduled",
            json!({"direct":true,"interrupted_previous":continuing,"target":super::trace::window(window)}),
            || json!({"input":goal}));
        Some(Run {
            key,
            app: self.foreground.clone(),
            goal,
            stop,
            checkpoint,
        })
    }

    fn note(&mut self, text: &str) {
        self.feedback = text.to_owned();
        remember(&mut self.recent, format!("Fairy · {text}"));
    }
    fn interrupt(&mut self) {
        if let Some(run) = &self.running {
            run.stop.store(true, Ordering::SeqCst);
        }
    }
    fn park(&mut self, phase: Phase) {
        self.interrupt();
        if let Some(j) = &mut self.job {
            let c = &mut j.card;
            if !c.phase.terminal() {
                c.phase = phase;
            }
        }
    }
    fn retire(&mut self) {
        self.interrupt();
        if let Some(j) = &mut self.job {
            j.card.phase = Phase::Cancelled;
            j.card.question.clear();
            j.history = LiveCheckpoint::default();
        }
    }

    pub fn stop(&mut self) {
        self.interactive = false;
        self.microphone = None;
        self.speaking = false;
        self.dialogue.reset_queue();
        self.feedback = "已停止，等你继续。".into();
        self.inbox = None;
        self.interrupt();
        self.question.clear();
        if let Some(j) = &mut self.job
            && !j.card.phase.terminal()
        {
            self.retire();
            self.note("已取消当前工作。");
        }
    }

    pub fn observed(&mut self, key: &str, name: &str) {
        if self.matches_run(key)
            && !name.is_empty()
            && let Some(j) = &mut self.job
        {
            self.foreground = name.into();
            j.card.task.app = name.into();
        }
    }
    pub fn plan(&mut self, key: &str, plan: Value) {
        if let Some(run) = self.running.as_mut().filter(|r| r.key == key && !r.stop.load(Ordering::SeqCst)) {
            run.plan = plan;
        }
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
        Ok(!self.interactive && !self.voice_busy() && self.inbox.iter().all(|u| u.supplement))
    }

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        if !self.matches_run(key) {
            return;
        }
        let Some(j) = &mut self.job else { return };
        let steps = &mut j.card.steps;
        if let Some(ok) = result {
            if let Some(s) = steps.back_mut()
                && let Some(name) = s.strip_prefix("进行中 ")
            {
                *s = format!(
                    "{} {name}",
                    if ok {
                        "工具返回成功"
                    } else {
                        "未确认"
                    }
                );
            }
        } else {
            remember(steps, format!("进行中 {label}"));
        }
    }

    pub fn finish(&mut self, run: Run, outcome: Result<String, String>) {
        if !self.matches_run(&run.key) {
            return;
        }
        let active = self.running.take().unwrap();
        let Some(j) = &mut self.job else { return };
        if j.card.phase == Phase::Cancelled {
            return;
        }
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        let question = checkpoint.question.take();
        let blocked = checkpoint.blocked.take();
        j.history = checkpoint;
        if let Some(s) = j.card.steps.back_mut()
            && let Some(name) = s.strip_prefix("进行中 ")
        {
            *s = format!("结果待核对 {name}");
        }
        // Keep real tool receipts even from an interrupted run, but never its conclusion.
        if active.stop.load(Ordering::SeqCst) {
            return;
        }
        {
            let text = blocked
                .as_ref()
                .or(question.as_ref())
                .unwrap_or_else(|| match &outcome {
                    Ok(s) | Err(s) => s,
                });
            remember(&mut self.recent, format!("Fairy · {text}"));
            j.history.record_reply(text);
            if status.terminal() {
                j.history.release_task();
            }
        }
        if let Some(reason) = blocked {
            j.card.phase = Phase::Blocked;
            j.card.result = reason.clone();
            self.question = reason;
            return;
        }
        if let Some(q) = question {
            j.card.phase = Phase::Question;
            j.card.question = q;
            return;
        }
        match outcome {
            Ok(summary) => {
                j.card.phase = status;
                self.feedback = summary.clone();
                j.card.result = summary;
            }
            Err(err) => {
                j.card.phase = Phase::Failed;
                self.feedback = err.clone();
                j.card.result = err;
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.interrupt();
    }
}
