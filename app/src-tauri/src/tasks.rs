//! Background agent tasks.
//!
//! An agent turn is a `Task` owned by the backend, not by the panel: it keeps running
//! while the panel is hidden or shows another conversation, and several can run at
//! once (each in its own runtime process, see dsh.rs). Every change is broadcast as
//! `task:update` (the whole task), and the eye at the screen edge is told what needs
//! the user (`presence.rs`).
//!
//! Tasks are kept in `<app data>/tasks.json` (newest first). One that was running when
//! the app quit comes back as failed.

use crate::memory::MemoryOp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::oneshot;

const MAX_TASKS: usize = 50;

/// A timeline entry shared by running tasks and saved conversation turns.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    /// "tool" or "note".
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Whether the step succeeded, if it has an outcome.
    pub ok: Option<bool>,
    pub at_ms: u64,
    pub dur_ms: Option<u64>,
}

impl Step {
    pub fn is_tool(&self) -> bool {
        self.kind == "tool" && self.step_type.as_deref() != Some("think")
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum TaskState {
    Running,
    /// Waiting for the user to allow or refuse one operation (`Task::approval`).
    NeedsApproval,
    Done,
    Failed,
    Stopped,
}

impl TaskState {
    pub fn active(self) -> bool {
        matches!(self, TaskState::Running | TaskState::NeedsApproval)
    }
}

/// One operation the agent wants to do that the approval policy holds for the user.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    /// Human-readable operation ("运行 rm -rf build").
    pub action: String,
    /// Why it was held ("会删除文件").
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSource {
    pub mailbox: String,
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_filename: Option<String>,
}

/// A timeline message from the agent or the user, shown outside tool steps.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineMessage {
    pub id: String,
    /// "agent" or "user".
    #[serde(default)]
    pub role: String,
    pub text: String,
    /// Number of tool steps that had accumulated when this message arrived.
    #[serde(default)]
    pub step_count: usize,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub conv_id: String,
    /// The conversation's dsh session (stopping kills its process).
    #[serde(default)]
    pub session: String,
    /// The user's question that started the turn.
    pub question: String,
    pub workspace: String,
    pub state: TaskState,
    /// Unix epoch milliseconds.
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub steps: Vec<Step>,
    /// Agent and user prose messages, separated from tool steps for the timeline.
    #[serde(default)]
    pub messages: Vec<TimelineMessage>,
    /// Live one-sentence progress summary shown while the task runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub answer: String,
    pub error: Option<String>,
    pub approval: Option<Approval>,
    #[serde(default)]
    pub memory: Vec<MemoryOp>,
    pub model: String,
    /// "quick" while a short reply is streaming, otherwise the agent backend.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub backend: String,
    /// "user" (started from a short conversation) or "fairy" (dispatched by Fairy,
    /// who reports on it in the main conversation).
    #[serde(default = "user_origin")]
    pub origin: String,
    /// A short title (Fairy's tasks).
    #[serde(default)]
    pub title: String,
    /// Follow-ups Fairy passed on while it was busy; they run after this turn.
    #[serde(default)]
    pub queued: Vec<String>,
    /// Prepares material for this scheduled follow-up (its result is kept for it,
    /// not reported).
    #[serde(default)]
    pub followup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_source: Option<MailSource>,
    /// Times it was picked up again after the app quit in the middle of it.
    #[serde(default)]
    pub resumes: u32,
    /// The user has seen how it ended (opened its conversation, or was looking at it).
    pub seen: bool,
    /// Its answer became a turn of the conversation (then the card shows that turn).
    pub settled: bool,
    /// The user allowed everything it asks for, for the rest of this piece of work (its
    /// conversation): later requests are granted without asking again.
    #[serde(default)]
    pub allow_rest: bool,
}

/// What the eye says about a task that needs the user, or is running.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub task_id: String,
    pub conv_id: String,
    /// "approval", "done", "failed", "running", or "fairy" (Fairy said something).
    pub kind: &'static str,
    /// The task, briefly (its question).
    pub title: String,
    /// What happened / what is asked.
    pub text: String,
    pub at_ms: u64,
    /// Said by Fairy (opens the main conversation).
    pub fairy: bool,
}

/// The error of a task the app quit in the middle of.
pub const INTERRUPTED: &str = "应用退出，任务中断了";

fn user_origin() -> String {
    "user".into()
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn one_line(s: &str, max: usize) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.trim_start_matches(['#', '>', '-', '*', ' ']);
    if line.chars().count() > max {
        line.chars().take(max).collect::<String>() + "…"
    } else {
        line.to_string()
    }
}

impl Task {
    pub fn is_quick(&self) -> bool {
        self.backend == "quick"
    }

    pub fn notice(&self) -> Notice {
        let (kind, text) = match self.state {
            TaskState::NeedsApproval => (
                "approval",
                self.approval.as_ref().map(|a| a.action.clone()).unwrap_or_else(|| "需要你确认".into()),
            ),
            TaskState::Running => (
                "running",
                self.summary.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                    .or_else(|| self.steps.iter().rev().find(|s| s.is_tool()).map(|s| s.text.clone()))
                    .unwrap_or_else(|| "Thinking".into()),
            ),
            TaskState::Done => ("done", one_line(&self.answer, 80)),
            TaskState::Failed | TaskState::Stopped => (
                "failed",
                if self.state == TaskState::Stopped { "已停止".into() } else { self.error.clone().unwrap_or_else(|| "出错了".into()) },
            ),
        };
        Notice {
            task_id: self.id.clone(),
            conv_id: self.conv_id.clone(),
            kind,
            title: if self.title.is_empty() { one_line(&self.question, 40) } else { self.title.clone() },
            text,
            at_ms: self.ended_ms.unwrap_or(self.started_ms),
            fairy: false,
        }
    }

    /// Needs the user: waiting for an approval, or ended and not looked at yet.
    pub fn wants_attention(&self) -> bool {
        self.state == TaskState::NeedsApproval || (!self.state.active() && !self.seen)
    }
}

pub struct Tasks {
    doc: crate::db::DocStore,
    list: Mutex<Vec<Task>>,
    /// Pending approvals: task id → the turn waiting for the answer.
    approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Tasks that were running when the app last quit (marked failed on load; picked
    /// up again at startup, see `resume_interrupted` in lib.rs).
    interrupted: Mutex<Vec<String>>,
}

impl Tasks {
    /// `legacy`: the tasks.json of earlier versions, imported once.
    pub fn load(doc: crate::db::DocStore, legacy: Option<&std::path::Path>) -> Self {
        let mut list: Vec<Task> = doc.load(legacy).unwrap_or_default();
        let mut interrupted = Vec::new();
        for t in list.iter_mut().filter(|t| t.state.active()) {
            t.state = TaskState::Failed;
            t.error = Some(INTERRUPTED.into());
            t.approval = None;
            t.ended_ms.get_or_insert_with(now_ms);
            // A quick question has no agent thread to resume.
            if !t.is_quick() { interrupted.push(t.id.clone()); }
        }
        let me = Self { doc, list: Mutex::new(list), approvals: Mutex::default(), interrupted: Mutex::new(interrupted) };
        me.save(&me.list.lock().unwrap());
        me
    }

    /// The tasks the last run of the app left in the middle (once).
    pub fn take_interrupted(&self) -> Vec<Task> {
        let ids = std::mem::take(&mut *self.interrupted.lock().unwrap());
        ids.iter().filter_map(|id| self.get(id)).collect()
    }

    /// Back to running, for one more turn in its conversation after an interruption.
    pub fn resume(&self, id: &str) -> Option<Task> {
        self.update(id, |t| {
            t.state = TaskState::Running;
            t.error = None;
            t.ended_ms = None;
            t.approval = None;
            t.answer.clear();
            t.messages.clear();
            t.summary = None;
            t.resumes += 1;
            t.seen = false;
            t.settled = false;
        })
    }

    fn save(&self, list: &[Task]) {
        self.doc.save(list);
    }


    pub fn create(&self, conv_id: &str, question: &str, workspace: &str, model: &str) -> Task {
        self.start(conv_id, question, workspace, model, None)
    }

    pub fn start_quick(&self, conv_id: &str, question: &str, workspace: &str, model: &str, started_ms: u64) -> Task {
        self.start(conv_id, question, workspace, model, Some(started_ms))
    }

    fn start(&self, conv_id: &str, question: &str, workspace: &str, model: &str, quick_start: Option<u64>) -> Task {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let task = Task {
            id: format!("t-{:x}-{n}", now_ms()),
            conv_id: conv_id.to_string(),
            session: String::new(),
            question: question.to_string(),
            workspace: workspace.to_string(),
            state: TaskState::Running,
            started_ms: quick_start.unwrap_or_else(now_ms),
            ended_ms: None,
            steps: Vec::new(),
            messages: Vec::new(),
            summary: None,
            answer: String::new(),
            error: None,
            approval: None,
            memory: Vec::new(),
            model: model.to_string(),
            backend: if quick_start.is_some() { "quick".into() } else { String::new() },
            origin: user_origin(),
            title: String::new(),
            queued: Vec::new(),
            followup: None,
            mail_source: None,
            resumes: 0,
            seen: false,
            settled: false,
            allow_rest: false,
        };
        let mut list = self.list.lock().unwrap();
        // Earlier failed / stopped turns of this conversation are superseded by the new one.
        for t in list.iter_mut().filter(|t| t.conv_id == conv_id && !t.state.active()) {
            t.seen = true;
            t.settled = true;
        }
        list.insert(0, task.clone());
        // Many quick replies must not evict a still-running task. The
        // permanent copy of a finished reply lives in its conversation.
        let mut retained = 0;
        list.retain(|t| {
            if t.state.active() { return true; }
            if t.is_quick() && t.seen && t.settled { return false; }
            retained += 1;
            retained <= MAX_TASKS
        });
        self.save(&list);
        task
    }

    /// Change a task; returns the changed copy (None: no such task).
    pub fn update(&self, id: &str, f: impl FnOnce(&mut Task)) -> Option<Task> {
        let mut list = self.list.lock().unwrap();
        let t = list.iter_mut().find(|t| t.id == id)?;
        f(t);
        let t = t.clone();
        self.save(&list);
        Some(t)
    }

    pub fn update_active(&self, id: &str, f: impl FnOnce(&mut Task)) -> Option<Task> {
        let mut list = self.list.lock().unwrap();
        let t = list.iter_mut().find(|t| t.id == id && t.state.active())?;
        f(t);
        let result = t.clone();
        self.save(&list);
        Some(result)
    }

    pub fn get(&self, id: &str) -> Option<Task> {
        self.list.lock().unwrap().iter().find(|t| t.id == id).cloned()
    }

    /// Tasks started by `origin` ("user" / "fairy"), newest first.
    pub fn by_origin(&self, origin: &str) -> Vec<Task> {
        self.list.lock().unwrap().iter().filter(|t| t.origin == origin).cloned().collect()
    }

    /// The turns of one short conversation, oldest first.
    pub fn in_conv(&self, conv_id: &str) -> Vec<Task> {
        let mut v: Vec<Task> = self.list.lock().unwrap().iter().filter(|t| t.conv_id == conv_id).cloned().collect();
        v.sort_by_key(|t| t.started_ms);
        v
    }

    pub fn active_count(&self) -> usize {
        self.list.lock().unwrap().iter().filter(|t| t.state.active()).count()
    }

    /// A task of this conversation that is still running, or ended without becoming a
    /// turn (failed / stopped): the card shows it after the conversation's turns.
    pub fn open_for_conv(&self, conv_id: &str) -> Option<Task> {
        self.list.lock().unwrap().iter().find(|t| t.conv_id == conv_id && !t.settled).cloned()
    }

    pub fn running_in_conv(&self, conv_id: &str) -> bool {
        self.list.lock().unwrap().iter().any(|t| t.conv_id == conv_id && t.state.active())
    }

    /// What needs the user, most urgent first: approvals, then unseen results, then
    /// running tasks. `except_conv` (the conversation on screen) is left out.
    pub fn notices(&self, except_conv: Option<&str>) -> Vec<Notice> {
        let list = self.list.lock().unwrap();
        let mut out: Vec<(u8, Notice)> = list
            .iter()
            .filter(|t| Some(t.conv_id.as_str()) != except_conv)
            // Fairy speaks for its own tasks.
            .filter(|t| t.origin != "fairy")
            .filter(|t| t.wants_attention() || t.state.active())
            .map(|t| {
                let rank = match t.state {
                    TaskState::NeedsApproval => 0,
                    TaskState::Running => 2,
                    _ => 1,
                };
                (rank, t.notice())
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.at_ms.cmp(&a.1.at_ms)));
        out.into_iter().map(|(_, n)| n).collect()
    }

    /// The user is looking at this conversation: its finished tasks are seen.
    pub fn mark_seen_conv(&self, conv_id: &str) -> bool {
        let mut list = self.list.lock().unwrap();
        let mut changed = false;
        for t in list.iter_mut().filter(|t| t.conv_id == conv_id && !t.state.active() && !t.seen) {
            t.seen = true;
            changed = true;
        }
        if changed {
            self.save(&list);
        }
        changed
    }

    pub fn delete_conv(&self, conv_id: &str) {
        let mut list = self.list.lock().unwrap();
        list.retain(|t| t.conv_id != conv_id || t.state.active());
        self.save(&list);
    }

    /// Hold the task for the user's answer to `approval`. The receiver yields the
    /// answer, or an error when the task is stopped meanwhile.
    pub fn ask(&self, id: &str, approval: Approval) -> (Option<Task>, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        let mut approvals = self.approvals.lock().unwrap();
        let t = self.update_active(id, |t| {
            t.state = TaskState::NeedsApproval;
            t.approval = Some(approval);
        });
        if t.is_some() {
            approvals.insert(id.to_string(), tx);
        }
        (t, rx)
    }

    /// The user answered; returns the task (back to running) if it was waiting.
    #[cfg_attr(not(debug_assertions), allow(dead_code))] // evaldrive (debug builds)
    pub fn answer(&self, id: &str, allow: bool) -> Option<Task> {
        self.answer_scoped(id, allow, false)
    }

    /// `rest`: allow the rest of what this piece of work asks for too (`allow_rest`).
    pub fn answer_scoped(&self, id: &str, allow: bool, rest: bool) -> Option<Task> {
        let mut approvals = self.approvals.lock().unwrap();
        let tx = approvals.remove(id)?;
        let task = self.update_active(id, |t| {
            t.state = TaskState::Running;
            t.approval = None;
            if allow && rest {
                t.allow_rest = true;
            }
        })?;
        let _ = tx.send(allow);
        Some(task)
    }

    /// Whether the user already allowed everything for the conversation `conv_id`'s work.
    pub fn allowed_rest(&self, conv_id: &str) -> bool {
        !conv_id.is_empty() && self.list.lock().unwrap().iter().any(|t| t.conv_id == conv_id && t.allow_rest)
    }

    /// Return `(task_id, title)` of the latest task currently waiting for approval.
    pub fn pending_approval(&self) -> Option<(String, String)> {
        let approvals = self.approvals.lock().unwrap();
        if approvals.is_empty() {
            return None;
        }
        let list = self.list.lock().unwrap();
        list.iter()
            .rev()
            .find(|t| t.state == TaskState::NeedsApproval && approvals.contains_key(&t.id))
            .map(|t| (t.id.clone(), t.title.clone()))
    }

    /// Forget a pending approval (the task is being stopped).
    pub fn drop_approval(&self, id: &str) {
        self.approvals.lock().unwrap().remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_steps_accept_legacy_rows_and_omit_empty_metadata() {
        let legacy = serde_json::json!({
            "id": "s1", "kind": "tool", "text": "运行 git status",
            "ok": true, "atMs": 2, "durMs": 400,
        });
        let mut step: Step = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(&step).unwrap(), legacy);
        step.step_type = Some("command".into());
        step.detail = Some("git status".into());
        let value = serde_json::to_value(&step).unwrap();
        assert_eq!(value["stepType"], "command");
        assert_eq!(value["detail"], "git status");
    }

    fn store(db: &std::sync::Arc<crate::db::Db>) -> crate::db::DocStore {
        crate::db::DocStore::new(db.clone(), "tasks")
    }

    #[test]
    fn reopened_conversation_keeps_its_new_reply_until_read() {
        let db = crate::db::temp("quick-reopen");
        let tasks = Tasks::load(store(&db), None);
        let first = tasks.start_quick("previous", "first", "", "m", 10);
        tasks.update(&first.id, |t| {
            t.state = TaskState::Done;
            t.settled = true;
            t.seen = true;
        });
        let next = tasks.start_quick("previous", "follow-up", "", "m", 20);
        assert_eq!(tasks.open_for_conv("previous").unwrap().id, next.id);
        assert_eq!(tasks.notices(None)[0].kind, "running");
        assert!(!tasks.mark_seen_conv("previous"));
        tasks.update_active(&next.id, |t| {
            t.state = TaskState::Done;
            t.settled = true;
            t.answer = "ready".into();
        });
        assert!(tasks.open_for_conv("previous").is_none());
        let restored = Tasks::load(store(&db), None);
        assert_eq!(restored.notices(None)[0].task_id, next.id);
        assert!(restored.mark_seen_conv("previous"));
        assert!(restored.notices(None).is_empty());
    }

    #[test]
    fn interrupted_quick_reply_is_visible_but_never_resumed_as_an_agent() {
        let db = crate::db::temp("quick-interrupted");
        let tasks = Tasks::load(store(&db), None);
        tasks.start_quick("c1", "follow-up", "", "m", 100);
        let restored = Tasks::load(store(&db), None);
        assert!(restored.take_interrupted().is_empty());
        assert_eq!(restored.open_for_conv("c1").unwrap().state, TaskState::Failed);
    }

    #[test]
    fn interrupted_tasks_come_back_failed() {
        let db = crate::db::temp("tasks-restart");
        let tasks = Tasks::load(store(&db), None);
        let t = tasks.create("c1", "整理下载目录", "/tmp", "m");
        drop(tasks);
        let again = Tasks::load(store(&db), None);
        let t = again.get(&t.id).unwrap();
        assert_eq!(t.state, TaskState::Failed);
        assert!(t.wants_attention());
        // Listed once for picking up again, and back to running when it is.
        let list = again.take_interrupted();
        assert_eq!(list.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec![t.id.as_str()]);
        assert!(again.take_interrupted().is_empty());
        let r = again.resume(&t.id).unwrap();
        assert_eq!((r.state, r.resumes, r.error.is_none()), (TaskState::Running, 1, true));
        // Ended tasks are not listed.
        drop(again);
        let db2 = crate::db::temp("tasks-restart-done");
        let a = Tasks::load(store(&db2), None);
        let d = a.create("c2", "x", "/tmp", "m");
        a.update(&d.id, |t| t.state = TaskState::Done);
        drop(a);
        assert!(Tasks::load(store(&db2), None).take_interrupted().is_empty());
    }

    #[test]
    fn notices_rank_approvals_first_and_skip_current_conv() {
        let db = crate::db::temp("tasks-notices");
        let tasks = Tasks::load(store(&db), None);
        let a = tasks.create("c1", "a", "", "m");
        let b = tasks.create("c2", "b", "", "m");
        let c = tasks.create("c3", "c", "", "m");
        tasks.update(&a.id, |t| {
            t.state = TaskState::Done;
            t.answer = "## 好了\n细节".into();
        });
        let (_, _rx) = tasks.ask(&b.id, Approval { action: "运行 rm x".into(), reason: "删除".into() });
        let n = tasks.notices(None);
        assert_eq!(n.iter().map(|n| n.kind).collect::<Vec<_>>(), vec!["approval", "done", "running"]);
        assert_eq!(n[1].text, "好了");
        assert_eq!(tasks.notices(Some("c2")).len(), 2);
        assert!(tasks.mark_seen_conv("c1"));
        assert_eq!(tasks.notices(None).len(), 2);
        assert!(tasks.answer(&b.id, true).is_some());
        assert_eq!(tasks.get(&b.id).unwrap().state, TaskState::Running);
        let _ = c;
    }
}
