//! Windows capture: foreground window via Win32, selected text via UI Automation.

use super::{PrevFocus, Snapshot};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, SetForegroundWindow};

pub fn capture() -> (Snapshot, PrevFocus, Option<std::path::PathBuf>) {
    let allow_copy = super::take_copy_fallback();
    let hwnd = unsafe { GetForegroundWindow() };
    let mut snap = Snapshot::default();
    if hwnd.0.is_null() {
        snap.note = Some("读不到前台窗口".into());
        return (snap, PrevFocus(0), None);
    }
    snap.window_title = window_title(hwnd);
    snap.app = process_name(hwnd).unwrap_or_default();
    let app_lower = snap.app.to_lowercase();
    let browser = is_browser_exe(&app_lower);
    let h_raw = hwnd.0 as isize;
    // UIA must run on an MTA thread; a dedicated thread keeps COM state off Tauri's threads.
    let (sel, url) = std::thread::spawn(move || uia_inspect(h_raw, browser))
        .join()
        .ok()
        .unwrap_or_default();
    snap.selected_text = sel;
    if !url.is_empty() {
        snap.url = url;
    }
    // Many apps expose no UIA text selection (WeChat's custom-drawn UI, Electron apps such
    // as Claude, most Qt apps): copy the selection instead, then put the clipboard back.
    if snap.selected_text.trim().is_empty() && allow_copy {
        let pid = window_pid(hwnd);
        if pid != std::process::id() && !NO_COPY_APPS.contains(&app_lower.as_str()) {
            let pdf = matches!(app_lower.as_str(), "acrobat.exe" | "acrord32.exe");
            if let Some(text) = copy::selection(hwnd, pdf) {
                snap.selected_text = text;
            }
        }
    }
    let workspace = if snap.app.eq_ignore_ascii_case("explorer.exe") {
        std::thread::spawn(move || explorer_folder(h_raw)).join().ok().flatten()
    } else {
        None
    };
    // Silently resolve the open local file for Office / WPS (via COM ROT) or generic
    // viewers like Acrobat / Foxit / SumatraPDF (via Recent .lnk matching window title).
    if snap.file_path.is_empty()
        && snap.url.is_empty()
        && !browser
        && !snap.app.eq_ignore_ascii_case("explorer.exe")
        && !snap.window_title.is_empty()
    {
        let title_clone = snap.window_title.clone();
        if let Some(p) = std::thread::spawn(move || resolve_open_file_win(&title_clone))
            .join()
            .ok()
            .flatten()
        {
            snap.file_path = p.to_string_lossy().into_owned();
        }
    }
    (snap, PrevFocus(hwnd.0 as isize), workspace)
}

/// The folder shown in the File Explorer window `hwnd`, via the Shell's window list.
fn explorer_folder(hwnd: isize) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CLSCTX_ALL;
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{IShellWindows, IWebBrowserApp, ShellWindows};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let found = (|| -> Option<String> {
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
            for i in 0..windows.Count().ok()? {
                let Ok(item) = windows.Item(&VARIANT::from(i)) else { continue };
                let Ok(browser) = item.cast::<IWebBrowserApp>() else { continue };
                if browser.HWND().ok()?.0 as isize != hwnd {
                    continue;
                }
                return Some(browser.LocationURL().ok()?.to_string());
            }
            None
        })();
        CoUninitialize();
        file_url_to_path(&found?)
    }
}

/// "file:///C:/Users/me/My%20Docs" → C:\Users\me\My Docs
fn file_url_to_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file:///")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'/' { b'\\' } else { bytes[i] });
        i += 1;
    }
    Some(String::from_utf8(out).ok()?.into())
}

pub fn front() -> PrevFocus {
    PrevFocus(unsafe { GetForegroundWindow() }.0 as isize)
}

#[repr(C)]
struct LastInputInfo {
    cb_size: u32,
    dw_time: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetLastInputInfo(plii: *mut LastInputInfo) -> i32;
    fn GetWindowLongW(hwnd: *mut std::ffi::c_void, index: i32) -> i32;
}

const GWL_STYLE: i32 = -16;
const WS_CAPTION: u32 = 0x00C0_0000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetTickCount() -> u32;
}

/// Seconds since the last keyboard or mouse input in this session.
fn idle_secs() -> u64 {
    let mut lii = LastInputInfo { cb_size: std::mem::size_of::<LastInputInfo>() as u32, dw_time: 0 };
    if unsafe { GetLastInputInfo(&mut lii) } == 0 {
        return 0;
    }
    // Both are 32-bit tick counts: wrapping_sub stays right across the 49.7-day wrap.
    (unsafe { GetTickCount() }.wrapping_sub(lii.dw_time) / 1000) as u64
}

/// Lightweight background probe: frontmost app, window title, fullscreen state.
/// Never touches COM / UIA / Explorer shell, never captures a screenshot.
pub fn probe_ambient() -> (super::AmbientSample, Option<std::path::PathBuf>) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return (super::AmbientSample::default(), None);
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let is_self = pid == std::process::id();
    let app = process_name(hwnd).unwrap_or_default();
    let window_title = window_title(hwnd);
    let fullscreen = if is_self || app.eq_ignore_ascii_case("explorer.exe") {
        false
    } else {
        unsafe {
            let mut wr = RECT::default();
            if GetWindowRect(hwnd, &mut wr).is_ok() {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                // A maximized window with a title bar covers the whole monitor too when the
                // taskbar auto-hides: only a captionless one is really fullscreen.
                let captioned = (GetWindowLongW(hwnd.0, GWL_STYLE) as u32 & WS_CAPTION) == WS_CAPTION;
                if !captioned && GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let mr = mi.rcMonitor;
                    wr.left <= mr.left && wr.top <= mr.top && wr.right >= mr.right && wr.bottom >= mr.bottom
                } else {
                    false
                }
            } else {
                false
            }
        }
    };
    (super::AmbientSample { app, window_title, workspace: String::new(), fullscreen, idle_secs: idle_secs(), is_self }, None)
}

pub fn restore_focus(prev: PrevFocus) {
    if prev.0 != 0 {
        // We are the foreground process at this point, so Windows allows handing focus over.
        unsafe {
            let _ = SetForegroundWindow(HWND(prev.0 as *mut _));
        }
    }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn process_name(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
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

fn is_browser_exe(app_lower: &str) -> bool {
    matches!(
        app_lower,
        "chrome.exe"
            | "msedge.exe"
            | "brave.exe"
            | "firefox.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "zen.exe"
            | "360chrome.exe"
            | "360chromex.exe"
            | "qqbrowser.exe"
            | "sogouexplorer.exe"
            | "comet.exe"
            | "dia.exe"
    )
}

fn normalize_browser_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("file://") {
        return Some(s.to_string());
    }
    if s.contains("://") || s.starts_with("about:") || s.starts_with("javascript:") || s.starts_with("data:") {
        return None;
    }
    let host = s.split('/').next().unwrap_or("");
    if host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')) {
        return Some(format!("https://{s}"));
    }
    None
}

fn uia_inspect(hwnd: isize, is_browser: bool) -> (String, String) {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationValuePattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ValuePatternId,
    };
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return (String::new(), String::new());
        }
        let res = (|| -> (String, String) {
            let Ok(uia): windows::core::Result<IUIAutomation> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            else {
                return (String::new(), String::new());
            };
            let sel = (|| -> windows::core::Result<String> {
                let focused = uia.GetFocusedElement()?;
                let pattern = focused.GetCurrentPattern(UIA_TextPatternId)?;
                let text: IUIAutomationTextPattern = pattern.cast()?;
                let ranges = text.GetSelection()?;
                let mut out = String::new();
                for i in 0..ranges.Length()? {
                    out.push_str(&ranges.GetElement(i)?.GetText(-1)?.to_string());
                }
                Ok(out)
            })()
            .unwrap_or_default();

            let mut url = String::new();
            if is_browser {
                if let Ok(win_el) = uia.ElementFromHandle(HWND(hwnd as *mut _)) {
                    // 1. Document control's ValuePattern holds the full URL in Chrome/Edge/Firefox
                    //    (including file:///... when viewing local PDFs), independent of UI language.
                    if let Ok(doc_cond) = uia.CreatePropertyCondition(
                        UIA_ControlTypePropertyId,
                        &VARIANT::from(UIA_DocumentControlTypeId.0 as i32),
                    ) {
                        if let Ok(doc_el) = win_el.FindFirst(TreeScope_Descendants, &doc_cond) {
                            if let Ok(pat) = doc_el.GetCurrentPattern(UIA_ValuePatternId) {
                                if let Ok(vp) = pat.cast::<IUIAutomationValuePattern>() {
                                    if let Ok(v) = vp.CurrentValue() {
                                        if let Some(u) = normalize_browser_url(&v.to_string()) {
                                            url = u;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // 2. Fallback: scan Edit controls (address bar) for a URL-like value.
                    if url.is_empty() {
                        if let Ok(edit_cond) = uia.CreatePropertyCondition(
                            UIA_ControlTypePropertyId,
                            &VARIANT::from(UIA_EditControlTypeId.0 as i32),
                        ) {
                            if let Ok(edits) = win_el.FindAll(TreeScope_Descendants, &edit_cond) {
                                let len = edits.Length().unwrap_or(0).min(8);
                                for i in 0..len {
                                    let Ok(ed) = edits.GetElement(i) else { continue };
                                    let Ok(pat) = ed.GetCurrentPattern(UIA_ValuePatternId) else { continue };
                                    let Ok(vp) = pat.cast::<IUIAutomationValuePattern>() else { continue };
                                    let Ok(v) = vp.CurrentValue() else { continue };
                                    if let Some(u) = normalize_browser_url(&v.to_string()) {
                                        url = u;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            (sel, url)
        })();
        CoUninitialize();
        res
    }
}

/// Resolve the currently open local file on Windows via:
/// 1. COM Running Object Table (Office: Word, PowerPoint, Excel; WPS Office).
/// 2. Windows Recent `.lnk` shortcuts matching the active window title (Acrobat, Foxit, etc.).
fn resolve_open_file_win(window_title: &str) -> Option<std::path::PathBuf> {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return None;
        }
        let found = rot_doc_for_title(window_title).or_else(|| recent_lnk_for_title(window_title));
        CoUninitialize();
        found
    }
}

unsafe fn rot_doc_for_title(window_title: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::{CoTaskMemFree, CreateBindCtx, GetRunningObjectTable, IMoniker};
    unsafe {
        let rot = GetRunningObjectTable(0).ok()?;
        let bind_ctx = CreateBindCtx(0).ok()?;
        let enum_m = rot.EnumRunning().ok()?;
        let mut best: Option<(std::path::PathBuf, usize)> = None;
        let mut batch: [Option<IMoniker>; 16] = Default::default();
        let mut fetched = 0u32;
        loop {
            let hr = enum_m.Next(&mut batch, Some(&mut fetched));
            if fetched == 0 {
                break;
            }
            for slot in &mut batch[..fetched as usize] {
                if let Some(moniker) = slot.take() {
                    if let Ok(pw) = moniker.GetDisplayName(&bind_ctx, None) {
                        if !pw.is_null() {
                            let s = pw.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(pw.0.cast()));
                            let p = std::path::PathBuf::from(&s);
                            if p.is_absolute() && p.is_file() {
                                let score = super::title_match_score(&p, window_title);
                                if score > 0 && best.as_ref().is_none_or(|(_, b)| score > *b) {
                                    best = Some((p, score));
                                }
                            }
                        }
                    }
                }
            }
            if hr.is_err() || fetched < 16 {
                break;
            }
        }
        best.map(|(p, _)| p)
    }
}

unsafe fn recent_lnk_for_title(window_title: &str) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{HRESULT, PCWSTR};
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    // Call IShellLinkW::GetPath (vtable slot 3 after IUnknown's 3 methods) directly so we
    // don't need the extra Win32_Storage_FileSystem Cargo feature for WIN32_FIND_DATAW.
    type GetPathFn = unsafe extern "system" fn(
        this: *mut std::ffi::c_void,
        psz_file: *mut u16,
        cch: i32,
        pfd: *mut std::ffi::c_void,
        flags: u32,
    ) -> HRESULT;

    let appdata = std::env::var_os("APPDATA")?;
    let recent_dir = std::path::PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Recent");
    let entries = std::fs::read_dir(&recent_dir).ok()?;
    let mut matched: Vec<(std::path::PathBuf, usize, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        // Strip `.lnk` so e.g. `paper.pdf.lnk` → `paper.pdf` for title matching.
        let inner_name = p.file_stem().map(std::path::PathBuf::from).unwrap_or_default();
        let score = super::title_match_score(&inner_name, window_title);
        if score == 0 {
            continue;
        }
        let mtime = entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        matched.push((p, score, mtime));
    }
    matched.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let raw = link.as_raw();
        let vtable = *(raw as *const *const *const std::ffi::c_void);
        let get_path: GetPathFn = std::mem::transmute(*vtable.add(3));
        for (lnk_path, _, _) in matched.into_iter().take(5) {
            let wide: Vec<u16> = lnk_path.as_os_str().encode_wide().chain(Some(0)).collect();
            if persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).is_err() {
                continue;
            }
            let mut target_buf = [0u16; 1024];
            let hr = get_path(raw, target_buf.as_mut_ptr(), target_buf.len() as i32, std::ptr::null_mut(), 0);
            if hr.is_ok() {
                let end = target_buf.iter().position(|&c| c == 0).unwrap_or(target_buf.len());
                let target = std::path::PathBuf::from(String::from_utf16_lossy(&target_buf[..end]));
                if target.is_file() {
                    return Some(target);
                }
            }
        }
    }
    None
}

pub(super) fn capture_allowed(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, IsWindow};
    let mut affinity = 0;
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && (GetWindowDisplayAffinity(hwnd, &mut affinity).is_err() || affinity == 0)
    }
}

/// Screenshots for computer tools must keep the exact window coordinate space.
pub fn window_image(raw: isize) -> Option<image::DynamicImage> {
    capture_target(raw, false, None)
}

/// Chat can use a separate render surface when window coordinates are unknown.
pub(super) fn front_image(raw: isize, backup: Option<super::screen::HotkeyFrame>) -> Option<image::DynamicImage> {
    capture_target(raw, true, backup)
}

fn capture_target(raw: isize, allow_surface_only: bool, backup: Option<super::screen::HotkeyFrame>) -> Option<image::DynamicImage> {
    const PW_RENDERFULLCONTENT: u32 = 2;
    let hwnd = HWND(raw as *mut _);
    let pid = window_pid(hwnd);
    if pid == 0 || !capture_allowed(hwnd) {
        crate::log!("screenshot: invalid or capture-protected window");
        return None;
    }
    let mut wgc_view = None;
    let started = std::time::Instant::now();
    let printed = print_window(hwnd, PW_RENDERFULLCONTENT);
    let blank = printed.as_ref().map_or(true, super::screen::blank_viewport);
    let views = super::win_visible::renderers(hwnd, blank, blank);
    let hole = |img: &image::DynamicImage| !blank && views.iter().any(|v| v.missing(img));
    let valid = || window_pid(hwnd) == pid && capture_allowed(hwnd);
    let mut printed = match printed {
        Ok(img) if !blank && !hole(&img) => {
            crate::log!("screenshot: window {}x{} in {:?}", img.width(), img.height(), started.elapsed());
            return valid().then_some(img);
        }
        Ok(img) => {
            let why = if blank { "blank viewport" } else { "missing renderer" };
            crate::log!("screenshot: window {why} {}x{} in {:?}", img.width(), img.height(), started.elapsed());
            Some(img)
        }
        Err(e) => {
            crate::log!("screenshot: window unavailable ({e})");
            None
        }
    };
    if !valid() { return None; }
    if !allow_surface_only && printed.is_none() {
        return attempt("WGC", || super::win_capture::capture(raw)).filter(|_| valid());
    }
    let mut restore = |v: super::win_visible::Viewport, surface: image::DynamicImage| {
        let other = HWND(v.raw as *mut _);
        if !valid() || !capture_allowed(other) || !super::win_visible::renderers(hwnd, blank, false).contains(&v) {
            crate::log!("screenshot: renderer changed during capture");
            return None;
        }
        if let (Some(frame), Some((x, y))) = (&mut printed, v.offset) {
            if !v.insert(frame, &surface) || super::screen::blank_viewport(frame) { return None; }
            crate::log!("screenshot: restored renderer at {x},{y} in {}x{} frame", frame.width(), frame.height());
            return printed.take();
        }
        if !allow_surface_only { return None; }
        crate::log!("screenshot: outer frame unavailable or misaligned, using renderer only");
        Some(surface)
    };
    for &v in views.iter().take(4) {
        let other = HWND(v.raw as *mut _);
        if !capture_allowed(other) || (!allow_surface_only && v.offset.is_none()) { continue; }
        if wgc_view.is_none() && !unsafe { windows::Win32::UI::WindowsAndMessaging::IsChild(hwnd, other) }.as_bool() {
            wgc_view = Some(v);
        }
        if let Some(img) = attempt("renderer PrintWindow", || print_window(other, PW_RENDERFULLCONTENT)).and_then(|img| restore(v, img)) {
            return Some(img);
        }
    }
    if let Some(backup) = backup
        && let Some(img) = attempt("hotkey client", || backup.take(raw, pid)).filter(|_| valid())
    {
        return Some(img);
    }
    // Some drivers leave the first full-content read black but can repaint
    // synchronously for the standard PrintWindow request. Retry only once.
    if valid() && let Some(img) = attempt("PrintWindow retry", || print_window(hwnd, 0))
        .filter(|img| valid() && !hole(img))
    {
        return Some(img);
    }
    if let Some(v) = wgc_view {
        if let Some(img) = attempt("renderer WGC", || super::win_capture::capture(v.raw)).and_then(|img| restore(v, img)) {
            return Some(img);
        }
    }
    if !valid() { return None; }
    attempt("WGC", || super::win_capture::capture(raw)).filter(|img| valid() && !hole(img))
}

type ImageResult = Result<image::DynamicImage, String>;

fn attempt(method: &str, take: impl FnOnce() -> ImageResult) -> Option<image::DynamicImage> {
    let started = std::time::Instant::now();
    match take() {
        Ok(img) if super::screen::blank_viewport(&img) => {
            crate::log!("screenshot: {method} blank viewport {}x{} in {:?}", img.width(), img.height(), started.elapsed());
            None
        }
        Ok(img) => {
            crate::log!("screenshot: {method} {}x{} in {:?}", img.width(), img.height(), started.elapsed());
            Some(img)
        }
        Err(e) => {
            crate::log!("screenshot: {method} unavailable ({e}) in {:?}", started.elapsed());
            None
        }
    }
}

fn print_window(hwnd: HWND, flags: u32) -> ImageResult {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.map_err(|e| format!("GetWindowRect HRESULT=0x{:08X}", e.code().0 as u32))?;
    gdi_image(r.right - r.left, r.bottom - r.top, |_, mem| {
        if !unsafe { PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(flags)) }.as_bool() {
            return Err(format!("PrintWindow returned false: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    })
}

/// The whole primary screen is reserved for tools that explicitly request it.
pub fn screen_image() -> Option<image::DynamicImage> {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    gdi_image(w, h, desktop_region(0, 0, w, h)).ok()
}

use windows::Win32::Graphics::Gdi::HDC;

fn desktop_region(x: i32, y: i32, w: i32, h: i32) -> impl FnOnce(HDC, HDC) -> Result<(), String> {
    use windows::Win32::Graphics::Gdi::{BitBlt, CAPTUREBLT, ROP_CODE, SRCCOPY};
    move |screen, mem| {
        unsafe { BitBlt(mem, 0, 0, w, h, Some(screen), x, y, ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0)) }
            .map_err(|e| e.to_string())
    }
}

// Sample the composed desktop in the exact coordinate space of pointer input.
// Live's encoder consumes native BGRA, including any popups on top of the app.
pub(crate) fn foreground_bgra(id: i64, pid: i64) -> ImageResult {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let hwnd = HWND(id as *mut _);
    if unsafe { GetForegroundWindow() } != hwnd || i64::from(window_pid(hwnd)) != pid || !capture_allowed(hwnd) {
        return Err("window unavailable".into());
    }
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.map_err(|e| e.to_string())?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if i64::from(w) * i64::from(h) > 12_000_000 { return Err("oversized preview".into()); }
    gdi_bgra(w, h, desktop_region(r.left, r.top, w, h)).map(image::DynamicImage::ImageRgba8)
}

pub(super) fn gdi_image(w: i32, h: i32, draw: impl FnOnce(HDC, HDC) -> Result<(), String>) -> ImageResult {
    let mut img = gdi_bgra(w, h, draw)?;
    for px in img.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    Ok(image::DynamicImage::ImageRgba8(img))
}

fn gdi_bgra(w: i32, h: i32, draw: impl FnOnce(HDC, HDC) -> Result<(), String>) -> Result<image::RgbaImage, String> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
        ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    if w <= 0 || h <= 0 || w as u64 * h as u64 > 64 * 1024 * 1024 {
        return Err(format!("invalid size {w}x{h}"));
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() { return Err("GetDC".into()); }
        let mem = CreateCompatibleDC(Some(screen));
        if mem.is_invalid() {
            ReleaseDC(None, screen);
            return Err("CreateCompatibleDC".into());
        }
        let bmp = CreateCompatibleBitmap(screen, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return Err("CreateCompatibleBitmap".into());
        }
        let old = SelectObject(mem, bmp.into());
        let result = if old.is_invalid() {
            Err("SelectObject".to_owned())
        } else {
            let result = draw(screen, mem);
            // GetDIBits requires the bitmap to be deselected, including on
            // the explicit whole-screen path.
            SelectObject(mem, old);
            result
        };
        let pixels = result.and_then(|_| {
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
            if lines != h { return Err(format!("GetDIBits {lines}/{h} scanlines")); }
            Ok(buf)
        });
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        image::RgbaImage::from_raw(w as u32, h as u32, pixels?)
            .ok_or_else(|| "invalid pixel buffer".into())
    }
}

pub(super) fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Apps where Ctrl+C must never be sent to read a selection: in a console it interrupts
/// the running program when nothing is selected. (Explorer would copy files, not text.)
const NO_COPY_APPS: &[&str] = &[
    "windowsterminal.exe", "cmd.exe", "powershell.exe", "pwsh.exe", "conhost.exe", "openconsole.exe", "wsl.exe",
    "wslhost.exe", "bash.exe", "mintty.exe", "alacritty.exe", "wezterm-gui.exe", "putty.exe", "kitty.exe", "tabby.exe",
    "hyper.exe", "mobaxterm.exe", "xshell.exe", "termius.exe", "warp.exe", "explorer.exe",
];

/// Read the selection by copying it: wait for the hotkey's modifiers to be released, save
/// the clipboard, send Ctrl+C, take the text if the clipboard changed, restore it.
mod copy {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    const INPUT_KEYBOARD: u32 = 1;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const VK_CONTROL: u16 = 0x11;
    const VK_C: u16 = 0x43;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    /// Handle-based formats (GDI objects): not a memory block, so not saved.
    const NON_HGLOBAL: &[u32] = &[2, 3, 9, 14, 0x80, 0x82, 0x83, 0x8E];
    /// Clipboards larger than this are left alone (and nothing is copied).
    const MAX_SAVE: usize = 64 * 1024 * 1024;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra: usize,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Input {
        kind: u32,
        ki: KeybdInput,
        // INPUT's union is as large as MOUSEINPUT; pad up to it.
        _pad: [u8; 8],
    }

    // Same functions as computer/win.rs declares, with its own (layout-identical) INPUT type.
    #[allow(clashing_extern_declarations)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
        fn SendInput(n: u32, inputs: *const Input, size: i32) -> u32;
        fn GetClipboardSequenceNumber() -> u32;
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn EnumClipboardFormats(format: u32) -> u32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalSize(mem: *mut c_void) -> usize;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }

    fn key(vk: u16, up: bool) -> Input {
        Input { kind: INPUT_KEYBOARD, ki: KeybdInput { vk, scan: 0, flags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, extra: 0 }, _pad: [0; 8] }
    }

    fn open() -> bool {
        for _ in 0..20 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Every memory-block format on the clipboard, copied; None when it cannot be read or
    /// is too large to hold.
    fn save() -> Option<Vec<(u32, Vec<u8>)>> {
        if !open() {
            return None;
        }
        let mut out = Vec::new();
        let mut total = 0usize;
        let mut ok = true;
        unsafe {
            let mut f = EnumClipboardFormats(0);
            while f != 0 {
                if !NON_HGLOBAL.contains(&f) {
                    let h = GetClipboardData(f);
                    if !h.is_null() {
                        let n = GlobalSize(h);
                        total += n;
                        if total > MAX_SAVE {
                            ok = false;
                            break;
                        }
                        let p = GlobalLock(h) as *const u8;
                        if !p.is_null() {
                            out.push((f, std::slice::from_raw_parts(p, n).to_vec()));
                            GlobalUnlock(h);
                        }
                    }
                }
                f = EnumClipboardFormats(f);
            }
            CloseClipboard();
        }
        ok.then_some(out)
    }

    fn restore(saved: &[(u32, Vec<u8>)], expected: u32) {
        if !open() {
            crate::log!("selection: could not reopen the clipboard to restore it");
            return;
        }
        unsafe {
            if GetClipboardSequenceNumber() != expected {
                CloseClipboard();
                crate::log!("selection: newer clipboard, skipping restore");
                return;
            }
            EmptyClipboard();
            for (f, data) in saved {
                let h = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
                if h.is_null() {
                    continue;
                }
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    GlobalFree(h);
                    continue;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                GlobalUnlock(h);
                if SetClipboardData(*f, h).is_null() {
                    GlobalFree(h);
                }
            }
            CloseClipboard();
        }
    }

    fn text() -> Option<String> {
        if !open() {
            return None;
        }
        let s = unsafe {
            let h = GetClipboardData(CF_UNICODETEXT);
            let p = if h.is_null() { std::ptr::null() } else { GlobalLock(h) as *const u16 };
            if p.is_null() {
                None
            } else {
                let mut n = 0usize;
                while *p.add(n) != 0 {
                    n += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                GlobalUnlock(h);
                Some(s)
            }
        };
        unsafe { CloseClipboard() };
        s
    }

    fn held(vk: i32) -> bool {
        (unsafe { GetAsyncKeyState(vk) } as u16) & 0x8000 != 0
    }

    use super::{GetForegroundWindow, HWND};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetGUIThreadInfo, GUITHREADINFO, GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE,
    };

    fn ready(target: HWND, pdf: bool) -> bool {
        if unsafe { GetForegroundWindow() } != target
            || [0x10, 0x11, 0x12, 0x5B, 0x5C, 0x20].iter().any(|&vk| held(vk)) {
            return false;
        }
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if unsafe { GetGUIThreadInfo(0, &mut gui) }.is_err() {
            return !pdf;
        }
        gui.hwndActive == target && (gui.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)).0 == 0
    }

    // Acrobat can enter menu mode briefly *after* Alt is released. Require a
    // continuous quiet interval. Never dismiss menus or pull focus back.
    fn settle(target: HWND, pdf: bool) -> bool {
        let start = Instant::now();
        let mut since = None;
        while start.elapsed() < Duration::from_millis(750) {
            if unsafe { GetForegroundWindow() } != target {
                crate::log!("selection: foreground changed, cancelled");
                return false;
            }
            if ready(target, pdf) {
                if !pdf || since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(70) {
                    return true;
                }
            } else {
                since = None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        crate::log!("selection: modifiers or menu still active, skipped copy");
        false
    }

    pub fn selection(target: HWND, pdf: bool) -> Option<String> {
        // Ctrl+C cannot safely round-trip bitmap handles. Never overwrite a
        // screenshot the user is about to paste into the hotkey panel.
        if crate::kit::clip::has_image() { return None; }
        let started = Instant::now();
        if !settle(target, pdf) { return None; }
        crate::kit::clip::quiet_for(Duration::from_secs(2));
        let Some(saved) = save() else {
            crate::log!("selection: clipboard unavailable or too large");
            return None;
        };
        let before = unsafe { GetClipboardSequenceNumber() };
        let seq = [key(VK_CONTROL, false), key(VK_C, false), key(VK_C, true), key(VK_CONTROL, true)];
        let attempts = if pdf { 2 } else { 1 };
        for attempt in 1..=attempts {
            if attempt > 1 && !settle(target, pdf) { return None; }
            if !ready(target, pdf) {
                crate::log!("selection: focus or menu changed before copy");
                return None;
            }
            // A late response during the retry delay still belongs to the first copy.
            if unsafe { GetClipboardSequenceNumber() } == before
                && unsafe { SendInput(seq.len() as u32, seq.as_ptr(), std::mem::size_of::<Input>() as i32) } != seq.len() as u32 {
                crate::log!("selection: Ctrl+C delivery failed");
                return None;
            }
            let deadline = Instant::now() + Duration::from_millis(if pdf { 360 } else { 280 });
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(12));
                if unsafe { GetForegroundWindow() } != target {
                    crate::log!("selection: foreground changed during copy");
                    return None;
                }
                if unsafe { GetClipboardSequenceNumber() } == before { continue; }
                std::thread::sleep(Duration::from_millis(25));
                let expected = unsafe { GetClipboardSequenceNumber() };
                let got = text().filter(|t| !t.trim().is_empty());
                restore(&saved, expected);
                crate::log!("selection: copied {} chars in {:?}, attempt={attempt}",
                    got.as_ref().map_or(0, |t| t.chars().count()), started.elapsed());
                return got;
            }
            crate::log!("selection: clipboard unchanged, attempt={attempt}/{attempts}");
        }
        None
    }
}
