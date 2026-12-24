//! Reusable raster images for a single desktop session. Callers can inspect a
//! thumbnail without losing the original when the window or clipboard changes.
use super::{Observation, SharedEdits, actions, transfer};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::Cursor,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Entry {
    task: usize,
    id: String,
    origin: &'static str,
    label: Option<String>,
    description: String,
    png: Arc<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Images {
    pub(super) task: usize,
    pub(super) sources: Vec<usize>,
    next: u64,
    list: VecDeque<Entry>,
    pub(super) views: super::live_memory::Views,
}

impl Images {
    pub(super) fn store(
        &mut self,
        origin: &'static str,
        description: String,
        png: Vec<u8>,
    ) -> String {
        // Never reuse an evicted ID for another image.
        self.next += 1;
        let id = format!("img{}", self.next);
        self.list.push_back(Entry {
            task: self.task,
            id: id.clone(),
            origin,
            label: None,
            description,
            png: Arc::new(png),
        });
        while self.list.len() > 1
            && (self.list.len() > 16
                || self.list.iter().map(|i| i.png.len()).sum::<usize>() > 96 * 1024 * 1024)
        {
            self.list.pop_front();
        }
        id
    }
    pub(super) fn get(&self, source: &str) -> Result<Arc<Vec<u8>>, String> {
        self.list
            .iter()
            .rev()
            .find(|e| e.id == source || (matches!(source, "web" | "chart") && e.origin == source))
            .map(|e| e.png.clone())
            .ok_or_else(|| format!("会话里没有图片 {source}，请查阅当前素材清单。"))
    }
    pub(super) fn set_label(&mut self, id: &str, label: &str) {
        if let Some(entry) = self.list.iter_mut().find(|e| e.id == id) {
            entry.label = Some(label.to_owned());
        }
    }
    pub(super) fn describe(&self) -> String {
        let mut out = String::new();
        for e in self.list.iter().filter(|e| e.task == self.task || self.sources.contains(&e.task)) {
            if out.is_empty() { out.push_str("已有图片（按取得顺序，编号不变）"); }
            out.push_str(&format!("\n{} [{}] ", e.id, e.origin));
            if let Some(label) = &e.label {
                out.push_str(&format!("{} ", json!(label)));
            }
            out.push_str(&e.description);
        }
        out
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{
        "name":"image_asset",
        "description":"读取并暂存图片，返回可跨应用复用的 asset 编号和像素尺寸。支持本地图片、Office 内嵌图片、剪贴板、窗口截图和已有编号。PPT 取图直接传 path 和 slide，按实际页序找图。可同时预览、裁剪、复制或另存 PNG。未裁剪的 PNG 原样提取并逐字节回读，copy 会核对剪贴板全部 RGBA 像素。",
        "parameters":{"type":"object","properties":{
            "source":{"type":"string","description":"file、clipboard、window、已暂存图片编号如 img1，或 web、chart"},
            "path":{"type":"string","description":"本地文件绝对路径，传入时 source 默认 file"},
            "slide":{"type":"integer","minimum":1,"description":"PowerPoint 页码，从 1 开始。多图时返回可选 part。"},
            "part":{"type":"string","description":"文档有多张图时从 inspect_files 的 media_sample 选择 part，如 ppt/media/image1.png"},
            "snapshot_id":{"type":"integer","description":"截取 window 时用最新截图的编号"},
            "region":{"type":"object","description":"仅在需要裁剪时指定，按原图或窗口 0..1000 归一化","properties":{
                "x":{"type":"number"},"y":{"type":"number"},"w":{"type":"number"},"h":{"type":"number"}
            },"required":["x","y","w","h"]},
            "preview":{"type":"boolean","description":"默认返回图片预览，仅传递时传 false"},
            "copy":{"type":"boolean","description":"同时将图片复制到剪贴板并读回"},
            "save_as":{"type":"string","description":"需要落盘时指定新 PNG 文件的完整路径"}
        }}
    }})
}

// Optional placeholders appear in direct tool calls as well as run_steps.
// Normalize before classifying the effect, cropping or assigning a new asset ID.
pub(super) fn normalize(args: &mut Value) {
    let window = args["source"] == "window";
    let Some(fields) = args.as_object_mut() else { return };
    fields.retain(|key, value| match key.as_str() {
        "source" | "path" | "part" | "save_as" =>
            !value.is_null() && !value.as_str().is_some_and(|s| s.trim().is_empty()),
        "region" => {
            let Some(region) = value.as_object() else { return !value.is_null() };
            if region.is_empty() { return false; }
            let axes = ["x", "y", "w", "h"].map(|k| value[k].as_f64());
            axes != [Some(0.0); 4] && (window || axes != [Some(0.0), Some(0.0), Some(1000.0), Some(1000.0)])
        }
        _ => true,
    });
}

fn read_file(
    path: &Path,
    part: Option<&str>,
    slide: Option<usize>,
) -> Result<(DynamicImage, String, Option<Vec<u8>>), String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("需要普通本地文件的完整路径".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Some((prefix, main)) = super::file_info::office_parts(path) else {
        if part.is_some() || slide.is_some() {
            return Err("只有 Office 文件使用 part 或 slide".into());
        }
        let (img, original) = transfer::decode_source(file)?;
        return Ok((img, name.into_owned(), original));
    };
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "文档无法读取")?;
    zip.by_name(main).map_err(|_| "文档类型不符")?;
    let valid = |s: &str| {
        s.strip_prefix(prefix)
            .is_some_and(|f| !f.is_empty() && !f.contains(['/', '\\']))
    };
    let key = if let Some(n) = slide {
        use super::file_info::pptx_media;
        if prefix != "ppt/media/" {
            return Err("只有 PowerPoint 文稿支持 slide".into());
        }
        let order =
            pptx_media::order(&mut zip).ok_or("无法读取页序，请用 inspect_files 查看媒体清单")?;
        let slide_part = n
            .checked_sub(1)
            .and_then(|i| order.get(i))
            .ok_or("页码超出范围")?;
        let parts = pptx_media::images(&mut zip, slide_part)
            .ok_or("未能确认本页内嵌图片，请检查媒体清单")?;
        match (part, parts.as_slice()) {
            (None, [only]) => only.clone(),
            (_, []) => return Err(format!("第 {n} 页没有直接嵌入的图片")),
            (Some(key), _) if parts.iter().any(|p| p == key) => key.to_owned(),
            _ => return Err(format!("请指定第 {n} 页的 part，可选 {}", parts.join("、"))),
        }
    } else if let Some(key) = part.filter(|p| valid(p)) {
        key.to_owned()
    } else {
        let mut names = zip
            .file_names()
            .filter(|n| valid(n))
            .map(str::to_string)
            .peekable();
        let first = names.next().ok_or("文档没有已嵌入的媒体")?;
        if part.is_some() || names.peek().is_some() {
            return Err(format!(
                "请指定 part。可用媒体有 {}",
                std::iter::once(first)
                    .chain(names)
                    .take(24)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        first
    };
    let entry = zip.by_name(&key).map_err(|_| "文档中未找到该媒体")?;
    let (img, original) = transfer::decode_source(entry)?;
    Ok((img, format!("{name} {key}"), original))
}

fn crop(img: &DynamicImage, region: &Value) -> Result<DynamicImage, String> {
    let axis = |k: &str, d: &str, n: u32| -> Result<(u32, u32), String> {
        let a = region[k].as_f64().ok_or("区域缺少坐标")?;
        let b = a + region[d].as_f64().ok_or("区域缺少尺寸")?;
        if a < 0. || b > 1000. || b <= a {
            return Err("裁剪区域需在 0..1000 之内".into());
        }
        let x = (a * n as f64 / 1000.).floor() as u32;
        Ok((x, (b * n as f64 / 1000.).ceil() as u32 - x))
    };
    let (x, w) = axis("x", "w", img.width())?;
    let (y, h) = axis("y", "h", img.height())?;
    Ok(img.crop_imm(x, y, w, h))
}

fn decode_view(url: &str) -> Result<DynamicImage, String> {
    let (_, data) = url.split_once(',').ok_or("截图格式错误")?;
    let bytes = STANDARD.decode(data).map_err(|e| e.to_string())?;
    transfer::decode(bytes.as_slice())
}

impl Observation {
    pub(super) async fn screenshot(&self) -> Result<DynamicImage, String> {
        let original = self.capture.original.clone();
        let view = self.image_data_url.clone();
        tokio::task::spawn_blocking(move || {
            let Some(image) = original else {
                return decode_view(view.as_deref().ok_or("当前快照不含截图")?);
            };
            #[cfg(windows)]
            {
                // Live's native Windows frames are BGRA. Convert only when reading pixels.
                let mut pixels = image.to_rgba8();
                for p in pixels.chunks_exact_mut(4) {
                    p.swap(0, 2);
                    p[3] = 255;
                }
                Ok(DynamicImage::ImageRgba8(pixels))
            }
            #[cfg(target_os = "macos")]
            Ok((*image).clone())
        }).await.map_err(|e| e.to_string())?
    }
}

pub(super) async fn zoom(obs: &Observation, args: &Value) -> Result<String, String> {
    let frame = obs.screenshot().await?;
    let region = args.clone();
    tokio::task::spawn_blocking(move || zoom_frame(&frame, &region)).await.map_err(|e| e.to_string())?
}

fn zoom_frame(frame: &DynamicImage, args: &Value) -> Result<String, String> {
    let mut region = json!({});
    for (coordinate, size) in [("x", "w"), ("y", "h")] {
        let start = args[coordinate].as_f64().unwrap_or(0.);
        region[coordinate] = json!(start);
        region[size] = json!(args[size].as_f64().unwrap_or(300.).min(1000. - start));
    }
    preview(&crop(frame, &region)?, false)
}

pub(super) fn reference(args: &Value) -> Option<&str> {
    args["reference"].as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn preview(img: &DynamicImage, reference: bool) -> Result<String, String> {
    let edge = if reference { 256 } else { 1024 };
    let mut png = Cursor::new(vec![]);
    if img.width().max(img.height()) > edge {
        img.thumbnail(edge, edge)
            .write_to(&mut png, ImageFormat::Png)
    } else {
        img.write_to(&mut png, ImageFormat::Png)
    }
    .map_err(|e| e.to_string())?;
    Ok(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(png.get_ref())
    ))
}

pub(super) async fn acquire(
    args: &Value,
    obs: Option<&Observation>,
    edits: SharedEdits,
    stop: Arc<AtomicBool>,
) -> Result<(String, Value, Option<String>), String> {
    let a = args.clone();
    let capture = if args["source"] == "window" {
        Some(actions::snapshot(obs, args).map_err(|e| e.tool_output().1)?.screenshot().await?)
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let src = a["source"]
            .as_str()
            .or_else(|| a["path"].is_string().then_some("file"))
            .ok_or("需要指定 source 或本地文件 path")?;
        let mut original = None;
        let (mut img, label, origin) = match src {
            "file" => {
                let (img, name, png) = read_file(
                    Path::new(a["path"].as_str().ok_or("请指定本地图片或文档路径")?),
                    a["part"].as_str(),
                    a.get("slide")
                        .filter(|s| !s.is_null() && **s != 0)
                        .map(|n| {
                            n.as_u64()
                                .and_then(|v| usize::try_from(v).ok())
                                .ok_or("页码需为从 1 开始的整数")
                        })
                        .transpose()?,
                )?;
                original = png;
                (img, name, "file")
            }
            "clipboard" => (
                crate::kit::clip::current_image().ok_or("剪贴板没有可读图片")?,
                "剪贴板".into(),
                "clipboard",
            ),
            "window" => (
                capture.ok_or("没有截图")?,
                "窗口截图（非原图）".into(),
                "window",
            ),
            id if id.starts_with("view") => {
                let url = edits.lock().map_err(|_| "会话已结束")?.images.views.get(id)?;
                (decode_view(&url)?, format!("历史截图 {id}（非当前画面）"), "history")
            }
            _ => {
                let png = edits.lock().map_err(|_| "会话已结束")?.images.get(src)?;
                let (img, bytes) = transfer::decode_source(png.as_slice())?;
                original = bytes;
                (img, src.to_owned(), "asset")
            }
        };
        if let Some(r) = a.get("region") {
            original = None;
            img = crop(&img, r)?
        }
        if u64::from(img.width()) * u64::from(img.height()) > 16_000_000 {
            return Err("图片超过 1600 万像素".into());
        }
        let thumb = if a["preview"] != false {
            Some(preview(&img, reference(&a).is_some())?)
        } else {
            None
        };
        let mut data = json!({"width":img.width(),"height":img.height()});
        let retained = original.is_some();
        let png = if let Some(png) = original {
            png
        } else {
            let mut png = Cursor::new(vec![]);
            img.write_to(&mut png, ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            png.into_inner()
        };
        if png.len() > 32 * 1024 * 1024 {
            return Err("图片超过 32 MB".into());
        }
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        let mut result = String::new();
        if let Some(dest) = a["save_as"].as_str() {
            let path = Path::new(dest);
            if !path.is_absolute()
                || !path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("png"))
            {
                return Err("请指定新 PNG 完整路径".into());
            }
            transfer::save_png(path, &png)?;
            data["file_bytes_match"] = json!(true);
            data["original_png"] = json!(retained);
            data["path"] = json!(path);
            data["bytes"] = json!(png.len());
            let kind = if retained {
                "源 PNG 原始字节"
            } else {
                "转换后 PNG"
            };
            result.push_str(&format!("已写入 {dest}，逐字节回读与{kind}一致。"));
        }
        if a["copy"] == true {
            crate::kit::clip::write_image(&img).map_err(|e| format!("{result}复制失败。{e}"))?;
            data["clipboard_generation"] = json!(crate::kit::clip::generation());
            result.push_str("已写入剪贴板。");
        }
        let hint = transfer::image_facts(&img, &mut data);
        let desc = format!(
            "{}{} {}×{} px。{hint}",
            label.chars().take(100).collect::<String>(),
            if a.get("region").is_some() {
                " 局部"
            } else {
                ""
            },
            img.width(),
            img.height()
        );
        let id = if origin == "asset" && src.starts_with("img") && a.get("region").is_none() {
            src.to_string()
        } else {
            edits
                .lock()
                .map_err(|_| "会话已结束")?
                .images
                .store(origin, desc.clone(), png)
        };
        data["asset"] = json!(id);
        Ok((format!("{result}图片 {id}（数据）{desc}"), data, thumb))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires a saved presentation and the original PNG of its single picture on the requested slide"]
    fn read_real_slide_picture() {
        let file = std::env::var("FAIRY_REAL_PPTX").unwrap();
        let slide = std::env::var("FAIRY_REAL_SLIDE")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let png = std::env::var("FAIRY_REAL_PNG").unwrap();
        let (picture, label, original) = read_file(Path::new(&file), None, Some(slide)).unwrap();
        let original = original.unwrap();
        let reference = transfer::decode(File::open(png).unwrap()).unwrap();
        let zoom = zoom_frame(&picture, &json!({"x":500,"y":500,"w":600,"h":500})).unwrap();
        let bytes = STANDARD.decode(zoom.split_once(',').unwrap().1).unwrap();
        let actual = transfer::decode(bytes.as_slice()).unwrap();
        let expected = crop(&picture, &json!({"x":500,"y":500,"w":500,"h":500})).unwrap();
        assert_eq!(preview(&actual, false).unwrap(), preview(&expected, false).unwrap());
        let mut zip = zip::ZipArchive::new(File::open(&file).unwrap()).unwrap();
        let mut embedded = Vec::new();
        use std::io::Read;
        zip.by_name(
            label
                .split_once("ppt/media/")
                .map(|(_, p)| format!("ppt/media/{p}"))
                .unwrap()
                .as_str(),
        )
        .unwrap()
        .read_to_end(&mut embedded)
        .unwrap();
        assert!(original == embedded);
        let edits = SharedEdits::default();
        let id = edits.lock().unwrap().images.store("file", label.clone(), embedded);
        for size in [0, 1000] {
            let mut args = json!({"source":id,"preview":true,"save_as":"",
                "region":{"x":0,"y":0,"w":size,"h":size}});
            normalize(&mut args);
            let (_, fields, thumb) = tauri::async_runtime::block_on(
                acquire(&args, None, edits.clone(), Arc::new(AtomicBool::new(false))),
            ).unwrap();
            assert_eq!(fields["asset"], id);
            assert_eq!(thumb.unwrap(), preview(&picture, false).unwrap());
        }
        assert!(picture.into_rgba8() == reference.into_rgba8());
        let saved = super::super::file_info::details(Path::new(&file), false).unwrap();
        let parts = &saved["pptx"]["slide_images"][slide.to_string()];
        assert!(label.ends_with(parts[0].as_str().unwrap()));
        assert!(read_file(Path::new(&file), None, Some(0)).is_err());
    }

    #[test]
    fn asset_labels_follow_the_id_across_handoffs_and_renames() {
        let mut images = Images::default();
        images.task = 1;
        let id = images.store("web", "300×400".into(), vec![1]);
        images.set_label(&id, "旧名");
        images.store("web", "600×800".into(), vec![2]);
        images.set_label(&id, "侧面图");
        images.task = 2;
        assert!(images.describe().is_empty());
        images.sources.push(1);
        let list = images.describe();
        assert!(list.contains("img1 [web] \"侧面图\" 300×400\nimg2 [web] 600×800"));
        assert!(!list.contains("旧名"));
    }

    #[test]
    fn named_sources_follow_latest_without_rebinding_previous_ids() {
        let mut a = Images::default();
        let old = a.store("web", "a".into(), vec![1]);
        let new = a.store("web", "b".into(), vec![2]);
        a.store("chart", "c".into(), vec![3]);
        assert_eq!(a.get(&old).unwrap()[0], 1);
        assert_eq!(a.get("web").unwrap(), a.get(&new).unwrap());
        assert_eq!(a.get("chart").unwrap()[0], 3);
        for _ in 0..16 {
            a.store("file", "x".into(), vec![4]);
        }
        assert!(a.get(&old).is_err() && a.get("web").is_err());
    }
}
