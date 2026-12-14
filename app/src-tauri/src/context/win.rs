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
    // UIA must run on an MTA thread; a dedicated thread keeps COM state off Tauri's threads.
    snap.selected_text = std::thread::spawn(selected_text).join().ok().flatten().unwrap_or_default();
    // Many apps expose no UIA text selection (WeChat's custom-drawn UI, Electron apps such
    // as Claude, most Qt apps): copy the selection instead, then put the clipboard back.
    if snap.selected_text.trim().is_empty() && allow_copy {
        let app = snap.app.to_lowercase();
        let pid = window_pid(hwnd);
        if pid != std::process::id() && !NO_COPY_APPS.contains(&app.as_str()) {
            let pdf = matches!(app.as_str(), "acrobat.exe" | "acrord32.exe");
            if let Some(text) = copy::selection(hwnd, pdf) {
                snap.selected_text = text;
            }
        }
    }
    let workspace = if snap.app.eq_ignore_ascii_case("explorer.exe") {
        let h = hwnd.0 as isize;
        std::thread::spawn(move || explorer_folder(h)).join().ok().flatten()
    } else {
        None
    };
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

fn selected_text() -> Option<String> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let result = (|| -> windows::core::Result<String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let focused = uia.GetFocusedElement()?;
            let pattern = focused.GetCurrentPattern(UIA_TextPatternId)?;
            let text: IUIAutomationTextPattern = pattern.cast()?;
            let ranges = text.GetSelection()?;
            let mut out = String::new();
            for i in 0..ranges.Length()? {
                out.push_str(&ranges.GetElement(i)?.GetText(-1)?.to_string());
            }
            Ok(out)
        })();
        CoUninitialize();
        result.ok()
    }
}

/// The window `hwnd` (the one that was in front) as an image, via PrintWindow with
/// PW_RENDERFULLCONTENT so GPU-composed content (browsers, Electron) is included.
pub fn window_image(hwnd: isize) -> Option<image::DynamicImage> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let hwnd = HWND(hwnd as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        const PW_RENDERFULLCONTENT: u32 = 2;
        let printed = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !printed || lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA → RGBA
            px[3] = 255;
        }
        image::RgbaImage::from_raw(w as u32, h as u32, buf).map(image::DynamicImage::ImageRgba8)
    }
}

/// The whole primary screen (taskbar and Start menu included), copied from the screen DC.
pub fn screen_image() -> Option<image::DynamicImage> {
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, ROP_CODE, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let copied = BitBlt(mem, 0, 0, w, h, Some(screen), 0, 0, ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0)).is_ok();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !copied || lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA → RGBA
            px[3] = 255;
        }
        image::RgbaImage::from_raw(w as u32, h as u32, buf).map(image::DynamicImage::ImageRgba8)
    }
}

fn window_pid(hwnd: HWND) -> u32 {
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
