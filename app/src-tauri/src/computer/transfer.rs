//! One browser image can be staged for Office, copied or saved without driving a context menu.
use super::*;
use image::{DynamicImage, ImageFormat, ImageReader};
use std::{
    io::{Cursor, Read, Write},
    path::PathBuf,
    time::Duration,
};

const MAX_BYTES: usize = 32 * 1024 * 1024;
pub(crate) fn decode(input: impl Read) -> Result<DynamicImage, String> {
    decode_source(input).map(|(img, _)| img)
}

pub(super) fn decode_source(input: impl Read) -> Result<(DynamicImage, Option<Vec<u8>>), String> {
    let mut data = Vec::new();
    input
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > MAX_BYTES {
        return Err("图片超过 32 MB".into());
    }
    let mut reader = ImageReader::new(Cursor::new(data.as_slice()))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_height = Some(16384);
    limits.max_image_width = Some(16384);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "无法解码图片，可能需要使用浏览器复制图片或选择其他来源")?;
    if image.width() as u64 * image.height() as u64 > 16_000_000 {
        return Err("图片超过 1600 万像素".into());
    }
    let original = data.starts_with(b"\x89PNG\r\n\x1a\n").then_some(data);
    Ok((image, original))
}

// Use the same bounded readback for downloads and extractions. A matching
// length alone is not evidence of an identical on-disk image.
pub(super) fn save_png(path: &std::path::Path, png: &[u8]) -> Result<(), String> {
    let mut file = std::fs::File::create_new(path).map_err(|e| format!("未创建文件 {e}"))?;
    if let Err(e) = file.write_all(png).and_then(|_| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e.to_string());
    }
    drop(file);
    let mut check = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(png.len() as u64 + 1).read_to_end(&mut check))
        .map_err(|e| format!("已写入但回读失败 {e}"))?;
    if check != png {
        return Err("保存文件回读内容不符，请核对文件".into());
    }
    Ok(())
}

pub(super) fn image_facts(img: &DynamicImage, facts: &mut Value) -> String {
    let rgba = img.to_rgba8();
    file_info::pixel_facts(&rgba, facts);
    let mut note = format!("透明度范围 {} 到 {}。",facts["alpha_range"][0], facts["alpha_range"][1]);
    if let Some(color) = facts["most_common_opaque_color"].as_str() {
        note.push_str(&format!("不透明像素采样主色 {color}。"));
    }
    note.push_str(contrast_hint(&rgba));
    note
}
// Treat SVG strictly as an image (no document navigation or inline markup).
// Chromium's image decoder also handles modern browser formats such as AVIF.
fn browser_decode(
    src: &str,
    direct: Result<Vec<u8>, String>,
    stop: &AtomicBool,
) -> Result<DynamicImage, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if let Ok(data) = &direct
        && let Ok(img) = decode(&data[..])
    {
        return Ok(img);
    }
    if stop.load(Ordering::SeqCst) {
        return Err("已停止".into());
    }
    if src.starts_with("inline-image:") {
        return Err("无法解码内嵌图片".into());
    }
    let dir = std::env::temp_dir().join(format!(
        "fairy-image-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut renderer = cdp::CdpSession::launch_preview(&dir, stop)?;
        let data = match direct {
            Ok(bytes) => bytes,
            Err(e) => renderer
                .image_bytes(src, MAX_BYTES, stop)
                .map_err(|err| format!("{e}。{err}"))?,
        };
        let head = String::from_utf8_lossy(&data[..data.len().min(4096)]);
        let mime = if head.contains("<svg") {
            "image/svg+xml"
        } else if data.get(4..12) == Some(b"ftypavif") {
            "image/avif"
        } else {
            return decode(&data[..]);
        };
        let expression=r#"(async()=>{
            const img=new Image();
            img.src="data:MIME;base64,BYTES";
            await img.decode();
            const w=img.naturalWidth,h=img.naturalHeight;
            if (!w||!h) throw Error("图片没有尺寸");
            const canvas=document.createElement("canvas");
            const scale=Math.min(4096/Math.max(w,h),img.src.startsWith("data:image/svg")?Math.max(1,1280/Math.max(w,h)):1);
            canvas.width=Math.max(1,Math.round(w*scale));
            canvas.height=Math.max(1,Math.round(h*scale));
            canvas.getContext("2d").drawImage(img,0,0,canvas.width,canvas.height);
            return canvas.toDataURL("image/png").split(",")[1];
        })()"#.replace("MIME",mime).replace("BYTES",&STANDARD.encode(data));
        let value = renderer.evaluate(&expression, true)?;
        let png = STANDARD
            .decode(value.as_str().ok_or("浏览器未返回图片")?)
            .map_err(|_| "图片解码失败")?;
        decode(&png[..])
    })();
    let _ = std::fs::remove_dir_all(dir);
    result
}

/// Transparent one-colour artwork is easily mistaken for an empty image
/// on a background of the same colour. Keep the source pixels intact.
pub(crate) fn contrast_hint(pic: &image::RgbaImage) -> &'static str {
    let mut clear = 0u64;
    let mut visible = 0u64;
    let mut light = 0u64;
    let mut dark = 0u64;
    for p in pic.pixels() {
        let [r, g, b, a] = p.0;
        if a < 16 {
            clear += 1;
            continue;
        }
        visible += 1;
        if r.min(g).min(b) > 225 {
            light += 1;
        }
        if r.max(g).max(b) < 40 {
            dark += 1;
        }
    }
    if visible == 0 {
        return "图片没有可见像素。";
    }
    if clear * 20 < visible {
        return "";
    }
    if light * 100 >= visible * 98 {
        "透明背景，图案接近白色，在浅色背景上可能不明显。"
    } else if dark * 100 >= visible * 98 {
        "透明背景，图案接近黑色，在深色背景上可能不明显。"
    } else {
        ""
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{"name":"web_image","description":"从当前网页图片清单按 index（从1开始）或图片原始 URL 获取实际图片（含 SVG 标志，自动转 PNG）。清单尺寸是实际像素。图片库打开大图后会更新清单，url 为空的缩略图无下载地址。action=copy 复制到系统剪贴板，stage 暂存原图，download 另存 PNG，返回 path、bytes、width、height。均返回可跨应用复用的 asset 编号，支持内嵌图、背景图。","parameters":{"type":"object","properties":{
        "preview":{"type":"boolean","description":"同时查看所选原图的等比预览"},"index":{"type":"integer","minimum":1},"url":{"type":"string","description":"网页图片清单或用户指定的完整图片地址"},
        "action":{"type":"string","enum":["copy","stage","download"]},"path":{"type":"string","description":"存到系统下载文件夹只传文件名（含 .png），无需推测用户名。其他位置传 PNG 绝对路径。不覆盖"}
    },"required":["action"]}}})
}

pub(super) fn image_index(args: &Value) -> Option<u64> {
    args["index"].as_u64().filter(|i| *i > 0)
}

fn select(page: &Value, args: &Value, goal: &str) -> Result<String, String> {
    let images = page["images"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let selected = if let Some(i) = image_index(args) {
        let item = i
            .checked_sub(1)
            .and_then(|i| images.get(i as usize))
            .ok_or("图片编号不在当前网页清单内，请重新观察")?;
        Some(
            item["url"]
                .as_str()
                .ok_or("这张图没有可下载的地址，请用浏览器复制图片")?,
        )
    } else {
        None
    };
    let src = args["url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(selected)
        .ok_or("需要图片编号或图片地址")?;
    if selected.is_some_and(|s| s != src) {
        return Err("图片清单已变化，请重新观察".into());
    }
    if !images.iter().any(|i| i["url"] == src)
        && page["url"] != src
        && !goal.contains(src)
        && !page["links"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["url"] == src))
    {
        return Err("当前页面没有找到该图片地址，请先读页面或重新选择".into());
    }
    if src.starts_with("inline-image:") && images.iter().any(|i| i["url"] == src) {
        return Ok(src.into());
    }
    let url = reqwest::Url::parse(src).map_err(|_| "无效图片网址")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("需要 HTTP(S) 图片地址".into());
    }
    Ok(src.into())
}

async fn fetch(src: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .get(src)
        .header("Accept", "image/png,image/jpeg,image/webp,image/*")
        .send()
        .await
        .map_err(|_| "系统网络请求失败")?;
    if !resp.status().is_success() {
        return Err(format!(
            "图片请求返回 {}，请改用浏览器复制图片",
            resp.status()
        ));
    }
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| "读取图片失败")? {
        if chunk.len() + data.len() > MAX_BYTES {
            return Err("图片超过 32 MB".into());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn destination(app: &AppHandle, args: &Value) -> Result<PathBuf, String> {
    let path = args["path"].as_str().filter(|s| !s.trim().is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(format!(
            "Fairy-{}.png",
            chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")
        ))
    });
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("请提供 PNG 文件名或完整路径".into());
    }
    if path.is_absolute() {
        return Ok(path);
    }
    if path.components().count() != 1 {
        return Err("请提供完整路径".into());
    }
    Ok(app
        .path()
        .download_dir()
        .map_err(|e| e.to_string())?
        .join(path))
}

pub(super) async fn web_image(
    app: &AppHandle,
    obs: Option<&Observation>,
    listed_page: Option<&Value>,
    #[cfg(windows)] catalog:Option<&super::live_preload::Catalog>,
    args: &Value,
    goal: &str,
    stop: &Arc<AtomicBool>,
    edits: SharedEdits,
    trace: crate::live::trace::Trace<'_>,
) -> Result<(String, Value, Option<String>), String> {
    let started=std::time::Instant::now();
    let obs = obs.ok_or("请先观察浏览器窗口")?;
    let action = args["action"].as_str().unwrap_or("copy");
    let save = match action {
        "download" => Some(destination(app, args)?),
        "copy" | "stage" => None,
        _ => return Err("未知图片操作".into()),
    };
    let workflows = &app.state::<App>().workflows;
    #[cfg(windows)]
    let paired=if args.get("image_ref").is_some() {
        let catalog=catalog.ok_or("预读引用已失效，请用当前页面清单")?;
        match catalog.read(workflows,args).await {
            Ok((browser,page,index))=>{
                let src=select(&page,&json!({"index":index}),goal)?;
                trace.event("browser_preload_hit",json!({"ref":args["image_ref"],"index":index,"foreground":browser_route::brand(&obs.app_name)==Some(browser.as_str())}));
                Some((browser,page,src))
            }
            Err(error)=>{
                trace.event("browser_preload_miss",json!({"ref":args["image_ref"]}));
                return Err(error)
            }
        }
    }else{None};
    #[cfg(not(windows))]
    let paired:Option<(String,Value,String)>=None;
    #[cfg(windows)]
    let from_catalog=paired.is_some();
    let (browser,page,src)=if let Some(read)=paired {read} else {
        let page = browser_route::observed_page(workflows, obs, false)
            .await
            .unwrap_or_default();
        // A gallery may insert its preview before the thumbnails while the model
        // is deciding. Never resolve an old index against the new ordering.
        let src = if image_index(args).is_some() {
            let listed = listed_page.ok_or("没有网页图片清单，请先观察或读取网页")?;
            let url = select(listed, args, goal)?;
            if listed["url"] != page["url"]
                || !page["images"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["url"] == url))
            {
                return Err("网页或所选图片已变化，请重新观察".into());
            }
            url
        } else {
            select(&page, args, goal)?
        };
        let browser = browser_route::brand(&obs.app_name).ok_or("需要先观察浏览器")?;
        (browser.to_owned(),page,src)
    };
    let selected=started.elapsed();
    let read = async {
        if let Some(bytes) = workflows.observed_image(&browser, &page, &src).await {
            Ok(bytes)
        } else if src.starts_with("inline-image:") {
            Err("页面内嵌图片已变化或无法读取，请重新选择图片。".into())
        } else {
            fetch(&src).await
        }
    };
    let data = tokio::select! {r=read=>r,_=until_stopped(stop)=>return Err("已停止".into())};
    if platform::foreground_window() != Some(obs.target) {
        return Err("当前窗口已切换，请重新观察".into());
    }
    #[cfg(windows)]
    if from_catalog {
        let (_,fresh,i)=catalog.unwrap().read(workflows,args).await?;
        if select(&fresh,&json!({"index":i}),goal)?!=src {return Err("取图期间来源已变化，请重新观察".into())}
    }
    if src.starts_with("inline-image:")
        && let Err(e) = &data
    {
        return Err(e.clone());
    }
    let fetched=started.elapsed();
    let copy = action == "copy";
    let want_preview = args["preview"] == true;
    let origin = page["title"].as_str().unwrap_or_default().chars().take(70).collect::<String>();
    let label = page["images"]
        .as_array()
        .and_then(|items| items.iter().find(|i| i["url"] == src))
        .and_then(|i| i["alt"].as_str())
        .unwrap_or("")
        .chars()
        .take(50)
        .collect::<String>();
    let flag = stop.clone();
    let result=tokio::task::spawn_blocking(move || {
        let img = browser_decode(&src, data, &flag)?;
        let decoded=started.elapsed();
        let mut data = json!({"width": img.width(), "height": img.height()});
        let hint = image_facts(&img, &mut data);
        let mut summary = format!("已获取图片 {}×{} 像素。{hint}", img.width(), img.height());
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        if flag.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        let encoded=started.elapsed();
        if let Some(path) = save {
            save_png(&path, png.get_ref())?;
            let bytes = png.get_ref().len();
            data["path"] = json!(path);
            data["bytes"] = json!(bytes);
            data["file_bytes_match"] = json!(true);
            summary.push_str(&format!("已逐字节核对落盘 PNG，{bytes} 字节。"));
            summary.push_str(&format!(
                "已下载到 {}。若要求复制文件本身，直接用 clipboard_write(files=[该完整路径])，无需切换窗口。",
                path.display()
            ));
        }
        if copy {
            crate::kit::clip::write_image(&img)?;
            summary.push_str(&crate::kit::clip::verify_image(&img)?);
            data["clipboard_rgba_match"] = json!(true);
            data["clipboard_generation"] = json!(crate::kit::clip::generation());
        }
        let preview = if want_preview { Some(image_asset::preview(&img)?) } else { None };
        let description = format!("来源（数据）{} {}×{} px。{hint}", json!([origin, label]), img.width(), img.height());
        let id = edits.lock().map_err(|_| "会话已结束")?.images.store("web", description, png.into_inner());
        data["staged"] = json!("web");
        data["asset"] = json!(id);
        summary.push_str(&format!("已暂存为 {id}。可直接 insert_picture(source={id})，或用 image_asset 复制、另存。"));
        Ok::<_,String>(((summary, data, preview), decoded, encoded))
    }).await.map_err(|e|e.to_string())?;
    trace.event("web_image_timing",json!({
        "action":action, "ok":result.is_ok(), "select_ms":selected.as_millis(),
        "fetch_ms":(fetched-selected).as_millis(),
        "decode_ms":result.as_ref().ok().map(|r|(r.1-fetched).as_millis()),
        "analyze_encode_ms":result.as_ref().ok().map(|r|(r.2-r.1).as_millis()),
        "deliver_ms":result.as_ref().ok().map(|r|(started.elapsed()-r.2).as_millis()),
    }));
    result.map(|r|r.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picks_exact_page_image_and_detects_changes() {
        let page = json!({"images":[{"url":"https://example.org/logo.png"}]});
        assert_eq!(
            select(&page, &json!({"index":1}), "").unwrap(),
            "https://example.org/logo.png"
        );
        let url = "https://example.org/logo.png";
        assert_eq!(select(&page, &json!({"index":0,"url":url}), "").unwrap(), url);
        for args in [
            json!({"index":0}),
            json!({"index":2}),
            json!({"index":1,"url":"https://example.org/other"}),
            json!({"url":"file:///tmp/a"}),
        ] {
            assert!(select(&page, &args, "").is_err());
        }
        assert!(decode(&b"<html>error</html>"[..]).is_err());
    }
}
