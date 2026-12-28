//! Local file evidence for the desktop agent. Reading a file never launches a viewer.
use super::transfer;
#[path = "pptx_media.rs"]
pub(super) mod pptx_media;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{
        "name":"inspect_files",
        "description":"一次查看多个本地文件是否存在、实际路径、大小、修改时间、图片格式和尺寸。PPTX、DOCX、XLSX 的 media_sample 列出内嵌媒体，PPTX 的 slide_images 按实际页序列出前 12 页的直接嵌入图片。get_image_from_computer 可按 slide 或 part 直接提取原图。可比较文件哈希，检查透明度和颜色。无需打开应用或写命令。单文件返回 path、bytes 等字段。",
        "parameters":{"type":"object","properties":{
            "paths":{"type":"array","items":{"type":"string"},"minItems":1},
            "sha256":{"type":"boolean","description":"需要确认内容是否相同或是否改动时计算"},
            "pixels":{"type":"boolean","description":"解码图像，采样不透明像素的主要颜色、透明度范围"}
        },"required":["paths"]}
    }})
}

fn digest(path: &Path, stop: &AtomicBool) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 65536];
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(format!("{:x}", sha.finalize()))
}

// Inspect the saved package without launching Office or extracting files.
// Slide parts and media are evidence about the file, not presentation order
// or the number of times a shared picture appears on a particular slide.
pub(super) fn office_parts(path: &Path) -> Option<(&'static str, &'static str)> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "pptx" | "pptm" | "ppsx" => Some(("ppt/media/", "ppt/presentation.xml")),
        "docx" | "docm" => Some(("word/media/", "word/document.xml")),
        "xlsx" | "xlsm" => Some(("xl/media/", "xl/workbook.xml")),
        _ => None,
    }
}
fn package_parts(file: File, (prefix, main): (&str, &str)) -> Option<Value> {
    let mut zip = zip::ZipArchive::new(file).ok()?;
    zip.by_name(main).ok()?;
    let mut slides = 0;
    let mut media = vec![];
    for name in zip.file_names() {
        if name
            .strip_prefix("ppt/slides/slide")
            .and_then(|s| s.strip_suffix(".xml"))
            .is_some_and(|n| n.parse::<u32>().is_ok())
        {
            slides += 1;
        }
        if let Some(file) = name.strip_prefix(prefix)
            && !file.is_empty()
            && !file.contains('/')
        {
            media.push(name.to_owned());
        }
    }
    media.sort_unstable();
    let mut sample = vec![];
    for name in media.iter().take(12) {
        let Ok(entry) = zip.by_name(name) else {
            continue;
        };
        let mut item = json!({"part":name, "bytes":entry.size()});
        let mut header = Vec::new();
        if entry.take(65536).read_to_end(&mut header).is_ok()
            && let Ok(reader) =
                image::ImageReader::new(std::io::Cursor::new(header)).with_guessed_format()
            && let Ok((w, h)) = reader.into_dimensions()
        {
            item["pixels"] = json!([w, h]);
        }
        sample.push(item);
    }
    let mut info = json!({"media_count":media.len(),"media_sample":sample});
    if prefix == "ppt/media/" {
        info["slide_parts"] = json!(slides);
        if !media.is_empty()
            && let Some(order) = pptx_media::order(&mut zip)
        {
            let mut images = json!({});
            for (i, part) in order.iter().take(12).enumerate() {
                if let Some(parts) = pptx_media::images(&mut zip, part) {
                    images[(i + 1).to_string()] = json!(parts);
                }
            }
            info["slide_images"] = images;
        }
    }
    Some(info)
}

// Alpha extrema cover all pixels, even a thin transparent edge. The colour
// histogram is sampled so high-resolution photos have bounded memory cost.
pub(super) fn pixel_facts(img: &image::RgbaImage, facts: &mut Value) {
    let mut counts = std::collections::HashMap::new();
    let mut low = 255;
    let mut high = 0;
    let stride = ((img.len() / 4) / 150000).max(1);
    for (i, pixel) in img.pixels().enumerate() {
        let [r, g, b, a] = pixel.0;
        low = low.min(a);
        high = high.max(a);
        if a == 255 && i % stride == 0 {
            *counts.entry((r, g, b)).or_insert(0usize) += 1;
        }
    }
    facts["sample_stride"] = json!(stride);
    facts["alpha_range"] = json!([low, high]);
    if let Some(((r, g, b), _)) = counts.into_iter().max_by_key(|(rgb, n)| (*n, *rgb)) {
        facts["most_common_opaque_color"] = json!(format!("#{r:02X}{g:02X}{b:02X}"));
    }
}

pub(super) fn details(path: &Path, pixels: bool) -> Result<Value, String> {
    let meta = path.metadata().map_err(|e| e.to_string())?;
    let mut facts = json!({
        "path":path,"bytes":meta.len(),"directory":meta.is_dir(),
        "modified_unix_ms":meta.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_millis())
    });
    if !meta.is_file() {
        return Ok(facts);
    }
    let mut header = [0; 32];
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let n = file.read(&mut header).map_err(|e| e.to_string())?;
    let header = &header[..n];
    if header.starts_with(b"%PDF-") {
        facts["format"] = json!("PDF");
    }
    if header.starts_with(b"PK\x03\x04") {
        facts["container"] = json!("ZIP");
        if let Some(labels) = office_parts(path)
            && let Some(parts) = package_parts(file, labels)
        {
            let ext = path
                .extension()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase();
            facts["format"] = json!(ext.to_ascii_uppercase());
            facts[&ext] = parts;
        }
    }
    if let Ok(fmt) = image::guess_format(header) {
        facts["format"] = json!(format!("{fmt:?}"));
        if let Ok((w, h)) = image::image_dimensions(path) {
            facts["width"] = json!(w);
            facts["height"] = json!(h);
        }
        if pixels {
            let img = transfer::decode(File::open(path).map_err(|e| e.to_string())?)?.into_rgba8();
            pixel_facts(&img, &mut facts);
        }
    }
    Ok(facts)
}

pub(super) fn inspect(args: &Value, stop: &AtomicBool) -> Result<Value, String> {
    let paths = args["paths"]
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or("缺少本地路径 paths")?;
    let mut results = Vec::new();
    for p in paths {
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        let path = crate::kit::expand(
            p.as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("文件路径无效")?,
        );
        if !path.is_absolute() {
            return Err("请给出完整路径或以 ~/ 开头的路径".into());
        }
        let mut facts = match details(&path, args["pixels"] == true) {
            Ok(info) => info,
            Err(error) => json!({"requested":path,"error":error}),
        };
        if args["sha256"] == true && facts["directory"] == false {
            match digest(&path, stop) {
                Ok(hash) => facts["sha256"] = json!(hash),
                Err(e) => facts["error"] = json!(e),
            }
        }
        results.push(facts);
    }
    if results.len() == 1 {
        Ok(results.pop().unwrap())
    } else {
        Ok(json!({"files":results}))
    }
}
