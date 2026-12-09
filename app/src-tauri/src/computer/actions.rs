//! Dispatch one action against the current observation and report what was verified.

use super::{norm_to_screen, platform, ForegroundInput, Observation, UiElement, WindowGeometry, WindowTarget};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tauri::AppHandle;

#[derive(Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum DeliveryMode {
    #[default]
    Background,
    Foreground,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    Delivered,
    Refused,
    Unknown,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Effect {
    Confirmed,
    Unverifiable,
    SuspectedNoop,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    InvalidArguments,
    StaleSnapshot,
    WindowUnavailable,
    GeometryChanged,
    BackgroundUnsupported,
    PermissionDenied,
    ForegroundUnavailable,
    Cancelled,
    ActionFailed,
    PartialDelivery,
    DeliveryUnconfirmed,
}

#[derive(Serialize)]
pub(super) struct ActionResult {
    delivery: Delivery,
    #[serde(skip_serializing_if = "Option::is_none")]
    effect: Option<Effect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    message: String,
}

impl ActionResult {
    pub(super) fn refused(reason: Reason, message: impl Into<String>) -> Self {
        Self { delivery: Delivery::Refused, effect: None, reason: Some(reason), message: message.into() }
    }

    fn delivered(effect: Effect, message: impl Into<String>) -> Self {
        Self {
            delivery: Delivery::Delivered,
            effect: Some(effect),
            reason: None,
            message: message.into(),
        }
    }

    pub(super) fn uncertain(message: impl Into<String>) -> Self {
        Self {
            delivery: Delivery::Unknown,
            effect: Some(Effect::Unverifiable),
            reason: Some(Reason::ActionFailed),
            message: message.into(),
        }
    }

    fn after_partial_delivery(self) -> Self {
        Self {
            delivery: Delivery::Unknown,
            effect: Some(Effect::Unverifiable),
            reason: Some(Reason::PartialDelivery),
            message: format!("动作可能已部分生效，请先 observe 再决定是否重试。{}", self.message),
        }
    }

    pub(super) fn tool_output(self) -> (bool, String) {
        let ok = matches!(self.delivery, Delivery::Delivered)
            && !matches!(self.effect, Some(Effect::SuspectedNoop));
        let output = serde_json::to_string(&self).expect("action result is serializable");
        (ok, output)
    }
}

pub(super) fn uses_mode(name: &str) -> bool {
    matches!(name, "click" | "drag" | "hover" | "scroll" | "type_text" | "send_hotkey")
}

pub(super) fn uses_snapshot(name: &str) -> bool {
    uses_mode(name) || matches!(name, "ax_press" | "ax_set_value" | "window_control" | "zoom" | "read_text")
}

pub(super) fn snapshot<'a>(observation: Option<&'a Observation>, args: &Value) -> Result<&'a Observation, ActionResult> {
    observation
        .filter(|obs| args["snapshot_id"].as_u64() == Some(obs.snapshot_id))
        .ok_or_else(|| ActionResult::refused(Reason::StaleSnapshot, "请重新 observe 并使用最新的 snapshot_id"))
}

fn current_geometry(target: WindowTarget, geometry: WindowGeometry) -> Result<WindowGeometry, ActionResult> {
    let current = platform::window_geometry(target)
        .map_err(|error| ActionResult::refused(Reason::WindowUnavailable, error))?;
    if !geometry.compatible_with(current) {
        return Err(ActionResult::refused(Reason::GeometryChanged, "窗口大小或显示缩放已变化，请重新 observe"));
    }
    Ok(current)
}

pub(super) fn window_for_read(target: WindowTarget, geometry: WindowGeometry, needs_geometry: bool) -> Result<(), ActionResult> {
    if needs_geometry {
        current_geometry(target, geometry)?;
    } else {
        platform::window_geometry(target)
            .map_err(|error| ActionResult::refused(Reason::WindowUnavailable, error))?;
    }
    Ok(())
}

struct ForegroundLease<'a> {
    _overlay: Option<crate::cu_overlay::ForegroundOverlay<'a>>,
    restore: Option<(WindowTarget, WindowTarget)>,
}

impl<'a> ForegroundLease<'a> {
    /// `app` is None only for the end-to-end tests, which run without Fairy's overlay.
    fn enter(app: Option<&'a AppHandle>, center: Option<(f64, f64)>, sends_escape: bool) -> Result<Self, ActionResult> {
        let overlay = app.map(|app| crate::cu_overlay::ForegroundOverlay::enter(app, center, sends_escape))
            .transpose()
            .map_err(|error| ActionResult::refused(Reason::ForegroundUnavailable, error))?;
        Ok(Self { _overlay: overlay, restore: None })
    }

    fn raise(&mut self, target: WindowTarget, restore: bool) -> Result<(), ActionResult> {
        // The desktop has no window to raise, but the input must not go to Fairy's own
        // panel when that is in front.
        if target.is_desktop() {
            return platform::yield_foreground().map_err(|error| ActionResult::refused(Reason::ForegroundUnavailable, error));
        }
        if restore {
            self.restore = platform::foreground_window()
                .filter(|previous| *previous != target)
                .map(|previous| (target, previous));
        }
        platform::raise_window(target)
            .map_err(|error| ActionResult::refused(Reason::ForegroundUnavailable, error))
    }

}

impl Drop for ForegroundLease<'_> {
    fn drop(&mut self) {
        let Some((target, previous)) = self.restore else { return };
        // Owned popups may be opened by the action. They count as borrowed focus
        // on Windows, but receive input only when they have their own snapshot.
        #[cfg(windows)]
        let still_borrowed = platform::owns_foreground(target);
        #[cfg(target_os = "macos")]
        let still_borrowed = platform::is_foreground(target);
        if still_borrowed {
            platform::restore_window(previous);
        }
    }
}

pub(super) async fn launch(
    app: &AppHandle,
    stop: &Arc<AtomicBool>,
    action: impl FnOnce() -> Result<String, String> + Send + 'static,
) -> (bool, String) {
    let app = app.clone();
    let stop = stop.clone();
    dispatch(move || {
        let _lease = match ForegroundLease::enter(Some(&app), None, false) {
            Ok(lease) => lease,
            Err(error) => return error,
        };
        if let Some(cancelled) = cancellation(&stop) {
            return cancelled;
        }
        action_result(action())
    }).await
}

fn cancellation(stop: &AtomicBool) -> Option<ActionResult> {
    stop.load(Ordering::SeqCst).then(|| ActionResult::refused(Reason::Cancelled, "已停止"))
}

fn action_result(result: Result<String, String>) -> ActionResult {
    match result {
        Ok(message) => ActionResult::delivered(Effect::Unverifiable, message),
        Err(error) => ActionResult::uncertain(error),
    }
}

async fn dispatch(action: impl FnOnce() -> ActionResult + Send + 'static) -> (bool, String) {
    tokio::task::spawn_blocking(action).await
        .unwrap_or_else(|error| ActionResult::uncertain(error.to_string()))
        .tool_output()
}

pub(super) async fn run(
    app: &AppHandle,
    stop: &Arc<AtomicBool>,
    name: &str,
    args: &Value,
    obs: &Observation,
) -> (bool, String) {
    run_with(Some(app.clone()), stop, name, args, obs).await
}

/// The same action path without Fairy's on-screen overlay (end-to-end tests).
#[cfg(test)]
pub(super) async fn run_detached(stop: &Arc<AtomicBool>, name: &str, args: &Value, obs: &Observation) -> (bool, String) {
    run_with(None, stop, name, args, obs).await
}

async fn run_with(
    app: Option<AppHandle>,
    stop: &Arc<AtomicBool>,
    name: &str,
    args: &Value,
    obs: &Observation,
) -> (bool, String) {
    let mode = match args.get("mode").cloned().map(serde_json::from_value::<DeliveryMode>).transpose() {
        Ok(value) => value.unwrap_or_default(),
        Err(_) => return ActionResult::refused(Reason::InvalidArguments, "mode 必须是 background 或 foreground").tool_output(),
    };
    // The desktop is not one window: nothing to post to in the background, no element
    // tree to address (its controls belong to other windows), no window to control.
    let desktop = obs.target.is_desktop();
    if desktop && matches!(name, "ax_press" | "ax_set_value" | "window_control") {
        return ActionResult::refused(
            Reason::InvalidArguments,
            "桌面观察里的控件只能按坐标 click / type_text / send_hotkey；要用无障碍动作或窗口操作，先 observe 具体应用",
        ).tool_output();
    }
    let mode = if desktop { DeliveryMode::Foreground } else { mode };
    #[cfg(target_os = "macos")]
    let click_target = if matches!(mode, DeliveryMode::Background) && name == "click"
        && args["button"].as_str().unwrap_or("left") == "left"
        && args["count"].as_u64().unwrap_or(1) <= 1
    {
        match snapshot_click_target(&obs.elements, args) {
            Ok(target) => target.cloned(),
            Err(error) => return error.tool_output(),
        }
    } else {
        None
    };

    let target = obs.target;
    let geometry = obs.geometry;
    let stop = stop.clone();
    let element = args["ref_id"].as_u64().and_then(|id| obs.elements.iter().find(|e| e.id as u64 == id)).cloned();
    let name = name.to_owned();
    let args = args.clone();
    dispatch(move || {
        let current = match current_geometry(target, geometry) {
            Ok(current) => current,
            Err(error) => return error,
        };
        if let Some(cancelled) = cancellation(&stop) {
            return cancelled;
        }
        if matches!(name.as_str(), "ax_press" | "ax_set_value") {
            let Some(element) = element else {
                return ActionResult::refused(Reason::InvalidArguments, "找不到快照中的控件编号，请重新 observe");
            };
            return semantic_action(target, &name, &args, &element);
        }

        if uses_mode(&name) && matches!(mode, DeliveryMode::Background) {
            if matches!(name.as_str(), "drag" | "hover") {
                return background_unsupported("拖拽和悬停需要明确传 mode=foreground");
            }
            #[cfg(target_os = "macos")]
            if let Some(element) = click_target.as_ref() {
                let (x, y) = match point(&name, &args, current, "x", "y") {
                    Ok(point) => point,
                    Err(message) => return ActionResult::refused(Reason::InvalidArguments, message),
                };
                let input = BackgroundInput { target, geometry: current, stop: &stop, posted: Default::default() };
                return match platform::background_press(&input, element, x, y) {
                    Ok(()) => ActionResult::delivered(Effect::Unverifiable, "已通过无障碍触发目标控件，请按需 observe 核对效果"),
                    Err(error) => error,
                };
            }
            if !experimental_background() {
                return background_unsupported("当前仅开放后台无障碍动作，可对这一步明确使用前台输入");
            }
            let action = match parse_background(&name, &args, current) {
                Ok(action) => action,
                Err(message) => return ActionResult::refused(Reason::InvalidArguments, message),
            };
            let input = BackgroundInput { target, geometry: current, stop: &stop, posted: Default::default() };
            return match platform::background_action(&input, action) {
                Ok(()) if input.posted.get() => background_event_result(),
                Ok(()) => ActionResult::refused(Reason::InvalidArguments, "没有需要投递的输入事件"),
                Err(error) if input.posted.get() => error.after_partial_delivery(),
                Err(error) => error,
            };
        }

        let control = args["action"].as_str().unwrap_or_default();
        if name == "window_control" && !matches!(control, "focus" | "maximize" | "minimize" | "close_tab") {
            return ActionResult::refused(Reason::InvalidArguments, "未知窗口操作");
        }
        let key = args["key"].as_str().unwrap_or_default();
        let sends_escape = name == "send_hotkey" && matches!(key.to_ascii_lowercase().as_str(), "escape" | "esc");
        let (x, y, w, h) = current.rect;
        let scale = if cfg!(target_os = "macos") {
            if current.scale > 0.0 {
                current.scale
            } else {
                app.as_ref().and_then(|app| app.primary_monitor().ok().flatten()).map(|m| m.scale_factor()).unwrap_or(1.0)
            }
        } else {
            1.0
        };
        let center = Some(((x + w / 2.0) * scale, (y + h / 2.0) * scale));
        // On the desktop the point is to change what is in front (open the Start menu, a
        // dialog): handing focus back would undo it.
        let restore = (name != "window_control" || control == "close_tab") && !target.is_desktop();
        let mut lease = match ForegroundLease::enter(app.as_ref(), center, sends_escape) {
            Ok(lease) => lease,
            Err(error) => return error,
        };
        if let Some(cancelled) = cancellation(&stop) {
            return cancelled;
        }

        let raises = name != "window_control" || matches!(control, "focus" | "close_tab")
            || (cfg!(target_os = "macos") && control == "maximize");
        if raises {
            if let Err(error) = lease.raise(target, restore) {
                return error;
            }
        }
        if let Some(cancelled) = cancellation(&stop) {
            return cancelled;
        }
        if name == "window_control" && control == "focus" {
            return ActionResult::delivered(Effect::Confirmed, "已确认目标窗口位于前台");
        }
        // Activation can unminimize, reposition or resize a window. Use the exact
        // post-activation location and reject if it changes the coordinate scale.
        let current = match current_geometry(target, geometry) {
            Ok(current) => current,
            Err(error) => return error,
        };
        let input = ForegroundInput { target, stop: &stop };
        let result = if raises {
            input.check().and_then(|()| foreground_action(input, current, &name, &args))
        } else if let Some(cancelled) = cancellation(&stop) {
            return cancelled;
        } else {
            foreground_action(input, current, &name, &args)
        };
        // Give the event queue a short opportunity to deliver the final key/button up
        // before focus is restored. This is not evidence that the action took effect.
        if raises {
            std::thread::sleep(Duration::from_millis(45));
        }
        action_result(result)
    }).await
}

#[cfg(target_os = "macos")]
fn background_event_result() -> ActionResult {
    // CGEventPostToPid has no acknowledgment from the target process.
    ActionResult {
        delivery: Delivery::Unknown,
        effect: Some(Effect::Unverifiable),
        reason: Some(Reason::DeliveryUnconfirmed),
        message: "已请求 macOS 投递，目标窗口是否收到或执行仍未知。请先 observe 核对，避免重复操作。".into(),
    }
}

#[cfg(windows)]
fn background_event_result() -> ActionResult {
    ActionResult::delivered(Effect::Unverifiable, "窗口消息已入队，请先 observe 核对实际效果")
}

#[cfg(target_os = "macos")]
fn snapshot_click_target<'a>(elements: &'a [UiElement], args: &Value) -> Result<Option<&'a UiElement>, ActionResult> {
    let (Some(x), Some(y)) = (args["x"].as_f64(), args["y"].as_f64()) else { return Ok(None) };
    let mut candidates = elements.iter().filter(|element| {
        element.actions.iter().any(|action| action == "AXPress")
            && element.frame.is_some_and(|(left, top, width, height)| {
                x >= f64::from(left) && x < f64::from(left + width)
                    && y >= f64::from(top) && y < f64::from(top + height)
            })
    });
    let first = candidates.next();
    if candidates.next().is_some() {
        return Err(background_unsupported("坐标对应多个可点击控件，请使用无障碍控件编号明确目标"));
    }
    Ok(first)
}

/// A delayed read-back helps providers that apply writes asynchronously. A
/// transformed, masked or unreadable value is insufficient to infer success.
pub(super) fn verify_value<T: Eq>(previous: Option<T>, expected: T, mut read: impl FnMut() -> Option<T>) -> Effect {
    if read().as_ref() == Some(&expected) {
        return Effect::Confirmed;
    }
    std::thread::sleep(Duration::from_millis(100));
    match read() {
        Some(value) if value == expected => Effect::Confirmed,
        Some(value) if previous.as_ref() == Some(&value) => Effect::SuspectedNoop,
        _ => Effect::Unverifiable,
    }
}

#[cfg(windows)]
pub(super) fn verify_change<T: Eq>(previous: Option<T>, mut read: impl FnMut() -> Option<T>) -> Effect {
    let Some(previous) = previous else { return Effect::Unverifiable };
    if read().is_some_and(|current| current != previous) {
        return Effect::Confirmed;
    }
    std::thread::sleep(Duration::from_millis(100));
    match read() {
        Some(current) if current != previous => Effect::Confirmed,
        Some(_) => Effect::SuspectedNoop,
        None => Effect::Unverifiable,
    }
}

fn semantic_action(target: WindowTarget, name: &str, args: &Value, element: &UiElement) -> ActionResult {
    let id = element.id;
    let effect = match name {
        "ax_press" => {
            #[cfg(windows)]
            {
                let action = args["action"].as_str().unwrap_or("invoke");
                if !element.actions.iter().any(|name| name == action) {
                    return ActionResult::refused(Reason::BackgroundUnsupported, "请选择控件在 observe 中列出的动作");
                }
                platform::ax_press(target, element, action)
            }
            #[cfg(target_os = "macos")]
            platform::ax_press(target, element).map(|()| Effect::Unverifiable)
        }
        _ => match args["value"].as_str() {
            Some(value) => platform::ax_set_value(target, element, value),
            None => return ActionResult::refused(Reason::InvalidArguments, "value 必须是文本"),
        },
    };
    match effect {
        Ok(Effect::Confirmed) => ActionResult::delivered(Effect::Confirmed, format!("已读回并核实控件 #{id} 的状态")),
        Ok(Effect::Unverifiable) => ActionResult::delivered(Effect::Unverifiable, format!("已向控件 #{id} 发出无障碍请求，请按需 observe 核对效果")),
        Ok(Effect::SuspectedNoop) => ActionResult::delivered(Effect::SuspectedNoop, format!("控件 #{id} 的值暂未变化，请先 observe 核对，再决定是否重试")),
        Err(error) => error,
    }
}

pub(super) fn experimental_background() -> bool {
    std::env::var_os("RIKKA_EXPERIMENTAL_BACKGROUND_INPUT").is_some_and(|value| value == "1")
}

pub(super) fn background_unsupported(message: impl Into<String>) -> ActionResult {
    ActionResult::refused(Reason::BackgroundUnsupported, message)
}

pub(super) struct BackgroundInput<'a> {
    pub target: WindowTarget,
    geometry: WindowGeometry,
    stop: &'a AtomicBool,
    posted: std::cell::Cell<bool>,
}

impl BackgroundInput<'_> {
    pub fn check(&self) -> Result<(), ActionResult> {
        if let Some(cancelled) = cancellation(self.stop) {
            return Err(cancelled);
        }
        let current = current_geometry(self.target, self.geometry)?;
        if current != self.geometry {
            return Err(ActionResult::refused(Reason::GeometryChanged, "投递期间窗口发生移动，请重新 observe"));
        }
        Ok(())
    }

    pub fn mark_posted(&self) {
        self.posted.set(true);
    }
}

pub(super) enum BackgroundAction<'a> {
    Click { x: f64, y: f64, button: &'a str, count: u32 },
    Scroll { x: f64, y: f64, dx: i32, dy: i32 },
    Type { text: &'a str, replace: bool, press_enter: bool },
    Hotkey { key: &'a str, modifiers: Vec<String>, repeat: u64 },
}

fn modifiers(args: &Value) -> Vec<String> {
    args["modifiers"].as_array().into_iter().flatten()
        .filter_map(|value| value.as_str().map(str::to_owned)).collect()
}

fn scroll_delta(args: &Value, axis: &str, default: i64) -> i32 {
    args[axis].as_i64().unwrap_or(default).clamp(-10_000, 10_000) as i32
}

fn parse_background<'a>(name: &str, args: &'a Value, geometry: WindowGeometry) -> Result<BackgroundAction<'a>, String> {
    Ok(match name {
        "click" => {
            let (x, y) = point(name, args, geometry, "x", "y")?;
            let button = args["button"].as_str().unwrap_or("left");
            let count = args["count"].as_u64().unwrap_or(1).clamp(1, 3) as u32;
            BackgroundAction::Click { x, y, button, count }
        }
        "scroll" => {
            let (x, y) = point(name, args, geometry, "x", "y")?;
            BackgroundAction::Scroll { x, y, dx: scroll_delta(args, "delta_x", 0), dy: scroll_delta(args, "delta_y", 400) }
        }
        "type_text" => BackgroundAction::Type {
            text: args["text"].as_str().ok_or("text 必须是文本")?,
            replace: args["replace"].as_bool().unwrap_or(false),
            press_enter: args["press_enter"].as_bool().unwrap_or(false),
        },
        "send_hotkey" => BackgroundAction::Hotkey {
            key: args["key"].as_str().ok_or("key 必须是文本")?,
            modifiers: modifiers(args),
            repeat: args["repeat"].as_u64().unwrap_or(1).clamp(1, 30),
        },
        _ => return Err("未知后台工具".into()),
    })
}

fn point(name: &str, args: &Value, geometry: WindowGeometry, x: &str, y: &str) -> Result<(f64, f64), String> {
    // Keep the rounded right/bottom edge inside the observed window.
    let coordinate = |axis: &str| match args.get(axis) {
        None if name == "scroll" => Ok(500.0),
        Some(value) => value.as_f64().filter(|v| (0.0..=1000.0).contains(v))
            .ok_or_else(|| format!("{axis} 必须是 0..1000 的窗口相对坐标")),
        None => Err(format!("缺少坐标 {axis}")),
    };
    let (sx, sy) = norm_to_screen(geometry.rect, coordinate(x)?, coordinate(y)?);
    let (wx, wy, ww, wh) = geometry.rect;
    Ok((sx.min(wx + (ww - 1.0).max(0.0)), sy.min(wy + (wh - 1.0).max(0.0))))
}

fn foreground_action(input: ForegroundInput<'_>, geometry: WindowGeometry, name: &str, args: &Value) -> Result<String, String> {
    let position = |x, y| point(name, args, geometry, x, y);
    match name {
        "click" => {
            let (x, y) = position("x", "y")?;
            let button = args["button"].as_str().unwrap_or("left");
            let count = args["count"].as_u64().unwrap_or(1).clamp(1, 3) as u32;
            platform::click(input, x, y, button, count)?;
        }
        "drag" => {
            let (fx, fy) = position("from_x", "from_y")?;
            let (tx, ty) = position("to_x", "to_y")?;
            platform::drag(input, fx, fy, tx, ty)?;
        }
        "hover" => {
            let (x, y) = position("x", "y")?;
            platform::hover(input, x, y)?;
        }
        "scroll" => {
            let (x, y) = position("x", "y")?;
            platform::scroll(input, x, y, scroll_delta(args, "delta_x", 0), scroll_delta(args, "delta_y", 400))?;
        }
        "type_text" => {
            let text = args["text"].as_str().ok_or("text 必须是文本")?;
            if args["replace"].as_bool() == Some(true) && !platform::select_all_focused(input.target) {
                platform::send_hotkey(input, "a", &["mod".into()])?;
                std::thread::sleep(Duration::from_millis(60));
            }
            platform::type_text(input, text, args["press_enter"].as_bool().unwrap_or(false))?;
        }
        "send_hotkey" => {
            let key = args["key"].as_str().ok_or("key 必须是文本")?;
            let modifiers = modifiers(args);
            let repeat = args["repeat"].as_u64().unwrap_or(1).clamp(1, 30);
            for i in 0..repeat {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(45));
                }
                platform::send_hotkey(input, key, &modifiers)?;
            }
        }
        "window_control" => return platform::window_control(input.target, args["action"].as_str().unwrap_or_default(), input),
        _ => return Err("未知前台工具".into()),
    }
    Ok("已投递前台输入，请按需 observe 核对效果".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_public_macos_event_request_does_not_report_delivery() {
        let (ok, output) = background_event_result().tool_output();
        let report: Value = serde_json::from_str(&output).unwrap();
        assert!(!ok);
        assert_eq!(report["delivery"], "unknown");
        assert_eq!(report["effect"], "unverifiable");
        assert_eq!(report["reason"], "delivery_unconfirmed");
    }

    #[test]
    fn partial_event_delivery_requires_observation_before_retry() {
        let refused = background_unsupported("窗口路由已变化");
        let (ok, output) = refused.after_partial_delivery().tool_output();
        let report: Value = serde_json::from_str(&output).unwrap();
        assert!(!ok);
        assert_eq!(report["delivery"], "unknown");
        assert_eq!(report["reason"], "partial_delivery");
        assert_eq!(report["effect"], "unverifiable");
        assert!(report["message"].as_str().unwrap().contains("observe"));
    }

    #[test]
    fn background_pointer_actions_use_the_remapped_rect() {
        let geometry = WindowGeometry { rect: (-1200.0, 600.0, 800.0, 600.0), scale: 1.0 };
        let arguments = json!({"x": 750, "y": 100, "button": "right"});
        assert!(matches!(
            parse_background("click", &arguments, geometry),
            Ok(BackgroundAction::Click { x: -600.0, y: 660.0, button: "right", count: 1 })
        ));
        assert!(parse_background("click", &json!({"x": -1, "y": 500}), geometry).is_err());
    }

    #[test]
    fn older_or_missing_snapshot_cannot_address_current_window() {
        let obs = Observation {
            target: WindowTarget { pid: 42, id: 10 },
            snapshot_id: 3,
            app_name: String::new(),
            window_title: String::new(),
            geometry: WindowGeometry { rect: (0.0, 0.0, 100.0, 100.0), scale: 1.0 },
            elements: vec![],
            image_data_url: None,
        };
        assert!(snapshot(Some(&obs), &json!({"snapshot_id": 3})).is_ok());
        assert!(snapshot(Some(&obs), &json!({"snapshot_id": 2})).is_err());
        assert!(snapshot(Some(&obs), &json!({})).is_err());
        assert!(snapshot(None, &json!({"snapshot_id": 3})).is_err());
    }

    #[test]
    fn pure_window_movement_remaps_coordinates_but_reflow_invalidates_them() {
        let observed = WindowGeometry { rect: (0.0, 0.0, 1200.0, 800.0), scale: 1.0 };
        let moved = WindowGeometry { rect: (-1500.0, 200.0, 1200.0, 800.0), ..observed };
        assert!(observed.compatible_with(moved));
        assert_eq!(norm_to_screen(moved.rect, 500.0, 500.0), (-900.0, 600.0));
        assert!(!observed.compatible_with(WindowGeometry { scale: 2.0, ..moved }));
        assert!(!observed.compatible_with(WindowGeometry { rect: (0.0, 0.0, 900.0, 800.0), ..moved }));
    }

    #[test]
    fn effect_requires_readback_and_allows_a_delayed_change() {
        let mut delayed = ["old", "new"].into_iter();
        assert!(matches!(verify_value(Some("old"), "new", || delayed.next()), Effect::Confirmed));
        assert!(matches!(verify_value(Some("old"), "new", || Some("old")), Effect::SuspectedNoop));
        assert!(matches!(verify_value(Some("old"), "new", || Some("different")), Effect::Unverifiable));
    }
}
