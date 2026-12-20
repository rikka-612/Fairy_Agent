//! Per-utterance speculative reads. No ASR text is kept here or sent to a
//! planner. A queued final owns its own results through addressee routing.
#[cfg(windows)]
use super::live_preload;
#[cfg(windows)]
use super::platform;
use crate::live::trace::Trace;
use serde_json::json;
#[cfg(windows)]
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tauri::AppHandle;
#[cfg(windows)]
use tokio::sync::oneshot;

#[derive(Default)]
pub(crate) struct Warmup {
    partials: usize,
    #[cfg(windows)]
    windows: Option<(Instant, oneshot::Receiver<Vec<(String, String)>>)>,
    #[cfg(windows)]
    browser: Option<(
        &'static str,
        Instant,
        oneshot::Receiver<live_preload::Catalog>,
    )>,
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
