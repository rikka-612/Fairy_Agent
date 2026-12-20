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

/// Decode the bytes from this paste event directly. Never go back to the
/// system clipboard after an async send: it may already hold something else.
pub(crate) fn prepare_image(raw: &[u8]) -> Result<String, String> {
    let mut reader = image::ImageReader::new(Cursor::new(raw))
        .with_guessed_format().map_err(|_| "无法识别图片格式")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|_| "图片无法解码或尺寸过大，请重新截图")?;
    let mut img = shrink(&img, MAX_EDGE).to_rgba8();
    // JPEG does not carry alpha. Keep the white background of the composer.
    for pixel in img.pixels_mut() {
        let a = u16::from(pixel[3]);
        if a != 255 {
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * a + 255 * (255 - a) + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
    if img.pixels().all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0) {
        return Err("图片全黑，请重新截图或选择原图".into());
    }
    let bytes = to_jpeg(&DynamicImage::ImageRgba8(img)).ok_or("图片编码失败")?;
    Ok(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

#[cfg(windows)]
pub(crate) use super::win_client::HotkeyFrame;

#[cfg(not(windows))]
pub(crate) struct HotkeyFrame;

#[cfg(not(windows))]
impl HotkeyFrame {
    pub(crate) fn start() -> Option<Self> { None }
}

/// Capture the window that was frontmost when the panel was summoned
/// (`front` is that window/app as recorded by `capture`). Slow-ish (50–300 ms):
/// call it off the UI path.
pub fn capture(front: super::PrevFocus) -> Option<Screenshot> {
    capture_with_backup(front, None)
}

pub(crate) fn capture_with_backup(front: super::PrevFocus, backup: Option<HotkeyFrame>) -> Option<Screenshot> {
    #[cfg(not(windows))]
    let _ = backup;
    let started = std::time::Instant::now();
    #[cfg(target_os = "macos")]
    let img = super::macos::window_image(front.0 as i32)?;
    #[cfg(windows)]
    let Some(img) = super::win::front_image(front.0, backup) else {
        crate::log!("screenshot: no usable window frame after {:?}", started.elapsed());
        return None;
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let img: DynamicImage = {
        let _ = front;
        return None;
    };
    let Some(shot) = encode(img) else {
        crate::log!("screenshot: JPEG encoding failed after {:?}", started.elapsed());
        return None;
    };
    crate::log!("screenshot: {} KB in {:?}", shot.jpeg.len() / 1024, started.elapsed());
    Some(shot)
}

/// Capture an HWND (0 for the main screen), optionally cropping before encoding.
#[cfg(windows)]
pub(crate) fn capture_window(id: i64, region: Option<(f64, f64, f64, f64)>) -> Option<Screenshot> {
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
#[cfg(windows)]
pub(crate) fn raw_window(id: i64) -> Option<DynamicImage> {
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

/// Some renderers give PrintWindow a valid frame and toolbars, but no pixels
/// from the viewport. Look at the interior, not the title bar or window border.
#[cfg(any(windows, test))]
pub(super) fn blank_viewport(img: &impl image::GenericImageView<Pixel = image::Rgba<u8>>) -> bool {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 { return true; }
    let mut visible = 0;
    for row in 0..48 {
        for col in 0..48 {
            let [r, g, b, _] = img.get_pixel(w / 5 + col * w / 80, h / 5 + row * h / 80).0;
            if r.max(g).max(b) > 4 {
                visible += 1;
                if visible >= 24 { return false; }
            }
        }
    }
    true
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

pub(crate) fn to_jpeg(img: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    img.to_rgb8().write_to(&mut out, ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_png_retains_content_when_sent_to_agent() {
        let mut img = image::RgbaImage::from_pixel(2100, 160, image::Rgba([220, 20, 10, 255]));
        for (x, _, p) in img.enumerate_pixels_mut() {
            if x > 1200 { *p = image::Rgba([0, 0, 0, 0]); }
        }
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).unwrap();
        let url = prepare_image(png.get_ref()).unwrap();
        let shot = Screenshot::from_data_url(&url).unwrap();
        let actual = image::load_from_memory(&shot.jpeg).unwrap().to_rgb8();
        assert_eq!(actual.width(), MAX_EDGE);
        assert!(actual.get_pixel(50, 30)[0] > 190 && actual.get_pixel(50, 30)[1] < 40);
        assert!(actual.get_pixel(1400, 30)[1] > 245);
        let mut blank = Cursor::new(Vec::new());
        image::RgbImage::new(80, 60).write_to(&mut blank, ImageFormat::Png).unwrap();
        assert!(prepare_image(blank.get_ref()).unwrap_err().contains("全黑"));
        assert!(prepare_image(&[1, 2, 3]).is_err());
    }

    #[test]
    fn detects_empty_viewports_even_with_visible_toolbars() {
        let mut image = image::RgbImage::new(320, 240);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            if x < 40 || y < 40 { *pixel = image::Rgb([245; 3]); }
        }
        assert!(blank_viewport(&DynamicImage::ImageRgb8(image)));
        let dark = image::RgbImage::from_pixel(320, 240, image::Rgb([8, 10, 18]));
        assert!(!blank_viewport(&DynamicImage::ImageRgb8(dark)));
    }
}
