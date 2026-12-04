//! What the screen shows while Computer Use drives it: a blue glow around the screen
//! edges, and the Fairy eye at the top centre with "Fairy is using your computer". Esc
//! stops the task at once.
//!
//! The overlay is one transparent, always-on-top, click-through window that never takes
//! focus (Computer Use checks that its target app is in front before every input). The
//! eye "teleports": the edge eye (dock) glitches out as the overlay eye glitches in at
//! the top, and the other way round when it ends, so the screen goes back to how it was.
//!
//! Esc is a global hotkey only while a task runs. A registered hotkey swallows the key,
//! so when the task itself has to press Esc in its app, the hotkey is let go for that
//! moment (`EscPause`).

use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const LABEL: &str = "cuoverlay";
/// How long the exit animation runs before the window goes away (CuOverlay.tsx).
const EXIT_MS: u64 = 520;

#[derive(Default, Clone)]
struct Active {
    task_id: String,
    app_name: String,
    stopping: bool,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

fn esc() -> Shortcut {
    "Escape".parse().expect("Escape is a valid shortcut")
}

/// Is this hotkey event our Esc?
pub fn is_esc(s: &Shortcut) -> bool {
    s.id() == esc().id()
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    if let Some(w) = app.get_webview_window(LABEL) {
        return Some(w);
    }
    let w = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html".into()))
        .title("Fairy Computer Use")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .visible(false)
        .build()
        .map_err(|e| crate::log!("cu overlay: window failed: {e}"))
        .ok()?;
    let _ = w.set_ignore_cursor_events(true);
    #[cfg(windows)]
    let _ = w.set_focusable(false);
    #[cfg(target_os = "macos")]
    crate::panel_macos::convert_dock(w.ns_window().unwrap_or(std::ptr::null_mut()));
    crate::uiscale::apply_zoom_to(&w);
    Some(w)
}

/// Cover the monitor that holds physical point `(x, y)` (the cursor when unknown).
fn cover(app: &AppHandle, w: &WebviewWindow, at: Option<(f64, f64)>) {
    let point = at.or_else(|| app.cursor_position().ok().map(|p| (p.x, p.y)));
    let m = point
        .and_then(|(x, y)| app.monitor_from_point(x, y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(m) = m {
        let (p, s) = (m.position(), m.size());
        let _ = w.set_position(tauri::PhysicalPosition::new(p.x, p.y));
        let _ = w.set_size(tauri::PhysicalSize::new(s.width, s.height));
    }
}

fn show_passive(app: &AppHandle, w: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let addr = crate::ns_window_addr(w);
        crate::on_main(app, move || crate::panel_macos::show_passive(addr as *mut std::ffi::c_void));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        let _ = w.show();
    }
}

fn emit(app: &AppHandle, phase: &str) {
    let a = ACTIVE.lock().unwrap().clone().unwrap_or_default();
    let payload = json!({"phase": phase, "app": a.app_name, "stopping": a.stopping});
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.emit("cu:overlay", payload);
    }
}

/// The overlay asks what to show when it mounts (it may mount after `start`).
#[tauri::command]
pub fn cu_overlay_state() -> serde_json::Value {
    match ACTIVE.lock().unwrap().clone() {
        Some(a) => json!({"phase": "show", "app": a.app_name, "stopping": a.stopping}),
        None => json!({"phase": "idle"}),
    }
}

/// A Computer Use task starts driving the screen.
pub fn start(app: &AppHandle, task_id: &str, app_name: &str) {
    *ACTIVE.lock().unwrap() = Some(Active { task_id: task_id.into(), app_name: app_name.into(), ..Default::default() });
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        // The edge eye leaves first (glitch out) …
        if let Some(dock) = h.get_webview_window("dock") {
            let _ = dock.emit("dock:cu", json!({"on": true}));
        }
        let Some(w) = window(&h) else { return };
        cover(&h, &w, None);
        show_passive(&h, &w);
        // … and reappears at the top of the screen.
        emit(&h, "show");
    });
    register_esc(app);
}

/// Keep the overlay on the monitor of the window being driven (`center`: physical px).
pub fn follow(app: &AppHandle, center: (f64, f64)) {
    if ACTIVE.lock().unwrap().is_none() {
        return;
    }
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = h.get_webview_window(LABEL) {
            cover(&h, &w, Some(center));
        }
    });
}

/// The task ended (done, failed or stopped): play the exit and put the edge eye back.
pub fn end(app: &AppHandle) {
    if ACTIVE.lock().unwrap().take().is_none() {
        return;
    }
    unregister_esc(app);
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.emit("cu:overlay", json!({"phase": "hide"}));
    }
    let h = app.clone();
    std::thread::spawn(move || {
        // The overlay eye glitches out, then the edge eye glitches back in.
        std::thread::sleep(Duration::from_millis(EXIT_MS / 2));
        if let Some(dock) = h.get_webview_window("dock") {
            let _ = dock.emit("dock:cu", json!({"on": false}));
        }
        std::thread::sleep(Duration::from_millis(EXIT_MS / 2));
        if ACTIVE.lock().unwrap().is_some() {
            return; // a new task started meanwhile
        }
        if let Some(w) = h.get_webview_window(LABEL) {
            crate::hide_window(&h, &w);
        }
    });
}

/// Esc pressed while a task runs: stop it.
pub fn on_esc(app: &AppHandle) {
    let task = {
        let mut g = ACTIVE.lock().unwrap();
        let Some(a) = g.as_mut() else { return };
        if a.stopping {
            return;
        }
        a.stopping = true;
        a.task_id.clone()
    };
    crate::log!("cu overlay: Esc, stopping {task}");
    emit(app, "step");
    crate::stop_task_now(app, &task);
}

fn register_esc(app: &AppHandle) {
    match app.global_shortcut().register(esc()) {
        Ok(()) => crate::log!("cu overlay: Esc registered"),
        Err(e) => crate::log!("cu overlay: Esc registration failed: {e}"),
    }
}

fn unregister_esc(app: &AppHandle) {
    let _ = app.global_shortcut().unregister(esc());
}

/// Let go of the Esc hotkey while the task presses Esc itself (a registered hotkey would
/// swallow it); taken back when dropped.
pub struct EscPause(Option<AppHandle>);

impl EscPause {
    pub fn new(app: &AppHandle) -> Self {
        if ACTIVE.lock().unwrap().is_some() {
            unregister_esc(app);
            Self(Some(app.clone()))
        } else {
            Self(None)
        }
    }
}

impl Drop for EscPause {
    fn drop(&mut self) {
        if let Some(app) = self.0.take() {
            if ACTIVE.lock().unwrap().is_some() {
                register_esc(&app);
            }
        }
    }
}
