//! A tiny interactive control and a separate non-activating window for ink.
//! Only the native host resolves and owns window identities. Neither webview can
//! request a screenshot, select a window by ID, or inject input via this API.
use super::{Service, View, ink, transact};
use crate::computer::WindowTarget;
use serde_json::{Value, json};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const BAR: &str = "live-bar";
const INK: &str = "live-ink";
static SINGLE: OnceLock<fn(&AppHandle)> = OnceLock::new();
static FIRST_SPACE: Mutex<Option<Instant>> = Mutex::new(None);
#[cfg(windows)]
pub(crate) static ACTIVE_SESSION: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub(super) struct Surface {
    front: Option<WindowTarget>,
    tool: Option<Value>,
    epoch: u64,
    last: Option<(u64, u64, usize, Option<(i32, i32, i32, i32)>)>,
    side: i8,
    dims: (i32, i32),
    #[cfg(windows)]
    scroll: Option<(i32, i32)>,
}

pub(crate) fn shortcut() -> Shortcut {
    "Alt+Space".parse().expect("Live shortcut")
}

pub(crate) fn register(app: &AppHandle, quick: &str, main: &str) {
    let key = shortcut();
    if main.parse::<Shortcut>().ok() == Some(key) {
        let _ = SINGLE.set(crate::on_main_hotkey);
    } else if quick.parse::<Shortcut>().ok() == Some(key) {
        let _ = SINGLE.set(crate::on_hotkey);
    } else if let Err(e) = app.global_shortcut().register(key) {
        crate::log!("Live: shortcut unavailable: {e}");
    }
}

pub(crate) fn single_space(app: &AppHandle, expected: Option<Instant>) {
    let fired = FIRST_SPACE
        .lock()
        .unwrap()
        .take_if(|t| expected.is_none_or(|e| e == *t));
    if fired.is_some()
        && let Some(single) = SINGLE.get()
    {
        single(app);
    }
}

// Releasing Alt on Windows or reaching the timeout commits a single press.
// A second press consumes the pending one before either can open the panel.
fn first_space(pending: &mut Option<Instant>) -> Option<Instant> {
    if pending.take().is_some() {
        return None;
    }
    *pending = Some(Instant::now());
    *pending
}

pub(crate) fn alt_space(app: &AppHandle) {
    let first = first_space(&mut FIRST_SPACE.lock().unwrap());
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(at) = first {
            tokio::time::sleep(Duration::from_millis(350)).await;
            let app = handle.clone();
            let _ = handle.run_on_main_thread(move || single_space(&app, Some(at)));
        } else if let Err(e) = live_show(handle).await {
            crate::log!("Live: {e}");
        }
    });
}

pub(crate) fn escape(app: &AppHandle) -> bool {
    let Some(w) = app.get_webview_window(BAR) else {
        return false;
    };
    w.emit("live:escape", ()).is_ok()
}

// The bar normally leaves focus in the user's app. Observe Esc without
// reserving it as a system shortcut, so that app still gets its own Esc.
#[cfg(target_os = "macos")]
fn monitor_escape(app: &AppHandle, enabled: bool) {
    use objc2::{rc::Retained, runtime::AnyObject};
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags as Flags};
    use std::{cell::Cell, ptr::NonNull};
    thread_local! {
        static MONITOR: Cell<Option<Retained<AnyObject>>> = const { Cell::new(None) };
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(token) = MONITOR.take() {
            unsafe { NSEvent::removeMonitor(&token) };
        }
        if enabled {
            let handler = block2::RcBlock::new(move |event: NonNull<NSEvent>| {
                let event = unsafe { event.as_ref() };
                if event.keyCode() == 53
                    && !event.isARepeat()
                    && !event
                        .modifierFlags()
                        .intersects(Flags::Command | Flags::Control | Flags::Option | Flags::Shift)
                {
                    escape(&handle);
                }
            });
            MONITOR.set(NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                NSEventMask::KeyDown,
                &handler,
            ));
        }
    });
}

fn window(app: &AppHandle, label: &str) -> Result<WebviewWindow, String> {
    if let Some(w) = app.get_webview_window(label) {
        return Ok(w);
    }
    let bar = label == BAR;
    let w = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
        .title(if bar {
            "Fairy Live"
        } else {
            "Fairy Live · Ink"
        })
        .inner_size(248., 70.)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .resizable(false)
        .skip_taskbar(true)
        .content_protected(true)
        .focused(false)
        .focusable(false)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    if !bar || crate::cu_overlay::sending_input() {
        w.set_ignore_cursor_events(true)
            .map_err(|e| e.to_string())?;
    }
    let h = app.clone();
    w.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = h.emit_to(BAR, "live:collapse", ());
        }
    });
    Ok(w)
}

static OPENING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[tauri::command]
pub(crate) async fn live_show(app: AppHandle) -> Result<View, String> {
    let _guard = OPENING.lock().await;
    let existing = app.get_webview_window(BAR).is_some();
    if let Some(st) = app.try_state::<crate::App>() {
        let prev = st.inner.lock().unwrap().prev_focus;
        if app
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false))
        {
            crate::hide(&app, false);
            #[cfg(windows)]
            crate::computer::restore_live_focus(prev);
            #[cfg(not(windows))]
            crate::context::restore_focus(prev);
        }
    }
    let front = external();
    let view = super::live_open(app.clone());
    let service = app.state::<Service>();
    {
        let mut ui = service.3.lock().unwrap();
        if front.is_some() {
            ui.track(front);
        }
    }
    if let Err(e) = window(&app, INK).and_then(|_| window(&app, BAR)) {
        if !existing {
            let _ = super::live_close(app.clone(), view.session);
        }
        return Err(e);
    }
    #[cfg(windows)]
    ACTIVE_SESSION.store(view.session, Ordering::Release);
    #[cfg(target_os = "macos")]
    if !existing {
        monitor_escape(&app, true);
    }
    if existing && let Some(w) = app.get_webview_window(BAR) {
        let _ = w.show();
        let _ = w.emit("live:listen", ());
    }
    Ok(view)
}

pub(super) fn destroy(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    monitor_escape(app, false);
    #[cfg(windows)]
    {
        ACTIVE_SESSION.store(0, Ordering::Release);
        BUSY.store(false, Ordering::Release);
    }
    for label in [INK, BAR] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.set_ignore_cursor_events(true);
            let _ = w.destroy();
        }
    }
    *app.state::<Service>().3.lock().unwrap() = Surface::default();
}

#[cfg(any(windows, target_os = "macos"))]
fn external() -> Option<WindowTarget> {
    #[cfg(all(test, windows))]
    if let Some(w) = *super::smoke::FIXTURE.lock().unwrap() {
        return Some(w);
    }
    crate::computer::live_front().filter(|w| w.pid != std::process::id() as i64 && !w.is_desktop())
}
#[cfg(not(any(windows, target_os = "macos")))]
fn external() -> Option<WindowTarget> {
    None
}

fn rect(w: WindowTarget) -> Option<(i32, i32, i32, i32)> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let g = crate::computer::live_geometry(w).ok()?;
        let (x, y, width, height) = g.rect;
        let k = if cfg!(target_os = "macos") {
            g.scale
        } else {
            1.
        };
        if !k.is_finite() || k <= 0. || width < 2. || height < 2. || x < -30000. || y < -30000. {
            return None;
        }
        Some((
            (x * k).round() as i32,
            (y * k).round() as i32,
            (width * k).round() as i32,
            (height * k).round() as i32,
        ))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = w;
        None
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn input_target(app: &AppHandle) -> Option<WindowTarget> {
    let service = app.state::<Service>();
    let mut ui = service.3.lock().unwrap();
    let w = external().or(ui.front);
    ui.tool = None;
    release(app, w);
    w
}

fn release(app: &AppHandle, w: Option<WindowTarget>) {
    if let Some(bar) = app.get_webview_window(BAR) {
        let _ = bar.set_focusable(false);
    }
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(w) = w
        && external().is_none()
        && rect(w).is_some()
    {
        #[cfg(windows)]
        crate::computer::restore_live_focus(crate::context::PrevFocus(w.id as isize));
        #[cfg(target_os = "macos")]
        crate::context::restore_focus(crate::context::PrevFocus(w.pid as isize));
    }
}

fn place_bar(app: &AppHandle, bar: &WebviewWindow, ui: &Surface) {
    let anchor = ui
        .front
        .and_then(rect)
        .map(|(x, y, w, h)| ((x + w / 2) as f64, (y + h / 2) as f64));
    let at = anchor.or_else(|| app.cursor_position().ok().map(|p| (p.x, p.y)));
    let Some(m) = at
        .and_then(|(x, y)| app.monitor_from_point(x, y).ok().flatten())
        .or_else(|| bar.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())
    else {
        return;
    };
    let work = m.work_area();
    let k = m.scale_factor();
    let w = ((ui.dims.0 as f64 * k).ceil() as i32).min(work.size.width as i32);
    let h = ((ui.dims.1 as f64 * k).ceil() as i32).min(work.size.height as i32);
    let remain = work.size.width as i32 - w;
    let x = work.position.x
        + match ui.side {
            -1 => 0,
            1 => remain,
            _ => remain / 2,
        };
    crate::set_frame(
        bar,
        x,
        work.position.y,
        w,
        h,
        (w as f64 / k, h as f64 / k),
        false,
    );
}

#[tauri::command]
pub(crate) fn live_place(
    app: AppHandle,
    window: WebviewWindow,
    width: i32,
    height: i32,
    side: String,
) -> Result<(), String> {
    if window.label() != BAR {
        return Err("无效的 Live 窗口".into());
    }
    let service = app.state::<Service>();
    let mut ui = service.3.lock().unwrap();
    ui.side = match side.as_str() {
        "left" => -1,
        "right" => 1,
        _ => 0,
    };
    ui.dims = (width.clamp(80, 960), height.clamp(40, 960));
    place_bar(&app, &window, &ui);
    if !window.is_visible().unwrap_or(false) {
        window.show().map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Surface {
    fn track(&mut self, front: Option<WindowTarget>) -> bool {
        if front != self.front {
            self.front = front;
            self.epoch += 1;
            self.tool = None;
            #[cfg(windows)]
            {
                self.scroll = None;
            }
            return true;
        }
        false
    }

    fn render(
        &mut self,
        app: &AppHandle,
        bar: &WebviewWindow,
        board: &ink::Board,
        force: bool,
    ) -> Result<Value, String> {
        let count = board.for_window(self.front).len();
        let area = if count > 0 || self.tool.is_some() {
            self.front.and_then(rect)
        } else {
            None
        };
        let stamp = (self.epoch, board.version, count, area);
        if self.last == Some(stamp) && !force {
            return Ok(Value::Null);
        }
        if area.is_some() && self.last.as_ref().and_then(|s| s.3) != area && self.dims.0 > 0 {
            place_bar(app, bar, self);
        }
        let overlay = app.get_webview_window(INK).ok_or("标注窗口未就绪")?;
        let active = self.tool.is_some();
        let payload = json!({"epoch":self.epoch,"board":board.snapshot(self.front),
            "tool":self.tool});
        if let Some((x, y, w, h)) = area {
            overlay
                .set_ignore_cursor_events(!active)
                .map_err(|e| e.to_string())?;
            if self.last.as_ref().and_then(|s| s.3) != area {
                let k = overlay.scale_factor().unwrap_or(1.);
                crate::set_frame(&overlay, x, y, w, h, (w as f64 / k, h as f64 / k), false);
            }
            if !overlay.is_visible().unwrap_or(false) {
                overlay.show().map_err(|e| e.to_string())?;
            }
            // A window-sized draw surface must never cover its own Done/Exit buttons.
            #[cfg(windows)]
            if let Ok(hwnd) = bar.hwnd() {
                use windows::Win32::UI::WindowsAndMessaging::*;
                let _ = unsafe {
                    SetWindowPos(
                        windows::Win32::Foundation::HWND(hwnd.0 as *mut _),
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
                    )
                };
            }
            #[cfg(not(windows))]
            let _ = bar.set_always_on_top(true);
        } else {
            let _ = overlay.set_ignore_cursor_events(true);
            if overlay.is_visible().unwrap_or(false) {
                let _ = overlay.hide();
            }
        }
        overlay
            .emit("live:canvas", &payload)
            .map_err(|e| e.to_string())?;
        self.last = Some(stamp);
        Ok(payload)
    }
}

/// The bar samples foreground identity, never pixels. A changed window cancels
/// the drawing mode. A delayed stroke carries its original surface epoch.
#[tauri::command]
pub(crate) fn live_surface(
    app: AppHandle,
    window: WebviewWindow,
    session: u64,
    cmd: Value,
) -> Result<Value, String> {
    let op = cmd["op"].as_str().unwrap_or("");
    if window.label() != BAR && !(window.label() == INK && matches!(op, "edit" | "sync" | "notice"))
    {
        return Err("不支持的操作".into());
    }
    let bar = app.get_webview_window(BAR).ok_or("Live 浮条已关闭")?;
    let service = app.state::<Service>();
    let mut ui = service.3.lock().unwrap();
    if op == "notice" {
        let _ = bar.emit("live:notice", cmd["text"].as_str().unwrap_or("无法标注"));
        return Ok(Value::Null);
    }
    let mut front = external();
    // Placing text can move focus from the bar to the ink window.
    if front.is_none()
        && (bar.is_focused().unwrap_or(false)
            || app
                .get_webview_window(INK)
                .is_some_and(|w| w.is_focused().unwrap_or(false)))
    {
        front = ui.front;
    }
    let lost = ui.tool.is_some() && front != ui.front;
    if ui.track(front) && ui.dims.0 > 0 {
        place_bar(&app, &bar, &ui);
    }
    let front = ui.front;
    let mut hold = lost.then_some(false);
    match op {
        "tick" | "sync" => {}
        "focus" | "release" => {
            let typing = op == "focus";
            if cmd["annotation"] != true {
                ui.tool = None;
                hold = Some(typing);
            }
            if typing {
                bar.set_focusable(true).map_err(|e| e.to_string())?;
                bar.set_focus().map_err(|e| e.to_string())?;
            } else {
                release(&app, front);
            }
        }
        "tool" => {
            let tool = cmd.get("tool").filter(|t| !t.is_null()).cloned();
            if let Some(t) = &tool {
                if front.and_then(rect).is_none() {
                    return Err("请切到一个可见窗口后再标注。".into());
                }
                if !matches!(
                    t["mode"].as_str(),
                    Some("pen" | "box" | "oval" | "text" | "highlight" | "arrow")
                ) || t.to_string().len() > 2048
                {
                    return Err("无效的画笔设置".into());
                }
            }
            hold = Some(tool.is_some());
            ui.tool = tool;
            if !ui.tool.as_ref().is_some_and(|t| t["mode"] == "text") {
                release(&app, front);
            }
        }
        "edit" => {
            if cmd["epoch"].as_u64() != Some(ui.epoch) {
                return Err("窗口已变化，请重新圈选。".into());
            }
            let edit = serde_json::from_value::<ink::Edit>(cmd["edit"].clone())
                .map_err(|_| "无效的标注")?;
            if matches!(edit, ink::Edit::Add { .. }) && (window.label() != INK || ui.tool.is_none())
            {
                return Err("标注模式已结束".into());
            }
            transact(&app, session, |s| s.board.apply(front, vec![edit], true))?;
        }
        _ => return Err("未知的 Live 操作".into()),
    }
    if let Some(hold) = hold {
        transact(&app, session, |s| {
            s.interactive = hold;
            Ok(())
        })?;
    }
    let board = {
        let mut host = service.0.lock().unwrap();
        let s = host
            .session
            .as_mut()
            .filter(|s| s.id == session)
            .ok_or("Live 会话已结束")?;
        s.board.expire();
        #[cfg(windows)]
        if let Some(w) = front
            && !s.board.for_window(front).is_empty()
        {
            let offset = scroll_offset(w);
            if offset.is_some() && ui.scroll.is_some() && ui.scroll != offset {
                s.board.scrolled(w);
            }
            ui.scroll = offset;
        } else {
            ui.scroll = None;
        }
        s.board.clone()
    };
    ui.render(&app, &bar, &board, op != "tick")
}

// Native scroll bars expose offsets without reading pixels or text. Custom
// viewports may expose neither; agent-driven scrolling also invalidates ink.
#[cfg(windows)]
fn scroll_offset(w: WindowTarget) -> Option<(i32, i32)> {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    let pos = |bar| {
        let mut info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_POS,
            ..Default::default()
        };
        unsafe { GetScrollInfo(HWND(w.id as *mut _), bar, &mut info) }
            .ok()
            .map(|_| info.nPos)
    };
    match (pos(SB_HORZ), pos(SB_VERT)) {
        (None, None) => None,
        (x, y) => Some((x.unwrap_or_default(), y.unwrap_or_default())),
    }
}

#[cfg(test)]
#[test]
fn double_space_consumes_the_pending_panel_shortcut() {
    assert_eq!(shortcut(), "Alt+Space".parse().unwrap());
    let mut pending = None;
    assert!(first_space(&mut pending).is_some());
    assert!(first_space(&mut pending).is_none());
    assert!(pending.is_none());
    assert!(first_space(&mut pending).is_some());
}
