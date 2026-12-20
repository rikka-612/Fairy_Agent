//! Per-utterance speculative reads. No ASR text is kept here or sent to a
//! planner. A queued final owns its own results through addressee routing.
#[cfg(windows)]
use super::live_preload;
use super::{Observation, WindowTarget, live_vision::Vision, platform};
use crate::live::trace::Trace;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::AppHandle;
use tokio::sync::oneshot;

struct Snapshot {
    read: Observation,
    started: Instant,
    finished: Instant,
    epoch: (usize, usize),
}

fn fresh(
    started: Instant,
    finished: Instant,
    initial: (usize, usize),
    now: Option<(usize, usize, Instant)>,
) -> bool {
    started.elapsed() <= Duration::from_secs(3)
        && now.is_some_and(|(changes, errors, frame)| {
            (changes, errors) == initial && frame >= finished
        })
}

#[derive(Default)]
pub(crate) struct Warmup {
    partials: usize,
    snapshot: Option<oneshot::Receiver<Snapshot>>,
    stop: Arc<AtomicBool>,
    #[cfg(windows)]
    windows: Option<(Instant, oneshot::Receiver<Vec<(String, String)>>)>,
    #[cfg(windows)]
    browser: Option<(
        &'static str,
        Instant,
        oneshot::Receiver<live_preload::Catalog>,
    )>,
}

impl Drop for Warmup {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Warmup {
    pub(crate) fn update(&mut self, app: &AppHandle, session: u64, text: &str, partial: bool) {
        if partial {
            self.partials += 1;
        }
        #[cfg(not(windows))]
        let _ = (app, text);
        #[cfg(windows)]
        {
            if self.windows.is_none()
                || self
                    .windows
                    .as_ref()
                    .is_some_and(|(at, _)| at.elapsed() > Duration::from_secs(3))
            {
                let (tx, rx) = oneshot::channel();
                self.windows = Some((Instant::now(), rx));
                tauri::async_runtime::spawn_blocking(move || {
                    if !tx.is_closed() {
                        let _ = tx.send(platform::window_candidates());
                    }
                });
            }
            let named = live_preload::named_browser(text);
            if self.browser.as_ref().is_some_and(|(name, at, _)| {
                Some(*name) != named || at.elapsed() > Duration::from_secs(4)
            }) {
                self.browser = None;
            }
            if self.browser.is_none()
                && let Some(name) = named
            {
                use std::sync::atomic::AtomicU64;
                static PREFIX: AtomicU64 = AtomicU64::new(1 << 48);
                let (mut tx, rx) = oneshot::channel();
                self.browser = Some((name, Instant::now(), rx));
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(mut job) =
                        live_preload::start(&app, name, "", PREFIX.fetch_add(1, Ordering::Relaxed))
                    else {
                        return;
                    };
                    tokio::select! {
                        _=tx.closed()=>job.abort(),
                        result=&mut job=>if let Ok(Some(catalog))=result {
                            let _=tx.send(catalog);
                        }
                    }
                });
                Trace::session(session).event("speech_catalog_started", json!({"partial":partial}));
            }
        }
        if partial && self.partials == 1 {
            Trace::session(session).event("speech_warmup_started", json!({}));
        }
    }

    /// Read in parallel with speech routing only when the session is idle.
    /// A cancelled capture goes through the driver's normal cancellation
    /// path. Never drop an in-flight pipe read from the shared driver.
    pub(crate) fn capture(&mut self, session: u64, vision: Arc<Vision>, target: WindowTarget) {
        let (tx, rx) = oneshot::channel();
        self.snapshot = Some(rx);
        let stop = self.stop.clone();
        tauri::async_runtime::spawn(async move {
            if stop.load(Ordering::Acquire) || platform::foreground_window() != Some(target) {
                return;
            }
            // The speech pulse can arrive between two captures. Give the
            // worker a chance to deliver its first fresh frame while the
            // router is running. The executor never waits for this read.
            let deadline = Instant::now() + Duration::from_millis(280);
            let (changes, errors, _) = loop {
                if stop.load(Ordering::Acquire) || platform::foreground_window() != Some(target) {
                    return;
                }
                if let Some(epoch) = vision.epoch(target) {
                    break epoch;
                }
                if Instant::now() >= deadline {
                    Trace::session(session)
                        .event("speech_window_skipped", json!({"reason":"no_fresh_frame"}));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            };
            let started = Instant::now();
            let Ok(read) = vision
                .driver
                .observe_target(target, None, None, true, None, &stop)
                .await
            else {
                return;
            };
            let finished = Instant::now();
            if read.target != target || platform::foreground_window() != Some(target) {
                return;
            }
            Trace::session(session).event(
                "speech_window_read",
                json!({"duration_ms":started.elapsed().as_millis()}),
            );
            let _ = tx.send(Snapshot {
                read,
                started,
                finished,
                epoch: (changes, errors),
            });
        });
    }

    pub(super) fn take_view(
        &mut self,
        vision: &Vision,
        target: WindowTarget,
        trace: Trace<'_>,
    ) -> Option<Observation> {
        let sample = self.snapshot.take()?.try_recv().ok()?;
        let ok = sample.read.target == target
            && platform::foreground_window() == Some(target)
            && platform::window_geometry(target).ok() == Some(sample.read.geometry)
            && fresh(
                sample.started,
                sample.finished,
                sample.epoch,
                vision.epoch(target),
            );
        trace.event(
            "speech_window_reuse",
            json!({"accepted":ok,"age_ms":sample.finished.elapsed().as_millis(),
            "read_ms":sample.finished.duration_since(sample.started).as_millis()}),
        );
        ok.then_some(sample.read)
    }

    pub(super) fn partials(&self) -> usize {
        self.partials
    }

    #[cfg(windows)]
    pub(super) fn titles(&mut self, request: &str) -> Option<String> {
        let (at, mut rx) = self.windows.take()?;
        if at.elapsed() > Duration::from_secs(5) {
            return None;
        }
        Some(platform::describe_choices(
            request,
            rx.try_recv().ok()?,
            true,
        ))
    }

    #[cfg(windows)]
    pub(super) fn catalog(
        &mut self,
        request: &str,
        current: &str,
    ) -> Option<live_preload::Catalog> {
        let (_, at, mut rx) = self.browser.take()?;
        if at.elapsed() > Duration::from_secs(6) {
            return None;
        }
        let c = rx.try_recv().ok()?;
        c.still_named(request, current).then_some(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speech_view_requires_an_unchanged_post_capture_frame() {
        let end = Instant::now();
        let start = end - Duration::from_millis(215);
        assert!(fresh(start, end, (4, 0), Some((4, 0, end))));
        for latest in [
            None,
            Some((4, 0, start)),
            Some((5, 0, end)),
            Some((4, 1, end)),
        ] {
            assert!(!fresh(start, end, (4, 0), latest));
        }
        assert!(!fresh(
            end - Duration::from_secs(4),
            end,
            (4, 0),
            Some((4, 0, end))
        ));
    }
    #[test]
    fn abandoned_preparation_cancels_only_its_own_read() {
        let prep = Warmup::default();
        let next = Warmup::default();
        let stop = prep.stop.clone();
        drop(prep);
        assert!(stop.load(Ordering::Acquire));
        assert!(!next.stop.load(Ordering::Acquire));
    }
}
