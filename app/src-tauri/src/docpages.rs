//! A local document's pages as images, so the model can read an invoice or a receipt
//! the same way it reads a screenshot. PDFs are rendered with the system's own PDF
//! renderer (CoreGraphics on macOS, Windows.Data.Pdf on Windows).

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{DynamicImage, ImageFormat};
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Pages read from one document. Invoices and receipts rarely run longer.
pub const MAX_PAGES: usize = 3;
/// Longest side of a page image, in pixels: small print stays legible.
const LONG_SIDE: u32 = 1600;
const MAX_BYTES: u64 = 30 * 1024 * 1024;

pub struct Pages {
    /// JPEG data URLs, first page first.
    pub images: Vec<String>,
    /// Pages in the document (may be more than were rendered).
    pub total: usize,
}

/// `~/…` or a complete path to an existing file.
pub fn resolve(text: &str) -> Result<PathBuf, String> {
    let text = text.trim();
    let path = match text.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
            .ok_or("找不到用户主目录")?.join(rest),
        None => PathBuf::from(text),
    };
    if !path.is_absolute() {
        return Err(format!("请给出文件的完整路径：{text}"));
    }
    let meta = std::fs::metadata(&path).map_err(|_| format!("找不到文件：{text}"))?;
    if !meta.is_file() {
        return Err(format!("这不是文件：{text}"));
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("文件太大（超过 {} MB）：{text}", MAX_BYTES >> 20));
    }
    Ok(path)
}

pub fn read(path: &Path) -> Result<Pages, String> {
    let extension = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    match extension.as_str() {
        "pdf" => render_pdf(path),
        "jpg" | "jpeg" | "png" => {
            let image = image::open(path).map_err(|e| format!("无法打开图片：{e}"))?;
            Ok(Pages { images: vec![jpeg_url(image)?], total: 1 })
        }
        "ofd" => Err("暂不支持 OFD 格式的电子发票，请提供 PDF 或图片版".into()),
        _ => convert_image(path).map(|image| Pages { images: vec![image], total: 1 }),
    }
}

fn jpeg_url(image: DynamicImage) -> Result<String, String> {
    let image = if image.width().max(image.height()) > LONG_SIDE { image.thumbnail(LONG_SIDE, LONG_SIDE) } else { image };
    let mut bytes = Vec::new();
    image.to_rgb8().write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    Ok(format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

/// Other image formats (HEIC from a phone, WebP, TIFF…) through the system converter.
#[cfg(target_os = "macos")]
fn convert_image(path: &Path) -> Result<String, String> {
    let out = std::env::temp_dir().join(format!("fairy-doc-{}-{}.jpg", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    let status = std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "jpeg", "-Z", &LONG_SIDE.to_string()]).arg(path).arg("--out").arg(&out)
        .output().map_err(|e| e.to_string())?;
    let image = status.status.success().then(|| image::open(&out).ok()).flatten();
    let _ = std::fs::remove_file(&out);
    jpeg_url(image.ok_or("无法读取这个文件，请提供 PDF、JPG 或 PNG")?)
}

#[cfg(not(target_os = "macos"))]
fn convert_image(_: &Path) -> Result<String, String> {
    Err("无法读取这个文件，请提供 PDF、JPG 或 PNG".into())
}

#[cfg(target_os = "macos")]
fn render_pdf(path: &Path) -> Result<Pages, String> {
    use core_foundation::{base::TCFType, url::CFURL};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point { x: f64, y: f64 }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size { width: f64, height: f64 }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect { origin: Point, size: Size }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Transform { a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64 }
    const CROP_BOX: i32 = 1;
    const PREMULTIPLIED_LAST: u32 = 1;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPDFDocumentCreateWithURL(url: *const c_void) -> *mut c_void;
        fn CGPDFDocumentRelease(document: *mut c_void);
        fn CGPDFDocumentGetNumberOfPages(document: *mut c_void) -> usize;
        fn CGPDFDocumentGetPage(document: *mut c_void, number: usize) -> *mut c_void;
        fn CGPDFPageGetBoxRect(page: *mut c_void, kind: i32) -> Rect;
        fn CGPDFPageGetRotationAngle(page: *mut c_void) -> i32;
        fn CGPDFPageGetDrawingTransform(page: *mut c_void, kind: i32, rect: Rect, rotate: i32, preserve: bool) -> Transform;
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, row: usize, space: *mut c_void, info: u32) -> *mut c_void;
        fn CGBitmapContextGetData(context: *mut c_void) -> *mut u8;
        fn CGBitmapContextGetBytesPerRow(context: *mut c_void) -> usize;
        fn CGContextRelease(context: *mut c_void);
        fn CGContextSetRGBFillColor(context: *mut c_void, r: f64, g: f64, b: f64, a: f64);
        fn CGContextFillRect(context: *mut c_void, rect: Rect);
        fn CGContextScaleCTM(context: *mut c_void, x: f64, y: f64);
        fn CGContextConcatCTM(context: *mut c_void, transform: Transform);
        fn CGContextDrawPDFPage(context: *mut c_void, page: *mut c_void);
    }

    let url = CFURL::from_path(path, false).ok_or("无法打开这个 PDF")?;
    let document = unsafe { CGPDFDocumentCreateWithURL(url.as_concrete_TypeRef() as *const c_void) };
    if document.is_null() {
        return Err("无法打开这个 PDF（文件可能损坏或已加密）".into());
    }
    struct Document(*mut c_void);
    impl Drop for Document {
        fn drop(&mut self) { unsafe { CGPDFDocumentRelease(self.0) } }
    }
    let document = Document(document);
    let total = unsafe { CGPDFDocumentGetNumberOfPages(document.0) };
    let mut images = Vec::new();
    for number in 1..=total.min(MAX_PAGES) {
        let page = unsafe { CGPDFDocumentGetPage(document.0, number) };
        if page.is_null() { continue }
        let box_rect = unsafe { CGPDFPageGetBoxRect(page, CROP_BOX) };
        let turned = unsafe { CGPDFPageGetRotationAngle(page) }.rem_euclid(180) == 90;
        let (points_w, points_h) = if turned { (box_rect.size.height, box_rect.size.width) } else { (box_rect.size.width, box_rect.size.height) };
        if points_w < 1.0 || points_h < 1.0 { continue }
        let scale = f64::from(LONG_SIDE) / points_w.max(points_h);
        let (width, height) = ((points_w * scale).round() as usize, (points_h * scale).round() as usize);
        let rgba = unsafe {
            let space = CGColorSpaceCreateDeviceRGB();
            let context = CGBitmapContextCreate(std::ptr::null_mut(), width, height, 8, 0, space, PREMULTIPLIED_LAST);
            CGColorSpaceRelease(space);
            if context.is_null() { return Err("无法渲染 PDF 页面".into()) }
            let whole = Rect { origin: Point { x: 0.0, y: 0.0 }, size: Size { width: width as f64, height: height as f64 } };
            CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(context, whole);
            CGContextScaleCTM(context, scale, scale);
            let target = Rect { origin: Point { x: 0.0, y: 0.0 }, size: Size { width: points_w, height: points_h } };
            CGContextConcatCTM(context, CGPDFPageGetDrawingTransform(page, CROP_BOX, target, 0, true));
            CGContextDrawPDFPage(context, page);
            let row = CGBitmapContextGetBytesPerRow(context);
            let data = CGBitmapContextGetData(context);
            let mut pixels = Vec::with_capacity(width * height * 4);
            for y in 0..height {
                pixels.extend_from_slice(std::slice::from_raw_parts(data.add(y * row), width * 4));
            }
            CGContextRelease(context);
            pixels
        };
        let image = image::RgbaImage::from_raw(width as u32, height as u32, rgba).ok_or("无法渲染 PDF 页面")?;
        images.push(jpeg_url(DynamicImage::ImageRgba8(image))?);
    }
    if images.is_empty() {
        return Err("这个 PDF 没有可读的页面".into());
    }
    Ok(Pages { images, total })
}

#[cfg(windows)]
fn render_pdf(path: &Path) -> Result<Pages, String> {
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Graphics::Imaging::BitmapEncoder;
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};

    let fail = |e: windows::core::Error| format!("无法打开这个 PDF：{}", e.message());
    // WinRT needs an apartment on this (worker) thread.
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str())).map_err(fail)?.get().map_err(fail)?;
    let document = PdfDocument::LoadFromFileAsync(&file).map_err(fail)?.get().map_err(fail)?;
    let total = document.PageCount().map_err(fail)? as usize;
    let mut images = Vec::new();
    for index in 0..total.min(MAX_PAGES) {
        let page = document.GetPage(index as u32).map_err(fail)?;
        let size = page.Size().map_err(fail)?;
        let options = PdfPageRenderOptions::new().map_err(fail)?;
        if size.Width >= size.Height {
            options.SetDestinationWidth(LONG_SIDE).map_err(fail)?;
        } else {
            options.SetDestinationHeight(LONG_SIDE).map_err(fail)?;
        }
        options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId().map_err(fail)?).map_err(fail)?;
        let stream = InMemoryRandomAccessStream::new().map_err(fail)?;
        page.RenderWithOptionsToStreamAsync(&stream, &options).map_err(fail)?.get().map_err(fail)?;
        let length = stream.Size().map_err(fail)? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).map_err(fail)?).map_err(fail)?;
        reader.LoadAsync(length).map_err(fail)?.get().map_err(fail)?;
        let mut png = vec![0u8; length as usize];
        reader.ReadBytes(&mut png).map_err(fail)?;
        let image = image::load_from_memory_with_format(&png, ImageFormat::Png).map_err(|e| e.to_string())?;
        images.push(jpeg_url(image)?);
    }
    if images.is_empty() {
        return Err("这个 PDF 没有可读的页面".into());
    }
    Ok(Pages { images, total })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn render_pdf(_: &Path) -> Result<Pages, String> {
    Err("这个系统上还不能读取 PDF".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "macos", windows))]
    fn renders_a_pdf_page_to_a_jpeg() {
        // A minimal one-page PDF with a line of text, with the cross-reference table
        // real PDFs have (Windows' reader refuses a file without one; PDFKit does not).
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Kids[3 0 R]/Count 1>>",
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 150]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>",
            "<</Length 44>>\nstream\nBT /F1 24 Tf 20 60 Td (Total 128.50) Tj ET\nendstream",
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>",
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
        }
        let xref = pdf.len();
        pdf += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for offset in offsets {
            pdf += &format!("{offset:010} 00000 n \n");
        }
        pdf += &format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1);
        let path = std::env::temp_dir().join(format!("fairy-docpages-{}.pdf", std::process::id()));
        std::fs::write(&path, pdf).unwrap();
        let pages = read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(pages.total, 1);
        assert_eq!(pages.images.len(), 1);
        let bytes = STANDARD.decode(pages.images[0].trim_start_matches("data:image/jpeg;base64,")).unwrap();
        let image = image::load_from_memory(&bytes).unwrap();
        // Landscape page: the long side is scaled to LONG_SIDE.
        assert_eq!(image.width(), LONG_SIDE);
        assert_eq!(image.height(), 800);
        // Not blank: the text left dark pixels.
        assert!(image.to_luma8().pixels().any(|p| p.0[0] < 100));
    }

    #[test]
    fn rejects_relative_and_missing_paths() {
        assert!(resolve("发票.pdf").unwrap_err().contains("完整路径"));
        let missing = std::env::temp_dir().join("fairy-no-such-dir").join("发票.pdf");
        assert!(resolve(&missing.to_string_lossy()).unwrap_err().contains("找不到"));
    }
}


pub(crate) fn tool_def() -> serde_json::Value {
    serde_json::json!({"type": "function", "function": {
        "name": "read_document",
        "description": "打开用户本机的 PDF 或图片文件（发票、收据、票据等），页面会作为图片放进对话供你阅读。用户给出文件路径、要你看文件或从文件里取值时调用。",
        "parameters": {"type": "object", "properties": {
            "path": {"type": "string", "description": "用户给出的完整文件路径（可用 ~/ 开头）"}
        }, "required": ["path"]}
    }})
}
