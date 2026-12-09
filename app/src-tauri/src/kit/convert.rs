//! Converting files with what the computer already has: images in-process; documents
//! through Microsoft Office (Windows), LibreOffice, iWork or textutil (macOS); audio and
//! video through ffmpeg, or afconvert / avconvert on macOS. When nothing on this
//! computer can do it, the error says so (and the gap is kept).

use super::{expand, output_with_timeout, unique_path};
use crate::kit::files::format_size;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const IMAGES_IN: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "ico"];
const IMAGES_OUT: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp"];
const WORD: &[&str] = &["doc", "docx", "rtf", "odt", "txt", "html", "htm", "pages", "wps"];
const SHEET: &[&str] = &["xls", "xlsx", "csv", "ods", "numbers", "et"];
const SLIDES: &[&str] = &["ppt", "pptx", "odp", "key", "dps"];
const MEDIA: &[&str] = &["mp4", "mov", "mkv", "avi", "wmv", "flv", "webm", "m4v", "mp3", "wav", "m4a", "flac", "aac", "ogg", "wma", "aiff", "caf", "gif"];
const LONG: Duration = Duration::from_secs(600);

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default()
}

pub fn convert_file(args: &Value) -> Result<String, String> {
    let src = expand(args["path"].as_str().unwrap_or_default());
    if !src.is_file() {
        return Err(format!("找不到文件：{}", src.display()));
    }
    let from = ext(&src);
    let to = args["to"].as_str().unwrap_or(&from).trim().trim_start_matches('.').to_ascii_lowercase();
    let to = if to == "jpeg" { "jpg".to_string() } else { to };
    let max_side = args["max_side"].as_u64().map(|v| v.clamp(16, 20000) as u32);
    let quality = args["quality"].as_u64().map(|v| v.clamp(10, 100) as u8);
    let dest = match args["dest"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(d) => {
            let d = expand(d);
            if d.is_dir() { d.join(src.with_extension(&to).file_name().unwrap_or_default()) } else { d }
        }
        None if to == from || (to == "jpg" && from == "jpeg") => {
            let stem = src.file_stem().unwrap_or_default().to_string_lossy().to_string();
            src.with_file_name(format!("{stem}-转换.{to}"))
        }
        None => src.with_extension(&to),
    };
    let dest = unique_path(&dest);
    let before = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
    let how = if IMAGES_IN.contains(&from.as_str()) && IMAGES_OUT.contains(&to.as_str()) {
        image_convert(&src, &dest, &to, max_side, quality)?
    } else if MEDIA.contains(&from.as_str()) && MEDIA.contains(&to.as_str()) {
        media_convert(&src, &dest, &to, max_side)?
    } else if WORD.contains(&from.as_str()) || SHEET.contains(&from.as_str()) || SLIDES.contains(&from.as_str()) || from == "pdf" {
        document_convert(&src, &dest, &from, &to)?
    } else {
        return Err(format!("不支持把 .{from} 转成 .{to}。"));
    };
    if !dest.exists() {
        return Err(format!("转换没有产出文件（{how}）。"));
    }
    let after = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    Ok(format!("已转换（{how}）：{} → {}（{} → {}）", src.display(), dest.display(), format_size(before), format_size(after)))
}

fn image_convert(src: &Path, dest: &Path, to: &str, max_side: Option<u32>, quality: Option<u8>) -> Result<&'static str, String> {
    let img = match image::open(src) {
        Ok(i) => i,
        Err(e) => decode_with_system(src).ok_or_else(|| format!("打不开这张图片：{e}"))?,
    };
    let img = match max_side {
        Some(m) if img.width().max(img.height()) > m => img.resize(m, m, image::imageops::FilterType::Lanczos3),
        _ => img,
    };
    save_image(&img, dest, to, quality)?;
    Ok("图片")
}

pub fn save_image(img: &image::DynamicImage, dest: &Path, to: &str, quality: Option<u8>) -> Result<(), String> {
    let file = std::fs::File::create(dest).map_err(|e| format!("写不了 {}：{e}", dest.display()))?;
    let mut w = std::io::BufWriter::new(file);
    let r = match to {
        "jpg" | "jpeg" => {
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, quality.unwrap_or(85));
            img.to_rgb8().write_with_encoder(enc)
        }
        "webp" => img.to_rgba8().write_with_encoder(image::codecs::webp::WebPEncoder::new_lossless(&mut w)),
        "gif" => img.to_rgba8().write_to(&mut w, image::ImageFormat::Gif),
        "bmp" => img.to_rgba8().write_to(&mut w, image::ImageFormat::Bmp),
        "tif" | "tiff" => img.to_rgba8().write_to(&mut w, image::ImageFormat::Tiff),
        _ => img.write_to(&mut w, image::ImageFormat::Png),
    };
    drop(w);
    r.map_err(|e| {
        let _ = std::fs::remove_file(dest);
        format!("保存图片失败：{e}")
    })
}

/// HEIC and other formats the image crate cannot read: let the system decode them.
fn decode_with_system(src: &Path) -> Option<image::DynamicImage> {
    let tmp = std::env::temp_dir().join(format!("fairy-decode-{}.png", std::process::id()));
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("/usr/bin/sips");
        c.args(["-s", "format", "png"]).arg(src).arg("--out").arg(&tmp);
        output_with_timeout(c, Duration::from_secs(60)).ok()?;
    }
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName System.Drawing\n$i = [System.Drawing.Image]::FromFile($env:FAIRY_SRC)\n$i.Save($env:FAIRY_DEST, [System.Drawing.Imaging.ImageFormat]::Png)\n$i.Dispose()";
        let (s, d) = (src.to_string_lossy().to_string(), tmp.to_string_lossy().to_string());
        super::powershell(script, &[("FAIRY_SRC", &s), ("FAIRY_DEST", &d)], Duration::from_secs(60)).ok()?;
    }
    let img = image::open(&tmp).ok();
    let _ = std::fs::remove_file(&tmp);
    img
}

fn which(names: &[&str], extra: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path).chain(extra.iter().map(PathBuf::from));
    for d in dirs {
        for n in names {
            let p = d.join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub(crate) fn ffmpeg() -> Option<PathBuf> {
    which(&["ffmpeg", "ffmpeg.exe"], &["/opt/homebrew/bin", "/usr/local/bin", "C:\\ffmpeg\\bin", "C:\\Program Files\\ffmpeg\\bin"])
}

fn media_convert(src: &Path, dest: &Path, to: &str, max_side: Option<u32>) -> Result<&'static str, String> {
    if let Some(ff) = ffmpeg() {
        let mut c = std::process::Command::new(ff);
        c.args(["-y", "-hide_banner", "-loglevel", "error", "-i"]).arg(src);
        let scale = max_side.map(|m| format!("scale='min({m},iw)':-2"));
        match (to, scale) {
            ("gif", s) => {
                let s = s.unwrap_or_else(|| "scale='min(720,iw)':-2".into());
                c.args(["-vf", &format!("fps=10,{s}:flags=lanczos")]);
            }
            (_, Some(s)) => {
                c.args(["-vf", &s]);
            }
            _ => {}
        }
        c.arg(dest);
        super::hide_console(&mut c);
        output_with_timeout(c, LONG)?;
        return Ok("ffmpeg");
    }
    #[cfg(target_os = "macos")]
    {
        let audio_out = matches!(to, "m4a" | "wav" | "aiff" | "caf" | "aac");
        if audio_out {
            let (file, data) = match to {
                "wav" => ("WAVE", "LEI16"),
                "aiff" => ("AIFF", "BEI16"),
                "caf" => ("caff", "aac"),
                _ => ("m4af", "aac"),
            };
            let mut c = std::process::Command::new("/usr/bin/afconvert");
            c.args(["-f", file, "-d", data]).arg(src).arg(dest);
            output_with_timeout(c, LONG)?;
            return Ok("afconvert");
        }
        if matches!(to, "mov" | "mp4" | "m4v") {
            let preset = match max_side {
                Some(m) if m <= 640 => "Preset640x480",
                Some(m) if m <= 960 => "Preset960x540",
                Some(m) if m <= 1280 => "Preset1280x720",
                Some(m) if m <= 1920 => "Preset1920x1080",
                _ => "PresetHighestQuality",
            };
            let mut c = std::process::Command::new("/usr/bin/avconvert");
            c.args(["--preset", preset, "--source"]).arg(src).arg("--output").arg(dest);
            output_with_timeout(c, LONG)?;
            return Ok("avconvert");
        }
    }
    Err("这台电脑没有装 ffmpeg，转不了这种音视频格式。可以请用户装 ffmpeg（Mac：brew install ffmpeg；Windows：winget install ffmpeg），或派后台任务处理。".into())
}

pub(crate) fn soffice() -> Option<PathBuf> {
    which(
        &["soffice", "soffice.exe", "libreoffice"],
        &["/Applications/LibreOffice.app/Contents/MacOS", "C:\\Program Files\\LibreOffice\\program", "C:\\Program Files (x86)\\LibreOffice\\program"],
    )
}

fn document_convert(src: &Path, dest: &Path, from: &str, to: &str) -> Result<&'static str, String> {
    let mut tried = Vec::new();
    #[cfg(windows)]
    match office_convert(src, dest, from, to) {
        Ok(how) => return Ok(how),
        Err(e) => tried.push(e),
    }
    #[cfg(target_os = "macos")]
    if WORD.contains(&from) && WORD.contains(&to) && from != "pages" && to != "pages" && to != "wps" {
        let fmt = if to == "htm" { "html" } else { to };
        let mut c = std::process::Command::new("/usr/bin/textutil");
        c.args(["-convert", fmt]).arg(src).arg("-output").arg(dest);
        match output_with_timeout(c, Duration::from_secs(120)) {
            Ok(_) if dest.exists() => return Ok("textutil"),
            Ok(_) => {}
            Err(e) => tried.push(e),
        }
    }
    if let Some(so) = soffice() {
        let out_dir = std::env::temp_dir().join(format!("fairy-soffice-{}", crate::tasks::now_ms()));
        std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
        let mut c = std::process::Command::new(so);
        if from == "pdf" {
            c.arg("--infilter=writer_pdf_import");
        }
        c.args(["--headless", "--convert-to", to, "--outdir"]).arg(&out_dir).arg(src);
        super::hide_console(&mut c);
        let r = output_with_timeout(c, LONG);
        let made = std::fs::read_dir(&out_dir).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path());
        if let Some(made) = made {
            let moved = std::fs::rename(&made, dest).or_else(|_| std::fs::copy(&made, dest).map(|_| ()));
            let _ = std::fs::remove_dir_all(&out_dir);
            moved.map_err(|e| e.to_string())?;
            return Ok("LibreOffice");
        }
        let _ = std::fs::remove_dir_all(&out_dir);
        tried.push(r.err().unwrap_or_else(|| "LibreOffice 没有产出文件".into()));
    }
    #[cfg(target_os = "macos")]
    match iwork_convert(src, dest, from, to) {
        Ok(how) => return Ok(how),
        Err(e) => tried.push(e),
    }
    let _ = (from, to);
    Err(format!(
        "这台电脑上没有能做这种转换的软件（试过：{}）。装了 Microsoft Office 或 LibreOffice 就能转；也可以派后台任务处理。",
        if tried.is_empty() { "无".into() } else { tried.join("；") }
    ))
}

/// Office through JScript (cscript): plain late binding. PowerShell goes through .NET's
/// Office interop types, which some installs break (TYPE_E_ELEMENTNOTFOUND on misaka).
#[cfg(windows)]
fn office_convert(src: &Path, dest: &Path, from: &str, to: &str) -> Result<&'static str, String> {
    let (app, body) = if WORD.contains(&from) || from == "pdf" {
        let fmt = match to {
            "pdf" => 17,
            "docx" => 16,
            "doc" => 0,
            "rtf" => 6,
            "txt" => 7,
            "html" | "htm" => 10,
            "odt" => 23,
            _ => return Err(format!("Word 不能导出 .{to}")),
        };
        // Plain text opens as UTF-8 text (else Word asks which encoding).
        let open = if from == "txt" { "a.Documents.Open(src, false, true, false, \"\", \"\", false, \"\", \"\", 4, 65001)" } else { "a.Documents.Open(src, false, true)" };
        ("Word", format!("var a = new ActiveXObject(\"Word.Application\");\ntry {{ a.DisplayAlerts = 0; var d = {open}; if (!d) throw new Error(\"Word 打不开这个文件\"); d.SaveAs2(dst, {fmt}); d.Close(false); }} finally {{ a.Quit(); }}"))
    } else if SHEET.contains(&from) {
        let save = match to {
            "pdf" => "b.ExportAsFixedFormat(0, dst)",
            "xlsx" => "b.SaveAs(dst, 51)",
            "xls" => "b.SaveAs(dst, 56)",
            "csv" => "b.SaveAs(dst, 62)",
            "ods" => "b.SaveAs(dst, 60)",
            _ => return Err(format!("Excel 不能导出 .{to}")),
        };
        ("Excel", format!("var a = new ActiveXObject(\"Excel.Application\");\ntry {{ a.DisplayAlerts = false; var b = a.Workbooks.Open(src, 0, true); {save}; b.Close(false); }} finally {{ a.Quit(); }}"))
    } else if SLIDES.contains(&from) {
        let fmt = match to {
            "pdf" => 32,
            "pptx" => 24,
            "ppt" => 1,
            "odp" => 35,
            _ => return Err(format!("PowerPoint 不能导出 .{to}")),
        };
        ("PowerPoint", format!("var a = new ActiveXObject(\"PowerPoint.Application\");\ntry {{ var p = a.Presentations.Open(src, -1, 0, 0); p.SaveAs(dst, {fmt}); p.Close(); }} finally {{ a.Quit(); }}"))
    } else {
        return Err("不是 Office 文档".into());
    };
    let script = format!(
        "var env = new ActiveXObject(\"WScript.Shell\").Environment(\"PROCESS\");\nvar src = env(\"FAIRY_SRC\"), dst = env(\"FAIRY_DEST\");\n\
try {{\n{body}\nWScript.Echo(\"ok\");\n}} catch (e) {{ WScript.Echo(\"err \" + (e.message || e.description || e)); WScript.Quit(1); }}"
    );
    let file = std::env::temp_dir().join(format!("fairy-office-{}.js", crate::tasks::now_ms()));
    // UTF-16 with a BOM: cscript reads that as Unicode whatever the code page.
    let bytes: Vec<u8> = [0xFF, 0xFE].into_iter().chain(script.encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
    std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
    let mut c = std::process::Command::new("cscript");
    c.args(["//nologo", "//U", "//E:jscript"]).arg(&file).env("FAIRY_SRC", src).env("FAIRY_DEST", dest);
    let r = super::run_raw(c, LONG);
    let _ = std::fs::remove_file(&file);
    let (_, out, err, _) = r?;
    if dest.exists() {
        return Ok("Microsoft Office");
    }
    // //U: cscript writes UTF-16.
    let text = |b: &[u8]| String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>());
    let msg = format!("{} {}", text(&out), text(&err));
    let msg = msg.trim().trim_start_matches("err ").lines().next().unwrap_or("").trim().to_string();
    if msg.contains("Automation") || msg.contains("自动化服务器") {
        return Err(format!("没装 {app}"));
    }
    Err(format!("{app}：{}", if msg.is_empty() { "没有产出文件".into() } else { msg }))
}

#[cfg(target_os = "macos")]
fn iwork_convert(src: &Path, dest: &Path, from: &str, to: &str) -> Result<&'static str, String> {
    let app = if WORD.contains(&from) { "Pages" } else if SHEET.contains(&from) { "Numbers" } else if SLIDES.contains(&from) { "Keynote" } else { return Err("iWork 不能打开它".into()) };
    if !Path::new(&format!("/Applications/{app}.app")).exists() {
        return Err(format!("没装 {app}"));
    }
    let fmt = match (app, to) {
        (_, "pdf") => "PDF",
        ("Pages", "docx") => "Microsoft Word",
        ("Pages", "txt") => "unformatted text",
        ("Pages", "rtf") => "formatted text",
        ("Numbers", "xlsx") => "Microsoft Excel",
        ("Numbers", "csv") => "CSV",
        ("Keynote", "pptx") => "Microsoft PowerPoint",
        _ => return Err(format!("{app} 不能导出 .{to}")),
    };
    let script = format!(
        "on run argv\nset s to POSIX file (item 1 of argv)\nset d to POSIX file (item 2 of argv)\ntell application \"{app}\"\nset doc to open s\nexport doc to d as {fmt}\nclose doc saving no\nend tell\nend run"
    );
    let mut c = std::process::Command::new("/usr/bin/osascript");
    c.arg("-e").arg(script).arg(src).arg(dest);
    output_with_timeout(c, LONG).map_err(|e| format!("{app}：{e}"))?;
    if dest.exists() { Ok("iWork") } else { Err(format!("{app} 没有产出文件")) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn image_resize_and_format() {
        let dir = std::env::temp_dir().join(format!("fairy-conv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("图.png");
        image::RgbImage::from_fn(400, 200, |x, _| image::Rgb([x as u8, 0, 0])).save(&src).unwrap();
        let r = super::convert_file(&serde_json::json!({"path": src.to_string_lossy(), "to": "jpg", "max_side": 100, "quality": 70})).unwrap();
        let out = dir.join("图.jpg");
        assert!(out.exists(), "{r}");
        let img = image::open(&out).unwrap();
        assert_eq!((img.width(), img.height()), (100, 50));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod live {
    /// Converts with whatever office software this computer has (run in the user's session).
    #[test]
    #[ignore]
    fn office_live() {
        let dir = std::env::temp_dir().join(format!("fairy-office-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("报价单.txt");
        std::fs::write(&txt, "Fairy 报价单 测试").unwrap();
        for (path, to) in [(txt.clone(), "docx"), (dir.join("报价单.docx"), "pdf")] {
            let r = super::convert_file(&serde_json::json!({"path": path.to_string_lossy(), "to": to}));
            println!("{to}: {r:?}");
            assert!(r.is_ok());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
