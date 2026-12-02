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
const DOT_CX: f64 = 14.0 + 532.0 - 26.0;
const DOT_CY: f64 = 14.0 + 26.0;
const LAUNCHER_EYE_CX: f64 = 16.0 + 32.0;
const LAUNCHER_EYE_CY: f64 = 8.0 + 32.0;

static RECALLING: AtomicBool = AtomicBool::new(false);

fn dock_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("dock")
}

/// Called by `hide`: park the panel as the Fairy eye at the screen edge in one fluid motion.
pub fn try_dock(app: &AppHandle, restore: bool) -> bool {
    let state = app.state::<App>();
    let Some(dock) = dock_window(app) else { return false };
    let main = panel(app);
    let k = main.scale_factor().unwrap_or(1.0);
    let Ok(p) = main.outer_position() else { return false };
    let agent = presence::wants_to_stay(app);
    let (mode, home, show_gen) = {
        let mut g = state.inner.lock().unwrap();
        if g.docked || g.dock_pending.is_some() {
            return false;
        }
        let (cx, cy) = match g.mode {
            PanelMode::Card => (DOT_CX, DOT_CY),
            PanelMode::Compact => (LAUNCHER_EYE_CX + g.dx, LAUNCHER_EYE_CY),
        };
        let home = (p.x + (cx * k).round() as i32, p.y + (cy * k).round() as i32);
        g.docked = true;
        g.dock_home = Some(home);
        (g.mode, home, g.show_gen)
    };
    RECALLING.store(false, Ordering::SeqCst);
    let start = eye_to_window(home, k);
    let end = edge_spot(&main, home, k);
    let (ms, lift) = flight_params(start, end, k, true);
    *LAUNCH.lock().unwrap() = Some(Launch { start, end, restore, mode, ms, lift, show_gen });
    let _ = dock.set_position(PhysicalPosition::new(start.0, start.1));
    let _ = dock.emit(
        "dock:show",
        serde_json::json!({ "agent": agent, "from": mode.name(), "ms": ms }),
    );
    let _ = main.emit("panel:dock", ());
    set_dock_alpha(app, &dock, 0.0);
    show_passive(app, &dock);
    log!("dock: out from {home:?} (mode={}, agent={agent}, ms={ms}, lift={:.1})", mode.name(), lift / k);
    // Wait for the dock's first painted frame (`dock_shown`); fallback after 350 ms.
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(350));
        launch(&app);
    });
    true
}

/// Legacy no-op command kept for IPC compatibility.
#[tauri::command]
pub fn dock_out(_app: AppHandle, _cx: f64, _cy: f64) {}

/// The flight that waits for the dock's first painted frame.
struct Launch {
    start: (i32, i32),
    end: (i32, i32),
    restore: bool,
    mode: PanelMode,
    ms: u64,
    lift: f64,
    show_gen: u64,
}
static LAUNCH: std::sync::Mutex<Option<Launch>> = std::sync::Mutex::new(None);

/// The dock window has painted its first frame over the panel: overlap the panel's
/// collapse/fade underneath with the dock's immediate glide to the screen edge.
#[tauri::command]
pub fn dock_shown(app: AppHandle) {
    launch(&app);
}

fn launch(app: &AppHandle) {
    let Some(dock) = dock_window(app) else { return };
    let Some(l) = LAUNCH.lock().unwrap().take() else {
        // No flight (the eye came up on its own): just reveal the painted frame.
        set_dock_alpha(app, &dock, 1.0);
        return;
    };
    let main = panel(app);
    // The dock has painted its fresh state (`dock_shown`): now it may be seen.
    set_dock_alpha(app, &dock, 1.0);

    if l.mode == PanelMode::Compact {
        // Hide the launcher's own eye right now so only the departing dock eye is visible
        // while the pill & chip dissolve underneath.
        let _ = main.emit("panel:dock_takeover", ());
    }

    // Hide the main panel window once its dissolve/collapse finishes underneath.
    let hide_delay = match l.mode {
        PanelMode::Compact => 165,
        PanelMode::Card => 440, // after the card's 420 ms fold into the dot
    };
    {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(hide_delay));
            let still_same = {
                let st = app.state::<App>();
                let g = st.inner.lock().unwrap();
                g.show_gen == l.show_gen && g.docked
            };
            if still_same {
                hide_window(&app, &panel(&app));
                if l.restore && !cfg!(target_os = "macos") {
                    let prev = app.state::<App>().inner.lock().unwrap().prev_focus;
                    context::restore_focus(prev);
                }
            }
        });
    }

    // Compact glides at once; from the card the eye first has to form at the dot (the
    // fold ends ~420 ms in), then it leaves for the edge.
    let start_delay = match l.mode {
        PanelMode::Compact => 0,
        PanelMode::Card => 400,
    };
    std::thread::spawn(move || {
        if start_delay > 0 {
            std::thread::sleep(Duration::from_millis(start_delay));
        }
        fly(&dock, l.start, l.end, l.ms, l.lift, true);
        *LAST_SPOT.lock().unwrap() = Some(l.end);
        let _ = dock.emit("dock:landed", ());
    });
}

/// The dock asks to bring the panel back (clicked, or the hotkey via `dock:recall`):
/// glide back to `dock_home` (scaling 48→64 px in flight for Compact), then show `main`
/// and hand directly into its unfold with zero dead pause.
#[tauri::command]
pub fn dock_recall(app: AppHandle) {
    let state = app.state::<App>();
    let Some(dock) = dock_window(&app) else { return };
    let (home, mode) = {
        let g = state.inner.lock().unwrap();
        if !g.docked {
            return;
        }
        (g.dock_home, g.mode)
    };
    // The eye came up on its own: there is no panel to fly back into; open one.
    let Some(home) = home else {
        presence::presence_open(app.clone(), None);
        return;
    };
    if RECALLING.swap(true, Ordering::SeqCst) {
        return;
    }
    let k = dock.scale_factor().unwrap_or(1.0);
    let from = dock.outer_position().map(|p| (p.x, p.y)).unwrap_or(eye_to_window(home, k));
    let to = eye_to_window(home, k);
    let (ms, lift) = flight_params(from, to, k, false);
    let _ = dock.emit("dock:flyback", serde_json::json!({ "to": mode.name(), "ms": ms }));
    log!("dock: recall (mode={}, ms={ms}, lift={:.1})", mode.name(), lift / k);
    std::thread::spawn(move || {
        fly(&dock, from, to, ms, lift, false);
        let prev = if cfg!(target_os = "macos") {
            context::PrevFocus(0)
        } else {
            context::capture().1
        };
        let state = app.state::<App>();
        {
            let mut g = state.inner.lock().unwrap();
            g.docked = false;
            g.prev_focus = prev;
            g.show_gen += 1;
            g.hide_pending = None;
            g.shown_at = Some(std::time::Instant::now());
        }
        RECALLING.store(false, Ordering::SeqCst);
        let front = context::front();
        let main = panel(&app);
        show_window(&app, &main);
        let _ = main.emit("panel:restore", ());
        capture_screen(&app, front);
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
    let scale = dock.scale_factor().unwrap_or(1.0);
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
    let k = dock.scale_factor().unwrap_or(1.0);
    let spot = LAST_SPOT.lock().unwrap().or_else(|| {
        let anchor = state.inner.lock().unwrap().anchor.or_else(|| default_anchor(app))?;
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
    RECALLING.store(false, Ordering::SeqCst);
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
    let docked = app.state::<App>().inner.lock().unwrap().docked;
    if docked {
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

/// Distance-adaptive flight duration (ms) and gentle arc lift (physical px).
/// When the panel is already near the screen edge, drop the vertical arc to 0 and
/// shorten the glide so the eye settles smoothly without hopping upward.
fn flight_params(from: (i32, i32), to: (i32, i32), k: f64, outbound: bool) -> (u64, f64) {
    let dx = (to.0 - from.0) as f64 / k;
    let dy = (to.1 - from.1) as f64 / k;
    let dist = dx.hypot(dy);
    if dist < 4.0 {
        return (0, 0.0);
    }
    let max_ms = if outbound { 360.0 } else { 300.0 };
    let ms = (110.0 + dist.sqrt() * 11.5).clamp(110.0, max_ms).round() as u64;
    let max_lift = if outbound { 20.0 } else { 16.0 };
    let lift_pt = ((dist - 28.0).max(0.0) * 0.06).min(max_lift);
    (ms, lift_pt * k)
}

/// Move `win` from `from` to `to` (physical px) along a gentle arc using a tail-free
/// Apple deceleration curve; on inbound recall, snaps cleanly once within 0.6 px so
/// there is no sluggish pause before the panel unfolds.
fn fly(win: &WebviewWindow, from: (i32, i32), to: (i32, i32), ms: u64, lift: f64, outbound: bool) {
    if ms == 0 {
        move_window(win, to.0, to.1);
        return;
    }
    let started = std::time::Instant::now();
    loop {
        let t = (started.elapsed().as_secs_f64() * 1000.0 / ms as f64).min(1.0);
        let e = if outbound { ease_out_fluid(t) } else { ease_in_out_fluid(t) };
        let x = from.0 as f64 + (to.0 - from.0) as f64 * e;
        let y = from.1 as f64 + (to.1 - from.1) as f64 * e - lift * 4.0 * e * (1.0 - e);
        let rem = (to.0 as f64 - x).hypot(to.1 as f64 - y);
        if t >= 1.0 || (!outbound && t > 0.72 && rem < 0.8) {
            move_window(win, to.0, to.1);
            break;
        }
        move_window(win, x.round() as i32, y.round() as i32);
        std::thread::sleep(Duration::from_millis(6));
    }
}

/// Move without waiting for the main thread to finish the previous move (a blocking
/// round trip per step capped the flight at ~30 updates a second on macOS).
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

/// Solve cubic-bezier(x1, y1, x2, y2) at progress `x`.
fn cubic_bezier(x: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let bez = |t: f64, a: f64, b: f64| 3.0 * a * t * (1.0 - t).powi(2) + 3.0 * b * t * t * (1.0 - t) + t.powi(3);
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(mid, x1, x2) < x { lo = mid } else { hi = mid }
    }
    bez((lo + hi) / 2.0, y1, y2)
}

/// Smooth Apple quintic-like ease-out (crisp departure, soft landing, no sluggish tail).
fn ease_out_fluid(t: f64) -> f64 {
    cubic_bezier(t, 0.22, 1.0, 0.36, 1.0)
}

/// Inbound recall curve: carries momentum cleanly into the panel's unfold.
fn ease_in_out_fluid(t: f64) -> f64 {
    cubic_bezier(t, 0.26, 0.86, 0.36, 1.0)
}
