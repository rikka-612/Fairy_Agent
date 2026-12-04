//! Windows capture: foreground window via Win32, selected text via UI Automation.

use super::{PrevFocus, Snapshot};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, SetForegroundWindow};

pub fn capture() -> (Snapshot, PrevFocus, Option<std::path::PathBuf>) {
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
