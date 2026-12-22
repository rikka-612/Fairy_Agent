//! One serial desktop writer per session. Each task keeps its own execution checkpoint.
use crate::computer::{LiveCheckpoint, live_todo::{Changes, NewTask}};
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
    Partial,
    Blocked,
    Done,
    Failed,
    Cancelled,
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
    id: usize,
    references: Vec<usize>,
    card: Card,
    history: LiveCheckpoint,
}

impl Job {
    fn terminal(&self) -> bool {
        matches!(self.card.phase, Phase::Done | Phase::Cancelled)
            || self.card.phase == Phase::Partial && self.history.todo.items.pending().is_empty()
    }

    fn new(id: usize, objective: String) -> Self {
        let task = Brief { id: id.to_string(), app: String::new(), objective };
        let card = Card {
            task,
            revision: 1,
            phase: Phase::Paused,
            question: String::new(),
            result: String::new(),
            steps: VecDeque::new(),
        };
        Self {
            id,
            references: Vec::new(),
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

#[derive(Default)]
struct Utterance {
    responsive: Option<bool>,
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    window: Option<crate::computer::WindowTarget>,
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
        if self.checkpoint.question.is_some() {
            return Phase::Question;
        }
        if result.is_err() {
            return Phase::Failed;
        }
        self.checkpoint.report.unwrap_or_else(|| {
            if self.checkpoint.todo.items.pending().is_empty() { Phase::Done } else { Phase::Paused }
        })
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
    pub id: u64,
    foreground: String,
    feedback: String,
    serial: u64,
    sequence: u64,
    jobs: Vec<Job>,
    visited: std::collections::HashMap<String, crate::computer::WindowTarget>,
    recent: VecDeque<String>,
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
            jobs: Vec::new(),
            visited: Default::default(),
            recent: VecDeque::new(),
            inbox: None,
            running: None,
        }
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
            .map(|j| json!({"task":j.id,"goal":j.card.task.objective,"phase":j.card.phase,"result":j.card.result}))
    }
    pub fn view(&self) -> View {
        let current = self.current().map(|j| j.card.task.id.clone());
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
            order: self.jobs.iter().filter(|j| !j.terminal()).map(|j| j.card.task.id.clone()).collect(),
            current,
            tasks: self.jobs.iter().map(|j| j.card.clone()).collect(),
            recent: self.recent.clone(),
            pending: usize::from(self.inbox.is_some()),
            dispatch_held: self.voice_busy() || self.inbox.is_some(),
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
        self.queue_goal(Changes { create: Some(NewTask { goal: text.into(), items: vec![text.into()] }), ..Default::default() }, window, None);
        Ok(())
    }

    fn queue_goal(&mut self, mut changes: Changes, window: Option<crate::computer::WindowTarget>,
                  responsive: Option<bool>) {
        let current = self.current().map(|j| j.id);
        let target = if let Some(new) = changes.create.take() {
            let id = self.jobs.len() + 1;
            self.jobs.insert(0, Job::new(id, new.goal));
            changes.add = new.items;
            Some(id)
        } else {
            changes.task.or(current)
        };
        if !changes.order.is_empty() {
            self.jobs.sort_by_key(|j| changes.order.iter().position(|id| *id == j.id).unwrap_or(usize::MAX));
        }
        if let Some(j) = self.jobs.iter_mut().find(|j| Some(j.id) == target) {
            if let Some(goal) = changes.goal.take() { j.card.task.objective = goal; }
            if !changes.references.is_empty() { j.references = std::mem::take(&mut changes.references); }
            if !changes.add.is_empty() && j.terminal() { j.card.phase = Phase::Paused; }
            j.history.todo.items.apply(changes);
        }
        if target != current && self.current().map(|j| j.id) == current && current.is_some() {
            return;
        }
        self.interrupt();
        if let Some(j) = self.writer() { j.card.phase = Phase::Paused; }
        self.feedback.clear();
        self.board.expire();
        self.inbox = Some(Utterance { responsive, window, ..Default::default() });
    }

    pub fn poll(&mut self) -> Option<Run> {
        self.sequence += 1;
        if self.interactive || self.voice_busy() || self.running.is_some() { return None; }
        let input = self.inbox.take()?;
        let window = input.window;
        let index = loop {
            let index = self.jobs.iter().position(|j| !j.terminal())?;
            let j = &mut self.jobs[index];
            let Ok((status, summary)) = j.history.todo.items.report("当前要求已处理。") else { break index };
            j.card.phase = status;
            j.card.question.clear();
            j.card.result = summary.clone();
            j.history.release_task();
            self.note(&summary);
        };
        let others = self.jobs.iter().filter(|j| j.id != self.jobs[index].id && !j.terminal())
            .map(|j| j.card.task.objective.clone()).collect();
        let mut shared = self.jobs.iter().filter(|j| self.jobs[index].references.contains(&j.id))
            .map(|j| j.history.resources()).collect::<String>();
        if !self.dialogue.user_history.is_empty() {
            shared.push_str(&format!("\n用户原话（时间正序，仅供理解意图变化，以当前清单为准）{}\n", json!(self.dialogue.user_history)));
        }
        if let Some(result) = self.last_result() {
            shared.push_str(&format!("最近执行结果（仅对应当时的任务）{result}\n"));
        }
        let j = &mut self.jobs[index];
        let goal = j.history.todo.items.pending();
        let mut checkpoint = j.history.take_for_run();
        checkpoint.visited = std::mem::take(&mut self.visited);
        checkpoint.todo.task = j.id;
        checkpoint.todo.objective = j.card.task.objective.clone();
        checkpoint.todo.other_tasks = others;
        checkpoint.receive(&goal, window);
        if let Some(fast) = input.responsive { checkpoint.todo.responsive = fast; }
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            checkpoint.use_resources(&j.references, &shared);
            checkpoint.warmup = input.warmup;
        }
        self.serial += 1;
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        j.card.revision = self.serial;
        j.card.task.app = self.foreground.clone();
        j.card.phase = Phase::Running;
        j.card.result.clear();
        j.card.question.clear();
        self.running = Some(InFlight {
            task: j.id,
            key: key.clone(),
            stop: stop.clone(),
        });
        super::Trace::run(Some(&key)).record("run_scheduled",
            json!({"direct":true,"target":super::trace::window(window)}),
            || json!({"input":goal,"task":j.id,"objective":j.card.task.objective}));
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
        if let Some(j) = self.jobs.iter_mut().find(|j| !j.terminal()) { j.card.phase = phase; }
    }
    fn retire(&mut self) {
        self.interrupt();
        for j in self.jobs.iter_mut().filter(|j| !j.terminal()) {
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
        if self.current().is_some() {
            self.retire();
            self.note("已取消当前工作。");
        }
    }

    pub fn observed(&mut self, key: &str, name: &str) {
        if self.matches_run(key) && !name.is_empty() {
            self.foreground = name.into();
            if let Some(j) = self.writer() { j.card.task.app = name.into(); }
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

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        if !self.matches_run(key) {
            return;
        }
        let Some(j) = self.writer() else { return };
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
        let Some(j) = self.jobs.iter_mut().find(|j| j.id == active.task) else { return };
        if j.card.phase == Phase::Cancelled {
            return;
        }
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        let question = checkpoint.question.take();
        self.visited = std::mem::take(&mut checkpoint.visited);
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
            let text = question.as_ref()
                .unwrap_or_else(|| match &outcome {
                    Ok(s) | Err(s) => s,
                });
            remember(&mut self.recent, format!("Fairy · {text}"));
            j.history.record_reply(text);
            j.card.phase = status;
            if j.terminal() {
                j.history.release_task();
            }
        }
        if let Some(q) = question {
            j.card.phase = Phase::Question;
            j.card.question = q;
            return;
        }
        match outcome {
            Ok(summary) => {
                self.feedback = summary.clone();
                j.card.result = summary;
                if j.terminal() && self.current().is_some() {
                    self.inbox = Some(Utterance::default());
                }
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
