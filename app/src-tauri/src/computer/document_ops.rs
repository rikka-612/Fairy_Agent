//! A single undoable native edit, followed by the editor's own Save command.
//! Only offered for one clean, bound classic Notepad document. No global keys.
use super::super::{
    observer::{local_text, sensitive, text_digest},
    win_edit::{read, resolve, send},
};
use super::*;

fn save_command(h: HWND) -> Option<usize> {
    let mut candidate = None;
    unsafe {
        let top = GetMenu(h);
        for j in 0..GetMenuItemCount(Some(top)).min(16) {
            let sub = GetSubMenu(top, j);
            if sub.0.is_null() {
                continue;
            }
            for i in 0..GetMenuItemCount(Some(sub)).min(128) {
                let mut a = [0u16; 256];
                let len = GetMenuStringW(sub, i as u32, Some(&mut a), MF_BYPOSITION);
                if len <= 0 {
                    continue;
                }
                let text = String::from_utf16_lossy(&a[..len as usize]);
                if text
                    .split_once('\t')
                    .is_some_and(|(_, k)| k.trim().eq_ignore_ascii_case("ctrl+s"))
                {
                    let id = GetMenuItemID(sub, i);
                    if id == 0 || id >= 65535 || candidate.is_some() {
                        return None;
                    }
                    candidate = Some(id as usize);
                }
            }
        }
    }
    candidate
}
fn editor(s: &Scope) -> Res<HWND> {
    let mut title = [0u16; 512];
    let len = unsafe { GetWindowTextW(s.window(), &mut title) };
    let t = String::from_utf16_lossy(&title[..len.max(0) as usize]);
    let file = s
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("无文档名")?;
    require(
        t.strip_prefix('*')
            .unwrap_or(&t)
            .strip_prefix(file)
            .is_some_and(|end| end.is_empty() || end.starts_with(" - ") || end.starts_with(" — ")),
        "文档标题已改变",
    )?;
    resolve(s.pid, s.id).ok_or("需要唯一的标准可编辑多行文本框".into())
}
// Read-only lanes meet at a barrier. A file hash alone cannot grant a write.
fn verified(s: &Scope) -> Res<(HWND, [u8; 32])> {
    let h = editor(s)?;
    let (ui, disk) = std::thread::scope(|threads| {
        let file = threads.spawn(|| local_text(&s.path));
        let text = read(h).map(|v| text_digest(&v));
        (text, file.join().ok().flatten())
    });
    require(
        ui.is_some() && ui == disk && send(h, 0xb8, 0, 0) == Some(0) && editor(s)? == h,
        "编辑区和文件不一致，或仍有未保存的更改",
    )?;
    Ok((h, ui.unwrap()))
}
pub(super) fn view(s: &mut Scope) -> Res<String> {
    s.stamp = verified(s)?.1;
    save_command(s.window()).ok_or("未找到唯一保存菜单")?;
    Ok(format!(
        r#"窗口 ID {} 是已授权的已存盘文档。需要修改并保存此文档时，优先一次 run_steps，格式 {{"steps":[{{"document_replace":{{"text":"修改后完整全文","save":true}}}}]}}。保留要求不动的原文，使用真实换行。自动检查版本、通过编辑器替换全文并保存，并行核对编辑区和文件。无需再点保存。只读时勿使用。"#,
        s.id
    ))
}
fn replacement(value: &Value) -> Res<String> {
    require(
        value.as_object().is_some_and(|o| o.len() == 2) && value["save"] == true,
        "需要明确保存",
    )?;
    let data = value["text"].as_str().ok_or("需要全文")?;
    require(
        data.len() <= 65536
            && !data.trim().is_empty()
            && !sensitive(data)
            && !data.contains('\0')
            && !data.starts_with('\u{feff}'),
        "内容为空、超限或含敏感数据",
    )?;
    let normalized = data.replace("\r\n", "\n");
    require(!normalized.contains('\r'), "存在单独的回车符")?;
    let body = normalized.replace('\n', "\r\n");
    require(body.encode_utf16().count() <= 16384, "内容过长")?;
    Ok(body)
}
pub(super) fn apply(s: &Scope, v: &Value, stop: &AtomicBool) -> Res<String> {
    let body = replacement(v)?;
    let wanted = text_digest(&body);
    let (h, stamp) = verified(s)?;
    require(stamp == s.stamp && wanted != stamp, "原文已变化或无需修改")?;
    let cmd = save_command(s.window()).ok_or("未找到唯一保存菜单")?;
    let data: Vec<_> = body.encode_utf16().chain([0]).collect();
    s.check(stop)?;
    require(
        send(h, 0xb1, 0, -1).is_some()
            && editor(s)? == h
            && read(h).is_some_and(|t| text_digest(&t) == stamp),
        "未选中原文",
    )?;
    require(
        send(h, 0xc2, 1, data.as_ptr() as isize).is_some(),
        "投递未确认，先核验当前文本",
    )?;
    // The control may publish its new text and modified flag in different
    // messages. Retry reads only, never a replace or a Save command.
    let mut accepted = false;
    for _ in 0..5 {
        s.check(stop)?;
        require(editor(s)? == h, "编辑窗口已变化")?;
        if read(h).is_some_and(|t| t == body) && send(h, 0xb8, 0, 0).is_some_and(|v| v != 0) {
            accepted = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(36));
    }
    require(accepted, "文本或修改标记未确认，未触发保存")?;
    require(
        save_command(s.window()) == Some(cmd)
            && local_text(&s.path) == Some(stamp)
            && editor(s)? == h
            && read(h).is_some_and(|t| t == body),
        "保存前内容、命令或文件已变化",
    )?;
    s.check(stop)?;
    let _ = send(s.window(), WM_COMMAND, cmd, 0);
    for _ in 0..10 {
        s.check(stop)?;
        if matches!(verified(s),Ok((curr,sum)) if curr==h && sum==wanted) {
            return Ok(format!(
                "窗口 ID {} 的替换和保存完成。独立读回文件与编辑区，两处全文逐字匹配请求（统一换行）。\n{}",
                s.id, body
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(35));
    }
    Err("保存结果尚未确认".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replace_requires_explicit_bounded_clean_text() {
        for v in [
            json!({}),
            json!({"text":"abc","save":false}),
            json!({"text":"a\0b","save":true}),
            json!({"text":"abc","save":true,"path":"other"}),
            json!({"text":" ".repeat(12),"save":true}),
            json!({"text":"a".repeat(16385),"save":true}),
        ] {
            assert!(replacement(&v).is_err());
        }
        assert_eq!(
            replacement(&json!({"save":true,"text":"a\nb\r\nc"})).unwrap(),
            "a\r\nb\r\nc"
        );
    }
}
