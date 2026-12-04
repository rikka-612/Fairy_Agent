//! UI scale beyond the display scale: Windows "Text size" (Settings → Accessibility →
//! Text size, 100–225 %).
//!
//! WebView2 applies that setting to the whole page, not just to text: one CSS px becomes
//! `display scale × text scale` device px. Our windows, though, are sized in design px ×
//! display scale only, so with a larger text size the page no longer fits its window and
//! gets cut off (the card's bottom, the launcher's right side, the dock eye).
//!
//! So every design-px → physical-px conversion multiplies by the text scale too
//! (`k(display_scale)`), and the windows grow with the page. When that would make the
//! card taller or wider than the monitor, the scale is capped (`applied`) and the
//! webviews are zoomed out by `applied / text` so page and window still match.
//!
//! macOS has no such setting for web content (its "Larger Text" display modes change
//! the display scale itself), so there the text scale is always 1.

use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Manager};

/// Largest windows we draw (design px): the card window, plus room for the menu bar /
/// taskbar so it still fits.
const CARD_W: f64 = 560.0 + 40.0;
const CARD_H: f64 = 540.0 + 80.0;

/// The scale in use (f64 bits); 1.0 until `refit` runs.
static APPLIED: AtomicU64 = AtomicU64::new(0x3FF0_0000_0000_0000);
/// The zoom last set on the webviews (f64 bits).
static ZOOM: AtomicU64 = AtomicU64::new(0x3FF0_0000_0000_0000);

/// Windows text scale factor (1.0–2.25), read fresh each time (the user can change it
/// while the app runs).
pub fn text_scale() -> f64 {
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn RegGetValueW(
                hkey: isize,
                sub_key: *const u16,
                value: *const u16,
                flags: u32,
                kind: *mut u32,
                data: *mut std::ffi::c_void,
                len: *mut u32,
            ) -> i32;
        }
        const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
        const RRF_RT_REG_DWORD: u32 = 0x10;
        let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (key, val) = (w("Software\\Microsoft\\Accessibility"), w("TextScaleFactor"));
        let mut data: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut data as *mut u32 as *mut _, &mut len)
        };
        if r == 0 && (100..=225).contains(&data) {
            return data as f64 / 100.0;
        }
        1.0
    }
    #[cfg(not(windows))]
    {
        1.0
    }
}

/// The extra scale in use (1.0 = none).
pub fn applied() -> f64 {
    f64::from_bits(APPLIED.load(Ordering::SeqCst))
}

/// Design px → physical px for a window on a display with scale `display_k`.
pub fn k(display_k: f64) -> f64 {
    display_k * applied()
}

/// The scale for a monitor of `logical_w × logical_h` (display-scale px): the text
/// scale, capped so the card fits on it.
fn fit(text: f64, logical_w: f64, logical_h: f64) -> f64 {
    let room = (logical_w / CARD_W).min(logical_h / CARD_H);
    text.min(room.max(1.0)).max(1.0)
}

/// Recompute the scale for the monitor the panel is about to show on (physical size and
/// display scale). When it changes, resize the fixed-size windows and re-zoom the webviews.
pub fn refit(app: &AppHandle, phys_w: u32, phys_h: u32, display_k: f64) -> f64 {
    let text = text_scale();
    let a = fit(text, phys_w as f64 / display_k, phys_h as f64 / display_k);
    let old = APPLIED.swap(a.to_bits(), Ordering::SeqCst);
    if f64::from_bits(old) != a {
        crate::log!("uiscale: text {text:.2}, applied {a:.2} (monitor {phys_w}x{phys_h} @ {display_k:.2})");
        if let Some(dock) = app.get_webview_window("dock") {
            let _ = dock.set_size(tauri::LogicalSize::new(crate::dock::DOCK_W * a, crate::dock::DOCK_H * a));
        }
    }
    sync_zoom(app, text, a);
    a
}

/// Refit for the primary monitor (startup, before the panel has a place).
pub fn refit_primary(app: &AppHandle) -> f64 {
    let Some(m) = app.primary_monitor().ok().flatten() else { return applied() };
    refit(app, m.size().width, m.size().height, m.scale_factor())
}

/// Zoom the webviews by `applied / text`: 1 unless the scale had to be capped.
fn sync_zoom(app: &AppHandle, text: f64, a: f64) {
    let z = a / text;
    if f64::from_bits(ZOOM.swap(z.to_bits(), Ordering::SeqCst)) == z {
        return;
    }
    for label in ["main", "dock", "welcome", "cuoverlay"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.set_zoom(z);
        }
    }
}

/// A webview created later (the welcome window) starts at the current zoom.
pub fn apply_zoom_to(w: &tauri::WebviewWindow) {
    let z = f64::from_bits(ZOOM.load(Ordering::SeqCst));
    if z != 1.0 {
        let _ = w.set_zoom(z);
    }
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn follows_the_text_scale_until_the_card_would_not_fit() {
        assert_eq!(fit(1.0, 1920.0, 1080.0), 1.0);
        assert_eq!(fit(1.5, 1920.0, 1080.0), 1.5);
        // 1366×768 at 150 % text: the card (620 high) only fits at 768/620.
        let a = fit(1.5, 1366.0, 768.0);
        assert!((a - 768.0 / 620.0).abs() < 1e-9);
        // Never below 1 (a tiny screen is the display scale's problem, not ours).
        assert_eq!(fit(2.0, 800.0, 500.0), 1.0);
    }
}
