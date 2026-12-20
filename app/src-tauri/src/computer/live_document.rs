//! Native actions on the *observed* foreground document, including drafts.
//! Never accept a PID, file path, method name or script from the model.
use super::super::{WindowTarget, live_window};
use super::*;
#[path = "live_history.rs"]
mod live_history;
#[path = "live_layout.rs"]
mod live_layout;
#[path = "live_media.rs"]
mod live_media;
#[path = "live_output.rs"]
mod live_output;
use office::{Dispatch, child};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub(in crate::computer) struct LiveDoc {
    target: WindowTarget,
    kind: Kind,
    state: Value,
    snapshot: u64,
    office: Option<(Scope, String)>,
    edits: super::super::SharedEdits,
}

fn active(w: WindowTarget) -> Res<Kind> {
    require(
        live_window::visible(w) && live_window::active(w) == w,
        "文档窗口已切换",
    )?;
    let exe = super::super::platform::exe_name(w.pid as u32).ok_or("没有应用进程")?;
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(HWND(w.id as *mut _), &mut buf) }.max(0) as usize;
    registry::foreground_kind(&exe, &String::from_utf16_lossy(&buf[..n])).ok_or("无文档接口".into())
}

fn document(w: WindowTarget, k: Kind) -> Res<Dispatch> {
    let h = HWND(w.id as *mut _);
    match k {
        Kind::Word => {
            let pane = child(child(child(h, w!("_WwF"))?, w!("_WwB"))?, w!("_WwG"))?;
            let win = Dispatch::native(pane)?;
            require(win.int("Hwnd")? as u32 as i64 == w.id, "Word 窗口已变化")?;
            win.obj("Document")
        }
        Kind::Sheet => {
            let pane = child(child(h, w!("XLDESK"))?, w!("EXCEL7"))?;
            Dispatch::native(pane)?.obj("ActiveSheet")?.obj("Parent")
        }
        Kind::Deck => Dispatch::foreground_deck(w),
        _ => Err("不支持的 Office 应用".into()),
    }
}

fn office_state(doc: &Dispatch, k: Kind) -> Res<Value> {
    let mut data = json!({"name":doc.text("Name")?,"draft":doc.text("Path")?.is_empty(),"full":doc.text("FullName")?});
    if k == Kind::Sheet {
        data["sheet"] = json!(doc.obj("ActiveSheet")?.text("Name")?);
    }
    if k == Kind::Deck {
        let page = doc.obj("PageSetup")?;
        data["size"] = json!([page.numeric("SlideWidth")?, page.numeric("SlideHeight")?]);
        let slides = doc.obj("Slides")?;
        let n = slides.int("Count")?;
        if n <= 128 {
            let ids = (1..=n)
                .map(|i| slides.result("Item", vec![i.into()])?.int("SlideID"))
                .collect::<Res<Vec<_>>>()?;
            data["slides"] = json!(ids);
            let mut objects = vec![];
            for i in 1..=n.min(12) {
                let shapes = slides.result("Item", vec![i.into()])?.obj("Shapes")?;
                for j in 1..=shapes.int("Count")?.min(60 - objects.len() as i32) {
                    let obj = shapes.result("Item", vec![j.into()])?;
                    let mut label = String::new();
                    if let Ok(t) = obj
                        .obj("TextFrame")
                        .and_then(|f| f.obj("TextRange"))
                        .and_then(|r| r.text("Text"))
                    {
                        if !super::super::observer::sensitive(&t) {
                            label = t.chars().take(80).collect();
                        }
                    }
                    objects.push(json!([
                        i,
                        obj.int("Id")?,
                        obj.int("Type")?,
                        obj.numeric("Left")?,
                        obj.numeric("Top")?,
                        obj.numeric("Width")?,
                        obj.numeric("Height")?,
                        label
                    ]));
                }
            }
            data["objects"] = json!(objects);
        }
    }
    if k == Kind::Word {
        let all = doc.obj("Content")?;
        let selection = doc.obj("ActiveWindow")?.obj("Selection")?.obj("Range")?;
        data["range"] = json!([
            selection.int("Start")?,
            selection.int("End")?,
            selection.int("StoryType")?
        ]);
        data["hash"] = json!(format!(
            "{:x}",
            Sha256::digest(all.text("Text")?.as_bytes())
        ));
    }
    Ok(data)
}

// Read from the workbook bound to our observed HWND. Excel's global
// ActiveWorkbook may point at a different document or process.
fn sheet_picture_receipt(doc: &Dispatch) -> Res<Value> {
    let sheet = doc.obj("ActiveSheet")?;
    let shapes = sheet.obj("Shapes")?;
    let count = shapes.int("Count")?;
    let mut pictures = Vec::new();
    for i in 1..=count.min(12) {
        let s = shapes.result("Item", vec![i.into()])?;
        if s.int("Type")? != 13 { continue; }
        let cell = s.obj("TopLeftCell")?;
        pictures.push(json!({
            "row": cell.int("Row")?, "column":cell.int("Column")?,
            "offset_pt":[s.numeric("Left")?-cell.numeric("Left")?,s.numeric("Top")?-cell.numeric("Top")?],
            "size_pt":[s.numeric("Width")?,s.numeric("Height")?]
        }));
    }
    Ok(json!({"sheet":sheet.text("Name")?, "shapes":count, "sample":pictures}))
}

fn office_save(doc: &Dispatch, kind: Kind) -> Res<String> {
    let full = doc.text("FullName")?;
    let path = Path::new(&full);
    require(
        local(path, false) && kind.adapter().accepts(path),
        "需要已保存的本地 Office 文档，首次保存请使用保存对话框",
    )?;
    let deck = kind == Kind::Deck;
    require(
        if deck {
            doc.int("ReadOnly")? == 0
        } else {
            !doc.flag("ReadOnly")?
        },
        "当前文档只读",
    )?;
    use crate::computer::file_info::pptx_media::Pages;
    let before = if deck { Pages::read(path) } else { None };
    doc.call("Save", vec![])?;
    let saved = if deck {
        doc.int("Saved")? == -1
    } else {
        doc.flag("Saved")?
    };
    require(
        saved && doc.text("FullName")? == full && path.is_file(),
        "保存未确认，请重新观察",
    )?;
    let mut receipt = format!("已保存并核对原文件 {full}，Office 已确认无未保存更改。");
    if let Some(before) = before && let Some(after) = Pages::read(path) {
        let pages = before.unchanged(&after);
        if !pages.is_empty() {
            receipt.push_str(&format!("相对保存前的磁盘文件，页码 {pages:?} 的页面 XML、关系及直接内嵌图片逐项比对一致。"));
        }
    }
    Ok(receipt)
}

fn slide_action(live: &LiveDoc, doc: &Dispatch, args: &Value, fields: &mut Value) -> Res<String> {
    require(doc.int("ReadOnly")? == 0, "文稿只读")?;
    let slides = doc.obj("Slides")?;
    let n = slides.int("Count")?;
    let index = |key: &str| {
        args[key]
            .as_i64()
            .filter(|v| (1..=i64::from(n)).contains(v))
            .map(|v| v as i32)
            .ok_or("页号超出范围")
    };
    if args["action"] == "blank" {
        let end = i64::from(n) + 1;
        let i = args.get("slide")
            .map_or(Some(end), Value::as_i64)
            .filter(|i| (1..=end).contains(i))
            .and_then(|i| i32::try_from(i).ok())
            .ok_or("新页位置无效")?;
        let new = slides.result("Add", vec![i.into(), 12i32.into()])?;
        require(
            slides.int("Count")? == n + 1 && new.int("SlideIndex")? == i,
            "新页未确认",
        )?;
        fields["slide"] = json!(i);
        if let Ok(mut log) = live.edits.lock() {
            log.blank_slide = Some((live.identity(), new.int("SlideID")?, n));
        }
        return Ok(format!("已插入空白第 {i} 页，未保存"));
    }
    let i = index("slide")?;
    let slide = slides.result("Item", vec![i.into()])?;
    let id = slide.int("SlideID")?;
    let op = args["action"].as_str().unwrap_or("");
    match op {
        "background" => {
            let color = args["color"].as_str().ok_or("请提供 color=#RRGGBB")?;
            let rgb = typography::rgb(color)?;
            slide.set("FollowMasterBackground", 0i32.into())?;
            let fill = slide.obj("Background")?.obj("Fill")?;
            fill.call("Solid", vec![])?;
            fill.obj("ForeColor")?.set("RGB", rgb.into())?;
            fill.set("Transparency", 0f64.into())?;
            require(
                slide.int("FollowMasterBackground")? == 0
                    && fill.obj("ForeColor")?.int("RGB")? == rgb
                    && fill.numeric("Transparency")? == 0.,
                "幻灯片背景色未确认",
            )?;
            return Ok(format!("已读回第 {i} 页纯色背景 {color}，未添加形状，未保存"));
        }
        "move" => {
            let dest = index("to")?;
            slide.call("MoveTo", vec![dest.into()])?;
            require(
                slides.result("Item", vec![dest.into()])?.int("SlideID")? == id,
                "未确认移动",
            )?;
        }
        "duplicate" => {
            slide.call("Duplicate", vec![])?;
            require(
                slides.int("Count")? == n + 1
                    && slides
                        .result("Item", vec![(i + 1).into()])?
                        .int("SlideID")?
                        != id,
                "未确认复制",
            )?;
        }
        "hide" | "show" => {
            let transition = slide.obj("SlideShowTransition")?;
            let hidden: i32 = if op == "hide" { -1 } else { 0 };
            transition.set("Hidden", hidden.into())?;
            require(transition.int("Hidden")? == hidden, "未确认隐藏状态")?;
        }
        _ => return Err("无效幻灯片操作".into()),
    }
    Ok(format!(
        "已核对第 {i} 页 {op}，当前共 {} 页，未保存",
        slides.int("Count")?
    ))
}

fn word_format(doc: &Dispatch, args: &Value) -> Res<String> {
    require(
        !doc.flag("ReadOnly")? && doc.int("ProtectionType")? == -1,
        "文档只读或受保护",
    )?;
    require(
        args.as_object().is_some_and(|p| {
            p.keys()
                .all(|k| matches!(k.as_str(), "snapshot_id" | "scope" | "style" | "paragraph"))
        }),
        "格式工具不接受正文修改",
    )?;
    let body = doc.obj("Content")?;
    let before = body.text("Text")?;
    let range = match args["scope"].as_str() {
        Some("document") => doc.obj("Content")?,
        Some("selection") => {
            let r = doc.obj("ActiveWindow")?.obj("Selection")?.obj("Range")?;
            require(
                r.int("End")? > r.int("Start")?,
                "目前没有选中文字，请先核对范围",
            )?;
            r
        }
        Some("paragraph") => {
            let i = args["paragraph"]
                .as_i64()
                .filter(|i| (1..=100000).contains(i))
                .ok_or("需要段号")?;
            doc.obj("Paragraphs")?
                .result("Item", vec![(i as i32).into()])?
                .obj("Range")?
        }
        _ => return Err("需要明确的排版范围".into()),
    };
    let styles = typography::parse(
        &json!({"format":{"current":args["style"]}}),
        &std::collections::BTreeMap::from([("current".into(), "range".into())]),
    )?;
    let style = &styles["current"];
    // Only property setters: no selection changes, text insertion or Ctrl+A.
    style.apply(&range, false, true)?;
    style.apply(&range, false, false)?;
    require(
        doc.obj("Content")?.text("Text")? == before,
        "正文已改变，停止后续操作",
    )?;
    Ok(format!(
        "已核对 Word 格式 {}，范围 {}，正文未变，未执行保存。",
        typography::snapshot(&range, false),
        args["scope"]
    ))
}

fn office_view(
    w: WindowTarget,
    kind: Kind,
    state: &Value,
    snapshot: u64,
    stop: &AtomicBool,
) -> Option<(Scope, String)> {
    let mut scope = Scope {
        memory: true,
        pid: w.pid,
        id: w.id,
        path: state["full"].as_str()?.into(),
        kind,
        epoch: snapshot,
        pdf: false,
        adaptive: false,
        stamp: [0; 32],
        published: Default::default(),
    };
    scope.check(stop).ok()?;
    let data = (kind.adapter().read)(&mut scope).ok()?;
    scope.check(stop).ok()?;
    Some((scope, data))
}

impl LiveDoc {
    pub(in crate::computer) async fn new_workbook(
        stop: Arc<AtomicBool>,
    ) -> Res<(WindowTarget, String)> {
        tokio::task::spawn_blocking(move || {
            let _apt = Apartment::enter()?;
            Dispatch::new_workbook(&stop)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub(in crate::computer) async fn new_presentation(
        stop: Arc<AtomicBool>,
    ) -> Res<(WindowTarget, String)> {
        tokio::task::spawn_blocking(move || {
            let _apt = Apartment::enter()?;
            Dispatch::new_presentation(&stop)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub(in crate::computer) fn handles(name: &str) -> bool {
        matches!(
            name,
            "capture_chart"
                | "replace_picture"
                | "insert_picture"
                | "image_batch"
                | "restore_edit"
                | "slide_cards"
                | "canvas_update"
                | "document_output"
                | "office_save"
                | "document_save"
                | "slide_draw"
                | "slide_action"
                | "sheet_format"
                | "sheet_correct"
                | "word_patch"
                | "word_format"
        )
    }

    pub(in crate::computer) async fn inspect(
        w: WindowTarget,
        snapshot: u64,
        edits: super::super::SharedEdits,
        stop: &Arc<AtomicBool>,
    ) -> Res<Self> {
        let kind = active(w)?;
        if !matches!(
            kind,
            Kind::Word
                | Kind::Sheet
                | Kind::Deck
                | Kind::Illustrator
                | Kind::Photoshop
                | Kind::Folder
        ) {
            return Err("当前窗口没有可绑定的文档工具".into());
        }
        let stop = stop.clone();
        let read = tokio::task::spawn_blocking(move || -> Res<_> {
            let _apt = Apartment::enter()?;
            require(
                !stop.load(Ordering::SeqCst) && active(w)? == kind,
                "目标已切换",
            )?;
            let state = match kind {
                Kind::Folder => {
                    let root = folder::location(w.id)?;
                    require(local(&root, true), "需要本机文件夹")?;
                    json!({"full":root})
                }
                Kind::Illustrator | Kind::Photoshop => {
                    let mut state = adobe::live_canvas(w, kind == Kind::Illustrator, None, &stop)?;
                    if let Ok(path) = adobe::active_path(w, kind == Kind::Illustrator) {
                        state["full"] = json!(path);
                    }
                    state
                }
                _ => office_state(&document(w, kind)?, kind)?,
            };
            let office = match kind {
                Kind::Word | Kind::Sheet | Kind::Deck => {
                    office_view(w, kind, &state, snapshot, &stop)
                }
                _ => None,
            };
            require(active(w)? == kind, "窗口已变化")?;
            Ok(Self {
                target: w,
                kind,
                state,
                snapshot,
                edits,
                office,
            })
        });
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .map_err(|_| "读取文档状态超时".to_string())?
            .map_err(|e| e.to_string())?
    }
    pub(in crate::computer) fn hint(&mut self, channel: &mut Channel) -> String {
        let mut location = self.state["full"]
            .as_str()
            .map(|path| format!("当前文件（数据）{path}。\n"))
            .unwrap_or_default();
        if self.kind != Kind::Folder
            && let Some(schema) = self.output_schema()
        {
            location.push_str(&format!(
                "document_output 可用模式 {}，location=beside 表示同目录，stem 是不含扩展名的文件名。\n",
                schema["mode"]["enum"]
            ));
        }
        match self.kind {
            Kind::Folder => format!(
                "当前文件夹（仅数据）{}。可用 image_batch 直接批量处理该目录的图片。",
                self.state["full"]
            ),
            Kind::Illustrator | Kind::Photoshop if self.state["view"]["fileOnly"] == true => {
                format!(
                    "{location}当前文档对象较多，仅提供文件操作。数据 {}。原位保存用 document_save，首次保存或另存用 document_output。",
                    self.state["view"]
                )
            }
            Kind::Illustrator | Kind::Photoshop => format!(
                "{location}当前画板（仅数据）{}。{}canvas_update 支持批量编辑，坐标相对画板左上。",
                self.state["view"]
                    .to_string()
                    .chars()
                    .take(12000)
                    .collect::<String>(),
                "canSave 为 true 时可用 document_save 原位保存。首次保存、另存或导出用 document_output。"
            ),
            _ => {
                let mut text = location;
                if self.edits.lock().is_ok_and(|log| log.images.available()) {
                    text.push_str("已有会话图片。可直接 insert_picture(source=图片编号)。");
                }
                if self.can_restore() {
                    text.push_str("若要求撤销 Fairy 的修改，使用 restore_edit，避免撤销用户输入。");
                }
                if let Some(ids) = self.state["slides"].as_array() {
                    text.push_str(&format!(
                        "演示文稿名 {}，共 {} 页，宽高 {} 磅。卡片排版直接用 slide_cards 自动避让已有对象并检查文字溢出。对象预览（仅数据，前12页最多60项，页号、ID、类型13为图片、左、上、宽、高、文字）\n{}\n",
                        self.state["name"],ids.len(),
                        self.state["size"],self.state["objects"]
                    ));
                }
                text.push_str(
                    "可用 image_batch 批量处理同目录图片，office_save 原位保存，document_output 首次保存、另存或导出。",
                );
                if self.kind == Kind::Word {
                    text.push_str(
                        "排版首选 word_format，字体名放入 style.font，禁止把格式名输入正文。",
                    );
                }
                if let Some((scope, data)) = self.office.take() {
                    channel.routing = true;
                    if channel.parallel {
                        channel.source = scope.source(&data);
                    }
                    text.push_str(&format!(
                        "当前文档可直接使用 {}，{}\n{}\n",
                        scope.kind.tool(),
                        scope.help(),
                        data
                    ));
                    channel.view = Some(scope);
                }
                text
            }
        }
    }
    fn can_save(&self) -> bool {
        self.state["view"]["canSave"] == true
    }

    pub(in crate::computer) fn expose(&self, tools: &mut Value) {
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        let mut add = |name: &str, help: &str, mut props: Value, mut required: Vec<&str>| {
            props["snapshot_id"] = json!({"type":"integer","description":"当前快照编号"});
            required.push("snapshot_id");
            list.push(json!({"type":"function","function":{"name":name,"description":help,"parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}}}));
        };
        if self.can_restore() {
            add(
                "restore_edit",
                "仅用户明确要撤销 Fairy 的最近一次局部修改时使用，按记录恢复当前工作表的单元格或 Word 文字。保留其他手工修改。",
                json!({}),
                vec![],
            );
        }
        if self.kind == Kind::Sheet {
            add(
                "capture_chart",
                "读取当前 Excel 工作表第 chart 个图表的 PNG 到本会话，用于跨应用插入。编号从 1 起，不修改工作簿。",
                json!({"chart":{"type":"integer"}}),
                vec!["chart"],
            );
        }
        if matches!(self.kind, Kind::Word | Kind::Deck | Kind::Sheet) {
            let mut props = json!({"source":{"type":"string","description":"图片编号（如 img1）、web、clipboard、chart 或同目录图片文件名"},"width":{"type":"number"},"index":{"type":"integer"},"remove_background":{"type":"integer","description":"可选，去除与边界连通的纯色背景，容差 0 到 100，建议 20"}});
            props["backdrop"] = json!({"type":"string","description":"给图片副本合成 #RRGGBB 衬底和留白，会改变内嵌像素并去除透明度，不改变页面背景。省略时保留原图。"});
            let mut req = vec!["source", "index", "width"];
            if self.kind==Kind::Sheet {
                props["index"]["description"]=json!("锚点行号，从 1 开始");
                props["column"]=json!({"type":"integer","description":"锚点列号，从 1 开始"});
                req.push("column");
            }
            if self.kind == Kind::Deck {
                add(
                    "replace_picture",
                    "按第 index 页对象预览中的 picture_id 更换普通图片。沿用原位置、宽高和层级，可能拉伸，不保留动画和特效。",
                    json!({"index":{"type":"integer"},"picture_id":{"type":"integer"},"source":props["source"],"backdrop":props["backdrop"],"remove_background":props["remove_background"]}),
                    vec!["index", "picture_id", "source"],
                );
                props["left"] = json!({"type":"number","description":"左边距，省略则水平居中"});
                props["top"] = json!({"type":"number","description":"上边距，省略则垂直居中"});
            }
            add(
                "insert_picture",
                match self.kind {
                    Kind::Sheet => "按 width 磅等比嵌入图片，左上角放在当前 Excel 工作表第 index 行、第 column 列。可用图片编号或 clipboard。",
                    Kind::Word => "在 Word 第 index 段后按 width 磅等比嵌入图片。可用图片编号或 clipboard。",
                    _ => "按 width 磅等比嵌入 PPT 第 index 页，省略 left、top 即自动居中，读回核对位置和尺寸。优先用图片编号或 clipboard，不必切回来源窗口。",
                },
                props,
                req,
            );
        }
        add(
            "image_batch",
            "批量将当前已保存文档同目录或当前资源管理器文件夹的 PNG/JPEG/WebP 按原名加后缀输出 PNG，保留原图。width 为像素宽度，等比缩放。remove_background 是纯色抠图容差 0 到 100，省略则保留背景。",
            json!({"files":{"type":"array","items":{"type":"string"}},"suffix":{"type":"string"},"width":{"type":"integer"},"remove_background":{"type":"integer"}}),
            vec!["files", "suffix"],
        );
        if self.kind == Kind::Folder {
            return;
        }
        if let Some(props) = self.output_schema() {
            add(
                "document_output",
                "仅用户要求文件输出时使用。save_as 首次保存或另存，自动显示并保持打开新文件。重复 open_file 可能导致文件占用。原文件不覆盖。png 导出画板、合成图或 PowerPoint 单页（指定 slide），pdf 导出整个 Office 文档，均不切换文件。location 可直接用 desktop、documents、pictures、downloads 或 beside（原文件所在目录）。返回实际路径 path 和文件大小 bytes，可在同一次 run_steps 中接续其他工具。",
                props,
                vec!["mode", "stem", "location"],
            );
        }
        if matches!(self.kind, Kind::Illustrator | Kind::Photoshop) {
            if self.can_save() {
                add(
                    "document_save",
                    "保存当前 Illustrator 或 Photoshop 原文件。只保存，不编辑或关闭，读回保存状态。",
                    json!({}),
                    vec![],
                );
            }
            if self.state["view"]["fileOnly"] == true {
                return;
            }
            let ai = self.kind == Kind::Illustrator;
            let mut props = json!({"steps":adobe::live_steps(ai)});
            if self.can_save() {
                props["save"] = json!({"type":"boolean","description":"仅用户明确要求保存当前原文件时设 true。只保存时传 steps=[]，另存或导出不要用此字段。"});
            }
            let mut req = vec!["steps"];
            if self.state["key"] == "empty" {
                props["create"] = json!({"type":"object","properties":{"w":{"type":"integer"},"h":{"type":"integer"}},"required":["w","h"],"additionalProperties":false});
                req.push("create");
            }
            add(
                "canvas_update",
                if ai {
                    "在当前 Illustrator 画板直接批量绘图，若为空应用先用 create 指定宽高（点）。形状指定 fill 或 stroke，路径用 points 数组，新建使用唯一对象名。items 为名称、类型、父级、不透明度、[x,y,w,h]、属性和标识。删除用 delete(uuid)，从最新快照读取，含无名对象。corners 是四角，curved 表示曲线。ids 传多个 uuid，align_ids 按首项对齐，edge 用 left/right/top/bottom/centerX/centerY。space_x/y 按位置等间距排布，gap 是净间距。clip_ids 首项是蒙版。"
                } else {
                    "直接编辑当前 Photoshop 文档。无文档时 create 指定宽高（像素）。唯一图层名。delete(name) 删除指定图层。move_above/below 的 source 是参照层，rotate_canvas 用 90、-90 或 180 度，亮度对比度在 -100 到 100。"
                },
                props,
                req,
            );
        }
        if matches!(self.kind, Kind::Word | Kind::Sheet | Kind::Deck)
            && self.state["draft"] == false
        {
            add(
                "office_save",
                "原位保存当前本地 docx、xlsx、pptx 并核对保存状态和磁盘文件。XLSX 还会读回当前表图片锚点和尺寸，PPTX 按页序自动比对保存前后的页面、关系和图片，报告核对一致的原页，各文档均返回内嵌媒体像素，可结合插图位置回执核对交付。首次保存或另存请用 document_output。",
                json!({}),
                vec![],
            );
        }
        if self.kind == Kind::Deck && self.state["slides"].is_array() {
            add(
                "slide_cards",
                "在指定页自动排列 1 到 16 张可编辑圆角卡片，避开已有对象并检查溢出，必要时缩小字号。labels 为有序文字，columns 为列数。margin、gap 为磅，fill 为底色。",
                json!({"slide":{"type":"integer"},"labels":{"type":"array","items":{"type":"string"}},"columns":{"type":"integer"},"margin":{"type":"number"},"gap":{"type":"number"},"fill":{"type":"string"},"style":typography::params()["additionalProperties"]}),
                vec!["slide", "labels", "columns"],
            );
            add(
                "slide_draw",
                "卡片网格优先使用 slide_cards。在指定页批量新增可编辑文本框和图形，按从底到顶顺序。坐标为页面左上角起的磅数。text 类型需文字，其他图形需 fill 或 stroke (#RRGGBB)，可附带文字和 style。",
                slides::draw_params(),
                vec!["slide", "objects"],
            );
            add(
                "slide_action",
                "blank 省略 slide 在末尾追加空白页，指定 slide 则插到该位置，返回实际新页号 slide。其他操作用 slide 指定已有页（从 1 起），可复制、移动到 to、隐藏、恢复放映，或用 background 和 color=#RRGGBB 设置纯色背景。",
                json!({"action":{"type":"string","enum":["blank","duplicate","move","hide","show","background"]},"color":{"type":"string"},"slide":{"type":"integer","minimum":1},"to":{"type":"integer"}}),
                vec!["action"],
            );
        }
        if self.kind == Kind::Sheet {
            add(
                "sheet_correct",
                "只改已有单元格，changes 按 A1 地址映射。old 必须是当前快照原值或公式字符串，另传 value（文字、数值或布尔）、formula 或 clear=true（只清内容）之一。每批最多 32 格，先核对全部原值。空白格用 sheet_update。",
                json!({"changes":{"type":"object","additionalProperties":{"type":"object","properties":{"old":{"type":"string"},"value":{"type":["string","number","boolean"]},"formula":{"type":"string"},"clear":{"type":"boolean"}},"required":["old"],"additionalProperties":false}}}),
                vec!["changes"],
            );
            add(
                "sheet_format",
                "对当前工作表指定区域执行格式操作，可连续设置插图所需的列宽、行高和底色。row_height 用磅，column_width 默认用 Excel 字符数，也可用 unit=cm 或 pt 给出最小宽度，自动换算，列宽可指定 B1 或 B:B，均返回实际磅数和厘米。A1:Z128 内最多 512 格。",
                json!({"range":{"type":"string"},"action":{"type":"string","enum":["autofit_columns","autofit_rows","row_height","column_width","fill","wrap","nowrap","bold","unbold","italic","unitalic","left","center","right"]},"size":{"type":"number","description":"行高或列宽"},"unit":{"type":"string","enum":["cm","pt","characters"],"description":"仅 column_width 使用"},"color":{"type":"string","description":"fill 使用 #RRGGBB"}}),
                vec!["range", "action"],
            );
        }
        if self.kind == Kind::Word {
            add(
                "word_patch",
                "对第 paragraph 段局部改字，replace 传唯一原文 find 和新文字 text，text 为空串则删除该片段。before 或 after 在段前或段后插入一段 text，保留其余文字。段号从 1 起。",
                json!({"paragraph":{"type":"integer"},"action":{"type":"string","enum":["replace","before","after"]},"find":{"type":"string"},"text":{"type":"string"}}),
                vec!["paragraph", "action", "text"],
            );
            add(
                "word_format",
                "只设置 Word 样式，支持已选文字、全文或指定段落，保留正文，不保存。",
                json!({"scope":{"type":"string","enum":["selection","document","paragraph"]},"paragraph":{"type":"integer"},"style":typography::params()["additionalProperties"]}),
                vec!["scope", "style"],
            );
        }
    }
    pub(in crate::computer) fn matches(&self, obs: &Observation, args: &Value) -> bool {
        self.target == obs.target
            && self.snapshot == obs.snapshot_id
            && args["snapshot_id"].as_u64() == Some(self.snapshot)
    }

    // A successful UI step can advance the driver's snapshot even when it
    // only selected a slide. Keep the original Office state for the COM
    // comparison in apply_with_fields. Never rebind to a different document.
    pub(in crate::computer) fn follows_ui(
        &self, before: u64, target: WindowTarget, after: u64, args: &Value,
    ) -> bool {
        matches!(self.kind, Kind::Deck | Kind::Sheet | Kind::Word)
            && self.target == target
            && self.snapshot == before
            && after > before
            && args["snapshot_id"].as_u64().is_some_and(|s| s == before || s == after)
    }
    #[cfg(test)]
    pub(in crate::computer) async fn apply(self, op: String, args: Value, stop: Arc<AtomicBool>) -> Res<String> {
        self.apply_with_fields(op, args, stop, false).await.map(|(text, _, _)| text)
    }

    pub(in crate::computer) fn continues(&self, target: Option<WindowTarget>, args:&Value) -> bool {
        target==Some(self.target) && args["snapshot_id"].as_u64()==Some(self.snapshot)
    }

    // Keep the original window, snapshot number and sheet. Only a verified
    // Save As may change the expected file in the middle of a batch.
    fn refreshed(mut self, saved_as: Option<&str>, stop: &AtomicBool) -> Option<Self> {
        if !matches!(self.kind, Kind::Deck | Kind::Sheet | Kind::Word)
            || stop.load(Ordering::SeqCst) || active(self.target).ok()? != self.kind
        {
            return None;
        }
        let expected = saved_as.or_else(|| self.state["full"].as_str())?;
        let state = office_state(&document(self.target, self.kind).ok()?, self.kind).ok()?;
        if state["full"].as_str()? != expected || state["sheet"] != self.state["sheet"] {
            return None;
        }
        self.state = state;
        self.office = None;
        Some(self)
    }

    pub(in crate::computer) async fn after_native_edit(self, stop: Arc<AtomicBool>) -> Option<Self> {
        tokio::task::spawn_blocking(move || {
            let _apt = Apartment::enter().ok()?;
            self.refreshed(None, &stop)
        }).await.ok().flatten()
    }

    pub(in crate::computer) async fn apply_with_fields(
        self,
        op: String,
        args: Value,
        stop: Arc<AtomicBool>,
        followed_by_edit: bool,
    ) -> Res<(String, Value, Option<Self>)> {
        let timeout = if op == "image_batch" {
            120
        } else if matches!(
            op.as_str(),
            "document_output" | "document_save" | "office_save"
        ) || args["save"] == true
        {
            60
        } else {
            10
        };
        let job = tokio::task::spawn_blocking(move || -> Res<_> {
            let _apt = Apartment::enter()?;
            let w = self.target;
            let guard = || {
                require(
                    !stop.load(Ordering::SeqCst) && active(w)? == self.kind,
                    "已停止或窗口已变化",
                )
            };
            guard()?;
            if op == "document_output" {
                let (text, fields) = self.output(&args, &stop)?;
                let next = if followed_by_edit && fields["output_verified"] == true {
                    let path = (args["mode"] == "save_as").then(|| fields["path"].as_str()).flatten();
                    self.refreshed(path, &stop)
                } else {
                    None
                };
                return Ok((text, fields, next));
            }
            let mut fields = json!({});
            let mut edit = || -> Res<String> {
                if op == "image_batch" {
                    return self.batch(&args, &stop);
                }
                require(self.kind != Kind::Folder, "文件夹仅支持批量图片处理")?;
                if op == "document_save"
                    && self.can_save()
                    && matches!(self.kind, Kind::Illustrator | Kind::Photoshop)
                {
                    require(
                        args.as_object().is_some_and(|p| p.len() == 1),
                        "原位保存不接受编辑参数",
                    )?;
                    let key = self.state["key"].as_str().ok_or("无文档快照")?;
                    let ai = self.kind == Kind::Illustrator;
                    let out = adobe::live_canvas(
                        w,
                        ai,
                        Some((key, &json!({"steps":[],"save":true}), true)),
                        &stop,
                    )?;
                    guard()?;
                    require(out["saved"] == true, "未能核实保存")?;
                    fields["saved"] = json!(true);
                    let path = adobe::active_path(w, ai)?;
                    require(
                        self.state["full"]
                            .as_str()
                            .is_none_or(|expected| path == Path::new(expected))
                            && local(&path, false),
                        "原文件发生变化，请核对",
                    )?;
                    return Ok(format!(
                        "已原位保存并核对文件 {}，应用确认已保存，未修改画布内容。",
                        path.display()
                    ));
                }
                if op == "canvas_update" && matches!(self.kind, Kind::Illustrator | Kind::Photoshop) {
                    let key = self.state["key"].as_str().ok_or("无画板快照")?;
                    let out = adobe::live_canvas(
                        w,
                        self.kind == Kind::Illustrator,
                        Some((key, &args, self.can_save())),
                        &stop,
                    )?;
                    guard()?;
                    return Ok(format!(
                        "已在当前画板执行 {}，{}。读回结构 {}",
                        out["steps"],
                        if out["saved"] == true {
                            "已核对原文件保存状态"
                        } else {
                            "未执行保存"
                        },
                        out["view"]
                            .to_string()
                            .chars()
                            .take(6500)
                            .collect::<String>()
                    ));
                }
                let doc = document(w, self.kind)?;
                require(
                    office_state(&doc, self.kind)? == self.state,
                    "当前文档或选区已变，先重新观察",
                )?;
                guard()?;
                match op.as_str() {
                    "restore_edit" if self.can_restore() => self.restore(&doc, &stop),
                    "capture_chart" if self.kind == Kind::Sheet => self.chart(&doc, &args),
                    "insert_picture" if matches!(self.kind, Kind::Word | Kind::Deck | Kind::Sheet) => {
                        self.picture(&doc, &args, &stop, false, &mut fields)
                    }
                    "replace_picture" if self.kind == Kind::Deck => {
                        self.picture(&doc, &args, &stop, true, &mut fields)
                    }
                    "slide_cards" if self.kind == Kind::Deck => live_layout::cards(&doc, &args, &stop),
                    "office_save"
                        if self.state["draft"] == false
                            && args.as_object().is_some_and(|a| a.len() == 1) =>
                    {
                        let mut receipt = office_save(&doc, self.kind)?;
                        fields["saved"] = json!(true);
                        if self.kind == Kind::Sheet && let Ok(pictures) = sheet_picture_receipt(&doc) {
                            receipt.push_str(&format!("\n保存后当前工作表图片定位（仅数据，距左上角偏移和尺寸单位为磅）{pictures}"));
                            fields["pictures"] = pictures;
                        }
                        Ok(receipt)
                    }
                    "slide_draw" if self.kind == Kind::Deck && self.state["slides"].is_array() => {
                        slides::draw(&doc, &args, &stop)
                    }
                    "slide_action" if self.kind == Kind::Deck && self.state["slides"].is_array() => {
                        slide_action(&self, &doc, &args, &mut fields)
                    }
                    "sheet_correct" if self.kind == Kind::Sheet => {
                        let (receipt, inverse) = sheet::live_correct(&doc, &args, &stop, false)?;
                        self.remember(inverse);
                        Ok(receipt)
                    }
                    "word_patch" if self.kind == Kind::Word => self.patch(&doc, &args),
                    "sheet_format" if self.kind == Kind::Sheet => sheet::live_format(&doc, &args),
                    "word_format" if self.kind == Kind::Word => word_format(&doc, &args),
                    _ => Err("该操作不适用于当前文档".into()),
                }
            };
            let mut text = edit()?;
            if matches!(op.as_str(),"office_save" | "document_save") && let Some(path) = self.state["full"].as_str() {
                match crate::computer::file_info::details(Path::new(path), false) {
                    Ok(info) => {
                        text.push_str(&format!("\n已读回磁盘文件（仅数据）：{info}"));
                        if let Some(values) = info.as_object() {
                            fields.as_object_mut().unwrap().extend(values.clone());
                        }
                    }
                    Err(e) => text.push_str(&format!("\n文件属性未读到：{e}")),
                }
            }
            // A batch names the original snapshot once. After each successful
            // edit, read its new state in the same COM job. The next operation
            // will recheck this state and window before it can change anything.
            let next = if followed_by_edit { self.refreshed(None, &stop) } else { None };
            Ok((text, fields, next))
        });
        tokio::time::timeout(Duration::from_secs(timeout), job)
            .await
            .map_err(|_| "应用回执超时，先核对结果，不重复执行")?
            .map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_doc(kind: Kind, state: Value) -> LiveDoc {
        LiveDoc {
            target: WindowTarget { pid: 1, id: 2 },
            kind,
            snapshot: 1,
            edits: Default::default(),
            state,
            office: None,
        }
    }

    #[test]
    fn mixed_batch_accepts_only_its_own_window_and_snapshots() {
        let doc = test_doc(Kind::Deck, json!({}));
        let other = WindowTarget { pid: 1, id: 3 };
        let args = json!({"snapshot_id":1});
        assert!(doc.follows_ui(1, doc.target, 2, &args));
        assert!(doc.follows_ui(1, doc.target, 2, &json!({"snapshot_id":2})));
        assert!(!doc.follows_ui(1, other, 2, &args));
        assert!(!doc.follows_ui(2, doc.target, 3, &args));
        assert!(!doc.follows_ui(1, doc.target, 2, &json!({"snapshot_id":8})));
    }

    #[test]
    fn file_tools_are_available_without_a_plan_label() {
        for kind in [
            Kind::Illustrator,
            Kind::Photoshop,
            Kind::Word,
            Kind::Sheet,
            Kind::Deck,
        ] {
            for existing in [false, true] {
                let doc = test_doc(
                    kind,
                    json!({"key":"test","draft":!existing,"view":{"canSave":existing}}),
                );
                let mut tools = json!([]);
                doc.expose(&mut tools);
                let names = tools
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t["function"]["name"].as_str().unwrap())
                    .collect::<Vec<_>>();
                assert!(names.iter().all(|n| LiveDoc::handles(n)));
                assert!(names.contains(&"document_output"));
                assert!(names.contains(&"image_batch"));
                assert_eq!(names.contains(&"replace_picture"), kind == Kind::Deck);
                assert_eq!(names.contains(&"capture_chart"), kind == Kind::Sheet);
                assert_eq!(
                    names.contains(&"insert_picture"),
                    matches!(kind, Kind::Deck | Kind::Word | Kind::Sheet)
                );
                let save = tools.as_array().unwrap().iter().any(|t| {
                    t["function"]["name"] == "office_save"
                        || t["function"]["parameters"]["properties"]
                            .get("save")
                            .is_some()
                });
                assert_eq!(save, existing);
            }
        }
    }

    #[test]
    fn undo_is_scoped_to_session_window_and_sheet() {
        let doc = test_doc(Kind::Sheet, json!({"full":"Revenue.xlsx","sheet":"A"}));
        doc.remember(json!({"changes":{}}));
        assert!(doc.can_restore());
        let mut other = test_doc(Kind::Sheet, doc.state.clone());
        assert!(!other.can_restore());
        other.edits = doc.edits.clone();
        assert!(other.can_restore());
        other.state["sheet"] = json!("B");
        assert!(!other.can_restore());
        other.state = doc.state.clone();
        other.target.id += 1;
        assert!(!other.can_restore());
    }

    #[test]
    #[ignore = "requires a foreground Adobe test document with the synthetic marker"]
    fn native_adobe_draft() {
        let target = WindowTarget {
            pid: std::env::var("FAIRY_TEST_PID").unwrap().parse().unwrap(),
            id: std::env::var("FAIRY_TEST_ROOT").unwrap().parse().unwrap(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let doc = rt
            .block_on(LiveDoc::inspect(target, 7, Default::default(), &stop))
            .expect("not a visible document");
        assert!(matches!(doc.kind, Kind::Illustrator | Kind::Photoshop));
        assert!(doc.state["view"].to_string().contains("Fairy-Live-Test-"));
        let args = json!({"snapshot_id":7,"steps":[{"op":"rect","name":"Fairy-Live-Test-Added","x":85,"y":80,"w":40,"h":30,"fill":"#159945"}]});
        let receipt = rt
            .block_on(doc.apply("canvas_update".into(), args, stop))
            .unwrap();
        assert!(receipt.contains("Fairy-Live-Test-Added"));
    }

    #[test]
    fn live_tools_cannot_publish_a_file() {
        let mut channel = Channel {
            live: true,
            ..Default::default()
        };
        for kind in [
            Kind::Illustrator,
            Kind::Photoshop,
            Kind::Word,
            Kind::Sheet,
            Kind::Deck,
        ] {
            assert!(channel.use_foreground(kind));
            let mut doc = test_doc(kind, json!({"key":"empty"}));
            let mut tools = json!([{"function":{"name":"run_steps"}}]);
            if !matches!(kind, Kind::Illustrator | Kind::Photoshop) {
                let s = Scope {
                    memory: true,
                    kind,
                    id: 2,
                    pid: 1,
                    path: "draft".into(),
                    pdf: false,
                    epoch: 1,
                    adaptive: false,
                    stamp: [0; 32],
                    published: Default::default(),
                };
                assert!(!s.accepts_save(&json!({"save":true})));
                assert!(!s.accepts_save(&json!({"export_pdf":true})));
                assert!(s.accepts_save(&json!({})));
                doc.office = Some((s, String::new()));
                doc.hint(&mut channel);
                channel.expose(&mut tools);
                channel.window_changed();
            }
            doc.expose(&mut tools);
            assert!(tools.as_array().unwrap().len() > 1);
            for field in ["save", "save_as", "export_pdf", "png", "last_copy", "path"] {
                for f in tools.as_array().unwrap() {
                    assert!(
                        f["function"]["parameters"]["properties"]
                            .get(field)
                            .is_none()
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a designated disposable foreground Word draft"]
    fn native_word_draft() {
        let target = WindowTarget {
            pid: std::env::var("FAIRY_TEST_PID").unwrap().parse().unwrap(),
            id: std::env::var("FAIRY_TEST_ROOT").unwrap().parse().unwrap(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut d = rt
            .block_on(LiveDoc::inspect(target, 5, Default::default(), &stop))
            .expect("not a visible document");
        assert!(d.kind == Kind::Word && d.state["draft"] == true);
        assert_eq!(
            d.state["hash"],
            format!(
                "{:x}",
                Sha256::digest("FairyTest-Word\r待排版原文\r".as_bytes())
            )
        );
        let mut c = Channel {
            live: true,
            ..Default::default()
        };
        let _ = d.hint(&mut c);
        assert!(c.direct("word_update"));
        let args = json!({"scope":"document","style":{"font":"黑体","size":18},"snapshot_id":5});
        let result = rt
            .block_on(d.apply("word_format".into(), args, stop))
            .unwrap();
        println!("{result}");
    }
}
