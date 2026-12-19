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
    file_requested: bool,
    file_quote: String,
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
    Ok(format!("已核对保存状态和原文件 {}", doc.text("Name")?))
}

fn slide_action(live: &LiveDoc, doc: &Dispatch, args: &Value) -> Res<String> {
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
        let i = args["slide"]
            .as_i64()
            .filter(|i| (1..=i64::from(n) + 1).contains(i))
            .ok_or("新页位置无效")? as i32;
        let new = slides.result("Add", vec![i.into(), 12i32.into()])?;
        require(
            slides.int("Count")? == n + 1 && new.int("SlideIndex")? == i,
            "新页未确认",
        )?;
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

// Check the complete batch before sending its first key. Use the same step
// decoder as the driver, including aliases and both supported argument shapes.
fn check_input(kind: Kind, file_requested: bool, name: &str, args: &Value) -> Res<()> {
    let canvas = matches!(kind, Kind::Illustrator | Kind::Photoshop);
    if !canvas && !matches!(kind, Kind::Word | Kind::Sheet | Kind::Deck) {
        return Ok(());
    }
    let mut selected_all = false;
    let mut check = |op: &str, p: &serde_json::Map<String, Value>| -> Res<()> {
        match op {
            "send_hotkey" | "hotkey" | "press_key" => {
                let keys = p.get("keys").and_then(Value::as_array);
                let key = keys
                    .and_then(|v| v.last())
                    .or_else(|| p.get("key"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let mods = keys
                    .map(|v| &v[..v.len().saturating_sub(1)])
                    .or_else(|| {
                        p.get("modifiers")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                    })
                    .unwrap_or_default();
                let ctrl = mods.iter().filter_map(Value::as_str).any(|m| {
                    matches!(
                        m.to_ascii_lowercase().as_str(),
                        "ctrl" | "control" | "mod" | "cmd" | "command"
                    )
                });
                require(
                    file_requested || !(ctrl && key == "s" || key == "f12" && !canvas),
                    "用户未要求保存。留在当前文档展示结果，不要发送保存快捷键。",
                )?;
                require(
                    !(canvas
                        && mods.is_empty()
                        && key.len() == 1
                        && key.as_bytes()[0].is_ascii_alphabetic()),
                    "绘图快捷键可能落入输入法。请重新观察，使用 canvas_update 直接编辑。",
                )?;
                selected_all = ctrl && key == "a";
            }
            "type_text" if kind == Kind::Word => {
                require(
                    !selected_all && p.get("replace") != Some(&Value::Bool(true)),
                    "不要用全选输入覆盖 Word 正文。排版请用 word_format，改正文请按范围使用 word_update。",
                )?;
            }
            _ => selected_all = false,
        }
        Ok(())
    };
    if name == "run_steps" {
        for mut step in args["steps"].as_array().into_iter().flatten().cloned() {
            if let Some((op, params)) = super::super::actions::step_tool_and_params(&mut step)? {
                check(&op, params)?;
            }
        }
    } else if let Some(p) = args.as_object() {
        check(name, p)?;
    }
    Ok(())
}

impl LiveDoc {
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

    pub(in crate::computer) fn input_error(
        target: WindowTarget,
        file_requested: bool,
        name: &str,
        args: &Value,
    ) -> Option<String> {
        if !matches!(name, "run_steps" | "send_hotkey" | "type_text") {
            return None;
        }
        check_input(active(target).ok()?, file_requested, name, args).err()
    }

    pub(in crate::computer) async fn inspect(
        w: WindowTarget,
        snapshot: u64,
        file_quote: &str,
        edits: super::super::SharedEdits,
        stop: &Arc<AtomicBool>,
    ) -> Option<Self> {
        let file_requested = !file_quote.is_empty();
        let file_quote = file_quote.to_owned();
        let kind = active(w).ok()?;
        if !matches!(
            kind,
            Kind::Word | Kind::Sheet | Kind::Deck | Kind::Illustrator | Kind::Photoshop
        ) && !(kind == Kind::Folder && file_requested)
        {
            return None;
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
                    if file_requested
                        && let Ok(path) = adobe::active_path(w, kind == Kind::Illustrator)
                    {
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
                file_requested,
                file_quote,
                edits,
                office,
            })
        });
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .ok()?
            .ok()?
            .ok()
    }
    // Only the native reader's data can serve as proof, never its usage hints.
    pub(in crate::computer) fn facts(&self) -> Option<String> {
        if self.office.is_some() || self.state["objects"].is_array() {
            return Some(format!(
                "{}\n{}",
                self.state["objects"],
                self.office
                    .as_ref()
                    .and_then(|(_, data)| data.split_once('\n').map(|(_, body)| body))
                    .unwrap_or("")
            ));
        }
        self.state
            .get("view")
            .map(|v| v.to_string().chars().take(12000).collect())
    }
    pub(in crate::computer) fn hint(&mut self, channel: &mut Channel) -> String {
        match self.kind {
            Kind::Folder => format!(
                "当前文件夹（仅数据）{}。可用 image_batch 直接批量处理该目录的图片。",
                self.state["full"]
            ),
            Kind::Illustrator | Kind::Photoshop if self.state["view"]["fileOnly"] == true => {
                format!(
                    "当前文档对象较多，仅提供文件操作。数据 {}。原位保存用 document_save，首次保存或另存用 document_output。",
                    self.state["view"]
                )
            }
            Kind::Illustrator | Kind::Photoshop => format!(
                "当前画板（仅数据）{}。{}请直接用 canvas_update 批量绘制，坐标相对画板左上。不要用字母快捷键、菜单和模拟拖动来画图。",
                self.state["view"]
                    .to_string()
                    .chars()
                    .take(12000)
                    .collect::<String>(),
                if self.file_requested {
                    "仅按用户原话执行文件操作。canSave 为 true 时单独原位保存直接使用 document_save，无需编辑。首次保存、另存或导出用 document_output。"
                } else {
                    "留在当前窗口展示，不保存、不导出、不关闭。"
                }
            ),
            _ => {
                let mut text = String::new();
                if self.edits.lock().is_ok_and(|log| log.chart.is_some()) {
                    text.push_str("当前会话已有 Excel 图表可用 insert_picture 插入。");
                }
                if self.can_restore() {
                    text.push_str("若要求撤销 Fairy 的修改，使用 restore_edit，避免撤销用户输入。");
                }
                if let Some(ids) = self.state["slides"].as_array() {
                    text.push_str(&format!(
                        "演示文稿共 {} 页，宽高 {} 磅。卡片排版直接用 slide_cards 自动避让已有对象并检查文字溢出。对象预览（仅数据，前12页最多60项，页号、ID、类型13为图片、左、上、宽、高、文字）\n{}\n",
                        ids.len(),
                        self.state["size"],self.state["objects"]
                    ));
                }
                if self.file_requested {
                    text.push_str(
                        "批量处理同目录图片直接用 image_batch，无需查路径。原位保存用 office_save，首次保存、另存或导出 PDF 用 document_output。",
                    );
                }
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
        self.file_requested && self.state["view"]["canSave"] == true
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
        if matches!(self.kind, Kind::Word | Kind::Deck) {
            let mut props = json!({"source":{"type":"string","description":"chart 或与文档同目录的图片文件名"},"width":{"type":"number"},"index":{"type":"integer"},"remove_background":{"type":"integer","description":"可选，去除与边界连通的纯色背景，容差 0 到 100，建议 20"}});
            let mut req = vec!["source", "index", "width"];
            if self.kind == Kind::Deck {
                add(
                    "replace_picture",
                    "按第 index 页对象预览中的 picture_id 更换普通图片。沿用原位置、宽高和层级，可能拉伸，不保留动画和特效。",
                    json!({"index":{"type":"integer"},"picture_id":{"type":"integer"},"source":props["source"],"remove_background":props["remove_background"]}),
                    vec!["index", "picture_id", "source"],
                );
                props["left"] = json!({"type":"number"});
                props["top"] = json!({"type":"number"});
                req.extend(["left", "top"]);
            }
            add(
                "insert_picture",
                "嵌入图片并等比缩放，单位磅。Word 插在第 index 段后，PPT 插到第 index 页指定 left、top。source=chart 使用当前会话最近捕获的 Excel 图表。",
                props,
                req,
            );
        }
        if self.file_requested {
            add(
                "image_batch",
                "批量将当前已保存文档同目录或当前资源管理器文件夹的 PNG/JPEG/WebP 按原名加后缀输出 PNG，保留原图。width 为像素宽度，等比缩放。remove_background 是纯色抠图容差 0 到 100，省略则保留背景。",
                json!({"files":{"type":"array","items":{"type":"string"}},"suffix":{"type":"string"},"width":{"type":"integer"},"remove_background":{"type":"integer"}}),
                vec!["files", "suffix"],
            );
        }
        if self.kind == Kind::Folder {
            return;
        }
        if let Some(props) = self.output_schema() {
            add(
                "document_output",
                "仅用户要求文件输出时使用。save_as 首次保存或另存并切换到新文件，原文件不覆盖。png 导出画板或合成图，pdf 导出整个 Office 文档，均不切换文件。beside 为原文件所在目录。只输出当前状态，先完成编辑并重新观察。",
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
            && self.file_requested
            && self.state["draft"] == false
        {
            add(
                "office_save",
                "仅在用户明确要求原位保存时保存当前本地 docx、xlsx、pptx 并核对。首次保存或另存请用 document_output。",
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
                "按从 1 开始的页号插入空白页 blank、复制、移动、隐藏或恢复放映。move 的 to 是最终页号。",
                json!({"action":{"type":"string","enum":["blank","duplicate","move","hide","show"]},"slide":{"type":"integer"},"to":{"type":"integer"}}),
                vec!["action", "slide"],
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
                "对当前工作表指定区域执行格式操作，允许已有数据。A1:Z128 内最多 512 格。",
                json!({"range":{"type":"string"},"action":{"type":"string","enum":["autofit_columns","autofit_rows","wrap","nowrap","bold","unbold","italic","unitalic","left","center","right"]}}),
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
    pub(in crate::computer) async fn apply(
        self,
        op: String,
        args: Value,
        stop: Arc<AtomicBool>,
    ) -> Res<String> {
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
            if op == "image_batch" {
                return self.batch(&args, &stop);
            }
            require(self.kind != Kind::Folder, "文件夹仅支持批量图片处理")?;
            if op == "document_output" {
                return self.output(&args, &stop);
            }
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
                "insert_picture" if matches!(self.kind, Kind::Word | Kind::Deck) => {
                    self.picture(&doc, &args, &stop, false)
                }
                "replace_picture" if self.kind == Kind::Deck => {
                    self.picture(&doc, &args, &stop, true)
                }
                "slide_cards" if self.kind == Kind::Deck => live_layout::cards(&doc, &args, &stop),
                "office_save"
                    if self.file_requested
                        && self.state["draft"] == false
                        && args.as_object().is_some_and(|a| a.len() == 1) =>
                {
                    office_save(&doc, self.kind)
                }
                "slide_draw" if self.kind == Kind::Deck && self.state["slides"].is_array() => {
                    slides::draw(&doc, &args, &stop)
                }
                "slide_action" if self.kind == Kind::Deck && self.state["slides"].is_array() => {
                    slide_action(&self, &doc, &args)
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
            file_requested: false,
            file_quote: String::new(),
            edits: Default::default(),
            state,
            office: None,
        }
    }

    #[test]
    fn save_tools_require_file_request_and_existing_document() {
        for kind in [
            Kind::Illustrator,
            Kind::Photoshop,
            Kind::Word,
            Kind::Sheet,
            Kind::Deck,
        ] {
            for requested in [false, true] {
                for existing in [false, true] {
                    let mut doc = test_doc(
                        kind,
                        json!({"key":"test","draft":!existing,"view":{"canSave":existing}}),
                    );
                    doc.file_requested = requested;
                    let mut tools = json!([]);
                    doc.expose(&mut tools);
                    let names = tools
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t["function"]["name"].as_str().unwrap())
                        .collect::<Vec<_>>();
                    assert!(names.iter().all(|n| LiveDoc::handles(n)));
                    assert_eq!(names.contains(&"document_output"), requested);
                    assert_eq!(names.contains(&"image_batch"), requested);
                    assert_eq!(names.contains(&"replace_picture"), kind == Kind::Deck);
                    assert_eq!(names.contains(&"capture_chart"), kind == Kind::Sheet);
                    assert_eq!(
                        names.contains(&"insert_picture"),
                        matches!(kind, Kind::Deck | Kind::Word)
                    );
                    let save = tools.as_array().unwrap().iter().any(|t| {
                        t["function"]["name"] == "office_save"
                            || t["function"]["parameters"]["properties"]
                                .get("save")
                                .is_some()
                    });
                    assert_eq!(save, requested && existing);
                }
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
    fn document_input_checks_precede_batch_execution() {
        for letter in ["o", "L", "f"] {
            let batch = json!({"steps":[{"tool":"press_key","args":{"key":letter}}]});
            assert!(check_input(Kind::Illustrator, false, "run_steps", &batch).is_err());
            assert!(
                check_input(
                    Kind::Photoshop,
                    false,
                    "send_hotkey",
                    &json!({"key":letter})
                )
                .is_err()
            );
        }
        let save = json!({"steps":[{"hotkey":{"keys":["ctrl","shift","s"]}}]});
        assert!(check_input(Kind::Illustrator, false, "run_steps", &save).is_err());
        assert!(check_input(Kind::Illustrator, true, "run_steps", &save).is_ok());
        let replace = json!({"steps":[{"send_hotkey":{"key":"a","modifiers":["mod"]}},{"type_text":{"text":"x"}}]});
        assert!(check_input(Kind::Word, false, "run_steps", &replace).is_err());
        assert!(check_input(Kind::Word, false, "type_text", &json!({"replace":true})).is_err());
        assert!(check_input(Kind::Word, false, "type_text", &json!({"text":"a"})).is_ok());
        assert!(
            check_input(
                Kind::Illustrator,
                false,
                "send_hotkey",
                &json!({"key":"n","modifiers":["ctrl"]})
            )
            .is_ok()
        );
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
            .block_on(LiveDoc::inspect(target, 7, "", Default::default(), &stop))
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
            .block_on(LiveDoc::inspect(target, 5, "", Default::default(), &stop))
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
