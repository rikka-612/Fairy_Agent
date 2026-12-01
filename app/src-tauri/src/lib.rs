#[macro_use]
mod log;
mod config;
mod context;
mod llm;
#[cfg(target_os = "macos")]
mod panel_macos;
mod session;

use config::Config;
use context::{PrevFocus, Snapshot};
use llm::{Llm, StreamEvent};
use serde::Serialize;
use session::{Conversation, Turn};
use std::sync::Mutex;
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WebviewWindow, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct App {
    cfg: Config,
    llm: Llm,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    snapshot: Snapshot,
    prev_focus: PrevFocus,
    current: Option<Conversation>,
    /// The conversation set aside when a new one started; ↑ brings it back.
    previous: Option<Conversation>,
    continued: bool,
    pinned: bool,
    /// When the panel was last shown; a focus loss right after showing is ignored.
    shown_at: Option<std::time::Instant>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PanelState {
    snapshot: Snapshot,
    continued: bool,
    can_resume: bool,
    turns: Vec<Turn>,
    pinned: bool,
    model: String,
    deep_model: String,
    has_api_key: bool,
}

impl App {
    fn panel_state(&self) -> PanelState {
        let g = self.inner.lock().unwrap();
        PanelState {
            snapshot: g.snapshot.clone(),
            continued: g.continued,
            can_resume: g.previous.as_ref().is_some_and(|c| !c.turns.is_empty()),
            turns: g.current.as_ref().map(|c| c.turns.clone()).unwrap_or_default(),
            pinned: g.pinned,
            model: self.cfg.model.clone(),
            deep_model: self.cfg.deep_model.clone(),
            has_api_key: !self.cfg.api_key.trim().is_empty(),
        }
    }
}

fn panel(app: &AppHandle) -> WebviewWindow {
    app.get_webview_window("main").expect("main window")
}

/// Hotkey: capture context first (before our window takes focus), then show the panel.
fn on_hotkey(app: &AppHandle) {
    let win = panel(app);
    if win.is_visible().unwrap_or(false) {
        hide(app, true);
        return;
    }
    let state = app.state::<App>();
    let (snap, prev) = context::capture();
    log!("captured: app={:?} title={:?} selection={} chars note={:?}",
        snap.app, snap.window_title, snap.selected_text.chars().count(), snap.note);
    {
        let mut g = state.inner.lock().unwrap();
        let window = Duration::from_secs(state.cfg.resume_minutes * 60);
        let continues = g.current.as_ref().is_some_and(|c| c.continues(&snap, window));
        if !continues {
            if let Some(cur) = g.current.take().filter(|c| !c.turns.is_empty()) {
                g.previous = Some(cur);
            }
        }
        g.continued = continues;
        g.snapshot = snap;
        g.prev_focus = prev;
        g.shown_at = Some(std::time::Instant::now());
    }
    state.llm.prewarm(&state.cfg);
    place_near_cursor(app, &win);
    show_window(app, &win);
    log!("panel shown: pos={:?} size={:?}", win.outer_position(), win.outer_size());
    let _ = app.emit("panel:open", ());
}

/// Run on the AppKit main thread (immediately if we are already on it).
#[cfg(target_os = "macos")]
fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    if objc2::MainThreadMarker::new().is_some() {
        f();
    } else {
        let _ = app.run_on_main_thread(f);
    }
}

#[cfg(target_os = "macos")]
fn ns_window_addr(win: &WebviewWindow) -> usize {
    win.ns_window().map(|p| p as usize).unwrap_or(0)
}

/// macOS: order the non-activating panel front as key window. Elsewhere: show and focus.
fn show_window(app: &AppHandle, win: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        on_main(app, move || panel_macos::show(addr as *mut std::ffi::c_void));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn hide_window(app: &AppHandle, win: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        on_main(app, move || panel_macos::hide(addr as *mut std::ffi::c_void));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        let _ = win.hide();
    }
}

/// Horizontally centered on the cursor's monitor, in its upper third.
fn place_near_cursor(app: &AppHandle, win: &WebviewWindow) {
    let Ok(cursor) = app.cursor_position() else { return };
    let Ok(Some(m)) = app.monitor_from_point(cursor.x, cursor.y) else { return };
    let Ok(size) = win.outer_size() else { return };
    let (mp, ms) = (m.position(), m.size());
    let x = mp.x + (ms.width as i32 - size.width as i32) / 2;
    let y = mp.y + (ms.height as f64 * 0.18) as i32;
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

fn hide(app: &AppHandle, restore: bool) {
    let state = app.state::<App>();
    state.llm.cancel();
    hide_window(app, &panel(app));
    // On macOS the panel never activates our app, so the user's app kept focus all along.
    if restore && !cfg!(target_os = "macos") {
        let prev = state.inner.lock().unwrap().prev_focus;
        context::restore_focus(prev);
    }
}

#[tauri::command]
fn frontend_log(msg: String) {
    log!("[frontend] {msg}");
}

#[tauri::command]
fn panel_state(state: State<App>) -> PanelState {
    state.panel_state()
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    hide(&app, true);
}

#[tauri::command]
fn set_pinned(state: State<App>, pinned: bool) {
    state.inner.lock().unwrap().pinned = pinned;
}

#[tauri::command]
fn resume_previous(state: State<App>) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        if let Some(prev) = g.previous.take() {
            g.previous = g.current.take().filter(|c| !c.turns.is_empty());
            g.current = Some(prev);
            g.continued = true;
        }
    }
    state.panel_state()
}

#[tauri::command]
fn new_conversation(state: State<App>) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        if let Some(cur) = g.current.take().filter(|c| !c.turns.is_empty()) {
            g.previous = Some(cur);
        }
        g.continued = false;
    }
    state.panel_state()
}

#[tauri::command]
fn stop(state: State<App>) {
    state.llm.cancel();
}

#[tauri::command]
async fn ask(
    state: State<'_, App>,
    question: String,
    deep: bool,
    include_context: bool,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let (model, effort) = if deep {
        (state.cfg.deep_model.clone(), state.cfg.deep_effort.clone())
    } else {
        (state.cfg.model.clone(), state.cfg.effort.clone())
    };
    let (messages, context) = {
        let mut g = state.inner.lock().unwrap();
        let snap = g.snapshot.clone();
        let conv = g.current.get_or_insert_with(|| Conversation::new(snap.app_key()));
        let context = conv.context_for_next(&snap, include_context);
        (conv.messages_with(&question, context.as_ref()), context)
    };
    log!("ask: model={model} deep={deep} context_attached={} question_chars={}", context.is_some(), question.chars().count());
    let started = std::time::Instant::now();
    let answer = state.llm.stream(&state.cfg, &model, &effort, messages, &on_event).await;
    log!("ask done in {:?}: answer_chars={:?}", started.elapsed(), answer.as_ref().map(|a| a.chars().count()));
    if let Some(answer) = answer.filter(|a| !a.is_empty()) {
        let mut g = state.inner.lock().unwrap();
        let snap_key = g.snapshot.app_key().to_string();
        let conv = g.current.get_or_insert_with(|| Conversation::new(&snap_key));
        conv.push(Turn { question, answer, model, context });
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            log::init(app.path().app_log_dir()?);
            log!("starting, pid {}", std::process::id());
            let cfg = Config::load(&app.path().app_config_dir()?);
            log!("config: {}", Config::path(&app.path().app_config_dir()?).display());
            let hotkey: Shortcut = cfg.hotkey.parse().map_err(|e| format!("bad hotkey {:?}: {e}", cfg.hotkey))?;
            app.manage(App { llm: Llm::new(&cfg), cfg, inner: Mutex::new(Inner::default()) });
            context::ensure_permissions();

            app.handle().plugin(
                tauri_plugin_global_shortcut::Builder::new()
                    .with_handler(|app, shortcut, event| {
                        if event.state() == ShortcutState::Pressed {
                            log!("hotkey pressed: {shortcut}");
                            on_hotkey(app);
                        }
                    })
                    .build(),
            )?;
            match app.global_shortcut().register(hotkey) {
                Ok(()) => log!("hotkey registered: {hotkey}"),
                Err(e) => log!("hotkey {hotkey} registration FAILED: {e}"),
            }

            // Clicking elsewhere hides the panel unless pinned (focus already moved, so no restore).
            let handle = app.handle().clone();
            let win = panel(app.handle());
            #[cfg(target_os = "macos")]
            panel_macos::convert(win.ns_window().unwrap_or(std::ptr::null_mut()));
            win.on_window_event(move |e| {
                if let WindowEvent::Focused(focused) = e {
                    let (pinned, since_show) = {
                        let st = handle.state::<App>();
                        let g = st.inner.lock().unwrap();
                        (g.pinned, g.shown_at.map(|t| t.elapsed()))
                    };
                    log!("panel focused={focused} since_show={since_show:?}");
                    let just_shown = since_show.is_some_and(|d| d < Duration::from_millis(600));
                    if !*focused && !pinned && !just_shown {
                        hide(&handle, false);
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            panel_state,
            frontend_log,
            hide_panel,
            set_pinned,
            resume_previous,
            new_conversation,
            stop,
            ask
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
