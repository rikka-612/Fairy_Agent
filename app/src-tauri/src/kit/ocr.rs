//! Reading text off an image with the system's own OCR: Vision on macOS
//! (VNRecognizeTextRequest, Chinese and English), Windows.Media.Ocr on Windows (the
//! languages of the user's profile). For apps whose controls the accessibility API
//! cannot see (Electron chat apps, canvases, remote desktops), and for screenshots.

use image::DynamicImage;

/// One line of text and where it is, in 0..1 of the image (top-left origin).
#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub fn recognize(img: &DynamicImage) -> Result<Vec<Line>, String> {
    // Very large images are slow and gain nothing.
    let img = if img.width().max(img.height()) > 3000 { img.resize(3000, 3000, image::imageops::FilterType::Triangle) } else { img.clone() };
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    let mut lines = platform(&png)?;
    for l in &mut lines {
        l.text = tidy(&l.text);
    }
    lines.retain(|l| !l.text.is_empty());
    // Reading order: top to bottom, then left to right.
    lines.sort_by(|a, b| {
        let same_row = (a.y - b.y).abs() < a.h.min(b.h) * 0.5;
        if same_row { a.x.total_cmp(&b.x) } else { a.y.total_cmp(&b.y) }
    });
    Ok(lines)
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
fn platform(png: &[u8]) -> Result<Vec<Line>, String> {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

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
        let data: *mut AnyObject = msg_send![class(c"NSData")?, dataWithBytes: png.as_ptr() as *const std::ffi::c_void, length: png.len()];
        let opts: *mut AnyObject = msg_send![class(c"NSDictionary")?, dictionary];
        let handler: *mut AnyObject = msg_send![class(c"VNImageRequestHandler")?, alloc];
        let handler: *mut AnyObject = msg_send![handler, initWithData: data, options: opts];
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
                out.push(Line { text, x: r.origin.x, y: 1.0 - r.origin.y - r.size.h, w: r.size.w, h: r.size.h });
            }
        }
        let _: () = msg_send![handler, release];
        let _: () = msg_send![request, release];
        if ok.as_bool() { Ok(out) } else { Err("Vision 没能识别这张图".to_string()) }
    })
}

#[cfg(windows)]
fn platform(png: &[u8]) -> Result<Vec<Line>, String> {
    let file = std::env::temp_dir().join(format!("fairy-ocr-{}-{}.png", std::process::id(), crate::tasks::now_ms()));
    std::fs::write(&file, png).map_err(|e| e.to_string())?;
    let script = r#"Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder,Windows.Foundation,ContentType=WindowsRuntime]
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } | Select-Object -First 1
function Await($op, [Type]$t) { $task = $asTask.MakeGenericMethod($t).Invoke($null, @($op)); [void]$task.Wait(-1); $task.Result }
$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:FAIRY_IMG)) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $engine) { throw 'no OCR language' }
$result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
$W = [double]$bitmap.PixelWidth; $H = [double]$bitmap.PixelHeight
$lines = @(foreach ($line in $result.Lines) {
  $r = @($line.Words | ForEach-Object { $_.BoundingRect })
  if ($r.Count -eq 0) { continue }
  $x1 = ($r | ForEach-Object { $_.X } | Measure-Object -Minimum).Minimum
  $y1 = ($r | ForEach-Object { $_.Y } | Measure-Object -Minimum).Minimum
  $x2 = ($r | ForEach-Object { $_.X + $_.Width } | Measure-Object -Maximum).Maximum
  $y2 = ($r | ForEach-Object { $_.Y + $_.Height } | Measure-Object -Maximum).Maximum
  [pscustomobject]@{ t = $line.Text; x = $x1 / $W; y = $y1 / $H; w = ($x2 - $x1) / $W; h = ($y2 - $y1) / $H }
})
$stream.Dispose()
ConvertTo-Json -InputObject $lines -Compress -Depth 3"#;
    let path = file.to_string_lossy().to_string();
    let r = crate::kit::powershell(script, &[("FAIRY_IMG", &path)], std::time::Duration::from_secs(40));
    let _ = std::fs::remove_file(&file);
    let out = r.map_err(|e| if e.contains("no OCR language") { "这台电脑没装 OCR 语言包（设置 › 时间和语言 › 语言 里给中文或英文装上「光学字符识别」）".to_string() } else { format!("OCR 失败：{e}") })?;
    let json = out.lines().map(str::trim).rfind(|l| l.starts_with('[') || l.starts_with('{')).unwrap_or("[]");
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("OCR 结果读不懂：{e}"))?;
    let items = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(_) => vec![v],
        _ => Vec::new(),
    };
    Ok(items
        .iter()
        .map(|i| Line {
            text: i["t"].as_str().unwrap_or_default().to_string(),
            x: i["x"].as_f64().unwrap_or(0.0),
            y: i["y"].as_f64().unwrap_or(0.0),
            w: i["w"].as_f64().unwrap_or(0.0),
            h: i["h"].as_f64().unwrap_or(0.0),
        })
        .collect())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform(_png: &[u8]) -> Result<Vec<Line>, String> {
    Err("这个系统上没有 OCR".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cjk_spacing_is_joined() {
        assert_eq!(super::tidy("你 好 world 世 界"), "你好 world 世界");
    }

    /// Reads text drawn into an image: `cargo test --lib ocr_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn ocr_live() {
        let mut img = image::RgbaImage::from_pixel(900, 220, image::Rgba([255, 255, 255, 255]));
        let font = crate::kit::shots::font().expect("a CJK font");
        crate::kit::shots::text(&mut img, &font, (40.0, 40.0), "提交订单 Submit", 64.0, image::Rgba([0, 0, 0, 255]));
        let lines = super::recognize(&image::DynamicImage::ImageRgba8(img)).unwrap();
        println!("{lines:?}");
        assert!(lines.iter().any(|l| l.text.contains("提交") && l.text.contains("Submit")));
    }
}
