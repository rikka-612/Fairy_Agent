//! Reading text off an image with the system's own OCR: Vision on macOS
//! (VNRecognizeTextRequest, Chinese and English), Windows.Media.Ocr on Windows (the
//! languages of the user's profile). For apps whose controls the accessibility API
//! cannot see (Electron chat apps, canvases, remote desktops), and for screenshots.

use image::DynamicImage;
use std::borrow::Cow;
#[cfg(windows)]
use windows::Graphics::Imaging::BitmapPixelFormat;

/// One line of text and where it is, in 0..1 of the image (top-left origin).
#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Horizontal spans of non-space characters, preserving gaps between Windows words.
    pub(crate) spans: Vec<(f64, f64)>,
}

pub fn recognize(img: &DynamicImage) -> Result<Vec<Line>, String> {
    let img = scaled(img);
    #[cfg(windows)]
    let lines = windows_ocr(img.to_luma8().as_raw(), img.width(), img.height(), BitmapPixelFormat::Gray8)?;
    #[cfg(not(windows))]
    let lines = platform(&img)?;
    Ok(reading_order(lines))
}

/// Live's Windows capture already has the native pixel layout, including the unused alpha byte.
#[cfg(windows)]
pub(crate) fn recognize_bgra(img: &DynamicImage) -> Result<Vec<Line>, String> {
    let img = scaled(img);
    windows_ocr(img.as_bytes(), img.width(), img.height(), BitmapPixelFormat::Bgra8).map(reading_order)
}

fn scaled(img: &DynamicImage) -> Cow<'_, DynamicImage> {
    if img.width().max(img.height()) > 3000 {
        Cow::Owned(img.resize(3000, 3000, image::imageops::FilterType::Triangle))
    } else {
        Cow::Borrowed(img)
    }
}

fn reading_order(mut lines: Vec<Line>) -> Vec<Line> {
    for l in &mut lines {
        l.text = tidy(&l.text);
    }
    lines.retain(|l| !l.text.is_empty());
    // Row proximity is not transitive. Group against the top of each row
    // before sorting horizontally so each comparison uses just one axis.
    lines.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut start = 0;
    while start < lines.len() {
        let first = &lines[start];
        let mut end = start + 1;
        while end < lines.len() && lines[end].y - first.y < first.h.min(lines[end].h) * 0.5 {
            end += 1;
        }
        lines[start..end].sort_by(|a, b| a.x.total_cmp(&b.x));
        start = end;
    }
    lines
}

/// Windows OCR spaces out CJK characters ("你 好"): join those back.
fn tidy(s: &str) -> String {
    let cjk = |c: char| ('\u{2E80}'..='\u{9FFF}').contains(&c) || ('\u{F900}'..='\u{FAFF}').contains(&c) || ('\u{FF00}'..='\u{FFEF}').contains(&c) || ('\u{3000}'..='\u{303F}').contains(&c);
    let chars: Vec<char> = s.trim().chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let prev = out.chars().last();
            let next = chars.get(i + 1).copied();
            if prev.is_some_and(cjk) && next.is_some_and(cjk) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

#[cfg(target_os = "macos")]
fn platform(img: &DynamicImage) -> Result<Vec<Line>, String> {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo, kCGColorSpaceSRGB,
    };

    #[link(name = "Vision", kind = "framework")]
    unsafe extern "C" {}

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Size {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        origin: Point,
        size: Size,
    }
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[Point::ENCODING, Size::ENCODING]);
    }

    let class = |n: &std::ffi::CStr| AnyClass::get(n).ok_or_else(|| format!("系统里没有 {}", n.to_string_lossy()));
    objc2::rc::autoreleasepool(|_| unsafe {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let (pixels, channels, alpha) = match img {
            DynamicImage::ImageRgb8(rgb) => (CFData::from_bytes(rgb.as_raw()), 3, CGImageAlphaInfo::None),
            DynamicImage::ImageRgba8(rgba) => (CFData::from_bytes(rgba.as_raw()), 4, CGImageAlphaInfo::Last),
            _ => (CFData::from_bytes(img.to_rgba8().as_raw()), 4, CGImageAlphaInfo::Last),
        };
        let provider = CGDataProvider::with_cf_data(Some(&pixels)).ok_or("无法读取截图像素")?;
        let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).ok_or("无法创建 sRGB 色彩空间")?;
        let image = CGImage::new(w, h, 8, 8 * channels, w * channels, Some(&space),
            CGBitmapInfo::from_bits_retain(alpha.0), Some(&provider), std::ptr::null(), false,
            CGColorRenderingIntent::RenderingIntentDefault).ok_or("无法创建截图位图")?;
        let opts: *mut AnyObject = msg_send![class(c"NSDictionary")?, dictionary];
        let handler: *mut AnyObject = msg_send![class(c"VNImageRequestHandler")?, alloc];
        let handler: *mut AnyObject = msg_send![handler, initWithCGImage: &*image, options: opts];
        let request: *mut AnyObject = msg_send![class(c"VNRecognizeTextRequest")?, alloc];
        let request: *mut AnyObject = msg_send![request, init];
        if handler.is_null() || request.is_null() {
            return Err("Vision 初始化失败".to_string());
        }
        let _: () = msg_send![request, setRecognitionLevel: 0isize];
        let _: () = msg_send![request, setUsesLanguageCorrection: Bool::YES];
        let langs = ["zh-Hans", "zh-Hant", "en-US"].map(|l| crate::context::macos::ns_string(l));
        let langs: *mut AnyObject = msg_send![class(c"NSArray")?, arrayWithObjects: langs.as_ptr(), count: langs.len()];
        let _: () = msg_send![request, setRecognitionLanguages: langs];
        let requests: *mut AnyObject = msg_send![class(c"NSArray")?, arrayWithObject: request];
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![handler, performRequests: requests, error: &mut error];
        let mut out = Vec::new();
        if ok.as_bool() {
            let results: *mut AnyObject = msg_send![request, results];
            let n: usize = if results.is_null() { 0 } else { msg_send![results, count] };
            for i in 0..n {
                let obs: *mut AnyObject = msg_send![results, objectAtIndex: i];
                let cands: *mut AnyObject = msg_send![obs, topCandidates: 1usize];
                let c: usize = if cands.is_null() { 0 } else { msg_send![cands, count] };
                if c == 0 {
                    continue;
                }
                let best: *mut AnyObject = msg_send![cands, objectAtIndex: 0usize];
                let s: *mut AnyObject = msg_send![best, string];
                let p: *const std::ffi::c_char = if s.is_null() { std::ptr::null() } else { msg_send![s, UTF8String] };
                if p.is_null() {
                    continue;
                }
                let text = std::ffi::CStr::from_ptr(p).to_string_lossy().to_string();
                let r: Rect = msg_send![obs, boundingBox];
                // Vision's origin is bottom-left.
                out.push(Line { text, x: r.origin.x, y: 1.0 - r.origin.y - r.size.h, w: r.size.w, h: r.size.h, spans: vec![] });
            }
        }
        let _: () = msg_send![handler, release];
        let _: () = msg_send![request, release];
        if ok.as_bool() { Ok(out) } else { Err("Vision 没能识别这张图".to_string()) }
    })
}

#[cfg(windows)]
fn windows_ocr(pixels: &[u8], w: u32, h: u32, format: BitmapPixelFormat) -> Result<Vec<Line>, String> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    let read = || -> windows::core::Result<Vec<Line>> {
        static ENGINE: std::sync::OnceLock<OcrEngine> = std::sync::OnceLock::new();
        let engine = match ENGINE.get() {
            Some(engine) => engine,
            None => {
                let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
                ENGINE.get_or_init(|| engine)
            }
        };
        let writer = DataWriter::new()?;
        writer.WriteBytes(pixels)?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &writer.DetachBuffer()?, format, w as i32, h as i32, BitmapAlphaMode::Ignore,
        )?;
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        let mut lines = Vec::new();
        for line in result.Lines()? {
            let (mut x, mut y, mut right, mut bottom) = (w as f32, h as f32, 0_f32, 0_f32);
            let mut spans = Vec::new();
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                let n = word.Text()?.to_string_lossy().chars().filter(|c| !c.is_whitespace()).count();
                let edge = |i: usize| (r.X as f64 + r.Width as f64 * i as f64 / n as f64) / w as f64;
                spans.extend((0..n).map(|i| (edge(i), edge(i + 1))));
                x = x.min(r.X);
                y = y.min(r.Y);
                right = right.max(r.X + r.Width);
                bottom = bottom.max(r.Y + r.Height);
            }
            if spans.is_empty() { continue; }
            lines.push(Line {
                spans,
                text: line.Text()?.to_string_lossy(),
                x: x as f64 / w as f64, y: y as f64 / h as f64,
                w: (right - x) as f64 / w as f64, h: (bottom - y) as f64 / h as f64,
            });
        }
        Ok(lines)
    };

    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|e| e.to_string())?;
    let result = read();
    unsafe { RoUninitialize() };
    result.map_err(|e| {
        // windows-rs represents a successful TryCreate returning null as an empty error.
        if e.code().is_ok() {
            "这台电脑没装 OCR 语言包（设置 › 时间和语言 › 语言 里给中文或英文装上「光学字符识别」）".into()
        } else {
            format!("OCR 失败：{e}")
        }
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform(_img: &DynamicImage) -> Result<Vec<Line>, String> {
    Err("这个系统上没有 OCR".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cjk_spacing_is_joined() {
        assert_eq!(super::tidy("你 好 world 世 界"), "你好 world 世界");
    }

    #[test]
    fn overlapping_rows_do_not_chain_across_the_page() {
        let line = |text: &str, x, y| super::Line {
            text: text.into(), x, y, w: 0.1, h: 0.1, spans: vec![],
        };
        // A overlaps B and B overlaps C, but A and C belong to different rows.
        let lines = super::reading_order(vec![
            line("A", 0.8, 0.10), line("B", 0.5, 0.14), line("C", 0.2, 0.18),
        ]);
        assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["B", "A", "C"]);
    }

    /// Reads text drawn into an image: `cargo test --lib ocr_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn ocr_live() {
        let mut img = image::RgbaImage::from_pixel(900, 220, image::Rgba([255, 255, 255, 255]));
        let font = crate::kit::shots::font().expect("a CJK font");
        crate::kit::shots::text(&mut img, &font, (40.0, 40.0), "提交订单 Submit", 64.0, image::Rgba([0, 0, 0, 255]));
        let img = image::DynamicImage::ImageRgba8(img);
        let check = |lines: Vec<super::Line>| {
            assert!(lines.iter().any(|l| l.text.contains("提交") && l.text.contains("Submit") && l.w > 0. && l.h > 0.), "{lines:?}");
        };
        check(super::recognize(&img).unwrap());
        // Black on white has the same bytes in RGBA and BGRA.
        #[cfg(windows)]
        check(super::recognize_bgra(&img).unwrap());
        #[cfg(target_os = "macos")]
        check(super::recognize(&image::DynamicImage::ImageRgb8(img.to_rgb8())).unwrap());
    }
}
