//! A single-use fallback for a user-initiated shortcut. Copy only the client
//! rectangle while its window is still in front, before the panel appears.
use super::win::{gdi_image, window_pid};
use image::DynamicImage;
use std::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BitBlt, GetMonitorInfoW, GetWindowRgnBox, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromRect, RGN_ERROR, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowInfo, GetWindowRect,
    IsIconic, IsWindowVisible, WINDOWINFO, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

type Shot = Result<DynamicImage, String>;

pub(crate) struct HotkeyFrame {
    raw: isize,
    pid: u32,
    rx: mpsc::Receiver<Shot>,
}

impl HotkeyFrame {
    pub(crate) fn start() -> Option<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        let raw = hwnd.0 as isize;
        let pid = window_pid(hwnd);
        if pid == 0 || pid == std::process::id() { return None; }
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("hotkey-client".into()).spawn(move || {
            let _ = tx.send(copy_client(HWND(raw as *mut _), pid));
        }).ok()?;
        Some(Self { raw, pid, rx })
    }

    pub(super) fn take(self, raw: isize, pid: u32) -> Shot {
        if (raw, pid) != (self.raw, self.pid) { return Err("foreground changed".into()); }
        self.rx.recv_timeout(std::time::Duration::from_millis(120)).map_err(|e| e.to_string())?
    }
}

fn copy_client(hwnd: HWND, pid: u32) -> Shot {
    let r = visible(hwnd, pid)?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    gdi_image(w, h, |screen, mem| {
        if visible(hwnd, pid)? != r { return Err("window moved".into()); }
        unsafe { BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY) }
            .map_err(|e| format!("BitBlt: {e}"))?;
        if visible(hwnd, pid)? != r { return Err("window moved".into()); }
        Ok(())
    })
}

struct Visibility {
    target: HWND,
    client: RECT,
    reached: bool,
}

// Stop at the first overlapping window, including non-activating tooltips
// and the assistant's own windows. A failed enumeration is never a pass.
unsafe extern "system" fn check_above(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    let check = unsafe { &mut *(data.0 as *mut Visibility) };
    if hwnd == check.target {
        check.reached = true;
        return false.into();
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() { return true.into(); }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() { return false.into(); }
        let c = check.client;
        if r.left >= c.right || r.right <= c.left || r.top >= c.bottom || r.bottom <= c.top
            || r.right <= r.left || r.bottom <= r.top { return true.into(); }
        let mut cloaked = 0u32;
        (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4).is_ok() && cloaked != 0).into()
    }
}

fn visible(hwnd: HWND, pid: u32) -> Result<RECT, String> {
    let mut info = WINDOWINFO { cbSize: size_of::<WINDOWINFO>() as u32, ..Default::default() };
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        if GetForegroundWindow() != hwnd || window_pid(hwnd) != pid || IsIconic(hwnd).as_bool()
            || !IsWindowVisible(hwnd).as_bool() { return Err("foreground changed".into()); }
        let mut affinity = 0;
        if GetWindowDisplayAffinity(hwnd, &mut affinity).is_err() || affinity != 0 {
            return Err("capture protected or unknown".into());
        }
        GetWindowInfo(hwnd, &mut info).map_err(|e| e.to_string())?;
        if info.dwExStyle.0 & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) != 0
            || GetWindowRgnBox(hwnd, &mut RECT::default()) != RGN_ERROR {
            return Err("layered or shaped window".into());
        }
        let c = info.rcClient;
        let display = MonitorFromRect(&c, MONITOR_DEFAULTTONULL);
        if display.is_invalid() || !GetMonitorInfoW(display, &mut monitor).as_bool() {
            return Err("no display".into());
        }
        let m = monitor.rcMonitor;
        if c.left < m.left || c.top < m.top || c.right > m.right || c.bottom > m.bottom {
            return Err("client crosses display bounds".into());
        }
        let mut check = Visibility { target: hwnd, client: c, reached: false };
        let _ = EnumWindows(Some(check_above), LPARAM((&raw mut check) as isize));
        if !check.reached || GetForegroundWindow() != hwnd { return Err("occluded or focus lost".into()); }
        Ok(c)
    }
}
