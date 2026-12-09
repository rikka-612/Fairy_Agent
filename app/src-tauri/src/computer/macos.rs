//! macOS Computer Use backend: Accessibility (`AXUIElement`), window-only screenshots,
//! CoreGraphics input (`CGEvent` with logical screen coordinates), clipboard, and URL/app launch.

use super::actions::{background_unsupported, verify_value, ActionResult, BackgroundAction, BackgroundInput, Effect, Reason};
use super::{screen_rect_to_norm, Observation, RunningApp, ForegroundInput, WindowGeometry, WindowRect, WindowTarget, UiElement, MAX_ELEMENTS, MAX_TREE_DEPTH, MAX_VISITS, OBSERVE_BUDGET};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFEqual, CFRelease, CFRetain, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use crate::context::macos::{windows_for_pid, WindowInfo};
use std::ffi::c_void;
use std::io::Write;
use std::process::{Command, Stdio};

type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;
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

type CGEventRef = *const c_void;
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_MOUSE_EVENT_WINDOW_UNDER_POINTER: u32 = 91;
const K_CG_MOUSE_EVENT_WINDOW_CAN_HANDLE: u32 = 92;
const K_CG_SCROLL_UNIT_PIXEL: u32 = 0;
const K_CG_FLAG_SHIFT: u64 = 1 << 17;
const K_CG_FLAG_CTRL: u64 = 1 << 18;
const K_CG_FLAG_ALT: u64 = 1 << 19;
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
    fn AXUIElementCopyActionNames(el: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(el: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> AXError;
    fn AXValueGetValue(value: AXValueRef, the_type: i32, value_ptr: *mut c_void) -> bool;
    fn AXValueCreate(the_type: i32, value_ptr: *const c_void) -> AXValueRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, virtual_key: u16, key_down: bool) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, string_length: usize, unicode_string: *const u16);
    fn CGEventCreateMouseEvent(source: *const c_void, mouse_type: u32, pos: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(source: *const c_void, units: u32, wheel_count: u32, wheel1: i32, wheel2: i32) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventSetLocation(event: CGEventRef, point: CGPoint);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
    fn CGPreflightPostEventAccess() -> bool;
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

/// An immutable, retained AX proxy. Sharing the reference does not share the
/// underlying application's mutable state. The CF reference count and CFEqual
/// are thread-safe, and the proxy is only used here for snapshot identity checks.
#[derive(Debug)]
struct RetainedIdentity(AXUIElementRef);

unsafe impl Send for RetainedIdentity {}
unsafe impl Sync for RetainedIdentity {}

impl Drop for RetainedIdentity {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ElementIdentity(Option<Arc<RetainedIdentity>>);

impl ElementIdentity {
    pub(crate) fn default_empty() -> Self {
        Self(None)
    }

    fn from_element(element: &AxEl) -> Self {
        unsafe { CFRetain(element.0) };
        Self(Some(Arc::new(RetainedIdentity(element.0))))
    }

    fn matches(&self, element: &AxEl) -> bool {
        self.0.as_ref().is_some_and(|r| unsafe { CFEqual(r.0, element.0) != 0 })
    }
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

    /// The label shown to the model: title, else description, else the separate label
    /// the control points to (how native forms name a text field, e.g. "存储为："),
    /// else placeholder, else help text.
    fn label(&self) -> String {
        let nonempty = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        clip(
            nonempty(self.string("AXTitle"))
                .or_else(|| nonempty(self.string("AXDescription")))
                .or_else(|| self.element("AXTitleUIElement")
                    .and_then(|label| nonempty(label.string("AXValue")).or_else(|| nonempty(label.string("AXTitle")))))
                .or_else(|| nonempty(self.string("AXPlaceholderValue")))
                .or_else(|| nonempty(self.string("AXHelp")))
                .unwrap_or_default(),
            60,
        )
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

    fn set_string(&self, name: &'static str, value: &str) -> AXError {
        let key = CFString::from_static_string(name);
        let v = CFString::new(value);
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

    fn actions(&self) -> Vec<String> {
        let mut arr_ref: CFArrayRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyActionNames(self.0, &mut arr_ref) };
        if err != AX_SUCCESS || arr_ref.is_null() {
            return Vec::new();
        }
        let arr: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(arr_ref) };
        arr.iter().map(|s| s.to_string()).collect()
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

    fn press(&self) -> Result<(), String> {
        let act = CFString::from_static_string("AXPress");
        let err = unsafe { AXUIElementPerformAction(self.0, act.as_concrete_TypeRef()) };
        if err == AX_SUCCESS {
            Ok(())
        } else {
            Err(format!("AXPress 失败 (AXError {err})"))
        }
    }
}

/// Apps whose full accessibility tree we switched on (Chrome / Electron only expose web
/// content with these flags). They make some apps slower and disturb window animations,
/// so they are switched back off when the task ends (`release`).
static ENHANCED: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

fn enable_full_tree(pid: i32) {
    let mut g = ENHANCED.lock().unwrap();
    if g.get_or_insert_with(HashSet::new).insert(pid) {
        let el = AxEl::app(pid);
        el.set_bool("AXManualAccessibility", true);
        el.set_bool("AXEnhancedUserInterface", true);
    }
}

/// Undo `enable_full_tree` for every app this task touched.
pub(crate) fn release() {
    let pids: Vec<i32> = ENHANCED.lock().unwrap().take().map(|s| s.into_iter().collect()).unwrap_or_default();
    for pid in pids {
        let el = AxEl::app(pid);
        el.set_bool("AXEnhancedUserInterface", false);
        el.set_bool("AXManualAccessibility", false);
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
    unsafe { AXUIElementSetAttributeValue(field.0, key.as_concrete_TypeRef(), value.as_CFTypeRef()) == AX_SUCCESS }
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

fn find_app(app_name: &str) -> Option<RunningApp> {
    let needle = app_name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let apps = list_apps();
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

fn is_interesting_role(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXTextField"
            | "AXTextArea"
            | "AXSearchField"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXPopUpButton"
            | "AXComboBox"
            | "AXMenuButton"
            | "AXMenuItem"
            | "AXTab"
            | "AXLink"
            | "AXSlider"
            | "AXIncrementor"
            | "AXStaticText"
            | "AXRow"
            | "AXCell"
    )
}

fn clip(s: String, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

pub(crate) fn observe_app(app_name: &str, query: Option<&str>) -> Result<Observation, String> {
    let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    // Searching looks through far more of the tree (a long web page), listing only matches.
    let (max_visits, budget) = if query.is_some() { (MAX_VISITS * 4, OBSERVE_BUDGET * 2) } else { (MAX_VISITS, OBSERVE_BUDGET) };
    let Some(app_info) = find_app(app_name) else {
        return Err(format!("未找到运行中的应用「{app_name}」，可以先调用 open_app 打开它。"));
    };
    let pid = app_info.pid;
    let resolved_name = app_info.name;
    enable_full_tree(pid);
    let app_el = AxEl::app(pid);
    let identify = |window: AxEl| window_id(&window, pid).map(|id| (window, id));
    let (window, id) = app_el.element("AXFocusedWindow").and_then(&identify)
        .or_else(|| app_el.element("AXMainWindow").and_then(&identify))
        .or_else(|| app_el.children("AXWindows").into_iter().find_map(identify))
        .ok_or("无法唯一匹配无障碍窗口与截图窗口，请重新 observe")?;
    let target = WindowTarget { pid: i64::from(pid), id: i64::from(id) };
    let window_title = window.string("AXTitle").unwrap_or_default();
    let win_rect = window.rect_f64().ok_or_else(|| format!("读不到「{resolved_name}」的窗口位置，请稍后重试 observe。"))?;
    let geometry = geometry(win_rect)?;
    let elements = walk_ax(window, win_rect, query.as_deref(), MAX_ELEMENTS, max_visits, budget);

    let image_data_url = crate::context::screen::capture_window(target.id, None).map(|s| s.data_url());
    if window_geometry(target)? != geometry {
        return Err("观察期间窗口位置或缩放已变化，请重新 observe".into());
    }

    Ok(Observation {
        target,
        snapshot_id: 0,
        app_name: resolved_name,
        window_title,
        geometry,
        elements,
        image_data_url,
    })
}

/// Interesting controls under `root`, breadth first, framed relative to `base` (the
/// window, or the screen for the desktop).
fn walk_ax(
    root: AxEl, base: WindowRect, query: Option<&str>, limit: usize, max_visits: usize, budget: std::time::Duration,
) -> Vec<UiElement> {
    let started = std::time::Instant::now();
    let mut visits = 0usize;
    let mut elements = Vec::new();
    let mut queue: VecDeque<(AxEl, Vec<usize>, usize)> = VecDeque::new();
    queue.push_back((root, Vec::new(), 0));

    while let Some((el, path, depth)) = queue.pop_front() {
        if elements.len() >= limit || visits >= max_visits || started.elapsed() >= budget {
            break;
        }
        visits += 1;
        let role = el.string("AXRole").unwrap_or_default();
        let title = el.label();
        let value = el.string("AXValue").unwrap_or_default();
        let actions = el.actions();
        let clickable = actions.iter().any(|a| a == "AXPress" || a == "AXShowMenu");

        if depth > 0
            && (is_interesting_role(&role) || clickable)
            && (!title.trim().is_empty() || !value.trim().is_empty() || clickable)
            && query.is_none_or(|q| title.to_lowercase().contains(q) || value.to_lowercase().contains(q))
        {
            let id = elements.len() + 1;
            let kept_actions: Vec<String> = actions
                .into_iter()
                .filter(|a| matches!(a.as_str(), "AXPress" | "AXShowMenu" | "AXConfirm"))
                .collect();
            let frame = el.rect_f64().and_then(|r| screen_rect_to_norm(base, r));
            elements.push(UiElement {
                id,
                role,
                label: title,
                value: clip(value, 60),
                actions: kept_actions,
                frame,
                path: path.clone(),
                identity: ElementIdentity::from_element(&el),
            });
        }

        if depth < MAX_TREE_DEPTH {
            for (ci, child) in el.children("AXChildren").into_iter().take(40).enumerate() {
                let mut next_path = path.clone();
                next_path.push(ci);
                queue.push_back((child, next_path, depth + 1));
            }
        }
    }

    elements
}

/// The whole main display: a screenshot, then the controls of the focused window, the
/// menu bar of the app in front and the Dock, framed relative to the screen.
pub(crate) fn observe_desktop(query: Option<&str>) -> Result<Observation, String> {
    let geometry = desktop_geometry()?;
    let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let (max_visits, budget) = if query.is_some() { (MAX_VISITS * 4, OBSERVE_BUDGET * 2) } else { (MAX_VISITS, OBSERVE_BUDGET) };
    let q = query.as_deref();
    let own = std::process::id() as i32;
    let pid = front_pid();
    let mut elements = Vec::new();
    let mut front = String::new();
    if pid > 0 && pid != own {
        front = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .and_then(|app| app.localizedName()).map(|name| name.to_string()).unwrap_or_default();
        let app = AxEl::app(pid);
        if let Some(window) = app.element("AXFocusedWindow") {
            if let Some(title) = window.string("AXTitle").filter(|t| !t.is_empty()) {
                front = format!("{front}「{title}」");
            }
            elements.extend(walk_ax(window, geometry.rect, q, MAX_ELEMENTS - 35, max_visits, budget));
        }
        if let Some(menu) = app.element("AXMenuBar") {
            let room = MAX_ELEMENTS.saturating_sub(elements.len()).min(20);
            elements.extend(walk_ax(menu, geometry.rect, q, room, 200, std::time::Duration::from_millis(800)));
        }
    }
    let dock = NSWorkspace::sharedWorkspace().runningApplications().iter()
        .find(|app| app.bundleIdentifier().is_some_and(|id| id.to_string() == "com.apple.dock"))
        .map(|app| app.processIdentifier());
    if let Some(dock) = dock {
        let room = MAX_ELEMENTS.saturating_sub(elements.len());
        elements.extend(walk_ax(AxEl::app(dock), geometry.rect, q, room, 400, std::time::Duration::from_millis(1200)));
    }
    for (i, element) in elements.iter_mut().enumerate() {
        element.id = i + 1;
    }
    let image_data_url = crate::context::screen::capture_window(0, None).map(|s| s.data_url());
    Ok(Observation {
        target: WindowTarget::DESKTOP,
        snapshot_id: 0,
        app_name: "桌面".into(),
        window_title: if front.is_empty() { "整个主屏幕".into() } else { format!("整个主屏幕，前台：{front}") },
        geometry,
        elements,
        image_data_url,
    })
}

fn stale_element(message: impl Into<String>) -> ActionResult {
    ActionResult::refused(Reason::StaleSnapshot, message)
}

fn resolve_checked(target: WindowTarget, snapshot: &UiElement) -> Result<AxEl, ActionResult> {
    let mut current = resolve_window(target).map_err(stale_element)?;
    for &index in &snapshot.path {
        current = current.children("AXChildren").into_iter().nth(index)
            .ok_or_else(|| stale_element("控件路径已变化，请重新 observe"))?;
    }
    if !snapshot.identity.matches(&current)
        || current.string("AXRole").as_deref() != Some(snapshot.role.as_str())
        || current.label() != snapshot.label
    {
        return Err(stale_element("该编号已指向不同控件，请重新 observe"));
    }
    Ok(current)
}

pub(crate) fn ax_press(target: WindowTarget, snapshot: &UiElement) -> Result<(), ActionResult> {
    resolve_checked(target, snapshot)?.press().map_err(ActionResult::uncertain)
}

pub(crate) fn ax_set_value(target: WindowTarget, snapshot: &UiElement, value: &str) -> Result<Effect, ActionResult> {
    let el = resolve_checked(target, snapshot)?;
    let secure = el.string("AXSubrole").as_deref() == Some("AXSecureTextField");
    let previous = if secure { None } else { el.string("AXValue") };
    let err = el.set_string("AXValue", value);
    if err != AX_SUCCESS {
        return Err(ActionResult::uncertain(format!("写入 AXValue 失败 (AXError {err})")));
    }
    if secure {
        return Ok(Effect::Unverifiable);
    }
    Ok(verify_value(previous, value.to_owned(), || el.string("AXValue")))
}

/// All the text of the front window (a web page, a document) without scrolling: the
/// static text, headings and links of its accessibility tree, in reading order. Cut at
/// `max` chars.
pub(crate) fn read_text(target: WindowTarget, max: usize) -> Result<String, String> {
    enable_full_tree(target.pid as i32);
    let window = resolve_window(target)?;
    let started = std::time::Instant::now();
    let mut out = String::new();
    let mut visits = 0usize;
    // Depth-first keeps reading order (a paragraph's pieces stay together).
    let mut stack = vec![(window, 0usize)];
    while let Some((el, depth)) = stack.pop() {
        visits += 1;
        if visits > MAX_VISITS * 4 || started.elapsed() > OBSERVE_BUDGET * 2 || out.chars().count() >= max {
            break;
        }
        let role = el.string("AXRole").unwrap_or_default();
        let text = match role.as_str() {
            "AXStaticText" => el.string("AXValue"),
            "AXHeading" | "AXLink" | "AXButton" => el.string("AXTitle").or_else(|| el.string("AXDescription")),
            "AXTextArea" | "AXTextField" => el.string("AXValue"),
            _ => None,
        };
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            out.push_str(t.trim());
            out.push('\n');
            if role == "AXStaticText" || role == "AXTextArea" {
                continue; // its children repeat it
            }
        }
        if depth < 40 {
            let kids = el.children("AXChildren");
            for k in kids.into_iter().rev() {
                stack.push((k, depth + 1));
            }
        }
    }
    Ok(out)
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

fn pointer_window(input: ForegroundInput<'_>, point: CGPoint) -> Result<PointerHit, String> {
    input.check()?;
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
    let element = AxEl(hit);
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

pub(crate) fn click(input: ForegroundInput<'_>, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
    let pt = CGPoint { x, y };
    check_pointer(input, pt)?;
    let (down_ty, up_ty, btn) = match button {
        "right" => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, K_CG_MOUSE_BUTTON_RIGHT),
        "middle" => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP, K_CG_MOUSE_BUTTON_CENTER),
        _ => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, K_CG_MOUSE_BUTTON_LEFT),
    };
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, pt, K_CG_MOUSE_BUTTON_LEFT);
        if !mv.is_null() {
            CGEventPost(K_CG_SESSION_EVENT_TAP, mv);
            CFRelease(mv);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        for n in 1..=count.max(1) {
            check_pointer(input, pt)?;
            let down = CGEventCreateMouseEvent(std::ptr::null(), down_ty, pt, btn);
            let up = CGEventCreateMouseEvent(std::ptr::null(), up_ty, pt, btn);
            if down.is_null() || up.is_null() {
                if !down.is_null() { CFRelease(down); }
                if !up.is_null() { CFRelease(up); }
                return Err("创建鼠标事件失败".into());
            }
            CGEventSetIntegerValueField(down, K_CG_MOUSE_EVENT_CLICK_STATE, n as i64);
            CGEventSetIntegerValueField(up, K_CG_MOUSE_EVENT_CLICK_STATE, n as i64);
            CGEventPost(K_CG_SESSION_EVENT_TAP, down);
            std::thread::sleep(std::time::Duration::from_millis(18));
            CGEventPost(K_CG_SESSION_EVENT_TAP, up);
            CFRelease(down);
            CFRelease(up);
            if n < count {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }
    Ok(())
}

pub(crate) fn hover(input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
    let point = CGPoint { x, y };
    check_pointer(input, point)?;
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, point, K_CG_MOUSE_BUTTON_LEFT);
        if mv.is_null() {
            return Err("创建鼠标事件失败".into());
        }
        CGEventPost(K_CG_SESSION_EVENT_TAP, mv);
        CFRelease(mv);
    }
    Ok(())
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

pub(crate) fn drag(input: ForegroundInput<'_>, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<(), String> {
    let start = CGPoint { x: fx, y: fy };
    let end = CGPoint { x: tx, y: ty };
    check_pointer(input, start)?;
    check_pointer(input, end)?;
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, start, K_CG_MOUSE_BUTTON_LEFT);
        if !mv.is_null() {
            CGEventPost(K_CG_SESSION_EVENT_TAP, mv);
            CFRelease(mv);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        check_pointer(input, start)?;
        let up = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_UP, end, K_CG_MOUSE_BUTTON_LEFT);
        if up.is_null() {
            return Err("创建拖拽结束事件失败".into());
        }
        let down = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_DOWN, start, K_CG_MOUSE_BUTTON_LEFT);
        if down.is_null() {
            CFRelease(up);
            return Err("创建拖拽事件失败".into());
        }
        CGEventPost(K_CG_SESSION_EVENT_TAP, down);
        CFRelease(down);

        let steps = 12;
        let mut result = Ok(());
        for i in 1..=steps {
            if let Err(error) = input.check() {
                result = Err(error);
                break;
            }
            let t = i as f64 / steps as f64;
            let pt = CGPoint { x: fx + (tx - fx) * t, y: fy + (ty - fy) * t };
            let ev = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_DRAGGED, pt, K_CG_MOUSE_BUTTON_LEFT);
            if !ev.is_null() {
                CGEventPost(K_CG_SESSION_EVENT_TAP, ev);
                CFRelease(ev);
            }
            std::thread::sleep(std::time::Duration::from_millis(14));
        }

        let result = result.and_then(|()| input.check());
        if result.is_err() {
            // Release the button at the live pointer after an interrupted drag.
            let current = CGEventCreate(std::ptr::null());
            if !current.is_null() {
                CGEventSetLocation(up, CGEventGetLocation(current));
                CFRelease(current);
            }
        }
        CGEventPost(K_CG_SESSION_EVENT_TAP, up);
        CFRelease(up);
        result
    }
}

pub(crate) fn scroll(input: ForegroundInput<'_>, x: f64, y: f64, dx: i32, dy: i32) -> Result<(), String> {
    let pt = CGPoint { x, y };
    check_pointer(input, pt)?;
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, pt, K_CG_MOUSE_BUTTON_LEFT);
        if !mv.is_null() {
            CGEventPost(K_CG_SESSION_EVENT_TAP, mv);
            CFRelease(mv);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Positive `dy` means "scroll down the page", which is negative wheel1 on macOS CGEvent.
        let chunks = 6;
        let step_y = -dy / chunks;
        let rem_y = -dy % chunks;
        let step_x = -dx / chunks;
        let rem_x = -dx % chunks;
        for i in 0..chunks {
            check_pointer(input, pt)?;
            let wy = step_y + if i == 0 { rem_y } else { 0 };
            let wx = step_x + if i == 0 { rem_x } else { 0 };
            let ev = CGEventCreateScrollWheelEvent(std::ptr::null(), K_CG_SCROLL_UNIT_PIXEL, 2, wy, wx);
            if ev.is_null() {
                return Err("创建滚动事件失败".into());
            }
            CGEventSetLocation(ev, pt);
            CGEventPost(K_CG_SESSION_EVENT_TAP, ev);
            CFRelease(ev);
            std::thread::sleep(std::time::Duration::from_millis(18));
        }
    }
    Ok(())
}

fn keycode(key: &str) -> Option<u16> {
    Some(match key.to_lowercase().as_str() {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7,
        "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15,
        "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22,
        "5" => 23, "9" => 25, "7" => 26, "8" => 28, "0" => 29, "o" => 31, "u" => 32,
        "i" => 34, "p" => 35, "return" | "enter" => 36, "l" => 37, "j" => 38, "k" => 40,
        "n" => 45, "m" => 46, "tab" => 48, "space" => 49, "delete" | "backspace" => 51,
        "escape" | "esc" => 53, "home" => 115, "pageup" => 116, "forwarddelete" => 117,
        "end" => 119, "pagedown" => 121, "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118,
        "f5" => 96, "f6" => 97, "f7" => 98, "f8" => 100, "f9" => 101, "f10" => 109,
        "f11" => 103, "f12" => 111, "left" => 123, "right" => 124, "down" => 125, "up" => 126,
        _ => return None,
    })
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

pub(crate) fn type_text(input: ForegroundInput<'_>, text: &str, press_enter: bool) -> Result<(), String> {
    input.check()?;
    for chunk in utf16_chunks(text) {
        input.check()?;
        unsafe {
            let down = CGEventCreateKeyboardEvent(std::ptr::null(), 0, true);
            let up = CGEventCreateKeyboardEvent(std::ptr::null(), 0, false);
            if down.is_null() || up.is_null() {
                if !down.is_null() { CFRelease(down); }
                if !up.is_null() { CFRelease(up); }
                return Err("创建文本输入事件失败".into());
            }
            CGEventSetFlags(down, 0);
            CGEventSetFlags(up, 0);
            CGEventKeyboardSetUnicodeString(down, chunk.len(), chunk.as_ptr());
            CGEventKeyboardSetUnicodeString(up, chunk.len(), chunk.as_ptr());
            CGEventPost(K_CG_SESSION_EVENT_TAP, down);
            CGEventPost(K_CG_SESSION_EVENT_TAP, up);
            CFRelease(down);
            CFRelease(up);
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
    if press_enter {
        std::thread::sleep(std::time::Duration::from_millis(30));
        send_hotkey(input, "return", &[])?;
    }
    Ok(())
}

pub(crate) fn send_hotkey(input: ForegroundInput<'_>, key: &str, modifiers: &[String]) -> Result<(), String> {
    let Some(code) = keycode(key) else {
        return Err(format!("不支持的按键：{key}"));
    };
    input.check()?;
    let flags = modifier_flags(modifiers);
    unsafe {
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), code, true);
        let up = CGEventCreateKeyboardEvent(std::ptr::null(), code, false);
        if down.is_null() || up.is_null() {
            if !down.is_null() { CFRelease(down); }
            if !up.is_null() { CFRelease(up); }
            return Err("创建键盘事件失败".into());
        }
        // Always set (even to 0): otherwise modifiers the user is physically holding leak in.
        CGEventSetFlags(down, flags);
        CGEventSetFlags(up, flags);
        CGEventPost(K_CG_SESSION_EVENT_TAP, down);
        CGEventPost(K_CG_SESSION_EVENT_TAP, up);
        CFRelease(down);
        CFRelease(up);
    }
    Ok(())
}

fn modifier_flags(modifiers: &[String]) -> u64 {
    let mut flags = 0u64;
    for m in modifiers {
        match m.to_lowercase().as_str() {
            "mod" | "cmd" | "command" | "meta" => flags |= K_CG_FLAG_CMD,
            "shift" => flags |= K_CG_FLAG_SHIFT,
            "alt" | "option" => flags |= K_CG_FLAG_ALT,
            "ctrl" | "control" => flags |= K_CG_FLAG_CTRL,
            _ => {}
        }
    }
    flags
}

struct OwnedEvent(CGEventRef);

impl OwnedEvent {
    fn new(event: CGEventRef) -> Result<Self, ActionResult> {
        if event.is_null() {
            return Err(ActionResult::refused(Reason::ActionFailed, "创建后台输入事件失败"));
        }
        Ok(Self(event))
    }

    fn post(&self, input: &BackgroundInput<'_>) {
        unsafe { CGEventPostToPid(input.target.pid as i32, self.0) };
        input.mark_posted();
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

/// Core Graphics routes to a process. Only use it when we can tie that process's
/// event routing to one visible window, and recheck between discrete gestures.
fn check_background(input: &BackgroundInput<'_>, keyboard: bool) -> Result<(), ActionResult> {
    input.check()?;
    let pid = input.target.pid as i32;
    let window = AxEl::app(pid);
    let windows = window.children("AXWindows");
    let [only] = windows.as_slice() else {
        return Err(background_unsupported("应用有多个窗口，后台事件无法唯一指定窗口"));
    };
    let visible = crate::context::macos::windows_for_pid(pid, true);
    if window_id(only, pid).map(i64::from) != Some(input.target.id)
        || !matches!(visible.as_slice(), [window] if i64::from(window.id) == input.target.id)
    {
        return Err(background_unsupported("后台事件要求目标窗口可见且可唯一确认"));
    }
    if keyboard {
        let focused = window.element("AXFocusedWindow").and_then(|w| window_id(&w, pid));
        if focused.map(i64::from) != Some(input.target.id) {
            return Err(background_unsupported("应用没有可确认的后台键盘焦点"));
        }
    }
    Ok(())
}

fn background_keyboard_pair(
    input: &BackgroundInput<'_>, key: u16, flags: u64, text: &[u16], text_focus: Option<&AxEl>,
) -> Result<(), ActionResult> {
    check_background(input, true)?;
    if let Some(expected) = text_focus {
        let focused = AxEl::app(input.target.pid as i32).element("AXFocusedUIElement");
        if !focused.is_some_and(|actual| unsafe { CFEqual(actual.0, expected.0) } != 0) {
            return Err(background_unsupported("应用的输入控件焦点已变化"));
        }
    }
    let down = OwnedEvent::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), key, true) })?;
    let up = OwnedEvent::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), key, false) })?;
    for event in [&down, &up] {
        unsafe {
            CGEventSetFlags(event.0, flags);
            if !text.is_empty() {
                CGEventKeyboardSetUnicodeString(event.0, text.len(), text.as_ptr());
            }
        }
        event.post(input);
    }
    Ok(())
}

fn prepare_background_pointer(event: &OwnedEvent, input: &BackgroundInput<'_>, point: CGPoint) {
    unsafe {
        CGEventSetFlags(event.0, 0);
        CGEventSetLocation(event.0, point);
        CGEventSetIntegerValueField(event.0, K_CG_MOUSE_EVENT_WINDOW_UNDER_POINTER, input.target.id);
        CGEventSetIntegerValueField(event.0, K_CG_MOUSE_EVENT_WINDOW_CAN_HANDLE, input.target.id);
    }
}

/// A coordinate click can use the semantic route only when both the snapshot
/// and the app's own hit test agree on the same live AX element.
pub(crate) fn background_press(
    input: &BackgroundInput<'_>, snapshot: &UiElement, x: f64, y: f64,
) -> Result<(), ActionResult> {
    input.check()?;
    let target = resolve_checked(input.target, snapshot)?;
    let app = AxEl::app(input.target.pid as i32);
    let mut result = std::ptr::null();
    let status = unsafe { AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &mut result) };
    if status != AX_SUCCESS || result.is_null() {
        return Err(stale_element("无法复核坐标对应的控件，请重新 observe"));
    }
    let mut hit = AxEl(result);
    for _ in 0..MAX_TREE_DEPTH {
        if snapshot.identity.matches(&hit) {
            input.check()?;
            return target.press().map_err(ActionResult::uncertain);
        }
        let Some(parent) = hit.element("AXParent") else { break };
        hit = parent;
    }
    Err(stale_element("坐标处的控件已变化，请重新 observe"))
}

pub(crate) fn background_action(input: &BackgroundInput<'_>, action: BackgroundAction<'_>) -> Result<(), ActionResult> {
    if !unsafe { CGPreflightPostEventAccess() } {
        return Err(ActionResult::refused(Reason::PermissionDenied, "macOS 未授予事件投递权限"));
    }
    match action {
        BackgroundAction::Click { x, y, button: "left", count } => {
            let point = CGPoint { x, y };
            for n in 1..=count {
                check_background(input, false)?;
                let down = OwnedEvent::new(unsafe {
                    CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_DOWN, point, K_CG_MOUSE_BUTTON_LEFT)
                })?;
                let up = OwnedEvent::new(unsafe {
                    CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_UP, point, K_CG_MOUSE_BUTTON_LEFT)
                })?;
                for event in [&down, &up] {
                    prepare_background_pointer(event, input, point);
                    unsafe { CGEventSetIntegerValueField(event.0, K_CG_MOUSE_EVENT_CLICK_STATE, i64::from(n)) };
                    event.post(input);
                }
                if n < count {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }
        BackgroundAction::Click { .. } => return Err(background_unsupported("macOS 实验通道目前只开放左键")),
        BackgroundAction::Scroll { x, y, dx, dy } => {
            check_background(input, false)?;
            let point = CGPoint { x, y };
            let event = OwnedEvent::new(unsafe {
                CGEventCreateScrollWheelEvent(std::ptr::null(), K_CG_SCROLL_UNIT_PIXEL, 2, -dy, -dx)
            })?;
            prepare_background_pointer(&event, input, point);
            event.post(input);
        }
        BackgroundAction::Type { replace: true, .. } | BackgroundAction::Type { press_enter: true, .. } => {
            return Err(background_unsupported("后台文本原型只投递纯文本，可用 ax_set_value 替换字段"));
        }
        BackgroundAction::Type { text, .. } => {
            let pid = input.target.pid as i32;
            let focus = AxEl::app(pid).element("AXFocusedUIElement")
                .filter(|element| {
                    let role = element.string("AXRole");
                    let window = element.element("AXWindow").and_then(|w| window_id(&w, pid));
                    matches!(role.as_deref(), Some("AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"))
                        && window.map(i64::from) == Some(input.target.id)
                })
                .ok_or_else(|| background_unsupported("后台文本要求目标窗口已有可确认的输入控件焦点"))?;
            for (index, chunk) in utf16_chunks(text).into_iter().enumerate() {
                if index > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(12));
                }
                background_keyboard_pair(input, 0, 0, &chunk, Some(&focus))?;
            }
        }
        BackgroundAction::Hotkey { key, modifiers, repeat } => {
            let code = keycode(key).ok_or_else(|| ActionResult::refused(Reason::InvalidArguments, "不支持的按键"))?;
            let flags = modifier_flags(&modifiers);
            for i in 0..repeat {
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(45));
                }
                background_keyboard_pair(input, code, flags, &[], None)?;
            }
        }
    }
    Ok(())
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

pub(crate) fn window_control(target: WindowTarget, action: &str, input: ForegroundInput<'_>) -> Result<String, String> {
    match action {
        "focus" => Ok("已将窗口置顶聚焦".into()),
        "minimize" => {
            let window = resolve_window(target)?;
            let err = window.set_bool("AXMinimized", true);
            if err != AX_SUCCESS {
                return Err(format!("最小化失败 (AXError {err})"));
            }
            Ok("已请求最小化窗口".into())
        }
        "maximize" => {
            send_hotkey(input, "f", &["ctrl".into(), "cmd".into()])?;
            Ok("已发送最大化/全屏快捷键".into())
        }
        "close_tab" => {
            send_hotkey(input, "w", &["mod".into()])?;
            Ok("已发送关闭标签页快捷键".into())
        }
        other => Err(format!("不支持的窗口操作：{other}")),
    }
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

/// Click a menu-bar item by its path, e.g. ["文件", "导出为", "PDF…"]. Titles match
/// exactly first, then by containment (ignoring "…" and case).
pub(crate) fn menu_select(app_name: &str, path: &[String]) -> Result<String, String> {
    if path.is_empty() {
        return Err("path 至少要有一级菜单".into());
    }
    let app = find_app(app_name).ok_or_else(|| format!("未找到运行中的应用「{app_name}」"))?;
    // Menus answer AXPress from behind too; in front is only nicer for what follows.
    let _ = activate_pid(app.pid);
    let el = AxEl::app(app.pid);
    let bar = el.element("AXMenuBar").ok_or("读不到这个应用的菜单栏")?;
    let norm = |s: &str| s.trim().trim_end_matches('…').trim_end_matches("...").trim().to_lowercase();
    let pick = |items: Vec<AxEl>, want: &str| -> Result<AxEl, String> {
        let w = norm(want);
        let titled: Vec<(String, AxEl)> = items.into_iter().map(|i| (i.string("AXTitle").unwrap_or_default(), i)).filter(|(t, _)| !t.is_empty()).collect();
        let names: Vec<String> = titled.iter().map(|(t, _)| t.clone()).collect();
        let pos = titled.iter().position(|(t, _)| norm(t) == w).or_else(|| titled.iter().position(|(t, _)| norm(t).contains(&w)));
        match pos {
            Some(i) => Ok(titled.into_iter().nth(i).map(|(_, e)| e).unwrap()),
            None => Err(format!("没有「{want}」，这一级有：{}", names.join("、"))),
        }
    };
    let mut item = pick(bar.children("AXChildren"), &path[0])?;
    for want in &path[1..] {
        // A menu item's submenu is its only child (AXMenu), whose children are the items.
        let menu = item.children("AXChildren").into_iter().next().ok_or_else(|| format!("「{want}」的上一级没有子菜单"))?;
        item = pick(menu.children("AXChildren"), want)?;
    }
    if item.attr("AXEnabled").and_then(|v| v.downcast::<CFBoolean>()).map(bool::from) == Some(false) {
        return Err(format!("菜单项「{}」现在是灰的（不可用）", path.join(" › ")));
    }
    item.press()?;
    Ok(format!("已点菜单 {}，请 observe 看结果", path.join(" › ")))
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
