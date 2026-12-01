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
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewWindow, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct App {
    cfg: Config,
    llm: Llm,
    inner: Mutex<Inner>,
    /// Where the panel's top-right anchor is persisted between runs.
    anchor_file: std::path::PathBuf,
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
    mode: PanelMode,
    /// When the panel was last shown; a focus loss right after showing is ignored.
    shown_at: Option<std::time::Instant>,
    /// Top-right corner of the panel in physical pixels (right edge x, top y).
    /// The panel grows/shrinks around it and the user can drag it anywhere.
    anchor: Option<(i32, i32)>,
    /// Bumped on every show, so a delayed hide never hides a newer panel.
    show_gen: u64,
    /// Set while the exit animation plays; `Some(restore_focus)`.
    hide_pending: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PanelState {
    /// "compact" (eye + input) or "card" (conversation).
    mode: &'static str,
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
            mode: g.mode.name(),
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

/// The panel has two sizes: a small launcher (Fairy eye + input) and the conversation card.
#[derive(Clone, Copy, Default, PartialEq)]
enum PanelMode {
    #[default]
    Compact,
    Card,
}

impl PanelMode {
    fn name(self) -> &'static str {
        match self {
            PanelMode::Compact => "compact",
            PanelMode::Card => "card",
        }
    }
    /// Logical window size.
    fn size(self) -> (f64, f64) {
        match self {
            PanelMode::Compact => (460.0, 196.0),
            PanelMode::Card => (560.0, 520.0),
        }
    }
}

/// Resize while keeping the top-left corner fixed, so the eye's position in the
/// small window lines up with the card's coordinates during the fly-in animation.
/// macOS anchors the panel at its top-right corner (it grows down-left, toward
/// where the eye flies). Windows anchors top-left: the resize is one atomic
/// SetWindowPos and the content never has to move with it.
const ANCHOR_RIGHT: bool = cfg!(target_os = "macos");

/// The anchor point for a window at `(x, y)` that is `w` physical pixels wide.
fn anchor_of(x: i32, y: i32, w: i32) -> (i32, i32) {
    if ANCHOR_RIGHT { (x + w, y) } else { (x, y) }
}

fn apply_mode(win: &WebviewWindow, mode: PanelMode) {
    let anchor = match (win.outer_position(), win.outer_size()) {
        (Ok(p), Ok(s)) => anchor_of(p.x, p.y, s.width as i32),
        _ => return,
    };
    place_anchored(win, mode, anchor);
}

/// Size the window for `mode` and put its top-right corner at `anchor`,
/// pulled back inside the monitor if the bigger card would spill over an edge.
fn place_anchored(win: &WebviewWindow, mode: PanelMode, (ax, top): (i32, i32)) {
    let (w, h) = mode.size();
    // A point just inside the window on the anchored side, to find its monitor.
    let right = if ANCHOR_RIGHT { ax } else { ax + 1 };
    let monitor = win
        .available_monitors()
        .ok()
        .and_then(|ms| {
            ms.into_iter().find(|m| {
                let (p, s) = (m.position(), m.size());
                right - 1 >= p.x && right - 1 < p.x + s.width as i32 && top >= p.y && top < p.y + s.height as i32
            })
        })
        .or_else(|| win.primary_monitor().ok().flatten());
    let scale = monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
    let (pw, ph) = ((w * scale) as i32, (h * scale) as i32);
    let (mut x, mut y) = (if ANCHOR_RIGHT { ax - pw } else { ax }, top);
    if let Some(m) = monitor {
        let (p, s) = (m.position(), m.size());
        x = x.clamp(p.x, (p.x + s.width as i32 - pw).max(p.x));
        y = y.clamp(p.y, (p.y + s.height as i32 - ph).max(p.y));
    }
    set_frame(win, x, y, pw, ph, (w, h));
}

/// Move + resize. Windows does both in one SetWindowPos (no intermediate frame);
/// macOS keeps Tauri's calls (the NSPanel's top-right content stays put).
fn set_frame(win: &WebviewWindow, x: i32, y: i32, pw: i32, ph: i32, logical: (f64, f64)) {
    #[cfg(windows)]
    if let Ok(h) = win.hwnd() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let ok = unsafe { SetWindowPos(HWND(h.0 as *mut _), None, x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE) };
        if ok.is_ok() {
            return;
        }
    }
    let _ = (pw, ph);
    let _ = win.set_size(LogicalSize::new(logical.0, logical.1));
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

/// Default spot: top-right of the monitor under the cursor, below the menu bar.
fn default_anchor(app: &AppHandle) -> Option<(i32, i32)> {
    let cursor = app.cursor_position().ok()?;
    let m = app.monitor_from_point(cursor.x, cursor.y).ok()??;
    let (p, s, k) = (m.position(), m.size(), m.scale_factor());
    let right = p.x + s.width as i32 - (20.0 * k) as i32;
    let top = p.y + (44.0 * k) as i32;
    if ANCHOR_RIGHT {
        Some((right, top))
    } else {
        // Left anchor: leave room for the full card so expanding never hits the edge.
        Some((right - (PanelMode::Card.size().0 * k) as i32, top))
    }
}

fn load_anchor(path: &std::path::Path) -> Option<(i32, i32)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some((v["right"].as_i64()? as i32, v["top"].as_i64()? as i32))
}

fn save_anchor(path: &std::path::Path, (right, top): (i32, i32)) {
    let _ = std::fs::write(path, serde_json::json!({ "right": right, "top": top }).to_string());
}

fn panel(app: &AppHandle) -> WebviewWindow {
    app.get_webview_window("main").expect("main window")
}

/// Hotkey: capture context first (before our window takes focus), then show the panel.
fn on_hotkey(app: &AppHandle) {
    let win = panel(app);
    let state = app.state::<App>();
    let hiding = state.inner.lock().unwrap().hide_pending.is_some();
    if win.is_visible().unwrap_or(false) && !hiding {
        hide(app, true);
        return;
    }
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
        g.mode = if continues { PanelMode::Card } else { PanelMode::Compact };
        g.show_gen += 1;
        g.hide_pending = None;
        if g.anchor.is_none() {
            g.anchor = default_anchor(app);
        }
        if let Some(anchor) = g.anchor {
            place_anchored(&win, g.mode, anchor);
        }
        g.snapshot = snap;
        g.prev_focus = prev;
        g.shown_at = Some(std::time::Instant::now());
    }
    state.llm.prewarm(&state.cfg);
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

/// Start hiding: the frontend plays its exit animation (which also leaves a blank
/// frame behind, so the next show never flashes stale content) and then calls
/// `finish_hide`. A timer finishes the hide anyway if the frontend doesn't answer.
fn hide(app: &AppHandle, restore: bool) {
    let state = app.state::<App>();
    state.llm.cancel();
    let generation = {
        let mut g = state.inner.lock().unwrap();
        if g.hide_pending.is_some() {
            return;
        }
        g.hide_pending = Some(restore);
        g.show_gen
    };
    let _ = app.emit("panel:hide", ());
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        finish_hide_gen(&app, generation);
    });
}

fn finish_hide_gen(app: &AppHandle, generation: u64) {
    let state = app.state::<App>();
    let (restore, prev, anchor) = {
        let mut g = state.inner.lock().unwrap();
        if g.show_gen != generation {
            return; // shown again in the meantime
        }
        let Some(restore) = g.hide_pending.take() else { return };
        (restore, g.prev_focus, g.anchor)
    };
    hide_window(app, &panel(app));
    if let Some(a) = anchor {
        save_anchor(&state.anchor_file, a);
    }
    // On macOS the panel never activates our app, so the user's app kept focus all along.
    if restore && !cfg!(target_os = "macos") {
        context::restore_focus(prev);
    }
}

/// A rounded rect (window points, top-left origin) that should get native blur.
#[derive(serde::Deserialize)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // corner radius only matters for macOS blur views
struct BlurRegion {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    r: f64,
}

/// macOS: put native vibrancy under these regions (the web surfaces above are
/// translucent). No-op elsewhere.
#[tauri::command]
fn set_vibrancy(app: AppHandle, regions: Vec<BlurRegion>, fade_ms: f64) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(&panel(&app));
        let regions: Vec<panel_macos::Region> = regions
            .iter()
            .map(|r| panel_macos::Region { x: r.x, y: r.y, w: r.w, h: r.h, r: r.r })
            .collect();
        on_main(&app, move || panel_macos::set_regions(addr as *mut std::ffi::c_void, &regions, fade_ms));
    }
    // Windows: the whole window is permanently Acrylic (set up once in `run`);
    // toggling it per mode left a solid backdrop behind and flickered.
    #[cfg(not(target_os = "macos"))]
    let _ = (app, regions, fade_ms);
}

/// Windows 11: ask DWM for the system's rounded (8px) corners on our borderless window.
#[cfg(windows)]
fn round_corners(win: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    if let Ok(h) = win.hwnd() {
        let pref = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                HWND(h.0 as *mut _),
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&pref) as u32,
            );
        }
    }
}

#[tauri::command]
fn finish_hide(app: AppHandle, state: State<App>) {
    let generation = state.inner.lock().unwrap().show_gen;
    finish_hide_gen(&app, generation);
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
fn set_panel_mode(app: AppHandle, state: State<App>, mode: String) {
    let mode = if mode == "card" { PanelMode::Card } else { PanelMode::Compact };
    state.inner.lock().unwrap().mode = mode;
    apply_mode(&panel(&app), mode);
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
            let anchor_file = app.path().app_config_dir()?.join("panel.json");
            let anchor = load_anchor(&anchor_file);
            app.manage(App {
                llm: Llm::new(&cfg),
                cfg,
                inner: Mutex::new(Inner { anchor, ..Default::default() }),
                anchor_file,
            });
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
            #[cfg(windows)]
            {
                // The whole window is one Acrylic panel with system corners and shadow,
                // configured once and never toggled.
                use tauri::window::{Effect, EffectsBuilder};
                round_corners(&win);
                let _ = win.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build());
                let _ = win.set_shadow(true);
            }
            let win2 = win.clone();
            win.on_window_event(move |e| {
                if let WindowEvent::Moved(p) = e {
                    // User drags (and our own placements) define the new anchor.
                    if win2.is_visible().unwrap_or(false) {
                        if let Ok(size) = win2.outer_size() {
                            let st = handle.state::<App>();
                            st.inner.lock().unwrap().anchor = Some(anchor_of(p.x, p.y, size.width as i32));
                        }
                    }
                }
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
            set_panel_mode,
            finish_hide,
            set_vibrancy,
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
