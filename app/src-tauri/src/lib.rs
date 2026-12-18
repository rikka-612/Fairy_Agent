#[macro_use]
mod log;
#[macro_use]
mod figure;
mod companion;
mod checklists;
mod chatgpt;
mod scout;
mod interests;
mod web;
mod policy;
mod computer;
mod live;
mod config;
mod docpages;
mod cu_overlay;
mod context;
mod db;
mod dock;
mod dsh;
mod embed;
#[cfg(debug_assertions)]
mod evaldrive;
mod wake;
pub mod eval;
mod facts;
mod fairy;
mod llm;
mod mail;
mod mcp;
mod wechat;
mod qq;
mod mobile;
mod task_summary;
mod kit;
mod manual;
mod remote;
mod memory;
mod autoreview;
mod agent_files;
mod onboard;
mod uiscale;
mod voice;
mod whisper_model;
mod skills;
#[cfg(target_os = "macos")]
mod panel_macos;
mod presence;
mod reflect;
mod schedule;
#[cfg(any(windows, test))]
mod win_shortcuts;
mod proactive;
mod session;
mod model_switch;
mod tasks;
mod timeline;
mod trackers;
mod workflows;

use config::Config;
use context::{PrevFocus, Snapshot};
use llm::{Llm, Outcome, StreamEvent};
use serde::Serialize;
use memory::{Memory, MemoryOp};
use serde_json::{json, Value};
use session::{AgentSession, Compaction, Conversation, ConversationSummary, Turn};
use tasks::{Notice, Task, TaskState, Tasks};
use timeline::Timeline;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct App {
    cfg: Config,
    /// Settings read at the start of an interactive turn, including live model choices.
    turn_cfg: Mutex<Config>,
    model_catalogs: Mutex<Vec<model_switch::Catalog>>,
    model_catalog_fetch: tokio::sync::Mutex<()>,
    compacting_conversations: Mutex<HashSet<String>>,
    short_compaction_finished: tokio::sync::Notify,
    llm: Llm,
    dsh: dsh::Dsh,
    /// Consent-gated desktop Computer Use engine (computer.rs).
    computer: computer::ComputerUse,
    memory: Arc<Memory>,
    /// Native voice capture and transcription.
    voice: voice::Voice,
    /// Background agent turns (see tasks.rs).
    tasks: Arc<Tasks>,
    /// Topics of the short conversations, for the "recent topics" note (timeline.rs).
    timeline: Arc<Timeline>,
    /// The main conversation (fairy.rs).
    fairy: fairy::Fairy,
    /// The daily look back that updates what is known about the user (reflect.rs).
    reflector: reflect::Reflector,
    /// Reminders, routines and Fairy's follow-ups (schedule.rs).
    schedule: schedule::Schedule,
    proactive: proactive::Pool,
    pub trackers: Arc<trackers::Trackers>,
    pub workflows: Arc<workflows::Workflows>,
    /// The user's mailbox, read only (mail/).
    mail: mail::Mail,
    pub mcp: mcp::McpManager,
    wechat: wechat::Wechat,
    /// The user's own QQ bot, another way to talk to Fairy (qq.rs).
    qq: qq::Qq,
    /// Sign in with ChatGPT: Fairy's own authorization to use the user's plan (chatgpt.rs).
    chatgpt: Arc<chatgpt::ChatGpt>,
    /// Ambient desktop companion: local activity ring buffer, state machine, whispers.
    companion: Arc<companion::Companion>,
    /// Low-frequency background web scout for ongoing user interests.
    scout: scout::Scout,
    inner: Mutex<Inner>,
    /// Where the panel's top-right anchor is persisted between runs.
    anchor_file: std::path::PathBuf,
    /// Everything kept on disk (db.rs).
    db: Arc<db::Db>,
    /// Local embeddings for recall (embed.rs).
    embedder: Arc<embed::Embedder>,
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
    /// What the card shows: a short conversation, or the main conversation with Fairy.
    view: View,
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
    quick_conv: Option<String>,
    #[cfg(target_os = "macos")]
    reveal_pending: Option<u64>,

    /// Set while the exit animation plays; `Some(restore_focus)`.
    hide_pending: Option<bool>,
    /// The panel is parked as the eye at the screen edge (see dock.rs).
    docked: bool,
    /// The panel is folding into the eye; `Some(restore_focus)`.
    dock_pending: Option<bool>,
    /// Screen point (physical px) of the eye spot it docked from and returns to. None:
    /// the eye came up on its own (a task needs the user), with no panel to return to.
    dock_home: Option<(i32, i32)>,
    /// Screenshot of the window that was in front when the panel was summoned
    /// (captured in the background; sent only when asked for).
    screen: Option<context::screen::Screenshot>,
    screen_unavailable: bool,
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
    /// Past short conversations for the ← list (newest first).
    history: Vec<ConversationSummary>,
    /// "short" or "main".
    view: &'static str,
    pinned: bool,
    /// Launcher offset inside the window (logical px), see `Inner::dx`.
    dx: f64,
    /// The card window's size (logical px): `[w, h]`.
    card: (f64, f64),
    model: String,
    deep_model: String,
    has_api_key: bool,
    /// Thumbnail (data URL) of the screenshot taken at summon, once it is ready.
    screen_thumb: Option<String>,
    screen_unavailable: bool,
    /// The conversation on screen (None: a fresh one, nothing asked yet).
    conv_id: Option<String>,
    /// Its agent task that is running, or ended without becoming a turn.
    task: Option<Task>,
    /// Background tasks elsewhere that need the user or are running.
    notices: Vec<Notice>,
}

impl App {
    fn is_configured(&self) -> bool {
        !self.cfg.api_key.trim().is_empty() || self.chatgpt.signed_in_with_plan()
    }

    fn panel_state(&self) -> PanelState {
        let cfg = self.turn_cfg.lock().unwrap().clone();
        let g = self.inner.lock().unwrap();
        let conv_id = g.current.as_ref().filter(|c| !c.turns.is_empty() || g.quick_conv.as_deref() == Some(&c.id) || self.tasks.open_for_conv(&c.id).is_some()).map(|c| c.id.clone());
        let task = conv_id.as_deref().and_then(|id| self.tasks.open_for_conv(id));
        let visible = g.short_on_screen();
        let mut notices = self.tasks.notices(visible);
        if g.view != View::Main {
            notices.splice(0..0, presence::fairy_notice(self));
        }
        PanelState {
            mode: g.mode.name(),
            snapshot: g.snapshot.clone(),
            continued: g.continued,
            can_resume: !g.history.is_empty(),
            turns: g.current.as_ref().map(|c| c.turns.clone()).unwrap_or_default(),
            pinned: g.pinned,
            dx: g.dx,
            card: card_size(),
            model: if self.chatgpt.ready() { self.chatgpt.active_fast_model(&cfg) } else { cfg.model.clone() },
            deep_model: if self.chatgpt.ready() { self.chatgpt.active_deep_model(&cfg) } else { cfg.deep_model.clone() },
            has_api_key: self.is_configured(),
            screen_thumb: g.screen.as_ref().map(|s| s.thumb_url.clone()),
            screen_unavailable: g.screen_unavailable,
            history: g.history.iter().map(Conversation::summary).collect(),
            view: if g.view == View::Main { "main" } else { "short" },
            conv_id,
            task,
            notices,
        }
    }

    /// The id of the conversation on screen, if it has started.
    fn current_conv_id(&self) -> Option<String> {
        self.inner.lock().unwrap().current.as_ref().map(|c| c.id.clone())
    }
}

/// What the card shows.
#[derive(Clone, Copy, Default, PartialEq)]
enum View {
    /// A short conversation (the hotkey's quick Q&A, an agent at work).
    #[default]
    Short,
    /// The main conversation with Fairy.
    Main,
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
            PanelMode::Card => card_size(),
        }
    }
}

/// The card window's default size (logical px); the card itself is inset 14 px (28 px
/// bottom) for its shadow.
const CARD_DEFAULT: (f64, f64) = (560.0, 540.0);
const CARD_MIN_H: f64 = 380.0;

/// The card window's size: the default, or what the user dragged it to (kept in
/// panel.json). It grows to the left and down; its top-right corner stays put.
static CARD_SIZE: Mutex<(f64, f64)> = Mutex::new(CARD_DEFAULT);

pub(crate) fn card_size() -> (f64, f64) {
    *CARD_SIZE.lock().unwrap()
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
    place_inner(win, mode, anchor, PanelMode::Compact.size().1, false)
}

fn place_with_height(win: &WebviewWindow, mode: PanelMode, anchor: (i32, i32), compact_h: f64) -> f64 {
    place_inner(win, mode, anchor, compact_h, false)
}

fn place_inner(win: &WebviewWindow, mode: PanelMode, (ax, ay): (i32, i32), compact_h: f64, sync_card_blur: bool) -> f64 {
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
    // Display scale × Windows text scale (see uiscale.rs), refitted to this monitor.
    let k = match &monitor {
        Some(m) => m.scale_factor() * uiscale::refit(win.app_handle(), m.size().width, m.size().height, m.scale_factor()),
        None => uiscale::k(1.0),
    };
    let px = |v: f64| (v * k).round() as i32;
    let (lw, lh) = PanelMode::Compact.size();
    let (mut cw, mut ch) = PanelMode::Card.size();
    let (mut ax, mut ay) = (ax, ay);
    let mut dx = 0.0;
    if let Some(m) = &monitor {
        let (p, s) = (m.position(), m.size());
        let (right, bottom) = (p.x + s.width as i32, p.y + s.height as i32);
        // A resized card larger than this monitor is shown at what fits.
        ch = ch.min(s.height as f64 / k).max(CARD_MIN_H.min(s.height as f64 / k));
        // Launcher fully on screen; room below for the card (it never grows upward).
        ax = ax.clamp(p.x, (right - px(lw)).max(p.x));
        ay = ay.clamp(p.y, (bottom - px(ch)).max(p.y));
        if ax + px(CARD_DEFAULT.0) > right && ax - px(SPARE_W) >= p.x {
            dx = SPARE_W;
        }
        // A card wider than the default grows to the left (its right edge is where the
        // default card's would be): both Card and Compact keep the same window left edge
        // (`ax - dx`) so switching between them NEVER shifts the window origin (no 1-frame
        // sideways jump and no visibility-hide flash).
        let room = ((ax - p.x) as f64 / k - dx).max(0.0);
        cw = cw.clamp(CARD_DEFAULT.0, CARD_DEFAULT.0 + room);
        dx += cw - CARD_DEFAULT.0;
    }
    let (w, h) = match mode {
        PanelMode::Compact => (lw + dx, compact_h.clamp(lh, ch)),
        PanelMode::Card => (cw, ch),
    };
    let a = uiscale::applied();
    set_frame(win, ax - px(dx), ay, px(w), px(h), (w * a, h * a), sync_card_blur);
    dx
}

/// True while `set_frame` is moving/resizing the panel programmatically, so
/// `WindowEvent::Moved` (dispatched synchronously by Win32 `SetWindowPos`) neither
/// re-entrantly locks `App::inner` nor corrupts `anchor` with a stale `dx`.
static PLACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Move + resize atomically (no intermediate frame): one SetWindowPos on Windows,
/// one NSWindow setFrame: on macOS, waited for so callers see the new frame.
fn set_frame(win: &WebviewWindow, x: i32, y: i32, pw: i32, ph: i32, logical: (f64, f64), sync_card_blur: bool) {
    struct PlacingGuard;
    impl Drop for PlacingGuard {
        fn drop(&mut self) {
            PLACING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    PLACING.store(true, std::sync::atomic::Ordering::SeqCst);
    let _guard = PlacingGuard;
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        let run = move || {
            if sync_card_blur {
                let region = panel_macos::Region {
                    x: 14.0,
                    y: 14.0,
                    w: (logical.0 - 28.0).max(0.0),
                    h: (logical.1 - 48.0).max(0.0),
                    r: 20.0,
                };
                panel_macos::set_frame_and_blur(addr as *mut std::ffi::c_void, x, y, logical.0, logical.1, region);
            } else {
                panel_macos::set_frame(addr as *mut std::ffi::c_void, x, y, logical.0, logical.1);
            }
        };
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
    #[cfg(not(target_os = "macos"))]
    let _ = sync_card_blur;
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
    let (p, s, k) = (m.position(), m.size(), uiscale::k(m.scale_factor()));
    let right = p.x + s.width as i32 - (DEFAULT_RIGHT_MARGIN * k) as i32;
    let top = p.y + (44.0 * k) as i32;
    Some((right - (CARD_DEFAULT.0 * k) as i32, top))
}

/// Saved card window size (`card_w`/`card_h` in panel.json), if the user resized it.
fn load_card_size(path: &std::path::Path) -> Option<(f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some((v["card_w"].as_f64()?, v["card_h"].as_f64()?))
}

/// Saved top-left corner. ("right" was a top-right corner on macOS in older
/// versions and is ignored there; on Windows it already held the left edge.)
fn load_anchor(path: &std::path::Path) -> Option<(i32, i32)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let left = v["left"].as_i64().or_else(|| if cfg!(windows) { v["right"].as_i64() } else { None })?;
    Some((left as i32, v["top"].as_i64()? as i32))
}

fn save_anchor(path: &std::path::Path, (left, top): (i32, i32)) {
    let (w, h) = card_size();
    let mut v = serde_json::json!({ "left": left, "top": top });
    if (w, h) != CARD_DEFAULT {
        v["card_w"] = w.into();
        v["card_h"] = h.into();
    }
    let _ = std::fs::write(path, v.to_string());
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CardResized {
    dx: f64,
    w: f64,
    h: f64,
}

/// The card's bottom-left corner was dragged: resize (top-right corner fixed) to the
/// window size `w` × `h` (logical px), within the monitor; `done` saves it.
#[tauri::command]
fn set_card_size(app: AppHandle, state: State<App>, w: f64, h: f64, done: bool) -> CardResized {
    let win = panel(&app);
    let anchor = {
        let g = state.inner.lock().unwrap();
        if g.mode != PanelMode::Card {
            let (w, h) = card_size();
            return CardResized { dx: g.dx, w, h };
        }
        g.anchor.or_else(|| {
            let p = win.outer_position().ok()?;
            let k = uiscale::k(win.scale_factor().unwrap_or(1.0));
            Some((p.x + (g.dx * k).round() as i32, p.y))
        })
    };
    // The top edge stays: no taller than what is left below it on this monitor.
    let room_below = anchor.and_then(|(_, ay)| {
        let m = win.current_monitor().ok()??;
        let k = uiscale::k(m.scale_factor());
        Some((m.position().y + m.size().height as i32 - ay) as f64 / k)
    });
    let h = room_below.map_or(h, |r| h.min(r));
    *CARD_SIZE.lock().unwrap() = (w.max(CARD_DEFAULT.0), h.max(CARD_MIN_H));
    // Never hold `state.inner` across `place_inner`: Win32 `SetWindowPos` dispatches
    // `WM_MOVE` / `WM_SIZE` synchronously on this thread.
    let new_dx = anchor.map(|a| place_inner(&win, PanelMode::Card, a, PanelMode::Compact.size().1, true));
    // What `place` actually applied (it fits the card to the monitor).
    let size = win
        .inner_size()
        .ok()
        .map(|s| {
            let k = uiscale::k(win.scale_factor().unwrap_or(1.0));
            (s.width as f64 / k, s.height as f64 / k)
        })
        .unwrap_or_else(card_size);
    let (dx, saved_anchor) = {
        let mut g = state.inner.lock().unwrap();
        if let Some(d) = new_dx {
            g.dx = d;
        }
        (g.dx, g.anchor)
    };
    if done {
        *CARD_SIZE.lock().unwrap() = size;
        if let Some(a) = saved_anchor {
            save_anchor(&state.anchor_file, a);
        }
    }
    CardResized { dx, w: size.0, h: size.1 }
}

fn panel(app: &AppHandle) -> WebviewWindow {
    app.get_webview_window("main").expect("main window")
}

/// Hotkey: capture context first (before our window takes focus), then show the panel.
fn on_hotkey(app: &AppHandle) {
    if !app.state::<App>().is_configured() {
        onboard::show_welcome(app);
        return;
    }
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
    context::allow_copy_fallback();
    summon_inner(app, None, false, context::screen::HotkeyFrame::start());
}

/// The main-conversation hotkey: open (or close) the panel on the timeline.
fn on_main_hotkey(app: &AppHandle) {
    if !app.state::<App>().is_configured() {
        onboard::show_welcome(app);
        return;
    }
    let state = app.state::<App>();
    let (docked, hiding) = {
        let g = state.inner.lock().unwrap();
        (g.docked, g.hide_pending.is_some())
    };
    if docked {
        presence::presence_open(app.clone(), None);
        return;
    }
    if panel(app).is_visible().unwrap_or(false) && !hiding {
        hide(app, true);
        return;
    }
    context::allow_copy_fallback();
    summon_inner(app, None, true, context::screen::HotkeyFrame::start());
}

/// Show the panel fresh. `focus`: open this conversation (a task's notice was
/// clicked) instead of applying the follow-up rule. `main`: open as the card (the
/// main timeline) even when no conversation continues.
/// Open the main conversation (unless the panel is already up).
pub(crate) fn show_main(app: &AppHandle) {
    if !panel(app).is_visible().unwrap_or(false) {
        summon(app, None, true);
    }
}

/// Windows: an icon in the notification area (the big eye). Clicking it opens the
/// main conversation; its right-click menu opens Fairy or quits.
#[cfg(windows)]
fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let open = MenuItem::with_id(app, "open", "打开 Fairy", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出 Fairy", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("fairy").tooltip("Fairy").menu(&menu).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "quit" => {
                log!("tray: quit");
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

fn summon(app: &AppHandle, focus: Option<String>, main: bool) {
    summon_inner(app, focus, main, None);
}

fn summon_inner(app: &AppHandle, focus: Option<String>, main: bool, backup: Option<context::screen::HotkeyFrame>) {
    let win = panel(app);
    let state = app.state::<App>();
    let (snap, prev) = context::capture();
    log!("captured: app={:?} title={:?} file={:?} url={:?} selection={} chars note={:?}",
        snap.app, snap.window_title, snap.file_path, snap.url, snap.selected_text.chars().count(), snap.note);
    let generation = {
        let mut g = state.inner.lock().unwrap();
        let continues = match &focus {
            Some(id) => {
                if g.current.as_ref().is_none_or(|c| &c.id != id) {
                    if let Some(i) = g.history.iter().position(|c| &c.id == id) {
                        let mut chosen = g.history.remove(i);
                        chosen.last_active = std::time::Instant::now();
                        state.timeline.touch_topic(&chosen);
                        if let Some(cur) = g.current.take() {
                            card_later(app, &state, &cur);
                            g.archive_short(cur);
                        }
                        g.current = Some(chosen);
                        session::save_history(&state.db, g.current.as_ref(), &g.history);
                    }
                }
                g.current.as_ref().is_some_and(|c| &c.id == id)
            }
            None => {
                let window = Duration::from_secs(state.cfg.resume_minutes * 60);
                g.current.as_ref().is_some_and(|c| c.continues(&snap, window))
            }
        };
        if !continues {
            if let Some(cur) = g.current.take() {
                card_later(app, &state, &cur);
                g.archive_short(cur);
                session::save_history(&state.db, None, &g.history);
            }
        }
        g.continued = continues;
        g.mode = if continues || main { PanelMode::Card } else { PanelMode::Compact };
        g.view = if main { View::Main } else { View::Short };
        g.show_gen += 1;
        g.hide_pending = None;
        if g.anchor.is_none() {
            g.anchor = default_anchor(app);
        }
        let place_args = g.anchor.map(|a| (g.mode, a));
        g.snapshot = snap;
        g.prev_focus = prev;
        g.shown_at = Some(std::time::Instant::now());
        let generation = g.show_gen;
        drop(g);
        if let Some((mode, anchor)) = place_args {
            let dx = place(&win, mode, anchor);
            state.inner.lock().unwrap().dx = dx;
        }
        generation
    };
    let cfg = state.turn_cfg.lock().unwrap().clone();
    let model = if main { cfg.deep_model() } else { &cfg.agent_model };
    state.llm.prewarm(&cfg, model);
    // Start on the original window before focus changes can minimize it.
    capture_screen(app, prev, backup);
    show_fresh(app, &win, generation);
    log!("panel shown: pos={:?} size={:?}", win.outer_position(), win.outer_size());
}

/// Screenshot the window that was in front, off the UI path; the panel shows its
/// thumbnail when it arrives (`panel:screen`).
fn capture_screen(app: &AppHandle, front: context::PrevFocus, backup: Option<context::screen::HotkeyFrame>) {
    // Our own panel in front (macOS reports this after some recalls): there is no user
    // window to capture; keep the screenshot we have.
    if cfg!(target_os = "macos") && front.0 as u32 == std::process::id() {
        return;
    }
    let generation = {
        let st = app.state::<App>();
        let mut g = st.inner.lock().unwrap();
        g.screen = None;
        g.screen_unavailable = false;
        g.show_gen
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let shot = context::screen::capture_with_backup(front, backup);
        let st = app.state::<App>();
        {
            let mut g = st.inner.lock().unwrap();
            if g.show_gen != generation {
                return; // summoned again meanwhile
            }
            g.screen_unavailable = cfg!(windows) && front.0 != 0 && shot.is_none();
            g.screen = shot;
        }
        let _ = app.emit("panel:screen", ());
    });
}

/// Run on the AppKit main thread (immediately if we are already on it).
#[cfg(target_os = "macos")]
pub(crate) fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    if objc2::MainThreadMarker::new().is_some() {
        f();
    } else {
        let _ = app.run_on_main_thread(f);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn ns_window_addr(win: &WebviewWindow) -> usize {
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

/// Give the webview time to paint the fresh panel before exposing it on macOS.
fn show_fresh(app: &AppHandle, win: &WebviewWindow, generation: u64) {
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        let win = win.clone();
        on_main(app, move || {
            {
                let state = handle.state::<App>();
                let mut g = state.inner.lock().unwrap();
                if g.show_gen != generation {
                    return;
                }
                g.reveal_pending = Some(generation);
            }
            panel_macos::set_alpha(ns_window_addr(&win) as *mut std::ffi::c_void, 0.0);
            show_window(&handle, &win);
            let _ = handle.emit_to(win.label(), "panel:open", generation);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                reveal(&handle, generation);
            });
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        show_window(app, win);
        let _ = app.emit_to(win.label(), "panel:open", generation);
    }
}

#[cfg(target_os = "macos")]
fn reveal(app: &AppHandle, generation: u64) {
    let handle = app.clone();
    on_main(app, move || {
        let state = handle.state::<App>();
        let mut g = state.inner.lock().unwrap();
        // A handoff can bump show_gen and then be cancelled while this panel is still up.
        if g.reveal_pending != Some(generation) {
            return;
        }
        g.reveal_pending = None;
        drop(g);
        let addr = ns_window_addr(&panel(&handle));
        panel_macos::set_alpha(addr as *mut std::ffi::c_void, 1.0);
    });
}

/// The panel has painted its first frame after `panel:open`.
#[tauri::command]
fn panel_painted(app: AppHandle, generation: u64) {
    #[cfg(target_os = "macos")]
    reveal(&app, generation);
    #[cfg(not(target_os = "macos"))]
    let _ = (app, generation);
}

pub(crate) fn hide_window(app: &AppHandle, win: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        let win = win.clone();
        on_main(app, move || {
            let addr = ns_window_addr(&win) as *mut std::ffi::c_void;
            panel_macos::hide(addr);
            if win.label() == "main" {
                handle.state::<App>().inner.lock().unwrap().reveal_pending = None;
                // A dock recall shows the same panel directly at its normal opacity.
                panel_macos::set_alpha(addr, 1.0);
            }
            let _ = handle.emit_to(win.label(), "window:hidden", ());
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = win.hide();
        let _ = app.emit_to(win.label(), "window:hidden", ());
    }
}

/// Start hiding: the frontend plays its exit animation (which also leaves a blank
/// frame behind, so the next show never flashes stale content) and then calls
/// `finish_hide`. A timer finishes the hide anyway if the frontend doesn't answer.
/// Fold the panel away so a paste or a screenshot reaches the user's own window.
pub(crate) fn hide_for_paste(app: &AppHandle) {
    hide(app, true);
}

pub(crate) fn panel_visible(app: &AppHandle) -> bool {
    panel(app).is_visible().unwrap_or(false)
}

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
    // Hiding changes visibility only. Cancellation belongs to the Stop action.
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
fn panel_state(app: AppHandle, state: State<App>) -> PanelState {
    mark_seen_if_shown(&app, &state);
    state.panel_state()
}

/// The panel is on screen with a conversation: its finished tasks count as seen.
fn mark_seen_if_shown(app: &AppHandle, state: &App) {
    let win = panel(app);
    if !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false) {
        return;
    }
    let (main, short) = {
        let g = state.inner.lock().unwrap();
        if !g.card_on_screen() { return; }
        (g.view == View::Main, g.short_on_screen().map(str::to_owned))
    };
    let changed = if main {
        state.fairy.mark_read()
    } else {
        short.is_some_and(|id| state.tasks.mark_seen_conv(&id))
    };
    if changed {
        presence::refresh(app);
    }
}

/// Is the user looking at this conversation right now?
fn viewing(app: &AppHandle, conv_id: &str) -> bool {
    let st = app.state::<App>();
    let win = panel(app);
    win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false)
        && st.inner.lock().unwrap().short_on_screen() == Some(conv_id)
}

/// Switch the card to the main conversation with Fairy (↓ in the launcher).
#[tauri::command]
fn open_main(app: AppHandle, state: State<App>) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        g.view = View::Main;
        g.mode = PanelMode::Card;
    }
    mark_seen_if_shown(&app, &state);
    state.panel_state()
}

/// Back from the main conversation to a short one (the current, or a fresh one).
#[tauri::command]
fn open_short(app: AppHandle, state: State<App>) -> PanelState {
    state.inner.lock().unwrap().view = View::Short;
    mark_seen_if_shown(&app, &state);
    state.panel_state()
}

/// The main conversation: messages and Fairy's tasks at work.
#[tauri::command]
fn main_state(app: AppHandle, limit: Option<usize>) -> fairy::MainView {
    onboard::ensure_intro(&app);
    fairy::view(&app, limit.unwrap_or(fairy::VIEW_MESSAGES).min(5000))
}

/// Guess what the user will say next in the conversation on screen (shown grey in
/// the input; Tab takes it). Empty when there is no conversation or no good guess.
#[tauri::command]
async fn suggest_next(state: State<'_, App>) -> Result<String, String> {
    let lines: Vec<String> = {
        let g = state.inner.lock().unwrap();
        if g.view == View::Main {
            state.fairy.messages_for_view(8).into_iter().filter(|m| !m.is_tracker_notice())
                .map(|m| format!("{}：{}", if m.role == "user" { "用户" } else { "助手" }, m.text)).collect()
        } else {
            g.current
                .iter()
                .flat_map(|c| c.turns.iter().rev().take(3).rev())
                .flat_map(|t| [format!("用户：{}", t.question), format!("助手：{}", t.answer)])
                .collect()
        }
    };
    if lines.is_empty() {
        return Ok(String::new());
    }
    let convo: String = lines.iter().map(|l| l.chars().take(800).collect::<String>()).collect::<Vec<_>>().join("\n");
    let prompt = vec![
        json!({"role": "system", "content": "根据下面的对话，预测用户接下来最可能对助手说的一句话：用用户的口吻，自然、简短（不超过 25 字），\
通常是追问、下一步要求或确认。没有明显的下一句就返回空字符串。只输出 JSON：{\"next\": \"...\"}"}),
        json!({"role": "user", "content": convo}),
    ];
    let v = state.llm.complete_json(&state.cfg, &state.cfg.model, prompt).await;
    let next = v.and_then(|v| v["next"].as_str().map(|s| s.trim().replace('\n', " "))).unwrap_or_default();
    Ok(next.chars().take(60).collect())
}

/// The user answered a reminder in the main conversation: "later" (snooze `minutes`)
/// or "got it" (`minutes` = 0).
#[tauri::command]
fn reminder_answer(app: AppHandle, state: State<App>, msg_id: String, minutes: i64) {
    let Some(m) = state.fairy.ack(&msg_id) else { return };
    if minutes > 0 {
        let item = m.reminder.as_deref().and_then(|id| state.schedule.find(id));
        if let Some(it) = item.as_ref().and_then(|it| schedule::snooze(&state, it, minutes)) {
            log!("schedule: snoozed {:?} to {}", it.title, schedule::fmt(it.next_run.unwrap_or_default()));
        }
    }
    let _ = app.emit("main:changed", ());
    presence::refresh(&app);
}

#[derive(serde::Deserialize)]
struct ChatFileAttachment {
    name: String,
    path: String,
    #[serde(default)]
    size: u64,
}

const MAX_CHAT_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
const MAX_INLINE_TEXT_BYTES: usize = 16 * 1024;

fn sanitize_chat_filename(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .take(120)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() { "file.bin".into() } else { trimmed.to_string() }
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn chat_file_marker(path: &std::path::Path, name: &str, size: u64) -> String {
    format!("[附件：{name}（{}），路径：{}]", format_file_size(size), path.display())
}

fn is_inline_text_ext(path: &std::path::Path) -> bool {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "jsonl" | "yaml" | "yml" | "toml" | "xml"
            | "log" | "ini" | "conf" | "cfg" | "env" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx"
            | "html" | "css" | "sql" | "sh" | "bash" | "zsh" | "ps1" | "c" | "cpp" | "h" | "hpp"
            | "java" | "go" | "rb" | "swift" | "kt" | "tex"
    )
}

pub(crate) fn format_chat_files(files: &[ChatFileAttachment]) -> String {
    let mut parts = Vec::new();
    for f in files.iter().take(5) {
        let p = std::path::Path::new(f.path.trim());
        if f.path.trim().is_empty() || !p.is_file() {
            continue;
        }
        let size = if f.size > 0 { f.size } else { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) };
        let name = if f.name.trim().is_empty() {
            p.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string()
        } else {
            f.name.trim().to_string()
        };
        let mut block = chat_file_marker(p, &name, size);
        if size > 0 && (size as usize) <= MAX_INLINE_TEXT_BYTES && is_inline_text_ext(p) {
            if let Ok(bytes) = std::fs::read(p) {
                if let Ok(content) = std::str::from_utf8(&bytes) {
                    let preview: String = content.chars().take(6000).collect();
                    block.push_str(&format!("\n<file name=\"{name}\">\n{preview}\n</file>"));
                }
            }
        }
        parts.push(block);
    }
    parts.join("\n\n")
}

#[tauri::command]
async fn prepare_chat_image(data_base64: String) -> Result<String, String> {
    use base64::Engine as _;
    if data_base64.len() > (25usize * 1024 * 1024).div_ceil(3) * 4 {
        return Err("图片超过 25 MB".into());
    }
    tokio::task::spawn_blocking(move || {
        let raw = base64::engine::general_purpose::STANDARD.decode(data_base64)
            .map_err(|_| "图片数据损坏")?;
        context::screen::prepare_image(&raw)
    }).await.map_err(|_| "图片处理失败")?
}

#[tauri::command]
fn save_chat_attachment(app: AppHandle, name: String, data_base64: String) -> Result<serde_json::Value, String> {
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .map_err(|e| format!("文件解码失败：{e}"))?;
    if raw.is_empty() {
        return Err("文件为空".into());
    }
    if raw.len() > MAX_CHAT_UPLOAD_BYTES {
        return Err(format!("文件过大（上限 {}）", format_file_size(MAX_CHAT_UPLOAD_BYTES as u64)));
    }
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("chat-uploads");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建附件目录失败：{e}"))?;
    let safe = sanitize_chat_filename(&name);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("{ts}-{safe}"));
    std::fs::write(&path, &raw).map_err(|e| format!("保存附件失败：{e}"))?;
    Ok(serde_json::json!({
        "name": safe,
        "path": path.to_string_lossy().to_string(),
        "size": raw.len() as u64,
    }))
}

#[tauri::command]
fn save_figure_png(app: AppHandle, name: String, data_base64: String) -> Result<String, String> {
    use base64::Engine as _;
    use std::io::Write as _;

    let buffer = base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .map_err(|e| format!("图片解码失败：{e}"))?;
    if !buffer.starts_with(b"\x89PNG\r\n\x1a\n") || buffer.len() > MAX_CHAT_UPLOAD_BYTES {
        return Err("图片格式或大小无效。".into());
    }

    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建导出目录失败：{e}"))?;
    let name = sanitize_chat_filename(name.trim());
    let stem: String = name.strip_suffix(".png").unwrap_or(&name).chars().take(55).collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!("{stem}-{stamp}.png"));
    let mut file = std::fs::File::create_new(&path).map_err(|e| format!("创建图片失败：{e}"))?;
    if let Err(error) = file.write_all(&buffer) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("保存图片失败：{error}"));
    }
    Ok(path.to_string_lossy().into_owned())
}

fn regular_local_file(path: &str) -> Result<&std::path::Path, String> {
    let file = std::path::Path::new(path);
    if !file.is_absolute() || path.contains('\0') {
        return Err("需要本地文件的绝对路径。".into());
    }
    if !file.is_file() {
        return Err("文件不存在或不是普通文件。".into());
    }
    Ok(file)
}

#[tauri::command]
async fn open_local_file(path: String) -> Result<(), String> {
    let file = regular_local_file(&path)?;
    #[cfg(target_os = "macos")]
    {
        let output = tokio::process::Command::new("/usr/bin/open")
            .arg(file)
            .output()
            .await
            .map_err(|e| format!("打开文件失败：{e}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        crate::log!("open_local_file: /usr/bin/open failed for {}: {}", path, stderr.trim());
        let is_text = file
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "md" | "markdown" | "txt" | "json" | "yaml" | "yml" | "toml" | "csv" | "tsv"
                        | "log" | "xml" | "html" | "css" | "js" | "ts" | "tsx" | "jsx" | "py"
                        | "rs" | "sh" | "sql" | "ini" | "cfg" | "conf" | "tex" | "bib" | "rst"
                )
            })
            .unwrap_or(false);
        if is_text {
            if let Ok(status) = tokio::process::Command::new("/usr/bin/open")
                .args(["-t"])
                .arg(file)
                .status()
                .await
            {
                if status.success() {
                    return Ok(());
                }
            }
        }
        if let Ok(status) = tokio::process::Command::new("/usr/bin/open")
            .args(["-R"])
            .arg(file)
            .status()
            .await
        {
            if status.success() {
                return Ok(());
            }
        }
        return Err("系统无法打开这个文件。".into());
    }
    #[cfg(windows)]
    {
        if path.contains('"') || path.chars().any(char::is_control) {
            return Err("文件路径含有无效字符。".into());
        }
        // Keep the command line fixed. Expand the path once inside quotes with
        // delayed expansion disabled, so filename characters stay literal.
        let status = tokio::process::Command::new("cmd.exe")
            .args(["/d", "/v:off", "/c"])
            .raw_arg(r#"start "" "%FAIRY_LOCAL_FILE%""#)
            .env("FAIRY_LOCAL_FILE", file)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .status()
            .await
            .map_err(|e| format!("打开文件失败：{e}"))?;
        if !status.success() {
            return Err("系统无法打开这个文件。".into());
        }
        return Ok(());
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = file;
        Err("当前系统不支持打开文件。".into())
    }
}

#[tauri::command]
fn usage_summary(app: AppHandle) -> llm::UsageSummary {
    llm::usage_summary(&app.state::<App>().db)
}

#[tauri::command]
async fn wechat_send_file_cmd(app: AppHandle, path: String) -> Result<String, String> {
    wechat::send_file_or_image(&app, regular_local_file(&path)?, None).await
}

/// Say something to Fairy; the reply streams to `on_event`.
#[tauri::command]
async fn main_ask(
    app: AppHandle,
    text: String,
    reply_to: Option<String>,
    voice: Option<bool>,
    images: Option<Vec<String>>,
    files: Option<Vec<ChatFileAttachment>>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let imgs: Vec<String> = images
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.starts_with("data:image/"))
        .take(4)
        .collect();
    let attached = files.unwrap_or_default();
    let file_block = format_chat_files(&attached);
    let mut text = text.trim().to_string();
    if text.is_empty() && !attached.is_empty() {
        text = if attached.len() > 1 { "请看看我发的这些文件".into() } else { "请看看我发的这个文件".into() };
    } else if text.is_empty() && !imgs.is_empty() {
        text = if imgs.len() > 1 { "看看这些图".into() } else { "看看这张图".into() };
    }
    if !file_block.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&file_block);
    }
    if !text.is_empty() {
        let st = app.state::<App>();
        if voice.unwrap_or(false) {
            st.fairy.next_voice.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        *st.fairy.next_images.lock().unwrap() = imgs;
        let input = match reply_to.filter(|id| !id.trim().is_empty()) {
            Some(id) => fairy::Input::UserReply { text, reply_to: id },
            None => fairy::Input::User(text),
        };
        fairy::turn(app, input, Some(on_event)).await;
    }
    Ok(())
}

#[tauri::command]
/// Returns the launcher's x offset inside the window after the change (see `place`).
fn set_panel_mode(app: AppHandle, state: State<App>, mode: String) -> f64 {
    let mode = if mode == "card" { PanelMode::Card } else { PanelMode::Compact };
    let win = panel(&app);
    let anchor = {
        let mut g = state.inner.lock().unwrap();
        g.mode = mode;
        g.anchor.or_else(|| {
            let p = win.outer_position().ok()?;
            let k = uiscale::k(win.scale_factor().unwrap_or(1.0));
            Some((p.x + (g.dx * k).round() as i32, p.y))
        })
    };
    if let Some(anchor) = anchor {
        let dx = place(&win, mode, anchor);
        state.inner.lock().unwrap().dx = dx;
        return dx;
    }
    state.inner.lock().unwrap().dx
}

#[tauri::command]
/// Grow or shrink the Compact window height downward (e.g. for the ↓ history drawer)
/// without ever shifting the window origin.
fn set_compact_height(app: AppHandle, state: State<App>, height: f64) -> f64 {
    let win = panel(&app);
    let anchor = {
        let g = state.inner.lock().unwrap();
        if g.mode != PanelMode::Compact {
            return g.dx;
        }
        g.anchor.or_else(|| {
            let p = win.outer_position().ok()?;
            let k = uiscale::k(win.scale_factor().unwrap_or(1.0));
            Some((p.x + (g.dx * k).round() as i32, p.y))
        })
    };
    if let Some(anchor) = anchor {
        let dx = place_with_height(&win, PanelMode::Compact, anchor, height);
        state.inner.lock().unwrap().dx = dx;
        return dx;
    }
    state.inner.lock().unwrap().dx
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
        g.view = View::Short;
        if idx >= g.history.len() {
            return;
        }
        let mut chosen = g.history.remove(idx);
        chosen.last_active = std::time::Instant::now();
        // Back on screen: like new activity, it moves to the end of the timeline.
        state.timeline.touch_topic(&chosen);
        if let Some(cur) = g.current.take() {
            card_later(app, state, &cur);
            g.archive_short(cur);
        }
        let is_agent = chosen.agent.is_some();
        g.current = Some(chosen);
        g.continued = true;
        g.mode = PanelMode::Card;
        session::save_history(&state.db, g.current.as_ref(), &g.history);
        is_agent
    };
    let _ = agent;
}

#[tauri::command]
fn resume_previous(app: AppHandle, state: State<App>) -> PanelState {
    activate_history_at(&app, &state, 0);
    mark_seen_if_shown(&app, &state);
    state.panel_state()
}

#[tauri::command]
fn open_conversation(app: AppHandle, state: State<App>, id: String) -> PanelState {
    let idx = state.inner.lock().unwrap().history.iter().position(|c| c.id == id);
    if let Some(i) = idx {
        activate_history_at(&app, &state, i);
    } else {
        let mut g = state.inner.lock().unwrap();
        if g.current.as_ref().is_some_and(|c| c.id == id) {
            g.view = View::Short;
            g.mode = PanelMode::Card;
        }
    }
    mark_seen_if_shown(&app, &state);
    state.panel_state()
}

/// Open the conversation a task belongs to (its notice was clicked in the panel).
#[tauri::command]
fn open_task(app: AppHandle, state: State<App>, task_id: String) -> PanelState {
    if let Some(t) = state.tasks.get(&task_id) {
        if state.current_conv_id().as_deref() == Some(t.conv_id.as_str()) {
            let mut g = state.inner.lock().unwrap();
            g.view = View::Short;
            g.mode = PanelMode::Card;
        } else {
            let idx = state.inner.lock().unwrap().history.iter().position(|c| c.id == t.conv_id);
            match idx {
                Some(i) => activate_history_at(&app, &state, i),
                // Its conversation is gone: nothing to open, the notice is done.
                None => {
                    state.tasks.update(&task_id, |t| t.seen = true);
                }
            }
        }
    }
    mark_seen_if_shown(&app, &state);
    presence::refresh(&app);
    state.panel_state()
}

#[tauri::command]
fn delete_conversation(app: AppHandle, state: State<App>, id: String) -> PanelState {
    let attachment_input = {
        let mut g = state.inner.lock().unwrap();
        let input = g.history.iter().chain(g.current.iter()).find(|c| c.id == id)
            .and_then(|c| c.agent.as_ref())
            .and_then(|a| a.mail_source.as_ref().map(|source| (a.workspace.clone(), source.attachment_filename.clone())));
        g.history.retain(|c| c.id != id);
        session::save_history(&state.db, g.current.as_ref(), &g.history);
        input
    };
    for task in state.tasks.in_conv(&id) {
        if task.state.active() {
            stop_task_now(&app, &task.id);
        }
    }
    if let (Some((workspace, filename)), Ok(root)) = (attachment_input, mail::attachment_workspaces(&app)) {
        if workspace.parent() == Some(root.as_path()) && root.symlink_metadata().is_ok_and(|m| m.file_type().is_dir()) {
            mail::remove_task_attachment(&workspace, filename.as_deref());
        }
    }
    state.tasks.delete_conv(&id);
    state.timeline.remove_conv(&id);
    state.memory.forget(&id);
    presence::refresh(&app);
    state.panel_state()
}

#[tauri::command]
fn new_conversation(app: AppHandle, state: State<App>) -> PanelState {
    {
        let mut g = state.inner.lock().unwrap();
        g.view = View::Short;
        if let Some(cur) = g.current.take() {
            card_later(&app, &state, &cur);
            g.archive_short(cur);
        }
        g.continued = false;
        session::save_history(&state.db, None, &g.history);
    }
    state.panel_state()
}

pub(crate) fn mobile_new_short(app: &AppHandle) -> String {
    let state = app.state::<App>();
    let mut g = state.inner.lock().unwrap();
    if let Some(cur) = g.current.take() {
        if cur.worth_keeping() {
            card_later(app, &state, &cur);
            g.archive_short(cur);
        }
    }
    let conv = Conversation::new("mobile");
    let id = conv.id.clone();
    g.current = Some(conv);
    g.continued = false;
    session::save_history(&state.db, g.current.as_ref(), &g.history);
    id
}

pub(crate) fn mobile_delete_short(app: &AppHandle, id: &str) {
    let state = app.state::<App>();
    let attachment_input = {
        let mut g = state.inner.lock().unwrap();
        let input = g.history.iter().chain(g.current.iter()).find(|c| c.id == id)
            .and_then(|c| c.agent.as_ref())
            .and_then(|a| a.mail_source.as_ref().map(|source| (a.workspace.clone(), source.attachment_filename.clone())));
        if g.current.as_ref().is_some_and(|c| c.id == id) {
            g.current = None;
        }
        g.history.retain(|c| c.id != id);
        session::save_history(&state.db, g.current.as_ref(), &g.history);
        input
    };
    for task in state.tasks.in_conv(id) {
        if task.state.active() {
            stop_task_now(app, &task.id);
        }
    }
    if let (Some((workspace, filename)), Ok(root)) = (attachment_input, mail::attachment_workspaces(app)) {
        if workspace.parent() == Some(root.as_path()) && root.symlink_metadata().is_ok_and(|m| m.file_type().is_dir()) {
            mail::remove_task_attachment(&workspace, filename.as_deref());
        }
    }
    state.tasks.delete_conv(id);
    state.timeline.remove_conv(id);
    state.memory.forget(id);
    presence::refresh(app);
}

/// Stop a streaming quick answer (agent tasks are stopped with `stop_task`).
#[tauri::command]
fn stop(app: AppHandle, state: State<App>) {
    let pending = state.inner.lock().unwrap().quick_conv.clone();
    if let Some(t) = pending.and_then(|id| state.tasks.open_for_conv(&id)).filter(Task::is_quick) {
        stop_task_now(&app, &t.id);
    } else {
        state.llm.cancel();
    }
}

pub(crate) fn stop_task_now(app: &AppHandle, task_id: &str) -> bool {
    let st = app.state::<App>();
    if task_id.starts_with("live:") { return live::stop_run(app, task_id); }
    // Esc on the overlay of a running workflow.
    if task_id.starts_with("workflow:") { return st.workflows.stop_run() }
    // Stop Computer Use before dropping its consent receiver.
    st.computer.stop(task_id);
    let Some(updated) = st.tasks.update_active(task_id, |t| {
        t.state = TaskState::Stopped;
        t.approval = None;
        t.error = Some("agent 已停止".into());
        t.ended_ms = Some(tasks::now_ms());
        t.seen = true;
    }) else { return false };
    if updated.is_quick() {
        st.llm.cancel();
    } else {
        st.dsh.stop(&updated.session);
    }
    st.tasks.drop_approval(task_id);
    task_changed(app, &updated);
    true
}

#[tauri::command]
fn stop_task(app: AppHandle, task_id: String) {
    stop_task_now(&app, &task_id);
}

pub(crate) fn steer_task_now(app: &AppHandle, task_id: &str, message: &str) -> Result<bool, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("请输入追加指令".into());
    }
    let state = app.state::<App>();
    if state.tasks.get(task_id).is_some_and(|t| t.is_quick()) {
        return Err("短对话仍在回复，请等回复完成后再发送".into());
    }
    let mut delivered = false;
    let task = state.tasks.update_active(task_id, |task| {
        delivered = if task.session.is_empty() {
            state.computer.answer_ask(task_id, message)
        } else {
            state.dsh.steer(&task.session, message)
        };
        if !delivered {
            queue_interjection(task, message.to_string());
        }
    }).ok_or("任务已结束，请重新发送")?;
    if !delivered {
        task_changed(app, &task);
    }
    Ok(delivered)
}

#[tauri::command]
fn steer_task(app: AppHandle, task_id: String, message: String) -> Result<bool, String> {
    steer_task_now(&app, &task_id, &message)
}

/// The user allowed or refused what a task asked for.
#[tauri::command]
fn answer_approval(app: AppHandle, state: State<App>, task_id: String, allow: bool, rest: Option<bool>) {
    let rest = rest.unwrap_or(false);
    if let Some(t) = state.tasks.answer_scoped(&task_id, allow, rest) {
        log!("task {task_id}: approval {}", if !allow { "refused" } else if rest { "allowed for the rest" } else { "allowed" });
        task_changed(&app, &t);
        if t.origin == "fairy" {
            let _ = app.emit("main:changed", ());
        }
    }
}

#[tauri::command]
fn action_approval_answer(app: AppHandle, msg_id: String, code: String, allow: bool) {
    fairy::answer_action_approval(&app, &msg_id, &code, allow);
}

/// A finished task's notice was waved away without opening it.
#[tauri::command]
fn dismiss_notice(app: AppHandle, state: State<App>, task_id: String) {
    if let Some(t) = state.tasks.update(&task_id, |t| {
        if !t.state.active() {
            t.seen = true;
        }
    }) {
        task_changed(&app, &t);
    }
}

/// Broadcast a task's new state (panel and eye) and let the eye react.
fn task_changed(app: &AppHandle, task: &Task) {
    let _ = app.emit("task:update", task);
    mobile::notify_task_changed(app, task);
    task_summary::notify_task_changed(app, task);
    presence::refresh(app);
}

/// Where an agent turn reports to: its task.
struct TaskSink {
    agent_files: Arc<agent_files::AgentFiles>,
    app: AppHandle,
    task_id: String,
}

impl dsh::TurnSink for TaskSink {
    fn task_id(&self) -> Option<&str> { Some(&self.task_id) }

    fn is_active(&self) -> bool {
        self.app.state::<App>().tasks.get(&self.task_id).is_some_and(|t| t.state.active())
    }

    fn file_added(&self, path: &str) {
        let st = self.app.state::<App>();
        let Some(task) = st.tasks.get(&self.task_id) else { return };
        self.agent_files.record_created(path, &task.workspace);
    }

    fn event(&self, ev: StreamEvent) {
        if !matches!(ev, StreamEvent::Step { .. } | StreamEvent::StepDone { .. } | StreamEvent::Delta { .. } | StreamEvent::Summary { .. } | StreamEvent::Message { .. }) {
            return;
        }
        let st = self.app.state::<App>();
        let refresh_notice = matches!(&ev, StreamEvent::Step { step } if step.is_tool());
        let summary_trigger = matches!(&ev, StreamEvent::Step { .. } | StreamEvent::StepDone { .. });
        let t = st.tasks.update_active(&self.task_id, |t| match ev {
            StreamEvent::Step { step } => t.steps.push(step),
            StreamEvent::StepDone { id, ok, dur_ms, detail } => {
                if let Some(s) = t.steps.iter_mut().find(|s| s.id == id) {
                    s.ok = Some(ok);
                    s.dur_ms = Some(dur_ms);
                    if detail.is_some() {
                        s.detail = detail;
                    }
                }
            }
            StreamEvent::Delta { text } => t.answer.push_str(&text),
            StreamEvent::Summary { text } => t.summary = Some(text),
            StreamEvent::Message { id, role, text } => t.messages.push(tasks::TimelineMessage { id, role, text, step_count: t.steps.len() }),
            _ => {}
        });
        if let Some(t) = t {
            let _ = self.app.emit("task:update", &t);
            mobile::notify_task_changed(&self.app, &t);
            if summary_trigger {
                task_summary::notify_task_changed(&self.app, &t);
            }
            if refresh_notice {
                presence::refresh(&self.app);
            }
        }
    }

    fn approval(&self, action: String, reason: String, detail: String) -> tokio::sync::oneshot::Receiver<bool> {
        let agent_files = self.agent_files.clone();
        // Decided off this call: auto review may ask the model first.
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (app, task_id) = (self.app.clone(), self.task_id.clone());
        tauri::async_runtime::spawn(async move {
            let st = app.state::<App>();
            let Some(task) = st.tasks.get(&task_id).filter(|t| t.state.active()) else { return };
            if task.mail_source.is_some() {
                let _ = tx.send(false);
                return;
            }
            // Blanket permission never overrides a destructive command, but deleting
            // a file this agent created (and you have not changed) does not need asking.
            let risk = autoreview::destructive(&detail, &action);
            let our_delete = risk == Some("删除文件")
                && agent_files.allows_deletion(&task.workspace, &detail);
            let granted = if our_delete {
                Some("删除的是 agent 生成且未改动的文件".to_string())
            } else if risk.is_some() {
                None
            } else if st.tasks.allowed_rest(&task.conv_id) {
                Some("你已授权这件事后面都允许".to_string())
            } else if st.cfg.approvals == "smart" {
                match autoreview::review(&st.llm, &st.cfg, &task.question, &task.workspace, &action, &reason, &detail).await {
                    autoreview::Verdict::Allow(why) => Some(format!("自动审批放行（{why}）")),
                    autoreview::Verdict::Ask(why) => {
                        log!("task {task_id}: auto review asks the user: {why}");
                        None
                    }
                }
            } else {
                None
            };
            if let Some(note) = granted {
                log!("task {task_id}: auto-allowed: {action} — {note}");
                if let Some(t) = st.tasks.update_active(&task_id, |t| {
                    t.steps.push(tasks::Step {
                        id: format!("auto-{}", tasks::now_ms()),
                        kind: "note".into(),
                        text: "已批准此操作。".into(),
                        step_type: None,
                        detail: None,
                        ok: Some(true),
                        dur_ms: None,
                        at_ms: tasks::now_ms().saturating_sub(t.started_ms),
                    });
                }) {
                    task_changed(&app, &t);
                    let _ = tx.send(true);
                }
                return;
            }
            let reason = risk.map_or(reason.clone(), |kind| format!("{kind}，需要单独确认。{reason}"));
            let (t, user) = st.tasks.ask(&task_id, tasks::Approval { action: action.clone(), reason });
            if let Some(t) = t {
                task_changed(&app, &t);
                if t.origin == "fairy" {
                    let reason = t.approval.as_ref().map(|a| a.reason.clone()).unwrap_or_default();
                    fairy::task_wants_approval(&app, &t, &action, &reason);
                }
            }
            // The user's answer (a stop drops it: the agent sees "cancelled").
            if let Ok(allow) = user.await {
                let _ = tx.send(allow);
            }
        });
        rx
    }
}

/// Tasks the app quit in the middle of (the laptop shut down, the app was closed) are
/// picked up again a little after startup: one more turn in the same conversation,
/// told what it was doing and what it already did, to check where it got to and go on.
/// Not when the interruption is old (`RESUME_WITHIN_MS`) or it was already picked up
/// `MAX_RESUMES` times (a task that brings the app down must not loop). Over
/// `MAX_RUNNING`, the rest wait for a place (dsh.rs). Fairy hears about its own.
const RESUME_WITHIN_MS: u64 = 3 * 24 * 3600 * 1000;
const MAX_RESUMES: u32 = 2;

pub fn resume_text(t: &Task, why: &str) -> String {
    let mut s = format!("【接着做被打断的任务】你之前在做下面这件事，做到一半时{why}，任务被打断。\n\n原来的任务：\n");
    s += t.question.trim();
    let done: Vec<_> = t.steps.iter().filter(|step| step.is_tool()).collect();
    if done.is_empty() {
        s += "\n\n被打断前还没做任何操作。";
    } else {
        s += "\n\n被打断前已经做过的操作（最后一步可能没做完）：\n";
        let skip = done.len().saturating_sub(20);
        if skip > 0 {
            s += &format!("- （更早的 {skip} 步略）\n");
        }
        for step in &done[skip..] {
            let detail = match step.step_type.as_deref() {
                Some("command" | "file") => step.detail.as_deref().unwrap_or(&step.text),
                _ => &step.text,
            };
            let excerpt: String = detail.chars().take(240).collect();
            s += &format!("- {excerpt}\n");
        }
    }
    s += "\n先检查实际做到了哪一步（文件在不在、内容对不对、改动有没有生效），已经生效的、有副作用的操作不要重做；\
然后从断的地方接着把原来的任务做完，按原来的要求汇报（汇报里说一句中途被打断过、是接着做完的）。";
    s
}

/// Which interrupted tasks to pick up again (the rest stay failed).
pub fn should_resume(t: &Task, now_ms: u64) -> bool {
    let last = t.started_ms + t.steps.last().map(|s| s.at_ms).unwrap_or(0);
    t.error.as_deref() == Some(tasks::INTERRUPTED) && t.resumes < MAX_RESUMES && now_ms.saturating_sub(last) <= RESUME_WITHIN_MS
}

/// A turn that failed because the computer slept in the middle of it (wake.rs): one
/// more turn, told to go on from where it was, after the network is back. Returns
/// whether it was picked up (otherwise it fails as usual).
fn resume_after_sleep(app: &AppHandle, task_id: &str, session: &AgentSession, message: &str) -> bool {
    let st = app.state::<App>();
    let Some(t) = st.tasks.get(task_id) else { return false };
    if !wake::broke(t.started_ms, tasks::now_ms()) || t.resumes >= MAX_RESUMES {
        return false;
    }
    log!("task {task_id}: failed after a sleep ({message}); picking it up again");
    let Some(t) = st.tasks.resume(task_id) else { return false };
    task_changed(app, &t);
    let text = resume_text(&t, "电脑睡眠了（合上了盖子）");
    let question = if t.question.trim().is_empty() { "（电脑睡眠醒来后，接着做被打断的任务）".into() } else { t.question.clone() };
    let (app, session) = (app.clone(), session.clone());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(if cfg!(debug_assertions) { 1 } else { 15 })).await;
        run_task(app, t.id, session, text, Vec::new(), question, None, Vec::new()).await;
    });
    true
}

fn resume_interrupted(app: &AppHandle) {
    let st = app.state::<App>();
    let list = st.tasks.take_interrupted();
    if list.is_empty() {
        return;
    }
    let now = tasks::now_ms();
    let session_of = |conv_id: &str| {
        let g = st.inner.lock().unwrap();
        g.history.iter().chain(g.current.iter()).find(|c| c.id == conv_id).and_then(|c| c.agent.clone())
    };
    let mut go: Vec<(Task, AgentSession)> = Vec::new();
    let mut left: Vec<Task> = Vec::new();
    for t in list {
        match session_of(&t.conv_id).filter(|_| should_resume(&t, now)) {
            Some(s) => go.push((t, s)),
            None => left.push(t),
        }
    }
    log!("resume: {} interrupted task(s) to pick up, {} left failed", go.len(), left.len());
    let fairy_go: Vec<Task> = go.iter().map(|(t, _)| t.clone()).filter(|t| t.origin == "fairy").collect();
    let fairy_left: Vec<Task> = left.into_iter().filter(|t| t.origin == "fairy").collect();
    fairy::tasks_interrupted(app, &fairy_go, &fairy_left);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Give the network a moment after a boot or wake.
        tokio::time::sleep(std::time::Duration::from_secs(if cfg!(debug_assertions) { 2 } else { 8 })).await;
        for (t, session) in go {
            let st = app.state::<App>();
            let Some(t) = st.tasks.resume(&t.id) else { continue };
            log!("resume: task {} ({}), time {}", t.id, if t.title.is_empty() { &t.question } else { &t.title }, t.resumes);
            task_changed(&app, &t);
            let text = resume_text(&t, "电脑关机或应用退出了");
            let question = if t.question.trim().is_empty() { "（应用重启后，接着做被打断的任务）".into() } else { t.question.clone() };
            // More than MAX_RUNNING: the runtime queues the rest.
            tauri::async_runtime::spawn(run_task(app.clone(), t.id.clone(), session, text, Vec::new(), question, None, Vec::new()));
        }
    });
}

fn merge_task_steps(mut existing: Vec<tasks::Step>, incoming: Vec<tasks::Step>) -> Vec<tasks::Step> {
    for step in incoming {
        if let Some(pos) = existing.iter().position(|s| s.id == step.id) {
            existing[pos] = step;
        } else {
            existing.push(step);
        }
    }
    existing
}

/// Put a stopped/failed short-chat task back to Running with a new user follow-up,
/// keep its existing steps/messages, and continue the same Codex thread.
pub(crate) fn resume_task_now(app: &AppHandle, task_id: &str, message: &str) -> Result<(), String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("请输入内容".into());
    }
    let st = app.state::<App>();
    let Some(task) = st.tasks.get(task_id) else { return Err("任务不存在".into()); };
    if task.state.active() {
        return Err("任务仍在运行".into());
    }
    if task.state != TaskState::Stopped && task.state != TaskState::Failed {
        return Err("这个任务已经完成，无法继续".into());
    }
    let session = {
        let g = st.inner.lock().unwrap();
        let conv = g.current.iter().chain(g.history.iter()).find(|c| c.id == task.conv_id);
        conv.and_then(|c| c.agent.clone())
    }.ok_or("当前对话没有可继续的 agent 会话")?;

    let has_thread = st.dsh.has_thread(&session.id);
    let prompt = if has_thread {
        format!("（接着刚才被用户暂停的任务继续，不要从头重来）\n\n{}", message)
    } else {
        let mut s = String::from("【继续被用户暂停的任务】\n");
        s += &format!("原任务：{}\n", task.question.trim());
        if !task.messages.is_empty() {
            s += "\n之前已经发生的内容：\n";
            let recent: Vec<_> = task.messages.iter().filter(|m| !m.id.starts_with("queued-steer-")).collect();
            for m in recent.iter().skip(recent.len().saturating_sub(12)) {
                let who = if m.role == "user" { "用户" } else { "助手" };
                s += &format!("- {who}：{}\n", m.text.chars().take(400).collect::<String>());
            }
        }
        if !task.steps.is_empty() {
            s += "\n已经执行过的步骤（不要重复）：\n";
            for step in task.steps.iter().skip(task.steps.len().saturating_sub(20)) {
                s += &format!("- {}\n", step.text.chars().take(200).collect::<String>());
            }
        }
        s += &format!("\n用户补充：\n{}\n\n请从已经完成的部分接着做，不要从头重来。", message);
        s
    };

    let updated = st.tasks.update(task_id, |t| {
        t.state = TaskState::Running;
        t.error = None;
        t.ended_ms = None;
        t.answer.clear();
        t.seen = false;
        t.settled = false;
        let step_count = t.steps.len();
        t.messages.push(tasks::TimelineMessage {
            id: format!("resume-user-{}", step_count),
            role: "user".into(),
            text: message.to_string(),
            step_count,
        });
    }).ok_or("任务不存在")?;
    task_changed(app, &updated);
    let app_clone = app.clone();
    let task_id = task_id.to_string();
    let question = task.question.clone();
    tauri::async_runtime::spawn(async move {
        run_task(app_clone, task_id, session, prompt, Vec::new(), question, None, Vec::new()).await;
    });
    Ok(())
}

/// Run an agent turn in the background and settle it: the answer becomes a turn of
/// its conversation (wherever that conversation is now), the task records the outcome.
#[allow(clippy::too_many_arguments)]
async fn run_task(
    app: AppHandle,
    task_id: String,
    session: AgentSession,
    text: String,
    images: Vec<context::screen::Screenshot>,
    question: String,
    context: Option<Snapshot>,
    mut ops: Vec<MemoryOp>,
) {
    let st = app.state::<App>();
    let Some(mut task) = st.tasks.get(&task_id).filter(|t| t.state.active()) else { return };
    if task.mail_source.is_none() && session.mail_source.is_some() {
        let Some(updated) = st.tasks.update_active(&task_id, |t| t.mail_source = session.mail_source.clone()) else { return };
        task = updated;
    }
    let sink = TaskSink {
        agent_files: Default::default(),
        app: app.clone(),
        task_id: task_id.clone(),
    };
    // Attachment content must not trigger automatic sandbox escalation.
    let mut cfg = st.turn_cfg.lock().unwrap().clone();
    if task.mail_source.is_some() {
        cfg.approvals = "ask".into();
    }
    let cfg = &cfg;
    // Agent turns run on the official Codex app-server: on the user's ChatGPT plan when
    // Fairy is signed in with ChatGPT (chatgpt.rs), else with the agent slot's API key
    // (any provider that speaks the Responses API).
    let codex_text = text.clone();
    let codex = async {
        let route = cfg.route_for_slot("agent");
        let key_auth = || (!route.api_key.trim().is_empty()).then(|| dsh::CodexAuth::Provider {
            base_url: route.base_url.clone(),
            api_key: route.api_key.clone(),
            model: cfg.agent_model.clone(),
            use_proxy: route.use_proxy,
        });
        let run = |auth: dsh::CodexAuth, text: String| st.dsh.run_codex_turn(cfg, &session.id, &session.workspace, text, &images, &sink, auth);
        if !st.chatgpt.ready() {
            return match key_auth() {
                Some(auth) => run(auth, codex_text).await,
                None => Err("后台任务还没配置：用 ChatGPT 账号登录（chatgpt_setup），或在 /key agent 填一个 API Key".into()),
            };
        }
        let token = match st.chatgpt.access_token(&chatgpt::http(cfg)).await {
            Ok(t) => t,
            Err(e) => match key_auth() {
                Some(auth) => {
                    log!("task {task_id}: ChatGPT unavailable ({e}); using the API key");
                    return run(auth, codex_text).await;
                }
                None => return Err(format!("ChatGPT 登录：{e}")),
            },
        };
        let result = run(dsh::CodexAuth::ChatGpt { token, model: st.chatgpt.active_codex_model(cfg), effort: st.chatgpt.active_codex_effort(cfg) }, codex_text.clone()).await;
        match (result, key_auth()) {
            // The plan's usage ran out: the same thread goes on with the API key.
            (Err(e), Some(auth)) if cfg.agent_fallback_key && dsh::plan_exhausted(&e) => {
                log!("task {task_id}: ChatGPT plan usage ran out; continuing with the API key");
                dsh::TurnSink::event(&sink, StreamEvent::Step { step: tasks::Step {
                    id: format!("fallback-{}", tasks::now_ms()), kind: "note".into(),
                    text: "ChatGPT 套餐额度用完了，改用 API Key 接着做".into(), ok: None, at_ms: 0, dur_ms: None,
                    step_type: None, detail: None,
                } });
                run(auth, codex_text).await
            }
            (result, _) => result,
        }
    };
    // Dev builds under the mail evaluation: a fake agent that only records what it was
    // asked (evaldrive.rs), so scripted tests never act on the machine.
    #[cfg(debug_assertions)]
    let result = match evaldrive::fake_task(&text).await {
        Some(r) => r,
        None => codex.await,
    };
    #[cfg(not(debug_assertions))]
    let result = codex.await;
    // If the user already stopped this task while it was queued or finishing, keep it Stopped.
    if st.tasks.get(&task_id).is_some_and(|t| t.state == TaskState::Stopped) {
        return;
    }
    let conv_id = st.tasks.get(&task_id).map(|t| t.conv_id).unwrap_or_default();
    let viewing = viewing(&app, &conv_id);
    let task = match result {
        Ok(dsh::TurnResult { answer, steps, remembered }) => {
            let ended_ms = tasks::now_ms();
            // At most one fact per agent turn, and none from Fairy's helpers (they never
            // hear the user directly).
            let can_remember = task.origin != "fairy" && task.mail_source.is_none();
            for fact in remembered.into_iter().take(usize::from(can_remember)) {
                if let Some(fact) = st.memory.remember(&fact, None, None) {
                    ops.push(MemoryOp { kind: "remember".into(), text: fact });
                }
            }
            let turn_messages: Vec<_> = st.tasks.get(&task_id).map(|t| t.messages.clone()).unwrap_or_default()
                .into_iter().filter(|m| !m.id.starts_with("queued-steer-")).collect();
            let existing_steps = st.tasks.get(&task_id).map(|t| t.steps.clone()).unwrap_or_default();
            let merged_steps = merge_task_steps(existing_steps, steps.clone());
            let settled = {
                let mut g = st.inner.lock().unwrap();
                let turn = Turn {
                    question,
                    answer: answer.clone(),
                    model: cfg.agent_model.clone(),
                    context,
                    steps: merged_steps.clone(),
                    messages: turn_messages,
                    started_ms: Some(task.started_ms),
                    dur_ms: Some(ended_ms.saturating_sub(task.started_ms)),
                    screen: !images.is_empty(),
                    memory: ops.clone(),
                };
                let in_history = g.current.as_ref().is_none_or(|c| c.id != conv_id);
                let conv = match g.current.as_mut().filter(|c| c.id == conv_id) {
                    Some(c) => Some(c),
                    None => g.history.iter_mut().find(|c| c.id == conv_id),
                };
                let found = match conv {
                    Some(c) => {
                        c.push(turn);
                        st.timeline.touch_topic(c);
                        // Already archived (the user moved on): card it now, as archiving would have.
                        if in_history {
                            card_later(&app, &st, c);
                        }
                        true
                    }
                    None => false,
                };
                session::save_history(&st.db, g.current.as_ref(), &g.history);
                found
            };
            if settled {
                tauri::async_runtime::spawn(compact_conversation_later(app.clone(), conv_id.clone(), false));
            }
            log!("task {task_id}: done, {} steps", merged_steps.len());
            st.tasks.update_active(&task_id, |t| {
                t.state = TaskState::Done;
                t.answer = answer;
                t.steps = merged_steps;
                t.memory = ops;
                t.approval = None;
                t.ended_ms = Some(ended_ms);
                t.settled = settled;
                // Fairy reports on its own tasks in the main conversation.
                t.seen = viewing || t.origin == "fairy";
            })
        }
        Err(message) if message != "agent 已停止" && resume_after_sleep(&app, &task_id, &session, &message) => {
            let _ = app.emit("conv:changed", &conv_id);
            return;
        }
        Err(message) => {
            log!("task {task_id}: {message}");
            let stopped = message == "agent 已停止";
            st.tasks.update_active(&task_id, |t| {
                t.state = if stopped { TaskState::Stopped } else { TaskState::Failed };
                t.error = Some(message);
                t.approval = None;
                t.ended_ms = Some(tasks::now_ms());
                // Stopping is the user's own doing: nothing to tell them.
                t.seen = viewing || stopped || t.origin == "fairy";
            })
        }
    };
    if let Some(t) = task {
        task_changed(&app, &t);
        if t.origin == "fairy" {
            fairy::task_ended(&app, &t);
        } else {
            continue_queued_task(&app, &t, &session);
        }
    }
    let _ = app.emit("conv:changed", &conv_id);
}

#[tauri::command]
async fn compact_context(app: AppHandle, conv_id: Option<String>) -> Result<String, String> {
    let result = match conv_id {
        Some(id) => compact_conversation_later(app, id, true).await?,
        None => fairy::compact_now(&app).await?,
    };
    Ok(match result {
        Compaction::Applied => "已压缩上下文",
        Compaction::NoChange => "当前上下文较短，无需压缩",
    }.into())
}

async fn compact_conversation_later(app: AppHandle, conv_id: String, force: bool) -> Result<Compaction, String> {
    struct InFlight<'a>(&'a App, &'a str);

    impl Drop for InFlight<'_> {
        fn drop(&mut self) {
            self.0.compacting_conversations.lock().unwrap().remove(self.1);
            self.0.short_compaction_finished.notify_waiters();
        }
    }

    let st = app.state::<App>();
    let _in_flight = loop {
        let finished = st.short_compaction_finished.notified();
        if st.compacting_conversations.lock().unwrap().insert(conv_id.clone()) {
            break InFlight(&st, &conv_id);
        }
        finished.await;
    };
    let (previous, end, summary, records) = {
        let g = st.inner.lock().unwrap();
        let Some(conv) = g.current.iter().chain(&g.history).find(|c| c.id == conv_id) else {
            return Ok(Compaction::NoChange);
        };
        if force && conv.has_mail_attachment() {
            return Err("含邮件内容的对话无法压缩".into());
        }
        let Some(range) = conv.compaction_range(force) else { return Ok(Compaction::NoChange) };
        (conv.summarized_turns, range.end, conv.summary.clone(), conv.compaction_records(range))
    };
    let summary = session::merge_summary(&st.llm, &st.cfg, summary, &records, 800).await
        .inspect_err(|error| log!("short chat {conv_id}: compaction failed: {error}"))?;

    let mut g = st.inner.lock().unwrap();
    let Some(conv) = g.short_mut(&conv_id) else { return Ok(Compaction::NoChange) };
    if conv.summarized_turns != previous || end > conv.turns.len() || conv.has_mail_attachment() {
        return Ok(Compaction::NoChange);
    }
    conv.summary = summary;
    conv.summarized_turns = end;
    session::save_history(&st.db, g.current.as_ref(), &g.history);
    log!("short chat {conv_id}: summary now covers {end} turns");
    Ok(Compaction::Applied)
}

impl Inner {
    fn card_on_screen(&self) -> bool {
        self.mode == PanelMode::Card && !self.docked && self.dock_pending.is_none() && self.hide_pending.is_none()
    }

    fn short_on_screen(&self) -> Option<&str> {
        if !self.card_on_screen() || self.view != View::Short { return None; }
        self.current.as_ref().map(|c| c.id.as_str())
    }

    fn short_mut(&mut self, id: &str) -> Option<&mut Conversation> {
        self.current.iter_mut().chain(&mut self.history).find(|c| c.id == id)
    }

    fn archive_short(&mut self, conversation: Conversation) {
        if !conversation.worth_keeping() && self.quick_conv.as_deref() == Some(&conversation.id) {
            self.history.insert(0, conversation);
        } else {
            session::archive(&mut self.history, conversation);
        }
    }
}

fn fallback_title(question: &str) -> String {
    question.trim().lines().next().unwrap_or_default().chars().take(40).collect()
}

async fn name_short_conversation(app: AppHandle, cfg: Config, conv_id: String, question: String) {
    let state = app.state::<App>();
    let fallback = fallback_title(&question);
    let Some(title) = session::short_title(&state.llm, &cfg, &question).await else { return };
    let task = {
        let mut inner = state.inner.lock().unwrap();
        let Some(conv) = inner.short_mut(&conv_id).filter(|conv| conv.title.as_deref() == Some(fallback.as_str())) else { return };
        conv.title = Some(title.clone());
        session::save_history(&state.db, inner.current.as_ref(), &inner.history);
        state.tasks.open_for_conv(&conv_id).and_then(|task| state.tasks.update(&task.id, |task| task.title = title))
    };
    if let Some(task) = task {
        task_changed(&app, &task);
    }
    let _ = app.emit("conv:changed", &conv_id);
}

fn create_short_task(state: &App, conv_id: &str, session: &AgentSession, question: &str, model: &str, title: &str, memory: &[MemoryOp], started_ms: u64) -> Task {
    let workspace = session.workspace.to_string_lossy();
    let task = state.tasks.create(conv_id, question, &workspace, model);
    state.tasks.update(&task.id, |task| {
        task.session = session.id.clone();
        task.title = title.to_string();
        task.memory = memory.to_vec();
        task.started_ms = started_ms;
    }).unwrap_or(task)
}

fn queue_interjection(task: &mut Task, message: String) {
    task.messages.push(tasks::TimelineMessage {
        id: format!("queued-steer-{}", task.steps.len()),
        role: "user".into(),
        text: message.clone(),
        step_count: task.steps.len(),
    });
    task.queued.push(message);
}

fn continue_queued_task(app: &AppHandle, task: &Task, session: &AgentSession) {
    if task.state != TaskState::Done || task.queued.is_empty() {
        return;
    }
    let state = app.state::<App>();
    let question = task.queued.join("\n\n");
    let next = {
        let mut inner = state.inner.lock().unwrap();
        let Some(conv) = inner.short_mut(&task.conv_id) else { return };
        let title = conv.title.as_deref().unwrap_or(&task.title);
        let next = create_short_task(&state, &task.conv_id, session, &question, &task.model, title, &[], tasks::now_ms());
        state.tasks.update(&task.id, |task| task.queued.clear());
        next
    };
    task_changed(app, &next);
    tauri::async_runtime::spawn(run_task(app.clone(), next.id, session.clone(), question.clone(), Vec::new(), question, None, Vec::new()));
}

#[tauri::command]
async fn ask(
    app: AppHandle,
    _state: State<'_, App>,
    question: String,
    deep: bool,
    include_context: bool,
    attach_screen: bool,
    voice: Option<bool>,
    images: Option<Vec<String>>,
    files: Option<Vec<ChatFileAttachment>>,
    started_ms: Option<u64>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    ask_short(app, None, question, deep, include_context, attach_screen, voice, images, files, started_ms, false, on_event).await
}

pub(crate) async fn ask_short(
    app: AppHandle,
    target_conv_id: Option<String>,
    question: String,
    deep: bool,
    include_context: bool,
    attach_screen: bool,
    voice: Option<bool>,
    images: Option<Vec<String>>,
    files: Option<Vec<ChatFileAttachment>>,
    started_ms: Option<u64>,
    from_mobile: bool,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let state = app.state::<App>();
    let cfg = state.turn_cfg.lock().unwrap().clone();
    let started_ms = started_ms.unwrap_or_else(tasks::now_ms);
    let pasted_images: Vec<String> = images
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.starts_with("data:image/"))
        .take(4)
        .collect();
    let file_block = format_chat_files(&files.unwrap_or_default());
    let question = if file_block.is_empty() {
        question
    } else if question.trim().is_empty() {
        format!("请看看我发的这个文件\n\n{file_block}")
    } else {
        format!("{}\n\n{file_block}", question.trim())
    };
    // Short chats run on the agent's model (Codex's on the ChatGPT plan): smart enough,
    // and the main model when asked to think deeply.
    let (slot, model, effort) = if deep {
        (llm::Slot::Deep, cfg.deep_model().to_string(), cfg.deep_effort.clone())
    } else {
        (llm::Slot::Agent, cfg.agent_model.clone(), cfg.agent_effort.clone())
    };
    // "/task" always goes to the agent.
    let forced = question.trim_start().strip_prefix('/').map(|q| q.trim().to_string());
    let question = forced.clone().unwrap_or(question);
    let profile = state.memory.profile();
    let interest_hint = chat_interests(&state, &question);
    let (conv_id, messages, context, sticky, screen, workspace, needs_title) = {
        let mut g = state.inner.lock().unwrap();
        if g.quick_conv.is_some() {
            return Err("上一条消息仍在回复中".into());
        }
        let snap = g.snapshot.clone();
        let screen = g.screen.clone();
        if let Some(target_id) = target_conv_id.as_deref() {
            let is_cur = g.current.as_ref().is_some_and(|c| c.id == target_id);
            if !is_cur {
                if let Some(pos) = g.history.iter().position(|c| c.id == target_id) {
                    let chosen = g.history.remove(pos);
                    if let Some(prev) = g.current.replace(chosen) {
                        if prev.worth_keeping() {
                            g.archive_short(prev);
                        }
                    }
                } else {
                    if let Some(prev) = g.current.take() {
                        if prev.worth_keeping() {
                            g.archive_short(prev);
                        }
                    }
                    let mut created = Conversation::new("mobile");
                    created.id = target_id.to_string();
                    g.current = Some(created);
                }
            }
        }
        let conv = g.current.get_or_insert_with(|| Conversation::new(snap.app_key()));
        if conv.turns.is_empty() && conv.recent.is_none() {
            let mut recent = state.timeline.recent_block(&conv.id, 5);
            if cfg.companion {
                let act = state.companion.recent_activity_block();
                if !act.is_empty() {
                    if !recent.is_empty() {
                        recent.push_str("\n\n");
                    }
                    recent.push_str(&act);
                }
            }
            conv.recent = Some(recent);
        }
        let context = conv.context_for_next(&snap, include_context);
        let workspace = conv.workspace().unwrap_or(snap.workspace.clone());
        let mut messages = conv.messages_with(&question, context.as_ref(), &profile);
        if let Some(hint) = interest_hint { messages.insert(1, hint); }
        // The time goes with this question only (history stays the same: the prefix cache keeps hitting).
        if let Some(last) = messages.last_mut() {
            let text = last["content"].as_str().unwrap_or_default().to_string();
            let note = if voice.unwrap_or(false) { format!("{}\n", voice::NOTE) } else { String::new() };
            last["content"] = json!(format!("（现在是 {}；凌晨说的“明天”一般指天亮后的今天）\n{note}{text}", schedule::fmt(schedule::now())));
        }
        let needs_title = conv.turns.is_empty() && conv.agent.is_none() && conv.title.is_none() && !question.trim().is_empty();
        if needs_title {
            conv.title = Some(fallback_title(&question));
        }
        let result = (conv.id.clone(), messages, context, conv.agent.is_some(), screen, workspace, needs_title);
        g.quick_conv = Some(result.0.clone());
        result
    };
    struct QuickTurn<'a>(&'a App);
    impl Drop for QuickTurn<'_> {
        fn drop(&mut self) {
            let mut g = self.0.inner.lock().unwrap();
            if let Some(id) = g.quick_conv.take() {
                g.history.retain(|c| c.id != id || c.worth_keeping());
            }
        }
    }
    let _turn = QuickTurn(&state);
    // Register before the first network await. The dock, history and the panel
    // must be able to find this turn even before routing decides to delegate.
    struct PendingReply<'a> {
        app: &'a AppHandle,
        state: &'a App,
        id: Option<String>,
    }
    impl Drop for PendingReply<'_> {
        fn drop(&mut self) {
            // Early return (empty response, stream failure, decoding error).
            // A deliberate Stop has already marked the row inactive.
            let Some(id) = &self.id else { return };
            let shown = self.state.tasks.get(id).is_some_and(|t| viewing(self.app, &t.conv_id));
            if let Some(t) = self.state.tasks.update_active(id, |t| {
                t.state = TaskState::Failed;
                t.error = Some("本次回复未完成，请重新发送".into());
                t.ended_ms = Some(tasks::now_ms());
                t.seen = shown;
            }) {
                task_changed(self.app, &t);
            }
        }
    }
    let mut pending = PendingReply { app: &app, state: &state, id: None };
    if !sticky && forced.is_none() {
        if state.tasks.running_in_conv(&conv_id) {
            return Err("上一条消息仍在回复中".into());
        }
        let t = state.tasks.start_quick(&conv_id, &question, &workspace, &model, started_ms);
        pending.id = Some(t.id.clone());
        {
            let g = state.inner.lock().unwrap();
            session::save_history(&state.db, g.current.as_ref(), &g.history);
        }
        task_changed(&app, &t);
    }
    if needs_title {
        tauri::async_runtime::spawn(name_short_conversation(app.clone(), cfg.clone(), conv_id.clone(), question.clone()));
    }
    // Facts that may bear on the question go with it (local search, no model call).
    let mut messages = messages;
    let related = facts::block(&state.memory.related_facts(&question, facts::RELATED));
    if let (false, Some(last)) = (related.is_empty(), messages.last_mut()) {
        let text = last["content"].as_str().unwrap_or_default().to_string();
        last["content"] = json!(format!("{text}\n\n{related}"));
    }
    if from_mobile {
        if let Some(last) = messages.last_mut() {
            let text = last["content"].as_str().unwrap_or_default().to_string();
            last["content"] = json!(format!("{text}\n\n{}", crate::mobile::short_quick_note(&conv_id)));
        }
    }
    // The user attached the screenshot by hand; otherwise the model may ask for it.
    let mut attach = attach_screen && screen.is_some();
    log!("ask: model={model} deep={deep} context_attached={} question_chars={} sticky_agent={sticky} forced={}",
        context.is_some(), question.chars().count(), forced.is_some());

    // Quick path, with the routing tool on offer when agent mode is configured.
    let mut task = forced.clone().unwrap_or_default();
    // Memory used this turn, and what recall found (passed on if the agent takes over).
    let mut ops: Vec<MemoryOp> = Vec::new();
    let mut recalled = String::new();
    if !sticky && forced.is_none() {
        let started = std::time::Instant::now();
        let can_delegate = dsh::codex_available();
        // Tool round trips within this turn (memory calls and their results).
        let mut extra: Vec<Value> = Vec::new();
        // Text the model streamed before calling tools; part of the shown answer.
        let mut said = String::new();
        let mut rounds = 0;
        enum Quick {
            Answer(String),
            Delegate(String),
            Failed,
        }
        let outcome = loop {
            let mut msgs = messages.clone();
            for url in &pasted_images {
                session::attach_image(&mut msgs, url);
            }
            if let (true, Some(s)) = (attach, &screen) {
                session::attach_image(&mut msgs, &s.data_url());
            }
            msgs.extend(extra.iter().cloned());
            let tools = llm::quick_tools(can_delegate, !attach && screen.is_some() && pasted_images.is_empty(), rounds < MAX_MEMORY_ROUNDS);
            match state.llm.stream_slot(&cfg, slot, &effort, msgs, tools, &on_event).await {
                Outcome::Answer(a) => break Quick::Answer(a),
                Outcome::Failed => break Quick::Failed,
                Outcome::Tools { calls, content, reasoning, response_items } => {
                    if let Some(d) = calls.iter().find(|c| c.name == "delegate_to_agent") {
                        break Quick::Delegate(d.json()["task"].as_str().unwrap_or_default().trim().to_string());
                    }
                    if calls.iter().any(|c| c.name == "look_at_screen") && screen.is_some() && !attach && pasted_images.is_empty() {
                        log!("ask: model asked to look at the screen after {:?}", started.elapsed());
                        let _ = on_event.send(StreamEvent::Look);
                        attach = true;
                        continue;
                    }
                    if !content.trim().is_empty() {
                        said += &content;
                        said += "\n\n";
                        let _ = on_event.send(StreamEvent::Delta { text: "\n\n".into() });
                    }
                    extra.push(llm::tool_call_message_with_items(&calls, &content, &reasoning, &response_items));
                    for c in &calls {
                        let (result, op) = if c.name == "remind" {
                            let r = fairy::run_schedule_tool(&state, "remind", &c.json(), "user");
                            (r.clone(), Some(MemoryOp { kind: "remember".into(), text: format!("提醒：{r}") }).filter(|_| r.starts_with("已安排")))
                        } else if c.name == "read_file" {
                            let args = c.json();
                            let r = tokio::task::spawn_blocking(move || crate::kit::reader::read_file(&args))
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()))
                                .unwrap_or_else(|e| e);
                            (r, None)
                        } else if c.name == "web_fetch" {
                            let r = crate::web::run(&state, "web_fetch", &c.json()).await;
                            (r, None)
                        } else {
                            memory_for_chat(&state, c, &workspace)
                        };
                        if c.name == "recall" {
                            recalled += &result;
                            recalled.push('\n');
                        }
                        if let Some(op) = op {
                            let _ = on_event.send(StreamEvent::Memory { op: op.clone() });
                            ops.push(op);
                        }
                        extra.push(json!({"role": "tool", "tool_call_id": c.id, "content": result}));
                    }
                    rounds += 1;
                }
            }
        };
        match outcome {
            Quick::Answer(answer) => {
                let answer = format!("{said}{answer}");
                log!("ask done in {:?}: answer_chars={} memory_ops={}", started.elapsed(), answer.chars().count(), ops.len());
                if !answer.trim().is_empty() {
                    let shown = viewing(&app, &conv_id);
                    let mut g = state.inner.lock().unwrap();
                    let in_history = g.current.as_ref().is_none_or(|c| c.id != conv_id);
                    let Some(id) = pending.id.take() else { return Ok(()) };
                    let Some(finished) = state.tasks.update_active(&id, |t| {
                        t.state = TaskState::Done;
                        t.answer = answer.clone();
                        t.memory = ops.clone();
                        t.settled = true;
                        t.ended_ms = Some(tasks::now_ms());
                        t.seen = shown;
                    }) else { return Ok(()) };
                    if let Some(conv) = g.short_mut(&conv_id) {
                        conv.push(Turn { question, answer, model, context, steps: Vec::new(), messages: Vec::new(), started_ms: Some(started_ms), dur_ms: None, screen: attach || !pasted_images.is_empty(), memory: ops });
                        state.timeline.touch_topic(conv);
                        if in_history {
                            card_later(&app, &state, conv);
                        }
                    }
                    session::save_history(&state.db, g.current.as_ref(), &g.history);
                    drop(g);
                    task_changed(&app, &finished);
                    tauri::async_runtime::spawn(compact_conversation_later(app.clone(), conv_id.clone(), false));
                    let _ = app.emit("conv:changed", &conv_id);
                    mobile::notify_short_changed(&app, &conv_id);
                }
                return Ok(());
            }
            Quick::Failed => return Ok(()),
            Quick::Delegate(t) => {
                log!("ask: routed to agent after {:?}: {t:?}", started.elapsed());
                task = t;
            }
        }
    }

    let agent_images = pasted_images.iter()
        .map(|url| context::screen::Screenshot::from_data_url(url).ok_or("无法读取粘贴的图片"))
        .collect::<Result<Vec<_>, _>>()?;

    // Agent path: a background task in the conversation's dsh session (opened now on
    // the first hand-off). The panel follows it through `task:update`.
    let (session, mut text, t) = {
        let mut g = state.inner.lock().unwrap();
        if pending.id.is_none() && state.tasks.running_in_conv(&conv_id) {
            let _ = on_event.send(StreamEvent::Error { message: "agent 还在做上一件事：等它做完，或者先停止".into() });
            return Ok(());
        }
        if pending.id.as_deref().is_some_and(|id| !state.tasks.get(id).is_some_and(|t| t.state.active())) {
            return Ok(());
        }
        let conv = g.short_mut(&conv_id).ok_or("This conversation is no longer available")?;
        let (session, text) = match conv.agent.clone() {
            Some(a) if !state.dsh.has_thread(&a.id) => {
                let text = conv.agent_handoff(&task, &question, context.as_ref(), &profile, recalled.trim());
                (a, text)
            }
            Some(a) => {
                let text = match &context {
                    Some(c) => format!("{}\n\n{question}", c.to_prompt_block()),
                    None => question.clone(),
                };
                (a, text)
            }
            None => {
                let workspace = if workspace.is_empty() {
                    state.dsh.fallback_workspace().to_path_buf()
                } else {
                    workspace.into()
                };
                let a = AgentSession { id: new_session_id(), workspace, mail_source: None };
                conv.agent = Some(a.clone());
                state.timeline.start_topic(conv, &question);
                (a, conv.agent_handoff(&task, &question, context.as_ref(), &profile, recalled.trim()))
            }
        };
        let title = conv.title.as_deref().unwrap_or_default();
        let t = if let Some(id) = pending.id.take() {
            // Hand off the same id so a docked follow-up never disappears or
            // becomes two separate running tasks.
            let Some(t) = state.tasks.update_active(&id, |t| {
                t.backend.clear();
                t.session = session.id.clone();
                t.workspace = session.workspace.to_string_lossy().into_owned();
                t.model = cfg.agent_model.clone();
                t.title = title.to_string();
                t.memory = ops.clone();
            }) else { return Ok(()) };
            t
        } else {
            create_short_task(&state, &conv_id, &session, &question, &cfg.agent_model, title, &ops, started_ms)
        };
        session::save_history(&state.db, g.current.as_ref(), &g.history);
        (session, text, t)
    };
    if from_mobile {
        text.push_str("\n\n");
        text.push_str(&crate::mobile::short_agent_note(&conv_id));
    }
    task_changed(&app, &t);
    let _ = on_event.send(StreamEvent::Delegate {
        task: if task.is_empty() { question.clone() } else { task },
        workspace: t.workspace,
        task_id: t.id.clone(),
    });
    let mut images = agent_images;
    images.extend(screen.filter(|_| attach));
    tauri::async_runtime::spawn(run_task(app.clone(), t.id, session, text, images, question, context, ops));
    Ok(())
}

/// Memory tool calls allowed per question before the model must answer.
const MAX_MEMORY_ROUNDS: usize = 4;

fn chat_interests(st: &App, question: &str) -> Option<Value> {
    let mut view = st.reflector.interests();
    let inactive = st.scout.inactive_topics();
    view.hide(|topic| st.proactive.blocked(topic)
        || inactive.iter().any(|name| name.trim().eq_ignore_ascii_case(topic.trim())));
    view.chat_hint(question, session::now_secs())
}

fn memory_for_chat(st: &App, call: &llm::ToolCall, workspace: &str) -> (String, Option<MemoryOp>) {
    let result = run_memory_tool(&st.memory, call, workspace);
    if call.name == "forget_fact" {
        if let Some(fact) = call.json()["fact"].as_str().filter(|s| !s.trim().is_empty()) {
            if st.reflector.forget_interest(fact) && result.1.is_none() {
                return ("已清除兴趣记录。".into(), Some(MemoryOp { kind: "remember".into(), text: format!("不再记：{fact}") }));
            }
        }
    }
    result
}

/// Run a `remember` / `recall` call; returns the tool result for the model and the
/// chip to show (if any).
fn run_memory_tool(mem: &Memory, call: &llm::ToolCall, workspace: &str) -> (String, Option<MemoryOp>) {
    let args = call.json();
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty());
    match call.name.as_str() {
        "remember" => match s("fact") {
            Some(fact) => match mem.remember(fact, s("replaces"), s("section")) {
                Some(fact) => ("已记住。".into(), Some(MemoryOp { kind: "remember".into(), text: fact })),
                None => ("这条已经记过了。".into(), None),
            },
            None => ("缺少 fact。".into(), None),
        },
        "forget_fact" => match s("fact") {
            Some(fact) => match mem.retire(fact, args["ended"].as_bool().unwrap_or(true)) {
                Some(line) => ("已从档案里拿掉。".into(), Some(MemoryOp { kind: "remember".into(), text: format!("不再记：{line}") })),
                None => ("档案里没有这条。".into(), None),
            },
            None => ("缺少 fact。".into(), None),
        },
        "recall" => {
            if let Some(id) = s("id") {
                return match mem.card_or_conversation(id) {
                    Some(c) => {
                        let op = MemoryOp { kind: "recall".into(), text: format!("翻出了「{}」", c.title) };
                        (memory::transcript_result(&c), Some(op))
                    }
                    None => ("没有这个 id 的对话。".into(), None),
                };
            }
            let query = s("query").unwrap_or_default();
            let cards = mem.recall(query, workspace, args["everywhere"].as_bool().unwrap_or(false));
            log!("memory: recall {query:?} in {workspace:?} -> {} cards", cards.len());
            let text = match cards.first() {
                None => "翻了过去的对话，没找到相关的".to_string(),
                Some(c) if cards.len() == 1 => format!("想起了「{}」", c.title),
                Some(c) => format!("想起了「{}」等 {} 段对话", c.title, cards.len()),
            };
            let facts = mem.related_facts(query, facts::RECALLED);
            (format!("{}{}", facts::recall_block(&facts), memory::recall_result(&cards)), Some(MemoryOp { kind: "recall".into(), text }))
        }
        other => (format!("工具 {other} 现在不可用。"), None),
    }
}

/// Card a finished conversation in the background (a cheap model call), so `recall`
/// can find it later. Skips conversations from before memory existed and ones whose
/// card is already up to date.
fn card_later(app: &AppHandle, state: &App, conv: &Conversation) {
    if conv.has_mail_attachment() || conv.turns.is_empty() || conv.updated_at < state.memory.since() || !state.memory.needs_card(&conv.id, conv.turns.len()) {
        return;
    }
    let (app, llm, cfg, mem, conv) = (app.clone(), state.llm.clone(), state.cfg.clone(), state.memory.clone(), conv.clone());
    let timeline = state.timeline.clone();
    tauri::async_runtime::spawn(async move {
        let workspace = conv.workspace().unwrap_or_default();
        let text = memory::card_text(&conv, &workspace);
        match llm.complete_json(&cfg, &cfg.model, memory::card_prompt(&text)).await {
            Some(v) => match memory::card_from(&conv.id, &conv, &workspace, &v) {
                Some(card) => {
                    let title = card.title.clone();
                    timeline.set_card(&card.id, &card.title, &card.summary);
                    mem.put_card(card);
                    if !title.is_empty() {
                        let st = app.state::<App>();
                        let mut guard = st.inner.lock().unwrap();
                        let g = &mut *guard;
                        let target = g
                            .history
                            .iter_mut()
                            .chain(g.current.iter_mut())
                            .find(|c| c.id == conv.id && !c.by_fairy);
                        if let Some(c) = target {
                            if c.title.as_deref() != Some(title.as_str()) {
                                c.title = Some(title);
                                session::save_history(&st.db, g.current.as_ref(), &g.history);
                                let _ = app.emit("conv:changed", &conv.id);
                            }
                        }
                    }
                    // A conversation carded again (it went on) adds only what is new;
                    // the reconcile step drops repeats.
                    facts::absorb(&mem, &llm, &cfg, facts::parse(&v, &conv.id, conv.updated_at)).await;
                }
                None => log!("memory: card for {} had no title: {v}", conv.id),
            },
            None => log!("memory: carding {} failed", conv.id),
        }
    });
}

/// Open the profile in the user's text editor.
#[tauri::command]
fn open_profile(state: State<App>) {
    open_in_editor(&state.memory.profile_path());
}

/// Open a text file in the user's editor.
fn open_in_editor(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-t").arg(path).spawn();
    #[cfg(windows)]
    let r = std::process::Command::new("notepad.exe").arg(path).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let r: std::io::Result<std::process::Child> = Err(std::io::Error::other("unsupported"));
    if let Err(e) = r {
        log!("open {} failed: {e}", path.display());
    }
}

/// A link the user clicked in rendered markdown: open it in the system browser (the
/// panel itself never navigates). Only http(s) and mailto; no spaces or control
/// characters, so nothing can pass as an extra argument or a local path.
#[tauri::command]
fn open_link(url: String) -> Result<(), String> {
    if !link_ok(&url) {
        log!("open_link: refused {:?}", url.chars().take(80).collect::<String>());
        return Err("unsupported link".into());
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(&url).spawn();
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32").arg("url.dll,FileProtocolHandler").arg(&url).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let r: std::io::Result<std::process::Child> = Err(std::io::Error::other("unsupported"));
    r.map(|_| ()).map_err(|e| e.to_string())
}

fn link_ok(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let scheme = ["https://", "http://", "mailto:"].iter().any(|s| lower.starts_with(s));
    scheme && url.len() <= 4096 && !url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"')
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
        // One instance only (two would fight over the hotkey): launching again from the
        // Start menu or the desktop just brings Fairy up.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if argv.iter().any(|a| a == "--welcome") || !app.state::<App>().is_configured() {
                onboard::show_welcome(app);
            } else {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            log::init(app.path().app_log_dir()?);
            log!("starting, pid {}", std::process::id());
            let config_dir = app.path().app_config_dir()?;
            let mut cfg = Config::load(&config_dir);
            log!("config: {}", Config::path(&config_dir).display());
            onboard::auto_configure(app.handle(), &mut cfg);
            config::set_pacing(&cfg.pacing);
            // Empty or unparsable: no main-conversation hotkey.
            let main_hotkey: Option<Shortcut> = cfg.main_hotkey.trim().parse().ok();
            let main_id = main_hotkey.map(|h| h.id());
            let anchor_file = config_dir.join("panel.json");
            let anchor = load_anchor(&anchor_file);
            if let Some(size) = load_card_size(&anchor_file) {
                *CARD_SIZE.lock().unwrap() = size;
            }
            let data = app.path().app_data_dir()?;
            let db = Arc::new(db::Db::open(&data.join("rikka.db")).map_err(|e| format!("opening the database failed: {e}"))?);
            app.manage(checklists::Checklists::new(db.clone()));
            let doc = |name| db::DocStore::new(db.clone(), name);
            let embedder = Arc::new(embed::Embedder::new(data.join("models")));
            let mut history = session::load_history(&db, &data.join("history.json"));
            let memory = Arc::new(Memory::new(data.join("memory"), db.clone(), embedder.clone()));
            let mut titled = false;
            for c in &mut history {
                if !c.by_fairy && c.title.is_none() {
                    if let Some(title) = memory.card(&c.id).map(|card| card.title).filter(|t| !t.is_empty()) {
                        c.title = Some(title);
                        titled = true;
                    }
                }
            }
            if titled {
                session::save_history(&db, None, &history);
            }
            let tasks = Arc::new(Tasks::load(doc("tasks"), Some(&data.join("tasks.json"))));
            let timeline = Arc::new(Timeline::load(doc("timeline"), Some(&data.join("timeline.json")), &history, &memory));
            let fairy = fairy::Fairy::load(db.clone(), &data, &data.join("memory"), &cfg);
            let reflector = reflect::Reflector::load(doc("reflect"), &data.join("memory"));
            let schedule = schedule::Schedule::load(doc("schedule"), Some(&data.join("schedule.json")));
            let trackers = Arc::new(trackers::Trackers::load(doc("trackers"), cfg.use_proxy));
            let workflows = Arc::new(workflows::Workflows::new(data.join("workflows"), doc("workflows_bridge")));
            let mail = mail::Mail::load(db.clone(), &cfg);
            let wechat = wechat::Wechat::new(db.clone());
            let qq = qq::Qq::new(db.clone());
            let companion = Arc::new(companion::Companion::load(doc("desktop_journal"), &cfg));
            let scout = scout::Scout::load(doc("scout"), &cfg);
            llm::init_usage_db(db.clone());
            let chatgpt = Arc::new(chatgpt::ChatGpt::load(&data));
            chatgpt.set_prefer_api_key(cfg.prefer_api_key);
            llm::init_chatgpt(chatgpt.clone());
            let llm = Llm::new(&cfg);
            app.manage(live::Service::default());
            app.manage(App {
                chatgpt,
                schedule,
                proactive: proactive::Pool::load(doc("proactive")),
                trackers,
                workflows,
                mail,
                mcp: mcp::McpManager::new(&config_dir),
                wechat,
                qq,
                companion,
                scout,
                reflector,
                memory,
                voice: voice::Voice::new(data.join("models"), app.path().resource_dir().ok()).with_speech_config(&config_dir),
                tasks,
                timeline,
                fairy,
                llm,
                dsh: dsh::Dsh::new(app.path().app_data_dir()?.join("dsh-home"), context::fallback_workspace()),
                computer: computer::ComputerUse::new(&cfg),
                turn_cfg: Mutex::new(cfg.clone()),
                model_catalogs: Mutex::default(),
                model_catalog_fetch: tokio::sync::Mutex::default(),
                compacting_conversations: Mutex::default(),
                short_compaction_finished: tokio::sync::Notify::new(),
                cfg,
                inner: Mutex::new(Inner { anchor, history, ..Default::default() }),
                anchor_file,
                db,
                embedder,
            });
            context::ensure_permissions();
            wechat::start(app.handle());
            qq::start(app.handle());
            kit::start(app.handle());
            mobile::start(app.handle());
            // Conversations left open at the last quit were never archived: card them now.
            {
                let st = app.state::<App>();
                let g = st.inner.lock().unwrap();
                for c in &g.history {
                    card_later(app.handle(), &st, c);
                }
            }

            app.handle().plugin(
                tauri_plugin_global_shortcut::Builder::new()
                    .with_handler(move |app, shortcut, event| {
                        if event.state() == ShortcutState::Pressed {
                            if live::shell::hotkey(app,shortcut) {return;}
                            if cu_overlay::is_esc(shortcut) && cu_overlay::on_esc(app) {
                                return;
                            }
                            log!("hotkey pressed: {shortcut}");
                            if Some(shortcut.id()) == main_id {
                                on_main_hotkey(app);
                            } else {
                                on_hotkey(app);
                            }
                        }
                    })
                    .build(),
            )?;
            // The configured hotkey, or the first fallback that is free (another app may
            // own it: PowerToys Run takes Alt+Space, for one). A fallback that had to be
            // used is remembered, so the hotkey Fairy tells the user about stays put.
            let configured = app.state::<App>().cfg.hotkey.clone();
            #[cfg(windows)]
            let exclusive = win_shortcuts::install(app.handle().clone(), configured.parse().ok(), main_hotkey);
            #[cfg(not(windows))]
            let exclusive = (false, false);
            let mut active = String::new();
            for cand in std::iter::once(configured.as_str()).chain(onboard::FALLBACK_HOTKEYS.iter().copied()) {
                let Ok(h) = cand.parse::<Shortcut>() else {
                    log!("hotkey {cand:?} is not valid");
                    continue;
                };
                if main_id == Some(h.id()) {
                    continue;
                }
                match app.global_shortcut().register(h) {
                    Ok(()) => {
                        log!("hotkey registered: {h}");
                        active = cand.to_string();
                        break;
                    }
                    Err(e) if exclusive.0 && cand == configured => {
                        log!("hotkey: exclusive quick only, registration unavailable: {e}");
                        active = configured.clone();
                        break;
                    }
                    Err(e) => log!("hotkey {h} registration FAILED: {e}"),
                }
            }
            if !active.is_empty() && active != configured {
                onboard::remember_hotkey(app.handle(), &active);
            }
            let mut main_active = String::new();
            if let Some(h) = main_hotkey {
                match app.global_shortcut().register(h) {
                    Ok(()) => {
                        log!("main hotkey registered: {h}");
                        main_active = app.state::<App>().cfg.main_hotkey.trim().to_string();
                    }
                    Err(e) if exclusive.1 => {
                        log!("hotkey: exclusive main only, registration unavailable: {e}");
                        main_active = app.state::<App>().cfg.main_hotkey.trim().to_string();
                    }
                    Err(e) => log!("main hotkey {h} registration FAILED: {e}"),
                }
            }
            onboard::set_active_hotkeys(&active, &main_active);
            live::shell::register(app.handle());

            // Dev builds only: keys written to $TMPDIR/rikka-debug-keys are replayed in the
            // panel ("hotkey" toggles it, "reflect" runs the memory reflection now), so UI
            // transitions can be scripted and recorded.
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
                            } else if k == "reflect" {
                                let h2 = h.clone();
                                tauri::async_runtime::spawn(async move { reflect::reflect(&h2).await });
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
            #[cfg(windows)]
            if let Err(e) = setup_tray(app.handle()) {
                log!("tray: {e}");
            }
            skills::install_defaults(app.handle());
            // Windows "Text size" scales the whole webview: size the windows to match.
            uiscale::refit_primary(app.handle());
            presence::setup(app.handle());
            companion::setup(app.handle());
            scout::setup(app.handle());
            reflect::setup(app.handle());
            schedule::setup(app.handle());
            trackers::setup(app.handle());
            workflows::setup(app.handle());
            mail::setup(app.handle());
            #[cfg(debug_assertions)]
            evaldrive::setup(app.handle());
            embed::setup(app.handle());
            voice::setup(app.handle());
            wake::setup();
            resume_interrupted(app.handle());
            // First run: nothing works without a ChatGPT login or API key, so that is all we ask for.
            if std::env::args().any(|a| a == "--welcome") || !app.state::<App>().is_configured() {
                onboard::show_welcome(app.handle());
            } else {
                onboard::greet_if_new(app.handle());
            }
            // Start at login so reminders and routines keep running (not for dev builds,
            // which would register the debug binary).
            #[cfg(not(debug_assertions))]
            {
                use tauri_plugin_autostart::ManagerExt;
                let st = app.state::<App>();
                let al = app.autolaunch();
                let r = if st.cfg.autostart { al.enable() } else { al.disable() };
                if let Err(e) = r {
                    log!("autostart: {e}");
                }
            }
            let win2 = win.clone();
            win.on_window_event(move |e| {
                if let WindowEvent::Moved(p) = e {
                    // User drags define the new anchor; ignore programmatic `set_frame` moves
                    // (which already keep `anchor` fixed and would otherwise deadlock or use a stale `dx`).
                    if !PLACING.load(std::sync::atomic::Ordering::SeqCst) && win2.is_visible().unwrap_or(false) {
                        let st = handle.state::<App>();
                        let k = uiscale::k(win2.scale_factor().unwrap_or(1.0));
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
            live::shell::live_show,
            live::shell::live_place,
            live::shell::live_surface,
            live::live_open,
            live::live_state,
            live::live_input,
            live::live_approve,
            live::live_stop,
            live::live_close,
            panel_state,
            frontend_log,
            set_panel_mode,
            set_compact_height,
            set_card_size,
            finish_hide,
            onboard::setup_api_key,
            onboard::welcome_env,
            onboard::probe_welcome_key,
            onboard::save_welcome_config,
            onboard::setup_search_key,
            onboard::setup_finish,
            onboard::welcome_close,
            skills::skill_preview,
            cu_overlay::cu_overlay_state,
            computer::cdp_browser_open,
            computer::cdp_browser_state,
            computer::cdp_browser_click,
            computer::cdp_browser_scroll,
            computer::cdp_browser_type,
            computer::cdp_browser_key,
            computer::cdp_browser_navigate,
            computer::cdp_browser_resume,
            voice::settings::voice_key_status,
            voice::settings::voice_key_update,
            voice::voice_status,
            voice::voice_prepare,
            voice::voice_start,
            voice::voice_stop,
            voice::voice_cancel,
            skills::skill_confirm,
            kit::usertools::user_tool_preview,
            kit::usertools::user_tool_confirm,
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
            open_profile,
            open_link,
            mail::mail_connect,
            fairy::mcp_save_secret,
            trackers::trackers_list,
            schedule::schedule_list,
            chatgpt::chatgpt_status,
            chatgpt::chatgpt_set_priority,
            chatgpt::chatgpt_sign_in,
            chatgpt::chatgpt_sign_out,
            chatgpt::chatgpt_models,
            chatgpt::chatgpt_set_models,
            schedule::schedule_delete,
            trackers::tracker_toggle_pause,
            trackers::tracker_delete,
            trackers::tracker_run_now,
            workflows::workflow_bridge_status,
            workflows::workflow_bridge_pair_code,
            workflows::workflow_open_extension_dir,
            workflows::workflow_list_cmd,
            workflows::workflow_set_fields_cmd,
            workflows::workflow_answer_checkpoint,
            wechat::wechat_status,
            wechat::wechat_qr_start,
            wechat::wechat_qr_poll,
            wechat::wechat_disconnect_cmd,
            wechat::wechat_send_text_cmd,
            qq::qq_status,
            qq::qq_connect,
            qq::qq_disconnect_cmd,
            qq::qq_repair,
            stop,
            stop_task,
            model_switch::model_state,
            model_switch::set_model,
            steer_task,
            answer_approval,
            action_approval_answer,
            dismiss_notice,
            open_task,
            open_main,
            open_short,
            main_state,
            main_ask,
            compact_context,
            checklists::checklist_toggle,
            checklists::checklists_state,
            prepare_chat_image,
            save_chat_attachment,
            save_figure_png,
            open_local_file,
            usage_summary,
            wechat_send_file_cmd,
            suggest_next,
            reminder_answer,
            presence::presence_state,
            presence::presence_open,
            presence::dock_regions,
            companion::whisper_accept,
            companion::whisper_dismiss,
            ask
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                computer::mcp::shutdown_previews();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_chat_followup_survives_docking_and_switching_conversations() {
        let db = db::temp("old-chat-followup");
        let mut g = Inner::default();
        let mut old = Conversation::new("editor");
        let id = old.id.clone();
        let turn = |q: &str, a: &str, ms: u64| Turn {
            question: q.into(), answer: a.into(), started_ms: Some(ms), model: "model".into(),
            context: None, steps: vec![], messages: vec![], dur_ms: None, screen: false, memory: vec![],
        };
        old.push(turn("first", "one", 1));
        g.archive_short(old);
        g.current = g.history.pop();
        g.mode = PanelMode::Card;
        assert_eq!(g.short_on_screen(), Some(id.as_str()));
        g.quick_conv = Some(id.clone());
        g.docked = true;
        assert!(g.short_on_screen().is_none());
        g.docked = false;
        g.view = View::Main;
        assert!(g.short_on_screen().is_none());
        g.view = View::Short;
        g.hide_pending = Some(true);
        assert!(g.short_on_screen().is_none());
        let previous = g.current.replace(Conversation::new("other")).unwrap();
        g.archive_short(previous);
        g.short_mut(&id).unwrap().push(turn("follow-up", "two", 2));
        session::save_history(&db, g.current.as_ref(), &g.history);
        let saved = session::load_history(&db, std::path::Path::new("unused"));
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, id);
        assert_eq!(saved[0].turns.len(), 2);
        assert_eq!(saved[0].turns[1].answer, "two");
        assert!(g.current.unwrap().turns.is_empty());
    }

    #[test]
    fn only_plain_web_and_mail_links_open() {
        assert!(super::link_ok("https://github.com/foo?q=1#x"));
        assert!(super::link_ok("mailto:a@b.c"));
        for bad in ["file:///etc/passwd", "/Applications/Calculator.app", "javascript:alert(1)", "https://a.b/ -n", "https://a.b/\"x", "-a Terminal"] {
            assert!(!super::link_ok(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    fn task(steps: usize, ago_ms: u64, resumes: u32) -> Task {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let db = crate::db::temp(&format!("resume-rules-{}", N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let tasks = Tasks::load(crate::db::DocStore::new(db, "tasks"), None);
        let mut t = tasks.create("c", "把 ~/Downloads 的 PDF 按年份归类", "/tmp", "m");
        t.started_ms = tasks::now_ms() - ago_ms;
        t.error = Some(tasks::INTERRUPTED.into());
        t.state = TaskState::Failed;
        t.resumes = resumes;
        for i in 0..steps {
            t.steps.push(tasks::Step { id: format!("s{i}"), kind: "tool".into(), text: format!("运行 mv a{i}.pdf 2024/"), ok: Some(true), at_ms: 1000 * i as u64, dur_ms: None, step_type: None, detail: None });
        }
        t
    }

    #[test]
    fn picks_up_recent_interruptions_only() {
        let now = tasks::now_ms();
        assert!(should_resume(&task(3, 60_000, 0), now));
        assert!(should_resume(&task(3, 60_000, 1), now));
        assert!(!should_resume(&task(3, 60_000, 2), now), "already picked up twice");
        assert!(!should_resume(&task(0, 4 * 24 * 3600 * 1000, 0), now), "too old");
        let mut failed = task(1, 60_000, 0);
        failed.error = Some("agent 运行时已退出".into());
        assert!(!should_resume(&failed, now), "a real failure is not an interruption");
    }

    #[test]
    fn the_message_carries_the_task_and_what_was_done() {
        let t = task(25, 0, 0);
        let s = resume_text(&t, "x");
        assert!(s.contains("按年份归类"));
        assert!(s.contains("运行 mv a24.pdf 2024/") && !s.contains("运行 mv a4.pdf"));
        assert!(s.contains("更早的 5 步略"));
        assert!(resume_text(&task(0, 0, 0), "电脑关机").contains("还没做任何操作"));
    }
}
