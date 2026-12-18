//! Scheduling experiment. No desktop access, model credentials or tool dispatch.
//! The existing task loop owns the driver, the watch sender and all side effects.

use serde::Deserialize;
use std::future::Future;
use tokio::sync::watch;
use tokio::time::{Duration, Instant, timeout_at};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Window { pid: i64, window: i64 },
    Tab { session: u64, tab: u64, document: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub task_run: u64,
    pub target: Target,
    pub snapshot_id: u64,
    // Increment on every invalidation, including script execution without a new read.
    pub epoch: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Live {
    Current(Stamp),
    Invalidated,
    Stopped,
}

/// Projected input only. No driver tokens, native handles for input or callbacks.
pub struct Evidence<'a> {
    pub candidate_refs: &'a [usize],
    pub excerpt: &'a str,
    pub crop: Option<&'a [u8]>,
}

/// Defined before either model starts, e.g. "the address field in the delivery section".
#[derive(Clone, Copy)]
pub struct Question<'a> {
    pub id: u64,
    pub target_description: &'a str,
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub observer: Duration,
    pub max_extra_wait: Duration,
}

/// Only the planner can propose an intent. The full payload stays local.
pub enum Plan<I> {
    Inspect,
    NeedFullContext,
    Bind { question: u64, intent: I },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum Report {
    Located { ref_id: usize },
    PossibleEffect { ref_id: usize },
    Blocked {},
    Unknown {},
}

fn parse(reply: Option<String>) -> Option<Report> {
    let reply = reply.filter(|s| s.len() <= 1024)?;
    serde_json::from_str(&reply).ok()
}

#[derive(Debug, PartialEq)]
pub enum Next<I> {
    // Reuse the existing planner on the authoritative snapshot, at most once.
    Standard,
    Inspect,
    // Read-only evidence request. Never retry the operation or mark it done.
    Verify { stamp: Stamp, ref_id: usize },
    Discard,
    Stop,
    // A proposal for the existing scope, identity, approval and effect checks only.
    Revalidate { stamp: Stamp, ref_id: usize, intent: I },
}

/// A proposal is neither clonable nor an authorization. Re-check the task after
/// any queueing delay. The action executor still rechecks immediately before input.
#[must_use]
pub struct Pending<I> {
    stamp: Stamp,
    live: watch::Receiver<Live>,
    next: Next<I>,
}

impl<I> Pending<I> {
    pub fn take(self) -> Next<I> {
        let state = self.live.borrow();
        match *state {
            Live::Stopped => Next::Stop,
            Live::Current(s) if s == self.stamp && matches!(self.live.has_changed(), Ok(false)) => self.next,
            _ => Next::Discard,
        }
    }
}

/// The caller supplies cold, cancellation-safe model futures with independent
/// cancellation state. No detached tasks or extra driver reads are created here.
pub async fn schedule<'a, I, P, O>(
    stamp: Stamp,
    mut live: watch::Receiver<Live>,
    question: Option<Question<'a>>,
    evidence: Evidence<'a>,
    budget: Budget,
    planner: impl FnOnce(Question<'a>) -> P,
    observer: impl FnOnce(Question<'a>, Evidence<'a>) -> O,
) -> Pending<I>
where
    P: Future<Output = Plan<I>>,
    O: Future<Output = Option<String>>,
{
    let current = *live.borrow_and_update();
    let question = question.filter(|q| {
        !q.target_description.trim().is_empty()
            && !evidence.candidate_refs.is_empty()
            && (!evidence.excerpt.trim().is_empty() || evidence.crop.is_some_and(|b| !b.is_empty()))
            && !budget.observer.is_zero()
    });
    let next = match (current, question) {
        (Live::Stopped, _) => Next::Stop,
        (Live::Current(s), _) if s != stamp => Next::Discard,
        (Live::Invalidated, _) => Next::Discard,
        (_, None) => Next::Standard,
        (_, Some(q)) => {
            let refs = evidence.candidate_refs;
            let cutoff = Instant::now() + budget.observer;
            let decide = async {
                let plan = planner(q);
                let read = timeout_at(cutoff, observer(q, evidence));
                tokio::pin!(plan, read);
                // Keep the original losing future. Recreating a model call here
                // would double its latency, spend and cancellation side effects.
                let (proposal, early) = tokio::select! {
                    biased;
                    result = &mut read => (plan.await, Some(result)),
                    proposal = &mut plan => (proposal, None),
                };
                let intent = match proposal {
                    Plan::Inspect => return Next::Inspect,
                    Plan::Bind { question, intent } if question == q.id => intent,
                    _ => return Next::Standard,
                };
                let reply = match early {
                    Some(result) => result,
                    None => {
                        let deadline = cutoff.min(Instant::now() + budget.max_extra_wait);
                        match timeout_at(deadline, &mut read).await {
                            Ok(result) => result,
                            Err(_) => return Next::Standard,
                        }
                    }
                };
                let unique = |id| id != 0 && refs.iter().filter(|&&r| r == id).count() == 1;
                match parse(reply.ok().flatten()) {
                    Some(Report::Located { ref_id }) if unique(ref_id) => {
                        Next::Revalidate { stamp, ref_id, intent }
                    }
                    Some(Report::PossibleEffect { ref_id }) if unique(ref_id) => {
                        Next::Verify { stamp, ref_id }
                    }
                    Some(Report::PossibleEffect { .. }) => Next::Inspect,
                    Some(Report::Blocked {}) => Next::Inspect,
                    _ => Next::Standard,
                }
            };
            tokio::select! {
                biased;
                _ = live.changed() => Next::Discard,
                result = decide => result,
            }
        }
    };
    Pending { stamp, live, next }
}

#[cfg(test)]
mod tests;
