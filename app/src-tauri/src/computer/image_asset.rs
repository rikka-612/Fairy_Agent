//! Reusable raster images for a single desktop session. Callers can inspect a
//! thumbnail without losing the original when the window or clipboard changes.
use super::{Observation, SharedEdits, actions, transfer};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Cursor, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Entry {
    id: String,
    origin: &'static str,
    description: String,
    png: Arc<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Images {
    next: u64,
    list: VecDeque<Entry>,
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
            id: id.clone(),
            origin,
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
    pub(super) fn available(&self) -> bool {
        !self.list.is_empty()
    }
    pub(super) fn describe(&self) -> String {
        if self.list.is_empty() {
            return String::new();
        }
        let mut out = String::from("已有图片（按取得顺序，编号不变）");
        for e in &self.list {
            out.push_str(&format!("\n{} [{}] {}", e.id, e.origin, e.description));
        }
        out.push_str("\n有 insert_picture 时直接传 source=图片编号。其他应用用 image_asset(source=编号,copy=true) 配合粘贴，或 save_as 后导入。");
        out
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{
        "name":"image_asset",
        "description":"读取并暂存图片，返回可跨应用复用的 asset 编号和像素尺寸。支持本地图片、已保存 Office 文档内嵌图片、剪贴板、当前窗口截图和已有编号。可同时预览、裁剪、复制或另存 PNG。获取网页原图用 web_image。无需脚本解包或临时文件。",
        "parameters":{"type":"object","properties":{
            "source":{"type":"string","description":"file、clipboard、window、已暂存图片编号如 img1，或 web、chart"},
            "path":{"type":"string","description":"file 的本地文件绝对路径"},
            "part":{"type":"string","description":"文档有多张图时从 inspect_files 的 media_sample 选择 part，如 ppt/media/image1.png"},
            "snapshot_id":{"type":"integer","description":"截取 window 时用最新截图的编号"},
            "region":{"type":"object","description":"仅在需要裁剪时指定，按原图或窗口 0..1000 归一化","properties":{
                "x":{"type":"number"},"y":{"type":"number"},"w":{"type":"number"},"h":{"type":"number"}
            },"required":["x","y","w","h"]},
            "preview":{"type":"boolean","description":"默认返回图片预览，仅传递时传 false"},
            "copy":{"type":"boolean","description":"同时将图片复制到剪贴板并读回"},
            "save_as":{"type":"string","description":"需要落盘时指定新 PNG 文件的完整路径"}
        },"required":["source"]}
    }})
}

fn read_file(path: &Path, part: Option<&str>) -> Result<(DynamicImage, String), String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("需要普通本地文件的完整路径".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Some((prefix, main)) = super::file_info::office_parts(path) else {
        if part.is_some() {
            return Err("只有 Office 文件使用 part".into());
        }
        return Ok((transfer::decode(file)?, name.into_owned()));
    };
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "文档无法读取")?;
    zip.by_name(main).map_err(|_| "文档类型不符")?;
    let valid = |s: &str| {
        s.strip_prefix(prefix)
            .is_some_and(|f| !f.is_empty() && !f.contains(['/', '\\']))
    };
    let key = if let Some(key) = part.filter(|p| valid(p)) {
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
    Ok((transfer::decode(entry)?, format!("{name} {key}")))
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

pub(super) fn preview(img: &DynamicImage) -> Result<String, String> {
    let mut png = Cursor::new(vec![]);
    if img.width().max(img.height()) > 1024 {
        img.thumbnail(1024, 1024)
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
        let o = actions::snapshot(obs, args).map_err(|e| e.tool_output().1)?;
        actions::window_for_read(o.target, o.geometry, true).map_err(|e| e.tool_output().1)?;
        if o.capture.png.is_empty() {
            return Err("请先 observe(include_screenshot=true) 获取窗口截图".into());
        }
        Some(o.capture.png.clone())
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let src = a["source"].as_str().ok_or("缺少图片来源")?;
        let (mut img, label, origin) = match src {
            "file" => {
                let (img, name) = read_file(
                    Path::new(a["path"].as_str().ok_or("请指定本地图片或文档路径")?),
                    a["part"].as_str(),
                )?;
                (img, name, "file")
            }
            "clipboard" => (
                crate::kit::clip::current_image().ok_or("剪贴板没有可读图片")?,
                "剪贴板".into(),
                "clipboard",
            ),
            "window" => (
                transfer::decode(capture.as_deref().ok_or("没有截图")?.as_slice())?,
                "窗口截图（非原图）".into(),
                "window",
            ),
            _ => {
                let png = edits.lock().map_err(|_| "会话已结束")?.images.get(src)?;
                (transfer::decode(png.as_slice())?, src.to_owned(), "asset")
            }
        };
        if let Some(r) = a.get("region") {
            img = crop(&img, r)?
        }
        if u64::from(img.width()) * u64::from(img.height()) > 16_000_000 {
            return Err("图片超过 1600 万像素".into());
        }
        let thumb = if a["preview"] != false {
            Some(preview(&img)?)
        } else {
            None
        };
        let mut data = json!({"width":img.width(),"height":img.height()});
        let mut png = Cursor::new(vec![]);
        img.write_to(&mut png, ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let png = png.into_inner();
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
            let mut file = File::create_new(path).map_err(|e| e.to_string())?;
            if let Err(err) = file.write_all(&png).and_then(|_| file.flush()) {
                drop(file);
                let _ = std::fs::remove_file(path);
                return Err(err.to_string());
            }
            data["path"] = json!(path);
            data["bytes"] = json!(png.len());
            result.push_str(&format!("已写入 {dest}。"));
        }
        if a["copy"] == true {
            let receipt = crate::kit::clip::write_image(&img)
                .and_then(|_| crate::kit::clip::verify_image(&img))
                .map_err(|e| format!("{result}复制未确认。{e}"))?;
            result.push_str(&receipt);
        }
        let hint = transfer::contrast_hint(&img.to_rgba8());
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
