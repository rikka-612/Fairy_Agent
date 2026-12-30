//! Small PowerPoint decks. Never activate, switch, create or open a presentation.
//! Only fixed text ranges on the window-bound presentation may be changed.
use super::super::observer::sensitive;
use super::office::Dispatch;
use super::*;
use std::collections::BTreeMap;
type Content = BTreeMap<String, String>;
struct Deck {
    file: Dispatch,
    slides: Dispatch,
    n: i32,
}
fn flat(s: &str) -> String {
    s.replace("\r\n", "\n").replace(['\r', '\u{b}'], "\n")
}
fn new_text(v: &Value) -> Res<String> {
    let text = flat(v.as_str().ok_or("需要文本内容")?);
    require(
        !text.trim().is_empty()
            && text.chars().count() <= 1800
            && !sensitive(&text)
            && !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
        "文本过长、为空或含敏感内容",
    )?;
    Ok(text)
}
fn write(range: &Dispatch, text: &str) -> Res<()> {
    let native = text.replace('\n', "\r");
    range.set("Text", native.as_str().into())?;
    require(flat(&range.text("Text")?) == text, "无法确认修改，尚未保存")
}
fn text_range(shape: &Dispatch) -> Res<Dispatch> {
    require(shape.int("HasTextFrame")? == -1, "所选图形不支持文字")?;
    shape.obj("TextFrame")?.obj("TextRange")
}
fn nth(collection: &Dispatch, i: i32) -> Res<Dispatch> {
    collection.result("Item", vec![i.into()])
}
impl Deck {
    fn open(s: &Scope) -> Res<Self> {
        let file = Dispatch::active_slides(s)?;
        require(
            (s.memory || file.int("Saved")? == -1) && file.int("ReadOnly")? == 0,
            "仅支持已保存的可编辑文稿",
        )?;
        let slides = file.obj("Slides")?;
        let n = slides.int("Count")?;
        require((1..=24).contains(&n), "文稿大小超限")?;
        Ok(Self { file, slides, n })
    }
    fn data(&self) -> Res<(Content, BTreeMap<String, Dispatch>)> {
        let mut items = Content::new();
        let mut ranges = BTreeMap::new();
        let mut size = 0;
        for i in 1..=self.n {
            let shapes = nth(&self.slides, i)?.obj("Shapes")?;
            let count = shapes.int("Count")?;
            require((0..=40).contains(&count), "图形过多")?;
            for j in 1..=count {
                let obj = nth(&shapes, j)?;
                if obj.int("HasTextFrame")? != -1 {
                    continue;
                }
                let range = text_range(&obj)?;
                let text = flat(&range.text("Text")?);
                if text.trim().is_empty() {
                    continue;
                }
                size += text.len();
                require(
                    size <= 24000 && items.len() < 96 && !sensitive(&text),
                    "图形文本过多或存在敏感内容",
                )?;
                let key = format!("{i}.{j}");
                ranges.insert(key.clone(), range);
                items.insert(key, text);
            }
        }
        require(!items.is_empty(), "无可编辑文本")?;
        Ok((items, ranges))
    }
    fn shape(&self, key: &str) -> Res<Dispatch> {
        let (a, b) = key.split_once('.').ok_or("需要页号.图形号")?;
        let s = nth(&self.slides, a.parse().map_err(|_| "页码无效")?)?;
        nth(&s.obj("Shapes")?, b.parse().map_err(|_| "图形号无效")?)
    }
    fn positions(&self, data: &Content) -> Res<BTreeMap<String, [f64; 4]>> {
        data.keys()
            .map(|key| {
                let shape = self.shape(key)?;
                Ok((
                    key.clone(),
                    [
                        shape.numeric("Left")?,
                        shape.numeric("Top")?,
                        shape.numeric("Width")?,
                        shape.numeric("Height")?,
                    ],
                ))
            })
            .collect()
    }
    fn typography(ranges: &BTreeMap<String, Dispatch>) -> Value {
        let mut fields = json!({});
        for (key, r) in ranges.iter().take(48) {
            fields[key] = typography::snapshot(r, true);
        }
        fields
    }
    fn stamp(&self, data: &Content, formats: &Value) -> Res<[u8; 32]> {
        Ok(Sha256::digest(
            json!([self.n, data, self.positions(data)?, formats])
                .to_string()
                .as_bytes(),
        )
        .into())
    }
}
fn can_export(s: &Scope) -> bool {
    !s.memory
        && s.path
            .with_extension("pdf")
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}
pub(super) fn view(s: &mut Scope) -> Res<String> {
    let deck = Deck::open(s)?;
    let (items, ranges) = deck.data()?;
    let formats = Deck::typography(&ranges);
    s.stamp = deck.stamp(&items, &formats)?;
    Ok(format!(
        "窗口 ID {} 的 PowerPoint 共 {} 页。{}普通文本框数据（页号.图形号），不含图表和图片。\n{}",
        s.id,
        deck.n,
        if s.memory { String::new() } else { format!("slides_update 的 replace 填文本框完整新文字，append 填 title 和 body，save 须为 true。可新建同目录同名 PDF 的检查结果为 {}。需要导出时设 export_pdf 为 true。", can_export(s)) },
        json!({"text":items,"format":formats,"layout_left_top_width_height":deck.positions(&items)?,"page_size":[deck.file.obj("PageSetup")?.numeric("SlideWidth")?,deck.file.obj("PageSetup")?.numeric("SlideHeight")?]})
    ))
}
// Work only with a unique notes body placeholder. Date, header,
// slide thumbnail and footer placeholders must stay untouched.
fn note_box(slide: &Dispatch) -> Res<Dispatch> {
    let shapes = slide.obj("NotesPage")?.obj("Shapes")?;
    let mut body = None;
    for i in 1..=shapes.int("Count")?.min(48) {
        let shape = nth(&shapes, i)?;
        if shape.int("Type")? == 14 && shape.obj("PlaceholderFormat")?.int("Type")? == 2 {
            require(body.is_none(), "备注占位符不唯一")?;
            body = Some(text_range(&shape)?);
        }
    }
    body.ok_or("缺少讲者备注占位符".into())
}
struct Extra {
    page: i32,
    notes: Option<String>,
    seconds: Option<f64>,
    table: Option<(Vec<Vec<String>>, [f64; 4], i32)>,
}
fn extras(d: &Deck, p: &Value) -> Res<Vec<Extra>> {
    let mut actions = Vec::new();
    if let Some(req) = p.get("details") {
        let m = req
            .as_object()
            .filter(|x| !x.is_empty() && x.len() <= 12)
            .ok_or("details 按现有页码传入")?;
        let setup = d.file.obj("PageSetup")?;
        for (num, v) in m {
            let page = num.parse::<i32>().map_err(|_| "无效页号")?;
            require(
                num == &page.to_string()
                    && (1..=d.n).contains(&page)
                    && v.as_object().is_some_and(|a| {
                        !a.is_empty()
                            && a.keys().all(|k| {
                                matches!(k.as_str(), "notes" | "advance_seconds" | "table")
                            })
                    }),
                "无效页号或附加项",
            )?;
            let slide = nth(&d.slides, page)?;
            let notes = v.get("notes").map(new_text).transpose()?;
            if notes.is_some() {
                require(
                    note_box(&slide)?.text("Text")?.trim().is_empty(),
                    "已有讲者备注，不覆盖",
                )?;
            }
            let seconds = v
                .get("advance_seconds")
                .map(|t| {
                    t.as_f64()
                        .filter(|x| (1.0..=600.0).contains(x))
                        .ok_or("自动换页需 1 至 600 秒")
                })
                .transpose()?;
            let table = if let Some(a) = v.get("table") {
                let shapes = slide.obj("Shapes")?;
                let count = shapes.int("Count")?;
                require(
                    count < 40 && a.as_object().is_some_and(|m| m.len() == 5),
                    "请提供 rows 及表格位置大小",
                )?;
                let mut dims = [0.0; 4];
                for (i, k) in ["left", "top", "width", "height"].iter().enumerate() {
                    dims[i] = a[*k]
                        .as_f64()
                        .filter(|x| x.is_finite() && *x >= 0.0)
                        .ok_or("表格定位无效")?;
                }
                let rows = a["rows"]
                    .as_array()
                    .filter(|r| (2..=12).contains(&r.len()))
                    .ok_or("表格需要 2 到 12 行")?;
                let mut cells = Vec::new();
                let width = rows[0].as_array().map_or(0, Vec::len);
                require(
                    (1..=8).contains(&width)
                        && dims[2] >= 35.0 * width as f64
                        && dims[3] >= 20.0 * rows.len() as f64
                        && dims[0] + dims[2] <= setup.numeric("SlideWidth")?
                        && dims[1] + dims[3] <= setup.numeric("SlideHeight")?,
                    "表格尺寸不合适或超出页面",
                )?;
                for row in rows {
                    let cols = row
                        .as_array()
                        .filter(|c| c.len() == width)
                        .ok_or("各行列数不一致")?;
                    let texts = cols.iter().map(new_text).collect::<Res<Vec<_>>>()?;
                    require(
                        texts
                            .iter()
                            .all(|t| t.chars().count() <= 90 && !t.contains('\n')),
                        "单元格过长",
                    )?;
                    cells.push(texts);
                }
                Some((cells, dims, count))
            } else {
                None
            };
            actions.push(Extra {
                page,
                notes,
                seconds,
                table,
            });
        }
    }
    Ok(actions)
}
fn detail_apply(
    deck: &Deck,
    changes: &[Extra],
    write_now: bool,
    s: &Scope,
    stop: &AtomicBool,
) -> Res<()> {
    for req in changes {
        s.check(stop)?;
        Dispatch::active_slides(s)?;
        let slide = nth(&deck.slides, req.page)?;
        if let Some(t) = &req.notes {
            let r = note_box(&slide)?;
            if write_now {
                require(r.text("Text")?.trim().is_empty(), "备注内容已变")?;
                write(&r, t)?;
            }
            require(flat(&r.text("Text")?) == *t, "未能核对讲者备注")?;
        }
        if let Some(n) = req.seconds {
            let tr = slide.obj("SlideShowTransition")?;
            if write_now {
                tr.set("AdvanceTime", n.into())?;
                tr.set("AdvanceOnTime", (-1i32).into())?;
            }
            require(
                tr.int("AdvanceOnTime")? != 0 && (tr.numeric("AdvanceTime")? - n).abs() < 0.05,
                "未确认换页时间",
            )?;
        }
        if let Some((rows, rect, count)) = &req.table {
            let shapes = slide.obj("Shapes")?;
            let obj = if write_now {
                require(shapes.int("Count")? == *count, "图形已变")?;
                shapes.result(
                    "AddTable",
                    vec![
                        (rows.len() as i32).into(),
                        (rows[0].len() as i32).into(),
                        rect[0].into(),
                        rect[1].into(),
                        rect[2].into(),
                        rect[3].into(),
                    ],
                )?
            } else {
                nth(&shapes, count + 1)?
            };
            require(
                shapes.int("Count")? == count + 1 && obj.int("HasTable")? == -1,
                "未确认可编辑表格",
            )?;
            let table = obj.obj("Table")?;
            for (i, row) in rows.iter().enumerate() {
                s.check(stop)?;
                for (j, t) in row.iter().enumerate() {
                    let cell = table
                        .result(
                            "Cell",
                            vec![((i + 1) as i32).into(), ((j + 1) as i32).into()],
                        )?
                        .obj("Shape")?;
                    let r = text_range(&cell)?;
                    if write_now {
                        write(&r, t)?;
                    }
                    require(flat(&r.text("Text")?) == *t, "表格文字核对失败")?;
                }
            }
            let setup = deck.file.obj("PageSetup")?;
            require(
                obj.numeric("Left")? + obj.numeric("Width")? <= setup.numeric("SlideWidth")? + 0.5
                    && obj.numeric("Top")? + obj.numeric("Height")?
                        <= setup.numeric("SlideHeight")? + 0.5,
                "表格已超出页面",
            )?;
        }
    }
    Ok(())
}
pub(super) fn apply(s: &Scope, plan: &Value, stop: &AtomicBool) -> Res<String> {
    require(
        plan.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "details" | "format" | "replace" | "layout" | "append" | "export_pdf" | "save"
                )
            })
        }) && s.accepts_save(plan)
            && plan.get("export_pdf").is_none_or(Value::is_boolean),
        "演示稿操作参数或保存方式不匹配",
    )?;
    let export = plan["export_pdf"] == true;
    require(!export || can_export(s), "无法新建同目录同名 PDF，请检查文稿路径和同名文件")?;
    let deck = Deck::open(s)?;
    let (mut items, ranges) = deck.data()?;
    let previous = Deck::typography(&ranges);
    require(
        deck.stamp(&items, &previous)? == s.stamp,
        "文稿内容或格式变化，请重新观察",
    )?;
    let extra = extras(&deck, plan)?;
    let formats = typography::parse(plan, &items)?;
    let mut placements = Vec::new();
    if let Some(v) = plan.get("layout") {
        let setup = deck.file.obj("PageSetup")?;
        let bounds = [setup.numeric("SlideWidth")?, setup.numeric("SlideHeight")?];
        let old = deck.positions(&items)?;
        for (key, delta) in v.as_object().ok_or("layout 需要位置映射")? {
            let mut rect = *old.get(key).ok_or("布局目标不在文本框快照内")?;
            let change = delta
                .as_object()
                .filter(|x| !x.is_empty())
                .ok_or("需要新的位置或大小")?;
            for (p, n) in change {
                let i = ["left", "top", "width", "height"]
                    .iter()
                    .position(|x| x == p)
                    .ok_or("未知布局参数")?;
                rect[i] = n
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or("布局参数必须为数字")?;
            }
            require(
                rect[0] >= 0.0
                    && rect[1] >= 0.0
                    && rect[2] >= 1.0
                    && rect[3] >= 1.0
                    && rect[0] + rect[2] <= bounds[0] + 0.05
                    && rect[1] + rect[3] <= bounds[1] + 0.05,
                "布局超出页面",
            )?;
            placements.push((key, rect, change));
        }
    }
    let mut edits = Vec::new();
    if let Some(m) = plan.get("replace") {
        for (key, v) in m.as_object().ok_or("replace 须为文本框编号映射")? {
            let range = ranges.get(key).ok_or("文本框编号不在当前快照内")?;
            let text = new_text(v)?;
            if items[key] != text {
                edits.push((key, range, text));
            }
        }
    }
    let mut pages = Vec::new();
    if let Some(v) = plan.get("append") {
        for slide in v.as_array().ok_or("append 须为数组")? {
            require(
                slide.as_object().is_some_and(|o| o.len() == 2),
                "新增页需要 title 和 body",
            )?;
            pages.push((new_text(&slide["title"])?, new_text(&slide["body"])?));
        }
    }
    require(
        !extra.is_empty()
            || !formats.is_empty()
            || !edits.is_empty()
            || !pages.is_empty()
            || !placements.is_empty()
            || export,
        "没有需要更改的内容",
    )?;
    require(
        deck.n + pages.len() as i32 <= 24 && (s.memory || deck.file.int("Saved")? == -1),
        "文稿过大或被修改",
    )?;
    let mut receipt = Vec::new();
    s.check(stop)?;
    Dispatch::active_slides(s)?;
    for (key, range, text) in edits {
        s.check(stop)?;
        require(
            flat(&range.text("Text")?) == items[key],
            "文本框已变化，请重新观察",
        )?;
        write(range, &text)?;
        receipt.push(format!("{key} {text}"));
        items.insert(key.clone(), text);
    }
    for (k, style) in &formats {
        s.check(stop)?;
        style.apply(&text_range(&deck.shape(k)?)?, true, true)?;
        receipt.push(format!(
            "{k} 修改前格式 {}，已核验格式 {}",
            previous[k], plan["format"][k]
        ));
    }
    for (key, rect, changes) in &placements {
        s.check(stop)?;
        let shape = deck.shape(key)?;
        // Reflow after a font change can override a requested width. Pin
        // geometry only when the user has specified a size explicitly.
        if changes.contains_key("width") || changes.contains_key("height") {
            shape.obj("TextFrame")?.set("AutoSize", 0i32.into())?;
        }
        for (i, k) in ["Left", "Top", "Width", "Height"].iter().enumerate() {
            if changes.contains_key(&k.to_ascii_lowercase()) {
                shape.set(k, rect[i].into())?;
            }
        }
        receipt.push(format!("布局 {key} {}", json!(changes)));
    }
    let check_layout = |doc: &Deck| -> Res<()> {
        for (k, style) in &formats {
            style.apply(&text_range(&doc.shape(k)?)?, true, false)?;
        }
        if !placements.is_empty() {
            let live = doc.positions(&items)?;
            let setup = doc.file.obj("PageSetup")?;
            for (key, rect, changes) in &placements {
                let actual = live[*key];
                // PowerPoint may reflow text into a taller frame. Constrain
                // requested axes and check that the full shape still fits.
                for (i, property) in ["left", "top", "width", "height"].iter().enumerate() {
                    if changes.contains_key(*property) && (actual[i] - rect[i]).abs() >= 0.1 {
                        return Err(format!(
                            "布局未确认 {key} {property} 期望 {} 实得 {}",
                            rect[i], actual[i]
                        ));
                    }
                }
                require(
                    actual[0] >= 0.0
                        && actual[1] >= 0.0
                        && actual[0] + actual[2] <= setup.numeric("SlideWidth")? + 0.1
                        && actual[1] + actual[3] <= setup.numeric("SlideHeight")? + 0.1,
                    "文本框超出页面",
                )?;
            }
        }
        Ok(())
    };
    for (i, (title, body)) in pages.iter().enumerate() {
        let page = deck.n + 1 + i as i32;
        s.check(stop)?;
        Dispatch::active_slides(s)?;
        let slide = deck.slides.result("Add", vec![page.into(), 2i32.into()])?;
        let shapes = slide.obj("Shapes")?;
        let heading = text_range(&shapes.obj("Title")?)?;
        let content = text_range(&nth(&shapes.obj("Placeholders")?, 2)?)?;
        write(&heading, title)?;
        write(&content, body)?;
        receipt.push(format!("新增第 {page} 页 {title}\n{body}"));
    }
    detail_apply(&deck, &extra, true, s, stop)?;
    if !extra.is_empty() {
        receipt.push(format!(
            "讲者备注、换页或原生表格已核对 {}",
            plan["details"]
        ));
    }
    let (after, _) = deck.data()?;
    check_layout(&deck)?;
    let expected = deck.n + pages.len() as i32;
    require(
        items == after && deck.slides.int("Count")? == expected,
        "未通过文本及页数复核，未保存",
    )?;
    s.check(stop)?;
    Dispatch::active_slides(s)?;
    if !s.memory { deck.file.call("Save", vec![])?; }
    let saved = Deck::open(s)?;
    check_layout(&saved)?;
    detail_apply(&saved, &extra, false, s, stop)?;
    let (live, _) = saved.data()?;
    require(
        saved.n == expected
            && items.iter().all(|(k, v)| live.get(k) == Some(v))
            && pages.iter().enumerate().all(|(i, (a, b))| {
                let prefix = format!("{}.", deck.n + 1 + i as i32);
                [a, b].iter().all(|v| {
                    live.iter()
                        .any(|(k, text)| k.starts_with(&prefix) && text == *v)
                })
            }),
        "未能确认修改后的全部页和内容",
    )?;
    if export {
        s.check(stop)?;
        require(can_export(s), "PDF 已存在，未覆盖")?;
        let path = s.path.with_extension("pdf");
        saved.file.call(
            "SaveCopyAs",
            vec![path.to_str().ok_or("无效导出位置")?.into(), 32i32.into()],
        )?;
        use std::io::Read;
        let mut head = [0u8; 5];
        require(
            local(&path, false)
                && std::fs::File::open(&path)
                    .and_then(|mut f| f.read_exact(&mut head))
                    .is_ok()
                && &head == b"%PDF-",
            "导出未确认",
        )?;
    }
    Ok(format!(
        "演示稿{}并读回，共 {expected} 页。{}\n{}",
        if s.memory { "已原位编辑" } else { "已保存" },
        if export {
            "已用 PowerPoint 导出 PDF 并核对文件头，未独立检查 PDF 内页。"
        } else {
            ""
        },
        receipt.join("\n")
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drawing_ignores_empty_optional_colors_but_keeps_origin() {
        let v = json!({"kind":"text","text":"说明","left":0,"top":0,"width":50,"height":20,
            "fill":"","stroke":"","style":{}});
        let shape = Drawing::parse(&v, [100.,100.]).unwrap();
        assert!(shape.fill.is_none() && shape.stroke.is_none());
    }

    #[test]
    fn bounded_text_keeps_paragraphs() {
        assert_eq!(new_text(&json!("章\r\n节")).unwrap(), "章\n节");
        for v in [
            json!("\0"),
            json!(""),
            json!({"text":"words"}),
            json!("a".repeat(1801)),
        ] {
            assert!(new_text(&v).is_err());
        }
    }
}
