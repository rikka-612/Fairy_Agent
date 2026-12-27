//! One serial desktop writer per session. Each task keeps its own execution checkpoint.
use crate::computer::{LiveCheckpoint, live_todo::Changes};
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
    Done,
    Failed,
    Cancelled,
}

// The task card displays both kinds as strings. Only actions are execution history.
#[derive(Serialize, Clone)]
#[serde(untagged)]
pub(crate) enum Step {
    Action(String),
    Progress(String),
}

#[derive(Serialize, Clone)]
pub(crate) struct Card {
    pub id: String,
    pub app: String,
    pub objective: String,
    pub revision: u64,
    pub phase: Phase,
    pub question: String,
    pub result: String,
    pub steps: VecDeque<Step>,
}

impl Card {
    fn actions(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.steps.iter().filter_map(|step| match step {
            Step::Action(text) => Some(text.as_str()),
            Step::Progress(_) => None,
        })
    }

    fn push_step(&mut self, step: Step) {
        if self.steps.len() == 8 { self.steps.pop_front(); }
        self.steps.push_back(step);
    }
}

struct Job {
    id: usize,
    omni: bool,
    references: Vec<usize>,
    card: Card,
    history: LiveCheckpoint,
}

impl Job {
    fn terminal(&self) -> bool {
        matches!(self.card.phase, Phase::Done | Phase::Cancelled | Phase::Partial)
    }

    fn new(id: usize) -> Self {
        let mut history = LiveCheckpoint::default();
        history.todo.responsive = true;
        let card = Card {
            id: id.to_string(),
            app: String::new(),
            objective: String::new(),
            revision: 0,
            phase: Phase::Paused,
            question: String::new(),
            result: String::new(),
            steps: VecDeque::new(),
        };
        Self {
            id,
            omni: true,
            references: Vec::new(),
            card,
            history,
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
    pub question: String,
}

#[derive(Default)]
struct Utterance {
    responsive: Option<bool>,
    direct: Vec<speech::realtime::DirectCall>,
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    window: Option<crate::computer::WindowTarget>,
}
pub(crate) struct Run {
    pub key: String,
    pub started: Instant,
    pub omni: bool,
    pub direct: Vec<speech::realtime::DirectCall>,
    pub receipt_only: bool,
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
        session.writer().unwrap().omni = false;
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
        self.checkpoint.todo.items.phase()
    }
}

#[path = "speech.rs"]
pub(super) mod speech;

struct InFlight {
    task: usize,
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
    pub(super) memo: Vec<String>,
    pub(super) memo_events: VecDeque<Value>,
    pub id: u64,
    foreground: String,
    feedback: String,
    serial: u64,
    sequence: u64,
    jobs: Vec<Job>,
    visited: std::collections::HashMap<String, crate::computer::WindowTarget>,
    inbox: Option<Utterance>,
    running: Option<InFlight>,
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
            memo: Default::default(),
            memo_events: Default::default(),
            foreground,
            feedback: String::new(),
            serial: 0,
            sequence: 0,
            jobs: Vec::new(),
            visited: Default::default(),
            inbox: None,
            running: None,
        }
    }

    pub(super) fn memo_input(&self) -> Option<Value> {
        Some(json!({"备忘录":self.memo,"变化":self.memo_events.front()?}))
    }

    pub(super) fn finish_memo(&mut self, next: Option<Vec<String>>) {
        self.memo_events.pop_front();
        if let Some(next) = next { self.memo = next; }
    }

    pub(super) fn current_memo(&self) -> &[String] {
        if self.memo_events.is_empty() { &self.memo } else { &[] }
    }

    fn current(&self) -> Option<&Job> {
        self.jobs.iter().find(|j| !j.terminal())
    }

    fn writer(&mut self) -> Option<&mut Job> {
        let id = self.running.as_ref()?.task;
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    fn question(&self) -> &str {
        self.current().map(|j| j.card.question.as_str()).unwrap_or("")
    }
    fn last_result(&self) -> Option<serde_json::Value> {
        self.jobs.iter().filter(|j| !j.card.result.is_empty())
            .max_by_key(|j| j.card.revision)
            .map(|j| json!({"task":j.id,"goal":j.card.objective,"phase":j.card.phase,"result":j.card.result}))
    }
    pub fn view(&self) -> View {
        let current = self.current().map(|j| j.card.id.clone());
        let dispatch_held = self.voice_busy() || self.inbox.is_some();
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
            foreground: self.foreground.clone(),
            order: self.jobs.iter().filter(|j| !j.terminal()).map(|j| j.card.id.clone()).collect(),
            current,
            tasks: self.jobs.iter().map(|j| j.card.clone()).collect(),
            pending: usize::from(self.inbox.is_some()),
            dispatch_held,
            executing: self.running.as_ref().map(|r| r.task.to_string()),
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
        self.queue_goal(Changes { create: vec![text.into()], ..Default::default() }, window, None).map(|_| ())
    }

    fn queue_goal(&mut self, mut changes: Changes, window: Option<crate::computer::WindowTarget>,
                  responsive: Option<bool>) -> Result<usize, String> {
        let current = self.current().map(|j| j.id);
        if !changes.order.is_empty() {
            self.jobs.sort_by_key(|j| changes.order.iter().position(|id| *id == j.id).unwrap_or(usize::MAX));
        }
        let target = if !changes.create.is_empty() {
            let id = self.jobs.len() + 1;
            self.jobs.insert(0, Job::new(id));
            changes.add = std::mem::take(&mut changes.create);
            Some(id)
        } else {
            changes.task.or(current)
        };
        let j = self.jobs.iter_mut().find(|j| Some(j.id) == target)
            .ok_or("没有找到要修改或继续的任务。")?;
        if !changes.references.is_empty() { j.references = std::mem::take(&mut changes.references); }
        if !changes.add.is_empty() && j.terminal() {
            j.card.phase = Phase::Paused;
            j.omni = true;
        }
        j.history.todo.items.apply(changes);
        j.card.objective = j.history.todo.items.pending();
        j.card.result.clear();
        let id = j.id;
        if target != current && self.current().map(|j| j.id) == current && current.is_some() {
            return Ok(id);
        }
        self.interrupt();
        if let Some(j) = self.writer() { j.card.phase = Phase::Paused; }
        self.feedback.clear();
        self.board.expire();
        self.inbox = Some(Utterance { responsive, window, ..Default::default() });
        Ok(id)
    }

    pub fn poll(&mut self) -> Option<Run> {
        self.sequence += 1;
        if self.interactive || self.voice_busy() || self.running.is_some() { return None; }
        let input = self.inbox.take()?;
        let window = input.window;
        let index = self.jobs.iter().position(|j| !j.terminal())?;
        let j = &mut self.jobs[index];
        self.serial += 1;
        j.card.revision = self.serial;
        let goal = j.history.todo.items.pending();
        if goal.is_empty() {
            let summary = j.history.todo.items.summary(None);
            j.card.phase = j.history.todo.items.phase();
            j.card.question.clear();
            j.card.result = summary.clone();
            j.history.release_task();
            if j.card.phase == Phase::Partial { self.feedback = summary; }
            return None;
        }
        let others = self.jobs.iter().filter(|j| j.id != self.jobs[index].id && !j.terminal())
            .map(|j| j.card.objective.clone()).collect();
        let mut shared = self.jobs.iter().filter(|j| self.jobs[index].references.contains(&j.id))
            .map(|j| j.history.resources()).collect::<String>();
        if let [turn] = self.dialogue.user_history.as_slice() && turn["text"] == goal {
            // The executor already receives the verbatim user message.
            shared.push_str(&format!("原话来源：{}。\n", turn["source"].as_str().unwrap_or_default()));
        } else if !self.dialogue.user_history.is_empty() {
            shared.push_str(&format!("\n用户原话（时间正序）{}\n", json!(self.dialogue.user_history)));
        }
        if let Some(result) = self.last_result() {
            shared.push_str(&format!("最近执行结果（仅对应当时的任务）{result}\n"));
        }
        let j = &mut self.jobs[index];
        if !input.direct.is_empty() { j.omni = true; }
        let mut checkpoint = j.history.take_for_run();
        checkpoint.visited = std::mem::take(&mut self.visited);
        checkpoint.todo.task = j.id;
        checkpoint.todo.other_tasks = others;
        checkpoint.receive(&goal, window);
        if let Some(fast) = input.responsive { checkpoint.todo.responsive = fast; }
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            checkpoint.use_resources(&j.references, &shared);
            checkpoint.warmup = input.warmup;
        }
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        j.card.app = self.foreground.clone();
        j.card.phase = Phase::Running;
        j.card.question.clear();
        self.running = Some(InFlight {
            task: j.id,
            key: key.clone(),
            stop: stop.clone(),
        });
        super::Trace::run(Some(&key)).record("run_scheduled",
            json!({"direct":true,"target":super::trace::window(window)}),
            || json!({"input":goal,"task":j.id}));
        Some(Run {
            key,
            started: Instant::now(),
            omni: j.omni,
            direct: input.direct,
            receipt_only: false,
            goal,
            stop,
            checkpoint,
        })
    }

    fn interrupt(&mut self) {
        if let Some(run) = &self.running {
            run.stop.store(true, Ordering::SeqCst);
        }
    }
    fn park(&mut self, task: Option<usize>, phase: Phase) {
        if self.current().map(|j| j.id) == task {
            self.inbox = None;
            self.feedback.clear();
            self.interrupt();
        }
        if let Some(j) = self.jobs.iter_mut().find(|j| Some(j.id) == task) {
            j.card.phase = phase;
            j.card.question.clear();
            if phase == Phase::Cancelled { j.history = LiveCheckpoint::default(); }
        }
    }

    pub fn stop(&mut self) {
        self.interactive = false;
        self.microphone = None;
        self.speaking = false;
        self.dialogue.reset_queue();
        if let Some(j) = self.current() {
            let task = j.id;
            self.memo_events.push_back(json!({
                "任务":task, "本轮目标":j.card.objective, "操作":Phase::Cancelled
            }));
            self.park(Some(task), Phase::Cancelled);
        }
        self.feedback.clear();
    }

    pub fn observed(&mut self, key: &str, name: &str) {
        if self.matches_run(key) && !name.is_empty() {
            self.foreground = name.into();
            if let Some(j) = self.writer() { j.card.app = name.into(); }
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
        Ok(!self.interactive && !self.voice_busy() && self.inbox.is_none())
    }

    pub fn progress(&mut self, text: &str) {
        if let Some(j) = self.writer() {
            j.card.push_step(Step::Progress(format!("进度 {text}").chars().take(480).collect()));
        }
    }

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        if !self.matches_run(key) {
            return;
        }
        let Some(j) = self.writer() else { return };
        if let Some(ok) = result {
            if let Some(Step::Action(s)) = j.card.steps.back_mut()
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
            j.card.push_step(Step::Action(format!("进行中 {label}").chars().take(480).collect()));
        }
    }

    pub fn finish(&mut self, run: Run, outcome: Result<String, String>) {
        if !self.matches_run(&run.key) {
            return;
        }
        let active = self.running.take().unwrap();
        let Some(j) = self.jobs.iter_mut().find(|j| j.id == active.task) else { return };
        if j.card.phase == Phase::Cancelled {
            return;
        }
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        let question = checkpoint.question.take();
        self.visited = std::mem::take(&mut checkpoint.visited);
        j.history = checkpoint;
        if let Some(Step::Action(s)) = j.card.steps.back_mut()
            && let Some(name) = s.strip_prefix("进行中 ")
        {
            *s = format!("结果待核对 {name}");
        }
        // Keep real tool receipts even from an interrupted run, but never its conclusion.
        if active.stop.load(Ordering::SeqCst) {
            return;
        }
        let text = question.unwrap_or_else(|| outcome.unwrap_or_else(|error| error));
        self.memo_events.push_back(json!({
            "任务":j.id, "本轮目标":run.goal, "执行端报告":text,
            "操作记录":j.card.actions().collect::<Vec<_>>(), "最近回执":j.history.progress()["receipt"]
        }));
        j.history.record_reply(&text);
        j.card.phase = status;
        if j.terminal() {
            j.history.release_task();
        }
        if status == Phase::Question {
            j.card.question = text;
        } else {
            if status != Phase::Done || !run.receipt_only {
                self.feedback = text.clone();
            }
            j.card.result = text;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.interrupt();
    }
}
