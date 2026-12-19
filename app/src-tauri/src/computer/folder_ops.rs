//! Copy and rename operations on the folder actively displayed by Windows Explorer.
//! The source listing and any destinations must be immediate visible children.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::windows::fs::MetadataExt,
};
use windows::{
    Win32::{System::Variant::VARIANT, UI::Shell::*},
    core::HSTRING,
};

pub(super) fn location(id: i64) -> Res<PathBuf> {
    let mut matched = None;
    let shell: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.map_err(err)?;
    for index in 0..unsafe { shell.Count() }.map_err(err)? {
        let Ok(obj) = (unsafe { shell.Item(&VARIANT::from(index)) }) else {
            continue;
        };
        let Ok(browser) = obj.cast::<IWebBrowserApp>() else {
            continue;
        };
        if unsafe { browser.HWND() }
            .ok()
            .is_none_or(|h| h.0 as i64 != id)
        {
            continue;
        }
        let url = unsafe { browser.LocationURL() }.map_err(err)?.to_string();
        let target = tauri::Url::parse(&url)
            .ok()
            .and_then(|u| u.to_file_path().ok());
        let target = target.ok_or("无法确认当前文件夹")?;
        if matched.as_ref().is_some_and(|old| old != &target) {
            return Err("窗口下存在多个文件夹，无法确认当前标签页".into());
        }
        matched = Some(target);
    }
    matched.ok_or_else(|| "无法证明 Explorer 正在显示该文件夹，请重新观察".to_owned())
}
fn active(s: &Scope) -> Res<()> {
    require(location(s.id)? == s.path, "当前文件夹已经改变，请重新观察")
}
pub(super) fn simple(n: &str) -> bool {
    let stem = n
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !n.is_empty()
        && n.chars().count() <= 180
        && n.trim() == n
        && !n.ends_with('.')
        && !n.contains(['\\', '/', ':', '*', '?', '<', '>', '"', '|'])
        && !n.chars().any(|c| c.is_control())
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}
fn content(path: &Path) -> Res<[u8; 32]> {
    require(local(path, false), "必须是本地普通文件")?;
    let size = path.metadata().map_err(|_| "读取元数据失败")?.len();
    require(size <= 8 * 1024 * 1024, "文件超出单次核验大小限制")?;
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x200000)
        .open(path)
        .map_err(|_| "无法核验文件")?;
    let mut v = Vec::new();
    f.take(size + 1)
        .read_to_end(&mut v)
        .map_err(|_| "文件未读完")?;
    require(v.len() as u64 == size, "文件变化")?;
    Ok(Sha256::digest(v).into())
}
fn names(root: &Path) -> Res<Vec<(String, bool)>> {
    let mut list = Vec::new();
    for entry in std::fs::read_dir(root)
        .map_err(|_| "文件夹不可读")?
        .take(257)
    {
        let entry = entry.map_err(|_| "文件夹已变化")?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !simple(&name) {
            continue;
        }
        let meta = entry.metadata().map_err(|_| "无法读取条目")?;
        if meta.file_attributes() & (0x2 | 0x4 | 0x400 | 0x1000 | 0x40000 | 0x400000) != 0 {
            continue;
        }
        list.push((name, meta.is_dir()));
    }
    require(list.len() <= 256, "条目过多，请分组选择")?;
    list.sort();
    Ok(list)
}
pub(super) fn view(scope: &mut Scope) -> Res<String> {
    active(scope)?;
    let list = names(&scope.path)?;
    scope.stamp = Sha256::digest(json!(list).to_string()).into();
    let mut s = format!(
        "窗口 ID {} 的原生批处理可用。优先一次调用 run_steps，格式 {{\"steps\":[{{\"folder_copy\":{{\"子目录名\":[\"文件全名\",[\"文件全名\",\"副本的新名字\"]]}}}}]}}。每组填完整实际名称，可含多个目录；只用 Windows 外壳复制，不覆盖、不移动。会自动新建子目录并逐文件核验。\n",
        scope.id
    );
    for (n, dir) in list {
        if !super::super::observer::sensitive(&n) {
            s.push_str(&format!("{} {}\n", if dir { "目录" } else { "文件" }, n));
        }
    }
    Ok(s)
}
fn shell(p: &Path) -> Res<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None) }.map_err(err)
}
fn op(s: &Scope) -> Res<IFileOperation> {
    let op: IFileOperation =
        unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER) }.map_err(err)?;
    unsafe {
        op.SetOwnerWindow(s.window()).map_err(err)?;
        op.SetOperationFlags(
            FOF_SILENT
                | FOF_NOERRORUI
                | FOFX_EARLYFAILURE
                | FOF_RENAMEONCOLLISION
                | FOFX_ADDUNDORECORD,
        )
        .map_err(err)?;
    }
    Ok(op)
}
fn perform(op: IFileOperation) -> Res<()> {
    unsafe {
        op.PerformOperations().map_err(err)?;
        require(
            !op.GetAnyOperationsAborted().map_err(err)?.as_bool(),
            "已中止。请先核对已完成的部分",
        )
    }
}
pub(super) fn apply(s: &Scope, plan: &Value, stop: &AtomicBool) -> Res<String> {
    active(s)?;
    let list = names(&s.path)?;
    let current: [u8; 32] = Sha256::digest(json!(list).to_string()).into();
    require(current == s.stamp, "目录快照已过期")?;
    let groups = plan.as_object().ok_or("请按子目录分组")?;
    require((1..=16).contains(&groups.len()), "目录组数超限")?;
    let mut names_seen = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut copies = Vec::new();
    let mut dirs = BTreeMap::new();
    for (dir, values) in groups {
        require(
            simple(dir) && names_seen.insert(dir.to_lowercase()),
            "子目录名称不合法或重复",
        )?;
        let sub = s.path.join(dir);
        let exists = sub.try_exists().map_err(|_| "无法检查目录")?;
        require(
            !exists || (local(&sub, true) && list.contains(&(dir.clone(), true))),
            "需使用可见子目录",
        )?;
        let files = values.as_array().ok_or("每组需为数组")?;
        require(
            !files.is_empty() && copies.len() + files.len() <= 48,
            "单批最多 48 个文件",
        )?;
        for file in files {
            let (src, dst) = if let Some(n) = file.as_str() {
                (n, n)
            } else if let Some(pair) = file.as_array().filter(|v| v.len() == 2) {
                (
                    pair[0].as_str().ok_or("源文件名")?,
                    pair[1].as_str().ok_or("副本名")?,
                )
            } else {
                return Err("文件应为名字或两个名字的数组".into());
            };
            require(
                simple(src)
                    && simple(dst)
                    && list.contains(&(src.to_string(), false))
                    && Path::new(src).extension() == Path::new(dst).extension()
                    && targets.insert((dir.to_lowercase(), dst.to_lowercase())),
                "请使用可见文件名，保持扩展名并检查重复项",
            )?;
            let from = s.path.join(src);
            let dest = sub.join(dst);
            require(
                !dest.try_exists().map_err(|_| "目标不可访问")?,
                "目标已存在，不得覆盖。请仅选择缺少的文件",
            )?;
            copies.push((
                from,
                sub.clone(),
                dst.to_owned(),
                content(&s.path.join(src))?,
            ));
        }
        dirs.insert(dir.to_owned(), exists);
    }
    s.check(stop)?;
    active(s)?;
    if dirs.values().any(|v| !*v) {
        let parent = shell(&s.path)?;
        let mkdir = op(s)?;
        for (dir, exists) in &dirs {
            if !*exists {
                unsafe {
                    mkdir.NewItem(
                        &parent,
                        0x10,
                        &HSTRING::from(dir.as_str()),
                        PCWSTR::null(),
                        None,
                    )
                }
                .map_err(err)?;
            }
        }
        perform(mkdir)?;
    }
    s.check(stop)?;
    active(s)?;
    let batch = op(s)?;
    for (src, sub, dst, stamp) in &copies {
        require(
            local(sub, true)
                && content(src)? == *stamp
                && !sub.join(dst).try_exists().map_err(|_| "目标不可访问")?,
            "复制前目录或内容发生变化",
        )?;
        unsafe {
            batch.CopyItem(
                &shell(src)?,
                &shell(sub)?,
                &HSTRING::from(dst.as_str()),
                None,
            )
        }
        .map_err(err)?;
    }
    s.check(stop)?;
    perform(batch)?;
    // Read independent receipts in a bounded fan-out. A single failure
    // invalidates the whole receipt, never replay an incomplete operation.
    for part in copies.chunks(4) {
        std::thread::scope(|threads| -> Res<()> {
            let jobs: Vec<_> = part
                .iter()
                .map(|(src, sub, dst, stamp)| {
                    threads.spawn(move || -> Res<()> {
                        require(
                            content(src)? == *stamp && content(&sub.join(dst))? == *stamp,
                            "副本或原件未通过校验",
                        )
                    })
                })
                .collect();
            for job in jobs {
                job.join().map_err(|_| "校验线程失败")??;
            }
            Ok(())
        })?;
    }
    let mut reply = format!(
        "窗口 ID {} 的 Windows 外壳已复制并校验 {} 个文件，源文件与副本 SHA-256 全部一致。\n",
        s.id,
        copies.len()
    );
    for dir in dirs.keys() {
        let items: Vec<_> = names(&s.path.join(dir))?.into_iter().map(|v| v.0).collect();
        reply.push_str(&format!(
            "{} 共 {} 个条目 {}\n",
            dir,
            items.len(),
            json!(items)
        ));
    }
    Ok(reply)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_single_components() {
        for n in [
            "",
            "..",
            "C:\\dir",
            "a/b",
            "nul",
            "lpt2.txt",
            "r:stream",
            "x.",
            "first\nsecond",
        ] {
            assert!(!simple(n));
        }
        assert!(simple("项目 计划 01.txt"));
    }
}
fn renames(plan: &Value, listing: &[(String, bool)]) -> Res<Vec<(String, String)>> {
    let m = plan["rename"]
        .as_object()
        .ok_or("rename 需要旧文件名到新文件名的映射")?;
    require(
        plan.as_object().is_some_and(|o| o.len() == 1) && (1..=32).contains(&m.len()),
        "请一次重命名 1 至 32 个普通文件",
    )?;
    let mut used: BTreeSet<_> = listing.iter().map(|(n, _)| n.to_lowercase()).collect();
    m.iter()
        .map(|(a, v)| {
            let b = v.as_str().ok_or("新名称必须是字符串")?;
            require(
                simple(a)
                    && simple(b)
                    && !super::super::observer::sensitive(a)
                    && !super::super::observer::sensitive(b)
                    && listing.iter().any(|(n, d)| !d && n == a)
                    && Path::new(a).extension() == Path::new(b).extension()
                    && used.insert(b.to_lowercase()),
                "存在冲突、非可见源文件、跨目录或扩展名变化。整批未执行",
            )?;
            Ok((a.clone(), b.to_owned()))
        })
        .collect()
}
pub(super) fn organize(s: &Scope, plan: &Value, stop: &AtomicBool) -> Res<String> {
    active(s)?;
    let list = names(&s.path)?;
    let current: [u8; 32] = Sha256::digest(json!(list).to_string()).into();
    require(current == s.stamp, "文件夹已变化")?;
    let changes = renames(plan, &list)?;
    let batch = op(s)?;
    let mut checks = Vec::new();
    for (a, b) in &changes {
        s.check(stop)?;
        let old = s.path.join(a);
        let new = s.path.join(b);
        let hash = content(&old)?;
        require(!new.try_exists().map_err(|_| "目标不可访问")?, "目标已存在")?;
        unsafe { batch.RenameItem(&shell(&old)?, &HSTRING::from(b.as_str()), None) }
            .map_err(err)?;
        checks.push((old, new, hash));
    }
    active(s)?;
    for (a, b, h) in &checks {
        require(
            content(a)? == *h && !b.try_exists().map_err(|_| "目标不可访问")?,
            "重命名前目录发生变化",
        )?;
    }
    s.check(stop)?;
    perform(batch)?;
    for (a, b, h) in checks {
        require(
            !a.try_exists().map_err(|_| "旧名不可核验")? && content(&b)? == h,
            "重命名未全部核实，请重新观察",
        )?;
    }
    Ok(format!(
        "Windows 外壳已重命名并校验 {} 个文件。{}",
        changes.len(),
        json!(changes)
    ))
}
#[cfg(test)]
mod rename_tests {
    use super::*;
    #[test]
    fn deny_collisions_or_paths_before_any_change() {
        let l = vec![
            ("q.txt".into(), false),
            ("z.txt".into(), false),
            ("folder".into(), true),
        ];
        for n in [
            "z.txt",
            "Z.txt",
            "q.TXT",
            "q.html",
            "../a.txt",
            "con.txt",
            "h.txt:other.txt",
            "a.txt.",
        ] {
            assert!(renames(&json!({"rename":{"q.txt":n}}), &l).is_err());
        }
        assert!(renames(&json!({"rename":{"q.txt":"a.txt","z.txt":"A.txt"}}), &l).is_err());
        assert!(renames(&json!({"rename":{"q.txt":"a.txt","z.txt":"b.txt"}}), &l).is_ok());
    }
}
