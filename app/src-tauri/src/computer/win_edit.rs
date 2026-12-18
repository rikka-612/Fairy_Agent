//! Use only the sole standard multi-line edit of the already-observed window.
//! WM_SETTEXT can clear EM_GETMODIFY even though the backing file is unchanged.
use super::Observation;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::*,
    },
    core::{PCWSTR, w},
};
pub(super) fn send(h: HWND, msg: u32, w: usize, l: isize) -> Option<usize> {
    let mut value = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            120,
            Some(&mut value),
        )
    };
    (ok.0 != 0).then_some(value)
}
fn editor(o: &Observation) -> Option<HWND> {
    resolve(o.target.pid, o.target.id)
}
pub(super) fn resolve(pid_expected: i64, id: i64) -> Option<HWND> {
    if id == 0 || pid_expected <= 0 {
        return None;
    }
    let p = HWND(id as *mut _);
    unsafe {
        let h = FindWindowExW(Some(p), None, w!("Edit"), PCWSTR::null()).ok()?;
        if FindWindowExW(Some(p), Some(h), w!("Edit"), PCWSTR::null()).is_ok() {
            return None;
        }
        let mut pid = 0;
        let style = GetWindowLongW(h, GWL_STYLE);
        if GetWindowThreadProcessId(h, Some(&mut pid)) == 0
            || i64::from(pid) != pid_expected
            || !IsWindowVisible(h).as_bool()
            || GetAncestor(h, GA_ROOT) != p
            || style & (ES_MULTILINE | ES_PASSWORD | ES_READONLY) != ES_MULTILINE
        {
            return None;
        }
        if send(h, 0xd2, 0, 0)? != 0 {
            return None;
        }
        Some(h)
    }
}
pub(super) fn read(h: HWND) -> Option<String> {
    let size = send(h, WM_GETTEXTLENGTH, 0, 0)?;
    if size == 0 || size > 16384 {
        return None;
    }
    let mut data = vec![0u16; size + 1];
    if send(h, WM_GETTEXT, data.len(), data.as_mut_ptr() as isize)? != size {
        return None;
    }
    let text = String::from_utf16(&data[..size]).ok()?;
    (!super::observer::sensitive(&text)).then_some(text)
}
pub(super) fn visible(o: &Observation) -> Option<String> {
    let h = editor(o)?;
    let s = read(h)?;
    (editor(o) == Some(h)).then_some(s)
}
// This is part of executing the user's explicit set-value operation. No save,
// global keystroke or text substitution. The observer cannot invoke it.
pub(super) fn mark_changed(o: &Observation, expected: &str) -> bool {
    let Some(h) = editor(o) else {
        return false;
    };
    if send(h, 0xb8, 0, 0) != Some(0) || expected.is_empty() {
        return false;
    }
    let Some(text) = read(h) else {
        return false;
    };
    if text.replace("\r\n", "\n") != expected.replace("\r\n", "\n") || editor(o) != Some(h) {
        return false;
    }
    send(h, 0xb9, 1, 0).is_some() && send(h, 0xb8, 0, 0).is_some_and(|v| v != 0)
}
