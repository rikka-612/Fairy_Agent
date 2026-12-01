//! Windows capture: foreground window via Win32, selected text via UI Automation.

use super::{PrevFocus, Snapshot};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, SetForegroundWindow};

pub fn capture() -> (Snapshot, PrevFocus) {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut snap = Snapshot::default();
    if hwnd.0.is_null() {
        snap.note = Some("读不到前台窗口".into());
        return (snap, PrevFocus(0));
    }
    snap.window_title = window_title(hwnd);
    snap.app = process_name(hwnd).unwrap_or_default();
    // UIA must run on an MTA thread; a dedicated thread keeps COM state off Tauri's threads.
    snap.selected_text = std::thread::spawn(selected_text).join().ok().flatten().unwrap_or_default();
    (snap, PrevFocus(hwnd.0 as isize))
}

pub fn restore_focus(prev: PrevFocus) {
    if prev.0 != 0 {
        // We are the foreground process at this point, so Windows allows handing focus over.
        unsafe {
            let _ = SetForegroundWindow(HWND(prev.0 as *mut _));
        }
    }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn process_name(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit('\\').next().map(str::to_string)
}

fn selected_text() -> Option<String> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let result = (|| -> windows::core::Result<String> {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let focused = uia.GetFocusedElement()?;
            let pattern = focused.GetCurrentPattern(UIA_TextPatternId)?;
            let text: IUIAutomationTextPattern = pattern.cast()?;
            let ranges = text.GetSelection()?;
            let mut out = String::new();
            for i in 0..ranges.Length()? {
                out.push_str(&ranges.GetElement(i)?.GetText(-1)?.to_string());
            }
            Ok(out)
        })();
        CoUninitialize();
        result.ok()
    }
}
