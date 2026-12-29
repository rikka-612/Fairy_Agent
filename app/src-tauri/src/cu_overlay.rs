//! Computer Use status lives in the Dock. The click-through screen overlay and
//! emergency shortcut are only active while a foreground action owns them.

use serde_json::json;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const LABEL: &str = "cuoverlay";
#[derive(Default, Clone)]
struct Active {
    task_id: String,
    app_name: String,
    stopping: bool,
    full_overlay: bool,
    foreground: bool,
    esc_registered: bool,
    /// Showing "Fairy is learning" while the user demonstrates a workflow.
    learning: bool,
    /// The task stopped to ask the user this (`ask_user`), waiting for the answer.
    asking: Option<String>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

pub(crate) fn task_active() -> bool {
    ACTIVE.lock().unwrap().is_some()
}

pub(crate) fn sending_input() -> bool {
    ACTIVE.lock().unwrap().as_ref().is_some_and(|a| a.foreground)
}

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

/// Must be called on the main thread (all callers run inside `app.run_on_main_thread`).
fn show_passive(w: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let addr = crate::ns_window_addr(w);
        crate::panel_macos::show_passive(addr as *mut std::ffi::c_void);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = w.show();
    }
}

#[tauri::command]
pub fn cu_overlay_state() -> serde_json::Value {
    match ACTIVE.lock().unwrap().as_ref() {
        Some(a) => json!({
            "taskId": a.task_id, "app": a.app_name, "stopping": a.stopping,
            "fullOverlay": a.full_overlay, "foreground": a.foreground,
            "visible": a.full_overlay || a.foreground, "esc": a.esc_registered, "learning": a.learning,
            "asking": a.asking,
        }),
        None => json!({ "fullOverlay": false, "foreground": false, "visible": false, "esc": false }),
    }
}

/// Resolve the state on the main thread so a queued show from a short lease
/// cannot reveal the overlay after the lease has already ended.
fn publish(app: &AppHandle, center: Option<(f64, f64)>, prewarm: bool) -> std::sync::mpsc::Receiver<bool> {
    let (ready, done) = std::sync::mpsc::channel();
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = cu_overlay_state();
        let visible = state["visible"].as_bool() == Some(true);
        #[cfg(any(windows, target_os = "macos"))]
        {
            // Apply click-through before acknowledging the foreground lease.
            let sending = state["foreground"] == true;
            if let Some(bar) = handle.get_webview_window("live-bar") {
                let _ = bar.set_ignore_cursor_events(sending);
            }
            if let Some(dock) = handle.get_webview_window("dock") {
                let _ = dock.set_ignore_cursor_events(sending || !crate::presence::dock_hit(&handle, &dock));
            }
        }
        // Live supplies its own persistent on-screen stop control. Keep the
        // normal foreground lease and Escape registration for real inputs.
        if visible && state["taskId"].as_str().is_some_and(|k|k.starts_with("live:"))
            && handle.get_webview_window("live-bar").is_some_and(|w|w.is_visible().unwrap_or(false)) {
            let _=ready.send(true);
            return;
        }
        let overlay = if visible || prewarm {
            window(&handle)
        } else {
            handle.get_webview_window(LABEL)
        };
        let mut shown = false;
        if let Some(w) = overlay {
            let _ = w.emit("cu:overlay", &state);
            if visible {
                if center.is_some() || !w.is_visible().unwrap_or(false) {
                    cover(&handle, &w, center);
                    show_passive(&w);
                }
                shown = w.is_visible().unwrap_or(false);
            } else if w.is_visible().unwrap_or(false) {
                crate::hide_window(&handle, &w);
            }
        }
        if let Some(dock) = handle.get_webview_window("dock") {
            let _ = dock.emit("cu:overlay", &state);
        }
        if let Some(main) = handle.get_webview_window("main") {
            let _ = main.emit("cu:overlay", &state);
        }
        let _ = ready.send(shown);
    });
    done
}

/// The running task is waiting for the user's answer to `question` (None: not any more).
pub fn set_asking(app: &AppHandle, question: Option<&str>) {
    if let Some(a) = ACTIVE.lock().unwrap().as_mut() {
        a.asking = question.map(str::to_string);
    } else {
        return;
    }
    let _ = publish(app, None, false);
}

pub fn start(app: &AppHandle, task_id: &str, app_name: &str, full_overlay: bool) {
    let esc_registered = full_overlay && register_esc(app);
    *ACTIVE.lock().unwrap() = Some(Active {
        task_id: task_id.into(),
        app_name: app_name.into(),
        full_overlay,
        esc_registered,
        ..Default::default()
    });
    let _ = publish(app, None, full_overlay);
    // Serialize the dock with overlay creation. Neither the executor nor its
    // desktop lease should wait for a synchronous round trip to the UI thread.
    let handle = app.clone();
    if let Err(e) = app.run_on_main_thread(move || crate::presence::refresh(&handle)) {
        crate::log!("cu overlay: cannot queue presence refresh: {e}");
    }
}

/// The screen glow while the user demonstrates a workflow. It takes no Esc (the
/// demonstration may need it) and gives way to a Computer Use task.
pub fn start_learning(app: &AppHandle) {
    {
        let mut active = ACTIVE.lock().unwrap();
        if active.is_some() {
            return;
        }
        *active = Some(Active { full_overlay: true, learning: true, ..Default::default() });
    }
    let _ = publish(app, None, true);
}

pub fn end_learning(app: &AppHandle) {
    {
        let mut active = ACTIVE.lock().unwrap();
        if !active.as_ref().is_some_and(|a| a.learning) {
            return;
        }
        *active = None;
    }
    let _ = publish(app, None, false);
}

pub fn end(app: &AppHandle) {
    if ACTIVE.lock().unwrap().take().is_some_and(|a| a.esc_registered) {
        unregister_esc(app);
    }
    let _ = publish(app, None, false);
}

pub fn on_esc(app: &AppHandle) -> bool {
    let task = {
        let mut active = ACTIVE.lock().unwrap();
        let Some(a) = active.as_mut().filter(|a| (a.full_overlay || a.foreground) && a.esc_registered) else { return false };
        if a.task_id.starts_with("live:") && crate::live::shell::escape(app) {
            return true;
        }
        if a.stopping {
            return true;
        }
        a.stopping = true;
        a.task_id.clone()
    };
    crate::stop_task_now(app, &task);
    let _ = publish(app, None, false);
    true
}

fn register_esc(app: &AppHandle) -> bool {
    match app.global_shortcut().register(esc()) {
        Ok(()) => true,
        Err(e) => {
            crate::log!("cu overlay: Esc registration failed: {e}");
            false
        }
    }
}

fn unregister_esc(app: &AppHandle) {
    if let Err(e) = app.global_shortcut().unregister(esc()) {
        crate::log!("cu overlay: Esc unregister failed: {e}");
    }
}

pub(crate) struct ForegroundOverlay<'a> {
    app: &'a AppHandle,
    paused_full_esc: bool,
}

impl<'a> ForegroundOverlay<'a> {
    pub(crate) fn enter(app: &'a AppHandle, center: Option<(f64, f64)>, sends_escape: bool) -> Result<Self, String> {
        let (full_overlay, had_esc) = {
            let mut active = ACTIVE.lock().unwrap();
            let state = active.as_mut().ok_or("Computer Use 任务已结束")?;
            state.foreground = true;
            (state.full_overlay, state.esc_registered)
        };
        let mut paused_full_esc = false;
        if sends_escape {
            if had_esc {
                unregister_esc(app);
                if let Some(a) = ACTIVE.lock().unwrap().as_mut() {
                    a.esc_registered = false;
                }
                paused_full_esc = true;
            } else if app.global_shortcut().is_registered(esc()) {
                if let Some(a) = ACTIVE.lock().unwrap().as_mut() {
                    a.foreground = false;
                }
                return Err("Escape 已被 Fairy 的其他快捷键占用，无法发送到目标窗口".into());
            }
        } else if !had_esc && register_esc(app) {
            if let Some(a) = ACTIVE.lock().unwrap().as_mut() {
                a.esc_registered = true;
            }
        }
        let lease = Self { app, paused_full_esc };
        let ready = publish(app, center, full_overlay);
        if ready.recv_timeout(std::time::Duration::from_millis(750)) != Ok(true) {
            return Err("无法显示前台操作提示，已取消这一步".into());
        }
        Ok(lease)
    }
}

impl Drop for ForegroundOverlay<'_> {
    fn drop(&mut self) {
        let (unregister, restore_esc) = {
            let mut active = ACTIVE.lock().unwrap();
            match active.as_mut() {
                Some(a) => {
                    a.foreground = false;
                    if a.full_overlay {
                        (false, self.paused_full_esc && !a.esc_registered)
                    } else {
                        (std::mem::take(&mut a.esc_registered), false)
                    }
                }
                None => (false, false),
            }
        };
        if unregister {
            unregister_esc(self.app);
        } else if restore_esc && register_esc(self.app) {
            if let Some(a) = ACTIVE.lock().unwrap().as_mut() {
                a.esc_registered = true;
            }
        }
        let _ = publish(self.app, None, false);
    }
}
