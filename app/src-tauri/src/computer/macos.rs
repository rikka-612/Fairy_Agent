//! macOS host services: permission and window identity checks, application
//! lifecycle, foreground hover, menus and native file dialogs.
use super::{RunningApp, ForegroundInput, WindowGeometry, WindowRect, WindowTarget};
use core_foundation::array::{CFArray};
use core_foundation::base::{CFEqual, CFRelease, CFRetain, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};

use crate::context::macos::{windows_for_pid, WindowInfo};
use std::ffi::c_void;
use std::io::Write;
use std::process::{Command, Stdio};

type AXUIElementRef = *const c_void;
type AXError = i32;
const AX_SUCCESS: AXError = 0;
const K_AX_VALUE_CGPOINT: i32 = 1;
const K_AX_VALUE_CGSIZE: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

type CGEventRef = *mut c_void;
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_FLAG_SHIFT: u64 = 1 << 17;
const K_CG_FLAG_CMD: u64 = 1 << 20;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementGetPid(el: AXUIElementRef, pid: *mut i32) -> AXError;
    fn AXUIElementGetTypeID() -> core_foundation::base::CFTypeID;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyElementAtPosition(el: AXUIElementRef, x: f32, y: f32, result: *mut AXUIElementRef) -> AXError;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementCopyActionNames(el: AXUIElementRef, names: *mut core_foundation::array::CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(el: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> AXError;
    fn AXValueCreate(the_type: i32, value_ptr: *const c_void) -> *const c_void;
    fn AXValueGetValue(value: *const c_void, the_type: i32, value_ptr: *mut c_void) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, virtual_key: u16, key_down: bool) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, string_length: usize, unicode_string: *const u16);
    fn CGEventCreateMouseEvent(source: *const c_void, mouse_type: u32, pos: CGPoint, button: u32) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGGetDisplaysWithPoint(point: CGPoint, max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[derive(Debug)]
struct AxEl(AXUIElementRef);

#[derive(Clone, Debug, Default)]
pub(crate) struct ElementIdentity(pub String);
impl ElementIdentity {
    pub(crate) fn default_empty() -> Self { Self::default() }
    pub(crate) fn from_token(token: String) -> Self { Self(token) }
    pub(crate) fn token(&self) -> &str { &self.0 }
    pub(crate) fn set_token(&mut self, token: String) { self.0 = token; }
}

impl Drop for AxEl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

impl AxEl {
    fn app(pid: i32) -> Self {
        let el = Self(unsafe { AXUIElementCreateApplication(pid) });
        unsafe { AXUIElementSetMessagingTimeout(el.0, 0.35) };
        el
    }

    fn attr(&self, name: &'static str) -> Option<CFType> {
        let key = CFString::from_static_string(name);
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, key.as_concrete_TypeRef(), &mut value) };
        if err != AX_SUCCESS || value.is_null() {
            return None;
        }
        Some(unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn string(&self, name: &'static str) -> Option<String> {
        self.attr(name)?.downcast::<CFString>().map(|s| s.to_string())
    }

    fn set_bool(&self, name: &'static str, value: bool) -> AXError {
        let key = CFString::from_static_string(name);
        let v = if value { CFBoolean::true_value() } else { CFBoolean::false_value() };
        unsafe { AXUIElementSetAttributeValue(self.0, key.as_concrete_TypeRef(), v.as_CFTypeRef()) }
    }

    fn element(&self, name: &'static str) -> Option<AxEl> {
        let value = self.attr(name)?;
        if value.type_of() != unsafe { AXUIElementGetTypeID() } {
            return None;
        }
        let ptr = value.as_CFTypeRef();
        unsafe { CFRetain(ptr) };
        Some(AxEl(ptr))
    }

    fn children(&self, attr_name: &'static str) -> Vec<AxEl> {
        let Some(v) = self.attr(attr_name) else { return Vec::new() };
        let Some(arr) = v.downcast::<CFArray<*const c_void>>() else { return Vec::new() };
        let mut out = Vec::with_capacity(arr.len() as usize);
        for item in arr.iter() {
            let ptr = *item;
            if !ptr.is_null() {
                unsafe { CFRetain(ptr) };
                out.push(AxEl(ptr));
            }
        }
        out
    }

    fn rect_f64(&self) -> Option<(f64, f64, f64, f64)> {
        let pos_v = self.attr("AXPosition")?;
        let size_v = self.attr("AXSize")?;
        let mut pt = CGPoint::default();
        let mut sz = CGSize::default();
        let ok1 = unsafe { AXValueGetValue(pos_v.as_CFTypeRef(), K_AX_VALUE_CGPOINT, &mut pt as *mut _ as *mut c_void) };
        let ok2 = unsafe { AXValueGetValue(size_v.as_CFTypeRef(), K_AX_VALUE_CGSIZE, &mut sz as *mut _ as *mut c_void) };
        (ok1 && ok2 && sz.width > 0.0 && sz.height > 0.0).then_some((pt.x, pt.y, sz.width, sz.height))
    }


}

pub(crate) fn check_permission() -> Result<(), String> {
    if unsafe { AXIsProcessTrusted() } {
        return Ok(());
    }
    let key = CFString::from_static_string("AXTrustedCheckOptionPrompt");
    let opts = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef() as *const c_void) };
    Err("未授予 macOS「辅助功能」权限：请在 系统设置 → 隐私与安全性 → 辅助功能 中开启本应用后再试。".into())
}

/// The app that has keyboard focus right now. Accessibility answers from the window
/// server directly; NSWorkspace's answer arrives by notification and can lag behind a
/// switch that just happened (or never update off the main run loop).
fn front_pid() -> i32 {
    let system = AxEl(unsafe { AXUIElementCreateSystemWide() });
    if !system.0.is_null() {
        unsafe { AXUIElementSetMessagingTimeout(system.0, 0.2) };
        if let Some(app) = system.element("AXFocusedApplication") {
            let mut pid = 0;
            if unsafe { AXUIElementGetPid(app.0, &mut pid) } == AX_SUCCESS && pid > 0 {
                return pid;
            }
        }
    }
    NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()).unwrap_or(0)
}

/// Role, value and owner of the element with keyboard focus (diagnostics).
#[cfg(test)]
pub(crate) fn focused_description() -> Option<String> {
    let system = AxEl(unsafe { AXUIElementCreateSystemWide() });
    let focus = system.element("AXFocusedUIElement")?;
    let mut pid = 0;
    unsafe { AXUIElementGetPid(focus.0, &mut pid) };
    Some(format!("pid={pid} role={:?} value={:?}", focus.string("AXRole"), focus.string("AXValue")))
}

/// Select all text in the focused field of `target`'s app, without a keyboard
/// shortcut (apps without an Edit menu ignore ⌘A). Returns whether it worked.
pub(crate) fn select_all_focused(target: WindowTarget) -> bool {
    let system = AxEl(unsafe { AXUIElementCreateSystemWide() });
    if system.0.is_null() {
        return false;
    }
    unsafe { AXUIElementSetMessagingTimeout(system.0, 0.3) };
    let Some(field) = system.element("AXFocusedUIElement") else { return false };
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(field.0, &mut pid) } != AX_SUCCESS || i64::from(pid) != target.pid {
        return false;
    }
    if field.element("AXWindow").and_then(|w| window_id(&w,pid)).map(i64::from) != Some(target.id) {
        return false;
    }
    let Some(text) = field.string("AXValue") else { return false };
    #[repr(C)]
    struct Range { location: isize, length: isize }
    let range = Range { location: 0, length: text.encode_utf16().count() as isize };
    // kAXValueCFRangeType
    let value = unsafe { AXValueCreate(4, &range as *const Range as *const c_void) };
    if value.is_null() {
        return false;
    }
    let value = unsafe { CFType::wrap_under_create_rule(value as CFTypeRef) };
    let key = CFString::from_static_string("AXSelectedTextRange");
    if unsafe { AXUIElementSetAttributeValue(field.0, key.as_concrete_TypeRef(), value.as_CFTypeRef()) } != AX_SUCCESS {
        return false;
    }
    let Some(selected) = field.attr("AXSelectedTextRange") else { return false };
    let mut actual = Range { location: -1, length: -1 };
    let ok = unsafe { AXValueGetValue(selected.as_CFTypeRef(), 4, &mut actual as *mut Range as *mut c_void) };
    ok && actual.location == 0 && actual.length == range.length
        && system.element("AXFocusedUIElement").is_some_and(|now| unsafe { CFEqual(now.0, field.0) != 0 })
}

/// Request app activation once. A delayed second activation could take focus
/// back after the user has already switched elsewhere.
fn activate_pid(pid: i32) -> Result<(), String> {
    if front_pid() == pid {
        return Ok(());
    }
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return Err("目标应用已退出，请重新 observe".into());
    };
    if !app.activateWithOptions(NSApplicationActivationOptions::empty()) {
        // On macOS 14+, cooperative activation is refused when Fairy is not active.
        // Fall back to LaunchServices once upfront (never mid-poll) to avoid racing user focus.
        if let Some(bundle) = app.bundleIdentifier().map(|s| s.to_string()) {
            let _ = Command::new("/usr/bin/open").args(["-b", &bundle]).output();
        }
    }
    for _ in 0..12 {
        if front_pid() == pid {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    Err("无法把目标应用切到前台，为避免误操作其他窗口已取消这一步；请重新 observe 或请用户手动切到该应用".into())
}

fn native_window_id(window: &AxEl) -> Option<u32> {
    type GetWindow = unsafe extern "C" fn(AXUIElementRef, *mut u32) -> AXError;
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    }
    static GET_WINDOW: std::sync::OnceLock<Option<GetWindow>> = std::sync::OnceLock::new();
    let get_window = GET_WINDOW.get_or_init(|| {
        // Darwin's RTLD_DEFAULT searches the already loaded frameworks.
        let symbol = unsafe { dlsym(-2_isize as *mut c_void, c"_AXUIElementGetWindow".as_ptr()) };
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, GetWindow>(symbol) })
    });
    let get_window = (*get_window)?;
    let mut id = 0;
    (unsafe { get_window(window.0, &mut id) } == AX_SUCCESS && id != 0).then_some(id)
}

fn matching_window(
    rect: WindowRect, ax_title: Option<&str>, app_name: &str, windows: &[WindowInfo],
) -> Option<u32> {
    let (x, y, w, h) = rect;
    let suffix = format!(" - {app_name}");
    let title = ax_title.map(str::trim).filter(|value| !value.is_empty());
    let mut matches = windows.iter().filter(|candidate| {
        let (wx, wy, ww, wh) = candidate.bounds;
        (x - wx).abs() <= 1.0 && (y - wy).abs() <= 1.0
            && (w - ww).abs() <= 1.0 && (h - wh).abs() <= 1.0
    }).filter(|candidate| {
        let cg_title = candidate.title.as_deref().map(str::trim).filter(|value| !value.is_empty());
        title.zip(cg_title).is_none_or(|(ax, cg)| {
            ax == cg || (!app_name.is_empty() && (ax.strip_suffix(&suffix) == Some(cg) || cg.strip_suffix(&suffix) == Some(ax)))
        })
    });
    let id = matches.next()?.id;
    matches.next().is_none().then_some(id)
}

fn window_id(window: &AxEl, pid: i32) -> Option<u32> {
    if let Some(id) = native_window_id(window) {
        return Some(id);
    }
    let app_name = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.localizedName()).map(|name| name.to_string()).unwrap_or_default();
    matching_window(window.rect_f64()?, window.string("AXTitle").as_deref(), &app_name, &windows_for_pid(pid, false))
}

fn resolve_window(target: WindowTarget) -> Result<AxEl, String> {
    let pid = target.pid as i32;
    let app = AxEl::app(pid);
    let has_id = |window: &AxEl| window_id(window, pid).map(i64::from) == Some(target.id);
    if let Some(window) = app.children("AXWindows").into_iter().find(&has_id) {
        return Ok(window);
    }
    // Chromium may still expose a focused/main proxy when AXWindows is
    // incomplete. Closed AppKit windows can linger in these attributes too.
    if on_screen_window(target).is_some() {
        for attribute in ["AXFocusedWindow", "AXMainWindow"] {
            if let Some(window) = app.element(attribute).filter(&has_id) {
                return Ok(window);
            }
        }
    }
    Err("目标窗口已关闭或身份无法确认，请重新 observe".into())
}

pub(super) fn window_info(w: WindowTarget) -> serde_json::Value {
    let title = on_screen_window(w).and_then(|window| window.title);
    serde_json::json!({"title":title,"window_id":w.id})
}

fn on_screen_window(target: WindowTarget) -> Option<WindowInfo> {
    windows_for_pid(target.pid as i32, true).into_iter()
        .find(|window| i64::from(window.id) == target.id)
}

fn display_scale(display: u32) -> Option<f64> {
    unsafe {
        let mode = CGDisplayCopyDisplayMode(display);
        if mode.is_null() {
            return None;
        }
        let width = CGDisplayModeGetWidth(mode);
        let pixels = CGDisplayModeGetPixelWidth(mode);
        CFRelease(mode);
        (width > 0 && pixels > 0).then(|| pixels as f64 / width as f64)
    }
}

fn geometry(rect: WindowRect) -> Result<WindowGeometry, String> {
    let (x, y, w, h) = rect;
    let center = CGPoint { x: x + w / 2.0, y: y + h / 2.0 };
    let mut display = 0;
    let mut count = 0;
    let scale = if unsafe { CGGetDisplaysWithPoint(center, 1, &mut display, &mut count) } == 0 && count > 0 {
        display_scale(display).ok_or("读不到目标窗口的显示缩放")?
    } else {
        // Off-screen windows can still expose a semantic tree.
        0.0
    };
    Ok(WindowGeometry { rect, scale })
}

/// The main display in points, menu bar and Dock included.
fn desktop_geometry() -> Result<WindowGeometry, String> {
    let display = unsafe { CGMainDisplayID() };
    let bounds = unsafe { CGDisplayBounds(display) };
    let scale = display_scale(display).ok_or("读不到屏幕的显示缩放")?;
    if bounds.size.width <= 1.0 || bounds.size.height <= 1.0 {
        return Err("读不到屏幕尺寸，请重新 observe".into());
    }
    Ok(WindowGeometry { rect: (bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height), scale })
}

pub(crate) fn window_geometry(target: WindowTarget) -> Result<WindowGeometry, String> {
    if target.is_desktop() {
        return desktop_geometry();
    }
    // A retained observation already has a WindowServer ID. Keep that exact
    // binding even if the app temporarily drops its AX window proxy in background.
    let rect = resolve_window(target).ok().and_then(|window| window.rect_f64())
        .or_else(|| on_screen_window(target).map(|window| window.bounds))
        .ok_or("目标窗口已关闭或身份无法确认，请重新 observe")?;
    geometry(rect)
}

pub(crate) fn foreground_window() -> Option<WindowTarget> {
    let pid = front_pid();
    if pid <= 0 {
        return None;
    }
    let id = AxEl::app(pid).element("AXFocusedWindow").and_then(|window| window_id(&window, pid))
        // While an app edits in place (Finder renaming a file) it can report no focused
        // window at all. Its frontmost window in the window server's order is then the
        // one in front; "raising" it again would end the edit.
        .or_else(|| windows_for_pid(pid, true).first().map(|w| w.id))?;
    (front_pid() == pid).then_some(WindowTarget { pid: i64::from(pid), id: i64::from(id) })
}

pub(crate) fn is_foreground(target: WindowTarget) -> bool {
    if target.is_desktop() {
        return true;
    }
    if front_pid() != target.pid as i32 {
        return false;
    }
    match foreground_window() {
        Some(focused) if focused == target => true,
        Some(focused) => helper_window_of(focused, target),
        None => false,
    }
}

/// Focus can sit in a small helper window an app floats over its main window: Finder's
/// in-place rename box, popovers, completion lists. Raising the main window would close
/// it, so such a window counts as part of the window it sits on: fully inside it and
/// directly in front of it in the window server's order.
fn helper_window_of(focused: WindowTarget, target: WindowTarget) -> bool {
    let windows = windows_for_pid(target.pid as i32, true);
    let position = |id: i64| windows.iter().position(|w| i64::from(w.id) == id);
    let (Some(f), Some(t)) = (position(focused.id), position(target.id)) else { return false };
    let (fx, fy, fw, fh) = windows[f].bounds;
    let (tx, ty, tw, th) = windows[t].bounds;
    let inside = fx >= tx - 2.0 && fy >= ty - 2.0 && fx + fw <= tx + tw + 2.0 && fy + fh <= ty + th + 2.0;
    inside && t == f + 1
}

/// Close windows of `pid` whose title is one of `titles` (test cleanup).
#[cfg(test)]
pub(crate) fn close_windows_titled(pid: i32, titles: &[&str]) -> usize {
    let press = CFString::from_static_string("AXPress");
    let mut closed = 0;
    for window in AxEl::app(pid).children("AXWindows") {
        if window.string("AXTitle").is_some_and(|t| titles.contains(&t.as_str())) {
            if let Some(button) = window.element("AXCloseButton") {
                unsafe { AXUIElementPerformAction(button.0, press.as_concrete_TypeRef()) };
                closed += 1;
            }
        }
    }
    closed
}

pub(crate) fn raise_window(target: WindowTarget) -> Result<(), String> {
    if target.is_desktop() || is_foreground(target) {
        return Ok(());
    }
    // The AX proxy may appear only after the app becomes active. Verify the
    // observed window still exists before activating its application.
    window_geometry(target)?;
    activate_pid(target.pid as i32)?;
    let window = resolve_window(target)?;
    if window.attr("AXMinimized").and_then(|v| v.downcast::<CFBoolean>()).map(bool::from) == Some(true) {
        let _ = window.set_bool("AXMinimized", false);
    }
    let raise = CFString::from_static_string("AXRaise");
    unsafe { AXUIElementPerformAction(window.0, raise.as_concrete_TypeRef()) };
    for _ in 0..10 {
        if is_foreground(target) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err("无法聚焦这一个目标窗口，请重新 observe 或手动切到该窗口".into())
}

pub(crate) fn restore_window(target: WindowTarget) {
    if target.is_desktop() {
        return;
    }
    // Restore this window if it still exists. Activation is best-effort on macOS.
    if let Ok(window) = resolve_window(target) {
        crate::context::restore_focus(crate::context::PrevFocus(target.pid as isize));
        let raise = CFString::from_static_string("AXRaise");
        unsafe { AXUIElementPerformAction(window.0, raise.as_concrete_TypeRef()) };
    }
}

pub(crate) fn list_apps() -> Vec<RunningApp> {
    let ws = NSWorkspace::sharedWorkspace();
    let apps = ws.runningApplications();
    let mut out = Vec::new();
    for i in 0..apps.count() {
        let a = apps.objectAtIndex(i);
        if a.activationPolicy().0 != 0 || a.processIdentifier() as u32 == std::process::id() {
            continue;
        }
        let Some(name) = a.localizedName().map(|s| s.to_string()) else { continue };
        let id = a.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default();
        let english_name = a
            .bundleURL()
            .and_then(|u| u.lastPathComponent())
            .map(|s| s.to_string())
            .map(|s| s.strip_suffix(".app").unwrap_or(&s).to_string())
            .unwrap_or_default();
        out.push(RunningApp {
            name,
            english_name,
            id,
            pid: a.processIdentifier(),
            active: a.isActive(),
        });
    }
    out
}

pub(super) fn live_browsers() -> Vec<(&'static str, WindowTarget)> {
    let mut out = Vec::new();
    for app in list_apps() {
        let name = match app.id.to_ascii_lowercase().as_str() {
            "com.google.chrome" => "Chrome",
            "com.microsoft.edgemac" => "Edge",
            _ => continue,
        };
        let windows = windows_for_pid(app.pid, true);
        if windows.is_empty() {
            // A minimized browser has no on-screen CG window. Preserve each
            // AX window's identity rather than opening a new profile/window.
            for window in AxEl::app(app.pid).children("AXWindows") {
                if let Some(id) = window_id(&window, app.pid) {
                    out.push((name, WindowTarget { pid: i64::from(app.pid), id: i64::from(id) }));
                }
            }
        }
        for window in windows {
            out.push((name, WindowTarget { pid: i64::from(app.pid), id: i64::from(window.id) }));
        }
    }
    out
}

// A sheet can have a separate WindowServer ID or be embedded in the document.
// Only switch IDs when the focused AX window has the actual document as an
// ancestor. Another window of the same application is not sufficient.
pub(super) fn live_dialog(root: WindowTarget) -> Option<WindowTarget> {
    let pid = root.pid as i32;
    if front_pid() != pid { return None; }
    let mut node = AxEl::app(pid).element("AXFocusedWindow")?;
    let id = i64::from(window_id(&node, pid)?);
    if id == root.id { return None; }
    let target = WindowTarget { pid: root.pid, id };
    for _ in 0..8 {
        node = node.element("AXParent")?;
        if node.string("AXRole").as_deref() == Some("AXApplication") { break; }
        if window_id(&node, pid).map(i64::from) == Some(root.id) {
            return live_on_screen(target).then_some(target);
        }
    }
    None
}

pub(super) fn live_on_screen(target: WindowTarget) -> bool {
    on_screen_window(target).is_some()
}

fn find_app(app_name: &str) -> Option<RunningApp> {
    let needle = app_name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let apps = list_apps();
    if let Some(brand) = super::browser_route::brand(app_name) {
        return apps.into_iter().find(|a| super::browser_route::brand(&a.id) == Some(brand));
    }
    if let Some(a) = apps.iter().find(|a| {
        a.name.to_lowercase() == needle || a.english_name.to_lowercase() == needle || a.id.to_lowercase() == needle
    }) {
        return Some(a.clone());
    }
    apps.into_iter().find(|a| {
        [a.name.to_lowercase(), a.english_name.to_lowercase(), a.id.to_lowercase()]
            .iter()
            .any(|c| !c.is_empty() && (c.contains(&needle) || needle.contains(c)))
    })
}

/// The process behind the running app called `app_name`, if any.
pub(crate) fn resolve_app(app_name: &str) -> Option<i64> {
    find_app(app_name).map(|a| a.pid as i64)
}

fn live_name(app: &str) -> &str {
    if let Some(brand) = super::browser_route::brand(app) {
        return brand;
    }
    match super::norm_app(app).as_str() {
        "word" => "Microsoft Word",
        "excel" => "Microsoft Excel",
        "powerpoint" => "Microsoft PowerPoint",
        "访达" => "Finder",
        "文本编辑" => "TextEdit",
        "计算器" => "Calculator",
        _ => app.strip_suffix(".app").unwrap_or(app),
    }
}

pub(super) fn live_target(app: &str) -> Option<WindowTarget> {
    let name = super::norm_app(live_name(app));
    let running = list_apps().into_iter().find(|a| {
        super::browser_route::brand(&a.id).is_none()
            && [&a.name, &a.english_name, &a.id].iter().any(|s| super::norm_app(s) == name)
    })?;
    window_for_app(running.pid).ok()
}

pub(super) fn live_program(app: &str) -> Result<(String, String), String> {
    let label = live_name(app).to_owned();
    Ok((label.clone(), label))
}

pub(super) fn launch_live(program: &str, url: Option<&reqwest::Url>) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-a", program]);
    if let Some(url) = url { cmd.arg(url.as_str()); }
    let out = cmd.output()
        .map_err(|e| format!("无法启动「{program}」：{e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("未能启动「{program}」，请检查应用名称或安装情况。"))
    }
}

pub(crate) fn open_app(app_name: &str) -> Result<String, String> {
    let mut cmd = Command::new("/usr/bin/open");
    let label;
    if let Some(running) = find_app(app_name) {
        label = running.name.clone();
        if !running.id.is_empty() {
            cmd.args(["-b", &running.id]);
        } else if !running.english_name.is_empty() {
            cmd.args(["-a", &running.english_name]);
        } else {
            cmd.args(["-a", app_name]);
        }
    } else {
        label = app_name.to_string();
        cmd.args(["-a", app_name]);
    }
    let out = cmd.output().map_err(|e| format!("无法启动应用：{e}"))?;
    if out.status.success() {
        // Wait up to 1.8s for a cold-started app to expose its first visible window.
        for _ in 0..12 {
            std::thread::sleep(std::time::Duration::from_millis(150));
            if let Some(info) = find_app(app_name).or_else(|| find_app(&label)) {
                if !AxEl::app(info.pid).children("AXWindows").is_empty() {
                    break;
                }
            }
        }
        Ok(format!("已打开并唤起 {label}"))
    } else {
        Err(format!("打开 {app_name} 失败：{}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub(crate) fn open_url(url: &str, app_name: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new("/usr/bin/open");
    if let Some(browser) = app_name {
        if let Some(running) = find_app(browser) {
            if !running.id.is_empty() {
                cmd.args(["-b", &running.id]);
            } else if !running.english_name.is_empty() {
                cmd.args(["-a", &running.english_name]);
            } else {
                cmd.args(["-a", browser]);
            }
        } else {
            cmd.args(["-a", browser]);
        }
    }
    cmd.arg(url);
    let out = cmd.output().map_err(|e| format!("无法打开网址：{e}"))?;
    if out.status.success() {
        std::thread::sleep(std::time::Duration::from_millis(800));
        Ok(format!("已打开网址 {url}"))
    } else {
        Err(format!("打开网址失败：{}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub(super) fn app_target(app_name: &str) -> Result<WindowTarget, String> {
    let Some(app_info) = find_app(app_name) else {
        return Err(format!("未找到运行中的应用「{app_name}」，可以先调用 open_app 打开它。"));
    };
    window_for_app(app_info.pid)
}

fn window_for_app(pid: i32) -> Result<WindowTarget, String> {
    // A newly launched background application may not expose AXWindows yet.
    if let [only] = windows_for_pid(pid, true).as_slice() {
        return Ok(WindowTarget { pid: i64::from(pid), id: i64::from(only.id) });
    }
    let app_el = AxEl::app(pid);
    let identify = |window: AxEl| window_id(&window, pid).map(|id| (window, id));
    let (_, id) = app_el.element("AXFocusedWindow").and_then(&identify)
        .or_else(|| app_el.element("AXMainWindow").and_then(&identify))
        .or_else(|| app_el.children("AXWindows").into_iter().find_map(identify))
        .ok_or("无法唯一匹配无障碍窗口与截图窗口，请重新 observe")?;
    Ok(WindowTarget { pid: i64::from(pid), id: i64::from(id) })
}

pub(super) fn verify_hit(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
    check_pointer(input, CGPoint { x, y })
}

/// Global mouse events hit whatever is actually at the screen point, including
/// floating windows that can cover a focused target.
fn check_pointer(input: ForegroundInput<'_>, point: CGPoint) -> Result<(), String> {
    if input.target.is_desktop() {
        // Whatever is shown there is the target.
        return input.check();
    }
    match pointer_window(input, point)? {
        PointerHit::Target => Ok(()),
        // Another window of the same app is on top (a palette, a second document):
        // the target may still hold focus. Raise it once and look again.
        PointerHit::SameAppWindow => {
            let window = resolve_window(input.target)?;
            let raise = CFString::from_static_string("AXRaise");
            unsafe { AXUIElementPerformAction(window.0, raise.as_concrete_TypeRef()) };
            std::thread::sleep(std::time::Duration::from_millis(150));
            match pointer_window(input, point)? {
                PointerHit::Target => Ok(()),
                _ => Err("坐标处当前显示的是另一窗口，请重新 observe".into()),
            }
        }
    }
}

enum PointerHit {
    Target,
    SameAppWindow,
}

fn element_at(point: CGPoint) -> Result<AxEl, String> {
    let system = AxEl(unsafe { AXUIElementCreateSystemWide() });
    if system.0.is_null() {
        return Err("无法核对鼠标坐标对应的窗口，请重新 observe".into());
    }
    unsafe { AXUIElementSetMessagingTimeout(system.0, 0.2) };
    let mut hit = std::ptr::null();
    let result = unsafe { AXUIElementCopyElementAtPosition(system.0, point.x as f32, point.y as f32, &mut hit) };
    if result != AX_SUCCESS || hit.is_null() {
        return Err("无法核对鼠标坐标对应的窗口，请重新 observe".into());
    }
    Ok(AxEl(hit))
}

pub(super) fn same_click(a: (f64, f64), b: (f64, f64)) -> bool {
    fn owner((x, y): (f64, f64)) -> Option<AxEl> {
        let mut el = element_at(CGPoint { x, y }).ok()?;
        loop {
            let mut actions = std::ptr::null();
            if unsafe { AXUIElementCopyActionNames(el.0, &mut actions) } == AX_SUCCESS {
                let names = unsafe { CFArray::<CFString>::wrap_under_create_rule(actions) };
                if names.iter().any(|n| *n == "AXPress") {
                    return (!names.iter().any(|n| *n == "AXShowMenu")).then_some(el);
                }
            }
            let parent = el.element("AXParent")?;
            if unsafe { CFEqual(el.0, parent.0) } != 0 { return None; }
            el = parent;
        }
    }
    owner(a).zip(owner(b)).is_some_and(|(x, y)| unsafe { CFEqual(x.0, y.0) != 0 })
}

pub(super) fn control_at(x: f64, y: f64) -> Option<(String, String)> {
    let el = element_at(CGPoint { x, y }).ok()?;
    let label = el.string("AXTitle").filter(|s| !s.is_empty()).or_else(|| el.string("AXDescription"));
    Some((el.string("AXRoleDescription").unwrap_or_default(), label.unwrap_or_default()))
}

fn pointer_window(input: ForegroundInput<'_>, point: CGPoint) -> Result<PointerHit, String> {
    input.check()?;
    let element = element_at(point)?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(element.0, &mut pid) } != AX_SUCCESS || i64::from(pid) != input.target.pid {
        return Err("坐标处当前显示的是另一应用，请重新 observe".into());
    }
    let window = if element.string("AXRole").as_deref() == Some("AXWindow") {
        Some(element)
    } else {
        element.element("AXWindow")
    };
    let id = window.and_then(|window| window_id(&window, pid)).map(i64::from);
    if id != Some(input.target.id) {
        return Ok(PointerHit::SameAppWindow);
    }
    Ok(PointerHit::Target)
}

pub(super) struct Pointer {
    pid: i32,
    pressed: bool,
    point: CGPoint,
}

impl Pointer {
    fn post(&self, kind: u32) -> Result<(), String> {
        unsafe {
            let event = CGEventCreateMouseEvent(std::ptr::null(), kind, self.point, K_CG_MOUSE_BUTTON_LEFT);
            if event.is_null() { return Err("创建鼠标事件失败".into()); }
            CGEventPostToPid(self.pid, event);
            CFRelease(event);
        }
        Ok(())
    }

    pub(super) fn drag(&mut self, input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
        input.check()?;
        self.point = CGPoint { x, y };
        self.post(K_CG_EVENT_LEFT_MOUSE_DRAGGED)
    }

    pub(super) fn up(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.pressed) { self.post(K_CG_EVENT_LEFT_MOUSE_UP)?; }
        Ok(())
    }
}

impl Drop for Pointer {
    fn drop(&mut self) { let _ = self.up(); }
}

pub(super) fn begin_drag(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<Pointer, String> {
    let mut pointer = hover(input, x, y)?;
    pointer.post(K_CG_EVENT_LEFT_MOUSE_DOWN)?;
    pointer.pressed = true;
    Ok(pointer)
}

pub(super) fn hover(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<Pointer, String> {
    let point = CGPoint { x, y };
    check_pointer(input, point)?;
    let mut pid = input.target.pid as i32;
    if input.target.is_desktop() && unsafe { AXUIElementGetPid(element_at(point)?.0, &mut pid) } != AX_SUCCESS {
        return Err("无法定位虚拟光标下的应用".into());
    }
    let pointer = Pointer { pid, point, pressed: false };
    pointer.post(K_CG_EVENT_MOUSE_MOVED)?;
    Ok(pointer)
}

pub(super) fn open_with(path: &str, name: &str) -> Result<String, String> {
    let out = Command::new("/usr/bin/open").args(["-a", name, path]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(format!("已请求 {name} 打开 {path}，尚未确认显示。"))
}

/// Open a document with its default app (`open <path>`).
pub(crate) fn open_file(path: &str) -> Result<String, String> {
    let out = Command::new("/usr/bin/open").arg(path).output().map_err(|e| format!("打开失败：{e}"))?;
    if out.status.success() {
        std::thread::sleep(std::time::Duration::from_millis(900));
        Ok(format!("已用默认应用打开 {path}"))
    } else {
        Err(format!("打开失败：{}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn utf16_chunks(text: &str) -> Vec<Vec<u16>> {
    let mut chunks = Vec::new();
    let mut buffer = Vec::with_capacity(16);
    for character in text.chars() {
        if buffer.len() + character.len_utf16() > 16 {
            chunks.push(std::mem::replace(&mut buffer, Vec::with_capacity(16)));
        }
        buffer.extend_from_slice(character.encode_utf16(&mut [0; 2]));
    }
    if !buffer.is_empty() {
        chunks.push(buffer);
    }
    chunks
}

pub(crate) fn clipboard_read() -> Result<String, String> {
    let out = Command::new("/usr/bin/pbpaste").output().map_err(|e| format!("读取剪贴板失败：{e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub(crate) fn clipboard_write(text: &str) -> Result<(), String> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("写入剪贴板失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| format!("写入剪贴板失败：{e}"))?;
    }
    let status = child.wait().map_err(|e| format!("写入剪贴板失败：{e}"))?;
    if status.success() { Ok(()) } else { Err("pbcopy 返回失败".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_title_suffix_does_not_break_exact_geometry_match() {
        let rect = (22.0, 52.0, 1200.0, 958.0);
        let windows = [
            WindowInfo { id: 4, title: Some(String::new()), bounds: (0.0, 0.0, 1792.0, 30.0) },
            WindowInfo { id: 5, title: Some("Fixture".into()), bounds: rect },
        ];
        assert_eq!(matching_window(rect, Some("Fixture - Google Chrome"), "Google Chrome", &windows), Some(5));
        assert_eq!(matching_window(rect, Some("Fixture - Other"), "Google Chrome", &windows), None);
    }

    #[test]
    fn equivalent_titles_and_bounds_do_not_disambiguate_two_windows() {
        let rect = (22.0, 52.0, 1200.0, 958.0);
        let windows = [
            WindowInfo { id: 5, title: Some("Fixture".into()), bounds: rect },
            WindowInfo { id: 6, title: Some("Fixture - Google Chrome".into()), bounds: rect },
        ];
        assert_eq!(matching_window(rect, Some("Fixture - Google Chrome"), "Google Chrome", &windows), None);
    }

    #[test]
    fn utf16_chunks_never_split_surrogate_pairs() {
        // 15 ASCII chars + 1 emoji (2 UTF-16 code units) crosses the 16-unit boundary.
        let text = "123456789012345😀中文";
        let chunks = utf16_chunks(text);
        assert_eq!(chunks.len(), 2);
        assert_eq!(String::from_utf16(&chunks[0]).unwrap(), "123456789012345");
        assert_eq!(String::from_utf16(&chunks[1]).unwrap(), "😀中文");
    }
}

// ---------- windows, menus (computer/extra.rs) ----------

/// The app's windows: (title, minimized, main).
pub(crate) fn app_windows(app_name: &str) -> Result<(String, Vec<(String, bool, bool)>), String> {
    let app = find_app(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let el = AxEl::app(app.pid);
    let main = el.element("AXMainWindow").and_then(|w| w.string("AXTitle")).unwrap_or_default();
    let list = el
        .children("AXWindows")
        .into_iter()
        .map(|w| {
            let title = w.string("AXTitle").unwrap_or_default();
            let minimized = w.attr("AXMinimized").and_then(|v| v.downcast::<CFBoolean>()).map(bool::from).unwrap_or(false);
            let is_main = !title.is_empty() && title == main;
            (title, minimized, is_main)
        })
        .collect();
    Ok((app.name, list))
}

/// Bring the app's window whose title contains `title` to the front.
pub(crate) fn focus_window(app_name: &str, title: &str) -> Result<String, String> {
    let app = find_app(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let el = AxEl::app(app.pid);
    let needle = title.trim().to_lowercase();
    let windows = el.children("AXWindows");
    let window = windows
        .iter()
        .find(|w| w.string("AXTitle").is_some_and(|t| t.to_lowercase() == needle))
        .or_else(|| windows.iter().find(|w| w.string("AXTitle").is_some_and(|t| t.to_lowercase().contains(&needle))))
        .ok_or_else(|| format!("「{}」没有标题含「{title}」的窗口，先 list_windows 看看", app.name))?;
    let name = window.string("AXTitle").unwrap_or_default();
    let _ = window.set_bool("AXMinimized", false);
    let raise = CFString::from_static_string("AXRaise");
    unsafe { AXUIElementPerformAction(window.0, raise.as_concrete_TypeRef()) };
    let _ = window.set_bool("AXMain", true);
    activate_pid(app.pid)?;
    Ok(format!("已把「{name}」切到最前面，请重新 observe"))
}

/// Ask the app to quit (as Cmd+Q would: it may ask to save first).
pub(crate) fn quit_app(app_name: &str) -> Result<String, String> {
    let app = find_app(app_name).ok_or_else(|| format!("「{app_name}」本来就没在运行"))?;
    let running = NSRunningApplication::runningApplicationWithProcessIdentifier(app.pid).ok_or("它已经退出了")?;
    running.terminate();
    for _ in 0..25 {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if running.isTerminated() {
            return Ok(format!("「{}」已退出", app.name));
        }
    }
    Err(format!("「{}」还没退出（可能弹了「要不要保存」），请 observe 看看", app.name))
}

/// The bundle of an app, running or installed.
pub(crate) fn app_path(app_name: &str) -> Option<String> {
    if let Some(app) = find_app(app_name) {
        let running = NSRunningApplication::runningApplicationWithProcessIdentifier(app.pid)?;
        if let Some(path) = running.bundleURL().and_then(|u| u.path()) {
            return Some(path.to_string());
        }
    }
    let name = app_name.trim().trim_end_matches(".app");
    let home = std::env::var("HOME").unwrap_or_default();
    ["/Applications", "/System/Applications", "/System/Applications/Utilities", "/Applications/Utilities", &format!("{home}/Applications")]
        .iter()
        .map(|d| format!("{d}/{name}.app"))
        .find(|p| std::path::Path::new(p).exists())
}

/// A key (with modifier flags) to whatever has keyboard focus.
fn post_key(code: u16, flags: u64) {
    unsafe {
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), code, true);
        let up = CGEventCreateKeyboardEvent(std::ptr::null(), code, false);
        if !down.is_null() && !up.is_null() {
            CGEventSetFlags(down, flags);
            CGEventSetFlags(up, flags);
            CGEventPost(K_CG_SESSION_EVENT_TAP, down);
            CGEventPost(K_CG_SESSION_EVENT_TAP, up);
        }
        if !down.is_null() { CFRelease(down); }
        if !up.is_null() { CFRelease(up); }
    }
}

/// Text to whatever has keyboard focus.
fn post_text(text: &str) {
    for chunk in utf16_chunks(text) {
        unsafe {
            let down = CGEventCreateKeyboardEvent(std::ptr::null(), 0, true);
            let up = CGEventCreateKeyboardEvent(std::ptr::null(), 0, false);
            if !down.is_null() && !up.is_null() {
                CGEventSetFlags(down, 0);
                CGEventSetFlags(up, 0);
                CGEventKeyboardSetUnicodeString(down, chunk.len(), chunk.as_ptr());
                CGEventKeyboardSetUnicodeString(up, chunk.len(), chunk.as_ptr());
                CGEventPost(K_CG_SESSION_EVENT_TAP, down);
                CGEventPost(K_CG_SESSION_EVENT_TAP, up);
            }
            if !down.is_null() { CFRelease(down); }
            if !up.is_null() { CFRelease(up); }
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
}

fn is_text_field(el: &AxEl) -> bool {
    matches!(el.string("AXRole").as_deref(), Some("AXTextField" | "AXComboBox" | "AXSearchField"))
}

/// Fill an open/save panel that is up in `app_name`: the name (save), then the folder
/// through "Go to Folder" (⌘⇧G), which on recent macOS is a window of its own, so
/// the keys go to whatever field has focus, checked through accessibility each step.
pub(crate) fn file_dialog(app_name: &str, path: &str, save: bool, confirm: bool) -> Result<String, String> {
    let app = find_app(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    let pid = app.pid;
    activate_pid(pid)?;
    let el = AxEl::app(pid);
    let focused = || el.element("AXFocusedUIElement");
    // Fairy's own panel (where the user just answered a question) or the dock can be
    // frontmost a moment after activation: bring the app back once before each step.
    let in_front = || -> Result<(), String> {
        if front_pid() == pid {
            return Ok(());
        }
        let front = front_pid();
        let who = if front as u32 == std::process::id() {
            "Fairy".to_string()
        } else {
            list_apps().into_iter().find(|a| a.pid == front).map(|a| a.name).unwrap_or_else(|| format!("pid {front}"))
        };
        crate::log!("computer: file_dialog: {who} is in front, bringing {} back", app.name);
        activate_pid(pid).map_err(|_| format!("对话框所在的应用不在前台了（现在在前面的是「{who}」），已停下"))
    };
    let p = std::path::Path::new(path);
    let (folder, name) = if save {
        let name = p.file_name().map(|f| f.to_string_lossy().to_string()).filter(|n| !n.is_empty()).ok_or("save 的 path 要包含文件名")?;
        (p.parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(), Some(name))
    } else {
        (path.to_string(), None)
    };
    let field_before = focused();
    if let Some(name) = &name {
        let field = field_before.as_ref().filter(|f| is_text_field(f)).ok_or("保存对话框的文件名框没有焦点：先点一下文件名框（或 observe 确认对话框已弹出）再调用")?;
        in_front()?;
        post_key(0, K_CG_FLAG_CMD); // ⌘A
        post_text(name);
        std::thread::sleep(std::time::Duration::from_millis(250));
        let got = field.string("AXValue").unwrap_or_default();
        if got != *name {
            return Err(format!("文件名框里是「{got}」，没填成「{name}」"));
        }
    }
    if !folder.is_empty() {
        in_front()?;
        post_key(5, K_CG_FLAG_CMD | K_CG_FLAG_SHIFT); // ⌘⇧G
        // Wait for the Go to Folder field to take focus.
        let mut go = None;
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Some(f) = focused().filter(is_text_field) {
                let same = field_before.as_ref().is_some_and(|b| unsafe { CFEqual(b.0, f.0) } != 0);
                if !same || name.is_none() {
                    go = Some(f);
                    break;
                }
            }
        }
        let go = go.ok_or("按 ⌘⇧G 后没出现「前往文件夹」输入框，可能焦点不在对话框上；observe 看看")?;
        in_front()?;
        post_key(0, K_CG_FLAG_CMD);
        post_text(&folder);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let got = go.string("AXValue").unwrap_or_default();
        if got.trim_end_matches('/') != folder.trim_end_matches('/') {
            post_key(53, 0); // Escape: leave the panel as it was
            return Err(format!("「前往文件夹」里是「{got}」，没填成「{folder}」，已取消这一步"));
        }
        post_key(36, 0); // Return: go there
        std::thread::sleep(std::time::Duration::from_millis(900));
    }
    if confirm {
        in_front()?;
        post_key(36, 0); // Return: Save / Open
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    Ok(format!("已在对话框里填好 {path}{}", if confirm { "并确认" } else { "" }))
}

/// Before input meant for whatever is on screen (a desktop observation): if one of
/// Fairy's own windows is in front (the panel where the user just answered or
/// approved), hand the front back to the app under it, so keys don't land in Fairy.
pub(crate) fn yield_foreground() -> Result<(), String> {
    let own = std::process::id() as i32;
    if front_pid() != own {
        return Ok(());
    }
    let Some(pid) = crate::context::macos::topmost_other_pid(own) else { return Ok(()) };
    crate::log!("computer: Fairy is in front, handing the front to pid {pid}");
    activate_pid(pid)
}

/// Resolve a single visible document without activating its app or changing keyboard focus.
pub(super) fn named_target(app: &str, title: &str) -> Result<WindowTarget, String> {
    let pid = find_app(app).ok_or("应用未运行")?.pid;
    let title = title.trim();
    if title.is_empty() { return Err("窗口标题不能为空".into()); }
    let mut matches = Vec::new();
    let mut exact = Vec::new();
    for window in AxEl::app(pid).children("AXWindows") {
        let Some(name) = window.string("AXTitle") else { continue };
        if !name.contains(title) { continue; }
        let id = window_id(&window, pid).ok_or("窗口身份不明，请重新列窗")?;
        let target = WindowTarget { pid: pid.into(), id: id.into() };
        matches.push(target);
        if name == title { exact.push(target); }
    }
    match if exact.is_empty() { &matches[..] } else { &exact[..] } {
        [only] => Ok(*only),
        [] => Err("没有匹配窗口，请 list_windows 后使用实际标题".into()),
        _ => Err("窗口标题不唯一，请提供完整标题".into()),
    }
}

/// Expose OS state separately from the model's description of its actions.
/// An absent AXEdited property says nothing about whether a save succeeded.
pub(super) fn window_status(target: WindowTarget) -> String {
    if target.is_desktop() { return String::new(); }
    let mut status = format!("窗口 ID {}，{}台", target.id, if is_foreground(target) { "前" } else { "后" });
    if let Ok(window) = resolve_window(target) {
        if let Some(v) = window.attr("AXEdited").and_then(|v| v.downcast::<CFBoolean>()) {
            status.push_str(if bool::from(v) { "，应用报告有未保存更改" } else { "，应用报告无待保存更改" });
        }
    }
    status.push('\n');
    status
}
