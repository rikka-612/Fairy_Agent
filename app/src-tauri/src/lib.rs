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
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent};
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
    /// Top-left corner of the launcher (the small panel) in physical pixels. The user
    /// drags it anywhere; the card unfolds from it to the right, or to the left when
    /// there is no room on the right (see `place`).
    anchor: Option<(i32, i32)>,
    /// Logical x offset of the launcher inside the window: 0 when the card grows to
    /// the right, `SPARE_W` when the window already reaches left for it.
    dx: f64,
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
    /// Launcher offset inside the window (logical px), see `Inner::dx`.
    dx: f64,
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
            dx: g.dx,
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

/// How much wider the card is than the launcher (logical px).
const SPARE_W: f64 = 100.0;

/// Size and place the window for `mode` around the launcher at `anchor`; returns
/// the launcher's x offset inside the window.
///
/// The window origin must never move while switching modes: the webview repaints
/// a frame after the window frame changes, so for one frame the old content would
/// be drawn shifted (a visible flash). So the growth direction is decided here,
/// from the room on the monitor: with room on the right the card grows right and
/// down from the launcher; without it the window is card-wide from the start, the
/// launcher sits at its right edge, and expanding only grows downward.
fn place(win: &WebviewWindow, mode: PanelMode, (ax, ay): (i32, i32)) -> f64 {
    let monitor = win
        .available_monitors()
        .ok()
        .and_then(|ms| {
            ms.into_iter().find(|m| {
                let (p, s) = (m.position(), m.size());
                ax >= p.x && ax < p.x + s.width as i32 && ay >= p.y && ay < p.y + s.height as i32
            })
        })
        .or_else(|| win.primary_monitor().ok().flatten());
    let k = monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
    let px = |v: f64| (v * k).round() as i32;
    let (lw, _) = PanelMode::Compact.size();
    let (cw, ch) = PanelMode::Card.size();
    let (mut ax, mut ay) = (ax, ay);
    let mut dx = 0.0;
    if let Some(m) = &monitor {
        let (p, s) = (m.position(), m.size());
        let (right, bottom) = (p.x + s.width as i32, p.y + s.height as i32);
        // Launcher fully on screen; room below for the card (it never grows upward).
        ax = ax.clamp(p.x, (right - px(lw)).max(p.x));
        ay = ay.clamp(p.y, (bottom - px(ch)).max(p.y));
        if ax + px(cw) > right && ax - px(SPARE_W) >= p.x {
            dx = SPARE_W;
        }
    }
    let (w, h) = match mode {
        PanelMode::Compact => (lw + dx, PanelMode::Compact.size().1),
        PanelMode::Card => (cw, ch),
    };
    set_frame(win, ax - px(dx), ay, px(w), px(h), (w, h));
    dx
}

/// Move + resize atomically (no intermediate frame): one SetWindowPos on Windows,
/// one NSWindow setFrame: on macOS, waited for so callers see the new frame.
fn set_frame(win: &WebviewWindow, x: i32, y: i32, pw: i32, ph: i32, logical: (f64, f64)) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        let run = move || panel_macos::set_frame(addr as *mut std::ffi::c_void, x, y, logical.0, logical.1);
        if objc2::MainThreadMarker::new().is_some() {
            run();
        } else {
            let (tx, rx) = std::sync::mpsc::channel();
            if win.run_on_main_thread(move || { run(); let _ = tx.send(()); }).is_ok() {
                let _ = rx.recv_timeout(Duration::from_millis(500));
            }
        }
        let _ = (pw, ph);
    }
    #[cfg(windows)]
    if let Ok(h) = win.hwnd() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let ok = unsafe { SetWindowPos(HWND(h.0 as *mut _), None, x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE) };
        if ok.is_ok() {
            return;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pw, ph);
        let _ = win.set_size(tauri::LogicalSize::new(logical.0, logical.1));
        let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// Distance (points) between the card's right edge and the screen's right edge
/// at the default panel spot.
const DEFAULT_RIGHT_MARGIN: f64 = 140.0;

/// Default spot (until the user drags the panel somewhere): upper right of the
/// monitor under the cursor, a bit in from the edge, below the menu bar. Returns
/// the top-left corner, leaving room for the full card.
fn default_anchor(app: &AppHandle) -> Option<(i32, i32)> {
    let cursor = app.cursor_position().ok()?;
    let m = app.monitor_from_point(cursor.x, cursor.y).ok()??;
    let (p, s, k) = (m.position(), m.size(), m.scale_factor());
    let right = p.x + s.width as i32 - (DEFAULT_RIGHT_MARGIN * k) as i32;
    let top = p.y + (44.0 * k) as i32;
    Some((right - (PanelMode::Card.size().0 * k) as i32, top))
}

/// Saved top-left corner. ("right" was a top-right corner on macOS in older
/// versions and is ignored there; on Windows it already held the left edge.)
fn load_anchor(path: &std::path::Path) -> Option<(i32, i32)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let left = v["left"].as_i64().or_else(|| if cfg!(windows) { v["right"].as_i64() } else { None })?;
    Some((left as i32, v["top"].as_i64()? as i32))
}

fn save_anchor(path: &std::path::Path, (left, top): (i32, i32)) {
    let _ = std::fs::write(path, serde_json::json!({ "left": left, "top": top }).to_string());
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
            g.dx = place(&win, g.mode, anchor);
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
    // Windows: Acrylic can only cover a whole window (a grey box around the floating
    // launcher, and toggling it left a solid backdrop + flicker), so the panel stays
    // fully transparent with near-opaque surfaces, like macOS minus the blur.
    #[cfg(not(target_os = "macos"))]
    let _ = (app, regions, fade_ms);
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
/// Returns the launcher's x offset inside the window after the change (see `place`).
fn set_panel_mode(app: AppHandle, state: State<App>, mode: String) -> f64 {
    let mode = if mode == "card" { PanelMode::Card } else { PanelMode::Compact };
    let win = panel(&app);
    let mut g = state.inner.lock().unwrap();
    g.mode = mode;
    let anchor = g.anchor.or_else(|| {
        let p = win.outer_position().ok()?;
        let k = win.scale_factor().unwrap_or(1.0);
        Some((p.x + (g.dx * k).round() as i32, p.y))
    });
    if let Some(anchor) = anchor {
        g.dx = place(&win, mode, anchor);
    }
    g.dx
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

            // Dev builds only: keys written to $TMPDIR/rikka-debug-keys are replayed in the
            // panel ("hotkey" toggles it), so UI transitions can be scripted and recorded.
            #[cfg(debug_assertions)]
            {
                let h = app.handle().clone();
                std::thread::spawn(move || {
                    let path = std::env::temp_dir().join("rikka-debug-keys");
                    loop {
                        std::thread::sleep(Duration::from_millis(30));
                        let Ok(keys) = std::fs::read_to_string(&path) else { continue };
                        let _ = std::fs::remove_file(&path);
                        for k in keys.split_whitespace() {
                            if k == "hotkey" {
                                let h2 = h.clone();
                                let _ = h.run_on_main_thread(move || on_hotkey(&h2));
                            } else {
                                let _ = h.emit("debug:key", k.to_string());
                            }
                        }
                    }
                });
            }

            // Clicking elsewhere hides the panel unless pinned (focus already moved, so no restore).
            let handle = app.handle().clone();
            let win = panel(app.handle());
            #[cfg(target_os = "macos")]
            panel_macos::convert(win.ns_window().unwrap_or(std::ptr::null_mut()));
            let win2 = win.clone();
            win.on_window_event(move |e| {
                if let WindowEvent::Moved(p) = e {
                    // User drags (and our own placements) define the new anchor.
                    if win2.is_visible().unwrap_or(false) {
                        let st = handle.state::<App>();
                        let k = win2.scale_factor().unwrap_or(1.0);
                        let mut g = st.inner.lock().unwrap();
                        let anchor = (p.x + (g.dx * k).round() as i32, p.y);
                        g.anchor = Some(anchor);
                        drop(g);
                        // Persist right away: a restart before the next hide must not lose the drag.
                        save_anchor(&st.anchor_file, anchor);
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
