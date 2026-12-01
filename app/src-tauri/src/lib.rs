#[macro_use]
mod log;
mod config;
mod context;
mod dock;
mod dsh;
mod llm;
#[cfg(target_os = "macos")]
mod panel_macos;
mod session;

use config::Config;
use context::{PrevFocus, Snapshot};
use llm::{Llm, Outcome, StreamEvent};
use serde::Serialize;
use session::{AgentSession, Conversation, ConversationSummary, Turn};
use std::sync::Mutex;
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct App {
    cfg: Config,
    llm: Llm,
    dsh: dsh::Dsh,
    inner: Mutex<Inner>,
    /// Where the panel's top-right anchor is persisted between runs.
    anchor_file: std::path::PathBuf,
    /// Persisted conversation history (newest first).
    history_file: std::path::PathBuf,
}

#[derive(Default)]
struct Inner {
    snapshot: Snapshot,
    prev_focus: PrevFocus,
    current: Option<Conversation>,
    /// Past conversations (newest first); ↑ opens history[0], ↓ opens the picker.
    history: Vec<Conversation>,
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
    /// The panel is parked as the eye at the screen edge (see dock.rs).
    docked: bool,
    /// True when docked with an active agent task (stays until recalled; otherwise fades after 5 s).
    dock_agent: bool,
    /// The panel is folding into the eye; `Some(restore_focus)`.
    dock_pending: Option<bool>,
    /// Screen point (physical px) of the eye spot it docked from and returns to.
    dock_home: Option<(i32, i32)>,
    /// Screenshot of the window that was in front when the panel was summoned
    /// (captured in the background; sent only when asked for).
    screen: Option<context::screen::Screenshot>,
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
    history: Vec<ConversationSummary>,
    pinned: bool,
    /// Launcher offset inside the window (logical px), see `Inner::dx`.
    dx: f64,
    model: String,
    deep_model: String,
    has_api_key: bool,
    /// Thumbnail (data URL) of the screenshot taken at summon, once it is ready.
    screen_thumb: Option<String>,
}

impl App {
    fn panel_state(&self) -> PanelState {
        let g = self.inner.lock().unwrap();
        PanelState {
            mode: g.mode.name(),
            snapshot: g.snapshot.clone(),
            continued: g.continued,
            can_resume: !g.history.is_empty(),
            turns: g.current.as_ref().map(|c| c.turns.clone()).unwrap_or_default(),
            history: g.history.iter().map(Conversation::summary).collect(),
            pinned: g.pinned,
            dx: g.dx,
            model: self.cfg.model.clone(),
            deep_model: self.cfg.deep_model.clone(),
            has_api_key: !self.cfg.api_key.trim().is_empty(),
            screen_thumb: g.screen.as_ref().map(|s| s.thumb_url.clone()),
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
            PanelMode::Compact => (460.0, 204.0),
            PanelMode::Card => (560.0, 540.0),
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
fn place(win: &WebviewWindow, mode: PanelMode, anchor: (i32, i32)) -> f64 {
    place_with_height(win, mode, anchor, PanelMode::Compact.size().1)
}

fn place_with_height(win: &WebviewWindow, mode: PanelMode, (ax, ay): (i32, i32), compact_h: f64) -> f64 {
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
    let (lw, lh) = PanelMode::Compact.size();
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
        PanelMode::Compact => (lw + dx, compact_h.clamp(lh, ch)),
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
    if dock::recall_from_hotkey(app) {
        return;
    }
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
    let agent_conversation = {
        let mut g = state.inner.lock().unwrap();
        let window = Duration::from_secs(state.cfg.resume_minutes * 60);
        let continues = g.current.as_ref().is_some_and(|c| c.continues(&snap, window));
        if !continues {
            if let Some(cur) = g.current.take() {
                session::archive(&mut g.history, cur);
                session::save_history(&state.history_file, None, &g.history);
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
        continues && g.current.as_ref().is_some_and(|c| c.agent.is_some())
    };
    state.llm.prewarm(&state.cfg);
    if agent_conversation {
        let h = app.clone();
        tauri::async_runtime::spawn(async move {
            let st = h.state::<App>();
            st.dsh.prewarm(&st.cfg).await;
        });
    }
    show_fresh(app, &win);
    log!("panel shown: pos={:?} size={:?}", win.outer_position(), win.outer_size());
    let _ = app.emit("panel:open", ());
    let front = app.state::<App>().inner.lock().unwrap().prev_focus;
    capture_screen(app, front);
}

/// Screenshot the window that was in front, off the UI path; the panel shows its
/// thumbnail when it arrives (`panel:screen`).
fn capture_screen(app: &AppHandle, front: context::PrevFocus) {
    // Our own panel in front (macOS reports this after some recalls): there is no user
    // window to capture; keep the screenshot we have.
    if cfg!(target_os = "macos") && front.0 as u32 == std::process::id() {
        return;
    }
    let generation = {
        let st = app.state::<App>();
        let mut g = st.inner.lock().unwrap();
        g.screen = None;
        g.show_gen
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let Some(shot) = context::screen::capture(front) else { return };
        let st = app.state::<App>();
        {
            let mut g = st.inner.lock().unwrap();
            if g.show_gen != generation {
                return; // summoned again meanwhile
            }
            g.screen = Some(shot);
        }
        let _ = app.emit("panel:screen", ());
    });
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

/// A fresh summon. The hidden panel still holds its last painted frame (after docking:
/// the eye on the status dot), which macOS would flash for a frame or two before the
/// new content paints. So the panel comes in fully transparent and is revealed once the
/// frontend has painted (`panel_painted`), or after a short fallback.
static REVEAL_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn show_fresh(app: &AppHandle, win: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        REVEAL_PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
        let addr = ns_window_addr(win);
        on_main(app, move || panel_macos::set_alpha(addr as *mut std::ffi::c_void, 0.0));
        show_window(app, win);
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            reveal(&app);
        });
    }
    #[cfg(not(target_os = "macos"))]
    show_window(app, win);
}

fn reveal(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    if REVEAL_PENDING.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let addr = ns_window_addr(&panel(app));
        on_main(app, move || panel_macos::set_alpha(addr as *mut std::ffi::c_void, 1.0));
    }
    let _ = app;
}

/// The panel has painted its first frame after `panel:open`.
#[tauri::command]
fn panel_painted(app: AppHandle) {
    reveal(&app);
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
    if !panel(app).is_visible().unwrap_or(false) {
        return; // nothing on screen to hide (or to fold into the dock)
    }
    {
        let g = state.inner.lock().unwrap();
        if g.docked || g.dock_pending.is_some() {
            return; // already on its way to (or parked at) the screen edge
        }
    }
    if !state.dsh.is_busy() {
        state.llm.cancel();
    }
    if dock::try_dock(app, restore) {
        return;
    }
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
/// Grow or shrink the Compact window height downward (e.g. for the ↓ history drawer)
/// without ever shifting the window origin.
fn set_compact_height(app: AppHandle, state: State<App>, height: f64) -> f64 {
    let win = panel(&app);
    let mut g = state.inner.lock().unwrap();
    if g.mode != PanelMode::Compact {
        return g.dx;
    }
    let anchor = g.anchor.or_else(|| {
        let p = win.outer_position().ok()?;
        let k = win.scale_factor().unwrap_or(1.0);
        Some((p.x + (g.dx * k).round() as i32, p.y))
    });
    if let Some(anchor) = anchor {
        g.dx = place_with_height(&win, PanelMode::Compact, anchor, height);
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

fn activate_history_at(app: &AppHandle, state: &App, idx: usize) {
    let agent = {
        let mut g = state.inner.lock().unwrap();
        if idx >= g.history.len() {
            return;
        }
        let mut chosen = g.history.remove(idx);
        chosen.last_active = std::time::Instant::now();
        if let Some(cur) = g.current.take() {
            session::archive(&mut g.history, cur);
        }
        let is_agent = chosen.agent.is_some();
        g.current = Some(chosen);
        g.continued = true;
        session::save_history(&state.history_file, g.current.as_ref(), &g.history);
        is_agent
    };
    if agent {
        let h = app.clone();
        tauri::async_runtime::spawn(async move {
            let st = h.state::<App>();
            st.dsh.prewarm(&st.cfg).await;
        });
    }
}

#[tauri::command]
fn resume_previous(app: AppHandle, state: State<App>) -> PanelState {
    activate_history_at(&app, &state, 0);
    state.panel_state()
}

#[tauri::command]
fn open_conversation(app: AppHandle, state: State<App>, id: String) -> PanelState {
    let idx = state.inner.lock().unwrap().history.iter().position(|c| c.id == id);
    if let Some(i) = idx {
        activate_history_at(&app, &state, i);
    }
    state.panel_state()
}

#[tauri::command]
fn delete_conversation(state: State<App>, id: String) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        g.history.retain(|c| c.id != id);
        session::save_history(&state.history_file, g.current.as_ref(), &g.history);
    }
    state.panel_state()
}

#[tauri::command]
fn new_conversation(state: State<App>) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        if let Some(cur) = g.current.take() {
            session::archive(&mut g.history, cur);
        }
        g.continued = false;
        session::save_history(&state.history_file, None, &g.history);
    }
    state.panel_state()
}

#[tauri::command]
async fn stop(state: State<'_, App>) -> Result<(), String> {
    state.llm.cancel();
    state.dsh.stop(&state.cfg).await;
    Ok(())
}

#[tauri::command]
async fn ask(
    state: State<'_, App>,
    question: String,
    deep: bool,
    include_context: bool,
    attach_screen: bool,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let (model, effort) = if deep {
        (state.cfg.deep_model.clone(), state.cfg.deep_effort.clone())
    } else {
        (state.cfg.model.clone(), state.cfg.effort.clone())
    };
    // "/task" always goes to the agent.
    let forced = question.trim_start().strip_prefix('/').map(|q| q.trim().to_string());
    let question = forced.clone().unwrap_or(question);
    let (messages, context, sticky, screen) = {
        let mut g = state.inner.lock().unwrap();
        let snap = g.snapshot.clone();
        let screen = g.screen.clone();
        let conv = g.current.get_or_insert_with(|| Conversation::new(snap.app_key()));
        let context = conv.context_for_next(&snap, include_context);
        (conv.messages_with(&question, context.as_ref()), context, conv.agent.is_some(), screen)
    };
    // The user attached the screenshot by hand; otherwise the model may ask for it.
    let mut attach = attach_screen && screen.is_some();
    log!("ask: model={model} deep={deep} context_attached={} question_chars={} sticky_agent={sticky} forced={}",
        context.is_some(), question.chars().count(), forced.is_some());

    // Quick path, with the routing tool on offer when agent mode is configured.
    let mut task = forced.clone().unwrap_or_default();
    if !sticky && forced.is_none() {
        let started = std::time::Instant::now();
        let can_delegate = !state.cfg.dsh_runtime.trim().is_empty();
        let outcome = loop {
            let mut msgs = messages.clone();
            if let (true, Some(s)) = (attach, &screen) {
                session::attach_image(&mut msgs, &s.data_url());
            }
            let tools = llm::quick_tools(can_delegate, !attach && screen.is_some());
            match state.llm.stream(&state.cfg, &model, &effort, msgs, tools, &on_event).await {
                Outcome::LookAtScreen => {
                    log!("ask: model asked to look at the screen after {:?}", started.elapsed());
                    let _ = on_event.send(StreamEvent::Look);
                    attach = true;
                }
                other => break other,
            }
        };
        match outcome {
            Outcome::LookAtScreen => unreachable!(),
            Outcome::Answer(answer) => {
                log!("ask done in {:?}: answer_chars={}", started.elapsed(), answer.chars().count());
                if !answer.is_empty() {
                    let mut g = state.inner.lock().unwrap();
                    let snap_key = g.snapshot.app_key().to_string();
                    let conv = g.current.get_or_insert_with(|| Conversation::new(&snap_key));
                    conv.push(Turn { question, answer, model, context, steps: Vec::new(), screen: attach });
                    session::save_history(&state.history_file, g.current.as_ref(), &g.history);
                }
                return Ok(());
            }
            Outcome::Failed => return Ok(()),
            Outcome::Delegate { task: t } => {
                log!("ask: routed to agent after {:?}: {t:?}", started.elapsed());
                task = t;
            }
        }
    }

    // Agent path: the conversation's dsh session (opened now on the first hand-off).
    let (session, text) = {
        let mut g = state.inner.lock().unwrap();
        let snap = g.snapshot.clone();
        let conv = g.current.get_or_insert_with(|| Conversation::new(snap.app_key()));
        match conv.agent.clone() {
            Some(a) => {
                let text = match &context {
                    Some(c) => format!("{}\n\n{question}", c.to_prompt_block()),
                    None => question.clone(),
                };
                (a, text)
            }
            None => {
                let workspace = if snap.workspace.is_empty() {
                    state.dsh.fallback_workspace().to_path_buf()
                } else {
                    snap.workspace.clone().into()
                };
                let a = AgentSession { id: new_session_id(), workspace };
                conv.agent = Some(a.clone());
                (a, conv.agent_handoff(&task, &question, context.as_ref()))
            }
        }
    };
    let _ = on_event.send(StreamEvent::Delegate {
        task: if task.is_empty() { question.clone() } else { task },
        workspace: session.workspace.to_string_lossy().into_owned(),
    });
    let started = std::time::Instant::now();
    let image = screen.as_ref().filter(|_| attach);
    match state.dsh.run_turn(&state.cfg, &session.id, &session.workspace, text, image, &on_event).await {
        Ok((answer, steps)) => {
            let _ = on_event.send(StreamEvent::Done {
                content: answer.clone(),
                ttft_ms: None,
                total_ms: started.elapsed().as_millis() as u64,
            });
            let mut g = state.inner.lock().unwrap();
            let snap_key = g.snapshot.app_key().to_string();
            let conv = g.current.get_or_insert_with(|| Conversation::new(&snap_key));
            conv.push(Turn { question, answer, model: state.cfg.agent_model.clone(), context, steps, screen: attach });
            session::save_history(&state.history_file, g.current.as_ref(), &g.history);
        }
        Err(message) => {
            log!("agent error: {message}");
            let _ = on_event.send(StreamEvent::Error { message });
        }
    }
    Ok(())
}

/// A fresh dsh session id ("session-" + 32 hex digits).
fn new_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mixed = nanos ^ ((std::process::id() as u128) << 64) ^ (COUNTER.fetch_add(1, Ordering::SeqCst) as u128) << 96;
    format!("session-{mixed:032x}")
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
            let history_file = app.path().app_data_dir()?.join("history.json");
            let history = session::load_history(&history_file);
            app.manage(App {
                llm: Llm::new(&cfg),
                dsh: dsh::Dsh::new(app.path().app_data_dir()?.join("dsh-home"), context::fallback_workspace()),
                cfg,
                inner: Mutex::new(Inner { anchor, history, ..Default::default() }),
                anchor_file,
                history_file,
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
            dock::setup(app.handle());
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
            set_compact_height,
            finish_hide,
            dock::dock_out,
            dock::dock_shown,
            dock::dock_recall,
            dock::dock_hide,
            dock::dock_blanked,
            panel_painted,
            dock::dock_expired,
            dock::dock_drag_start,
            dock::dock_drag_move,
            dock::dock_drag_end,
            set_vibrancy,
            hide_panel,
            set_pinned,
            resume_previous,
            open_conversation,
            delete_conversation,
            new_conversation,
            stop,
            ask
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
