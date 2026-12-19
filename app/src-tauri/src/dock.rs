//! The dock: dismissing the panel smoothly morphs it into the Fairy eye and glides it
//! to the screen edge in a single continuous motion (no stop-and-go two-step).
//! - While something needs the user or a task runs (`presence::wants_to_stay`): the eye
//!   stays with a speech bubble until recalled.
//! - Otherwise: the eye alone, fading out after 5 seconds.
//! Clicking the eye (or pressing the hotkey) brings the panel back; dragging moves it.
//! The eye can also come up on its own, with no panel behind it (`show_standalone`).
//!
//! Architecture for one fluid motion:
//! - On dismiss, `dock` is positioned at the panel's eye/dot and shown on top of `main`
//!   at t=0. `main` dissolves/collapses underneath while `dock` blooms/scales the eye
//!   and is already gliding toward the screen edge in parallel.
//! - On recall, `dock` glides back (scaling 48→64px in flight for Compact) using a
//!   tail-free Apple deceleration curve, then hands straight into `main`'s unfold.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::PhysicalPosition;

/// Dock window size (logical px); must match the dock window in tauri.conf.json.
pub const DOCK_W: f64 = 360.0;
pub const DOCK_H: f64 = 112.0;
/// Center of the eye inside the dock window (logical px); the frontend matches it.
const EYE_CX: f64 = DOCK_W - 32.0;
const EYE_CY: f64 = DOCK_H / 2.0;
/// Gap between the dock window and the screen's right edge.
const EDGE_MARGIN: f64 = 4.0;

/// Eye centres in the panel window (logical px); mirror App.tsx.
/// The status dot sits 26 px in from the card's top-right corner (card inset 14 px).
fn dot_cx() -> f64 {
    crate::card_size().0 - 14.0 - 26.0
}
const DOT_CY: f64 = 14.0 + 26.0;
const LAUNCHER_EYE_CX: f64 = 16.0 + 32.0;
const LAUNCHER_EYE_CY: f64 = 8.0 + 32.0;

static RECALLING: AtomicBool = AtomicBool::new(false);

struct RecallGuard;

impl Drop for RecallGuard {
    fn drop(&mut self) {
        RECALLING.store(false, Ordering::SeqCst);
    }
}

fn dock_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("dock")
}

/// Called by `hide`: glitch-out the panel in place, then glitch-in the Fairy eye at the screen edge.
pub fn try_dock(app: &AppHandle, restore: bool) -> bool {
    let state = app.state::<App>();
    let Some(dock) = dock_window(app) else { return false };
    let main = panel(app);
    let k = crate::uiscale::k(main.scale_factor().unwrap_or(1.0));
    let Ok(p) = main.outer_position() else { return false };
    let agent = presence::wants_to_stay(app);
    let (mode, home, show_gen) = {
        let mut g = state.inner.lock().unwrap();
        if g.docked || g.dock_pending.is_some() {
            return false;
        }
        let (cx, cy) = match g.mode {
            PanelMode::Card => (dot_cx(), DOT_CY),
            PanelMode::Compact => (LAUNCHER_EYE_CX + g.dx, LAUNCHER_EYE_CY),
        };
        let home = (p.x + (cx * k).round() as i32, p.y + (cy * k).round() as i32);
        g.docked = true;
        g.dock_home = Some(home);
        (g.mode, home, g.show_gen)
    };
    let end = edge_spot(&main, home, k);
    *LAUNCH.lock().unwrap() = Some(Launch { end, show_gen });
    // Let the panel glitch-out / fold first, then materialize the eye at the screen edge.
    let _ = main.emit("panel:dock", ());
    log!("dock: glitch-teleport from {home:?} to {end:?} (mode={}, agent={agent})", mode.name());
    let glitch_out_ms = match mode {
        PanelMode::Compact => 225,
        PanelMode::Card => 430,
    };
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(glitch_out_ms));
        let still_same = {
            let st = app.state::<App>();
            let g = st.inner.lock().unwrap();
            g.show_gen == show_gen && g.docked
        };
        if !still_same {
            return;
        }
        hide_window(&app, &panel(&app));
        if restore && !cfg!(target_os = "macos") {
            let prev = app.state::<App>().inner.lock().unwrap().prev_focus;
            context::restore_focus(prev);
        }
        let _ = dock.set_position(PhysicalPosition::new(end.0, end.1));
        set_dock_alpha(&app, &dock, 0.0);
        let _ = dock.emit(
            "dock:show",
            serde_json::json!({ "agent": agent, "from": "glitch", "ms": 340 }),
        );
        show_passive(&app, &dock);
        // Wait for the dock's first painted frame (`dock_shown`); fallback after 350 ms.
        std::thread::sleep(Duration::from_millis(350));
        launch(&app);
    });
    true
}

/// Legacy no-op command kept for IPC compatibility.
#[tauri::command]
pub fn dock_out(_app: AppHandle, _cx: f64, _cy: f64) {}

/// Pending glitch-in at the screen edge, waiting for the dock's first painted frame.
struct Launch {
    end: (i32, i32),
    show_gen: u64,
}
static LAUNCH: std::sync::Mutex<Option<Launch>> = std::sync::Mutex::new(None);

/// The dock window has painted its first frame at the screen edge: reveal it so its
/// glitch-in entrance plays cleanly, then mark landed once the burst completes.
#[tauri::command]
pub fn dock_shown(app: AppHandle) {
    launch(&app);
}

fn launch(app: &AppHandle) {
    let Some(dock) = dock_window(app) else { return };
    let Some(l) = LAUNCH.lock().unwrap().take() else {
        // Standalone eye wake-up: reveal painted frame.
        set_dock_alpha(app, &dock, 1.0);
        return;
    };
    set_dock_alpha(app, &dock, 1.0);
    *LAST_SPOT.lock().unwrap() = Some(l.end);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(340));
        let still_same = {
            let st = app.state::<App>();
            let g = st.inner.lock().unwrap();
            g.show_gen == l.show_gen && g.docked
        };
        if still_same {
            let _ = dock.emit("dock:landed", ());
        }
    });
}

/// The dock asks to bring the panel back: glitch-out at the screen edge, then reveal
/// `main` and play its glitch-in / unfold.
#[tauri::command]
pub fn dock_recall(app: AppHandle) {
    let state = app.state::<App>();
    let Some(dock) = dock_window(&app) else { return };
    let (home, mode, view, generation) = {
        let g = state.inner.lock().unwrap();
        if !g.docked {
            return;
        }
        (g.dock_home, g.mode, g.view, g.show_gen)
    };
    // The eye came up on its own: there is no panel to recall; open one.
    if home.is_none() {
        presence::presence_open(app.clone(), None);
        return;
    }
    if RECALLING.swap(true, Ordering::SeqCst) {
        return;
    }
    let recall = RecallGuard;
    let _ = dock.emit("dock:flyback", serde_json::json!({ "to": mode.name(), "ms": 220 }));
    log!("dock: glitch-recall (mode={})", mode.name());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(225));
        {
            let state = app.state::<App>();
            let g = state.inner.lock().unwrap();
            if !g.docked || g.show_gen != generation || g.dock_home != home {
                return;
            }
        }
        // Quick Chat needs the current selection. Main Chat can reopen without it.
        let captured = (view == View::Short).then(context::capture);
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _recall = recall;
            let state = handle.state::<App>();
            let mut g = state.inner.lock().unwrap();
            if !g.docked || g.show_gen != generation || g.dock_home != home {
                return;
            }
            g.docked = false;
            g.dock_home = None;
            let front = captured.map(|(snap, prev)| {
                g.prev_focus = if cfg!(target_os = "macos") { PrevFocus(0) } else { prev };
                if !snap.is_empty() {
                    g.snapshot = snap;
                }
                prev
            });
            g.show_gen += 1;
            g.hide_pending = None;
            g.shown_at = Some(Instant::now());
            drop(g);

            hide_window(&handle, &dock);
            if let Some(front) = front {
                capture_screen(&handle, front, None);
            }
            let main = panel(&handle);
            show_window(&handle, &main);
            let _ = main.emit("panel:restore", ());
        });
    });
}

/// The panel has painted its first frame over the dock: the dock can go.
#[tauri::command]
pub fn dock_hide(app: AppHandle) {
    if let Some(dock) = dock_window(&app) {
        hide_window(&app, &dock);
    }
}

/// Legacy no-op (the dock no longer blanks itself before hiding).
#[tauri::command]
pub fn dock_blanked() {}

/// The dock window is shown transparent and revealed only once it has painted its new
/// state: a hidden window otherwise shows its last frame again for a moment, and that
/// stale eye popped up over the card as the fold began.
fn set_dock_alpha(app: &AppHandle, dock: &WebviewWindow, alpha: f64) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(dock);
        on_main(app, move || panel_macos::set_alpha(addr as *mut std::ffi::c_void, alpha));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, dock, alpha);
}

/// Idle dock (no agent task) finished its 5-second fade-out: hide it and clear dock state.
#[tauri::command]
pub fn dock_expired(app: AppHandle) {
    let state = app.state::<App>();
    let stay = presence::wants_to_stay(&app);
    let anchor = {
        let mut g = state.inner.lock().unwrap();
        if !g.docked || stay || RECALLING.load(Ordering::SeqCst) {
            return;
        }
        g.docked = false;
        g.dock_home = None;
        g.anchor
    };
    if let Some(dock) = dock_window(&app) {
        hide_window(&app, &dock);
    }
    if let Some(a) = anchor {
        save_anchor(&state.anchor_file, a);
    }
    let _ = panel(&app).emit("panel:dock_expired", ());
    log!("dock: idle expired and hidden");
}

/// Dragging the docked eye without activating the dock window.
struct DragState {
    origin: (i32, i32),
    scale: f64,
    bounds: Option<(i32, i32, i32, i32)>,
}
static DRAG: std::sync::Mutex<Option<DragState>> = std::sync::Mutex::new(None);

#[tauri::command]
pub fn dock_drag_start(app: AppHandle) {
    let Some(dock) = dock_window(&app) else { return };
    let Ok(pos) = dock.outer_position() else { return };
    let scale = crate::uiscale::k(dock.scale_factor().unwrap_or(1.0));
    // Keep the eye itself inside the current monitor while dragging.
    let bounds = dock
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| dock.primary_monitor().ok().flatten())
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            let eye_half = (24.0 * scale).round() as i32;
            let eye_cx = (EYE_CX * scale).round() as i32;
            let eye_cy = (EYE_CY * scale).round() as i32;
            let min_x = p.x + eye_half - eye_cx;
            let max_x = p.x + s.width as i32 - eye_half - eye_cx;
            let min_y = p.y + eye_half - eye_cy;
            let max_y = p.y + s.height as i32 - eye_half - eye_cy;
            (min_x, min_y, max_x.max(min_x), max_y.max(min_y))
        });
    *DRAG.lock().unwrap() = Some(DragState { origin: (pos.x, pos.y), scale, bounds });
}

#[tauri::command]
pub fn dock_drag_move(app: AppHandle, dx: f64, dy: f64) {
    let Some(dock) = dock_window(&app) else { return };
    let Some(target) = DRAG.lock().unwrap().as_ref().map(|d| {
        let mut x = d.origin.0 + (dx * d.scale).round() as i32;
        let mut y = d.origin.1 + (dy * d.scale).round() as i32;
        if let Some((min_x, min_y, max_x, max_y)) = d.bounds {
            x = x.clamp(min_x, max_x);
            y = y.clamp(min_y, max_y);
        }
        (x, y)
    }) else {
        return;
    };
    move_window(&dock, target.0, target.1);
}

#[tauri::command]
pub fn dock_drag_end(app: AppHandle) {
    *DRAG.lock().unwrap() = None;
    if let Some(p) = dock_window(&app).and_then(|d| d.outer_position().ok()) {
        *LAST_SPOT.lock().unwrap() = Some((p.x, p.y));
    }
}

/// Where the dock window last rested (physical px), for the eye coming up on its own.
static LAST_SPOT: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

/// Bring the eye up at the screen edge with no panel behind it (a task needs the
/// user, or `presence: "always"`): where it last rested, else level with the panel's
/// spot on the right edge.
pub fn show_standalone(app: &AppHandle) {
    let state = app.state::<App>();
    let Some(dock) = dock_window(app) else { return };
    let main = panel(app);
    let k = crate::uiscale::k(dock.scale_factor().unwrap_or(1.0));
    // Monitor and cursor queries may synchronously wait for the UI thread.
    // Do not hold either mutex while it handles overlay/window events.
    let last_spot = *LAST_SPOT.lock().unwrap();
    let spot = last_spot.or_else(|| {
        let anchor = state.inner.lock().unwrap().anchor;
        let anchor = anchor.or_else(|| default_anchor(app))?;
        let home = (anchor.0 + (LAUNCHER_EYE_CX * k).round() as i32, anchor.1 + (LAUNCHER_EYE_CY * k).round() as i32);
        Some(edge_spot(&main, home, k))
    });
    let Some(spot) = spot else { return };
    {
        let mut g = state.inner.lock().unwrap();
        if g.docked {
            return;
        }
        g.docked = true;
        g.dock_home = None;
    }
    *LAUNCH.lock().unwrap() = None;
    move_window(&dock, spot.0, spot.1);
    let _ = dock.emit("dock:show", serde_json::json!({ "agent": true, "from": "standalone", "ms": 0 }));
    set_dock_alpha(app, &dock, 0.0);
    show_passive(app, &dock);
    log!("dock: eye up on its own at {spot:?}");
    // Revealed once painted (`dock_shown`); fallback after 350 ms.
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(350));
        if let Some(d) = dock_window(&app) {
            set_dock_alpha(&app, &d, 1.0);
        }
    });
}

/// While docked the hotkey recalls the panel (the dock plays its part first).
pub fn recall_from_hotkey(app: &AppHandle) -> bool {
    let state = app.state::<App>();
    let (docked, quick) = {
        let g = state.inner.lock().unwrap();
        (g.docked, g.dock_home.is_some() && g.view == View::Short)
    };
    if docked {
        if quick {
            context::allow_copy_fallback();
        }
        if let Some(dock) = dock_window(app) {
            let _ = dock.emit("dock:recall", ());
        }
    }
    docked
}

/// One-time setup of the dock window: a non-activating panel that never takes focus.
pub fn setup(app: &AppHandle) {
    let Some(dock) = dock_window(app) else { return };
    #[cfg(target_os = "macos")]
    panel_macos::convert_dock(dock.ns_window().unwrap_or(std::ptr::null_mut()));
    #[cfg(windows)]
    {
        // Let tao own WS_EX_NOACTIVATE via WindowFlags::FOCUSABLE = false; a raw
        // SetWindowLongPtrW would be overwritten whenever show()/hide() recomputes GWL_EXSTYLE.
        let _ = dock.set_focusable(false);
    }
    let _ = app;
}

fn show_passive(app: &AppHandle, win: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        on_main(app, move || panel_macos::show_passive(addr as *mut std::ffi::c_void));
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Must go through Tauri's show() rather than raw Win32 ShowWindow(SW_SHOWNOACTIVATE):
        // wry initializes hidden WebView2 controllers with IsVisible=false and only flips
        // SetIsVisible(true) on show(), otherwise WebView2 stays frozen (no rAF / animations).
        let _ = (app, win.show());
    }
}

/// Dock window origin that puts its eye centre on `eye` (physical px).
fn eye_to_window(eye: (i32, i32), k: f64) -> (i32, i32) {
    (eye.0 - (EYE_CX * k).round() as i32, eye.1 - (EYE_CY * k).round() as i32)
}

/// Where the dock rests: against the right edge of the monitor the panel is on,
/// at the height of the eye.
fn edge_spot(main: &WebviewWindow, home: (i32, i32), k: f64) -> (i32, i32) {
    let start = eye_to_window(home, k);
    let monitor = main.current_monitor().ok().flatten().or_else(|| main.primary_monitor().ok().flatten());
    let Some(m) = monitor else { return start };
    let (p, s) = (m.position(), m.size());
    let x = p.x + s.width as i32 - ((DOCK_W + EDGE_MARGIN) * k).round() as i32;
    let y = start.1.clamp(p.y, p.y + s.height as i32 - (DOCK_H * k).round() as i32);
    (x, y)
}

/// Move without waiting for the main thread to finish the previous move.
fn move_window(win: &WebviewWindow, x: i32, y: i32) {
    #[cfg(target_os = "macos")]
    {
        let addr = ns_window_addr(win);
        let _ = win.run_on_main_thread(move || panel_macos::set_top_left(addr as *mut std::ffi::c_void, x, y));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}
