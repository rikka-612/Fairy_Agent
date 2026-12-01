//! macOS capture: frontmost app via NSWorkspace (no permission needed), window title and
//! selected text via the Accessibility (AX) API (needs the Accessibility permission).

use super::{PrevFocus, Snapshot};
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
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

    /// An attribute whose value is itself an AX element.
    fn element(&self, name: &'static str) -> Result<Element, AXError> {
        let v = self.attr(name)?;
        let ptr = v.as_CFTypeRef();
        std::mem::forget(v); // ownership moves into Element
        Ok(Element(ptr))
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

    // The window's represented file or folder (editors, Terminal's current directory).
    let mut workspace = None;
    match app.element("AXFocusedWindow") {
        Ok(win) => {
            snap.window_title = win.string("AXTitle").unwrap_or_default();
            workspace = win.string("AXDocument").and_then(|u| file_url_to_path(&u));
        }
        Err(e) => crate::log!("AXFocusedWindow failed for {:?}: AXError {e}", snap.app),
    }
    let is_finder = front.bundleIdentifier().is_some_and(|b| b.to_string() == "com.apple.finder");
    if workspace.is_none() && is_finder {
        workspace = finder_folder();
    }
    match app.element("AXFocusedUIElement") {
        Ok(focused) => snap.selected_text = focused.string("AXSelectedText").unwrap_or_default(),
        Err(e) => crate::log!("AXFocusedUIElement failed for {:?}: AXError {e}", snap.app),
    }
    (snap, PrevFocus(pid as isize), workspace)
}

/// "file:///Users/me/My%20Project/" → /Users/me/My Project/
fn file_url_to_path(url: &str) -> Option<std::path::PathBuf> {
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

pub fn restore_focus(prev: PrevFocus) {
    if prev.0 <= 0 || prev.0 as u32 == std::process::id() {
        return;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(prev.0 as i32) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}
