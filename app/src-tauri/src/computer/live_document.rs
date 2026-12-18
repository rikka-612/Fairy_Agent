//! Native actions on the *observed* foreground document, including drafts.
//! Never accept a PID, file path, method name or script from the model.
use super::super::{WindowTarget, live_window};
use super::*;
use office::{Dispatch, child};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub(in crate::computer) struct LiveDoc {
    target: WindowTarget,
    kind: Kind,
    state: Value,
    snapshot: u64,
    office: Option<(Scope, String)>,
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
        stop: &Arc<AtomicBool>,
    ) -> Option<Self> {
        let kind = active(w).ok()?;
        if !matches!(
            kind,
            Kind::Word | Kind::Sheet | Kind::Deck | Kind::Illustrator | Kind::Photoshop
        ) {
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
                Kind::Illustrator | Kind::Photoshop => {
                    adobe::live_canvas(w, kind == Kind::Illustrator, None, &stop)?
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
                office,
            })
        });
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .ok()?
            .ok()?
            .ok()
    }
    pub(in crate::computer) fn hint(&mut self, channel: &mut Channel) -> String {
        match self.kind {
            Kind::Illustrator | Kind::Photoshop => format!(
                "当前画板（仅数据）{}。画完留在当前窗口展示，不保存、不导出、不关闭。请直接用 canvas_update 批量绘制，坐标相对画板左上。不要用字母快捷键、菜单和模拟拖动来画图。",
                self.state["view"]
                    .to_string()
                    .chars()
                    .take(3500)
                    .collect::<String>()
            ),
            _ => {
                let mut text = String::new();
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
    pub(in crate::computer) fn expose(&self, tools: &mut Value) {
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        let mut add = |name: &str, help: &str, mut props: Value, mut required: Vec<&str>| {
            props["snapshot_id"] = json!({"type":"integer","description":"当前快照编号"});
            required.push("snapshot_id");
            list.push(json!({"type":"function","function":{"name":name,"description":help,"parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}}}));
        };
        if matches!(self.kind, Kind::Illustrator | Kind::Photoshop) {
            let ai = self.kind == Kind::Illustrator;
            let mut props = json!({"steps":adobe::params(ai)["properties"]["steps"]});
            let mut req = vec!["steps"];
            if self.state["key"] == "empty" {
                props["create"] = json!({"type":"object","properties":{"w":{"type":"integer"},"h":{"type":"integer"}},"required":["w","h"],"additionalProperties":false});
                req.push("create");
            }
            add(
                "canvas_update",
                if ai {
                    "在当前 Illustrator 画板直接批量绘图，若为空应用先用 create 指定宽高（点）。形状指定 fill 或 stroke，路径用 points 数组，唯一对象名。不保存。"
                } else {
                    "直接编辑当前 Photoshop 文档。无文档时 create 指定宽高（像素）。唯一图层名。不保存。"
                },
                props,
                req,
            );
        }
        if self.kind == Kind::Word {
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
            if op == "canvas_update" && matches!(self.kind, Kind::Illustrator | Kind::Photoshop) {
                let key = self.state["key"].as_str().ok_or("无画板快照")?;
                let out = adobe::live_canvas(
                    w,
                    self.kind == Kind::Illustrator,
                    Some((key, &args)),
                    &stop,
                )?;
                guard()?;
                return Ok(format!(
                    "已在当前画板执行 {}，画面保留在前台，未执行保存。读回结构 {}",
                    out["steps"],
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
                "word_format" if self.kind == Kind::Word => word_format(&doc, &args),
                _ => Err("该操作不适用于当前文档".into()),
            }
        });
        tokio::time::timeout(Duration::from_secs(10), job)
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
            state,
            office: None,
        }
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
            .block_on(LiveDoc::inspect(target, 7, &stop))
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
            .block_on(LiveDoc::inspect(target, 5, &stop))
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
