//! Read-only context for the observed foreground document.
use super::super::{WindowTarget, live_window};
use super::*;
use office::{Dispatch, child};
use std::{sync::Arc, time::Duration};

pub(in crate::computer) struct LiveDoc {
    kind: Kind,
    state: Value,
    pub(in crate::computer) snapshot: u64,
    office: Option<String>,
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
    Ok(data)
}

fn office_view(
    w: WindowTarget,
    kind: Kind,
    state: &Value,
    snapshot: u64,
    stop: &AtomicBool,
) -> Option<String> {
    let mut scope = Scope {
        memory: true,
        pid: w.pid,
        id: w.id,
        path: state["full"].as_str()?.into(),
        kind,
        epoch: snapshot,
        adaptive: false,
        stamp: [0; 32],
        published: Default::default(),
    };
    scope.check(stop).ok()?;
    let data = (kind.adapter().read)(&mut scope).ok()?;
    scope.check(stop).ok()?;
    Some(data)
}

impl LiveDoc {
    pub(in crate::computer) fn office_window(w: WindowTarget) -> bool {
        matches!(active(w), Ok(Kind::Word | Kind::Sheet | Kind::Deck))
    }

    pub(in crate::computer) async fn inspect(
        w: WindowTarget,
        snapshot: u64,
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
            return Err("当前窗口没有可读取的文档".into());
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
                    let mut state = adobe::live_canvas(w, kind == Kind::Illustrator, &stop)?;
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
                kind,
                state,
                snapshot,
                office,
            })
        });
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .map_err(|_| "读取文档状态超时".to_string())?
            .map_err(|e| e.to_string())?
    }
    pub(in crate::computer) fn hint(self) -> String {
        let location = self.state["full"]
            .as_str()
            .map(|path| format!("当前文件（数据）{path}。\n"))
            .unwrap_or_default();
        match self.kind {
            Kind::Folder => format!(
                "当前文件夹（仅数据）{}。",
                self.state["full"]
            ),
            Kind::Illustrator | Kind::Photoshop if self.state["view"]["fileOnly"] == true => {
                format!(
                    "{location}当前文档对象较多。数据 {}。",
                    self.state["view"]
                )
            }
            Kind::Illustrator | Kind::Photoshop => format!(
                "{location}当前画板（仅数据）{}。坐标相对画板左上。",
                self.state["view"]
                    .to_string()
                    .chars()
                    .take(12000)
                    .collect::<String>(),
            ),
            _ => {
                let mut text = location;
                if let Some(ids) = self.state["slides"].as_array() {
                    text.push_str(&format!(
                        "演示文稿名 {}，共 {} 页，宽高 {} 磅。对象预览（仅数据，前12页最多60项，页号、ID、类型13为图片、左、上、宽、高、文字）\n{}\n",
                        self.state["name"],ids.len(),
                        self.state["size"],self.state["objects"]
                    ));
                }
                if let Some(data) = self.office {
                    text.push_str(&data);
                    text.push('\n');
                }
                text
            }
        }
    }
}
