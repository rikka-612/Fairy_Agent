//! Noticing that the computer slept (a laptop lid closed). A thread wakes every few
//! seconds; when far more wall-clock time has passed than it slept, the machine was
//! asleep in between. Works the same on macOS and Windows, with no OS notifications.
//!
//! An agent turn running across a sleep often fails after the wake (its connections
//! timed out, the runtime process died): such a failure is an interruption, and the
//! task is picked up again (`lib.rs`, `run_task`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const TICK: Duration = Duration::from_secs(5);
/// More than this beyond a tick: the machine slept.
const SLEEP_GAP_MS: u64 = 30_000;
/// A failure this long after a wake is still blamed on the sleep.
const BLAME_MS: u64 = 15 * 60 * 1000;

/// When the last sleep began and ended (Unix ms; 0 = none seen).
static SLEPT_AT: AtomicU64 = AtomicU64::new(0);
static WOKE_AT: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    crate::tasks::now_ms()
}

pub fn setup() {
    std::thread::spawn(|| {
        let mut before = now_ms();
        loop {
            std::thread::sleep(TICK);
            let now = now_ms();
            if now.saturating_sub(before) > TICK.as_millis() as u64 + SLEEP_GAP_MS {
                record(before, now);
            }
            before = now;
        }
    });
}

/// A sleep from `from` to `to` (also used by the evaluation driver to pretend one).
pub fn record(from: u64, to: u64) {
    SLEPT_AT.store(from, Ordering::SeqCst);
    WOKE_AT.store(to, Ordering::SeqCst);
    crate::log!("wake: the computer slept for {} s", to.saturating_sub(from) / 1000);
}

/// A turn that started at `started_ms` and failed now: did a sleep break it? The
/// sleep began after it started, and the failure came soon after the wake.
pub fn broke(started_ms: u64, now: u64) -> bool {
    judge(started_ms, now, SLEPT_AT.load(Ordering::SeqCst), WOKE_AT.load(Ordering::SeqCst))
}

/// The most recent detected sleep interval `(slept_ms, woke_ms)`, if any.
pub fn last_sleep() -> Option<(u64, u64)> {
    let slept = SLEPT_AT.load(Ordering::SeqCst);
    let woke = WOKE_AT.load(Ordering::SeqCst);
    (woke > slept && slept > 0).then_some((slept, woke))
}

fn judge(started: u64, now: u64, slept: u64, woke: u64) -> bool {
    woke != 0 && slept >= started && woke <= now && now - woke <= BLAME_MS
}

#[cfg(test)]
mod tests {
    use super::judge;

    #[test]
    fn blames_only_a_sleep_inside_the_turn_and_shortly_before_the_failure() {
        let m = 60_000;
        // Started at 0, slept 10–70 min, failed 2 min after waking.
        assert!(judge(0, 72 * m, 10 * m, 70 * m));
        // Failed long after the wake: something else.
        assert!(!judge(0, 100 * m, 10 * m, 70 * m));
        // The sleep was before the turn started.
        assert!(!judge(80 * m, 90 * m, 10 * m, 70 * m));
        // No sleep seen.
        assert!(!judge(0, 5 * m, 0, 0));
    }
}
