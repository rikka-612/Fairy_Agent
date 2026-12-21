// Auto-layout new editable cards around the existing objects on a slide.
use super::*;

type Rect = [f64; 4];
fn grid(
    page: [f64; 2],
    taken: &[Rect],
    n: usize,
    columns: usize,
    margin: f64,
    gap: f64,
) -> Res<Vec<Rect>> {
    require(
        (1..=16).contains(&n) && (1..=n).contains(&columns),
        "列数或卡片数量不正确",
    )?;
    let rows = n.div_ceil(columns);
    let w = (page[0] - margin * 2. - gap * (columns - 1) as f64) / columns as f64;
    require(w >= 70., "卡片过窄，请减少列数")?;
    // Test successively shorter cards. Prefer earlier free positions in reading order.
    let max_h = (page[1] - margin * 2. - gap * (rows - 1) as f64) / rows as f64;
    for ratio in (2..=20).rev() {
        let h = max_h * ratio as f64 / 20.;
        if h < 38. {
            break;
        }
        let mut boxes = Vec::new();
        let mut y = margin;
        while y + h <= page[1] - margin + 0.01 {
            // Reserve a full row together, even when a short title only
            // occupies the first column. Never leave an orphan above the grid.
            let cells = columns.min(n - boxes.len());
            let right = margin + cells as f64 * (w + gap) - gap;
            let mut new_y = y;
            for &[left, top, width, height] in taken {
                if margin < left + width + gap
                    && left < right + gap
                    && y < top + height + gap
                    && top < y + h + gap
                {
                    new_y = new_y.max(top + height + gap);
                }
            }
            if new_y == y {
                boxes.extend((0..cells).map(|col| [margin + col as f64 * (w + gap), y, w, h]));
                if boxes.len() == n {
                    return Ok(boxes);
                }
                new_y = y + h + gap;
            }
            if new_y <= y {
                break;
            }
            y = new_y;
        }
    }
    Err("现有对象之间空间不足，未添加卡片，请减少内容或另建空白页".into())
}
pub(super) fn cards(doc: &Dispatch, args: &Value, stop: &AtomicBool) -> Res<String> {
    let index = args["slide"]
        .as_i64()
        .filter(|v| (1..=128).contains(v))
        .ok_or("请用 slide 指定已有页码，从 1 开始，最多支持第 128 页")? as i32;
    let slide = doc.obj("Slides")?.result("Item", vec![index.into()])?;
    let shapes = slide.obj("Shapes")?;
    let count = shapes.int("Count")?;
    require(count <= 80, "页面对象过多")?;
    let setup = doc.obj("PageSetup")?;
    let page = [setup.numeric("SlideWidth")?, setup.numeric("SlideHeight")?];
    let mut taken = vec![];
    for i in 1..=count {
        let s = shapes.result("Item", vec![i.into()])?;
        if s.int("Visible")? == 0 {
            continue;
        }
        if s.int("Type")? == 14
            && s.int("HasTextFrame")? == -1
            && s.obj("TextFrame")?.int("HasText")? == 0
        {
            continue;
        }
        let r = [
            s.numeric("Left")?,
            s.numeric("Top")?,
            s.numeric("Width")?,
            s.numeric("Height")?,
        ];
        taken.push(r);
    }
    let labels = args["labels"].as_array().ok_or("需要卡片文字")?;
    let cols = args["columns"].as_u64().ok_or("请指定列数")? as usize;
    let number = |key: &str, default: f64| {
        args.get(key).map_or(Ok(default), |v| {
            v.as_f64()
                .filter(|v| (0.0..=160.).contains(v))
                .ok_or("间距无效")
        })
    };
    let boxes = grid(
        page,
        &taken,
        labels.len(),
        cols,
        number("margin", 24.)?,
        number("gap", 12.)?,
    )?;
    let mut style = args
        .get("style")
        .cloned()
        .unwrap_or(json!({"size":22,"bold":true,"color":"#173456","align":"center"}));
    require(style.is_object(), "需要文字样式")?;
    if style.get("size").is_none() {
        style["size"] = json!(22);
    }
    let objects=labels.iter().zip(boxes).map(|(text,[x,y,w,h])|json!({"kind":"rounded","left":x,"top":y,"width":w,"height":h,"text":text,"style":style,"fill":args["fill"].as_str().unwrap_or("#EAF1FC")})).collect::<Vec<_>>();
    let receipt = slides::draw(doc, &json!({"slide":index,"objects":objects}), stop)?;
    let mut overflow = vec![];
    let mut sizes = vec![];
    for j in 1..=labels.len() as i32 {
        let s = shapes.result("Item", vec![(count + j).into()])?;
        let frame = s.obj("TextFrame")?;
        let text = frame.obj("TextRange")?;
        let font = text.obj("Font")?;
        let fits = || -> Res<bool> {
            Ok(text.numeric("BoundHeight")?
                + frame.numeric("MarginTop")?
                + frame.numeric("MarginBottom")?
                <= s.numeric("Height")? + 0.5
                && text.numeric("BoundWidth")?
                    + frame.numeric("MarginLeft")?
                    + frame.numeric("MarginRight")?
                    <= s.numeric("Width")? + 0.5)
        };
        while !fits()? {
            let size = font.numeric("Size")?;
            if size <= 10. || stop.load(Ordering::SeqCst) {
                overflow.push(j);
                break;
            }
            font.set("Size", (size - 1.).into())?;
            require(font.numeric("Size")? < size, "字号调整失败")?;
        }
        sizes.push(font.numeric("Size")?);
    }
    require(
        overflow.is_empty(),
        &format!("已添加卡片，第 {overflow:?} 项文字溢出，请缩短内容，勿重复添加"),
    )?;
    Ok(format!(
        "第 {index} 页已避开原有对象，圆角卡片 {cols} 列 {} 行，全部文字边界已检查且无溢出。按行内容 {}。底色 {}。文字样式 {}。最终字号 {sizes:?}。{receipt}",
        labels.len().div_ceil(cols),
        json!(labels),
        objects[0]["fill"],
        style
    ))
}
#[test]
fn avoid_existing_content() {
    let boxes = grid([960., 540.], &[[0., 0., 960., 90.]], 6, 3, 24., 12.).unwrap();
    assert_eq!(boxes.len(), 6);
    let partial = grid([960., 540.], &[[24., 10., 500., 29.]], 6, 3, 24., 12.).unwrap();
    assert!(
        partial
            .chunks(3)
            .all(|row| row.iter().all(|r| r[1] == row[0][1] && r[1] >= 51.))
    );
    assert!(boxes.iter().all(|r| r[1] >= 102. && r[1] + r[3] <= 516.01));
    assert!(grid([960., 540.], &[[0., 0., 960., 540.]], 3, 3, 24., 12.).is_err());
    assert!(grid([960., 540.], &[], 2, 0, 24., 12.).is_err());
}
