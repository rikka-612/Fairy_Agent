//! Handle native Windows dialogs using the observed owner chain and controls.
//! Never rediscover a destination window by title, switch focus, or type blind.
use super::super::{WindowTarget, live_window};
use super::*;
use std::sync::Arc;
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures,
        KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    },
};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picker {
    Save,
    Open,
    Folder,
}

#[derive(PartialEq, Eq, Debug)]
pub(in crate::computer) struct Dialog {
    target: WindowTarget,
    snapshot: u64,
    title: String,
    buttons: Vec<(i64, i32, String)>,
    edit: Option<(i64, String)>,
    picker: Option<Picker>,
}

fn class(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}
fn send(h: HWND, msg: u32, w: usize, l: isize) -> Res<usize> {
    let mut result = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            250,
            Some(&mut result),
        )
    };
    require(ok.0 != 0, "对话框未响应，请重新观察")?;
    Ok(result)
}
fn text(h: HWND) -> Res<String> {
    let mut buf = [0u16; 512];
    let n = send(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)?;
    require(n < buf.len() - 1, "控件文字过长")?;
    String::from_utf16(&buf[..n]).map_err(|_| "无法读取控件".into())
}
fn label(s: &str) -> String {
    s.split("(&")
        .next()
        .unwrap_or("")
        .replace('&', "")
        .trim()
        .to_lowercase()
}
fn picker_kind(s: &str) -> Option<Picker> {
    match label(s).as_str() {
        "保存" | "另存为" | "save" | "save as" | "导出" | "export" => Some(Picker::Save),
        "打开" | "open" | "导入" | "import" => Some(Picker::Open),
        "选择文件夹" | "选择目录" | "select folder" | "choose folder" => {
            Some(Picker::Folder)
        }
        _ => None,
    }
}
fn dismiss(s: &str) -> bool {
    matches!(
        label(s).as_str(),
        "取消"
            | "cancel"
            | "返回"
            | "back"
            | "关闭"
            | "close"
            | "重试"
            | "retry"
            | "稍后"
            | "later"
            | "暂不"
            | "not now"
    )
}
pub(super) fn folder_path(location: &str, quote: &str) -> Res<PathBuf> {
    let id = match location {
        "downloads" => FOLDERID_Downloads,
        "desktop" => FOLDERID_Desktop,
        "documents" => FOLDERID_Documents,
        "pictures" => FOLDERID_Pictures,
        custom => {
            let p = PathBuf::from(custom);
            require(
                p.is_absolute() && quote.contains(custom) && local(&p, true),
                "自定义位置必须是用户原话中的已有本地目录",
            )?;
            return Ok(p);
        }
    };
    let path = unsafe {
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).map_err(err)?;
        let name = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        PathBuf::from(name.map_err(|_| "无法读取系统目录")?)
    };
    require(local(&path, true), "系统目录不可用")?;
    Ok(path)
}
fn safe_name(name: &str) -> bool {
    folder::simple(name)
        && !name.starts_with('.')
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "png"
                    | "gif"
                    | "webp"
                    | "avif"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "heic"
                    | "svg"
                    | "ico"
                    | "pdf"
                    | "txt"
                    | "md"
                    | "csv"
                    | "json"
                    | "docx"
                    | "pptx"
                    | "xlsx"
                    | "odt"
                    | "rtf"
                    | "ai"
                    | "psd"
                    | "zip"
                    | "7z"
                    | "rar"
                    | "mp3"
                    | "mp4"
                    | "wav"
                    | "mov"
                    | "webm"
                    | "m4a"
            )
        })
}
fn destination(
    root: &Path,
    kind: Picker,
    chosen: Option<&str>,
    suggested: &str,
    quote: &str,
) -> Res<PathBuf> {
    if kind == Picker::Folder {
        require(chosen.is_none(), "选择目录不能指定文件名")?;
        return Ok(root.to_owned());
    }
    let name = chosen.unwrap_or(suggested);
    require(safe_name(name), "文件名或扩展名不受支持，不会修改保存格式")?;
    if kind == Picker::Open {
        require(
            quote.contains(name) && local(&root.join(name), false),
            "只能打开用户明确指定且存在的本地文件",
        )?;
        return Ok(root.join(name));
    }
    if let Some((_, ext)) = suggested.rsplit_once('.')
        && !ext.is_empty()
    {
        require(
            name.rsplit_once('.')
                .is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext)),
            "请保留原扩展名，改后缀不能转换格式",
        )?;
    }
    let (stem, ext) = name.rsplit_once('.').unwrap();
    for i in 0..=100 {
        let file = if i == 0 {
            name.to_string()
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let path = root.join(&file);
        if !path.try_exists().unwrap_or(true)
            && !path
                .with_file_name(format!("{file}.crdownload"))
                .try_exists()
                .unwrap_or(true)
        {
            return Ok(path);
        }
        require(
            name == suggested && !quote.contains(name),
            "指定名称已存在，不能覆盖。保留已有文件，询问新名称",
        )?;
    }
    Err("同名文件过多，请换一个名称".into())
}

/// Preserve a delivered action, not a stale screenshot or evidence ID.
/// Bind it only at the next owner -> modal transition.
#[derive(Default)]
pub(in crate::computer) struct Trail {
    last: Option<(std::time::Instant, String)>,
    opening: Option<String>,
}
impl Trail {
    pub(in crate::computer) fn action(
        &mut self,
        obs: Option<&Observation>,
        name: &str,
        args: &Value,
    ) {
        self.last = None;
        if name == "run_steps"
            && let Some(mut step) = args["steps"].as_array().and_then(|a| a.last()).cloned()
            && let Ok(Some((op, params))) = super::super::actions::step_tool_and_params(&mut step)
            && matches!(op.as_str(), "click" | "ax_press")
        {
            self.action(obs, &op, &Value::Object(params.clone()));
            return;
        }
        if !matches!(name, "click" | "ax_press") {
            return;
        }
        let Some(obs) = obs else { return };
        let target = obs
            .elements
            .iter()
            .filter(|e| {
                if name == "ax_press" {
                    return args["ref_id"] == e.id;
                }
                let Some((x, y, w, h)) = e.frame else {
                    return false;
                };
                let Some((px, py)) = args["x"].as_f64().zip(args["y"].as_f64()) else {
                    return false;
                };
                px >= x as f64 && py >= y as f64 && px < (x + w) as f64 && py < (y + h) as f64
            })
            .min_by_key(|e| {
                e.frame
                    .map_or(i64::MAX, |(_, _, w, h)| i64::from(w) * i64::from(h))
            });
        let caption = target
            .map(|e| e.label.as_str())
            .filter(|s| !s.is_empty() && s.len() < 180 && !super::super::observer::sensitive(s));
        let action = caption
            .map(|s| format!("已点击控件「{s}」，随后出现对话框。"))
            .unwrap_or_else(|| "已向原窗口发送点击，随后出现对话框。".into());
        self.last = Some((std::time::Instant::now(), action));
    }
    pub(in crate::computer) fn enter(&mut self) {
        self.opening = self
            .last
            .take()
            .filter(|(time, _)| time.elapsed().as_secs() < 8)
            .map(|(_, s)| s);
    }
    pub(in crate::computer) fn opening(&self) -> Option<String> {
        self.opening.clone()
    }
}
pub(in crate::computer) enum Submission {
    Save {
        path: PathBuf,
        declined: bool,
        default_name: bool,
        opening: Option<String>,
    },
    Declined(i64),
    Selection(PathBuf, String),
    Button(String),
}
impl Submission {
    pub(in crate::computer) fn receipt(&self) -> Option<String> {
        match self {
            Self::Declined(_) => Some("已拒绝覆盖原文件。".into()),
            Self::Save {
                path,
                declined,
                default_name,
                opening,
            } => {
                if !local(path, false) {
                    return None;
                }
                let size = path.metadata().ok()?.len();
                let history = if *declined {
                    "在覆盖确认框选择了否，已返回原另存为窗口，使用新路径，未覆盖原文件。"
                } else {
                    ""
                };
                let original = if *default_name {
                    format!("保留默认文件名 {}。", path.file_name()?.to_string_lossy())
                } else {
                    String::new()
                };
                let prior = opening.as_deref().unwrap_or_default();
                (size > 0).then(|| {
                    format!(
                        "{prior}{history}{original}已核对保存文件 {}，大小 {size} 字节。",
                        path.display()
                    )
                })
            }
            Self::Selection(path, button) => Some(format!(
                "已核对所选路径 {}。已点击“{button}”确认，文件选择框已关闭。",
                path.display()
            )),
            Self::Button(name) => Some(format!("对话框已关闭，已点击按钮 {name}。")),
        }
    }
}
fn overwrite(title: &str) -> bool {
    matches!(
        title.trim().to_lowercase().as_str(),
        "确认另存为" | "confirm save as" | "确认文件替换" | "confirm file replace"
    )
}
impl Dialog {
    fn allowed(&self, name: &str) -> bool {
        dismiss(name) || overwrite(&self.title) && matches!(label(name).as_str(), "否" | "no")
    }

    fn read(target: WindowTarget, snapshot: u64) -> Option<Self> {
        let h = HWND(target.id as *mut _);
        if !live_window::visible(target) {
            return None;
        }
        let common = class(h) == "#32770";
        unsafe extern "system" fn collect(child: HWND, data: LPARAM) -> BOOL {
            let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
            if unsafe { IsWindowVisible(child) }.as_bool() {
                list.push(child);
            }
            BOOL((list.len() < 256) as i32)
        }
        let mut children: Vec<HWND> = vec![];
        unsafe {
            let _ = EnumChildWindows(Some(h), Some(collect), LPARAM((&raw mut children) as isize));
        }
        let mut buttons = vec![];
        let mut edit = None;
        let mut shell = false;
        let mut folder_label = false;
        for child in children {
            let id = unsafe { GetDlgCtrlID(child) };
            match class(child).as_str() {
                "DirectUIHWND" | "SHELLDLL_DefView" => shell = true,
                "Button" if buttons.len() < 20 => {
                    let name = text(child).ok()?;
                    if !name.is_empty() {
                        buttons.push((child.0 as i64, id, name));
                    }
                }
                "Static" if id == 1090 => {
                    let caption = label(&text(child).ok()?);
                    folder_label = caption.contains("文件夹")
                        || caption.contains("folder")
                        || caption.contains("目录");
                }
                "Edit"
                    if common
                        && matches!(id, 1001 | 1148 | 1152)
                        && unsafe { GetWindowLongW(child, GWL_STYLE) } & 0x20 == 0 =>
                {
                    if edit.is_some() {
                        return None;
                    }
                    edit = Some((child.0 as i64, text(child).ok()?));
                }
                _ => {}
            }
        }
        if !common && !buttons.iter().any(|(_, _, name)| dismiss(name)) {
            return None;
        }
        let picker = if common && shell && edit.is_some() {
            buttons
                .iter()
                .find(|(_, id, _)| *id == 1)
                .and_then(|(_, _, s)| {
                    if folder_label && matches!(label(s).as_str(), "确定" | "ok") {
                        Some(Picker::Folder)
                    } else {
                        picker_kind(s)
                    }
                })
        } else {
            None
        };
        if picker.is_none() {
            edit = None;
        }
        Some(Self {
            target,
            snapshot,
            title: text(h).ok()?,
            buttons,
            edit,
            picker,
        })
    }
    pub(in crate::computer) async fn inspect(target: WindowTarget, snapshot: u64) -> Option<Self> {
        tokio::task::spawn_blocking(move || Self::read(target, snapshot))
            .await
            .ok()
            .flatten()
    }
    pub(in crate::computer) fn hint(&self) -> String {
        if overwrite(&self.title) {
            return "正在确认是否覆盖已有文件，使用 dialog_button 选择否返回保存框。保留原件，按用户要求选择新名称。".into();
        }
        let mode = match self.picker {
            Some(Picker::Folder) => "选择文件夹，只传 location，不要附加文件名",
            Some(Picker::Open) => "打开指定文件，传目录 location 和含扩展名的 filename",
            Some(Picker::Save) => "另存为，未要求改名时省略 filename",
            None => "其他提示",
        };
        let buttons = self.buttons.iter().map(|(_, _, s)| s).collect::<Vec<_>>();
        let data = json!({"title":self.title,"buttons":buttons,"filename":self.edit.as_ref().map(|(_,s)|s)});
        format!(
            "已绑定系统对话框。{mode}。当前数据{data}。文件选择优先用 dialog_file，下载未指定路径时用 downloads，默认保留建议文件名。不要重启下载或另开资源管理器。其他弹窗先读提示再操作，不能擅自覆盖、删除或放弃修改。"
        )
    }
    fn quote<'a>(&self, requests: &'a [String; 2]) -> &'a str {
        match self.picker {
            Some(Picker::Save) => &requests[0],
            Some(Picker::Folder) if requests[1].is_empty() => &requests[0],
            _ => &requests[1],
        }
    }
    pub(in crate::computer) fn expose(&self, tools: &mut Value, requests: &[String; 2]) {
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        // In a recognized picker the shell may expose hundreds of duplicate
        // controls. Use the verified field instead of guessed screen clicks.
        if overwrite(&self.title) || (self.picker.is_some() && !self.quote(requests).is_empty()) {
            list.retain(|t| {
                matches!(
                    t["function"]["name"].as_str(),
                    Some(
                        "observe" | "ask_user" | "wait" | "note" | "finish" | "read_text" | "zoom"
                    )
                )
            });
        }
        let snapshot = json!({"type":"integer"});
        if let Some(kind) = self.picker
            && !self.quote(requests).is_empty()
        {
            let mut props = json!({"snapshot_id":snapshot,"location":{"type":"string","description":"downloads、desktop、documents、pictures 或用户明确给出的已有绝对目录"},"subfolder":{"type":"string","description":"用户指定的已存在子目录，使用 / 分隔"}});
            if kind != Picker::Folder {
                props["filename"] = json!({"type":"string","description":"含扩展名。保存时用户未指定名称就省略，自动避免覆盖。"});
            }
            list.push(json!({"type":"function","function":{"name":"dialog_file","description":"在已绑定系统对话框填入完整路径，回读后确认。仅执行用户指定的保存、打开或选择文件夹，禁止覆盖。","parameters":{"type":"object","properties":props,"required":["snapshot_id","location"],"additionalProperties":false}}}));
        }
        let choices = self
            .buttons
            .iter()
            .filter(|(_, _, s)| self.allowed(s))
            .map(|(_, _, s)| s)
            .collect::<Vec<_>>();
        if !choices.is_empty() {
            list.push(json!({"type":"function","function":{"name":"dialog_button","description":"按最新弹窗中指定按钮，退回误开窗口、关闭提示或重试。禁止用来放弃未保存内容或重复提交。","parameters":{"type":"object","properties":{"snapshot_id":snapshot,"button":{"type":"string","enum":choices}},"required":["snapshot_id","button"],"additionalProperties":false}}}));
        }
    }
    pub(in crate::computer) async fn apply(
        self,
        root: WindowTarget,
        op: String,
        args: Value,
        requests: [String; 2],
        declined: bool,
        opening: Option<String>,
        stop: Arc<AtomicBool>,
    ) -> Res<(String, Option<Submission>)> {
        tokio::task::spawn_blocking(move || {
            let valid = || {
                !stop.load(Ordering::SeqCst)
                    && live_window::active(root) == self.target
                    && live_window::visible(self.target)
            };
            require(
                valid()
                    && args["snapshot_id"].as_u64() == Some(self.snapshot)
                    && Self::read(self.target, self.snapshot).as_ref() == Some(&self),
                "弹窗或文件名已变化，请重新观察",
            )?;
            let outcome;
            let button = if op == "dialog_button" {
                let name = args["button"].as_str().ok_or("缺少按钮")?;
                let mut matches = self
                    .buttons
                    .iter()
                    .filter(|(_, _, s)| s == name && self.allowed(s));
                outcome = if overwrite(&self.title) && matches!(label(name).as_str(), "否" | "no")
                {
                    let owner = unsafe { GetWindow(HWND(self.target.id as *mut _), GW_OWNER) }
                        .map_err(err)?;
                    Submission::Declined(owner.0 as i64)
                } else {
                    Submission::Button(name.to_owned())
                };
                let id = matches.next().ok_or("没有可用按钮")?.0;
                require(matches.next().is_none(), "按钮不唯一")?;
                id
            } else {
                let kind = self.picker.ok_or("不是文件对话框")?;
                let quote = self.quote(&requests);
                require(!quote.is_empty(), "缺少用户的文件操作要求")?;
                let mut dir = folder_path(args["location"].as_str().ok_or("缺少位置")?, quote)?;
                if let Some(sub) = args["subfolder"].as_str() {
                    for part in sub.split(['/', '\\']) {
                        require(
                            folder::simple(part) && quote.contains(part),
                            "需要用户指定的子目录",
                        )?;
                        dir.push(part);
                    }
                    require(local(&dir, true), "子目录不存在或不可用")?;
                }
                let (id, suggested) = self.edit.as_ref().ok_or("缺少文件名输入框")?;
                let leaf = Path::new(suggested)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(suggested);
                let path = destination(&dir, kind, args["filename"].as_str(), leaf, quote)?;
                let name = path.to_str().ok_or("路径无效")?;
                let wide = name.encode_utf16().chain([0]).collect::<Vec<_>>();
                let edit = HWND(*id as *mut _);
                require(
                    valid() && text(edit)? == *suggested && wide.len() <= 260,
                    "路径过长或文件名已改变",
                )?;
                require(
                    send(edit, WM_SETTEXT, 0, wide.as_ptr() as isize)? != 0 && text(edit)? == name,
                    "路径回读不一致，未确认",
                )?;
                if kind == Picker::Save {
                    require(!path.try_exists().unwrap_or(true), "目标已存在，不覆盖")?;
                    outcome = Submission::Save {
                        default_name: path.file_name().is_some_and(|n| n == leaf),
                        path,
                        declined,
                        opening,
                    };
                } else {
                    let caption = self
                        .buttons
                        .iter()
                        .find(|(_, id, _)| *id == 1)
                        .ok_or("没有确认按钮")?;
                    outcome = Submission::Selection(path, label(&caption.2));
                }
                self.buttons
                    .iter()
                    .find(|(_, id, _)| *id == 1)
                    .ok_or("没有确认按钮")?
                    .0
            };
            let b = HWND(button as *mut _);
            require(
                valid()
                    && unsafe { IsChild(HWND(self.target.id as *mut _), b) }.as_bool()
                    && unsafe { GetWindowLongW(b, GWL_STYLE) } & 0x08000000 == 0,
                "按钮已变化或不可用",
            )?;
            unsafe { PostMessageW(Some(b), BM_CLICK, WPARAM(0), LPARAM(0)) }.map_err(err)?;
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if !valid() {
                    break;
                }
            }
            let closed = unsafe { !IsWindowVisible(HWND(self.target.id as *mut _)).as_bool() };
            let receipt = if closed || matches!(outcome, Submission::Save { .. }) {
                Some(outcome)
            } else {
                None
            };
            Ok((
                "已向当前对话框提交选择，请核对下一窗口和实际结果，勿重复提交。".to_string(),
                receipt,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_common_controls_are_not_generic_confirmations() {
        assert_eq!(picker_kind("保存(&S)"), Some(Picker::Save));
        assert_eq!(picker_kind("&Open"), Some(Picker::Open));
        assert_eq!(picker_kind("Select &Folder"), Some(Picker::Folder));
        assert_eq!(picker_kind("确定"), None);
        for dangerous in [
            "Yes",
            "是(&Y)",
            "Delete",
            "不保存",
            "覆盖",
            "Install",
            "Allow",
        ] {
            assert!(!dismiss(dangerous));
        }
    }
    #[test]
    fn duplicate_downloads_do_not_clobber_or_change_format() {
        let root = std::env::temp_dir().join(format!("fairy-dialog-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("花.png"), b"keep").unwrap();
        std::fs::write(root.join("花 (1).png.crdownload"), b"busy").unwrap();
        assert_eq!(
            destination(&root, Picker::Save, None, "花.png", "下载到图片").unwrap(),
            root.join("花 (2).png")
        );
        assert_eq!(
            destination(&root, Picker::Save, Some("花.png"), "花.png", "下载").unwrap(),
            root.join("花 (2).png")
        );
        assert!(
            destination(
                &root,
                Picker::Save,
                Some("花.png"),
                "花.png",
                "保存为花.png"
            )
            .is_err()
        );
        for name in [
            "花.jpg",
            "../x.png",
            r"C:\x.png",
            "a.exe",
            "nul.png",
            "x.png:meta",
            "花.png.",
        ] {
            assert!(destination(&root, Picker::Save, Some(name), "花.png", "").is_err());
        }
        assert_eq!(std::fs::read(root.join("花.png")).unwrap(), b"keep");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn overwrite_dialog_only_exposes_return_to_picker() {
        let d = Dialog {
            target: WindowTarget { pid: 10, id: 15 },
            snapshot: 5,
            title: "确认另存为".into(),
            buttons: vec![(1, 0, "是(&Y)".into()), (2, 0, "否(&N)".into())],
            edit: None,
            picker: None,
        };
        let mut tools = json!([{"function":{"name":"click"}},{"function":{"name":"send_hotkey"}}]);
        d.expose(&mut tools, &Default::default());
        assert_eq!(tools.as_array().unwrap().len(), 1);
        assert_eq!(
            tools[0]["function"]["parameters"]["properties"]["button"]["enum"],
            json!(["否(&N)"])
        );
    }
}
