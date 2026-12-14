//! macOS capture: frontmost app via NSWorkspace (no permission needed), window title and
//! selected text via the Accessibility (AX) API (needs the Accessibility permission).

use super::{PrevFocus, Snapshot};
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use std::ffi::c_void;

type AXUIElementRef = *const c_void;
type AXError = i32;
const AX_SUCCESS: AXError = 0;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> AXError;
}

/// Owned AX element, released on drop.
struct Element(AXUIElementRef);

impl Drop for Element {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

impl Element {
    fn attr(&self, name: &'static str) -> Result<CFType, AXError> {
        let key = CFString::from_static_string(name);
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, key.as_concrete_TypeRef(), &mut value) };
        if err != AX_SUCCESS || value.is_null() {
            return Err(err);
        }
        Ok(unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn string(&self, name: &'static str) -> Option<String> {
        self.attr(name).ok()?.downcast::<CFString>().map(|s| s.to_string())
    }

    /// Read an attribute that may be either a CFURL (e.g. AXURL) or a CFString (e.g. AXDocument).
    fn url_string(&self, name: &'static str) -> Option<String> {
        let v = self.attr(name).ok()?;
        if let Some(s) = v.downcast::<CFString>() {
            return Some(s.to_string());
        }
        if let Some(u) = v.downcast::<core_foundation::url::CFURL>() {
            return Some(u.get_string().to_string());
        }
        None
    }

    fn bool_attr(&self, name: &'static str) -> Option<bool> {
        self.attr(name).ok()?.downcast::<CFBoolean>().map(bool::from)
    }

    /// An attribute whose value is itself an AX element.
    fn element(&self, name: &'static str) -> Result<Element, AXError> {
        let v = self.attr(name)?;
        let ptr = v.as_CFTypeRef();
        std::mem::forget(v); // ownership moves into Element
        Ok(Element(ptr))
    }

    fn children(&self) -> Vec<Element> {
        let Ok(v) = self.attr("AXChildren") else { return Vec::new() };
        let Some(arr) = v.downcast::<core_foundation::array::CFArray>() else { return Vec::new() };
        let mut out = Vec::with_capacity(arr.len() as usize);
        for i in 0..arr.len() {
            if let Some(item) = arr.get(i) {
                let ptr = *item as CFTypeRef;
                if !ptr.is_null() {
                    unsafe { core_foundation::base::CFRetain(ptr) };
                    out.push(Element(ptr));
                }
            }
        }
        out
    }

    fn set_bool(&self, name: &'static str, value: bool) -> AXError {
        let key = CFString::from_static_string(name);
        let v = if value { CFBoolean::true_value() } else { CFBoolean::false_value() };
        unsafe { AXUIElementSetAttributeValue(self.0, key.as_concrete_TypeRef(), v.as_CFTypeRef()) }
    }
}

pub fn ensure_trusted() {
    if unsafe { AXIsProcessTrusted() } {
        return;
    }
    let key = CFString::from_static_string("AXTrustedCheckOptionPrompt");
    let opts = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef() as *const c_void) };
}

pub fn capture() -> (Snapshot, PrevFocus, Option<std::path::PathBuf>) {
    let allow_copy = super::take_copy_fallback();
    let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return (Snapshot { note: Some("读不到前台应用".into()), ..Default::default() }, PrevFocus(0), None);
    };
    let pid = front.processIdentifier();
    let mut snap = Snapshot {
        app: front.localizedName().map(|s| s.to_string()).unwrap_or_default(),
        ..Default::default()
    };
    if !unsafe { AXIsProcessTrusted() } {
        snap.note = Some("未授予「辅助功能」权限，只能读到应用名：系统设置 → 隐私与安全性 → 辅助功能".into());
        return (snap, PrevFocus(pid as isize), None);
    }

    let app = Element(unsafe { AXUIElementCreateApplication(pid) });
    // A hung app would otherwise block us for the 6 s default.
    unsafe { AXUIElementSetMessagingTimeout(app.0, 0.25) };
    // Electron apps (VS Code, Slack, …) only build their AX tree when asked; harmless elsewhere.
    app.set_bool("AXManualAccessibility", true);

    // The window's represented file or folder (editors, Preview, Office, Terminal, …).
    let mut workspace = None;
    let focused_win = match app.element("AXFocusedWindow") {
        Ok(win) => {
            snap.window_title = win.string("AXTitle").unwrap_or_default();
            if let Some(doc) = win.url_string("AXDocument") {
                if doc.starts_with("http://") || doc.starts_with("https://") {
                    snap.url = doc;
                } else if let Some(p) = super::file_url_to_local_path(&doc).or_else(|| {
                    doc.starts_with('/').then(|| std::path::PathBuf::from(&doc))
                }) {
                    if p.is_file() {
                        snap.file_path = p.to_string_lossy().into_owned();
                    }
                    workspace = Some(p);
                }
            }
            Some(win)
        }
        Err(e) => {
            crate::log!("AXFocusedWindow failed for {:?}: AXError {e}", snap.app);
            None
        }
    };
    let bundle = front.bundleIdentifier().map(|b| b.to_string()).unwrap_or_default();
    let is_finder = bundle == "com.apple.finder";
    if workspace.is_none() && is_finder {
        workspace = finder_folder();
    }
    let focused_el = match app.element("AXFocusedUIElement") {
        Ok(focused) => {
            snap.selected_text = focused.string("AXSelectedText").unwrap_or_default();
            Some(focused)
        }
        Err(e) => {
            crate::log!("AXFocusedUIElement failed for {:?}: AXError {e}", snap.app);
            None
        }
    };
    // Silently capture active web URL (for browsers) or open document path (for apps
    // like Adobe Acrobat / WPS / Zotero / Office that omit AXDocument).
    let browser = is_browser_app(&bundle, &snap.app);
    if snap.url.is_empty() && snap.file_path.is_empty() && browser {
        if let Some(u) = browser_url_ax(focused_win.as_ref(), focused_el.as_ref()) {
            snap.url = u;
        }
    }
    if snap.file_path.is_empty() && snap.url.is_empty() && !is_finder && !browser {
        if let Some(p) = open_doc_for_pid(pid, &snap.window_title) {
            snap.file_path = p.to_string_lossy().into_owned();
            if workspace.is_none() {
                workspace = Some(p);
            }
        }
    }
    // SwiftUI (e.g. ChatGPT desktop), Electron, and custom-drawn views often omit
    // AXSelectedText on AXFocusedUIElement: copy via Cmd+C and restore the pasteboard.
    if snap.selected_text.trim().is_empty() && allow_copy {
        let app_l = snap.app.to_lowercase();
        let is_self = pid == std::process::id() as i32;
        if !is_self && !NO_COPY_APPS.iter().any(|t| app_l.contains(t)) {
            if let Some(text) = copy_selection() {
                snap.selected_text = text;
            }
        }
    }
    (snap, PrevFocus(pid as isize), workspace)
}

const NO_COPY_APPS: &[&str] = &[
    "terminal", "iterm", "warp", "alacritty", "kitty", "wezterm", "ghostty", "hyper",
];

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, virtual_key: u16, key_down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

/// Read the frontmost app's selection by posting Cmd+C, then restore the pasteboard.
fn copy_selection() -> Option<String> {
    crate::kit::clip::quiet_for(std::time::Duration::from_secs(2));
    const VK_C: u16 = 8; // kVK_ANSI_C
    const FLAG_COMMAND: u64 = 0x0010_0000; // kCGEventFlagMaskCommand
    const HID_EVENT_TAP: u32 = 0; // kCGHIDEventTap

    unsafe {
        let pb_cls = AnyClass::get(c"NSPasteboard")?;
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return None;
        }
        let before: isize = msg_send![pb, changeCount];

        // Snapshot current pasteboard types & raw bytes so we can restore them untouched.
        let mut saved: Vec<(String, Vec<u8>)> = Vec::new();
        let types: *mut AnyObject = msg_send![pb, types];
        if !types.is_null() {
            let count: usize = msg_send![types, count];
            for i in 0..count {
                let t: *mut AnyObject = msg_send![types, objectAtIndex: i];
                if t.is_null() {
                    continue;
                }
                let data: *mut AnyObject = msg_send![pb, dataForType: t];
                if data.is_null() {
                    continue;
                }
                let t_cstr: *const std::ffi::c_char = msg_send![t, UTF8String];
                if t_cstr.is_null() {
                    continue;
                }
                let t_str = std::ffi::CStr::from_ptr(t_cstr).to_string_lossy().into_owned();
                let len: usize = msg_send![data, length];
                let ptr: *const u8 = msg_send![data, bytes];
                if !ptr.is_null() && len > 0 {
                    saved.push((t_str, std::slice::from_raw_parts(ptr, len).to_vec()));
                }
            }
        }

        // Post Cmd+C (explicitly overriding modifier flags so Option from the hotkey doesn't leak).
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), VK_C, true);
        let up = CGEventCreateKeyboardEvent(std::ptr::null(), VK_C, false);
        if down.is_null() || up.is_null() {
            if !down.is_null() { CFRelease(down); }
            if !up.is_null() { CFRelease(up); }
            return None;
        }
        CGEventSetFlags(down, FLAG_COMMAND);
        CGEventSetFlags(up, FLAG_COMMAND);
        CGEventPost(HID_EVENT_TAP, down);
        CGEventPost(HID_EVENT_TAP, up);
        CFRelease(down);
        CFRelease(up);

        // Wait up to ~150 ms for the frontmost app to update the pasteboard.
        let mut changed = false;
        for _ in 0..15 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let now: isize = msg_send![pb, changeCount];
            if now != before {
                changed = true;
                break;
            }
        }
        if !changed {
            return None;
        }

        let str_type = ns_string("public.utf8-plain-text");
        let copied: *mut AnyObject = if !str_type.is_null() {
            msg_send![pb, stringForType: str_type]
        } else {
            std::ptr::null_mut()
        };
        let text = if !copied.is_null() {
            let cstr: *const std::ffi::c_char = msg_send![copied, UTF8String];
            if !cstr.is_null() {
                Some(std::ffi::CStr::from_ptr(cstr).to_string_lossy().into_owned())
            } else {
                None
            }
        } else {
            None
        };

        // Restore the original pasteboard contents.
        let _: isize = msg_send![pb, clearContents];
        let data_cls = AnyClass::get(c"NSData");
        if let Some(data_cls) = data_cls {
            for (t_str, bytes) in saved {
                let ns_t = ns_string(&t_str);
                if ns_t.is_null() {
                    continue;
                }
                let ns_d: *mut AnyObject = msg_send![data_cls, dataWithBytes: bytes.as_ptr() as *const c_void, length: bytes.len()];
                if !ns_d.is_null() {
                    let _: bool = msg_send![pb, setData: ns_d, forType: ns_t];
                }
            }
        }

        text.filter(|s| !s.trim().is_empty())
    }
}

pub(crate) unsafe fn ns_string(s: &str) -> *mut AnyObject {
    let Some(cls) = AnyClass::get(c"NSString") else { return std::ptr::null_mut() };
    let Ok(cs) = std::ffi::CString::new(s) else { return std::ptr::null_mut() };
    unsafe { msg_send![cls, stringWithUTF8String: cs.as_ptr()] }
}

/// "file:///Users/me/My%20Project/" → /Users/me/My Project/
pub(crate) fn file_url_to_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8(out).ok()?.into())
}

/// Finder's front window folder. Finder has no AXDocument; AppleScript asks it
/// directly (macOS asks the user once to allow controlling Finder).
fn finder_folder() -> Option<std::path::PathBuf> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", "tell application \"Finder\" to if (count of Finder windows) > 0 then POSIX path of (target of front Finder window as alias)"])
        .output()
        .ok()?;
    let path = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!path.is_empty()).then(|| path.into())
}

pub fn front() -> PrevFocus {
    let pid = NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()).unwrap_or(0);
    PrevFocus(pid as isize)
}

pub fn restore_focus(prev: PrevFocus) {
    if prev.0 <= 0 || prev.0 as u32 == std::process::id() {
        return;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(prev.0 as i32) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

// ---------- window screenshot ----------

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> core_foundation::array::CFArrayRef;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
}

/// Lightweight background probe: frontmost app, window title, workspace path,
/// fullscreen state, and seconds since last user input. Never reads selected text,
/// never runs AppleScript, never captures a screenshot.
pub fn probe_ambient() -> (super::AmbientSample, Option<std::path::PathBuf>) {
    // kCGEventSourceStateCombinedSessionState = 0, kCGAnyInputEventType = !0u32
    let idle_secs = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) }.max(0.0) as u64;
    let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return (super::AmbientSample { idle_secs, ..Default::default() }, None);
    };
    let pid = front.processIdentifier();
    let is_self = pid > 0 && pid as u32 == std::process::id();
    let mut sample = super::AmbientSample {
        app: front.localizedName().map(|s| s.to_string()).unwrap_or_default(),
        idle_secs,
        is_self,
        ..Default::default()
    };
    if is_self || !unsafe { AXIsProcessTrusted() } {
        return (sample, None);
    }
    let app = Element(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(app.0, 0.15) };
    let mut workspace = None;
    if let Ok(win) = app.element("AXFocusedWindow") {
        sample.window_title = win.string("AXTitle").unwrap_or_default();
        sample.fullscreen = win.bool_attr("AXFullScreen").unwrap_or(false);
        workspace = win.string("AXDocument").and_then(|u| file_url_to_path(&u));
    }
    (sample, workspace)
}

pub(crate) struct WindowInfo {
    pub id: u32,
    pub title: Option<String>,
    pub bounds: (f64, f64, f64, f64),
}

/// Window Server order, front to back. AX titles can be available even when this
/// list redacts titles because Screen Recording permission hasn't been granted.
pub(crate) fn windows_for_pid(pid: i32, on_screen: bool) -> Vec<WindowInfo> {
    use core_foundation::{array::CFArray, number::CFNumber};
    let list = unsafe { CGWindowListCopyWindowInfo(16 | u32::from(on_screen), 0) };
    if list.is_null() {
        return Vec::new();
    }
    let windows: CFArray<CFDictionary<CFString, CFType>> = unsafe { CFArray::wrap_under_create_rule(list) };
    let field = |d: &CFDictionary<CFString, CFType>, key: &'static str| {
        d.find(CFString::from_static_string(key)).map(|v| (*v).clone())
    };
    let number = |d: &CFDictionary<CFString, CFType>, k| field(d, k)?.downcast::<CFNumber>();
    windows.iter().filter_map(|w| {
        if number(&w, "kCGWindowOwnerPID")?.to_i64()? != i64::from(pid)
            || number(&w, "kCGWindowLayer")?.to_i64()? != 0
        {
            return None;
        }
        let id = u32::try_from(number(&w, "kCGWindowNumber")?.to_i64()?).ok()?;
        let untyped = field(&w, "kCGWindowBounds")?.downcast::<CFDictionary>()?;
        let bounds = unsafe { CFDictionary::<CFString, CFType>::wrap_under_get_rule(untyped.as_concrete_TypeRef()) };
        let coordinate = |key| number(&bounds, key)?.to_f64();
        let title = field(&w, "kCGWindowName").and_then(|v| v.downcast::<CFString>()).map(|s| s.to_string());
        Some(WindowInfo {
            id,
            title,
            bounds: (coordinate("X")?, coordinate("Y")?, coordinate("Width")?, coordinate("Height")?),
        })
    }).collect()
}

/// The app owning the frontmost normal on-screen window other than `exclude`'s.
pub(crate) fn topmost_other_pid(exclude: i32) -> Option<i32> {
    use core_foundation::{array::CFArray, number::CFNumber};
    let list = unsafe { CGWindowListCopyWindowInfo(16 | 1, 0) };
    if list.is_null() {
        return None;
    }
    let windows: CFArray<CFDictionary<CFString, CFType>> = unsafe { CFArray::wrap_under_create_rule(list) };
    let number = |d: &CFDictionary<CFString, CFType>, key: &'static str| {
        d.find(CFString::from_static_string(key)).and_then(|v| (*v).clone().downcast::<CFNumber>()).and_then(|n| n.to_i64())
    };
    windows.iter().find_map(|w| {
        let pid = number(&w, "kCGWindowOwnerPID")?;
        (pid != i64::from(exclude) && number(&w, "kCGWindowLayer")? == 0).then_some(pid as i32)
    })
}

/// The main window of app `pid` (frontmost on-screen, normal layer), as an image.
pub fn window_image(pid: i32) -> Option<image::DynamicImage> {
    window_image_by_id(windows_for_pid(pid, true).first()?.id)
}

/// Capture the exact window selected by the caller.
pub(crate) fn window_image_by_id(id: u32) -> Option<image::DynamicImage> {
    screencapture(&["-l", &id.to_string()])
}

/// The whole main display, menu bar and Dock included.
pub(crate) fn screen_image() -> Option<image::DynamicImage> {
    screencapture(&["-m"])
}

fn screencapture(what: &[&str]) -> Option<image::DynamicImage> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ASKED: AtomicBool = AtomicBool::new(false);

    if !unsafe { CGPreflightScreenCaptureAccess() } {
        if !ASKED.swap(true, Ordering::SeqCst) {
            crate::log!("screenshot: no Screen Recording permission, asking");
            unsafe { CGRequestScreenCaptureAccess() };
        }
        return None;
    }
    // One file per capture: the panel, Computer Use and the companion may capture at the
    // same time and must not read each other's image.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("rikka-shot-{}-{n}.jpg", std::process::id()));
    let ok = match std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-o", "-t", "jpg"])
        .args(what)
        .arg(&path)
        .output()
    {
        Ok(o) if o.status.success() => true,
        Ok(o) => {
            crate::log!("screenshot: screencapture failed: {}", String::from_utf8_lossy(&o.stderr).trim());
            false
        }
        Err(e) => {
            crate::log!("screenshot: screencapture did not run: {e}");
            false
        }
    };
    let bytes = ok.then(|| std::fs::read(&path).ok()).flatten();
    let _ = std::fs::remove_file(&path);
    image::load_from_memory(&bytes?).ok()
}

// ---------- silent browser URL & open-document detection ----------

fn is_browser_app(bundle: &str, app_name: &str) -> bool {
    let b = bundle.to_lowercase();
    let a = app_name.to_lowercase();
    matches!(
        b.as_str(),
        "com.apple.safari"
            | "com.apple.safaritechnologypreview"
            | "com.google.chrome"
            | "com.google.chrome.canary"
            | "com.google.chrome.beta"
            | "com.microsoft.edgemac"
            | "com.brave.browser"
            | "company.thebrowser.browser"
            | "company.thebrowser.dia"
            | "org.mozilla.firefox"
            | "com.operasoftware.opera"
            | "com.vivaldi.vivaldi"
            | "com.kagi.kagimacos"
            | "app.zen-browser.zen"
            | "ai.perplexity.comet"
    ) || ["safari", "chrome", "edge", "firefox", "brave", "vivaldi", "opera", "orion", "arc", "comet"]
        .iter()
        .any(|k| a == *k || a.contains(&format!(" {k}")) || a.starts_with(&format!("{k} ")))
}

/// Read the active tab's URL via Accessibility (no AppleScript / Automation prompt).
fn browser_url_ax(win: Option<&Element>, focused: Option<&Element>) -> Option<String> {
    // 1. Fast path: walk up from AXFocusedUIElement to AXWebArea and read AXURL.
    if let Some(el) = focused {
        if let Some(u) = el.url_string("AXURL").and_then(|s| normalize_browser_url(&s)) {
            return Some(u);
        }
        let mut cur = el.element("AXParent").ok();
        for _ in 0..12 {
            let Some(node) = cur else { break };
            if node.string("AXRole").as_deref() == Some("AXWebArea") {
                if let Some(u) = node.url_string("AXURL").and_then(|s| normalize_browser_url(&s)) {
                    return Some(u);
                }
            }
            cur = node.element("AXParent").ok();
        }
    }
    // 2. Bounded BFS from AXFocusedWindow for AXWebArea (AXURL) or address bar (AXValue).
    let win = win?;
    let mut queue: std::collections::VecDeque<(Element, usize)> = std::collections::VecDeque::new();
    for c in win.children() {
        queue.push_back((c, 1));
    }
    let mut visited = 0usize;
    let mut addr_fallback: Option<String> = None;
    while let Some((node, depth)) = queue.pop_front() {
        visited += 1;
        if visited > 90 {
            break;
        }
        let role = node.string("AXRole").unwrap_or_default();
        if role == "AXWebArea" {
            if let Some(u) = node.url_string("AXURL").and_then(|s| normalize_browser_url(&s)) {
                return Some(u);
            }
            continue;
        }
        if addr_fallback.is_none() && (role == "AXTextField" || role == "AXComboBox") {
            let desc = node.string("AXDescription").unwrap_or_default().to_lowercase();
            let id = node.string("AXIdentifier").unwrap_or_default().to_lowercase();
            let sub = node.string("AXSubrole").unwrap_or_default();
            let looks_like_bar = sub == "AXSearchField"
                || id.contains("address")
                || id.contains("url")
                || desc.contains("address")
                || desc.contains("url")
                || desc.contains("地址")
                || desc.contains("网址");
            if looks_like_bar {
                if let Some(val) = node.string("AXValue").and_then(|s| normalize_browser_url(&s)) {
                    addr_fallback = Some(val);
                }
            }
        }
        if depth < 8 && matches!(
            role.as_str(),
            "AXGroup" | "AXSplitGroup" | "AXTabGroup" | "AXScrollArea" | "AXToolbar" | "AXSheet" | "AXLayoutArea"
        ) {
            for c in node.children() {
                queue.push_back((c, depth + 1));
            }
        }
    }
    addr_fallback
}

fn normalize_browser_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("file://") {
        return Some(s.to_string());
    }
    // Reject internal browser schemes (chrome://, about:, safari-resource:, etc.).
    if s.contains("://") || s.starts_with("about:") || s.starts_with("javascript:") || s.starts_with("data:") {
        return None;
    }
    // Bare host/path from Safari/Chrome address bar (e.g. "arxiv.org/abs/2401.12345").
    let host = s.split('/').next().unwrap_or("");
    if host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')) {
        return Some(format!("https://{s}"));
    }
    None
}

/// Inspect open regular file descriptors of `pid` via macOS `libproc` (zero subprocess,
/// <1 ms) and pick the open document matching `window_title`.
fn open_doc_for_pid(pid: i32, window_title: &str) -> Option<std::path::PathBuf> {
    const PROC_PIDLISTFDS: i32 = 1;
    const PROX_FDTYPE_VNODE: u32 = 1;
    const PROC_PIDFDVNODEPATHINFO: i32 = 2;
    const VNODE_PATH_INFO_SIZE: usize = 1200;
    const VIP_PATH_OFFSET: usize = 176;
    const VIP_PATH_LEN: usize = 1024;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ProcFdInfo {
        proc_fd: i32,
        proc_fdtype: u32,
    }

    unsafe extern "C" {
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, buffersize: i32) -> i32;
        fn proc_pidfdinfo(pid: i32, fd: i32, flavor: i32, buffer: *mut c_void, buffersize: i32) -> i32;
    }

    let needed = unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let count = (needed as usize / std::mem::size_of::<ProcFdInfo>()).min(2048);
    let mut fds = vec![ProcFdInfo::default(); count];
    let got = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            (fds.len() * std::mem::size_of::<ProcFdInfo>()) as i32,
        )
    };
    if got <= 0 {
        return None;
    }
    let n = (got as usize / std::mem::size_of::<ProcFdInfo>()).min(fds.len());
    let home = super::home_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut buf = [0u8; VNODE_PATH_INFO_SIZE];
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();

    for fd in &fds[..n] {
        if fd.proc_fdtype != PROX_FDTYPE_VNODE {
            continue;
        }
        let r = unsafe {
            proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                buf.as_mut_ptr().cast(),
                VNODE_PATH_INFO_SIZE as i32,
            )
        };
        if r <= VIP_PATH_OFFSET as i32 {
            continue;
        }
        let slice = &buf[VIP_PATH_OFFSET..VIP_PATH_OFFSET + VIP_PATH_LEN];
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        let Ok(raw) = std::str::from_utf8(&slice[..end]) else { continue };
        if !is_user_doc_path(raw, &home) {
            continue;
        }
        let p = unwrap_office_lock(std::path::Path::new(raw));
        if p.is_file() && !candidates.contains(&p) {
            candidates.push(p);
        }
    }

    // Best match by window title first.
    if let Some((best, score)) = candidates
        .iter()
        .map(|p| (p, super::title_match_score(p, window_title)))
        .max_by_key(|&(_, s)| s)
    {
        if score > 0 {
            return Some(best.clone());
        }
    }
    // Fallback: if the app holds exactly one readable document open, use it.
    let docs: Vec<_> = candidates
        .into_iter()
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .is_some_and(|e| super::is_readable_doc_ext(&e))
        })
        .collect();
    if docs.len() == 1 {
        return docs.into_iter().next();
    }
    None
}

fn is_user_doc_path(raw: &str, home: &str) -> bool {
    if !raw.starts_with('/') {
        return false;
    }
    for skip in [
        "/System/", "/Library/", "/usr/", "/bin/", "/sbin/", "/dev/", "/private/var/", "/Applications/",
    ] {
        if raw.starts_with(skip) {
            return false;
        }
    }
    if raw.contains(".app/Contents/") || raw.contains("/Library/Caches/")
        || raw.contains("/Library/Application Support/")
        || raw.contains("/Library/Containers/")
        || raw.contains("/Library/Group Containers/")
        || raw.contains("/Library/Preferences/")
        || raw.contains("/Library/Logs/")
        || raw.contains("/.git/")
    {
        return false;
    }
    // Require either under user's home or on an external volume / /tmp.
    (!home.is_empty() && raw.starts_with(home)) || raw.starts_with("/Volumes/") || raw.starts_with("/tmp/")
}

/// Word/PowerPoint/Excel create `~$foo.docx` lock files alongside `foo.docx`.
fn unwrap_office_lock(path: &std::path::Path) -> std::path::PathBuf {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if let Some(real) = name.strip_prefix("~$") {
            let sibling = path.with_file_name(real);
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_browser_urls() {
        assert_eq!(normalize_browser_url("https://arxiv.org/abs/2401.12345"), Some("https://arxiv.org/abs/2401.12345".into()));
        assert_eq!(normalize_browser_url("arxiv.org/abs/2401.12345"), Some("https://arxiv.org/abs/2401.12345".into()));
        assert_eq!(normalize_browser_url("file:///Users/me/paper.pdf"), Some("file:///Users/me/paper.pdf".into()));
        assert_eq!(normalize_browser_url("chrome://settings"), None);
        assert_eq!(normalize_browser_url("about:blank"), None);
        assert_eq!(normalize_browser_url("not a url"), None);
    }
}
