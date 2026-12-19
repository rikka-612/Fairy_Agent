//! Fixed-method automation on a document opened by the host or explicitly created.
//! Names passed to Invoke must be constants in the executor, never model text.
use super::*;
use windows::Win32::System::{Ole::DISPID_PROPERTYPUT, Variant::VARIANT};
use windows::Win32::UI::Accessibility::AccessibleObjectFromWindow;
use windows::core::{GUID, HSTRING};
pub(super) struct Dispatch(IDispatch);
impl Dispatch {
    // The version-independent registration points to the installed Adobe host.
    // Do not use CoCreateInstance: a missing active server is not permission to launch one.
    pub(super) fn adobe(ai: bool) -> Res<Self> {
        use windows::Win32::System::Ole::GetActiveObject;
        let mut active = None;
        unsafe {
            let id = CLSIDFromProgID(if ai {
                w!("Illustrator.Application")
            } else {
                w!("Photoshop.Application")
            })
            .map_err(err)?;
            GetActiveObject(&id, None, &mut active).map_err(err)?;
            Ok(Self(
                active.ok_or("Adobe 自动化不可用")?.cast().map_err(err)?,
            ))
        }
    }
    pub(super) fn adobe_script(&self, script: &str) -> Res<String> {
        Self::as_text(self.call("DoJavaScript", vec![script.into()])?)
    }
    /// Only bind to a running SolidWorks instance advertised by the authorized PID.
    pub(super) fn solidworks(s: &Scope) -> Res<Self> {
        let target = format!("SolidWorks_PID_{}", s.pid);
        unsafe {
            let rot = GetRunningObjectTable(0).map_err(err)?;
            let ctx = CreateBindCtx(0).map_err(err)?;
            let en = rot.EnumRunning().map_err(err)?;
            for _ in 0..1024 {
                let mut v = [None];
                if en.Next(&mut v, None).0 != 0 {
                    break;
                }
                let Some(m) = v[0].take() else {
                    break;
                };
                let Ok(ptr) = m.GetDisplayName(&ctx, None) else {
                    continue;
                };
                let name = ptr.to_string().ok();
                CoTaskMemFree(Some(ptr.0.cast()));
                if name.as_deref() != Some(&target) {
                    continue;
                }
                let app = Self(rot.GetObject(&m).map_err(err)?.cast().map_err(err)?);
                let pid = i32::try_from(&app.call("GetProcessID", vec![])?).map_err(err)?;
                let frame = app.result("Frame", vec![])?;
                let id = i32::try_from(&frame.call("GetHWnd", vec![])?).map_err(err)?;
                require(
                    i64::from(pid) == s.pid && id as u32 as i64 == s.id,
                    "SolidWorks 活动窗口有变",
                )?;
                return Ok(app);
            }
        }
        Err("未找到已授权 SolidWorks 实例".into())
    }
    pub(super) fn method_text(&self, member: &'static str) -> Res<String> {
        let result = self.call(member, vec![])?;
        Self::as_text(result)
    }
    pub(super) fn optional(&self, member: &'static str, args: Vec<VARIANT>) -> Res<Option<Self>> {
        use windows::Win32::System::Variant::{VT_DISPATCH, VT_EMPTY, VT_NULL, VT_UNKNOWN};
        let v = self.call(member, args)?;
        let inner = unsafe { &v.Anonymous.Anonymous };
        if matches!(inner.vt, VT_EMPTY | VT_NULL)
            || (inner.vt == VT_DISPATCH && unsafe { inner.Anonymous.pdispVal.is_none() })
            || (inner.vt == VT_UNKNOWN && unsafe { inner.Anonymous.punkVal.is_none() })
        {
            return Ok(None);
        }
        Self::from(v).map(Some)
    }
    pub(super) fn registered(s: &Scope) -> Res<Self> {
        require(!s.memory, "仅通过窗口绑定活动文档")?;
        let path = HSTRING::from(s.path.to_str().ok_or("无法确认文档路径")?);
        let obj = unsafe {
            let table = GetRunningObjectTable(0).map_err(err)?;
            let key = CreateFileMoniker(&path).map_err(err)?;
            Self(table.GetObject(&key).map_err(err)?.cast().map_err(err)?)
        };
        obj.bound(s)?;
        Ok(obj)
    }
    pub(super) fn as_arg(&self) -> VARIANT {
        self.0.clone().into()
    }
    pub(super) fn numeric(&self, n: &'static str) -> Res<f64> {
        f64::try_from(&self.get(n)?).map_err(err)
    }
    pub(super) fn active_slides(s: &Scope) -> Res<Self> {
        use windows::Win32::System::Ole::GetActiveObject;
        if s.memory {
            let deck = Self::foreground_deck(super::super::WindowTarget { id:s.id, pid:s.pid })?;
            deck.bound(s)?;
            return Ok(deck);
        }
        if s.adaptive {
            return Self::registered_slides(s);
        }
        let mut app = None;
        unsafe {
            let cls = CLSIDFromProgID(w!("PowerPoint.Application")).map_err(err)?;
            GetActiveObject(&cls, None, &mut app).map_err(err)?;
        }
        let obj = Self(app.ok_or("未找到活动窗口")?.cast().map_err(err)?);
        let w = obj.obj("ActiveWindow")?;
        require(w.int("HWND")? as u32 as i64 == s.id, "当前演示窗口已变化")?;
        let deck = w.obj("Presentation")?;
        deck.bound(s)?;
        Ok(deck)
    }
    // Office may not register the application until its first focus loss.
    // Use only the already-running object for the authorized file. Do not
    // call BindToObject or start Office when the document isn't registered.
    fn registered_slides(s: &Scope) -> Res<Self> {
        let obj = Self::registered(s).or_else(|_| -> Res<_> {
            use windows::Win32::System::Ole::GetActiveObject;
            let mut current = None;
            let app = unsafe {
                let cls = CLSIDFromProgID(w!("PowerPoint.Application")).map_err(err)?;
                GetActiveObject(&cls, None, &mut current).map_err(err)?;
                Self(current.ok_or("PowerPoint 未运行")?.cast().map_err(err)?)
            };
            let deck = app.obj("ActivePresentation")?;
            deck.bound(s)?;
            Ok(deck)
        })?;
        let app = obj.obj("Application")?;
        let active = app.obj("ActiveWindow")?;
        active.obj("Presentation")?.bound(s)?;
        Self::confirm_deck(&app, &active, &obj, s.id, &s.path)?;
        Ok(obj)
    }
    fn handle(&self) -> Res<i64> {
        let raw = self.get("HWND").or_else(|_| self.call("HWND", vec![]))?;
        let h = i32::try_from(&raw).map_err(err)? as u32;
        require(h != 0, "窗口句柄为空")?;
        Ok(i64::from(h))
    }
    fn confirm_deck(app: &Self, active: &Self, obj: &Self, id: i64, path: &Path) -> Res<()> {
        if let Ok(h) = active.handle().or_else(|_| app.handle()) {
            require(h == id, "当前演示窗口已变化")?;
        } else {
            // Some PowerPoint builds expose no HWND via IDispatch. Require
            // exactly one presentation/window and re-check its bound title.
            require(
                app.obj("Presentations")?.int("Count")? == 1
                    && obj.obj("Windows")?.int("Count")? == 1,
                "无法消除演示窗口歧义",
            )?;
            let mut title = [0u16; 512];
            let n = unsafe { GetWindowTextW(HWND(id as *mut _), &mut title) };
            let t = String::from_utf16_lossy(&title[..n.max(0) as usize]);
            let file = path
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or("演示窗口文件名缺失")?;
            require(
                t.strip_prefix(file).is_some_and(|tail| {
                    tail.is_empty() || tail.starts_with(" - ") || tail.starts_with(" — ")
                }),
                "演示窗口标题已变化",
            )?;
        }
        Ok(())
    }
    pub(super) fn result(&self, n: &'static str, args: Vec<VARIANT>) -> Res<Self> {
        Self::from(self.invoke(n, DISPATCH_METHOD | DISPATCH_PROPERTYGET, args)?)
    }
    // The reference is the new, still hidden blank document, never the
    // active workbook of another instance. Fall back to that same blank if
    // this Excel version cannot create an unsaved draft from a template.
    fn picture_draft(&self, blank: &Self) -> Option<Self> {
        use std::fs;
        if !blank.text("Path").ok()?.is_empty() || !blank.flag("Saved").ok()? {
            return None;
        }
        let dir = std::env::temp_dir().join(format!("Fairy-book-{}-{}", std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt()?));
        fs::create_dir(&dir).ok()?;
        let source = dir.join("default.xlsx");
        let template = dir.join("Book.xlsx");
        let result = (|| {
            blank.call("SaveCopyAs", vec![source.to_str()?.into()]).ok()?;
            super::super::xlsx_template::prepare(&source, &template).ok()?;
            let draft = self.result("Add", vec![template.to_str()?.into()]).ok()?;
            if draft.text("Path").is_ok_and(|s| s.is_empty())
                && blank.flag("Saved").unwrap_or(false)
                && blank.call("Close", vec![false.into()]).is_ok() {
                Some(draft)
            } else {
                let _ = draft.call("Close", vec![false.into()]);
                None
            }
        })();
        let _ = fs::remove_file(source);
        let _ = fs::remove_file(template);
        let _ = fs::remove_dir(dir);
        result
    }

    pub(super) fn new_workbook(stop: &AtomicBool) -> Res<(super::super::WindowTarget, String)> {
        use super::super::platform;
        require(!stop.load(Ordering::SeqCst), "已停止")?;
        let app = unsafe {
            let cls = CLSIDFromProgID(w!("Excel.Application")).map_err(err)?;
            Self(CoCreateInstance(&cls, None, CLSCTX_LOCAL_SERVER).map_err(err)?)
        };
        let books = app.obj("Workbooks")?;
        require(!stop.load(Ordering::SeqCst), "已停止")?;
        let blank = books.result("Add", vec![])?;
        let book = books.picture_draft(&blank).unwrap_or(blank);
        let verify = || -> Res<_> {
            app.set("Visible", true.into())?;
            let name = book.text("Name")?;
            require(
                book.text("Path")?.is_empty() && book.obj("Worksheets")?.int("Count")? > 0
                    && app.obj("ActiveWorkbook")?.text("Name")? == name,
                "新工作簿尚未激活",
            )?;
            let id = app.handle()?;
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(HWND(id as *mut _), Some(&mut pid)) };
            let w = platform::checked_pin(i64::from(pid), id).ok_or("新窗口尚未就绪")?;
            require(platform::exe_name(pid).is_some_and(|s| s.eq_ignore_ascii_case("excel.exe")), "窗口不是 Excel")?;
            Ok((w, name))
        };
        verify().map_err(|e|format!("已新建工作簿，窗口核对未完成（{e}）。请先检查 Excel 中的草稿，避免重复新建。"))
    }
    /// Explicit creation is the only path that starts PowerPoint. Use late
    /// binding throughout, including when the Office interop type library is
    /// broken. Work on the returned object, never an existing ActivePresentation.
    pub(super) fn new_presentation(stop: &AtomicBool) -> Res<(super::super::WindowTarget, String)> {
        use super::super::platform;
        require(!stop.load(Ordering::SeqCst), "已停止")?;
        let app = unsafe {
            let cls = CLSIDFromProgID(w!("PowerPoint.Application")).map_err(err)?;
            Self(CoCreateInstance(&cls, None, CLSCTX_LOCAL_SERVER).map_err(err)?)
        };
        let presentations = app.obj("Presentations")?;
        require(!stop.load(Ordering::SeqCst), "已停止")?;
        let deck = presentations.result("Add", vec![(-1i32).into()])?;
        // After Add, a failed verification must not look like a failed launch.
        let verify = || -> Res<_> {
            let name = deck.text("Name")?;
            require(deck.text("Path")?.is_empty(), "没有取得新草稿")?;
            let slides = deck.obj("Slides")?;
            if slides.int("Count")? == 0 {
                require(!stop.load(Ordering::SeqCst), "已停止")?;
                slides.result("Add", vec![1i32.into(), 12i32.into()])?;
            }
            require(slides.int("Count")? == 1, "初始页数不符")?;
            let window = deck.obj("Windows")?.result("Item", vec![1i32.into()])?;
            let target = if let Ok(id) = window.handle() {
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(HWND(id as *mut _), Some(&mut pid)) };
                platform::checked_pin(i64::from(pid), id).ok_or("新窗口尚未就绪")?
            } else {
                platform::named_target("powerpnt", &name)?
            };
            require(platform::exe_name(target.pid as u32)
                .is_some_and(|exe| exe.eq_ignore_ascii_case("powerpnt.exe")), "窗口不是 PowerPoint")?;
            Ok((target, name))
        };
        verify().map_err(|e| format!("已新建演示稿，核对时遇到问题（{e}）。请切换到 PowerPoint 检查已有草稿，避免重复新建。"))
    }
    pub(super) fn foreground_deck(w: super::super::WindowTarget) -> Res<Self> {
        use windows::Win32::System::Ole::GetActiveObject;
        let mut object = None;
        let app = unsafe {
            let cls = CLSIDFromProgID(w!("PowerPoint.Application")).map_err(err)?;
            GetActiveObject(&cls, None, &mut object).map_err(err)?;
            Self(object.ok_or("未找到活动应用")?.cast().map_err(err)?)
        };
        let window = app.obj("ActiveWindow")?;
        let deck = window.obj("Presentation")?;
        let path = PathBuf::from(deck.text("FullName")?);
        // Some Office versions advertise HWND through IDispatch but reject
        // both getters. Accept a unique host only, and verify the file name
        // against the already approved HWND. Never derive a path from a title.
        let pids: std::collections::BTreeSet<_> = super::super::platform::list_apps()
            .into_iter()
            .filter(|a| a.id.eq_ignore_ascii_case("POWERPNT.EXE"))
            .map(|a| i64::from(a.pid))
            .collect();
        require(
            pids.len() == 1 && pids.contains(&w.pid),
            "演示文稿进程不唯一",
        )?;
        Self::confirm_deck(&app, &window, &deck, w.id, &path)?;
        Ok(deck)
    }

    pub(super) fn native(h: HWND) -> Res<Self> {
        let mut raw = std::ptr::null_mut();
        unsafe {
            AccessibleObjectFromWindow(h, 0xfffffff0, &IDispatch::IID, &mut raw).map_err(err)?;
            require(!raw.is_null(), "当前控件不提供应用对象")?;
            Ok(Self(IDispatch::from_raw(raw)))
        }
    }
    fn invoke(
        &self,
        n: &'static str,
        flags: DISPATCH_FLAGS,
        mut args: Vec<VARIANT>,
    ) -> Res<VARIANT> {
        let mut id = 0;
        let name = HSTRING::from(n);
        let nil = GUID::zeroed();
        let mut named = DISPID_PROPERTYPUT;
        let put = flags == DISPATCH_PROPERTYPUT;
        args.reverse();
        let params = DISPPARAMS {
            rgvarg: args.as_mut_ptr(),
            cArgs: args.len() as u32,
            rgdispidNamedArgs: if put {
                &mut named
            } else {
                std::ptr::null_mut()
            },
            cNamedArgs: u32::from(put),
        };
        let mut out = VARIANT::default();
        unsafe {
            self.0
                .GetIDsOfNames(&nil, &PCWSTR(name.as_ptr()), 1, 0x409, &mut id)
                .map_err(err)?;
            self.0
                .Invoke(id, &nil, 0x409, flags, &params, Some(&mut out), None, None)
                .map_err(|e| format!("{}: {}", n, err(e)))?;
        }
        Ok(out)
    }
    pub(super) fn get(&self, n: &'static str) -> Res<VARIANT> {
        self.invoke(n, DISPATCH_PROPERTYGET, vec![])
    }
    pub(super) fn set(&self, n: &'static str, v: VARIANT) -> Res<()> {
        self.invoke(n, DISPATCH_PROPERTYPUT, vec![v]).map(drop)
    }
    pub(super) fn call(&self, n: &'static str, v: Vec<VARIANT>) -> Res<VARIANT> {
        self.invoke(n, DISPATCH_METHOD, v)
    }
    pub(super) fn obj(&self, n: &'static str) -> Res<Self> {
        Self::from(self.get(n)?)
    }
    pub(super) fn from(v: VARIANT) -> Res<Self> {
        Ok(Self(IDispatch::try_from(&v).map_err(err)?))
    }
    pub(super) fn item(&self, n: &'static str, v: VARIANT) -> Res<Self> {
        Self::from(self.invoke(n, DISPATCH_PROPERTYGET, vec![v])?)
    }
    pub(super) fn int(&self, n: &'static str) -> Res<i32> {
        i32::try_from(&self.get(n)?).map_err(err)
    }
    pub(super) fn flag(&self, n: &'static str) -> Res<bool> {
        bool::try_from(&self.get(n)?).map_err(err)
    }
    pub(super) fn text(&self, n: &'static str) -> Res<String> {
        Self::as_text(self.get(n)?)
    }
    fn as_text(value: VARIANT) -> Res<String> {
        use windows::Win32::System::Variant::{VT_EMPTY, VariantToString};
        if unsafe { value.Anonymous.Anonymous.vt } == VT_EMPTY {
            return Ok(String::new());
        }
        let mut buf = vec![0u16; 32769];
        unsafe { VariantToString(&value, &mut buf) }.map_err(err)?;
        let end = buf.iter().position(|v| *v == 0).ok_or("返回值过长")?;
        String::from_utf16(&buf[..end]).map_err(|_| "无法解码返回值".to_owned())
    }
    pub(super) fn bound(&self, s: &Scope) -> Res<()> {
        let path = PathBuf::from(self.text("FullName")?);
        if s.memory { return require(!path.as_os_str().is_empty() && path == s.path, "前台文档已切换"); }
        require(
            local(&path, false)
                && path
                    .canonicalize()
                    .ok()
                    .is_some_and(|a| Some(a) == s.path.canonicalize().ok()),
            "当前文档不是授权文档",
        )
    }
}
pub(super) fn child(parent: HWND, class: PCWSTR) -> Res<HWND> {
    unsafe { FindWindowExW(Some(parent), None, class, PCWSTR::null()) }.map_err(err)
}
