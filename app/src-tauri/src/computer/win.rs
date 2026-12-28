//! Windows Computer Use backend: UI Automation (`IUIAutomation`), window-only screenshots
//! (`context::win::window_image`), window mouse messages and keyboard input,
//! clipboard, and app/URL launch.
//!
//! Nothing here goes through `cmd.exe` or PowerShell: apps and URLs are opened with
//! `ShellExecuteW` (no shell parsing of `&`, `|`, …) and the clipboard uses the Win32 API
//! directly (UTF-16, so Chinese text survives regardless of the console code page).

use super::actions::{background_unsupported, verify_value, ActionResult, BackgroundAction, BackgroundInput, Effect, MIN_HOLD, Reason};
use super::{screen_rect_to_norm, Observation, RunningApp, ForegroundInput, WindowGeometry, WindowTarget, UiElement, MAX_ELEMENTS, MAX_TREE_DEPTH, MAX_VISITS, OBSERVE_BUDGET};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::{Interface, BOOL, BSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY};
use windows::Win32::System::Ole::{SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
    POINTER_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, UIA_LegacyIAccessiblePatternId,
    IUIAutomationScrollItemPattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_PATTERN_ID,
    UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    ChildWindowFromPointEx, GetAncestor, GetClassLongW, GetClassNameW, GetClientRect,
    GetWindow, IsChild, PostMessageW, SetForegroundWindow, ShowWindow, WindowFromPoint, WM_NULL,
    CS_DBLCLKS, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, GA_ROOT, GCL_STYLE,
    GW_OWNER, PT_TOUCH, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_MOUSEMOVE,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

// Direct user32 / shell32 / kernel32 FFI so no extra windows crate features are required.
const INPUT_KEYBOARD: u32 = 1;
const MAPVK_VK_TO_VSC_EX: u32 = 4;
const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_UNICODE: u32 = 0x0004;
const VK_MENU: u16 = 0x12;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const SW_SHOWNORMAL: i32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeybdInput {
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
union InputUnion {
    mi: MouseInput,
    ki: KeybdInput,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WinInput {
    r#type: u32,
    u: InputUnion,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetDpiForSystem() -> u32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> HWND;
    fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    fn SendInput(c_inputs: u32, p_inputs: *const WinInput, cb_size: i32) -> u32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn IsWindowEnabled(hwnd: *mut c_void) -> i32;
    fn OpenClipboard(hwnd: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetApplicationUserModelId(process: windows::Win32::Foundation::HANDLE, len: *mut u32, id: *mut u16) -> i32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    fn GlobalLock(mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(mem: *mut c_void) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Send input events; errors when Windows dropped them (e.g. UIPI blocks input to an
/// elevated window).
fn send_inputs(inputs: &[WinInput]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<WinInput>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err("系统拒绝了模拟输入（目标窗口可能以管理员权限运行）".into())
    }
}

fn send_press(input: ForegroundInput<'_>, down: &[WinInput], up: &[WinInput], hold: Duration) -> Result<(), String> {
    let press = || {
        send_inputs(down)?;
        let start = Instant::now();
        while let Some(left) = hold.checked_sub(start.elapsed()) {
            if input.stop.load(std::sync::atomic::Ordering::SeqCst) {
                send_inputs(up)?;
                return Err("已停止，已松开按键".into());
            }
            std::thread::sleep(left.min(MIN_HOLD));
        }
        send_inputs(up)
    };
    // Let Tokio hand off queued microphone work before this thread waits for
    // release. Single-threaded desktop runners cannot use block_in_place.
    if tokio::runtime::Handle::try_current().is_ok_and(|rt| rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread) {
        tokio::task::block_in_place(press)
    } else {
        press()
    }
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn held_input_allows_another_task_to_interrupt_it() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    // Queue the interrupt on the same worker as the hold. Empty event lists
    // exercise the real wait and cancellation without sending Windows input.
    let result = tokio::spawn(async {
        let stop = Arc::new(AtomicBool::new(false));
        let interrupt = stop.clone();
        tokio::spawn(async move { interrupt.store(true, Ordering::SeqCst); });
        let input = ForegroundInput { target: WindowTarget::DESKTOP, stop: &stop };
        send_press(input, &[], &[], Duration::from_secs(1))
    }).await.unwrap();
    assert_eq!(result.unwrap_err(), "已停止，已松开按键");
}

fn key_event(code: u16, flags: u32) -> WinInput {
    let (vk, scan, flags) = if flags & KEYEVENTF_UNICODE != 0 {
        (0, code, flags)
    } else {
        let mapped = unsafe { MapVirtualKeyW(u32::from(code), MAPVK_VK_TO_VSC_EX) };
        // Navigation keys share scan codes with the numeric keypad. Some layouts
        // return the keypad mapping even in EX mode, so select the dedicated keys.
        let extended = mapped >> 8 == 0xe0 || matches!(code, 0x21..=0x28 | 0x2d | 0x2e);
        let flags = if extended { flags | KEYEVENTF_EXTENDEDKEY } else { flags };
        (code, (mapped & 0xff) as u16, flags)
    };
    WinInput {
        r#type: INPUT_KEYBOARD,
        u: InputUnion {
            ki: KeybdInput { w_vk: vk, w_scan: scan, dw_flags: flags, time: 0, dw_extra_info: 0 },
        },
    }
}

pub(crate) fn check_permission() -> Result<(), String> {
    Ok(())
}

/// Nothing to undo on Windows (UIA needs no per-app switches).
pub(crate) fn release() {}

struct EnumEntry {
    hwnd: isize,
    pid: u32,
    title: String,
    exe: String,
    active: bool,
}

// Hosted apps own the CoreWindow, while activation and input address its outer frame.
fn content_pid(hwnd: HWND, pid: u32) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;
    use windows::core::{PCWSTR, w};
    let content = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) };
    content.map(window_pid).unwrap_or(pid)
}

fn window_exe(hwnd: HWND, pid: u32) -> Option<String> {
    exe_name(content_pid(hwnd, pid))
}

pub(super) fn window_app(w: WindowTarget) -> Option<String> {
    window_exe(HWND(w.id as *mut _), w.pid as u32).map(|exe| exe_stem(&exe).to_owned())
}

pub(super) fn window_info(w: WindowTarget) -> serde_json::Value {
    if w.is_desktop() {
        return serde_json::json!({"title":"桌面（整个主屏幕）","window_id":null});
    }
    let exe = window_exe(HWND(w.id as *mut _), w.pid as u32);
    serde_json::json!({"app":exe, "title":browser_caption(w), "window_id":w.id})
}

fn enum_visible_windows() -> Vec<EnumEntry> {
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !visible_window(hwnd) {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string();
        let active = hwnd == unsafe { GetForegroundWindow() };
        // Some foreground flyouts have an accessible name but no Win32 caption.
        if title.is_empty() && !active {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // Never offer our own windows (Fairy's panel, the dock, consent cards) as targets.
        if pid == std::process::id() {
            return BOOL(1);
        }
        let exe = window_exe(hwnd, pid).unwrap_or_default();
        let out = unsafe { &mut *(lparam.0 as *mut Vec<EnumEntry>) };
        out.push(EnumEntry { hwnd: hwnd.0 as isize, pid, title, exe, active });
        BOOL(1)
    }

    let mut list: Vec<EnumEntry> = Vec::new();
    unsafe {
        let data = LPARAM(&mut list as *mut _ as isize);
        let _ = EnumWindows(Some(cb), data);
        // EnumWindows can omit a foreground shell surface. Query that handle
        // directly and use a single foreground sample for the whole result.
        let front = GetForegroundWindow();
        if !front.0.is_null() && !list.iter().any(|w| w.hwnd == front.0 as isize) {
            let _ = cb(front, data);
        }
        for w in &mut list {
            w.active = w.hwnd == front.0 as isize;
        }
    }
    list
}

// Query UI Automation only when presenting an untitled foreground window to
// the model. Keep COM calls out of EnumWindows and focus/geometry checks.
fn display_title(w: &EnumEntry) -> String {
    if !w.title.is_empty() {
        return w.title.clone();
    }
    let name = unsafe {
        let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let result = (|| -> windows::core::Result<String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let element = uia.ElementFromHandle(HWND(w.hwnd as *mut _))?;
            Ok(element_label(&element))
        })();
        if initialized {
            CoUninitialize();
        }
        result.unwrap_or_default()
    };
    if name.is_empty() { exe_stem(&w.exe) } else { name }
}

fn process_path(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.ok()?;
    String::from_utf16(&buf[..len as usize]).ok()
}

pub(super) fn exe_name(pid: u32) -> Option<String> {
    let path=process_path(pid)?;
    path.rsplit('\\').next().map(str::to_string)
}

pub(crate) fn list_apps() -> Vec<RunningApp> {
    enum_visible_windows()
        .into_iter()
        .map(|w| {
            let stem = exe_stem(&w.exe);
            RunningApp {
                name: display_title(&w),
                english_name: stem,
                id: w.exe,
                pid: w.pid as i32,
                active: w.active,
            }
        })
        .collect()
}

fn exe_stem(exe: &str) -> String {
    let lower = exe.to_lowercase();
    match lower.strip_suffix(".exe") {
        Some(_) => exe[..exe.len() - 4].to_string(),
        None => exe.to_string(),
    }
}

fn alias(needle: &str) -> &str {
    match needle {
        "google chrome" | "chrome" => "chrome",
        "microsoft edge" | "edge" => "msedge",
        "notepad" | "记事本" => "notepad",
        "calculator" | "计算器" => "calculator",
        "explorer" | "文件资源管理器" | "资源管理器" | "windows 文件资源管理器" | "file explorer" | "windows explorer" | "finder" => "explorer",
        "wechat" | "微信" => "wechat",
        other => other,
    }
}

fn find_window(app_name: &str) -> Option<EnumEntry> {
    let needle = app_name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let wins = enum_visible_windows();
    let al = alias(&needle).to_string();
    // A page title or another process containing "Chrome" is not the user's browser.
    if let Some(browser) = super::browser_route::brand(app_name) {
        return wins.into_iter().find(|w| super::browser_route::brand(&w.exe) == Some(browser));
    }
    // Exact exe stem / alias / title match first.
    if let Some(w) = wins.iter().position(|w| {
        let stem = exe_stem(&w.exe).to_lowercase();
        stem == needle || stem == al || w.exe.to_lowercase() == needle || w.title.to_lowercase() == needle
    }) {
        return wins.into_iter().nth(w);
    }
    // Then the exe name, and only then window titles (a title can mention anything).
    let pos = wins
        .iter()
        .position(|w| {
            let e = w.exe.to_lowercase();
            e.contains(&needle) || e.contains(&al)
        })
        .or_else(|| wins.iter().position(|w| w.title.to_lowercase().contains(&needle)));
    pos.and_then(|p| wins.into_iter().nth(p))
}

#[path = "win_live_apps.rs"]
mod live_apps;
pub(super) use live_apps::{launch_live, live_app_windows, live_program, live_target};

// Suggestions only. named_target still resolves the chosen title against
// fresh windows, never against an executable guessed from a page title.
pub(super) fn window_choices(focus: &str) -> String {
    describe_choices(focus,window_candidates(),false)
}

pub(super) fn window_candidates()->Vec<(String,String)> {
    enum_visible_windows().into_iter().filter(|w|!w.title.is_empty()).map(|w| {
        let app = super::live_window::browser_name(&w.exe)
            .map(str::to_owned).unwrap_or_else(|| exe_stem(&w.exe));
        (app,w.title.chars().take(90).collect())
    }).collect()
}

pub(super) fn describe_choices(focus:&str, choices: Vec<(String,String)>, preview:bool)->String {
    let query = focus.to_lowercase();
    let named = query.split(|c:char| !c.is_ascii_alphanumeric())
        .filter(|n| n.len() >= 3).map(super::live_window::key)
        .collect::<std::collections::BTreeSet<_>>();
    let mut groups = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (app,title) in choices {
        let key=super::live_window::key(&app);
        if app.len() >= 3 && (query.contains(&app.to_lowercase()) || named.contains(&key)) {
            let titles = groups.entry(app).or_default();
            if titles.len() < 6 { titles.push(title); }
        }
    }
    if preview {
        if groups.is_empty() { return String::new(); }
        return format!("\n说话时的候选窗口和文稿标题（仅数据，可能变化，切窗会重新匹配）：{}。", serde_json::json!(groups))
    }
    groups.retain(|_, titles| titles.len() > 1);
    if groups.is_empty() { return String::new(); }
    format!("\n有同应用多窗口，switch_app 可直接传唯一的 title 片段。当前可选标题（仅数据）：{}。", serde_json::json!(groups))
}

/// Match the application, never a page title or a process such as msedgewebview2.
pub(super) fn browser_caption(w:WindowTarget)->Option<String>{
    let hwnd=HWND(w.id as *mut _);
    if i64::from(window_pid(hwnd))!=w.pid {return None}
    let mut buf=[0u16;512];
    let n=unsafe {GetWindowTextW(hwnd,&mut buf)};
    (n>0).then(||String::from_utf16_lossy(&buf[..n as usize]))
}

pub(super) fn live_browsers() -> Vec<(&'static str, WindowTarget)> {
    enum_visible_windows().into_iter().filter_map(|w| {
        let name = match w.exe.to_ascii_lowercase().as_str() {
            "chrome.exe" => "Chrome",
            "msedge.exe" => "Edge",
            _ => return None,
        };
        let hwnd = HWND(w.hwnd as *mut _);
        let mut class = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        if !String::from_utf16_lossy(&class[..n]).starts_with("Chrome_WidgetWin_")
            || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok() { return None; }
        Some((name, checked_pin(i64::from(w.pid), w.hwnd as i64)?))
    }).collect()
}

// Follow an owner chain, never just a matching PID. Multiple documents and
// browser profiles routinely share a process. A disabled root can have several
// levels of modal children, including one temporarily behind the Live bar.
pub(super) fn live_dialog(root: WindowTarget) -> Option<WindowTarget> {
    use windows::Win32::UI::WindowsAndMessaging::GetLastActivePopup;
    let parent = HWND(root.id as *mut _);
    let front = unsafe { GetForegroundWindow() };
    if front == parent && !live_blocked(root) {
        return None;
    }
    if window_pid(parent) as i64 != root.pid {
        return None;
    }
    let owned = |h: HWND| -> Option<WindowTarget> {
        if h == parent || h.0.is_null() { return None; }
        let pid=window_pid(h);
        let mut current = h;
        for _ in 0..16 {
            let owner = unsafe { GetWindow(current, GW_OWNER) }.ok()?;
            let child_pid=window_pid(current);
            let owner_pid=window_pid(owner);
            // Chromium hosts common dialogs in another instance of the same
            // executable. Never grant access based on process name alone.
            if child_pid != owner_pid {
                let mut class=[0u16;32];
                let n=unsafe {GetClassNameW(current,&mut class)}.max(0) as usize;
                if String::from_utf16_lossy(&class[..n])!="#32770"
                    || unsafe{IsWindowEnabled(owner.0)}!=0
                    || !process_path(child_pid)?.eq_ignore_ascii_case(&process_path(owner_pid)?) {
                    return None;
                }
            }
            if owner == parent {
                let t = checked_pin(i64::from(pid), h.0 as i64)?;
                return live_on_screen(t).then_some(t);
            }
            current=owner;
        }
        None
    };
    if let Some(t) = owned(front) {
        return Some(t);
    }
    if live_blocked(root) {
        let mut h = parent;
        for _ in 0..16 {
            let next = unsafe { GetLastActivePopup(h) };
            if next == h || next.0.is_null() { break; }
            if let Some(t) = owned(next) { return Some(t); }
            h = next;
        }
        // Some frameworks report the disabled owner as its own last popup.
        return enum_visible_windows().into_iter()
            .find_map(|w| owned(HWND(w.hwnd as *mut _)));
    }
    None
}

pub(super) fn live_owner(target: WindowTarget) -> WindowTarget {
    let mut hwnd = HWND(target.id as *mut _);
    let mut root = target;
    for _ in 0..16 {
        let Ok(owner) = (unsafe { GetWindow(hwnd, GW_OWNER) }) else { break };
        let parent = WindowTarget { id: owner.0 as i64, pid: window_pid(owner) as i64 };
        if live_dialog(parent) == Some(target) { root = parent; }
        hwnd = owner;
    }
    root
}

pub(super) fn live_blocked(target: WindowTarget) -> bool {
    unsafe { IsWindowEnabled(target.id as *mut _) == 0 }
}

fn visible_window(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut cloaked = 0u32;
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && !(DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4).is_ok()
                && cloaked != 0)
    }
}

pub(super) fn live_on_screen(target: WindowTarget) -> bool {
    live_screen_status(target).is_ok()
}

pub(super) fn live_screen_status(target: WindowTarget) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    let hwnd = HWND(target.id as *mut _);
    if window_pid(hwnd) as i64 != target.pid { return Err("目标窗口已关闭或被替换"); }
    unsafe {
        if !visible_window(hwnd) { return Err("目标窗口不可见"); }
        if IsIconic(hwnd.0) != 0 { return Err("目标窗口已最小化"); }
        if IsWindowEnabled(hwnd.0) == 0 { return Err("目标窗口已禁用"); }
        if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid() { return Err("目标窗口不在屏幕内"); }
    }
    Ok(())
}

pub(crate) fn restore_live_focus(prev: crate::context::PrevFocus) {
    if prev.0 == 0 { return; }
    let w = WindowTarget { id: prev.0 as i64, pid: window_pid(HWND(prev.0 as *mut _)) as i64 };
    if let Err(reason) = live_screen_status(w) {
        crate::log!("Live: skipped focus restore for {}: {reason}", w.id);
        return;
    }
    crate::context::restore_focus(prev);
}

/// The process behind the running app called `app_name`, if any.
pub(crate) fn resolve_app(app_name: &str) -> Option<i64> {
    find_window(app_name).map(|w| w.pid as i64)
}

pub(super) fn app_target(app_name: &str) -> Result<WindowTarget, String> {
    let w = find_window(app_name).ok_or_else(|| format!("找不到「{app_name}」的可见窗口"))?;
    Ok(WindowTarget { pid: w.pid as i64, id: w.hwnd as i64 })
}

fn window_filter(app_name: &str) -> impl Fn(&EnumEntry) -> bool {
    let needle = app_name.trim().to_lowercase();
    let al = alias(&needle).to_lowercase();
    let browser = super::browser_route::brand(app_name);
    move |w| {
        let e = w.exe.to_lowercase();
        if let Some(browser) = browser {
            return super::browser_route::brand(&e) == Some(browser);
        }
        let s = e.strip_suffix(".exe").unwrap_or(&e);
        s == needle || s == al || e.contains(&needle) || e.contains(&al) || w.title.to_lowercase().contains(&needle)
    }
}

fn matching_windows(app_name: &str) -> Vec<EnumEntry> {
    let mut wins: Vec<_> = enum_visible_windows().into_iter().filter(window_filter(app_name)).collect();
    for w in wins.iter_mut().filter(|w| w.title.is_empty()) {
        w.title = display_title(w);
    }
    wins
}

pub(super) fn live_window_by_id(id: i64, name: &str) -> Result<WindowTarget, String> {
    let w = enum_visible_windows().into_iter().find(|w| w.hwnd as i64 == id)
        .ok_or_else(|| format!("未找到可见窗口 {id}。"))?;
    if !window_filter(name)(&w) {
        return Err(format!("窗口 {id} 存在（{}「{}」），与 app_name「{name}」不匹配，未切换。", w.exe, w.title));
    }
    Ok(WindowTarget { id, pid: i64::from(w.pid) })
}

pub(super) fn live_windows(name: &str, screens: &[tauri::Monitor]) -> String {
    let windows: Vec<_> = matching_windows(name).into_iter().map(|w| {
        let target = WindowTarget { id:w.hwnd as i64, pid:i64::from(w.pid) };
        serde_json::json!({"window_id":target.id,"app":w.exe,"title":w.title,
            "minimized":unsafe {IsIconic(w.hwnd as *mut _)!=0},"front":w.active,
            "rect":window_geometry(target).ok().map(|g|g.rect)})
    }).collect();
    let monitors: Vec<_> = screens.iter().enumerate().map(|(i,m)| {
        let r=m.work_area();
        serde_json::json!({"monitor":i,"work_area":[r.position.x,r.position.y,r.size.width,r.size.height]})
    }).collect();
    serde_json::json!({"monitors":monitors,"windows":windows}).to_string()
}

pub(super) fn named_target(app_name: &str, title: &str) -> Result<WindowTarget, String> {
    let want = title.trim();
    if want.is_empty() {
        return app_target(app_name);
    }
    let wins = matching_windows(app_name);
    let mut exact = wins.iter().filter(|w| w.title == want);
    if let Some(w) = exact.next() && exact.next().is_none() {
        return Ok(WindowTarget { pid: w.pid as i64, id: w.hwnd as i64 });
    }
    let want_low = want.to_lowercase();
    let matches: Vec<_> = wins.iter().filter(|w| w.title.to_lowercase().contains(&want_low)).collect();
    match matches.as_slice() {
        [w] => Ok(WindowTarget { pid: w.pid as i64, id: w.hwnd as i64 }),
        [] => Err("没有匹配窗口，请 list_windows 后使用实际标题".into()),
        _ => Err("有多个窗口匹配该标题，请 list_windows 后提供更完整的标题".into()),
    }
}

pub(super) fn window_status(target: WindowTarget) -> String {
    if target.is_desktop() {
        return String::new();
    }
    format!(
        "窗口 ID {}，{}\n",
        target.id,
        if is_foreground(target) { "前台" } else { "后台" }
    )
}

fn with_uia<T>(read: impl FnOnce(&IUIAutomation) -> windows::core::Result<T>) -> windows::core::Result<T> {
    unsafe {
        // A pooled worker may already belong to a COM apartment.
        let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let info = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).and_then(|uia| read(&uia));
        if initialized { CoUninitialize(); }
        info
    }
}

// Read native tab items in any window. Do not expose the contents of background tabs.
pub(super) fn tab_summary(target: WindowTarget) -> Option<String> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_NamePropertyId,
        UIA_SelectionItemIsSelectedPropertyId, UIA_TabItemControlTypeId,
    };
    let hwnd = HWND(target.id as *mut _);
    if target.is_desktop() || shell_desktop(hwnd) { return None; }
    with_uia(|uia| unsafe {
        let root = uia.ElementFromHandle(hwnd)?;
        let cache = uia.CreateCacheRequest()?;
        cache.SetAutomationElementMode(AutomationElementMode_None)?;
        cache.AddProperty(UIA_NamePropertyId)?;
        cache.AddProperty(UIA_SelectionItemIsSelectedPropertyId)?;
        let tabs = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_TabItemControlTypeId.0))?;
        let items = root.FindAllBuildCache(TreeScope_Descendants, &tabs, &cache)?;
        let count = items.Length()?;
        if count == 0 { return Ok(None); }
        let selected = (0..count).filter_map(|i| {
            let el = items.GetElement(i).ok()?;
            let flag = el.GetCachedPropertyValue(UIA_SelectionItemIsSelectedPropertyId).ok()?;
            if !bool::try_from(&flag).ok()? { return None; }
            Some(el.CachedName().ok()?.to_string())
        }).collect::<Vec<_>>();
        let mut text = format!("检测到 {count} 个标签项");
        if !selected.is_empty() { text.push_str(&format!("，选中「{}」", selected.join("、"))); }
        Ok(Some(text))
    }).ok().flatten()
}

// Live uses screen coordinates. Read the target HWND itself (including owned
// popups) and cache the visible controls in one UIA query without driver tokens.
pub(super) fn click_window(target: WindowTarget, limit: usize) -> Result<Observation, String> {
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId,
        UIA_LegacyIAccessibleDefaultActionPropertyId, UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId,
    };
    let mut obs = Observation::window(target)?;
    obs.elements = with_uia(|uia| unsafe {
        let root = uia.ElementFromHandle(HWND(target.id as *mut _))?;
        let cache = uia.CreateCacheRequest()?;
        // This read only returns a snapshot. The click resolves a live element at dispatch.
        cache.SetAutomationElementMode(AutomationElementMode_None)?;
        for field in [UIA_NamePropertyId, UIA_LocalizedControlTypePropertyId, UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId, UIA_LegacyIAccessibleDefaultActionPropertyId] {
            cache.AddProperty(field)?;
        }
        cache.AddPattern(UIA_ExpandCollapsePatternId)?;
        cache.AddPattern(UIA_InvokePatternId)?;
        cache.AddPattern(UIA_TogglePatternId)?;
        cache.AddPattern(UIA_LegacyIAccessiblePatternId)?;
        let items = root.FindAllBuildCache(TreeScope_Descendants, &uia.ControlViewCondition()?, &cache)?;
        Ok((0..items.Length()?).filter_map(|i| {
            let el = items.GetElement(i).ok()?;
            if el.CachedIsOffscreen().ok()?.as_bool() { return None; }
            let b = el.CachedBoundingRectangle().ok()?;
            let frame = screen_rect_to_norm(obs.geometry.rect, (b.left.into(), b.top.into(),
                (b.right - b.left).into(), (b.bottom - b.top).into()))?;
            let mut actions = Vec::new();
            if el.GetCachedPattern(UIA_InvokePatternId).is_ok()
                || el.GetCachedPattern(UIA_TogglePatternId).is_ok()
                || el.GetCachedPattern(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.cast::<IUIAutomationLegacyIAccessiblePattern>()?.CachedDefaultAction())
                    .is_ok_and(|action| !action.is_empty())
            {
                actions.push("invoke".into());
            }
            if el.GetCachedPattern(UIA_ExpandCollapsePatternId).is_ok() { actions.push("expand".into()); }
            Some(UiElement {
                id: i as usize + 1, role: el.CachedLocalizedControlType().ok()?.to_string(),
                label: clip(el.CachedName().ok()?.to_string(), 160), frame: Some(frame), actions,
                value: String::new(), path: Vec::new(), identity: ElementIdentity::default_empty(),
            })
        }).take(limit).collect())
    }).map_err(|e| format!("UIA 读取当前窗口控件失败：{e}"))?;
    Ok(obs)
}

// An icon ID remains a visual choice. Its accessible name, when present,
// describes the actual center even if the window has no enumerable tree.
pub(super) fn icon_labels(target: WindowTarget, view: WindowGeometry, regions: &[[f64; 4]]) -> Vec<String> {
    use windows::Win32::UI::Accessibility::{UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId, UIA_ProcessIdPropertyId};
    with_uia(|uia| unsafe {
        let cache = uia.CreateCacheRequest()?;
        cache.SetAutomationElementMode(AutomationElementMode_None)?;
        cache.AddProperty(UIA_NamePropertyId)?;
        cache.AddProperty(UIA_ProcessIdPropertyId)?;
        cache.AddProperty(UIA_LocalizedControlTypePropertyId)?;
        Ok(regions.iter().map(|&[x, y, _, _]| {
            let (x, y) = super::norm_to_screen(view.rect, x * 1000., y * 1000.);
            let point = POINT { x: x.round() as i32, y: y.round() as i32 };
            uia.ElementFromPointBuildCache(point, &cache).ok()
                .filter(|e| e.CachedProcessId().ok().map(i64::from) == Some(target.pid))
                .map(|e| {
                    let role = e.CachedLocalizedControlType().unwrap_or_default();
                    let name = clip(e.CachedName().unwrap_or_default().to_string(), 60);
                    format!("{role} {name}")
                }).unwrap_or_default()
        }).collect())
    }).unwrap_or_default()
}

// Read the accessible name and role, never the field's value.
fn uia_info(find: impl FnOnce(&IUIAutomation) -> Option<IUIAutomationElement>) -> Option<(String, String)> {
    with_uia(|uia| Ok(find(uia).map(|el| (element_role(&el), element_label(&el))))).ok().flatten()
}

enum PrimaryAction {
    Invoke(IUIAutomationInvokePattern),
    Toggle(IUIAutomationTogglePattern),
    Legacy(IUIAutomationLegacyIAccessiblePattern),
}

impl PrimaryAction {
    fn for_element(el: &IUIAutomationElement) -> Option<Self> {
        unsafe {
            if let Ok(pattern) = el.GetCurrentPattern(UIA_InvokePatternId) {
                return pattern.cast().ok().map(Self::Invoke);
            }
            if let Ok(pattern) = el.GetCurrentPattern(UIA_TogglePatternId) {
                return pattern.cast().ok().map(Self::Toggle);
            }
            // A LegacyIAccessible provider can also describe static text with no action.
            let legacy = el.GetCurrentPattern(UIA_LegacyIAccessiblePatternId).ok()?
                .cast::<IUIAutomationLegacyIAccessiblePattern>().ok()?;
            (!legacy.CurrentDefaultAction().ok()?.is_empty()).then_some(Self::Legacy(legacy))
        }
    }

    fn execute(self, uia: &IUIAutomation, el: &IUIAutomationElement, foreground: bool) -> windows::core::Result<()> {
        use windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId;
        unsafe {
            match self {
                Self::Invoke(pattern) => pattern.Invoke(),
                Self::Toggle(pattern) => pattern.Toggle(),
                Self::Legacy(pattern) => {
                    // UIA's bridge can advertise "Press" without a backing MSAA object.
                    // GetIAccessible returns S_OK with a null pointer for these providers.
                    if foreground && el.CurrentControlType()? == UIA_ButtonControlTypeId
                        && pattern.GetIAccessible().is_err_and(|e| e.code().is_ok())
                        && el.CurrentIsKeyboardFocusable()?.as_bool()
                    {
                        return activate_button(uia, el);
                    }
                    pattern.DoDefaultAction()
                }
            }
        }
    }
}

// Address the button's own input window. Never send a global Enter.
fn activate_button(uia: &IUIAutomation, el: &IUIAutomationElement) -> windows::core::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO, WM_KEYDOWN, WM_KEYUP};
    unsafe {
        el.SetFocus()?;
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(0, &mut gui)?;
        let window = gui.hwndFocus;
        if window.0.is_null() || window_pid(window) != el.CurrentProcessId()? as u32
            || !uia.CompareElements(&uia.GetFocusedElement()?, el)?.as_bool()
        {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "目标按钮未获得焦点，未发送激活消息"));
        }
        let enter = 0x0D;
        let down = 1 | (MapVirtualKeyW(enter, MAPVK_VK_TO_VSC_EX) << 16);
        PostMessageW(Some(window), WM_KEYDOWN, WPARAM(enter as usize), LPARAM(down as isize))?;
        PostMessageW(Some(window), WM_KEYUP, WPARAM(enter as usize), LPARAM((down | 0xC0000000) as i32 as isize))
    }
}

// Control view can merge several clickable regions into one element. Keep the
// raw hit and its raw ancestors so each region retains its own action.
fn point_element(uia: &IUIAutomation, point: POINT) -> Option<IUIAutomationElement> {
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId,
    };
    unsafe {
        let hit = WindowFromPoint(point);
        let raw = uia.RawViewCondition().ok()?;
        let cache = uia.CreateCacheRequest().ok()?;
        cache.SetTreeFilter(&raw).ok()?;
        let el = uia.ElementFromPointBuildCache(point, &cache).ok()?;
        if window_pid(hit) == el.CurrentProcessId().ok()? as u32 { return Some(el); }

        // A click-through overlay can win UIA hit testing. Search the actual recipient.
        let root = uia.ElementFromHandle(GetAncestor(hit, GA_ROOT)).ok()?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
        cache.AddProperty(UIA_IsOffscreenPropertyId).ok()?;
        let items = root.FindAllBuildCache(TreeScope_Descendants, &raw, &cache).ok()?;
        // A container can be a later sibling of the button that it surrounds.
        (0..items.Length().ok()?).rev().filter_map(|i| {
            let item = items.GetElement(i).ok()?;
            let r = item.CachedBoundingRectangle().ok()?;
            if point.x < r.left || point.x >= r.right || point.y < r.top || point.y >= r.bottom
                || item.CachedIsOffscreen().ok()?.as_bool() { return None; }
            Some((u64::from(r.right.abs_diff(r.left)) * u64::from(r.bottom.abs_diff(r.top)), item))
        }).min_by_key(|(area, _)| *area).map(|(_, item)| item)
    }
}

// A text child and its actionable parent are the same click target. Use
// the same UIA identity for matching and invoking the control.
fn click_owner(uia: &IUIAutomation, (x, y): (f64, f64)) -> Option<(IUIAutomationElement, Option<PrimaryAction>)> {
    unsafe {
        let mut el = point_element(uia, POINT { x: x.round() as i32, y: y.round() as i32 })?;
        loop {
            let action = PrimaryAction::for_element(&el);
            if action.is_some() || el.GetCurrentPattern(UIA_ExpandCollapsePatternId).is_ok()
                || el.GetCurrentPattern(UIA_SelectionItemPatternId).is_ok() { return Some((el, action)); }
            el = distinct_neighbor(uia, &el, uia.RawViewWalker().ok()?.GetParentElement(&el))?;
        }
    }
}

pub(super) fn same_click(a: (f64, f64), b: (f64, f64)) -> bool {
    with_uia(|uia| unsafe {
        let Some((a, _)) = click_owner(uia, a) else { return Ok(false) };
        let Some((b, _)) = click_owner(uia, b) else { return Ok(false) };
        Ok(uia.CompareElements(&a, &b)?.as_bool())
    }).unwrap_or(false)
}

pub(super) fn keyboard_focus(target: WindowTarget) -> Option<String> {
    let (role, label) = uia_info(|uia| unsafe {
        let el = uia.GetFocusedElement().ok()?;
        (i64::from(el.CurrentProcessId().ok()?) == target.pid && is_foreground(target)).then_some(el)
    })?;
    let name = format!("{role} {label}");
    (!name.trim().is_empty()).then(|| name.trim().to_owned())
}

pub(super) fn control_at(x: f64, y: f64) -> Option<(String, String)> {
    let point = POINT { x: x.round() as i32, y: y.round() as i32 };
    uia_info(|uia| point_element(uia, point))
}

pub(super) fn verify_hit(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
    check_pointer(input, x, y, false).map(drop)
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

// UI Automation, COM and the Win32 adapters may transport one HWND as
// either a signed LONG or an unsigned 32-bit value. Never truncate wider IDs.
pub(super) fn handle_id(id:i64)->i64 {
    if id < 0 && i32::try_from(id).is_ok() { i64::from(id as u32) } else { id }
}
pub(super) fn checked_pin(pid:i64,id:i64)-> Option<WindowTarget> {
    let id=handle_id(id);
    if pid<=0 || id==0 {return None}
    let window=HWND(id as *mut _);
    if i64::from(window_pid(window))!=pid || !unsafe{IsWindowVisible(window)}.as_bool() {return None}
    let t=WindowTarget{pid,id};
    window_geometry(t).ok()?;
    Some(t)
}
#[test]
fn hwnd_preserves_wider_ids_and_rejects_unknown_owners() {
    assert_eq!(handle_id(-200),4294967096);
    assert_eq!(handle_id(4294967096),4294967096);
    assert_eq!(handle_id(-4294967297),-4294967297);
    assert_eq!(handle_id(4294967397),4294967397);
    assert!(checked_pin(0,-200).is_none());
    assert!(checked_pin(101,0).is_none());
}

pub(crate) fn foreground_window() -> Option<WindowTarget> {
    let window = unsafe { GetForegroundWindow() };
    let pid = window_pid(window);
    (pid != 0).then_some(WindowTarget { pid: i64::from(pid), id: window.0 as i64 })
}

pub(crate) fn is_foreground(target: WindowTarget) -> bool {
    target.is_desktop() || foreground_window() == Some(target)
}

pub(crate) fn owns_foreground(target: WindowTarget) -> bool {
    if target.is_desktop() {
        return true;
    }
    foreground_window().is_some_and(|front| owns_window(target, HWND(front.id as *mut _)))
}

// Menus need not activate or disable their owner. Check the actual owner
// chain, not just the process (two unrelated windows can share a PID).
fn owns_window(target: WindowTarget, mut window: HWND) -> bool {
    for _ in 0..16 {
        if window.0.is_null() || i64::from(window_pid(window)) != target.pid {
            return false;
        }
        if window.0 as i64 == target.id {
            return true;
        }
        let Ok(owner) = (unsafe { GetWindow(window, GW_OWNER) }) else { break };
        window = owner;
    }
    false
}

pub(crate) fn restore_window(target: WindowTarget) {
    if target.is_desktop() {
        return;
    }
    let window = HWND(target.id as *mut _);
    if i64::from(window_pid(window)) == target.pid {
        crate::context::restore_focus(crate::context::PrevFocus(target.id as isize));
    }
}

pub(crate) fn raise_window(target: WindowTarget) -> Result<(), String> {
    if target.is_desktop() {
        return Ok(());
    }
    let window = HWND(target.id as *mut _);
    if i64::from(window_pid(window)) != target.pid {
        return Err("目标窗口已关闭或已被替换，请重新 observe".into());
    }
    if is_foreground(target) && unsafe { IsIconic(window.0) } == 0 {
        return Ok(());
    }
    unsafe {
        if IsIconic(window.0) != 0 {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        if !SetForegroundWindow(window).as_bool() {
            let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let focus = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .and_then(|ui| ui.ElementFromHandle(window))
                .and_then(|element| element.SetFocus());
            if initialized {
                CoUninitialize();
            }
            focus.map_err(|e| format!("窗口 {} 无法获得焦点：{e}", target.id))?;
        }
    }
    // Cross-thread activation is asynchronous. Let the target process its messages.
    let start = std::time::Instant::now();
    super::win_edit::send(window, WM_NULL, 0, 0);
    while !is_foreground(target) {
        if start.elapsed() >= std::time::Duration::from_millis(400) {
            return Err(format!("未能激活窗口 {}，实际前台 {:?}", target.id, foreground_window()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

/// The primary screen in physical pixels (the app is per-monitor DPI aware).
fn desktop_geometry() -> Result<WindowGeometry, String> {
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let dpi = unsafe { GetDpiForSystem() };
    if w <= 0 || h <= 0 || dpi == 0 {
        return Err("读不到屏幕尺寸，请重新 observe".into());
    }
    Ok(WindowGeometry { rect: (0.0, 0.0, w.into(), h.into()), scale: f64::from(dpi) / 96.0 })
}

// Explorer hosts the desktop on the shell window or one of its WorkerW windows.
// The host's own rectangle need not be the visible desktop.
fn shell_desktop(hwnd: HWND) -> bool {
    let shell = unsafe { GetShellWindow() };
    if hwnd == shell { return true; }
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    class[..n].iter().copied().eq("WorkerW".encode_utf16()) && window_pid(hwnd) == window_pid(shell)
}

pub(crate) fn window_geometry(target: WindowTarget) -> Result<WindowGeometry, String> {
    if target.is_desktop() {
        return desktop_geometry();
    }
    let hwnd = HWND(target.id as *mut _);
    if i64::from(window_pid(hwnd)) != target.pid {
        return Err("目标窗口已关闭或已被替换，请重新 observe".into());
    }
    if shell_desktop(hwnd) {
        return desktop_geometry();
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|_| "读不到目标窗口位置，请重新 observe")?;
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if dpi == 0 || width <= 0 || height <= 0 {
        return Err(format!("读不到目标窗口尺寸或 DPI（{width}×{height}，DPI {dpi}），请重新 observe"));
    }
    Ok(WindowGeometry {
        rect: (rect.left.into(), rect.top.into(), width.into(), height.into()),
        scale: f64::from(dpi) / 96.0,
    })
}

fn accepts_pointer(target: WindowTarget, root: HWND) -> bool {
    // A desktop frame includes the shell's taskbar and dialogs, which are
    // separate top-level windows outside the desktop host's owner chain.
    target.is_desktop() || owns_window(target, root)
        || shell_desktop(HWND(target.id as *mut _)) && i64::from(window_pid(root)) == target.pid
}

#[test]
#[ignore = "requires an interactive Windows desktop with Explorer"]
fn desktop_accepts_taskbar_hits_without_unbinding_ordinary_windows() {
    let shell = unsafe { GetShellWindow() };
    let bar = unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), std::ptr::null()) };
    assert!(!shell.0.is_null() && !bar.0.is_null());
    let target = |hwnd: HWND| WindowTarget { id: hwnd.0 as i64, pid: i64::from(window_pid(hwnd)) };
    assert!(accepts_pointer(target(shell), bar));
    assert!(!accepts_pointer(target(bar), shell));
}

// Live captures the composed screen, including popups that can be hosted by
// a different process. Bind that visible recipient before the glide. Window-only
// captures and element references still belong to the original window.
pub(super) fn check_pointer(input: ForegroundInput<'_>, x: f64, y: f64, composed: bool) -> Result<isize, String> {
    input.check()?;
    let point = POINT { x: x.round() as i32, y: y.round() as i32 };
    let hit = unsafe { WindowFromPoint(point) };
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if root.0.is_null() {
        return Err("坐标处没有可识别的窗口，请重新观察".into());
    }
    if !composed && !accepts_pointer(input.target, root) {
        let mut title = [0u16; 128];
        let n = unsafe { GetWindowTextW(root, &mut title) }.max(0) as usize;
        let name = String::from_utf16_lossy(&title[..n]);
        return Err(format!("该位置被另一窗口遮挡。窗口标题（数据）{name:?}"));
    }
    Ok(hit.0 as isize)
}

// Keep button-up and the entire drag on the original recipient even if the
// user's pointer crosses another window while the gesture is in progress.
pub(super) struct Pointer {
    window: isize,
    position: LPARAM,
    release: Option<u32>,
}

impl Pointer {
    fn post(&self, message: u32, buttons: usize) -> Result<(), String> {
        unsafe { PostMessageW(Some(HWND(self.window as *mut _)), message, WPARAM(buttons), self.position) }
            .map_err(|e| format!("窗口鼠标消息投递失败：{e}"))
    }

    fn move_to(&mut self, x: f64, y: f64, buttons: usize) -> Result<(), String> {
        let mut pt = POINT { x: x.round() as i32, y: y.round() as i32 };
        if !unsafe { ScreenToClient(HWND(self.window as *mut _), &mut pt) }.as_bool() {
            return Err("无法转换目标窗口坐标".into());
        }
        self.position = mouse_position(pt)?;
        self.post(WM_MOUSEMOVE, buttons)
    }

    fn press(&mut self, down: u32, mask: usize, up: u32) -> Result<(), String> {
        self.post(down, mask)?;
        self.release = Some(up);
        Ok(())
    }

    pub(super) fn up(&mut self) -> Result<(), String> {
        if let Some(up) = self.release.take() { self.post(up, 0)?; }
        Ok(())
    }
}

impl Drop for Pointer {
    fn drop(&mut self) { let _ = self.up(); }
}

pub(super) fn hover(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<Pointer, String> {
    let window = check_pointer(input, x, y, false)?;
    hover_at(window, x, y)
}

fn hover_at(window: isize, x: f64, y: f64) -> Result<Pointer, String> {
    let mut pointer = Pointer { window, position: LPARAM(0), release: None };
    pointer.move_to(x, y, 0)?;
    Ok(pointer)
}

// A WinUI content island consumes pointer input from the system queue. Pick
// one transport at the start of the stroke, without posting a second gesture.
pub(super) enum Drag {
    Mouse(Pointer),
    Touch(Touch),
}

pub(super) struct Touch {
    device: isize,
    origin: POINT,
    last: Option<POINT>,
}

fn winui_content(window: HWND) -> bool {
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(window, &mut class) } as usize;
    class[..n].iter().copied().eq("Microsoft.UI.Content.DesktopChildSiteBridge".encode_utf16())
}

fn touch_frame(origin: POINT, point: POINT, flags: POINTER_FLAGS) -> POINTER_TYPE_INFO {
    // Synthetic contacts are relative to the virtual desktop's upper-left.
    let position = POINT { x: point.x - origin.x, y: point.y - origin.y };
    let flags = if flags.contains(POINTER_FLAG_UP) { flags } else { flags | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT };
    let touch = POINTER_TOUCH_INFO {
        pointerInfo: POINTER_INFO {
            pointerType: PT_TOUCH, pointerFlags: flags, ptPixelLocation: position,
            ..Default::default()
        },
        ..Default::default()
    };
    POINTER_TYPE_INFO { r#type: PT_TOUCH, Anonymous: POINTER_TYPE_INFO_0 { touchInfo: touch } }
}

impl Touch {
    fn send(&self, point: POINT, flags: POINTER_FLAGS) -> Result<(), String> {
        let frame = touch_frame(self.origin, point, flags);
        unsafe { InjectSyntheticPointerInput(HSYNTHETICPOINTERDEVICE(self.device as _), &[frame]) }
            .map_err(|e| format!("虚拟触摸投递失败：{e}"))
    }

    fn contact(&mut self, x: f64, y: f64, phase: POINTER_FLAGS) -> Result<(), String> {
        let point = POINT { x: x.round() as i32, y: y.round() as i32 };
        self.send(point, phase)?;
        self.last = Some(point);
        Ok(())
    }

    fn release(&mut self, flags: POINTER_FLAGS) -> Result<(), String> {
        if let Some(point) = self.last.take() {
            self.send(point, POINTER_FLAG_UP | flags)?;
        }
        Ok(())
    }
}

impl Drop for Touch {
    fn drop(&mut self) {
        let _ = self.release(POINTER_FLAG_CANCELED);
        unsafe { DestroySyntheticPointerDevice(HSYNTHETICPOINTERDEVICE(self.device as _)) };
    }
}

impl Drag {
    pub(super) fn drag(&mut self, input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
        check_pointer(input, x, y, false)?;
        match self {
            Self::Mouse(pointer) => pointer.move_to(x, y, 1),
            Self::Touch(touch) => touch.contact(x, y, POINTER_FLAG_UPDATE),
        }
    }

    pub(super) fn up(&mut self) -> Result<(), String> {
        match self {
            Self::Mouse(pointer) => pointer.up(),
            Self::Touch(touch) => touch.release(POINTER_FLAGS::default()),
        }
    }
}

pub(super) fn begin_drag(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<Drag, String> {
    let window = check_pointer(input, x, y, false)?;
    if !winui_content(HWND(window as _)) {
        let mut pointer = hover_at(window, x, y)?;
        pointer.press(WM_LBUTTONDOWN, 1, WM_LBUTTONUP)?;
        return Ok(Drag::Mouse(pointer));
    }
    let device = unsafe { CreateSyntheticPointerDevice(PT_TOUCH, 1, POINTER_FEEDBACK_NONE) }
        .map_err(|e| format!("无法创建虚拟触摸设备：{e}"))?;
    let origin = unsafe { POINT { x: GetSystemMetrics(SM_XVIRTUALSCREEN.0), y: GetSystemMetrics(SM_YVIRTUALSCREEN.0) } };
    let mut touch = Touch { device: device.0 as isize, origin, last: None };
    // Unlike PostMessage, touch down is routed by screen position at injection time.
    if check_pointer(input, x, y, false)? != window { return Err("落点窗口已变化".into()); }
    touch.contact(x, y, POINTER_FLAG_DOWN)?;
    Ok(Drag::Touch(touch))
}

#[test]
fn touch_stroke_keeps_one_contact_and_releases_on_the_last_pixel() {
    let origin = POINT { x: -1920, y: -120 };
    let start = POINT { x: -1800, y: -20 };
    let end = POINT { x: 35, y: 400 };
    for (phase, point, x, y, contacting) in [
        (POINTER_FLAG_DOWN, start, 120, 100, true),
        (POINTER_FLAG_UPDATE, end, 1955, 520, true),
        (POINTER_FLAG_UP, end, 1955, 520, false),
        (POINTER_FLAG_UP | POINTER_FLAG_CANCELED, end, 1955, 520, false),
    ] {
        let frame = touch_frame(origin, point, phase);
        assert_eq!(frame.r#type, PT_TOUCH);
        let info = unsafe { frame.Anonymous.touchInfo.pointerInfo };
        assert_eq!(info.pointerType, PT_TOUCH);
        assert_eq!(info.pointerId, 0);
        assert_eq!(info.ptPixelLocation, POINT { x, y });
        assert!(info.pointerFlags.contains(phase));
        assert_eq!(info.pointerFlags.contains(POINTER_FLAG_INCONTACT), contacting);
        assert_eq!(info.pointerFlags.contains(POINTER_FLAG_INRANGE), contacting);
    }
}

fn shell_open(file: &str, params: Option<&str>) -> Result<(), String> {
    let op = wide("open");
    let f = wide(file);
    let p = params.map(wide);
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            f.as_ptr(),
            p.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if r > 32 {
        Ok(())
    } else {
        Err(format!("系统无法打开（ShellExecute 错误 {r}）"))
    }
}

pub(crate) fn open_app(app_name: &str) -> Result<String, String> {
    if let Some(w) = find_window(app_name) {
        raise_window(WindowTarget { pid: w.pid as i64, id: w.hwnd as i64 })?;
        return Ok(format!("已唤起 {}", w.title));
    }
    let target = match app_name.trim().to_lowercase().as_str() {
        "google chrome" | "chrome" => "chrome".to_string(),
        "microsoft edge" | "edge" => "msedge".to_string(),
        "记事本" => "notepad".to_string(),
        "计算器" => "calc".to_string(),
        _ => app_name.trim().to_string(),
    };
    shell_open(&target, None).map_err(|e| format!("打开 {app_name} 失败：{e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(700));
    Ok(format!("已打开 {app_name}"))
}

fn loading_title(title: &str, host: Option<&str>) -> bool {
    let title = title.split(" - ").next().unwrap_or("").trim().to_ascii_lowercase();
    let domain = title.trim_start_matches("www.");
    title.is_empty() || matches!(title.as_str(), "about:blank" | "new tab" | "新标签页" | "untitled" | "无标题")
        || super::browser_route::brand(&title).is_some()
        || host.is_some_and(|h| domain == h.trim_start_matches("www."))
}

/// An early caption can still identify the blank tab or the host alone.
/// Wait only for the transition, then rely on the normal page observation.
pub(super) async fn wait_navigation(w: WindowTarget, url: &reqwest::Url, stop: &std::sync::atomic::AtomicBool) {
    let until = tokio::time::Instant::now() + std::time::Duration::from_millis(1800);
    while tokio::time::Instant::now() < until && !stop.load(std::sync::atomic::Ordering::SeqCst) {
        if !is_foreground(w) { break; }
        if browser_caption(w).is_some_and(|t| !loading_title(&t, url.host_str())) { break; }
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
}

#[test]
fn browser_loading_titles_are_not_receipts() {
    assert!(loading_title("python.org - Google Chrome", Some("www.python.org")));
    assert!(loading_title("New Tab - Microsoft Edge", None));
    assert!(loading_title("无标题 - Google Chrome", Some("example.org")));
    assert!(loading_title("Untitled - Microsoft Edge", Some("example.org")));
    assert!(loading_title("Google Chrome", None));
    assert!(!loading_title("Untitled document - Microsoft Edge", None));
    assert!(!loading_title("Welcome to Python.org - Google Chrome", Some("www.python.org")));
}

pub(crate) fn open_url(url: &str, app_name: Option<&str>) -> Result<String, String> {
    let previous = app_name.and_then(find_window).map(|w| (w.hwnd, w.title));
    match app_name {
        Some(browser) => {
            let exe = match browser.trim().to_lowercase().as_str() {
                "google chrome" | "chrome" => "chrome".to_string(),
                "microsoft edge" | "edge" => "msedge".to_string(),
                "firefox" => "firefox".to_string(),
                _ => browser.trim().to_string(),
            };
            // The URL is one quoted parameter for the browser, never parsed by a shell.
            let quoted = format!("\"{}\"", url.replace('"', "%22"));
            shell_open(&exe, Some(&quoted)).map_err(|e| format!("打开网址失败：{e}"))?;
        }
        None => shell_open(url, None).map_err(|e| format!("打开网址失败：{e}"))?,
    }
    let Some(browser) = app_name.filter(|name| super::browser_route::brand(name).is_some()) else {
        return Ok(format!("已请求打开 {url}，请核对页面"));
    };
    // ShellExecute acknowledges launch, not navigation. A Chromium tab can
    // briefly publish the hostname alone before loading the actual document.
    let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned));
    for _ in 0..24 {
        std::thread::sleep(std::time::Duration::from_millis(125));
        if let Some(w) = find_window(browser)
            && !w.title.is_empty()
            && previous.as_ref().is_none_or(|(id,title)| *id != w.hwnd || *title != w.title)
            && !loading_title(&w.title, host.as_deref())
        {
            let state = if w.active { "前台" } else { "后台" };
            return Ok(format!("已请求打开 {url}，{state}窗口标题为 {}。请观察正文核实。", w.title));
        }
    }
    Ok(format!("已将 {url} 交给浏览器，尚未确认加载。请先观察页面或等待，不要重复开标签页。"))
}

fn clip(s: String, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

pub(crate) fn observe_app(app_name: &str, query: Option<&str>) -> Result<Observation, String> {
    let Some(w) = find_window(app_name) else {
        return Err(format!("未找到运行中的应用「{app_name}」，可以先调用 open_app 打开它。"));
    };
    let title = display_title(&w);
    let target = WindowTarget { pid: w.pid as i64, id: w.hwnd as i64 };
    let geometry = window_geometry(target)?;

    let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let elements = walk_uia(w.hwnd, geometry.rect, query.as_deref(), MAX_ELEMENTS);
    let image_data_url = crate::context::screen::capture_window(target.id).map(|s| s.data_url());
    if window_geometry(target)? != geometry {
        return Err("观察期间窗口位置或 DPI 已变化，请重新 observe".into());
    }

    Ok(Observation {
        capture: Default::default(),
        target,
        snapshot_id: 0,
        app_name: if w.exe.is_empty() { w.title.clone() } else { w.exe },
        window_title: title,
        geometry,
        elements,
        image_data_url,
        driver_snapshot_id: None,
        diff_text: None,
        visible_text: String::new(),
    })
}

// Read the shell's live lists, including virtual desktop items and pinned apps.
// Fetch names in bulk without sharing the click driver's control walk.
pub(super) fn desktop_names(target: WindowTarget) -> Option<(WindowTarget, Vec<String>, Vec<String>)> {
    use windows::core::w;
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationCondition, TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_ClassNamePropertyId,
        UIA_ControlTypePropertyId, UIA_IsOffscreenPropertyId, UIA_ListItemControlTypeId, UIA_NamePropertyId,
    };
    use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;

    unsafe {
        let hwnd = HWND(target.id as *mut _);
        if !target.is_desktop() && !shell_desktop(hwnd) { return None; }
        let mut host = GetShellWindow();
        let mut worker = None;
        let view = loop {
            if let Ok(view) = FindWindowExW(Some(host), None, w!("SHELLDLL_DefView"), None) { break view; }
            host = FindWindowExW(None, worker, w!("WorkerW"), None).ok()?;
            worker = Some(host);
        };
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let result = (|| -> windows::core::Result<_> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = uia.CreateCacheRequest()?;
            cache.AddProperty(UIA_NamePropertyId)?;
            let visible = uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
            let class = |name: &str| uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from(name));
            let role = |id: i32| uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id));
            let names = |root: IUIAutomationElement, filter: IUIAutomationCondition| -> windows::core::Result<Vec<String>> {
                let items = root.FindAllBuildCache(TreeScope_Descendants, &uia.CreateAndCondition(&filter, &visible)?, &cache)?;
                Ok((0..items.Length()?).filter_map(|i| items.GetElement(i).ok()?.CachedName().ok())
                    .filter(|s| !s.is_empty()).map(|s| s.to_string()).collect())
            };
            let items = names(uia.ElementFromHandle(view)?, role(UIA_ListItemControlTypeId.0)?)?;
            let bar = FindWindowW(w!("Shell_TrayWnd").as_ptr(), std::ptr::null());
            // Classic Explorer groups the buttons in a toolbar. XAML exposes app buttons directly.
            let buttons = uia.ElementFromHandle(bar).and_then(|root| {
                match root.FindFirst(TreeScope_Descendants, &class("MSTaskListWClass")?) {
                    Ok(list) => names(list, role(UIA_ButtonControlTypeId.0)?),
                    Err(_) => names(root, class("Taskbar.TaskListButtonAutomationPeer")?),
                }
            }).unwrap_or_default();
            Ok((target, items, buttons))
        })();
        CoUninitialize();
        result.ok()
    }
}

pub(super) fn taskbar_buttons() -> Vec<(WindowTarget, UiElement)> {
    let bar = unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), std::ptr::null()) };
    if bar.0.is_null() { return Vec::new(); }
    let target = WindowTarget { pid: i64::from(window_pid(bar)), id: bar.0 as i64 };
    let Ok(geometry) = window_geometry(target) else { return Vec::new() };
    walk_uia(target.id as isize, geometry.rect, None, MAX_ELEMENTS)
        .into_iter()
        .filter(|el| el.actions.iter().any(|a| a == "invoke"))
        .map(|el| (target, el))
        .collect()
}

/// The whole primary screen: a screenshot, then the controls of the window in front
/// and of the taskbar, framed relative to the screen.
pub(crate) fn observe_desktop(query: Option<&str>) -> Result<Observation, String> {
    let geometry = desktop_geometry()?;
    let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let own = std::process::id();
    let front = unsafe { GetForegroundWindow() };
    let front_pid = window_pid(front);
    let mut front_title = String::new();
    let mut elements = Vec::new();
    if !front.0.is_null() && front_pid != own {
        front_title = enum_visible_windows().into_iter()
            .find(|w| w.hwnd == front.0 as isize)
            .map(|w| if w.exe.is_empty() { w.title } else { format!("{}（{}）", w.title, w.exe) })
            .unwrap_or_default();
        elements = walk_uia(front.0 as isize, geometry.rect, query.as_deref(), MAX_ELEMENTS - 25);
    }
    let class = wide("Shell_TrayWnd");
    let taskbar = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if !taskbar.0.is_null() && taskbar != front {
        let room = MAX_ELEMENTS.saturating_sub(elements.len());
        elements.extend(walk_uia(taskbar.0 as isize, geometry.rect, query.as_deref(), room));
    }
    for (i, element) in elements.iter_mut().enumerate() {
        element.id = i + 1;
    }
    let image_data_url = crate::context::screen::capture_window(0).map(|s| s.data_url());
    Ok(Observation {
        capture: Default::default(),
        target: WindowTarget::DESKTOP,
        snapshot_id: 0,
        app_name: "桌面".into(),
        window_title: if front_title.is_empty() { "整个主屏幕".into() } else { format!("整个主屏幕，前台窗口：{front_title}") },
        geometry,
        elements,
        image_data_url,
        driver_snapshot_id: None,
        diff_text: None,
        visible_text: String::new(),
    })
}

fn element_role(el: &IUIAutomationElement) -> String {
    clip(unsafe { el.CurrentLocalizedControlType() }.map(|b| b.to_string()).unwrap_or_default(), 24)
}

fn element_label(el: &IUIAutomationElement) -> String {
    clip(unsafe { el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default(), 60)
}

// UIA providers can point back to the current element, even through a different COM proxy.
fn distinct_neighbor(
    uia: &IUIAutomation, current: &IUIAutomationElement, next: windows::core::Result<IUIAutomationElement>,
) -> Option<IUIAutomationElement> {
    let next = next.ok()?;
    (!unsafe { uia.CompareElements(current, &next) }.ok()?.as_bool()).then_some(next)
}

fn walk_uia(hwnd: isize, win_rect: (f64, f64, f64, f64), query: Option<&str>, limit: usize) -> Vec<UiElement> {
    let mut out = Vec::new();
    let started = std::time::Instant::now();
    // Searching looks through far more of the tree (a long web page), listing only matches.
    let (max_visits, budget) = if query.is_some() { (MAX_VISITS * 4, OBSERVE_BUDGET * 2) } else { (MAX_VISITS, OBSERVE_BUDGET) };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = (|| -> windows::core::Result<()> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root = uia.ElementFromHandle(HWND(hwnd as *mut _))?;
            let walker = uia.ControlViewWalker()?;
            let mut queue: VecDeque<(IUIAutomationElement, Vec<usize>, usize)> = VecDeque::new();
            queue.push_back((root, Vec::new(), 0));
            let mut visits = 0usize;

            while let Some((el, path, depth)) = queue.pop_front() {
                if out.len() >= limit || visits >= max_visits || started.elapsed() >= budget {
                    break;
                }
                visits += 1;
                if depth > 0 {
                    let label = element_label(&el);
                    let role = element_role(&el);
                    let val = el
                        .GetCurrentPattern(UIA_ValuePatternId)
                        .ok()
                        .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
                        .and_then(|vp| vp.CurrentValue().ok())
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    let actions = uia_actions(&el);
                    let matches = query.is_none_or(|q| label.to_lowercase().contains(q) || val.to_lowercase().contains(q));
                    if matches && (!label.trim().is_empty() || !val.trim().is_empty() || !actions.is_empty()) {
                        let frame = el.CurrentBoundingRectangle().ok().and_then(|r| {
                            screen_rect_to_norm(
                                win_rect,
                                (r.left as f64, r.top as f64, (r.right - r.left) as f64, (r.bottom - r.top) as f64),
                            )
                        });
                        out.push(UiElement {
                            id: out.len() + 1,
                            role,
                            label,
                            value: clip(val, 60),
                            actions,
                            frame,
                            path: path.clone(),
                            identity: ElementIdentity::capture(&el),
                        });
                    }
                }
                if depth < MAX_TREE_DEPTH {
                    let mut child = distinct_neighbor(&uia, &el, walker.GetFirstChildElement(&el));
                    let mut idx = 0usize;
                    while let Some(c) = child {
                        if idx >= 40 {
                            break;
                        }
                        let mut np = path.clone();
                        np.push(idx);
                        let next = distinct_neighbor(&uia, &c, walker.GetNextSiblingElement(&c));
                        queue.push_back((c, np, depth + 1));
                        child = next;
                        idx += 1;
                    }
                }
            }
            Ok(())
        })();
        CoUninitialize();
    }
    out
}

/// Store only the opaque runtime ID across worker calls. UIA COM proxies stay
/// on the thread that acquired them.
#[derive(Clone, Debug, Default)]
pub(crate) struct ElementIdentity {
    runtime_id: Option<Vec<i32>>,
    token: String,
}

impl ElementIdentity {
    pub(crate) fn default_empty() -> Self {
        Self::default()
    }

    pub(crate) fn from_token(token: String) -> Self {
        Self { runtime_id: None, token }
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn set_token(&mut self, token: String) {
        self.token = token;
    }

    fn capture(element: &IUIAutomationElement) -> Self {
        Self { runtime_id: runtime_id(element), token: String::new() }
    }

    fn matches(&self, element: &IUIAutomationElement) -> bool {
        self.runtime_id.as_ref().is_some_and(|expected| runtime_id(element).as_ref() == Some(expected))
    }
}

pub(super) fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    struct RuntimeArray(*mut SAFEARRAY);
    impl Drop for RuntimeArray {
        fn drop(&mut self) {
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
    unsafe {
        let raw = element.GetRuntimeId().ok()?;
        if raw.is_null() {
            return None;
        }
        let array = RuntimeArray(raw);
        if SafeArrayGetDim(array.0) != 1 || (*array.0).cbElements as usize != std::mem::size_of::<i32>() {
            return None;
        }
        let low = SafeArrayGetLBound(array.0, 1).ok()?;
        let high = SafeArrayGetUBound(array.0, 1).ok()?;
        if high < low {
            return None;
        }
        (low..=high).map(|index| {
            let mut value: i32 = 0;
            SafeArrayGetElement(array.0, &index, (&mut value as *mut i32).cast()).ok()?;
            Some(value)
        }).collect()
    }
}

fn resolve_uia(uia: &IUIAutomation, hwnd: isize, snapshot: &UiElement) -> Result<IUIAutomationElement, ActionResult> {
    let stale = || ActionResult::refused(Reason::StaleSnapshot, "控件已变化或身份无法核对，请重新 observe");
    unsafe {
        let mut cur = uia.ElementFromHandle(HWND(hwnd as *mut _)).map_err(|_| stale())?;
        let walker = uia.ControlViewWalker().map_err(|_| stale())?;
        for &idx in &snapshot.path {
            let mut child = distinct_neighbor(uia, &cur, walker.GetFirstChildElement(&cur)).ok_or_else(stale)?;
            for _ in 0..idx {
                child = distinct_neighbor(uia, &child, walker.GetNextSiblingElement(&child)).ok_or_else(stale)?;
            }
            cur = child;
        }
        if !snapshot.identity.matches(&cur) || element_role(&cur) != snapshot.role || element_label(&cur) != snapshot.label {
            return Err(stale());
        }
        Ok(cur)
    }
}

const UIA_ACTIONS: &[(UIA_PATTERN_ID, &[&str])] = &[
    (UIA_TogglePatternId, &["toggle"]),
    (UIA_SelectionItemPatternId, &["select"]),
    (UIA_ExpandCollapsePatternId, &["expand", "collapse"]),
    (UIA_ScrollItemPatternId, &["scroll_into_view"]),
];

fn uia_actions(element: &IUIAutomationElement) -> Vec<String> {
    let mut actions = Vec::new();
    if PrimaryAction::for_element(element).is_some() { actions.push("invoke".to_owned()); }
    for &(pattern, names) in UIA_ACTIONS {
        if unsafe { element.GetCurrentPattern(pattern) }.is_ok() {
            actions.extend(names.iter().map(|name| (*name).to_owned()));
        }
    }
    actions
}

pub(crate) fn ax_press(
    target: WindowTarget, snapshot: &UiElement, action: &str, foreground: bool,
) -> Result<Effect, ActionResult> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()
            .map_err(|e| ActionResult::refused(Reason::WindowUnavailable, e.to_string()))?;
        let result = (|| {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ActionResult::refused(Reason::WindowUnavailable, e.to_string()))?;
            let element = resolve_uia(&uia, target.id as isize, snapshot)?;
            let unsupported = || ActionResult::refused(Reason::BackgroundUnsupported, "控件当前不支持该动作，请重新 observe");
            if action == "invoke" {
                PrimaryAction::for_element(&element).ok_or_else(unsupported)?.execute(&uia, &element, foreground)
                    .map_err(|e| ActionResult::uncertain(e.to_string()))?;
                return Ok(Effect::Unverifiable);
            }
            let Some((pattern, _)) = UIA_ACTIONS.iter().find(|(_, names)| names.contains(&action)) else {
                return Err(ActionResult::refused(Reason::InvalidArguments, "未知 UIA 控件动作"));
            };
            let pattern = element.GetCurrentPattern(*pattern).map_err(|_| unsupported())?;
            execute_pattern(&element, &pattern, action).map_err(|e| ActionResult::uncertain(e.to_string()))
        })();
        CoUninitialize();
        result
    }
}

fn execute_pattern(
    element: &IUIAutomationElement, pattern: &windows::core::IUnknown, action: &str,
) -> windows::core::Result<Effect> {
    unsafe {
        match action {
            "toggle" => {
                let toggle = pattern.cast::<IUIAutomationTogglePattern>()?;
                let before = toggle.CurrentToggleState().ok();
                toggle.Toggle()?;
                Ok(super::actions::verify_change(before, || toggle.CurrentToggleState().ok()))
            }
            "select" => {
                let selection = pattern.cast::<IUIAutomationSelectionItemPattern>()?;
                let read = || selection.CurrentIsSelected().ok().map(|value| value.as_bool());
                let before = read();
                if before == Some(true) {
                    return Ok(Effect::Confirmed);
                }
                selection.Select()?;
                Ok(verify_value(before, true, read))
            }
            "expand" | "collapse" => {
                let expansion = pattern.cast::<IUIAutomationExpandCollapsePattern>()?;
                let read = || expansion.CurrentExpandCollapseState().ok();
                let before = read();
                let expected = if action == "expand" { ExpandCollapseState_Expanded } else { ExpandCollapseState_Collapsed };
                if before == Some(expected) {
                    return Ok(Effect::Confirmed);
                }
                if action == "expand" {
                    expansion.Expand()?;
                } else {
                    expansion.Collapse()?;
                }
                Ok(verify_value(before, expected, read))
            }
            "scroll_into_view" => {
                let scroll = pattern.cast::<IUIAutomationScrollItemPattern>()?;
                let read = || element.CurrentIsOffscreen().ok().map(|value| value.as_bool());
                let before = read();
                scroll.ScrollIntoView()?;
                Ok(verify_value(before, false, read))
            }
            _ => unreachable!("UIA action was checked before executing its pattern"),
        }
    }
}

pub(crate) fn ax_set_value(target: WindowTarget, snapshot: &UiElement, value: &str) -> Result<Effect, ActionResult> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()
            .map_err(|e| ActionResult::refused(Reason::WindowUnavailable, e.to_string()))?;
        let res = (|| {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ActionResult::refused(Reason::WindowUnavailable, e.to_string()))?;
            let el = resolve_uia(&uia, target.id as isize, snapshot)?;
            let pat = el.GetCurrentPattern(UIA_ValuePatternId)
                .map_err(|_| background_unsupported("该控件不支持直接写入，请改用 click + type_text"))?;
            let vp: IUIAutomationValuePattern = pat.cast().map_err(|e| ActionResult::uncertain(e.to_string()))?;
            let secure = el.CurrentIsPassword().map_or(true, |is_password| is_password.as_bool());
            let read = || vp.CurrentValue().ok();
            let previous = if secure { None } else { read() };
            let expected = BSTR::from(value);
            vp.SetValue(&expected).map_err(|e| ActionResult::uncertain(format!("写入失败：{e}")))?;
            if secure {
                return Ok(Effect::Unverifiable);
            }
            Ok(verify_value(previous, expected, read))
        })();
        CoUninitialize();
        res
    }
}

/// All the text of the page or document in window `handle`, without scrolling: the UIA
/// document's text range (browsers, Office, PDF readers), else the names of its text
/// elements. Cut at `max` chars.
pub(crate) fn read_text(target: WindowTarget, max: usize) -> Result<String, String> {
    window_text(target, max, false)
}

/// Read the document subtree, never the browser toolbar or other tab labels.
/// Discard the result if the user has changed tabs during the UIA call.
pub(super) async fn browser_text(obs: &super::Observation, max: usize) -> Option<String> {
    let browser = super::browser_route::brand(&obs.app_name)?;
    let target = obs.target;
    let title = obs.window_title.clone();
    if title.is_empty() || target.is_desktop() {
        return None;
    }
    let job = tokio::task::spawn_blocking(move || {
        if named_target(browser, &title).ok()? != target {
            return None;
        }
        let text = window_text(target, max, true).ok()?;
        (text.trim().chars().count() > 2 && named_target(browser, &title).ok()? == target).then_some(text)
    });
    tokio::time::timeout(std::time::Duration::from_millis(1250), job).await.ok()?.ok()?
}

fn window_text(target: WindowTarget, max: usize, document_only: bool) -> Result<String, String> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationTextPattern, TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
        UIA_TextControlTypeId, UIA_TextPatternId,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<String, String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let root = uia.ElementFromHandle(HWND(target.id as *mut _)).map_err(|_| "无法读取窗口".to_string())?;
            let doc_cond = uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_DocumentControlTypeId.0))
                .map_err(|e| e.to_string())?;
            let document = root.FindFirst(TreeScope_Descendants, &doc_cond).ok();
            if document_only && document.is_none() {
                return Err("页面正文尚未就绪".into());
            }
            if let Some(doc) = &document {
                if let Ok(text) = doc
                    .GetCurrentPattern(UIA_TextPatternId)
                    .and_then(|p| p.cast::<IUIAutomationTextPattern>())
                    .and_then(|tp| tp.DocumentRange())
                    .and_then(|r| r.GetText(max as i32))
                {
                    let t = text.to_string();
                    if !t.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{fffc}' | '\u{200b}')).is_empty() {
                        return Ok(t);
                    }
                }
            }
            // No document with a text range: gather its text elements instead.
            let text_cond = uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_TextControlTypeId.0))
                .map_err(|e| e.to_string())?;
            let all = document.as_ref().unwrap_or(&root).FindAll(TreeScope_Descendants, &text_cond).map_err(|e| e.to_string())?;
            let mut out = String::new();
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(el) = all.GetElement(i) else { continue };
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                if !name.trim().is_empty() {
                    out.push_str(name.trim());
                    out.push('\n');
                }
                if out.len() >= max && out.chars().count() >= max {
                    break;
                }
            }
            Ok(out.chars().take(max).collect())
        })();
        CoUninitialize();
        res
    }
}

pub(super) async fn click(
    input: ForegroundInput<'_>, window: isize, (x, y): (f64, f64),
    button: &str, count: u32, hold: Option<Duration>, primary: bool,
) -> Result<(), String> {
    let still_at_point = || {
        if check_pointer(input, x, y, true)? != window {
            return Err("落点窗口已变化".to_owned());
        }
        Ok(())
    };
    // A control action consumes the whole click. Never follow it with mouse messages.
    if primary {
        still_at_point()?;
        let invoked = with_uia(|uia| {
            let Some((el, Some(action))) = click_owner(uia, (x, y)) else { return Ok(false) };
            action.execute(uia, &el, true)?;
            Ok(true)
        }).map_err(|e| e.to_string())?;
        if invoked { return Ok(()); }
    }
    let hold = hold.unwrap_or(MIN_HOLD);
    let (down, up, double, mask) = button_messages(button);
    for i in 0..count {
        still_at_point()?;
        let mut pointer = Pointer { window, position: LPARAM(0), release: None };
        pointer.move_to(x, y, 0)?;
        let dbl = i == 1 && unsafe { GetClassLongW(HWND(pointer.window as *mut _), GCL_STYLE) } & CS_DBLCLKS.0 != 0;
        pointer.press(if dbl { double } else { down }, mask, up)?;
        let stopped = tokio::select! {
            _ = tokio::time::sleep(hold) => false,
            _ = super::until_stopped(input.stop) => true,
        };
        pointer.up()?;
        if stopped { return Err("已停止，已松开虚拟按键".into()); }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    Ok(())
}

/// Prefer a running application, then resolve an installed one without changing the
/// user's file association. Use a single argv value for the absolute path.
pub(super) fn open_with(path: &str, name: &str) -> Result<String, String> {
    let key = name.trim().to_lowercase();
    let running = enum_visible_windows().into_iter().find(|w| {
        let stem = exe_stem(&w.exe).to_lowercase();
        !stem.is_empty() && (stem == key || stem == alias(&key) || w.exe.eq_ignore_ascii_case(name))
    }).and_then(|w| process_path(w.pid));
    // Resolve the installed application just like switch_app. An explicit
    // request must not depend on a running window or a default file handler.
    let exe = match running {
        Some(path) => path,
        None if !name.contains(['/', ':', '\\']) => live_program(name)?.0,
        None => return Err("app_name 请使用已安装的应用名称".into()),
    };
    std::process::Command::new(exe).arg(path).spawn().map_err(|e| e.to_string())?;
    Ok(open_receipt(path))
}

pub(crate) fn open_file(path: &str) -> Result<String, String> {
    shell_open(path, None).map_err(|e| format!("打开失败：{e}"))?;
    Ok(open_receipt(path))
}

fn open_receipt(path: &str) -> String {
    let file = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or_default();
    let mut receipt = format!("已请求系统打开 {path}，尚未核实文件是否显示。");
    for i in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let Some(w) = enum_visible_windows().into_iter().find(|w| w.active) else { continue };
        if i < 5 && !w.title.is_empty() && !w.title.contains(file) { continue; }
        let title = display_title(&w);
        let front = serde_json::json!({"app_name": exe_stem(&w.exe), "title": title});
        if !file.is_empty() && title.contains(file) {
            return format!("已请求打开 {path}，前台标题已匹配文件名。当前窗口（数据）{front}");
        }
        receipt = format!("已请求系统打开 {path}，尚未确认显示。当前前台窗口（数据）{front}。可用 observe(app_name) 查看。");
        if w.title.is_empty() { break; }
    }
    receipt
}

pub(super) fn vk_code(key: &str) -> Option<u16> {
    let k = key.to_lowercase();
    if k.len() == 1 {
        let b = k.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some((b - b'a' + 0x41) as u16);
        }
        if b.is_ascii_digit() {
            return Some(b as u16);
        }
    }
    Some(match k.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "return" | "enter" => 0x0D,
        "escape" | "esc" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "delete" | "del" | "forwarddelete" => 0x2E,
        "f1" => 0x70, "f2" => 0x71, "f3" => 0x72, "f4" => 0x73,
        "f5" => 0x74, "f6" => 0x75, "f7" => 0x76, "f8" => 0x77,
        "f9" => 0x78, "f10" => 0x79, "f11" => 0x7A, "f12" => 0x7B,
        _ => return None,
    })
}

#[test]
fn windows_navigation_keys_preserve_the_extended_scan_on_press_and_release() {
    for (key, scan) in [
        ("left", 0x4b), ("up", 0x48), ("right", 0x4d), ("down", 0x50),
        ("home", 0x47), ("end", 0x4f), ("pageup", 0x49), ("pagedown", 0x51),
        ("delete", 0x53),
    ] {
        let vk = vk_code(key).unwrap();
        for flags in [0, KEYEVENTF_KEYUP] {
            let event = unsafe { key_event(vk, flags).u.ki };
            assert_eq!((event.w_vk, event.w_scan, event.dw_flags),
                (vk, scan, flags | KEYEVENTF_EXTENDEDKEY), "{key}");
        }
    }
}

#[test]
fn windows_keyboard_keeps_regular_keys_and_unicode_distinct() {
    for flags in [0, KEYEVENTF_KEYUP] {
        for vk in [0x0d, 0x10, 0x11, 0x12, 0x20, 0x41] {
            let event = unsafe { key_event(vk, flags).u.ki };
            assert_ne!(event.w_scan, 0);
            assert_eq!((event.w_vk, event.dw_flags), (vk, flags));
        }
        for unit in [0x25, 0x4e2d, 0xd83d, 0xde00] {
            let event = unsafe { key_event(unit, flags | KEYEVENTF_UNICODE).u.ki };
            assert_eq!((event.w_vk, event.w_scan, event.dw_flags),
                (0, unit, flags | KEYEVENTF_UNICODE));
        }
    }
}

#[test]
fn windows_delete_and_backspace_are_distinct() {
    assert_eq!(vk_code("Delete"), Some(0x2E));
    assert_eq!(vk_code("forwarddelete"), vk_code("Del"));
    assert_eq!(vk_code("Backspace"), Some(0x08));
}

pub(crate) fn type_text(input: ForegroundInput<'_>, text: &str, press_enter: bool) -> Result<(), String> {
    input.check()?;
    let mut seq = Vec::new();
    for u in text.replace("\r\n", "\n").encode_utf16() {
        if u == '\n' as u16 {
            // A bare LF is not a line break for most Win32 controls, and plain Enter would
            // send the message in chat apps: Shift+Enter is a new line nearly everywhere.
            seq.push(key_event(0x10, 0));
            seq.push(key_event(0x0D, 0));
            seq.push(key_event(0x0D, KEYEVENTF_KEYUP));
            seq.push(key_event(0x10, KEYEVENTF_KEYUP));
            continue;
        }
        seq.push(key_event(u, KEYEVENTF_UNICODE));
        seq.push(key_event(u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    input.check()?;
    send_inputs(&seq)?;
    if press_enter {
        std::thread::sleep(std::time::Duration::from_millis(30));
        send_hotkey(input, "return", &[])?;
    }
    Ok(())
}

pub(crate) fn send_hotkey(input: ForegroundInput<'_>, key: &str, modifiers: &[String]) -> Result<(), String> {
    send_hotkey_for(input, key, modifiers, MIN_HOLD)
}

pub(super) fn send_hotkey_for(input: ForegroundInput<'_>, key: &str, modifiers: &[String], hold: Duration) -> Result<(), String> {
    let Some(vk) = vk_code(key) else {
        return Err(format!("不支持的按键：{key}"));
    };
    input.check()?;
    let mut mod_vks = Vec::new();
    for m in modifiers {
        match m.to_lowercase().as_str() {
            "mod" | "ctrl" | "control" => mod_vks.push(0x11u16),
            "shift" => mod_vks.push(0x10u16),
            "alt" | "option" => mod_vks.push(0x12u16),
            "cmd" | "command" | "meta" | "win" | "windows" | "super" => mod_vks.push(0x5Bu16),
            _ => return Err(format!("未识别修饰键 {m}，未发送组合键。")),
        }
    }
    let mut seq = Vec::new();
    for &mv in &mod_vks {
        seq.push(key_event(mv, 0));
    }
    seq.push(key_event(vk, 0));
    seq.push(key_event(vk, KEYEVENTF_KEYUP));
    for &mv in mod_vks.iter().rev() {
        seq.push(key_event(mv, KEYEVENTF_KEYUP));
    }
    let (down, up) = seq.split_at(seq.len() / 2);
    send_press(input, down, up, hold)
}

/// Open the clipboard, retrying briefly while another app holds it.
fn open_clipboard() -> Result<(), String> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    Err("剪贴板被其他程序占用".into())
}

/// Resolve children relative to the bound HWND, independent of what is visible
/// above it on the desktop. Client areas only, with no hit into an adjacent HWND.
fn background_control(input: &BackgroundInput<'_>, point: POINT) -> Result<(HWND, POINT), ActionResult> {
    input.check()?;
    let root = HWND(input.target.id as *mut _);
    if unsafe { IsIconic(root.0) } != 0 {
        return Err(background_unsupported("后台消息要求目标窗口未最小化"));
    }
    let mut window = root;
    for _ in 0..16 {
        if unsafe { IsWindowEnabled(window.0) } == 0 {
            return Err(background_unsupported("目标控件当前处于停用状态"));
        }
        let mut local = point;
        let mut client = RECT::default();
        if !unsafe { ScreenToClient(window, &mut local) }.as_bool()
            || unsafe { GetClientRect(window, &mut client) }.is_err()
            || local.x < client.left || local.x >= client.right
            || local.y < client.top || local.y >= client.bottom
        {
            return Err(background_unsupported("选中位置不在 Win32 控件的客户区内"));
        }
        let child = unsafe {
            ChildWindowFromPointEx(window, local, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT)
        };
        if child.0.is_null() || child == window {
            let mut buffer = [0u16; 128];
            let length = unsafe { GetClassNameW(window, &mut buffer) }.max(0) as usize;
            let class = String::from_utf16_lossy(&buffer[..length]).to_ascii_lowercase();
            let supported = matches!(
                class.as_str(),
                "button" | "edit" | "listbox" | "combobox" | "scrollbar" | "syslistview32"
                    | "systreeview32" | "systabcontrol32" | "richedit20w" | "richedit50w"
            );
            if !supported {
                return Err(background_unsupported("后台消息原型只开放标准 Win32 子控件"));
            }
            return Ok((window, local));
        }
        if i64::from(window_pid(child)) != input.target.pid || !unsafe { IsChild(root, child) }.as_bool() {
            return Err(background_unsupported("坐标对应的子控件不在目标进程和窗口内"));
        }
        window = child;
    }
    Err(background_unsupported("无法唯一定位目标子控件"))
}

fn button_messages(button: &str) -> (u32, u32, u32, usize) {
    match button {
        "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, 0x0002),
        "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDBLCLK, 0x0010),
        _ => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, 0x0001),
    }
}

fn mouse_position(point: POINT) -> Result<LPARAM, String> {
    let x = i16::try_from(point.x);
    let y = i16::try_from(point.y);
    match (x, y) {
        (Ok(x), Ok(y)) => Ok(LPARAM((u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize)),
        _ => Err("坐标超出 Win32 鼠标消息可表示的范围".into()),
    }
}

fn post_background(
    input: &BackgroundInput<'_>, window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM,
) -> Result<(), ActionResult> {
    let root = HWND(input.target.id as *mut _);
    if i64::from(window_pid(root)) != input.target.pid
        || i64::from(window_pid(window)) != input.target.pid
        || (window != root && !unsafe { IsChild(root, window) }.as_bool())
    {
        return Err(ActionResult::refused(Reason::WindowUnavailable, "消息接收窗口已关闭或变化，请重新 observe"));
    }
    unsafe { PostMessageW(Some(window), message, wparam, lparam) }.map_err(|error| {
        if error.code().0 as u32 == 0x8007_0005 {
            ActionResult::refused(Reason::PermissionDenied, "Windows 拒绝投递窗口消息（包括 UIPI 权限边界）")
        } else {
            ActionResult::refused(Reason::ActionFailed, format!("窗口消息投递失败：{error}"))
        }
    })?;
    input.mark_posted();
    Ok(())
}

pub(crate) fn background_action(input: &BackgroundInput<'_>, action: BackgroundAction<'_>) -> Result<(), ActionResult> {
    let point = |x: f64, y: f64| POINT { x: x.round() as i32, y: y.round() as i32 };
    match action {
        BackgroundAction::Click { x, y, button, count } => {
            let screen = point(x, y);
            if !matches!(button, "left" | "right" | "middle") {
                return Err(ActionResult::refused(Reason::InvalidArguments, "不支持的鼠标键"));
            }
            let (down, up, double, mask) = button_messages(button);
            let (window, local) = background_control(input, screen)?;
            if count > 1 && unsafe { GetClassLongW(window, GCL_STYLE) } & CS_DBLCLKS.0 == 0 {
                return Err(background_unsupported("目标控件不接收 Win32 双击消息"));
            }
            let position = mouse_position(local).map_err(background_unsupported)?;
            for n in 0..count {
                if n > 0 && background_control(input, screen)? != (window, local) {
                    return Err(ActionResult::refused(Reason::GeometryChanged, "接收控件已变化，请重新 observe"));
                }
                post_background(input, window, if n == 1 { double } else { down }, WPARAM(mask), position)?;
                post_background(input, window, up, WPARAM(0), position)?;
            }
        }
        BackgroundAction::Scroll { x, y, dx, dy } => {
            let screen = point(x, y);
            let (window, local) = background_control(input, screen)?;
            let position = mouse_position(screen).map_err(background_unsupported)?;
            for (message, delta) in [(WM_MOUSEWHEEL, -dy), (WM_MOUSEHWHEEL, dx)] {
                if delta != 0 {
                    if background_control(input, screen)? != (window, local) {
                        return Err(ActionResult::refused(Reason::GeometryChanged, "接收控件已变化，请重新 observe"));
                    }
                    post_background(input, window, message, WPARAM(usize::from(delta as i16 as u16) << 16), position)?;
                }
            }
        }
        BackgroundAction::Type { .. } | BackgroundAction::Hotkey { .. } => {
            return Err(background_unsupported("Windows 后台键盘消息等待兼容性验证，可优先使用无障碍写值"));
        }
    }
    Ok(())
}

pub(crate) fn clipboard_read() -> Result<String, String> {
    open_clipboard()?;
    let text = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            String::new()
        } else {
            let p = GlobalLock(h) as *const u16;
            if p.is_null() {
                String::new()
            } else {
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                GlobalUnlock(h);
                s
            }
        }
    };
    unsafe { CloseClipboard() };
    Ok(text)
}

pub(crate) fn clipboard_write(text: &str) -> Result<(), String> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * 2;
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if mem.is_null() {
            return Err("写入剪贴板失败：内存不足".into());
        }
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            GlobalFree(mem);
            return Err("写入剪贴板失败".into());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
        GlobalUnlock(mem);
        if let Err(e) = open_clipboard() {
            GlobalFree(mem);
            return Err(e);
        }
        EmptyClipboard();
        // On success the system owns `mem`.
        let ok = !SetClipboardData(CF_UNICODETEXT, mem).is_null();
        CloseClipboard();
        if !ok {
            GlobalFree(mem);
            return Err("写入剪贴板失败".into());
        }
    }
    Ok(())
}

/// Use the bound HWND for window management, including when another document
/// shares the process. Closing posts WM_CLOSE and leaves save prompts intact.
pub(super) fn arrange(target: WindowTarget, args: &serde_json::Value, screens: &[tauri::Monitor]) -> Result<String, String> {
    use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, SetWindowPos, SWP_NOZORDER, WM_CLOSE};
    let h = HWND(target.id as *mut _);
    let action = args["action"].as_str().unwrap_or_default();
    let before = window_geometry(target)?.rect;
    match action {
        "close" => {
            unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }.map_err(|e| e.to_string())?;
            return Ok(format!("已向窗口 {} 提交关闭请求，留意保存提示。", target.id));
        }
        "maximize" | "minimize" | "restore" => {
            let state = match action { "maximize" => SW_MAXIMIZE, "minimize" => SW_MINIMIZE, _ => SW_RESTORE };
            unsafe { let _ = ShowWindow(h, state); }
            if action == "maximize" && !unsafe { IsZoomed(h) }.as_bool() {
                return Err("窗口未能最大化".into());
            }
            if unsafe { IsIconic(h.0) } != 0 {return Ok(format!("窗口 {} 已最小化", target.id));}
        }
        "left" | "right" | "move_resize" => {
            let area = if let Some(i) = args["monitor"].as_u64() {
                screens.get(i as usize)
            } else {
                screens.iter().max_by_key(|m| {
                    let r = m.work_area();
                    let dx = (before.0 + before.2).min(f64::from(r.position.x)+f64::from(r.size.width)) - before.0.max(f64::from(r.position.x));
                    let dy = (before.1 + before.3).min(f64::from(r.position.y)+f64::from(r.size.height)) - before.1.max(f64::from(r.position.y));
                    (dx.max(0.) * dy.max(0.)) as i64
                })
            }.ok_or("找不到显示器，请用 list_windows 查看屏幕编号")?.work_area();
            let (x,y) = (area.position.x,area.position.y);
            let (width,height) = (area.size.width as i32,area.size.height as i32);
            let (x,y,w,hgt) = match action {
                "left" => (x,y,width/2,height),
                "right" => (x+width/2,y,width-width/2,height),
                _ => {
                    let number = |k: &str, default| -> Result<i32,String> {
                        if args[k].is_null() {return Ok(default);}
                        args[k].as_i64().and_then(|v|i32::try_from(v).ok()).ok_or_else(||format!("{k} 需要整数"))
                    };
                    let move_screen = args["monitor"].is_number();
                    (number("x",if move_screen {x} else {before.0 as i32})?,
                     number("y",if move_screen {y} else {before.1 as i32})?,
                     number("width",before.2 as i32)?,number("height",before.3 as i32)?)
                }
            };
            if w<=0 || hgt<=0 {return Err("窗口宽高必须为正".into());}
            unsafe {
                if IsZoomed(h).as_bool() { let _ = ShowWindow(h, SW_RESTORE); }
                SetWindowPos(h,None,x,y,w,hgt,SWP_NOZORDER).map_err(|e|e.to_string())?;
            }
        }
        _ => return Err("未知窗口操作".into())
    }
    Ok(format!("窗口 {} 实际位置和尺寸 (x,y,宽,高) = {:?}",target.id,window_geometry(target)?.rect))
}

pub(crate) fn window_control(target: WindowTarget, action: &str, input: ForegroundInput<'_>) -> Result<String, String> {
    let h = HWND(target.id as *mut _);
    match action {
        "focus" => Ok("已将窗口置顶聚焦".into()),
        "maximize" => {
            unsafe {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
            Ok("已请求最大化窗口".into())
        }
        "minimize" => {
            unsafe {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
            Ok("已请求最小化窗口".into())
        }
        "close_tab" => {
            send_hotkey(input, "w", &["mod".into()])?;
            Ok("已关闭当前标签页".into())
        }
        other => Err(format!("不支持的窗口操作：{other}")),
    }
}

/// Selecting a field's text without the keyboard is not implemented on Windows yet;
/// `type_text` with `replace` falls back to Ctrl+A.
pub(crate) fn select_all_focused(_target: WindowTarget) -> bool {
    false
}

// ---------- windows (computer/extra.rs) ----------

/// The app's visible top-level windows: (title, minimized, in front).
pub(crate) fn app_windows(app_name: &str) -> Result<(String, Vec<(String, bool, bool)>), String> {
    let w = find_window(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    let list = enum_visible_windows()
        .into_iter()
        // A second instance or browser profile can own a different PID.
        .filter(|e| e.pid == w.pid || !w.exe.is_empty() && e.exe.eq_ignore_ascii_case(&w.exe))
        .map(|e| (display_title(&e), unsafe { IsIconic(e.hwnd as *mut c_void) } != 0, e.hwnd == fg))
        .collect();
    Ok((if w.exe.is_empty() { w.title } else { w.exe }, list))
}

/// Bring the app's window whose title contains `title` to the front.
pub(crate) fn focus_window(app_name: &str, title: &str) -> Result<String, String> {
    let w = find_window(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let needle = title.trim().to_lowercase();
    let wins: Vec<EnumEntry> = enum_visible_windows().into_iter().filter(|e| e.pid == w.pid).collect();
    let hit = wins
        .iter()
        .find(|e| e.title.to_lowercase() == needle)
        .or_else(|| wins.iter().find(|e| e.title.to_lowercase().contains(&needle)))
        .ok_or_else(|| format!("这个应用没有标题含「{title}」的窗口，先 list_windows 看看"))?;
    raise_window(WindowTarget { pid: i64::from(hit.pid), id: hit.hwnd as i64 })?;
    Ok(format!("已把「{}」切到最前面，请重新 observe", hit.title))
}

/// Ask every window of the app to close (as clicking ✕ would: it may ask to save first).
pub(crate) fn quit_app(app_name: &str) -> Result<String, String> {
    const WM_CLOSE: u32 = 0x0010;
    let w = find_window(app_name).ok_or_else(|| format!("「{app_name}」本来就没在运行"))?;
    let label = if w.exe.is_empty() { w.title.clone() } else { w.exe.clone() };
    for e in enum_visible_windows().into_iter().filter(|e| e.pid == w.pid) {
        unsafe {
            let _ = PostMessageW(Some(HWND(e.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    for _ in 0..25 {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if !enum_visible_windows().iter().any(|e| e.pid == w.pid) {
            return Ok(format!("「{label}」的窗口都关了"));
        }
    }
    Err(format!("「{label}」还有窗口开着（可能弹了「要不要保存」），请 observe 看看"))
}

/// The exe stem of a running app ("WINWORD"), to look up its automation interface.
pub(crate) fn app_path(app_name: &str) -> Option<String> {
    find_window(app_name).map(|w| exe_stem(&w.exe))
}

/// Fill the common open/save dialog in front (it belongs to `app_name`): Alt+N puts the
/// caret in its "File name" box, which takes a full path.
pub(crate) fn file_dialog(app_name: &str, path: &str, _save: bool, confirm: bool) -> Result<String, String> {
    let w = find_window(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let mut front = unsafe { GetForegroundWindow() };
    if window_pid(front) != w.pid {
        // Fairy's panel (where the user just answered) or another app took the front:
        // bring the app's open dialog back, if it has one.
        let dialog = enum_visible_windows().into_iter().filter(|e| e.pid == w.pid).find(|e| {
            let mut class = [0u16; 64];
            let n = unsafe { GetClassNameW(HWND(e.hwnd as *mut _), &mut class) }.max(0) as usize;
            String::from_utf16_lossy(&class[..n]) == "#32770"
        });
        let Some(dialog) = dialog else {
            return Err("这个应用没有打开的文件对话框：先 observe 确认对话框已弹出".into());
        };
        raise_window(WindowTarget { pid: i64::from(dialog.pid), id: dialog.hwnd as i64 })?;
        front = unsafe { GetForegroundWindow() };
    }
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(front, &mut class) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if class != "#32770" {
        crate::log!("computer: file_dialog front window class {class}");
    }
    let in_front = || -> Result<(), String> {
        if unsafe { GetForegroundWindow() } == front { Ok(()) } else { Err("对话框不在前台了（可能被用户切走），已停下".into()) }
    };
    let tap = |vk: u16, mods: &[u16]| -> Result<(), String> {
        let mut seq: Vec<WinInput> = mods.iter().map(|m| key_event(*m, 0)).collect();
        seq.push(key_event(vk, 0));
        seq.push(key_event(vk, KEYEVENTF_KEYUP));
        seq.extend(mods.iter().rev().map(|m| key_event(*m, KEYEVENTF_KEYUP)));
        send_inputs(&seq)
    };
    in_front()?;
    tap(0x4E, &[VK_MENU])?; // Alt+N
    std::thread::sleep(std::time::Duration::from_millis(200));
    in_front()?;
    tap(0x41, &[0x11])?; // Ctrl+A
    let mut seq = Vec::new();
    for u in path.encode_utf16() {
        seq.push(key_event(u, KEYEVENTF_UNICODE));
        seq.push(key_event(u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    send_inputs(&seq)?;
    if confirm {
        std::thread::sleep(std::time::Duration::from_millis(150));
        in_front()?;
        tap(0x0D, &[])?;
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    Ok(format!("已在对话框里填好 {path}{}", if confirm { "并确认" } else { "" }))
}

/// Before input meant for whatever is on screen (a desktop observation): if one of
/// Fairy's own windows is in front (the panel where the user just answered or
/// approved), hand the front back to the window under it, so keys don't land in Fairy.
pub(crate) fn yield_foreground() -> Result<(), String> {
    let front = unsafe { GetForegroundWindow() };
    if window_pid(front) != std::process::id() {
        return Ok(());
    }
    // EnumWindows goes front to back and skips Fairy's own windows.
    let Some(next) = enum_visible_windows().into_iter().find(|w| unsafe { IsIconic(w.hwnd as *mut c_void) } == 0) else { return Ok(()) };
    crate::log!("computer: Fairy is in front, handing the front to {}", next.title);
    raise_window(WindowTarget { pid: i64::from(next.pid), id: next.hwnd as i64 })
}
