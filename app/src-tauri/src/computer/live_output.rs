//! Live output is a separate, explicit step, anchored to the observed document.
//! Never accept a full path or let the caller choose a COM method or extension.
use super::*;
use std::io::Read;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};

fn directory(location: &str, source: Option<&Path>) -> Res<PathBuf> {
    let id = match location {
        "desktop" => FOLDERID_Desktop,
        "documents" => FOLDERID_Documents,
        "beside" => {
            return source
                .filter(|p| local(p, false))
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .ok_or("原文件没有可用的本地目录".into());
        }
        _ => return Err("请选择桌面、文档或原文件所在目录".into()),
    };
    unsafe {
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).map_err(err)?;
        let dir = p.to_string().map_err(|_| "目录名无效");
        CoTaskMemFree(Some(p.0.cast()));
        Ok(PathBuf::from(dir?))
    }
}

fn format(kind: Kind, mode: &str) -> Res<&'static str> {
    match (kind, mode) {
        (Kind::Illustrator, "save_as") => Ok("ai"),
        (Kind::Photoshop, "save_as") => Ok("psd"),
        (Kind::Word, "save_as") => Ok("docx"),
        (Kind::Sheet, "save_as") => Ok("xlsx"),
        (Kind::Deck, "save_as") => Ok("pptx"),
        (Kind::Illustrator | Kind::Photoshop, "png") => Ok("png"),
        (Kind::Word | Kind::Sheet | Kind::Deck, "pdf") => Ok("pdf"),
        _ => Err("当前应用不支持这种输出".into()),
    }
}
fn filename(stem: &str, ext: &str) -> Res<String> {
    let name = format!("{stem}.{ext}");
    require(
        folder::simple(stem)
            && folder::simple(&name)
            && !stem.to_ascii_lowercase().ends_with(&format!(".{ext}"))
            && !stem.contains(['%', '#', '¹', '²', '³']),
        "请给出不含路径及扩展名的有效文件名",
    )?;
    Ok(name)
}
fn office_output(doc: &Dispatch, kind: Kind, path: &str, pdf: bool) -> Res<()> {
    let before = doc.text("FullName")?;
    let arg = path.into();
    match (kind, pdf) {
        (Kind::Word, true) => doc.call("ExportAsFixedFormat", vec![arg, 17i32.into()])?,
        (Kind::Sheet, true) => doc.call("ExportAsFixedFormat", vec![0i32.into(), arg])?,
        (Kind::Deck, true) => doc.call("SaveCopyAs", vec![arg, 32i32.into()])?,
        (Kind::Word, false) => doc.call("SaveAs2", vec![arg, 12i32.into()])?,
        (Kind::Sheet, false) => doc.call("SaveAs", vec![arg, 51i32.into()])?,
        (Kind::Deck, false) => doc.call("SaveAs", vec![arg, 24i32.into()])?,
        _ => return Err("不是 Office 文档".into()),
    };
    let expected = if pdf { before.as_str() } else { path };
    require(
        doc.text("FullName")?.eq_ignore_ascii_case(expected),
        "输出后活动文件不符，请核对",
    )
}

impl LiveDoc {
    pub(super) fn output_schema(&self) -> Option<Value> {
        if !self.file_requested || self.state["key"] == "empty" {
            return None;
        }
        let ai = self.kind == Kind::Illustrator;
        let adobe = ai || self.kind == Kind::Photoshop;
        let mut props = json!({
            "mode":{"type":"string","enum":["save_as",if adobe{"png"}else{"pdf"}]},
            "stem":{"type":"string","description":"新文件名，不带路径和扩展名"},
            "location":{"type":"string","enum":["beside","desktop","documents"]}
        });
        if ai {
            props["board"] =
                json!({"type":"integer","description":"仅 PNG，画板号从 1 起，默认当前画板"});
            props["scale"] =
                json!({"type":"integer","description":"仅 PNG，缩放百分比 1 到 500，默认 100"});
        }
        Some(props)
    }

    pub(super) fn output(&self, args: &Value, stop: &AtomicBool) -> Res<String> {
        let props = self.output_schema().ok_or("当前任务未请求输出文件")?;
        require(
            args.as_object().is_some_and(|m| {
                m.keys()
                    .all(|k| k == "snapshot_id" || props.get(k).is_some())
            }),
            "未知输出参数",
        )?;
        let mode = args["mode"].as_str().ok_or("缺少输出类型")?;
        let ext = format(self.kind, mode)?;
        let name = filename(args["stem"].as_str().ok_or("缺少文件名")?, ext)?;
        let location = args["location"].as_str().ok_or("缺少目录")?;
        let ai = self.kind == Kind::Illustrator;
        let adobe = ai || self.kind == Kind::Photoshop;
        let source = if adobe && location == "beside" {
            Some(adobe::active_path(self.target, ai)?)
        } else {
            self.state["full"].as_str().map(PathBuf::from)
        };
        let dir = directory(location, source.as_deref())?;
        require(local(&dir, true), "输出目录必须是常规本地目录")?;
        let dest = dir.join(name);
        let path = dest.to_str().ok_or("文件名无效")?;
        require(
            path.encode_utf16().count() < 240 && !dest.try_exists().unwrap_or(true),
            "文件已存在或路径过长，禁止覆盖",
        )?;
        require(
            !stop.load(Ordering::SeqCst) && active(self.target)? == self.kind,
            "窗口已切换或任务已停止",
        )?;
        let detail = if adobe {
            require(
                mode == "png" || (args.get("board").is_none() && args.get("scale").is_none()),
                "画板和比例仅用于 PNG",
            )?;
            let number = |k: &str, default: u64, max: u64| -> Res<u64> {
                args.get(k).map_or(Ok(default), |v| {
                    v.as_u64()
                        .filter(|n| (1..=max).contains(n))
                        .ok_or("画板或比例无效".into())
                })
            };
            let board = number(
                "board",
                self.state["view"]["activeBoard"].as_u64().unwrap_or(1),
                32,
            )?;
            let scale = number("scale", 100, 500)?;
            let key = self.state["key"].as_str().ok_or("缺少画板快照")?;
            adobe::live_output(
                self.target,
                ai,
                json!({"ai":ai,"live":true,"key":key,"steps":[],"output":path,"mode":mode,"board":board,"scale":scale}),
                &dest,
                stop,
            )?
        } else {
            let doc = document(self.target, self.kind)?;
            require(
                office_state(&doc, self.kind)? == self.state,
                "当前文档已变化",
            )?;
            if mode == "save_as" && self.state["draft"] != true {
                require(
                    source
                        .as_deref()
                        .is_some_and(|s| self.kind.adapter().accepts(s)),
                    "跨格式另存请使用应用对话框以确认兼容性",
                )?;
            }
            office_output(&doc, self.kind, path, mode == "pdf")?;
            let mut header = [0u8; 5];
            require(
                local(&dest, false)
                    && std::fs::File::open(&dest)
                        .and_then(|mut f| f.read_exact(&mut header))
                        .is_ok()
                    && if mode == "pdf" {
                        &header == b"%PDF-"
                    } else {
                        header.starts_with(b"PK\x03\x04")
                    },
                "无法核对输出文件格式",
            )?;
            String::new()
        };
        Ok(format!("已核对 {mode} 输出文件 {path} {detail}"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_types_and_names_are_closed() {
        for bad in [
            "", "..", "CON", "a/b", "C:\\x", "a:stream", "%2e%2e", "a.ai", "LPT1",
        ] {
            assert!(filename(bad, "ai").is_err());
        }
        assert_eq!(filename("海报 v2", "ai").unwrap(), "海报 v2.ai");
        assert!(format(Kind::Sheet, "png").is_err());
        assert!(format(Kind::Illustrator, "pdf").is_err());
        assert_eq!(format(Kind::Deck, "pdf").unwrap(), "pdf");
    }
}
