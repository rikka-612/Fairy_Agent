//! One serial desktop writer per session. Direct mode forwards original utterances.
//! The Director scheduler is retained for opt-in comparisons.
use super::{
    plan::{Brief, Plan, Resolved},
    visual::{Frame, Views},
};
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
    Ready,
    Running,
    Paused,
    Manual,
    Question,
    Replied,
    Partial,
    Blocked,
    Done,
    Failed,
    Cancelled,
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
    reference: Option<(crate::computer::WindowTarget, String)>,
    card: Card,
    history: LiveCheckpoint,
    handoff: String,
    /// The most recent revision with actual execution, never a pending proposal.
    previous: Option<Value>,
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
            reference: None,
            history: LiveCheckpoint::default(),
            handoff: String::new(),
            previous: None,
        }
    }
    fn revise(&mut self, task: Brief) {
        let c = &mut self.card;
        if !c.steps.is_empty() || !c.result.is_empty() {
            self.previous = Some(json!({
                "revision":c.revision, "phase":c.phase, "result":short(&c.result, 320),
                "tool_events":c.steps.iter().rev().take(3).collect::<Vec<_>>()
            }));
        }
        c.revision += 1;
        c.task = task;
        c.result.clear();
        c.steps.clear();
        c.question.clear();
    }
    fn activate(&mut self) {
        self.card.phase = if !self.card.question.is_empty() {
            Phase::Question
        } else {
            Phase::Ready
        };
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
    /// True synchronously on input, before the Director or the network can respond.
    pub dispatch_held: bool,
    pub executing: Option<String>,
    pub recent: VecDeque<String>,
    pub question: String,
}

// Only uncommitted speech with a common context may replace a running
// inference. This state stays local to the session and out of the prompt.
#[derive(Clone, PartialEq, Eq)]
struct Address {
    board_version: u64,
    job: Option<usize>,
    app: String,
    window: Option<crate::computer::WindowTarget>,
    observation: Option<crate::computer::WindowTarget>,
}
struct Pending {
    id: u64,
    lines: Vec<String>,
    address: Option<Address>,
    last_input: Instant,
    replacements: u8,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Refresh {
    pub id: u64,
    pub queued: usize,
    pub delay_ms: u64,
}

struct Utterance {
    speech: Option<super::SpeechCue>,
    #[cfg(any(windows,target_os="macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    supplement: bool,
    board: super::ink::Board,
    at: Instant,
    window: Option<crate::computer::WindowTarget>,
    text: String,
    views: Option<Views>,
    current: Option<usize>,
    foreground: String,
    source: &'static str,
}
impl Utterance {
    fn address(&self) -> Address {
        Address {
            board_version: self.board.version,
            job: self.current,
            app: self.foreground.clone(),
            window: self.window,
            observation: self.views.as_ref().and_then(Views::target),
        }
    }
}

pub(super) struct Request {
    pub replaces: Option<u64>,
    pub preview_window: Option<crate::computer::WindowTarget>,
    pub(super) canvas_window: Option<crate::computer::WindowTarget>,
    pub id: u64,
    pub input: Value,
    pub views: Option<Views>,
}

impl Request {
    /// Preserve the internal event envelope for replay. Expose each outstanding
    /// sentence exactly once to both models, after all historical context.
    pub(super) fn model_input(&self) -> Value {
        let mut context = self.input.clone();
        if let Some(obj) = context.as_object_mut()
            && let Some(messages) = obj.remove("messages")
        {
            obj.remove("message");
            return json!({"context":context, "messages":messages});
        }
        context
    }

    pub fn drop_preview(&mut self) {
        self.preview_window = None;
        if let Some(obj) = self.input.as_object_mut() {
            obj.remove("preview");
        }
    }
    pub(super) fn focus(&mut self, app: &str, target: Option<crate::computer::WindowTarget>) {
        if self.canvas_window.is_some() && self.canvas_window != target {
            if let Some(obj) = self.input.as_object_mut() {
                obj.remove("canvas");
                obj.remove("marks");
            }
        }
        if self.preview_window.is_some() && self.preview_window != target {
            self.drop_preview();
        }
        if app.is_empty() {
            return;
        }
        if self
            .views
            .as_ref()
            .is_some_and(|v| target.is_none() || v.target() != target)
        {
            self.views = None;
            self.input["view_available"] = json!(false);
            self.input["document"] = Value::Null;
        }
        self.input["foreground"] = json!(app);
        self.input["foreground_source"] = json!("desktop");
    }
}

pub(crate) struct Run {
    pub key: String,
    pub app: String,
    pub reference: Option<(crate::computer::WindowTarget, String)>,
    pub goal: String,
    pub acceptance: Vec<String>,
    pub stop: Arc<AtomicBool>,
    pub checkpoint: LiveCheckpoint,
}

impl Run {
    pub(super) fn status(&self, result: &Result<String, String>) -> Phase {
        if self.stop.load(Ordering::SeqCst) { return Phase::Cancelled; }
        if self.checkpoint.blocked.is_some() { return Phase::Blocked; }
        if self.checkpoint.question.is_some() { return Phase::Question; }
        if result.is_err() { return Phase::Failed; }
        self.checkpoint.report.unwrap_or(Phase::Done)
    }
}

#[path = "speech.rs"]
pub(super) mod speech;

struct InFlight {
    key: String,
    job: usize,
    revision: u64,
    stop: Arc<AtomicBool>,
}

pub(super) struct Session {
    pub(super) direct: bool,
    #[cfg(any(windows, target_os = "macos"))]
    edits: crate::computer::SharedEdits,
    pub board: super::ink::Board,
    pub interactive: bool,
    pub(super) microphone: Option<String>,
    pub(super) speaking: bool,
    pub(super) dialogue: speech::Dialogue,
    pub id: u64,
    foreground: String,
    source: &'static str,
    last_output: Option<(usize, u64, String)>,
    feedback: String,
    serial: u64,
    sequence: u64,
    jobs: Vec<Job>,
    current: Option<usize>,
    order: VecDeque<usize>,
    recent: VecDeque<String>,
    question: String,
    inbox: VecDeque<Utterance>,
    deciding: Option<Pending>,
    retry: Vec<String>,
    running: Option<InFlight>,
    views: Views,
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
            direct: false,
            board: Default::default(),
            #[cfg(any(windows, target_os = "macos"))]
            edits: Default::default(),
            interactive: false,
            microphone: None,
            speaking: false,
            dialogue: Default::default(),
            foreground,
            source: "opening",
            last_output: None,
            feedback: String::new(),
            serial: 0,
            sequence: 0,
            jobs: vec![],
            current: None,
            order: VecDeque::new(),
            recent: VecDeque::new(),
            inbox: VecDeque::new(),
            deciding: None,
            retry: Vec::new(),
            running: None,
            question: String::new(),
            views: Views::default(),
        }
    }

    fn key(&self, i: usize) -> String {
        self.jobs[i].card.task.id.clone()
    }
    fn order_ids(&self) -> Vec<String> {
        self.order.iter().map(|&i| self.key(i)).collect()
    }
    fn question(&self) -> &str {
        if !self.question.is_empty() {
            &self.question
        } else {
            self.current
                .map(|i| self.jobs[i].card.question.as_str())
                .unwrap_or("")
        }
    }
    pub fn view(&self) -> View {
        View {
            board_version: self.board.version,
            feedback: self.feedback.clone(),
            activity: if self.running.is_some() || self.deciding.is_some() || !self.inbox.is_empty()
            {
                Activity::Working
            } else {
                Activity::Waiting
            },
            session: self.id,
            sequence: self.sequence,
            foreground: self.foreground.clone(),
            current: self.current.map(|i| self.key(i)),
            order: self.order_ids(),
            tasks: self.jobs.iter().map(|j| j.card.clone()).collect(),
            recent: self.recent.clone(),
            pending: self.inbox.len()
                + self.retry.len()
                + self.deciding.as_ref().map_or(0, |b| b.lines.len()),
            dispatch_held: self.voice_busy()
                || self.inbox.iter().any(|u| !u.supplement)
                || self.deciding.is_some()
                || !self.retry.is_empty(),
            executing: self.running.as_ref().map(|r| self.key(r.job)),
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
        if let Some(i) = self.current {
            self.jobs[i].history.opening = None;
        }
        // Never dispatch a speculative action after a correction. The old
        // writer owns the checkpoint until it returns, including late receipts.
        if self.direct {
            if let Some(active) = &self.running {
                active.stop.store(true, Ordering::SeqCst);
            }
            self.question.clear();
            self.feedback.clear();
        }
        self.dialogue.engaged();
        self.queue_line(text, window, false);
        Ok(())
    }

    fn queue_line(
        &mut self,
        text: &str,
        window: Option<crate::computer::WindowTarget>,
        supplement: bool,
    ) {
        self.board.expire();
        self.inbox.push_back(Utterance {
            speech: None,
            #[cfg(any(windows, target_os = "macos"))]
            warmup: None,
            supplement,
            board: self.board.clone(),
            at: Instant::now(),
            window,
            text: text.to_owned(),
            current: self.current,
            views: if self.direct {
                None
            } else {
                self.views.snapshot()
            },
            foreground: self.foreground.clone(),
            source: self.source,
        });
    }

    pub fn sample_focus(&mut self, app: String, target: Option<crate::computer::WindowTarget>) {
        if !app.is_empty() {
            self.set_focus(app, target.is_some() && target == self.views.target());
        }
    }

    pub fn set_focus(&mut self, app: String, same_window: bool) {
        if !same_window {
            self.views = Views::default();
        }
        if !app.is_empty() {
            self.foreground = app;
            self.source = "desktop";
        }
    }

    fn context(&self, item: &Utterance, views: Option<&Views>) -> Value {
        let tasks: Vec<_> = self
            .jobs
            .iter()
            .filter(|j| j.card.phase != Phase::Cancelled)
            .map(|j| {
                // Keep full briefs for work that may still execute. Earlier
                // completed jobs only need an address, outcome and identity.
                if j.card.phase == Phase::Done
                    && self.current.map(|i| self.key(i)) != Some(j.card.task.id.clone())
                {
                    return json!({"id":j.card.task.id, "app":j.card.task.app,
                       "objective":short(&j.card.task.objective,160), "target":j.card.task.target,
                       "revision":j.card.revision,
                       "phase":j.card.phase,"result":short(&j.card.result,240)});
                }
                let mut task = serde_json::to_value(&j.card.task).unwrap();
                if let Some(data) = task.as_object_mut() {
                    if j.card.task.objective == j.card.task.caption() {
                        data.remove("objective");
                    }
                    if j.card.task.preserve.is_empty() {
                        data.remove("preserve");
                    }
                    if j.card.task.requirements.is_empty() {
                        data.remove("requirements");
                    }
                }
                task["phase"] = json!(j.card.phase);
                task["revision"] = json!(j.card.revision);
                if let Some(prev) = &j.previous {
                    task["previous_execution"] = prev.clone();
                }
                task["question"] = json!(j.card.question);
                task["steps"] = json!(j.card.steps);
                task["result"] = json!(short(&j.card.result, 480));
                task
            })
            .collect();
        let output =
            self.last_output
                .as_ref()
                .and_then(|(i, revision, summary)| {
                    let card = &self.jobs[*i].card;
                    (card.phase == Phase::Done && card.revision == *revision).then(|| json!({
                "id":card.task.id, "revision":revision,"app":card.task.app,"result":summary
            }))
                });
        json!({"foreground":item.foreground,"foreground_source":item.source,
            "document":views.map(Views::reference),"last_output":output,
            "current":self.current.map(|i|self.key(i)),
            "tasks":tasks,"order":self.order_ids(),"recent":self.recent,
            "question":self.question(),"view_available":views.is_some(),"message":item.text})
    }

    fn preview(&self, input: &mut Value) -> Option<crate::computer::WindowTarget> {
        if !crate::computer::live_opening::enabled()
            || self.running.is_some()
            || !self.question().is_empty()
            || !self.retry.is_empty()
            || input.get("replayed").is_some()
        {
            return None;
        }
        let job = &self.jobs[self.current?];
        if !matches!(job.card.phase, Phase::Ready | Phase::Done) || !job.handoff.is_empty() {
            return None;
        }
        let src = job.history.source.as_ref().filter(|s| s.current())?;
        input["preview"] = src.offer();
        Some(crate::computer::WindowTarget {
            pid: src.pid,
            id: src.window,
        })
    }

    // A ticket is only armed by overlapping user input. The current request
    // may still finish first. New words supersede the ticket, not the task.
    pub fn refresh_ticket(&self) -> Option<Refresh> {
        let pending = self.deciding.as_ref()?;
        let address = pending.address.as_ref()?;
        if self.inbox.is_empty()
            || pending.replacements >= 3
            || pending.lines.len() + self.inbox.len() > 16
            || self.current != address.job
            || !self.question().is_empty()
            || self.inbox.iter().any(|u| u.address() != *address)
            || self
                .current
                .is_some_and(|i| self.jobs[i].card.phase == Phase::Manual)
        {
            return None;
        }
        // Let a dense burst settle. A single late correction usually finds a
        // busy Director rather than another sentence immediately behind it.
        let sparse = self.inbox.len() == 1
            && self.inbox[0]
                .at
                .saturating_duration_since(pending.last_input)
                .as_millis()
                >= 1500;
        Some(Refresh {
            id: pending.id,
            queued: self.inbox.len(),
            delay_ms: if sparse { 180 } else { 850 },
        })
    }

    pub fn refresh(&mut self, ticket: Refresh) -> Option<Request> {
        let active = self.refresh_ticket()?;
        if (ticket.id, ticket.queued) != (active.id, active.queued) {
            return None;
        }
        self.sequence += 1;
        let previous = self.deciding.take();
        Some(self.issue(previous))
    }

    fn issue(&mut self, previous: Option<Pending>) -> Request {
        self.serial += 1;
        // Never use a provisional task, confirmation, result or frame as the
        // prefix. Only the exact, still-uncommitted utterances are carried.
        let mut batch: Vec<_> = self.inbox.drain(..).collect();
        let address = batch.last().unwrap().address();
        let mergeable = self.retry.is_empty() && batch.iter().all(|u| u.address() == address);
        let last = batch.last_mut().unwrap();
        let last_input = last.at;
        let canvas_window = last.window;
        let views = last.views.take().filter(|_| last.current == self.current);
        let mut input = self.context(last, views.as_ref());
        let marks = last.board.for_window(last.window);
        if !marks.is_empty() && mergeable {
            input["marks"] = json!(marks);
        }
        if mergeable && last.window.is_some() {
            input["canvas"] = json!(true);
        }
        let (mut lines, replaces, replacements) = match previous {
            Some(p) => (p.lines, Some(p.id), p.replacements + 1),
            None => {
                let retry = std::mem::take(&mut self.retry);
                if !retry.is_empty() {
                    input["replayed"] = json!(retry.len());
                }
                (retry, None, 0)
            }
        };
        lines.extend(batch.into_iter().map(|u| u.text));
        if lines.len() > 1 {
            input["messages"] = json!(lines);
        }
        let preview_window = if input.get("marks").is_some() {
            None
        } else {
            self.preview(&mut input)
        };
        self.deciding = Some(Pending {
            id: self.serial,
            lines,
            address: mergeable.then_some(address),
            last_input,
            replacements,
        });
        Request {
            canvas_window,
            preview_window,
            replaces,
            id: self.serial,
            input,
            views,
        }
    }

    /// Keep one conversation and one card. A new dispatch key cancels stale
    /// actions without replacing the conversation or waiting for another LLM.
    fn direct_run(&mut self) -> Option<Run> {
        if self.interactive || self.voice_busy() || self.running.is_some() || self.inbox.is_empty()
        {
            return None;
        }
        let last = self.inbox.back_mut()?;
        let window = last.window;
        #[cfg(any(windows,target_os="macos"))]
        let warmup = last.warmup.take();
        let mut lines = Vec::new();
        let mut speech = Vec::new();
        for input in self.inbox.drain(..) {
            remember(&mut self.recent, format!("你 · {}", input.text));
            speech.push(input.speech);
            lines.push(input.text);
        }
        let goal = lines.join("\n");
        if self.current.is_none() {
            let task = Brief {
                id: "live".into(),
                app: String::new(),
                objective: String::new(),
                target: None,
                acceptance: vec![],
                requirements: vec![],
                preserve: vec![],
                marks: vec![],
            };
            self.jobs.clear();
            self.jobs.push(Job::new(task));
            self.current = Some(0);
        }
        self.order = VecDeque::from([0]);
        let j = &mut self.jobs[0];
        let mut checkpoint = std::mem::take(&mut j.history);
        let continuing = matches!(j.card.phase, Phase::Running | Phase::Paused)
            && !j.card.task.objective.is_empty();
        if j.card.phase == Phase::Done {
            checkpoint.release_task();
        }
        // Unfinished work retains its evidence without inheriting an expired
        // execution budget. A completed task starts a fresh card.
        let carry = continuing || matches!(j.card.phase,
            Phase::Question | Phase::Partial | Phase::Blocked | Phase::Replied);
        if !carry {
            j.card.steps.clear();
        }
        checkpoint.receive(lines, window, continuing);
        checkpoint.todo.voice(speech);
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
            checkpoint.warmup = warmup;
        }
        self.serial += 1;
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        if carry {
            j.card.task.objective.push_str(&format!("\n{goal}"));
        } else {
            j.card.task.objective = goal.clone();
        }
        j.card.task.app = self.foreground.clone();
        j.card.phase = Phase::Running;
        j.card.result.clear();
        j.card.question.clear();
        self.running = Some(InFlight {
            key: key.clone(),
            job: 0,
            revision: j.card.revision,
            stop: stop.clone(),
        });
        super::Trace::run(Some(&key)).record("run_scheduled",
            json!({"direct":true,"interrupted_previous":continuing,"target":super::trace::window(window)}),
            || json!({"input":goal}));
        Some(Run {
            key,
            app: self.foreground.clone(),
            reference: None,
            goal,
            acceptance: vec![],
            stop,
            checkpoint,
        })
    }

    pub fn poll(&mut self) -> (Option<Request>, Option<Run>) {
        self.sequence += 1;
        if self.direct {
            return (None, self.direct_run());
        }
        if self.deciding.is_some() {
            return (None, None);
        }
        if !self.inbox.is_empty() {
            return (Some(self.issue(None)), None);
        }
        if self.interactive || self.voice_busy() || self.running.is_some() {
            return (None, None);
        }
        let Some(mut i) = self.current else {
            return (None, None);
        };
        // Only successful completion advances the schedule. An incoming utterance
        // that raced the last step is fully settled before advancing it.
        if self.jobs[i].card.phase == Phase::Done && self.order.front() == Some(&i) {
            self.order.pop_front();
            let Some(&next) = self.order.front() else {
                return (None, None);
            };
            i = next;
            self.current = Some(i);
            self.views = Views::default();
            self.jobs[i].activate();
            self.note(&format!(
                "上一项已完成，接下来处理「{}」。",
                self.jobs[i].card.task.app
            ));
        }
        let j = &mut self.jobs[i];
        if self.order.front() != Some(&i) || j.card.phase != Phase::Ready {
            return (None, None);
        }
        // A queued job may outlive the mark the user pointed at. Verify its
        // geometry at dispatch, including when resuming after an interruption.
        if let Some((window, geometry)) = &j.reference {
            let now = self.board.references(Some(*window), &j.card.task.marks);
            if !matches!(now, Ok(Some((_, ref points))) if points == geometry) {
                self.clarify("标注已改变或失效，请重新指定目标。");
                return (None, None);
            }
        }
        self.serial += 1;
        let key = format!("live:{}:{}", self.id, self.serial);
        let stop = Arc::new(AtomicBool::new(false));
        self.running = Some(InFlight {
            key: key.clone(),
            job: i,
            revision: j.card.revision,
            stop: stop.clone(),
        });
        j.card.phase = Phase::Running;
        j.card.result.clear();
        let mut checkpoint = std::mem::take(&mut j.history);
        super::Trace::run(Some(&key)).record(
            "run_scheduled",
            json!({
                "task": j.card.task.id, "revision": j.card.revision, "app": j.card.task.app,
            }),
            || json!({"brief": j.card.task}),
        );
        checkpoint.handoff = std::mem::take(&mut j.handoff);
        #[cfg(any(windows, target_os = "macos"))]
        {
            checkpoint.edits = self.edits.clone();
        }
        (
            None,
            Some(Run {
                key,
                app: j.card.task.app.clone(),
                goal: j.card.task.render(),
                reference: j.reference.clone(),
                acceptance: j.card.task.acceptance.clone(),
                stop,
                checkpoint,
            }),
        )
    }

    fn note(&mut self, text: &str) {
        self.feedback = text.to_owned();
        remember(&mut self.recent, format!("Fairy · {text}"));
    }
    fn interrupt(&mut self) {
        if let Some(run) = &self.running {
            run.stop.store(true, Ordering::SeqCst);
        }
        self.views = Views::default();
    }
    fn park(&mut self, phase: Phase) {
        self.interrupt();
        if let Some(i) = self.current {
            let c = &mut self.jobs[i].card;
            if !matches!(c.phase, Phase::Done | Phase::Cancelled | Phase::Failed) {
                c.phase = phase;
            }
        }
    }
    fn clarify(&mut self, question: &str) {
        self.order.clear();
        self.park(Phase::Question);
        self.question = question.into();
        self.note(question);
    }
    fn retire(&mut self, i: usize) {
        if self.current == Some(i) {
            self.interrupt();
        }
        let j = &mut self.jobs[i];
        j.card.phase = Phase::Cancelled;
        j.card.question.clear();
        j.history = LiveCheckpoint::default();
        self.order.retain(|&n| n != i);
        if self.current == Some(i) {
            self.current = None;
        }
    }

    pub fn awaiting(&self, id: u64) -> bool {
        self.deciding.as_ref().map(|v| v.id) == Some(id)
    }

    pub fn decided(&mut self, id: u64, plan: Result<Plan, String>) {
        self.decided_with(id, plan, None);
    }

    fn agreed(
        &self,
        p: &Plan,
        draft: &Value,
    ) -> Option<(usize, crate::computer::live_opening::Opening)> {
        if !self.inbox.is_empty()
            || self.running.is_some()
            || p.tasks.len() != 1
            || !p.draw.is_empty()
            || !p.tasks[0].marks.is_empty()
            || !p.retire.is_empty()
            || !p.handoff.is_empty()
            || !p.ask.is_empty()
            || !p.inspect.is_empty()
            || !self.question().is_empty()
            || !p.reply.is_empty()
        {
            return None;
        }
        let i = self.current?;
        let j = &self.jobs[i];
        let new = &p.tasks[0];
        let old = &j.card.task;
        if !matches!(j.card.phase, Phase::Ready | Phase::Done)
            || new.id != old.id
            || new
                .target
                .as_ref()
                .is_some_and(|t| Some(t) != old.target.as_ref())
            || p.order.as_ref().is_some_and(|o| o.first() != Some(&old.id))
            || !j.handoff.is_empty()
        {
            return None;
        }
        let source = j.history.source.as_ref()?;
        Some((i, source.agree(&p.confirm_args, draft)?))
    }
    pub fn decided_with(&mut self, id: u64, plan: Result<Plan, String>, draft: Option<&Value>) {
        if !self.awaiting(id) {
            return;
        }
        let pending = self.deciding.take().unwrap();
        let lines = pending.lines;
        let trace = super::Trace::session(self.id).request(id);
        // Only combine with speech already queued at the point of failure.
        // No timer, background retry or replay after a later user takeover.
        if plan.is_err() && !self.inbox.is_empty() {
            trace.event(
                "plan_deferred",
                json!({"reason": "queued_input", "queued": self.inbox.len()}),
            );
            self.retry = lines;
            return;
        }
        for raw in lines {
            remember(&mut self.recent, format!("你 · {raw}"));
        }
        if let Ok(p) = &plan
            && p.inspect.trim().is_empty()
            && !p.ask.trim().is_empty()
            && self.running.is_some()
        {
            trace.record(
                "plan_question",
                json!({"continued": true}),
                || json!({"message": p.ask}),
            );
            self.note(&p.ask);
            return;
        }
        let opening = plan.as_ref().ok().and_then(|p| self.agreed(p, draft?));
        let resolved = plan.and_then(|p| {
            if !p.inspect.trim().is_empty() {
                return Err("看不到足够的画面信息。请具体说一下要改的对象和位置。".into());
            }
            if !p.ask.trim().is_empty() {
                return Err(p.ask);
            }
            p.resolve(
                self.jobs.len(),
                self.jobs
                    .iter()
                    .enumerate()
                    .filter(|(_, j)| j.card.phase != Phase::Cancelled)
                    .map(|(i, j)| (i, j.card.task.clone())),
            )
        });
        match resolved {
            Ok(mut p) => {
                let mut refs = Vec::new();
                let only_ink = !p.draw.is_empty()
                    && p.updates.is_empty()
                    && p.order.is_none()
                    && p.reply.is_empty();
                if !p.draw.is_empty() || p.updates.iter().any(|(_, b)| !b.marks.is_empty()) {
                    let Some(at) = pending
                        .address
                        .filter(|a| a.board_version == self.board.version)
                    else {
                        self.clarify("标注或目标窗口已变化，请按当前画面再说一次。");
                        return;
                    };
                    for (i, b) in &p.updates {
                        match self.board.references(at.window, &b.marks) {
                            Ok(r) => refs.push((*i, r)),
                            Err(e) => {
                                self.clarify(&e);
                                return;
                            }
                        }
                    }
                    if let Err(e) = self
                        .board
                        .apply(at.window, std::mem::take(&mut p.draw), false)
                    {
                        self.clarify(&e);
                        return;
                    }
                }
                for (i, b) in &p.updates {
                    if let Some(job) = self.jobs.get_mut(*i)
                        && job.card.task != *b
                    {
                        job.reference = None;
                    }
                }
                self.apply(p);
                trace.event("plan_applied", json!({
                    "current": self.current.map(|i| self.key(i)), "order": self.order_ids(),
                    "tasks": self.jobs.iter().map(|job| json!({
                        "task": job.card.task.id, "revision": job.card.revision, "phase": job.card.phase,
                    })).collect::<Vec<_>>(),
                }));
                if only_ink {
                    self.feedback = "屏幕标注已更新。".into();
                    self.question.clear();
                }
                for (i, r) in refs {
                    self.jobs[i].reference = r;
                }
                if let Some((i, proposal)) = opening
                    && self.current == Some(i)
                    && self.order.front() == Some(&i)
                    && self.jobs[i].card.phase == Phase::Ready
                {
                    self.jobs[i].history.opening = Some(proposal);
                }
            }
            Err(q) => {
                trace.record("plan_clarified", json!({}), || json!({"message": q}));
                self.clarify(&q);
            }
        }
    }

    fn apply(&mut self, p: Resolved) {
        let Resolved {
            draw: _,
            updates,
            order,
            retire,
            handoff,
            reply,
        } = p;
        let old = self.current;
        let explicit = order.is_some();
        let mut changed = false;
        let has_updates = !updates.is_empty();
        for (i, task) in updates {
            if i == self.jobs.len() {
                self.jobs.push(Job::new(task));
            } else {
                let j = &mut self.jobs[i];
                if j.card.task != task || !j.card.question.is_empty() {
                    changed |= old == Some(i);
                    j.revise(task);
                    if old != Some(i) {
                        j.card.phase = Phase::Paused;
                    }
                }
            }
        }
        let ending = old.is_some_and(|i| retire.contains(&i));
        for i in retire {
            self.retire(i);
        }
        if ending || !handoff.is_empty() {
            self.order.clear();
        }
        if let Some(order) = order {
            self.order = order.into();
        }
        if !handoff.is_empty()
            && let Some(i) = old
            && !ending
        {
            self.jobs[i].handoff = handoff.clone();
            self.jobs[i].history.source = None;
        }
        if !explicit
            && !ending
            && handoff.is_empty()
            && changed
            && self.order.is_empty()
            && let Some(i) = old
            && matches!(self.jobs[i].card.phase, Phase::Done | Phase::Question)
        {
            self.order.push_back(i);
        }

        let next = self.order.front().copied();
        let moving = next != old;
        if (moving && (explicit || ending)) || changed || !handoff.is_empty() {
            self.park(if handoff.is_empty() {
                Phase::Paused
            } else {
                Phase::Manual
            });
        }
        if ending || explicit || changed || !handoff.is_empty() || !reply.trim().is_empty() {
            self.question.clear();
        }
        if let Some(i) = next {
            self.current = Some(i);
            if moving || changed || (explicit && self.jobs[i].card.phase != Phase::Running) {
                self.jobs[i].activate();
            }
        }
        if !reply.trim().is_empty() {
            self.note(&reply);
        } else if !handoff.is_empty() {
            self.note("交给你调整，等你说继续。");
        } else if ending && next.is_none() {
            self.note("已取消当前工作。");
        } else if explicit && next.is_none() {
            self.note("已请求暂停，保留当前进度。");
        } else if let Some(i) = next
            && (moving || explicit)
        {
            self.note(&format!("接下来处理「{}」。", self.jobs[i].card.task.app));
        } else if has_updates {
            self.note("已更新工作要求。");
        }
    }

    pub fn stop(&mut self) {
        self.interactive = false;
        self.microphone = None;
        self.speaking = false;
        self.dialogue.reset_queue();
        self.feedback = "已停止，等你继续。".into();
        self.deciding = None;
        self.retry.clear();
        self.inbox.clear();
        self.interrupt();
        self.order.clear();
        self.question.clear();
        if let Some(i) = self.current
            && !matches!(
                self.jobs[i].card.phase,
                Phase::Done | Phase::Cancelled | Phase::Failed
            )
        {
            self.retire(i);
            self.note("已取消当前工作。");
        }
    }

    pub fn observed(&mut self, key: &str, frame: Frame) {
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.key == key && !r.stop.load(Ordering::SeqCst))
        {
            let i = self.running.as_ref().unwrap().job;
            self.foreground = frame.facts["application"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.jobs[i].card.task.app)
                .to_owned();
            if self.direct {
                if let Some(i) = self.current {
                    self.jobs[i].card.task.app.clone_from(&self.foreground);
                }
                return;
            }
            self.source = "observed";
            self.views.record(frame);
        }
    }

    pub fn invalidate_view(&mut self, key: &str) {
        if self.matches_run(key) {
            self.views.invalidate();
        }
    }
    pub fn matches_run(&self, key: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.key == key)
    }

    /// A new utterance is not a cancellation. Let the planner finish thinking,
    /// but do not start another operation until the Director has resolved it.
    pub fn dispatch_ready(&self, key: &str) -> Result<bool, String> {
        if !self
            .running
            .as_ref()
            .is_some_and(|r| r.key == key && !r.stop.load(Ordering::SeqCst))
        {
            return Err("执行计划已失效".into());
        }
        Ok(!self.interactive
            && !self.voice_busy()
            && self.inbox.iter().all(|u| u.supplement)
            && self.deciding.is_none()
            && self.retry.is_empty())
    }

    pub fn step(&mut self, key: &str, label: &str, result: Option<bool>) {
        let Some(run) = self.running.as_ref().filter(|r| r.key == key) else {
            return;
        };
        if self.jobs[run.job].card.revision != run.revision {
            return;
        }
        let steps = &mut self.jobs[run.job].card.steps;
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

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn bind_browsers(&mut self, windows: &crate::computer::LiveBrowsers) {
        for (i, j) in self.jobs.iter_mut().enumerate() {
            if self.order.contains(&i)
                && !self.running.as_ref().is_some_and(|r| r.job == i)
                && let Ok(w) = windows.select(&j.card.task.app)
            {
                j.history.bind_if_empty(w);
            }
        }
    }

    pub fn finish(&mut self, run: Run, outcome: Result<String, String>) {
        if !self.matches_run(&run.key) {
            return;
        }
        let active = self.running.take().unwrap();
        let j = &mut self.jobs[active.job];
        if j.card.phase == Phase::Cancelled {
            return;
        }
        let status = run.status(&outcome);
        let mut checkpoint = run.checkpoint;
        checkpoint.opening = None;
        if outcome.is_err()
            || active.revision != j.card.revision
            || active.stop.load(Ordering::SeqCst)
        {
            checkpoint.source = None;
        }
        let question = checkpoint.question.take();
        let blocked = checkpoint.blocked.take();
        if j.handoff.is_empty() {
            j.handoff = std::mem::take(&mut checkpoint.handoff);
        }
        j.history = checkpoint;
        // A stale run can return real receipts for recovery, not proof for
        // the new revision. Never touch its phase, steps, question or result.
        if active.revision != j.card.revision {
            return;
        }
        if let Some(s) = j.card.steps.back_mut()
            && let Some(name) = s.strip_prefix("进行中 ")
        {
            *s = format!("结果待核对 {name}");
        }
        // Keep real tool receipts even from an interrupted run, but never its conclusion.
        if active.stop.load(Ordering::SeqCst) {
            return;
        }
        if self.direct {
            self.order.clear();
            let text = blocked
                .as_ref()
                .or(question.as_ref())
                .unwrap_or_else(|| match &outcome {
                    Ok(s) | Err(s) => s,
                });
            remember(&mut self.recent, format!("Fairy · {text}"));
            j.history.record_reply(text);
        }
        if let Some(reason) = blocked {
            j.card.phase = if self.direct { Phase::Blocked } else { Phase::Paused };
            j.card.result = reason.clone();
            self.question = reason;
            self.views = Views::default();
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
                if status == Phase::Done {
                    self.last_output = Some((active.job, active.revision, short(&summary, 480)));
                }
                self.feedback = summary.clone();
                j.card.result = summary;
            }
            Err(err) => {
                j.card.phase = Phase::Failed;
                self.feedback = err.clone();
                j.card.result = err;
                self.order.clear();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.interrupt();
    }
}
