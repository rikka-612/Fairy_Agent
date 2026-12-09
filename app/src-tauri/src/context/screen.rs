//! Screenshot of the frontmost window, taken when the panel is summoned and kept in
//! memory only. It is sent to the model only when the model asks for it
//! (`look_at_screen`) or the user attaches it by hand.

use base64::Engine;
use image::{DynamicImage, ImageFormat};
use std::io::Cursor;

/// Longest edge sent to the model: enough to read UI text, few enough tokens.
const MAX_EDGE: u32 = 1568;
/// Longest edge of the thumbnail shown in the panel.
const THUMB_EDGE: u32 = 320;

/// A captured window, ready to send.
#[derive(Clone)]
pub struct Screenshot {
    /// JPEG, at most `MAX_EDGE` on its long side.
    pub jpeg: std::sync::Arc<Vec<u8>>,
    /// Small JPEG as a data URL, for the panel.
    pub thumb_url: String,
}

impl Screenshot {
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.jpeg.as_slice())
    }

    pub fn data_url(&self) -> String {
        format!("data:image/jpeg;base64,{}", self.base64())
    }

    /// Build a `Screenshot` from a `data:image/...;base64,...` URL (e.g. pasted image).
    pub fn from_data_url(url: &str) -> Option<Self> {
        let (_, b64) = url.split_once(";base64,")?;
        let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
        let img = image::load_from_memory(&raw).ok()?;
        encode(img)
    }
}

/// Capture the window that was frontmost when the panel was summoned
/// (`front` is that window/app as recorded by `capture`). Slow-ish (50–300 ms):
/// call it off the UI path.
pub fn capture(front: super::PrevFocus) -> Option<Screenshot> {
    let started = std::time::Instant::now();
    #[cfg(target_os = "macos")]
    let img = super::macos::window_image(front.0 as i32)?;
    #[cfg(windows)]
    let img = super::win::window_image(front.0)?;
    #[cfg(not(any(target_os = "macos", windows)))]
    let img: DynamicImage = {
        let _ = front;
        return None;
    };
    let shot = encode(img)?;
    crate::log!("screenshot: {} KB in {:?}", shot.jpeg.len() / 1024, started.elapsed());
    Some(shot)
}

/// Capture an already resolved CGWindowID/HWND (0: the whole main screen), optionally
/// cropping before encoding.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn capture_window(id: i64, region: Option<(f64, f64, f64, f64)>) -> Option<Screenshot> {
    // 0 is the desktop target: the whole main screen.
    #[cfg(target_os = "macos")]
    let img = if id == 0 { super::macos::screen_image()? } else { super::macos::window_image_by_id(u32::try_from(id).ok()?)? };
    #[cfg(windows)]
    let img = if id == 0 { super::win::screen_image()? } else { super::win::window_image(id as isize)? };
    let Some(region) = region else { return encode(img) };
    let (w, h) = (img.width() as f64, img.height() as f64);
    let (nx, ny, nw, nh) = region;
    let x = ((nx.clamp(0.0, 1000.0) / 1000.0 * w).floor() as u32).min(img.width() - 1);
    let y = ((ny.clamp(0.0, 1000.0) / 1000.0 * h).floor() as u32).min(img.height() - 1);
    let cw = ((nw.clamp(10.0, 1000.0) / 1000.0 * w).ceil() as u32).min(img.width().saturating_sub(x)).max(1);
    let ch = ((nh.clamp(10.0, 1000.0) / 1000.0 * h).ceil() as u32).min(img.height().saturating_sub(y)).max(1);
    encode(img.crop_imm(x, y, cw, ch))
}

/// A window (0: the whole main screen) at full size, for reading text off it.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn raw_window(id: i64) -> Option<DynamicImage> {
    #[cfg(target_os = "macos")]
    return if id == 0 { super::macos::screen_image() } else { super::macos::window_image_by_id(u32::try_from(id).ok()?) };
    #[cfg(windows)]
    return if id == 0 { super::win::screen_image() } else { super::win::window_image(id as isize) };
}

/// The whole main screen at full size.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn raw_screen() -> Option<DynamicImage> {
    #[cfg(target_os = "macos")]
    return super::macos::screen_image();
    #[cfg(windows)]
    return super::win::screen_image();
}

/// The window the user was in (`front` as `capture` recorded it), full size.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn raw_front(front: super::PrevFocus) -> Option<DynamicImage> {
    #[cfg(target_os = "macos")]
    return super::macos::window_image(front.0 as i32);
    #[cfg(windows)]
    return super::win::window_image(front.0);
}

fn encode(img: DynamicImage) -> Option<Screenshot> {
    let full = shrink(&img, MAX_EDGE);
    let thumb = shrink(&full, THUMB_EDGE);
    let jpeg = to_jpeg(&full)?;
    let thumb_url = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(to_jpeg(&thumb)?)
    );
    Some(Screenshot { jpeg: std::sync::Arc::new(jpeg), thumb_url })
}

fn shrink(img: &DynamicImage, edge: u32) -> DynamicImage {
    if img.width().max(img.height()) <= edge {
        img.clone()
    } else {
        // `thumbnail` (area averaging) is many times faster than a filtered resize on a
        // full Retina window and just as readable when shrinking text.
        img.thumbnail(edge, edge)
    }
}

fn to_jpeg(img: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    img.to_rgb8().write_to(&mut out, ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}
