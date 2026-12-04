//! macOS Computer Use backend: Accessibility (`AXUIElement`), window-only screenshots,
//! CoreGraphics input (`CGEvent` with logical screen coordinates), clipboard, and URL/app launch.

use super::{screen_rect_to_norm, Observation, RunningApp, TargetHandle, UiElement, MAX_ELEMENTS, MAX_TREE_DEPTH, MAX_VISITS, OBSERVE_BUDGET};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFRelease, CFRetain, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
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
const K_CG_SCROLL_UNIT_PIXEL: u32 = 0;
const K_CG_FLAG_SHIFT: u64 = 1 << 17;
const K_CG_FLAG_CTRL: u64 = 1 << 18;
const K_CG_FLAG_ALT: u64 = 1 << 19;
const K_CG_FLAG_CMD: u64 = 1 << 20;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementCopyActionNames(el: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(el: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> AXError;
    fn AXValueGetValue(value: AXValueRef, the_type: i32, value_ptr: *mut c_void) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, virtual_key: u16, key_down: bool) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, string_length: usize, unicode_string: *const u16);
    fn CGEventCreateMouseEvent(source: *const c_void, mouse_type: u32, pos: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(source: *const c_void, units: u32, wheel_count: u32, wheel1: i32, wheel2: i32) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPost(tap: u32, event: CGEventRef);
}

struct AxEl(AXUIElementRef);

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

    /// The label shown to the model: title, else description, else help text.
    fn label(&self) -> String {
        clip(
            self.string("AXTitle")
                .or_else(|| self.string("AXDescription"))
                .or_else(|| self.string("AXHelp"))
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

fn front_pid() -> i32 {
    NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()).unwrap_or(0)
}

/// Bring app `pid` to the front and confirm it is there: synthetic input must never land
/// in whatever other app has focus. (Since macOS 14 activation is cooperative and can be
/// refused silently; LaunchServices `open` is the reliable fallback.)
fn activate_pid(pid: i32) -> Result<(), String> {
    if front_pid() == pid {
        return Ok(());
    }
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return Err("目标应用已退出，请重新 observe".into());
    };
    app.activateWithOptions(NSApplicationActivationOptions::empty());
    for i in 0..12 {
        std::thread::sleep(std::time::Duration::from_millis(40));
        if front_pid() == pid {
            return Ok(());
        }
        if i == 3 {
            if let Some(bundle) = app.bundleIdentifier().map(|s| s.to_string()) {
                let _ = Command::new("/usr/bin/open").args(["-b", &bundle]).output();
            }
        }
    }
    Err("无法把目标应用切到前台，为避免误操作其他窗口已取消这一步；请重新 observe 或请用户手动切到该应用".into())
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
    // Only the frontmost window: coordinates are relative to it (and so is the
    // screenshot), so elements of other windows could not be addressed anyway.
    let Some(window) = app_el.children("AXWindows").into_iter().next() else {
        return Err(format!("应用「{resolved_name}」已运行但当前没有可见窗口，可调用 open_app 唤起它的窗口。"));
    };

    let window_title = window.string("AXTitle").unwrap_or_default();
    let Some(win_rect) = window.rect_f64() else {
        return Err(format!("读不到「{resolved_name}」的窗口位置，请稍后重试 observe。"));
    };
    let started = std::time::Instant::now();
    let mut visits = 0usize;
    let mut elements = Vec::new();
    let mut queue: VecDeque<(AxEl, Vec<usize>, usize)> = VecDeque::new();
    queue.push_back((window, vec![0], 0));

    while let Some((el, path, depth)) = queue.pop_front() {
        if elements.len() >= MAX_ELEMENTS || visits >= max_visits || started.elapsed() >= budget {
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
            && query.as_ref().is_none_or(|q| title.to_lowercase().contains(q) || value.to_lowercase().contains(q))
        {
            let id = elements.len() + 1;
            let kept_actions: Vec<String> = actions
                .into_iter()
                .filter(|a| matches!(a.as_str(), "AXPress" | "AXShowMenu" | "AXConfirm"))
                .collect();
            let frame = el.rect_f64().and_then(|r| screen_rect_to_norm(win_rect, r));
            elements.push(UiElement {
                id,
                role,
                label: title,
                value: clip(value, 60),
                actions: kept_actions,
                frame,
                path: path.clone(),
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

    let image_data_url = crate::context::screen::capture(crate::context::PrevFocus(pid as isize)).map(|s| s.data_url());

    Ok(Observation {
        handle: TargetHandle(pid as i64),
        pid: pid as i64,
        app_name: resolved_name,
        window_title,
        win_rect,
        elements,
        image_data_url,
    })
}

/// Re-resolve an element by its tree path and check it is still the one the model saw
/// (same role and label): a list that re-sorted must not get a different item pressed.
fn resolve_checked(pid: i32, path: &[usize], role: &str, label: &str) -> Result<AxEl, String> {
    let el = resolve_path(pid, path)?;
    if el.string("AXRole").unwrap_or_default() != role || el.label() != label {
        return Err("界面已变化（该编号对应的控件已不是原来那个），请重新 observe".into());
    }
    Ok(el)
}

fn resolve_path(pid: i32, path: &[usize]) -> Result<AxEl, String> {
    let Some((&win_idx, rest)) = path.split_first() else {
        return Err("无效控件路径".into());
    };
    let app_el = AxEl::app(pid);
    let mut cur = app_el
        .children("AXWindows")
        .into_iter()
        .nth(win_idx)
        .ok_or_else(|| "窗口已变化，请重新 observe".to_string())?;
    for &ci in rest {
        cur = cur
            .children("AXChildren")
            .into_iter()
            .nth(ci)
            .ok_or_else(|| "界面已变化，请重新 observe".to_string())?;
    }
    Ok(cur)
}

pub(crate) fn ax_press(handle: TargetHandle, path: &[usize], role: &str, label: &str) -> Result<(), String> {
    resolve_checked(handle.0 as i32, path, role, label)?.press()
}

pub(crate) fn ax_set_value(handle: TargetHandle, path: &[usize], role: &str, label: &str, value: &str) -> Result<(), String> {
    let el = resolve_checked(handle.0 as i32, path, role, label)?;
    el.set_bool("AXFocused", true);
    let err = el.set_string("AXValue", value);
    if err == AX_SUCCESS {
        Ok(())
    } else {
        Err(format!("写入 AXValue 失败 (AXError {err})"))
    }
}

/// All the text of the front window (a web page, a document) without scrolling: the
/// static text, headings and links of its accessibility tree, in reading order. Cut at
/// `max` chars.
pub(crate) fn read_text(handle: TargetHandle, max: usize) -> Result<String, String> {
    let pid = handle.0 as i32;
    enable_full_tree(pid);
    let app_el = AxEl::app(pid);
    let Some(window) = app_el.children("AXWindows").into_iter().next() else {
        return Err("目标应用没有窗口".into());
    };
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

pub(crate) fn click(handle: TargetHandle, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
    activate_pid(handle.0 as i32)?;
    let pt = CGPoint { x, y };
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

pub(crate) fn hover(handle: TargetHandle, x: f64, y: f64) -> Result<(), String> {
    activate_pid(handle.0 as i32)?;
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, CGPoint { x, y }, K_CG_MOUSE_BUTTON_LEFT);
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

pub(crate) fn drag(handle: TargetHandle, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<(), String> {
    activate_pid(handle.0 as i32)?;
    let start = CGPoint { x: fx, y: fy };
    let end = CGPoint { x: tx, y: ty };
    unsafe {
        let mv = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_MOUSE_MOVED, start, K_CG_MOUSE_BUTTON_LEFT);
        if !mv.is_null() {
            CGEventPost(K_CG_SESSION_EVENT_TAP, mv);
            CFRelease(mv);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        let down = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_DOWN, start, K_CG_MOUSE_BUTTON_LEFT);
        if down.is_null() {
            return Err("创建拖拽事件失败".into());
        }
        CGEventPost(K_CG_SESSION_EVENT_TAP, down);
        CFRelease(down);

        let steps = 12;
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let pt = CGPoint { x: fx + (tx - fx) * t, y: fy + (ty - fy) * t };
            let ev = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_DRAGGED, pt, K_CG_MOUSE_BUTTON_LEFT);
            if !ev.is_null() {
                CGEventPost(K_CG_SESSION_EVENT_TAP, ev);
                CFRelease(ev);
            }
            std::thread::sleep(std::time::Duration::from_millis(14));
        }

        let up = CGEventCreateMouseEvent(std::ptr::null(), K_CG_EVENT_LEFT_MOUSE_UP, end, K_CG_MOUSE_BUTTON_LEFT);
        if !up.is_null() {
            CGEventPost(K_CG_SESSION_EVENT_TAP, up);
            CFRelease(up);
        }
    }
    Ok(())
}

pub(crate) fn scroll(handle: TargetHandle, x: f64, y: f64, dx: i32, dy: i32) -> Result<(), String> {
    activate_pid(handle.0 as i32)?;
    let pt = CGPoint { x, y };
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
        for i in 0..chunks {
            let wy = step_y + if i == 0 { rem_y } else { 0 };
            let ev = CGEventCreateScrollWheelEvent(std::ptr::null(), K_CG_SCROLL_UNIT_PIXEL, 2, wy, step_x);
            if !ev.is_null() {
                CGEventPost(K_CG_SESSION_EVENT_TAP, ev);
                CFRelease(ev);
            }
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

pub(crate) fn type_text(handle: TargetHandle, text: &str, press_enter: bool) -> Result<(), String> {
    activate_pid(handle.0 as i32)?;
    let units: Vec<u16> = text.encode_utf16().collect();
    for chunk in units.chunks(16) {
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
        send_hotkey(handle, "return", &[])?;
    }
    Ok(())
}

pub(crate) fn send_hotkey(handle: TargetHandle, key: &str, modifiers: &[String]) -> Result<(), String> {
    let Some(code) = keycode(key) else {
        return Err(format!("不支持的按键：{key}"));
    };
    activate_pid(handle.0 as i32)?;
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

pub(crate) fn window_control(handle: TargetHandle, action: &str) -> Result<String, String> {
    let pid = handle.0 as i32;
    match action {
        "focus" => {
            activate_pid(pid)?;
            Ok("已将窗口置顶聚焦".into())
        }
        "minimize" => {
            let app_el = AxEl::app(pid);
            if let Some(w) = app_el.children("AXWindows").into_iter().next() {
                w.set_bool("AXMinimized", true);
                Ok("已最小化窗口".into())
            } else {
                Err("未找到窗口".into())
            }
        }
        "maximize" => {
            send_hotkey(handle, "f", &["ctrl".into(), "cmd".into()])?;
            Ok("已切换最大化/全屏".into())
        }
        "close_tab" => {
            send_hotkey(handle, "w", &["mod".into()])?;
            Ok("已关闭当前标签页".into())
        }
        other => Err(format!("不支持的窗口操作：{other}")),
    }
}
