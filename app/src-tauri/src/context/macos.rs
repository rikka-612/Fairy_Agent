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

pub fn capture() -> (Snapshot, PrevFocus) {
    let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return (Snapshot { note: Some("读不到前台应用".into()), ..Default::default() }, PrevFocus(0));
    };
    let pid = front.processIdentifier();
    let mut snap = Snapshot {
        app: front.localizedName().map(|s| s.to_string()).unwrap_or_default(),
        ..Default::default()
    };
    if !unsafe { AXIsProcessTrusted() } {
        snap.note = Some("未授予「辅助功能」权限，只能读到应用名：系统设置 → 隐私与安全性 → 辅助功能".into());
        return (snap, PrevFocus(pid as isize));
    }

    let app = Element(unsafe { AXUIElementCreateApplication(pid) });
    // A hung app would otherwise block us for the 6 s default.
    unsafe { AXUIElementSetMessagingTimeout(app.0, 0.25) };
    // Electron apps (VS Code, Slack, …) only build their AX tree when asked; harmless elsewhere.
    app.set_bool("AXManualAccessibility", true);

    match app.element("AXFocusedWindow") {
        Ok(win) => snap.window_title = win.string("AXTitle").unwrap_or_default(),
        Err(e) => crate::log!("AXFocusedWindow failed for {:?}: AXError {e}", snap.app),
    }
    match app.element("AXFocusedUIElement") {
        Ok(focused) => snap.selected_text = focused.string("AXSelectedText").unwrap_or_default(),
        Err(e) => crate::log!("AXFocusedUIElement failed for {:?}: AXError {e}", snap.app),
    }
    (snap, PrevFocus(pid as isize))
}

pub fn restore_focus(prev: PrevFocus) {
    if prev.0 <= 0 || prev.0 as u32 == std::process::id() {
        return;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(prev.0 as i32) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

/// Let the panel float over full-screen apps and follow the user across Spaces.
pub fn configure_panel(ns_window: *mut c_void) {
    use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior};
    if ns_window.is_null() {
        return;
    }
    let win: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient,
    );
}
