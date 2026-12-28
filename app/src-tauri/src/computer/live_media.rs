//! Session-local image handoff and raster processing. No
//! absolute filenames from the planner, or changes to source image files.
use super::*;
use image::{DynamicImage, ImageFormat, ImageReader, RgbaImage, imageops::FilterType};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::{Cursor, Write},
};

const MAX_PIXELS: u64 = 16_000_000;
fn decode(data: &[u8]) -> Res<RgbaImage> {
    require(data.len() <= 32 * 1024 * 1024, "图片超过 32 MB")?;
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| "无法判断图片格式")?;
    require(
        matches!(
            reader.format(),
            Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
        ),
        "仅支持 PNG、JPEG 和 WebP",
    )?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    reader.limits(limits);
    let img = reader.decode().map_err(|_| "图片损坏或尺寸过大")?;
    require(
        u64::from(img.width()) * u64::from(img.height()) <= MAX_PIXELS,
        "图片超过 1600 万像素",
    )?;
    Ok(img.into_rgba8())
}
fn png(pic: RgbaImage) -> Res<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(pic)
        .write_to(&mut buf, ImageFormat::Png)
        .map_err(|_| "PNG 编码失败")?;
    Ok(buf.into_inner())
}
fn read(p: &Path) -> Res<Vec<u8>> {
    use std::io::Read;
    require(local(p, false), "不是常规本地文件")?;
    let mut data = Vec::new();
    fs::File::open(p)
        .and_then(|f| f.take(32 * 1024 * 1024 + 1).read_to_end(&mut data))
        .map_err(|_| "无法读取图片")?;
    require(data.len() <= 32 * 1024 * 1024, "图片过大")?;
    Ok(data)
}
// Remove only connected background. An enclosed white detail stays intact.
fn cutout(pic: &mut RgbaImage, tolerance: u8, stop: &AtomicBool) -> Res<[u8; 4]> {
    let (w, h) = pic.dimensions();
    let corners =
        [(0, 0), (0, h - 1), (w - 1, 0), (w - 1, h - 1)].map(|(x, y)| *pic.get_pixel(x, y));
    let near =
        |a: image::Rgba<u8>, b: image::Rgba<u8>| (0..3).all(|i| a[i].abs_diff(b[i]) <= tolerance);
    let bg = corners
        .iter()
        .find(|&&p| p[3] > 0 && corners.iter().filter(|&&q| q[3] > 0 && near(p, q)).count() >= 3)
        .ok_or("背景不是稳定纯色")?;
    let mut queue = VecDeque::new();
    for x in 0..w {
        queue.push_back((x, 0));
        queue.push_back((x, h - 1));
    }
    for y in 0..h {
        queue.push_back((0, y));
        queue.push_back((w - 1, y));
    }
    let mut count = 0;
    while let Some((x, y)) = queue.pop_front() {
        if stop.load(Ordering::Relaxed) {
            return Err("已停止".into());
        }
        let p = pic.get_pixel_mut(x, y);
        if p[3] == 0 || !near(*p, *bg) {
            continue;
        }
        p[3] = 0;
        count += 1;
        if x > 0 {
            queue.push_back((x - 1, y));
        }
        if y > 0 {
            queue.push_back((x, y - 1));
        }
        if x + 1 < w {
            queue.push_back((x + 1, y));
        }
        if y + 1 < h {
            queue.push_back((x, y + 1));
        }
    }
    require(
        count > 0 && pic.pixels().any(|p| p[3] > 0),
        "未识别出可保留的主体",
    )?;
    Ok(bg.0)
}
fn resize(pic: RgbaImage, width: u32) -> Res<RgbaImage> {
    let height = (u64::from(pic.height()) * u64::from(width) + u64::from(pic.width() / 2))
        / u64::from(pic.width());
    require(
        (1..=16384).contains(&height) && height * u64::from(width) <= MAX_PIXELS,
        "目标尺寸超限",
    )?;
    Ok(image::imageops::resize(
        &pic,
        width,
        height as u32,
        FilterType::Lanczos3,
    ))
}
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Res<Self> {
        let dir = std::env::temp_dir().join(format!(
            "Fairy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "时钟异常")?
                .as_nanos()
        ));
        fs::create_dir(&dir).map_err(|_| "临时目录不可用")?;
        Ok(Self(dir.join("chart.png")))
    }
    fn name(&self) -> Res<&str> {
        self.0.to_str().ok_or("图片路径无效".into())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}
fn source_name(name: &str) -> Res<()> {
    require(
        folder::simple(name)
            && name.rsplit_once('.').is_some_and(|(_, ext)| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp"
                )
            }),
        "仅能使用当前文档同目录的 PNG、JPEG 或 WebP 文件名",
    )
}
fn prepare(data: &[u8], args: &Value, stop: &AtomicBool) -> Res<(RgbaImage, String)> {
    let mut pic = decode(data)?;
    if let Some(t) = args.get("remove_background").filter(|v| **v != 0 && !v.is_null()) {
        let t = t
            .as_u64()
            .filter(|v| *v <= 100)
            .ok_or("纯色背景容差需为 0 到 100")?;
        let color = cutout(&mut pic, t as u8, stop)?;
        return Ok((pic, format!("已去除连通的纯色背景 RGBA {color:?}，")));
    }
    Ok((pic, String::new()))
}
impl LiveDoc {
    fn media_root(&self) -> Res<PathBuf> {
        let path = PathBuf::from(self.state["full"].as_str().ok_or("需要已保存的文档")?);
        if self.kind == Kind::Folder {
            require(
                folder::location(self.target.id)? == path && local(&path, true),
                "文件夹已切换",
            )?;
            return Ok(path);
        }
        let current = match self.kind {
            Kind::Illustrator | Kind::Photoshop => {
                adobe::active_path(self.target, self.kind == Kind::Illustrator)?
            }
            _ => PathBuf::from(document(self.target, self.kind)?.text("FullName")?),
        };
        require(path == current, "当前文档已切换")?;
        require(local(&path, false), "素材需与已保存的本地文档同目录")?;
        path.parent().map(Path::to_owned).ok_or("目录不可用".into())
    }
    pub(super) fn chart(&self, book: &Dispatch, args: &Value) -> Res<String> {
        let index = args["chart"]
            .as_i64()
            .filter(|v| (1..=128).contains(v))
            .ok_or("图表序号无效")? as i32;
        let charts = book.obj("ActiveSheet")?.result("ChartObjects", vec![])?;
        require(index <= charts.int("Count")?, "找不到该图表")?;
        let chart = charts.result("Item", vec![index.into()])?.obj("Chart")?;
        let tmp = Scratch::new()?;
        chart.call("Export", vec![tmp.name()?.into(), "PNG".into()])?;
        let data = read(&tmp.0)?;
        let (w, h) = decode(&data)?.dimensions();
        let id = self.edits.lock().map_err(|_| "会话已结束")?.images.store(
            "chart",
            format!("Excel 图表 {index} {w}×{h} px"),
            data,
        );
        Ok(format!(
            "已读取第 {index} 张 Excel 图表，{w}×{h} 像素。会话图片 {id}。可用 insert_picture(source={id}) 或 get_image_from_computer 预览、导入其他应用。"
        ))
    }
    pub(super) fn picture(
        &self,
        doc: &Dispatch,
        args: &Value,
        stop: &AtomicBool,
        replace: bool,
        facts: &mut Value,
    ) -> Res<String> {
        let source = args["source"].as_str().ok_or("缺少图片来源")?;
        let data = if matches!(source, "web" | "chart")
            || source
                .strip_prefix("img")
                .is_some_and(|s| s.parse::<u64>().is_ok())
        {
            self.edits
                .lock()
                .map_err(|_| "会话已结束")?
                .images
                .get(source)?
        } else if source == "clipboard" {
            let img = crate::kit::clip::current_image().ok_or("剪贴板里没有可读图片")?;
            Arc::new(png(img.into_rgba8())?)
        } else {
            source_name(source)?;
            Arc::new(read(&self.media_root()?.join(source))?)
        };
        let (mut pic, mut mask) = prepare(&data, args, stop)?;
        mask.insert_str(0, &format!("源图 {}×{} 像素。", pic.width(), pic.height()));
        let backdrop = args["backdrop"].as_str().filter(|s| !s.trim().is_empty());
        if let Some(color) = backdrop {
            let [r, g, b, _] = typography::rgb(color)?.to_le_bytes();
            let (w, h) = pic.dimensions();
            let pad = (w.min(h) / 6).max(1);
            require(
                u64::from(w + pad * 2) * u64::from(h + pad * 2) <= MAX_PIXELS,
                "带衬底的图片尺寸过大",
            )?;
            let mut surface =
                RgbaImage::from_pixel(w + pad * 2, h + pad * 2, image::Rgba([r, g, b, 255]));
            image::imageops::overlay(&mut surface, &pic, pad.into(), pad.into());
            pic = surface;
            mask.push_str(&format!(
                "保留 {w}×{h} 原图像素和长宽比，仅在四边各加 {pad} 像素 {color} 衬底，嵌入图为 {}×{} 像素。",
                pic.width(), pic.height()
            ));
        } else {
            mask.push_str(crate::computer::transfer::contrast_hint(&pic));
        }
        let ratio = f64::from(pic.height()) / f64::from(pic.width());
        let tmp = Scratch::new()?;
        facts["source"] = json!(source);
        facts["pixels"] = json!([pic.width(),pic.height()]);
        // Preserve the original PNG bytes if no pixel edit was requested.
        if data.starts_with(b"\x89PNG\r\n\x1a\n")
            && args["remove_background"].as_u64().unwrap_or(0) == 0 && backdrop.is_none() {
            fs::write(&tmp.0, data.as_slice())
        } else {
            fs::write(&tmp.0, png(pic)?)
        }.map_err(|_| "无法生成嵌入图")?;
        require(
            !stop.load(Ordering::SeqCst)
                && active(self.target)? == self.kind
                && office_state(doc, self.kind)? == self.state,
            "窗口或文档已变化",
        )?;
        let pos = args["index"]
            .as_i64()
            .filter(|v| (1..=100000).contains(v))
            .ok_or("需要段号或页号")? as i32;
        let file = tmp.name()?;
        if replace {
            let id = args["picture_id"]
                .as_i64()
                .filter(|v| *v > 0)
                .ok_or("需要原图片 ID")?;
            require(doc.int("ReadOnly")? == 0, "文稿只读")?;
            let shapes = doc
                .obj("Slides")?
                .result("Item", vec![pos.into()])?
                .obj("Shapes")?;
            let count = shapes.int("Count")?;
            require(count <= 80, "对象过多")?;
            for i in 1..=count {
                let old = shapes.result("Item", vec![i.into()])?;
                if i64::from(old.int("Id")?) != id {
                    continue;
                }
                require(
                    old.int("Type")? == 13
                        && old.numeric("Rotation")? == 0.
                        && old.int("Visible")? != 0,
                    "仅支持未旋转的可见普通图片",
                )?;
                let z = old.int("ZOrderPosition")?;
                let width = old.numeric("Width")?;
                let height = old.numeric("Height")?;
                let w = width.min(height / ratio);
                let h = w * ratio;
                let x = old.numeric("Left")? + (width - w) / 2.;
                let y = old.numeric("Top")? + (height - h) / 2.;
                let new = shapes.result(
                    "AddPicture",
                    vec![
                        file.into(),
                        0i32.into(),
                        (-1i32).into(),
                        x.into(),
                        y.into(),
                        w.into(),
                        h.into(),
                    ],
                )?;
                let stage = || -> Res<i32> {
                    for _ in z..count {
                        new.call("ZOrder", vec![3i32.into()])?;
                    }
                    require(
                        shapes.int("Count")? == count + 1
                            && new.int("ZOrderPosition")? == z + 1
                            && old.int("ZOrderPosition")? == z
                            && [("Left", x), ("Top", y), ("Width", w), ("Height", h)]
                                .iter()
                                .all(|&(k, v)| new.numeric(k).is_ok_and(|r| (r - v).abs() < 0.1)),
                        "替换图位置或层级不符",
                    )?;
                    require(
                        !stop.load(Ordering::SeqCst) && active(self.target)? == self.kind,
                        "已切换窗口或停止",
                    )?;
                    new.int("Id")
                };
                let picture_id = match stage() {
                    Ok(id) => id,
                    Err(e) => {
                        new.call("Delete", vec![])?;
                        return Err(e);
                    }
                };
                old.call("Delete", vec![])?;
                require(
                    shapes.int("Count")? == count && new.int("ZOrderPosition")? == z,
                    "替换后未确认，请先检查",
                )?;
                facts["picture_id"] = json!(picture_id);
                facts["slide"] = json!(pos);
                facts["position_pt"] = json!([x,y]);
                facts["size_pt"] = json!([w,h]);
                return Ok(format!(
                    "第 {pos} 页已换为 {source}，新 picture_id={picture_id}，旧 ID {id} 已失效。{mask}位置 {x:.2},{y:.2}，等比尺寸 {w:.2}×{h:.2} 磅，层级 {z} 不变"
                ));
            }
            return Err(format!("第 {pos} 页没有 picture_id={id} 的对象。图片替换后 ID 会变化，当前 ID 见替换回执或对象预览。"));
        }
        let width = args["width"]
            .as_f64()
            .filter(|v| (1.0..=2000.).contains(v))
            .ok_or("缺少宽度（磅）")?;
        let height = width * ratio;
        require((1.0..=2000.).contains(&height), "图片高度超限")?;
        if self.kind == Kind::Sheet {
            let column = args["column"]
                .as_i64()
                .filter(|c| (1..=16384).contains(c))
                .ok_or("需要 Excel 锚点列号")? as i32;
            let sheet = doc.obj("ActiveSheet")?;
            require(
                !doc.flag("ReadOnly")? && !sheet.flag("ProtectDrawingObjects")?,
                "工作表不允许插入图片",
            )?;
            let cell = sheet
                .obj("Cells")?
                .result("Item", vec![pos.into(), column.into()])?;
            let (x, y) = (cell.numeric("Left")?, cell.numeric("Top")?);
            let shapes = sheet.obj("Shapes")?;
            let count = shapes.int("Count")?;
            let shape = shapes.result(
                "AddPicture",
                vec![
                    file.into(),
                    0i32.into(),
                    (-1i32).into(),
                    x.into(),
                    y.into(),
                    width.into(),
                    height.into(),
                ],
            )?;
            require(
                shapes.int("Count")? == count + 1
                    && [
                        ("Left", x),
                        ("Top", y),
                        ("Width", width),
                        ("Height", height),
                    ]
                    .iter()
                    .all(|&(k, v)| shape.numeric(k).is_ok_and(|r| (r - v).abs() < 1.)),
                "Excel 图片位置或尺寸未确认，勿重复",
            )?;
            let anchor = shape.obj("TopLeftCell").and_then(|c|c.text("Address")).ok();
            let actual_w = shape.numeric("Width").unwrap_or(width);
            let actual_h = shape.numeric("Height").unwrap_or(height);
            facts["anchor"] = json!(anchor);
            facts["size_pt"] = json!([actual_w,actual_h]);
            facts["sheet"] = self.state["sheet"].clone();
            let cell = anchor.map(|s|format!("（左上角 {s}）")).unwrap_or_default();
            Ok(format!(
                "已核对 Excel 第 {pos} 行第 {column} 列{cell}嵌入 {source}，显示尺寸 {actual_w:.2}×{actual_h:.2} 磅。{mask}"
            ))
        } else if self.kind == Kind::Word {
            require(
                !doc.flag("ReadOnly")? && doc.int("ProtectionType")? == -1,
                "文档只读",
            )?;
            let r = doc
                .obj("Paragraphs")?
                .result("Item", vec![pos.into()])?
                .obj("Range")?;
            require(r.obj("Tables")?.int("Count")? == 0, "不支持表格内段落")?;
            let images = doc.obj("InlineShapes")?;
            let count = images.int("Count")?;
            let end = r.int("End")? - 1;
            r.call("SetRange", vec![end.into(), end.into()])?;
            r.set("Text", "\r".into())?;
            r.call("SetRange", vec![(end + 1).into(), (end + 1).into()])?;
            let shape = images.result(
                "AddPicture",
                vec![file.into(), false.into(), true.into(), r.as_arg()],
            )?;
            shape.set("LockAspectRatio", (-1i32).into())?;
            shape.set("Width", width.into())?;
            require(
                images.int("Count")? == count + 1 && (shape.numeric("Width")? - width).abs() < 1.,
                "图片插入未确认，勿重复",
            )?;
            Ok(format!(
                "已在 Word 第 {pos} 段后嵌入 {source}，{mask}宽 {width} 磅"
            ))
        } else {
            require(doc.int("ReadOnly")? == 0, "文稿只读")?;
            let shapes = doc
                .obj("Slides")?
                .result("Item", vec![pos.into()])?
                .obj("Shapes")?;
            let setup = doc.obj("PageSetup")?;
            let page_w = setup.numeric("SlideWidth")?;
            let page_h = setup.numeric("SlideHeight")?;
            let coord = |k: &str, space: f64| {
                if args.get(k).is_none() {
                    return Ok(space / 2.);
                }
                args[k]
                    .as_f64()
                    .filter(|v| *v >= 0.)
                    .ok_or("需要非负 left 和 top")
            };
            let (x, y) = (
                coord("left", page_w - width)?,
                coord("top", page_h - height)?,
            );
            require(
                x >= 0. && y >= 0. && x + width <= page_w && y + height <= page_h,
                "图片超出页面",
            )?;
            let count = shapes.int("Count")?;
            let shape = shapes.result(
                "AddPicture",
                vec![
                    file.into(),
                    0i32.into(),
                    (-1i32).into(),
                    x.into(),
                    y.into(),
                    width.into(),
                    height.into(),
                ],
            )?;
            require(
                shapes.int("Count")? == count + 1
                    && [
                        ("Left", x),
                        ("Top", y),
                        ("Width", width),
                        ("Height", height),
                    ]
                    .iter()
                    .all(|&(k, v)| shape.numeric(k).is_ok_and(|r| (r - v).abs() < 0.1)),
                "图片插入未确认，勿重复",
            )?;
            let mut history = String::new();
            if count == 0
                && let Some((key, id, n)) = self
                    .edits
                    .lock()
                    .ok()
                    .and_then(|log| log.blank_slide.clone())
                && key == self.identity()
                && self.state["slides"][(pos - 1) as usize] == id
                && doc
                    .obj("Slides")?
                    .result("Item", vec![pos.into()])?
                    .int("SlideID")?
                    == id
            {
                history = format!("本会话在原有 {n} 页的文稿新建的空白页已核对为第 {pos} 页。");
            }
            let picture_id = shape.int("Id")?;
            facts["picture_id"] = json!(picture_id);
            facts["slide"] = json!(pos);
            facts["size_pt"] = json!([width,height]);
            facts["position_pt"] = json!([x,y]);
            let dx = x + (width - page_w) / 2.;
            let dy = y + (height - page_h) / 2.;
            Ok(format!(
                "{history}已在 PowerPoint 第 {pos} 页嵌入 {source} 图片，picture_id={picture_id}（内嵌，无外部链接）。{mask}已读回核对位置 {x:.2},{y:.2} 磅，等比尺寸 {width:.2}×{height:.2} 磅，页面 {page_w}×{page_h} 磅，图片相对页面中心偏移 ({dx:.2},{dy:.2}) 磅。"
            ))
        }
    }
    pub(super) fn batch(&self, args: &Value, stop: &AtomicBool) -> Res<String> {
        let root = self.media_root()?;
        let names = args["files"]
            .as_array()
            .filter(|a| (1..=64).contains(&a.len()))
            .ok_or("每批 1 到 64 个文件")?;
        let suffix = args["suffix"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 64)
            .ok_or("缺少输出后缀")?;
        let mut seen = HashSet::new();
        let mut plan = Vec::new();
        for n in names {
            let n = n.as_str().ok_or("需要文件名")?;
            source_name(n)?;
            let name = format!("{}{suffix}.png", n.rsplit_once('.').unwrap().0);
            require(
                folder::simple(&name)
                    && seen.insert(name.to_lowercase())
                    && !root.join(&name).try_exists().unwrap_or(true),
                "输出名无效、重复或已存在，整批未开始",
            )?;
            require(
                local(&root.join(n), false),
                "输入缺失或非本地文件，整批未开始",
            )?;
            plan.push((root.join(n), name));
        }
        let mut done = vec![];
        let mut specs = std::collections::BTreeMap::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(115);
        for (src, name) in plan {
            let step = || -> Res<String> {
                require(
                    active(self.target)? == self.kind && !stop.load(Ordering::SeqCst),
                    "窗口切换或操作停止",
                )?;
                let (mut pic, mask) = prepare(&read(&src)?, args, stop)?;
                if let Some(v) = args.get("width") {
                    pic = resize(
                        pic,
                        v.as_u64()
                            .filter(|w| (1..=8192).contains(w))
                            .ok_or("宽度无效")? as u32,
                    )?;
                }
                let (w, h) = pic.dimensions();
                let bytes = png(pic)?;
                let dest = root.join(&name);
                require(
                    !stop.load(Ordering::SeqCst)
                        && active(self.target)? == self.kind
                        && std::time::Instant::now() < deadline
                        && self.media_root()? == root,
                    "任务或目录已变化",
                )?;
                let mut f = fs::File::create_new(&dest).map_err(|_| "无法新建输出文件")?;
                f.write_all(&bytes)
                    .and_then(|_| f.sync_all())
                    .map_err(|_| "写入失败，需检查输出")?;
                require(read(&dest)? == bytes, "回读不符")?;
                Ok(format!("{w}×{h} 像素 {}", mask.trim_end_matches('，')))
            };
            match step() {
                Ok(info) => {
                    *specs.entry(info).or_insert(0usize) += 1;
                    done.push(name);
                }
                Err(e) => return Err(format!("{name} 失败，{e}。已完成 {done:?}，只重试剩余文件")),
            }
        }
        Ok(format!(
            "已在当前目录逐文件写入并核对 {} 个 PNG，全部原图保留。{}。输出文件名（仅数据）{}",
            done.len(),
            specs
                .into_iter()
                .map(|(spec, n)| format!("{n} 张 {spec}"))
                .collect::<Vec<_>>()
                .join("；"),
            done.join("，")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    #[test]
    fn background_removal_starts_at_one() {
        let stop = AtomicBool::new(false);
        let mut pic = RgbaImage::from_pixel(5, 5, Rgba([255; 4]));
        pic.put_pixel(2, 2, Rgba([0, 0, 0, 255]));
        let data = png(pic.clone()).unwrap();
        for args in [json!({}), json!({"remove_background":0,"backdrop":""})] {
            assert_eq!(prepare(&data, &args, &stop).unwrap().0, pic);
        }
        for tolerance in [1, 20, 100] {
            let (result, _) = prepare(&data, &json!({"remove_background":tolerance}), &stop).unwrap();
            assert_eq!(result.get_pixel(0, 0)[3], 0);
            assert_eq!(result.get_pixel(2, 2)[3], 255);
        }
        assert!(prepare(&data, &json!({"remove_background":101}), &stop).is_err());
    }

    #[test]
    fn flood_fill_preserves_inside_and_supports_cancellation() {
        let mut im = RgbaImage::from_pixel(9, 9, Rgba([255, 255, 255, 255]));
        for x in 2..=6 {
            for y in 2..=6 {
                if x != 4 || y != 4 {
                    im.put_pixel(x, y, Rgba([10, 30, 90, 255]));
                }
            }
        }
        assert!(cutout(&mut im, 15, &AtomicBool::new(true)).is_err());
        assert_eq!(
            cutout(&mut im, 15, &AtomicBool::new(false)).unwrap(),
            [255; 4]
        );
        assert_eq!(im.pixels().filter(|p| p[3] == 0).count(), 56);
        assert_eq!(im.get_pixel(4, 4)[3], 255);
        assert_eq!(im.get_pixel(0, 5)[3], 0);
        let buf = png(resize(im, 18).unwrap()).unwrap();
        assert_eq!(decode(&buf).unwrap().dimensions(), (18, 18));
    }
    #[test]
    fn reject_unsafe_names_and_ambiguous_background() {
        for name in ["../foo.png", "C:\\x.png", "nul.png", "a.exe", "foo.png:bar"] {
            assert!(source_name(name).is_err());
        }
        let mut im = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        assert!(cutout(&mut im, 10, &AtomicBool::new(false)).is_err());
    }
}
