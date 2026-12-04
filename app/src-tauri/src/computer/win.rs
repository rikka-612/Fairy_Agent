//! Windows Computer Use backend: UI Automation (`IUIAutomation`), window-only screenshots
//! (`context::win::window_image`), Win32 `SendInput` + `SetCursorPos` (DPI / multi-monitor safe),
//! clipboard, and app/URL launch.
//!
//! Nothing here goes through `cmd.exe` or PowerShell: apps and URLs are opened with
//! `ShellExecuteW` (no shell parsing of `&`, `|`, …) and the clipboard uses the Win32 API
//! directly (UTF-16, so Chinese text survives regardless of the console code page).

use super::{screen_rect_to_norm, Observation, RunningApp, TargetHandle, UiElement, MAX_ELEMENTS, MAX_TREE_DEPTH, MAX_VISITS, OBSERVE_BUDGET};
use std::collections::VecDeque;
use std::ffi::c_void;
use windows::core::{Interface, BOOL, BSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationValuePattern,
    UIA_InvokePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    SetForegroundWindow, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
};

// Direct user32 / shell32 / kernel32 FFI so no extra windows crate features are required.
const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
const MOUSEEVENTF_WHEEL: u32 = 0x0800;
const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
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
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn SendInput(c_inputs: u32, p_inputs: *const WinInput, cb_size: i32) -> u32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn OpenClipboard(hwnd: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
}

#[link(name = "kernel32")]
unsafe extern "system" {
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

fn mouse_event(flags: u32, data: u32) -> WinInput {
    WinInput {
        r#type: INPUT_MOUSE,
        u: InputUnion {
            mi: MouseInput { dx: 0, dy: 0, mouse_data: data, dw_flags: flags, time: 0, dw_extra_info: 0 },
        },
    }
}

fn key_event(vk: u16, scan: u16, flags: u32) -> WinInput {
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

fn enum_visible_windows() -> Vec<EnumEntry> {
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if n <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
        if title.is_empty() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // Never offer our own windows (Fairy's panel, the dock, consent cards) as targets.
        if pid == std::process::id() {
            return BOOL(1);
        }
        let exe = exe_name(pid).unwrap_or_default();
        let fg = unsafe { GetForegroundWindow() }.0 as isize;
        let out = unsafe { &mut *(lparam.0 as *mut Vec<EnumEntry>) };
        out.push(EnumEntry { hwnd: hwnd.0 as isize, pid, title, exe, active: hwnd.0 as isize == fg });
        BOOL(1)
    }

    let mut list: Vec<EnumEntry> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

fn exe_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit('\\').next().map(str::to_string)
}

pub(crate) fn list_apps() -> Vec<RunningApp> {
    enum_visible_windows()
        .into_iter()
        .map(|w| {
            let stem = exe_stem(&w.exe);
            RunningApp {
                name: w.title,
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
        "explorer" | "文件资源管理器" | "finder" => "explorer",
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

/// The process behind the running app called `app_name`, if any.
pub(crate) fn resolve_app(app_name: &str) -> Option<i64> {
    find_window(app_name).map(|w| w.pid as i64)
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Bring `hwnd` to the front without un-maximizing it, and confirm it really is in
/// front: synthetic input must never land in whatever other window has focus.
fn activate_hwnd(hwnd: isize) -> Result<(), String> {
    let h = HWND(hwnd as *mut _);
    let target_pid = window_pid(h);
    let is_front = || window_pid(unsafe { GetForegroundWindow() }) == target_pid && target_pid != 0;
    if is_front() {
        return Ok(());
    }
    unsafe {
        if IsIconic(h.0) != 0 {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if !SetForegroundWindow(h).as_bool() {
            // Foreground lock: a (harmless) Alt tap makes this process the last input
            // source, which Windows requires before handing focus over.
            let _ = send_inputs(&[key_event(VK_MENU, 0, 0), key_event(VK_MENU, 0, KEYEVENTF_KEYUP)]);
            let _ = SetForegroundWindow(h);
        }
    }
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(40));
        if is_front() {
            return Ok(());
        }
    }
    Err("无法把目标窗口切到前台，为避免误操作其他窗口已取消这一步；请重新 observe 或请用户手动切到该窗口".into())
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
        activate_hwnd(w.hwnd)?;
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

pub(crate) fn open_url(url: &str, app_name: Option<&str>) -> Result<String, String> {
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
    std::thread::sleep(std::time::Duration::from_millis(900));
    Ok(format!("已打开网址 {url}"))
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
    let hwnd = HWND(w.hwnd as *mut _);
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|_| "读不到目标窗口位置，请重试 observe".to_string())?;
    let win_rect = (
        rect.left as f64,
        rect.top as f64,
        (rect.right - rect.left).max(1) as f64,
        (rect.bottom - rect.top).max(1) as f64,
    );

    let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let elements = walk_uia(w.hwnd, win_rect, query.as_deref());
    let image_data_url = crate::context::screen::capture(crate::context::PrevFocus(w.hwnd)).map(|s| s.data_url());

    Ok(Observation {
        handle: TargetHandle(w.hwnd as i64),
        pid: w.pid as i64,
        app_name: if w.exe.is_empty() { w.title.clone() } else { w.exe },
        window_title: w.title,
        win_rect,
        elements,
        image_data_url,
    })
}

fn element_role(el: &IUIAutomationElement) -> String {
    clip(unsafe { el.CurrentLocalizedControlType() }.map(|b| b.to_string()).unwrap_or_default(), 24)
}

fn element_label(el: &IUIAutomationElement) -> String {
    clip(unsafe { el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default(), 60)
}

fn walk_uia(hwnd: isize, win_rect: (f64, f64, f64, f64), query: Option<&str>) -> Vec<UiElement> {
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
                if out.len() >= MAX_ELEMENTS || visits >= max_visits || started.elapsed() >= budget {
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
                    let mut actions = Vec::new();
                    if el.GetCurrentPattern(UIA_InvokePatternId).is_ok() {
                        actions.push("Invoke".into());
                    }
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
                        });
                    }
                }
                if depth < MAX_TREE_DEPTH {
                    let mut child = walker.GetFirstChildElement(&el).ok();
                    let mut idx = 0usize;
                    while let Some(c) = child {
                        if idx >= 40 {
                            break;
                        }
                        let mut np = path.clone();
                        np.push(idx);
                        let next = walker.GetNextSiblingElement(&c).ok();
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

/// Re-resolve an element by its tree path and check it is still the one the model saw
/// (same role and label); a list that re-sorted must not get a different item pressed.
fn resolve_uia(uia: &IUIAutomation, hwnd: isize, path: &[usize], role: &str, label: &str) -> Result<IUIAutomationElement, String> {
    unsafe {
        let mut cur = uia.ElementFromHandle(HWND(hwnd as *mut _)).map_err(|_| "无法获取窗口 UIA 元素".to_string())?;
        let walker = uia.ControlViewWalker().map_err(|_| "无法创建 UIA Walker".to_string())?;
        for &idx in path {
            let mut child = walker.GetFirstChildElement(&cur).map_err(|_| "界面已变化，请重新 observe".to_string())?;
            for _ in 0..idx {
                child = walker.GetNextSiblingElement(&child).map_err(|_| "界面已变化，请重新 observe".to_string())?;
            }
            cur = child;
        }
        if element_role(&cur) != role || element_label(&cur) != label {
            return Err("界面已变化（该编号对应的控件已不是原来那个），请重新 observe".into());
        }
        Ok(cur)
    }
}

pub(crate) fn ax_press(handle: TargetHandle, path: &[usize], role: &str, label: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<(), String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let el = resolve_uia(&uia, handle.0 as isize, path, role, label)?;
            let pat = el.GetCurrentPattern(UIA_InvokePatternId).map_err(|_| "该控件不支持后台 Invoke，请改用 click".to_string())?;
            let inv: IUIAutomationInvokePattern = pat.cast().map_err(|e| e.to_string())?;
            inv.Invoke().map_err(|e| format!("Invoke 失败：{e}"))
        })();
        CoUninitialize();
        res
    }
}

pub(crate) fn ax_set_value(handle: TargetHandle, path: &[usize], role: &str, label: &str, value: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<(), String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let el = resolve_uia(&uia, handle.0 as isize, path, role, label)?;
            let _ = el.SetFocus();
            let pat = el.GetCurrentPattern(UIA_ValuePatternId).map_err(|_| "该控件不支持直接写入，请改用 click + type_text".to_string())?;
            let vp: IUIAutomationValuePattern = pat.cast().map_err(|e| e.to_string())?;
            vp.SetValue(&BSTR::from(value)).map_err(|e| format!("写入失败：{e}"))
        })();
        CoUninitialize();
        res
    }
}

/// All the text of the page or document in window `handle`, without scrolling: the UIA
/// document's text range (browsers, Office, PDF readers), else the names of its text
/// elements. Cut at `max` chars.
pub(crate) fn read_text(handle: TargetHandle, max: usize) -> Result<String, String> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationTextPattern, TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
        UIA_TextControlTypeId, UIA_TextPatternId,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<String, String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let root = uia.ElementFromHandle(HWND(handle.0 as *mut _)).map_err(|_| "无法读取窗口".to_string())?;
            let doc_cond = uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_DocumentControlTypeId.0))
                .map_err(|e| e.to_string())?;
            if let Ok(doc) = root.FindFirst(TreeScope_Descendants, &doc_cond) {
                if let Ok(text) = doc
                    .GetCurrentPattern(UIA_TextPatternId)
                    .and_then(|p| p.cast::<IUIAutomationTextPattern>())
                    .and_then(|tp| tp.DocumentRange())
                    .and_then(|r| r.GetText(max as i32))
                {
                    let t = text.to_string();
                    if !t.trim().is_empty() {
                        return Ok(t);
                    }
                }
            }
            // No document with a text range: gather its text elements instead.
            let text_cond = uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_TextControlTypeId.0))
                .map_err(|e| e.to_string())?;
            let all = root.FindAll(TreeScope_Descendants, &text_cond).map_err(|e| e.to_string())?;
            let mut out = String::new();
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(el) = all.GetElement(i) else { continue };
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                if !name.trim().is_empty() {
                    out.push_str(name.trim());
                    out.push('\n');
                }
                if out.chars().count() >= max {
                    break;
                }
            }
            Ok(out)
        })();
        CoUninitialize();
        res
    }
}

pub(crate) fn click(handle: TargetHandle, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
    activate_hwnd(handle.0 as isize)?;
    let (down, up) = match button {
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    };
    unsafe { SetCursorPos(x.round() as i32, y.round() as i32) };
    std::thread::sleep(std::time::Duration::from_millis(20));
    for _ in 0..count.max(1) {
        send_inputs(&[mouse_event(down, 0), mouse_event(up, 0)])?;
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    Ok(())
}

pub(crate) fn hover(handle: TargetHandle, x: f64, y: f64) -> Result<(), String> {
    activate_hwnd(handle.0 as isize)?;
    unsafe { SetCursorPos(x.round() as i32, y.round() as i32) };
    Ok(())
}

/// Open a document with its default app (ShellExecute "open").
pub(crate) fn open_file(path: &str) -> Result<String, String> {
    shell_open(path, None).map_err(|e| format!("打开失败：{e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(900));
    Ok(format!("已用默认应用打开 {path}"))
}

pub(crate) fn drag(handle: TargetHandle, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<(), String> {
    activate_hwnd(handle.0 as isize)?;
    unsafe { SetCursorPos(fx.round() as i32, fy.round() as i32) };
    std::thread::sleep(std::time::Duration::from_millis(25));
    send_inputs(&[mouse_event(MOUSEEVENTF_LEFTDOWN, 0)])?;
    let steps = 12;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        unsafe { SetCursorPos((fx + (tx - fx) * t).round() as i32, (fy + (ty - fy) * t).round() as i32) };
        std::thread::sleep(std::time::Duration::from_millis(14));
    }
    send_inputs(&[mouse_event(MOUSEEVENTF_LEFTUP, 0)])
}

pub(crate) fn scroll(handle: TargetHandle, x: f64, y: f64, dx: i32, dy: i32) -> Result<(), String> {
    activate_hwnd(handle.0 as isize)?;
    unsafe { SetCursorPos(x.round() as i32, y.round() as i32) };
    std::thread::sleep(std::time::Duration::from_millis(20));
    // Positive `dy` scrolls down; Win32 WHEEL_DELTA is negative for scrolling down.
    if dy != 0 {
        send_inputs(&[mouse_event(MOUSEEVENTF_WHEEL, (-dy) as u32)])?;
    }
    if dx != 0 {
        send_inputs(&[mouse_event(MOUSEEVENTF_HWHEEL, dx as u32)])?;
    }
    Ok(())
}

fn vk_code(key: &str) -> Option<u16> {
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
        "backspace" | "delete" => 0x08,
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
        "forwarddelete" => 0x2E,
        "f1" => 0x70, "f2" => 0x71, "f3" => 0x72, "f4" => 0x73,
        "f5" => 0x74, "f6" => 0x75, "f7" => 0x76, "f8" => 0x77,
        "f9" => 0x78, "f10" => 0x79, "f11" => 0x7A, "f12" => 0x7B,
        _ => return None,
    })
}

pub(crate) fn type_text(handle: TargetHandle, text: &str, press_enter: bool) -> Result<(), String> {
    activate_hwnd(handle.0 as isize)?;
    let mut seq = Vec::new();
    for u in text.replace("\r\n", "\n").encode_utf16() {
        if u == '\n' as u16 {
            // A bare LF is not a line break for most Win32 controls, and plain Enter would
            // send the message in chat apps: Shift+Enter is a new line nearly everywhere.
            seq.push(key_event(0x10, 0, 0));
            seq.push(key_event(0x0D, 0, 0));
            seq.push(key_event(0x0D, 0, KEYEVENTF_KEYUP));
            seq.push(key_event(0x10, 0, KEYEVENTF_KEYUP));
            continue;
        }
        seq.push(key_event(0, u, KEYEVENTF_UNICODE));
        seq.push(key_event(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    send_inputs(&seq)?;
    if press_enter {
        std::thread::sleep(std::time::Duration::from_millis(30));
        send_hotkey(handle, "return", &[])?;
    }
    Ok(())
}

pub(crate) fn send_hotkey(handle: TargetHandle, key: &str, modifiers: &[String]) -> Result<(), String> {
    let Some(vk) = vk_code(key) else {
        return Err(format!("不支持的按键：{key}"));
    };
    activate_hwnd(handle.0 as isize)?;
    let mut mod_vks = Vec::new();
    for m in modifiers {
        match m.to_lowercase().as_str() {
            "mod" | "ctrl" | "control" => mod_vks.push(0x11u16),
            "shift" => mod_vks.push(0x10u16),
            "alt" | "option" => mod_vks.push(0x12u16),
            "cmd" | "command" | "meta" => mod_vks.push(0x5Bu16),
            _ => {}
        }
    }
    let mut seq = Vec::new();
    for &mv in &mod_vks {
        seq.push(key_event(mv, 0, 0));
    }
    seq.push(key_event(vk, 0, 0));
    seq.push(key_event(vk, 0, KEYEVENTF_KEYUP));
    for &mv in mod_vks.iter().rev() {
        seq.push(key_event(mv, 0, KEYEVENTF_KEYUP));
    }
    send_inputs(&seq)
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

pub(crate) fn window_control(handle: TargetHandle, action: &str) -> Result<String, String> {
    let h = HWND(handle.0 as *mut _);
    match action {
        "focus" => {
            activate_hwnd(handle.0 as isize)?;
            Ok("已将窗口置顶聚焦".into())
        }
        "maximize" => {
            unsafe {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
            Ok("已最大化窗口".into())
        }
        "minimize" => {
            unsafe {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
            Ok("已最小化窗口".into())
        }
        "close_tab" => {
            send_hotkey(handle, "w", &["mod".into()])?;
            Ok("已关闭当前标签页".into())
        }
        other => Err(format!("不支持的窗口操作：{other}")),
    }
}
