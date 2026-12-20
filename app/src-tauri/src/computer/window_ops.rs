//! Opt-in Windows action adapters. Each capability is minted by the host for
//! an already open object. Paths, COM methods and macros are not model inputs.
use super::Observation;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{Foundation::HWND, System::Com::*, UI::WindowsAndMessaging::*},
    core::{Interface, PCWSTR, w},
};
#[path = "adobe.rs"]
mod adobe;
pub(super) use adobe::Published;
#[path = "cad_ops.rs"]
mod cad;
#[path = "document_ops.rs"]
mod document;
#[path = "editor_ops.rs"]
pub(super) mod editor;
#[path = "folder_ops.rs"]
mod folder;
#[path = "live_dialog.rs"]
pub(super) mod dialog;
#[path = "form_ops.rs"]
mod form;
#[path = "office.rs"]
mod office;
#[path = "live_document.rs"]
mod live_document;
pub(super) use live_document::LiveDoc;
#[path = "pdf_ops.rs"]
mod pdf;
#[path = "app_registry.rs"]
mod registry;
#[path = "sheet_ops.rs"]
mod sheet;
#[path = "slide_ops.rs"]
mod slides;
#[path = "type_ops.rs"]
mod typography;
#[path = "word_ops.rs"]
mod word;

pub(super) fn enabled() -> bool {
    std::env::var("FAIRY_COMPUTER_APP_TOOLS").as_deref() == Ok("1")
}
type Res<T> = Result<T, String>;
fn err(e: windows::core::Error) -> String {
    format!("应用未接受该请求 ({:?})", e.code())
}
fn require(ok: bool, msg: &str) -> Res<()> {
    if ok { Ok(()) } else { Err(msg.into()) }
}
fn local(p: &Path, folder: bool) -> bool {
    use std::{
        os::windows::fs::MetadataExt,
        path::{Component, Prefix},
    };
    matches!(p.components().next(),Some(Component::Prefix(c)) if matches!(c.kind(),Prefix::Disk(_)))
        && p.components().all(|c| match c {
            Component::Normal(v) => !v.to_string_lossy().contains(':'),
            Component::ParentDir => false,
            _ => true,
        })
        && p.ancestors().all(|v| {
            v.symlink_metadata().is_ok_and(|m| {
                (m.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000)) == 0
                    && (v != p || (if folder { m.is_dir() } else { m.is_file() }))
            })
        })
}
struct Apartment;
impl Apartment {
    fn enter() -> Res<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(err)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Illustrator,
    Photoshop,
    Folder,
    Sheet,
    Document,
    Deck,
    Word,
    Drawing,
    Model,
    Pdf,
}
/// Resolve only the host's approved foreground HWND. No Recent list, paths
/// from titles or model-supplied filenames. Adapters recheck the binding.
pub(super) fn live_object(w: super::WindowTarget, expected_app: &str) -> Option<PathBuf> {
    use office::{Dispatch, child};
    if !super::live_window::visible(w) {
        return None;
    }
    let h = HWND(w.id as *mut _);
    let exe = super::platform::exe_name(w.pid.try_into().ok()?)?;
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut class) }.max(0) as usize;
    let kind = registry::foreground_kind(&exe, &String::from_utf16_lossy(&class[..n]))?;
    let _apt = Apartment::enter().ok()?;
    let resolve = || -> Res<PathBuf> {
        let doc = match kind {
            Kind::Folder => return folder::location(w.id),
            Kind::Illustrator | Kind::Photoshop => {
                return adobe::active_path(w, kind == Kind::Illustrator);
            }
            Kind::Word => {
                let pane = child(child(child(h, w!("_WwF"))?, w!("_WwB"))?, w!("_WwG"))?;
                Dispatch::native(pane)?.obj("Document")?
            }
            Kind::Sheet => {
                let pane = child(child(h, w!("XLDESK"))?, w!("EXCEL7"))?;
                Dispatch::native(pane)?.obj("ActiveSheet")?.obj("Parent")?
            }
            Kind::Deck => Dispatch::foreground_deck(w)?,
            _ => return Err("当前应用需要另行指定文件".into()),
        };
        Ok(PathBuf::from(doc.text("FullName")?))
    };
    let path = resolve().ok()?;
    (local(&path, kind == Kind::Folder)
        && registry::find(&exe, &path, false) == Some(kind)
        && registry::find(expected_app, &path, false) == Some(kind)
        && super::live_window::visible(w))
    .then_some(path)
}

#[derive(Clone)]
struct Scope {
    // Only a foreground Office document can mint an in-memory scope. Its
    // FullName is an identity token, never a file to open or write.
    memory: bool,
    pid: i64,
    id: i64,
    path: PathBuf,
    kind: Kind,
    epoch: u64,
    pdf: bool,
    adaptive: bool,
    stamp: [u8; 32],
    published: Published,
}
impl Scope {
    fn accepts_save(&self, plan: &Value) -> bool {
        if self.memory {
            plan.get("save").is_none() && plan.get("export_pdf").is_none()
        } else {
            plan["save"] == true
        }
    }
    fn params(&self) -> Value {
        let mut schema = self.kind.params();
        if self.memory {
            if let Some(p) = schema["properties"].as_object_mut() {
                p.remove("save");
                p.remove("export_pdf");
            }
            if let Some(r) = schema["required"].as_array_mut() {
                r.retain(|k| k != "save" && k != "export_pdf");
            }
        }
        schema
    }
    fn help(&self) -> &'static str {
        if !self.memory { return self.kind.adapter().help; }
        match self.kind {
            Kind::Word => "编辑前台 Word，不保存。paragraphs 按从 1 开始的段号写入正文，可从末段的下一号连续追加多段，cells 用表.行.列，equations 按段号插入 UnicodeMath 公式，inline_math 用 find 和 formula，styles 设置段落样式。纯排版优先 word_format，禁止把样式值写入正文。",
            Kind::Sheet => "编辑前台 Excel，不保存。只写空白单元格，A1:Z128 内用 values 和 formulas，区间公式只填首行，支持同批设置格式和图表。",
            Kind::Deck => "编辑前台 PowerPoint，不保存。replace 按页号.图形号替换指定文本框，append 追加含 title 和 body 的页面，format 设置文字属性。",
            _ => unreachable!("in-memory scopes are only issued for Office"),
        }
    }
    // Only in-place, versioned document readers can publish a preview.
    // No extra access to script engines, file listings or export-only views.
    fn previewable(&self) -> bool {
        !self.kind.adapter().read_only
            && !matches!(
                self.kind,
                Kind::Folder | Kind::Illustrator | Kind::Photoshop
            )
            && self.stamp != [0; 32]
    }
    fn source(&self, facts: &str) -> Option<super::live_opening::Source> {
        if !self.previewable()
            || facts.is_empty()
            || facts.len() > 5600
            || super::observer::sensitive(facts)
        {
            return None;
        }
        let mut sha = Sha256::new();
        sha.update(self.pid.to_le_bytes());
        sha.update(self.id.to_le_bytes());
        sha.update(self.stamp);
        sha.update(self.path.as_os_str().as_encoded_bytes());
        sha.update(Sha256::digest(facts.as_bytes()));
        let k = self.kind;
        Some(super::live_opening::Source {
            pid: self.pid,
            window: self.id,
            digest: format!("{:x}", sha.finalize()),
            name: k.tool().to_string(),
            declaration: json!({"parameters":self.params(),"help":self.help()}),
            facts: facts.to_string(),
            at: std::time::Instant::now(),
        })
    }
    fn window(&self) -> HWND {
        HWND(self.id as *mut _)
    }
    fn check(&self, stop: &AtomicBool) -> Res<()> {
        require(!stop.load(Ordering::SeqCst), "操作已取消")?;
        let mut pid = 0;
        let ok = unsafe {
            let h = self.window();
            let mut class = [0u16; 128];
            let n = GetClassNameW(h, &mut class);
            let name = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            GetWindowThreadProcessId(h, Some(&mut pid)) != 0
                && i64::from(pid) == self.pid
                && IsWindowVisible(h).as_bool()
                && self.kind.adapter().window(&name)
        };
        require(
            ok && if self.memory {
                let w = super::WindowTarget { pid: self.pid, id: self.id };
                matches!(self.kind, Kind::Word | Kind::Sheet | Kind::Deck)
                    && super::live_window::visible(w) && super::live_window::active(w) == w
            } else { local(&self.path, self.kind == Kind::Folder) },
            "窗口或对象已改变，请重新观察",
        )
    }
}
#[derive(Default)]
pub(super) struct Channel {
    pub(super) live: bool,
    pub(super) parallel: bool,
    pub(super) source: Option<super::live_opening::Source>,
    pub(super) published: Published,
    pub(super) adaptive: bool,
    pub(super) inspection: bool,
    pub(super) edit: editor::Books,
    form: Option<form::Snapshot>,
    bound: Vec<(i64, i64, PathBuf)>,
    view: Option<Scope>,
    read_evidence: std::collections::VecDeque<String>,
    attempts: u32,
    verified: u32,
    probe: Option<std::sync::mpsc::Receiver<Res<(Scope, String)>>>,
    started: u32,
    joined: u32,
    ready: u32,
    routing: bool,
    goal: String,
}
impl Channel {
    fn use_foreground(&self, kind: Kind) -> bool {
        self.live && !self.inspection && matches!(kind, Kind::Illustrator | Kind::Photoshop | Kind::Word | Kind::Sheet | Kind::Deck)
    }
    pub(super) fn routed(&mut self, goal: &str) {
        self.routing = true;
        self.goal = goal.to_owned();
    }
    pub(super) fn expose(&self, tools: &mut Value) {
        if !self.routing {
            return;
        }
        if self.adaptive {
            self.edit.expose(tools);
            if self.form.is_some() {
                form::expose(tools);
            }
        }
        let Some(v) = self.view.as_ref() else {
            return;
        };
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        if !list.iter().any(|t| t["function"]["name"] == "run_steps") {
            return;
        }
        let kind = v.kind;
        if kind == Kind::Folder
            && self.adaptive
            && !list
                .iter()
                .any(|t| t["function"]["name"] == "folder_organize")
        {
            list.push(json!({"type":"function","function":{"name":"folder_organize",
                "description":"在当前目录按 rename 的旧名到新名映射批量重命名原文件，保持扩展名不变，禁止覆盖和移动。只有明确要求改原名时使用。",
                "parameters":{"type":"object","properties":{"rename":{"type":"object","additionalProperties":{"type":"string"}}},"required":["rename"],"additionalProperties":false}}}));
        }
        if list.iter().any(|t| t["function"]["name"] == kind.tool()) {
            return;
        }
        list.push(json!({"type":"function","function":{"name":kind.tool(),
            "description":if v.memory { v.help().to_owned() } else { format!("{} 仅按用户授权在最近观察窗口执行。示例参数 {}", v.help(),kind.example()) },
            "parameters":v.params()}}));
    }
    // Successful in-memory Office mutations include an independent read
    // of the requested values. This certifies the edit, never a file save.
    pub(super) fn verifies_edit(&self, name: &str) -> bool {
        self.direct(name) && self.view.as_ref().is_some_and(|v| v.memory && !v.kind.adapter().read_only)
    }
    pub(super) fn direct(&self, name: &str) -> bool {
        self.routing
            && self.view.as_ref().is_some_and(|s| {
                s.kind.tool() == name
                    || (self.adaptive && s.kind == Kind::Folder && name == "folder_organize")
            })
    }
    // The host mints capabilities. Tool data never supplies a PID, path or function name.
    pub(super) fn batch(&self, name: &str, args: &Value) -> Value {
        if self.direct(name) {
            // snapshot_id belongs to the envelope checked by apply(), not
            // to the adapter's cell, slide or paragraph mutation payload.
            let mut params = args.clone();
            let snapshot = params.as_object_mut().and_then(|m|m.remove("snapshot_id"));
            let mut batch = json!({"steps":[{(name):params}]});
            if let Some(id) = snapshot { batch["snapshot_id"] = id; }
            batch
        } else {
            args.clone()
        }
    }
    pub(super) fn after(&mut self, name: &str, ok: bool, current: Option<(i64, i64, u64)>) {
        if !ok
            || (!super::progress::read_only(name) && !registry::reserved(name) && name != "finish")
        {
            self.source = None;
        }
        if !(ok
            && (name == "observe"
                || self.view.as_ref().is_some_and(|s| s.kind.adapter().read_only && s.kind.tool() == name)
                || self.routing
                    && matches!(
                        name,
                        "note"
                            | "list_windows"
                            | "browser_read_text"
                            | "browser_observe"
                            | "browser_open_url"
                    )))
        {
            // A file lookup (including a missing destination) says nothing
            // about the observed Office document. Keep its tool tied to the
            // exact live snapshot. apply() still consumes and rechecks it.
            let bound = self.view.take().filter(|v| {
                v.memory && current == Some((v.pid, v.id, v.epoch))
            });
            self.clear();
            self.view = bound;
        }
        self.probe = None;
    }
    fn read(mut scope: Scope, stop: &AtomicBool) -> Res<(Scope, String)> {
        let _apt = Apartment::enter()?;
        scope.check(stop)?;
        let text = (scope.kind.adapter().read)(&mut scope)?;
        scope.check(stop)?;
        Ok((scope, text))
    }
    // Launch only a read, in parallel with the driver's UI tree acquisition.
    // The two channels meet at describe(). Writes always re-read the live state.
    pub(super) fn start(
        &mut self,
        name: &str,
        pid: Option<i64>,
        stop: &std::sync::Arc<AtomicBool>,
    ) {
        if !self.routing || stop.load(Ordering::SeqCst) {
            return;
        }
        self.clear();
        self.probe = None;
        let matching = |k: &str| name.trim().trim_end_matches(".exe").eq_ignore_ascii_case(k);
        if self.adaptive && (matching("code") || matching("Visual Studio Code")) {
            self.edit.start(&self.bound, pid, stop);
            return;
        }
        let mut pins = self
            .bound
            .iter()
            .filter(|(p, _, _)| pid.is_none_or(|id| *p == id));
        let Some((p, id, path)) = pins.next() else {
            return;
        };
        if pins.next().is_some() {
            return;
        }
        let Some(kind) = registry::find(name, path, pid.is_some()) else {
            return;
        };
        if self.use_foreground(kind) { return; }
        let mut proc = *p;
        if proc == 0 {
            let mut live = 0;
            unsafe {
                GetWindowThreadProcessId(HWND(*id as *mut _), Some(&mut live));
            }
            proc = live as i64;
        }
        if proc <= 0 {
            return;
        }
        let s = Scope {
            memory: false,
            pid: proc,
            id: *id,
            path: path.clone(),
            kind,
            epoch: 0,
            stamp: [0; 32],
            published: self.published.clone(),
            pdf: self.pdf_allowed(path),
            adaptive: self.adaptive,
        };
        let stop = stop.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = tx.send(Self::read(s, &stop));
        });
        self.probe = Some(rx);
        self.started += 1;
    }
    fn pdf_allowed(&self, path: &Path) -> bool {
        // The destination is always derived from the bound deck, never from
        // model output. can_export also requires that it does not yet exist.
        if !self.routing {
            return false;
        }
        let pdf = path.with_extension("pdf");
        let Some(file) = pdf.to_str() else { return false };
        self.goal.split(['。', '！', '？', '\n', ';', '；']).any(|part| {
            let text = part.to_lowercase();
            if !text.contains("pdf") || ["不要", "不用", "不需要", "无需", "不能", "禁止", "别", "勿", "not ", "don't", "never "]
                .iter().any(|word| text.contains(word)) {
                return false;
            }
            let exact = part.match_indices(file).any(|(start,_)| {
                let end = start + file.len();
                part[..start].chars().next_back().is_none_or(|c| c.is_whitespace() || "\"“'：:".contains(c))
                    && part[end..].chars().next().is_none_or(|c| c.is_whitespace() || "\"”',，。".contains(c))
            });
            let sibling = ["同名", "same name", "same filename", "same base name"].iter().any(|s| text.contains(s))
                && ["导出", "另存", "保存为", "export", "save"].iter().any(|s| text.contains(s))
                && !text.contains(".pdf") && !text.contains(['/', '\\']);
            exact || sibling
        })
    }

    /// When a UIA provider times out, a successful, independently bound
    /// read-only adapter can still describe the document. This observation
    /// supplies no GUI IDs, screenshot, keyboard focus or driver snapshot.
    pub(super) fn read_fallback(
        &mut self,
        target: super::WindowTarget,
        name: &str,
        stop: &AtomicBool,
        error: String,
    ) -> Res<Observation> {
        if !self.adaptive
            || super::platform::checked_pin(target.pid, target.id) != Some(target)
            || !self.bound.iter().any(|(p, h, path)| {
                (*p == 0 || *p == target.pid)
                    && *h == target.id
                    && registry::find(name, path, false).is_some_and(|k| k.adapter().read_only)
            })
        {
            return Err(error);
        }
        let rx = self.probe.take().ok_or_else(|| error.clone())?;
        let (scope, note) = rx
            .recv_timeout(std::time::Duration::from_secs(4))
            .map_err(|_| error.clone())?
            .map_err(|e| format!("界面读取失败，文档读取也不可用。{e}"))?;
        require(
            scope.kind.adapter().read_only
                && scope.id == target.id
                && scope.pid == target.pid
                && registry::find(name, &scope.path, false) == Some(scope.kind),
            "文档与授权窗口不符",
        )?;
        scope.check(stop)?;
        let mut title = [0u16; 512];
        let n = unsafe { GetWindowTextW(scope.window(), &mut title) };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.send(Ok((scope, note)))
            .map_err(|_| "无法传递文档读取结果")?;
        self.probe = Some(rx);
        Ok(Observation {
            target,
            app_name: name.to_owned(),
            window_title: String::from_utf16_lossy(&title[..n.max(0) as usize]),
            geometry: super::platform::window_geometry(target)?,
            capture: Default::default(),
            snapshot_id: 0,
            driver_snapshot_id: None,
            image_data_url: None,
            diff_text: None,
            elements: vec![],
            visible_text: "仅文档接口可用，未取得控件树或屏幕快照。".into(),
        })
    }
    pub(super) fn describe(
        &mut self,
        obs: &Observation,
        stop: &AtomicBool,
        base: String,
        mut review: Option<&mut super::live_review::Review>,
        first_live: bool,
    ) -> String {
        if let Some(r) = &mut review {
            r.observed(&base);
        }
        if self.adaptive
            && (std::env::var("FAIRY_COMPUTER_FANOUT").as_deref() == Ok("1") || enabled())
            && let Some((state, hint)) = form::describe(obs, stop)
        {
            self.form = Some(state);
            return format!("{hint}\n{base}");
        }
        if self.adaptive
            && let Some(hint) = self.edit.describe(obs, stop)
        {
            return format!("{hint}\n{base}");
        }
        let note = self.observe(obs, stop);
        let compact = first_live
            && self.routing
            && self.adaptive
            && self.view.is_some()
            && note.is_some()
            && review.is_some();
        let base = if compact {
            super::format_controls(obs, true)
        } else {
            base
        };
        // Legacy adapters carry a run_steps example in the first line.
        // Keep it outside the proof channel and out of read-only queries.
        let facts = |k: Kind, data: &str| -> String {
            let body = if matches!(k, Kind::Document | Kind::Sheet | Kind::Folder) {
                data.split_once('\n').map_or("", |p| p.1)
            } else {
                data
            };
            format!("{body}\n{base}")
        };
        if let (Some(data), Some(scope)) = (&note, &self.view) {
            let text = facts(scope.kind, data);
            if let Some(r) = review {
                r.observed(&text);
            }
            if self.inspection {
                return text;
            }
            if compact {
                // The exact parameter schema and examples are already in the tool.
                return format!(
                    "窗口 ID {} 可直接调用 {}。需要其他控件或坐标时再 observe。\n{text}",
                    scope.id,
                    scope.kind.tool()
                );
            }
        }
        match note {
            Some(note) if self.routing => {
                let s = self.view.as_ref().unwrap();
                let k = s.kind;
                if k.adapter().read_only {
                    return format!(
                        "窗口 ID {} 有只读工具 {}。{} 参数示例 {}。{}\n{}",
                        s.id,
                        k.tool(),
                        k.adapter().help,
                        k.example(),
                        note,
                        base
                    );
                }
                let hint = format!(
                    "窗口 ID {} 可用专属工具 {}，直接用参数 {}。这是当前工具列表中的独立函数。目标明确时优先调用一次，由执行器自动核验。",
                    s.id,
                    k.tool(),
                    k.example()
                );
                if self.adaptive {
                    let instructions = k.adapter().help;
                    let content = facts(k, &note);
                    format!(
                        "{hint}{instructions}\n{content}\n窗口 ID {} 本轮可直接调用 {} 完成并独立核验。",
                        s.id,
                        k.tool()
                    )
                } else {
                    format!("{hint}\n{note}\n{base}\n{hint}")
                }
            }
            Some(note) => format!("{note}\n{base}"),
            None => base,
        }
    }
    pub(super) fn execute(
        &mut self,
        obs: &mut Option<Observation>,
        args: &Value,
        stop: &AtomicBool,
        lane: &mut super::observer::Lane,
        progress: &mut super::progress::Progress,
    ) -> (bool, String) {
        let read_only = self
            .view
            .as_ref()
            .is_some_and(|s| s.kind.adapter().read_only);
        let r = obs
            .as_ref()
            .ok_or_else(|| "请重新观察目标窗口".to_owned())
            .and_then(|o| self.apply(o, args, stop));
        if read_only {
            return match r {
                Ok(text) => {
                    // Read adapters recheck the same file and window each time. Keep a
                    // bounded context so a follow-up lookup can verify a cross-page claim.
                    if self.read_evidence.len() == 4 {
                        self.read_evidence.pop_front();
                    }
                    self.read_evidence.push_back(text.clone());
                    lane.document_read(&self.read_evidence.make_contiguous().join("\n"));
                    progress.record("observe", true, &text);
                    (true, text)
                }
                Err(e) => (false, e),
            };
        }
        *obs = None;
        progress.record_batch(r.is_ok(), r.is_ok(), r.is_ok());
        match r {
            Ok(text) => {
                lane.native_verified(&text);
                (true, text)
            }
            Err(reason) => (
                false,
                format!(
                    "窗口 ID 对应的批处理没有确认完成。{reason}。请重新 observe 核实当前状态，避免重复操作。"
                ),
            ),
        }
    }
    // Adobe titles often omit the directory. The user must supply one
    // exact quoted (or space-separated) local file. The Adobe adapter
    // subsequently proves activeDocument.fullName before any inspection.
    pub(super) fn explicit_adobe(&mut self, id: i64, app: &str) {
        if !self.routing || !self.bound.is_empty() || id == 0 {
            return;
        }
        let mut found = None;
        for token in self
            .goal
            .split(['"', '“', '”', '\n'])
            .flat_map(|v| std::iter::once(v).chain(v.split_whitespace()))
        {
            let p = Path::new(token.trim().trim_matches(['，', '。', ',']));
            if p.is_absolute()
                && matches!(
                    registry::find(app, p, false),
                    Some(Kind::Illustrator | Kind::Photoshop)
                )
            {
                if found.as_deref().is_some_and(|prev: &Path| prev != p) {
                    return;
                }
                found = Some(p.to_path_buf());
            }
        }
        if let Some(p) = found {
            self.allow(0, id, p)
        }
    }
    pub(super) fn allow(&mut self, pid: i64, id: i64, path: PathBuf) {
        let id = super::platform::handle_id(id);
        if id != 0 && self.bound.len() < 16 {
            self.bound.push((pid, id, path));
        }
    }
    pub(super) fn window_changed(&mut self) {
        self.clear();
        self.probe = None;
        self.source = None;
    }
    pub(super) fn clear(&mut self) {
        self.view = None;
        self.read_evidence.clear();
        self.edit.clear();
        self.form = None;
    }
    pub(super) fn stats(&self) -> Value {
        json!({"attempted":self.attempts,"verified":self.verified,"started":self.started+self.edit.started,"joined":self.joined+self.edit.joined,"ready":self.ready+self.edit.joined,"editor_saved":self.edit.saved})
    }
    pub(super) fn intended(args: &Value) -> bool {
        args["steps"].as_array().is_some_and(|list| {
            list.iter().any(|x| {
                x.as_object()
                    .is_some_and(|m| m.keys().any(|k| registry::reserved(k)))
            })
        })
    }
    fn scope(&self, obs: &Observation) -> Option<Scope> {
        let t = obs.target;
        let mut paths = self.bound.iter().filter(|(pid, id, p)| {
            (*pid == 0 || *pid == t.pid)
                && *id == super::platform::handle_id(t.id)
                && registry::find(&obs.app_name, p, false).is_some()
        });
        let path = paths.next()?.2.clone();
        if paths.next().is_some() {
            return None;
        }
        let kind = registry::find(&obs.app_name, &path, false)?;
        if self.use_foreground(kind) { return None; }
        if !self.routing && !matches!(kind, Kind::Document | Kind::Sheet | Kind::Folder) {
            return None;
        }
        Some(Scope {
            memory: false,
            pid: t.pid,
            id: t.id,
            pdf: self.pdf_allowed(&path),
            adaptive: self.adaptive,
            path,
            kind,
            epoch: obs.snapshot_id,
            stamp: [0; 32],
            published: self.published.clone(),
        })
    }
    // A separate STA per call. Handles are obtained again inside the worker
    // and rechecked before every mutation. No cross-apartment interface sharing.
    pub(super) fn observe(&mut self, obs: &Observation, stop: &AtomicBool) -> Option<String> {
        self.source = None;
        self.clear();
        let live = self.scope(obs)?;
        let (mut scope, result) = if let Some(rx) = self.probe.take() {
            let answer = rx
                .recv_timeout(std::time::Duration::from_secs(4))
                .ok()?
                .ok()?;
            let s = &answer.0;
            if s.id != live.id
                || s.pid != live.pid
                || s.kind != live.kind
                || s.path != live.path
                || s.check(stop).is_err()
            {
                return None;
            }
            self.joined += 1;
            answer
        } else {
            std::thread::scope(|threads| threads.spawn(|| Self::read(live, stop)).join())
                .ok()?
                .ok()?
        };
        self.ready += 1;
        self.read_evidence.clear();
        scope.epoch = obs.snapshot_id;
        if self.parallel {
            self.source = scope.source(&result);
        }
        self.view = Some(scope);
        Some(result)
    }
    pub(super) fn apply(
        &mut self,
        obs: &Observation,
        args: &Value,
        stop: &AtomicBool,
    ) -> Res<String> {
        let scope = self.view.take().ok_or("需要先观察当前原生窗口")?;
        self.attempts += 1;
        require(
            scope.id == obs.target.id
                && scope.pid == obs.target.pid
                && scope.epoch == obs.snapshot_id,
            "快照已变化，需重新观察",
        )?;
        require(
            args.as_object().is_some_and(|v| {
                v.keys()
                    .all(|k| matches!(k.as_str(), "steps" | "observe" | "snapshot_id"))
            }) && args
                .get("snapshot_id")
                .is_none_or(|v| v.as_u64() == Some(scope.epoch))
                && args
                    .get("observe")
                    .is_none_or(|v| v == true || v.as_object().is_some_and(|o| o.is_empty())),
            "原生批次不接受额外目标和未经检查的参数",
        )?;
        let list = args["steps"].as_array().ok_or("需要步骤数组")?;
        require(
            list.len() == 1 && list[0].as_object().is_some_and(|v| v.len() == 1),
            "每批只允许一个结构化步骤",
        )?;
        let mut refreshed = None;
        let refresh = self.parallel && scope.previewable();
        let result = std::thread::scope(|threads| {
            threads
                .spawn(|| -> Res<String> {
                    let _apt = Apartment::enter()?;
                    scope.check(stop)?;
                    if scope.adaptive
                        && scope.kind == Kind::Folder
                        && let Some(c) = list[0].get("folder_organize")
                    {
                        return folder::organize(&scope, c, stop);
                    }
                    let command = list[0].get(scope.kind.tool()).ok_or("操作与窗口不匹配")?;
                    let result = (scope.kind.adapter().run)(&scope, command, stop)?;
                    // Refresh on the existing approved STA only. The old
                    // observation cannot be used as post-write state.
                    if refresh && scope.check(stop).is_ok() {
                        let mut after = scope.clone();
                        if let Ok(facts) = (after.kind.adapter().read)(&mut after)
                            && after.check(stop).is_ok()
                        {
                            refreshed = after.source(&facts);
                        }
                    }
                    Ok(result)
                })
                .join()
        })
        .map_err(|_| "窗口线程异常，请核对实际状态")??;
        self.source = refreshed;
        self.verified += 1;
        if scope.kind.adapter().read_only {
            self.view = Some(scope);
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn scoped() -> Channel {
        let mut c = Channel::default();
        c.routed("");
        c.view = Some(Scope {
            memory: false,
            pid: 1,
            id: 2,
            path: PathBuf::from("work.txt"),
            kind: Kind::Document,
            epoch: 1,
            pdf: false,
            adaptive: false,
            stamp: [0; 32],
            published: Published::default(),
        });
        c
    }
    #[test]
    fn only_after_observation_and_during_actions() {
        let mut tools = json!([{"function":{"name":"finish"}}]);
        let mut c = scoped();
        c.expose(&mut tools);
        assert_eq!(tools.as_array().unwrap().len(), 1);
        tools[0]["function"]["name"] = json!("run_steps");
        c.expose(&mut tools);
        assert_eq!(tools[1]["function"]["name"], "document_replace");
        assert!(!c.direct("sheet_update"));
        assert!(c.direct("document_replace"));
        c.after("send_hotkey", true, None);
        assert!(!c.direct("document_replace"));
    }
    #[test]
    fn office_view_survives_external_results_only_on_the_same_snapshot() {
        let mut c = scoped();
        let scope = c.view.as_mut().unwrap();
        scope.kind = Kind::Sheet;
        scope.memory = true;
        for ok in [false, true] {
            c.after("inspect_files", ok, Some((1, 2, 1)));
            assert!(c.direct("sheet_update"));
        }
        c.after("image_asset", true, Some((1, 2, 2)));
        assert!(!c.direct("sheet_update"));
        let mut c = scoped();
        c.view.as_mut().unwrap().memory = true;
        c.after("clipboard_write", true, Some((1, 3, 1)));
        assert!(!c.direct("document_replace"));
    }
    #[test]
    fn direct_sheet_snapshot_is_checked_on_the_envelope() {
        let mut c = scoped();
        c.view.as_mut().unwrap().kind = Kind::Sheet;
        let batch = c.batch("sheet_update", &json!({"snapshot_id":7,"values":{"C1":"中国官网"}}));
        assert_eq!(batch,json!({"snapshot_id":7,"steps":[{"sheet_update":{"values":{"C1":"中国官网"}}}]}));
    }
    #[test]
    fn pdf_must_match_user_named_sibling() {
        let mut c = scoped();
        c.routed("please save /samples/temp.pdf.bak");
        let deck = Path::new("/samples/temp.pptx");
        assert!(!c.pdf_allowed(deck));
        c.routed("please save /samples/temp.pdf");
        assert!(c.pdf_allowed(deck));
        assert!(!c.pdf_allowed(Path::new("/samples/other.pptx")));
        for goal in ["另导出同目录同名 PDF。", "Export a PDF with the same name", "保存到 “/samples/temp.pdf”"] {
            c.routed(goal);
            assert!(c.pdf_allowed(deck), "{goal}");
        }
        for goal in ["不要导出同名 PDF", "查看同名 PDF", "export PDF to /other with same name", "导出 other.pdf"] {
            c.routed(goal);
            assert!(!c.pdf_allowed(deck), "{goal}");
        }
    }
}
