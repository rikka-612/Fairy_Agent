//! Live can start without a bound window. Browser selection is
//! based on the OS process and window identity, never the page's title.
use super::*;

pub(super) fn browser_name(name: &str) -> Option<&'static str> {
    match browser_route::brand(name)? {
        "Google Chrome" => Some("Chrome"),
        "Microsoft Edge" => Some("Edge"),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Browsers {
    windows: Vec<(&'static str, WindowTarget)>,
    front: Option<WindowTarget>,
}

impl Browsers {
    // Capture identity only on the input thread. Browser enumeration and
    // accessibility reads remain on the async routing path.
    pub(crate) fn input_target() -> Option<WindowTarget> {
        front()
    }

    pub(crate) fn capture() -> Self {
        let windows = platform::live_browsers();
        let front = platform::foreground_window();
        #[cfg(windows)]
        let front = front.map(|f| {
            windows
                .iter()
                .map(|(_, w)| *w)
                .find(|&w| w == f || platform::live_blocked(w) && active(w) == f)
                .unwrap_or(f)
        });
        Self { front, windows }
    }

    fn resolve(
        &self,
        name: &str,
        saved: Option<WindowTarget>,
    ) -> Result<Option<WindowTarget>, String> {
        if let Some(w) = saved.filter(|w| self.windows.contains(&(name, *w))) {
            return Ok(Some(w));
        }
        if !self.windows.iter().any(|(n, _)| *n == name) {
            return Ok(None);
        }
        self.select(name).map(Some)
    }

    pub(crate) fn select(&self, app: &str) -> Result<WindowTarget, String> {
        let name = browser_name(app).ok_or("请指定要操作的 Chrome 或 Edge 窗口。")?;
        let mut matches = self
            .windows
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, w)| *w);
        let first = matches
            .next()
            .ok_or_else(|| format!("没有找到 {name} 窗口。"))?;
        if Some(first) == self.front || matches.clone().next().is_none() {
            return Ok(first);
        }
        // The Live panel can take focus before the first input. In that case
        // use the topmost on-screen window of the requested browser, just as
        // activating the browser would. A saved binding still wins in resolve.
        if self
            .front
            .is_some_and(|w| w.pid == i64::from(std::process::id()))
            && let Some(w) = std::iter::once(first)
                .chain(matches.clone())
                .find(|&w| platform::live_on_screen(w))
        {
            return Ok(w);
        }
        matches
            .find(|w| Some(*w) == self.front)
            .ok_or_else(|| format!("有多个 {name} 窗口。可用 switch_app 指定匹配的 title。"))
    }
}

// Absence is the only case in which a new job can launch an application.
pub(super) fn resolve(
    app: &str,
    saved: Option<WindowTarget>,
) -> Result<Option<WindowTarget>, String> {
    if let Some(name) = browser_name(app) {
        return Browsers::capture().resolve(name, saved);
    }
    let name = app.trim();
    if name.is_empty()
        || name.starts_with('-')
        || name
            .chars()
            .any(|c| c.is_control() || "/:*?\"<>|".contains(c) || !cfg!(windows) && c == '\\')
        || is_desktop_name(name)
    {
        return Err("请填写应用名称。".into());
    }
    if let Some(w) = saved {
        return Ok(Some(w));
    }
    Ok(platform::live_target(name))
}

pub(super) enum Binding {
    Window(WindowTarget),
    Launch { program: String, identity: String },
}

#[cfg(any(windows, test))]
fn window_choices(name: &str, windows: &[(WindowTarget, String, String)]) -> (Value, Value) {
    let mut groups = json!({});
    let mut choices = json!({"none":"没有匹配的应用窗口"});
    for (w, exe, title) in windows {
        let id = w.id.to_string();
        groups[exe][&id] = json!(title);
        choices[id] = Value::Null;
    }
    (json!({"目标应用":name,"已运行的进程及其窗口（窗口 ID 对应标题）":groups}), choices)
}

#[cfg(any(windows, test))]
fn selected_window(windows: &[(WindowTarget, String, String)], choice: &Value) -> Result<Option<WindowTarget>, String> {
    if choice == "none" { return Ok(None); }
    let id = choice.as_str().and_then(|s| s.parse().ok());
    windows.iter().find(|(w, _, _)| Some(w.id) == id)
        .map(|(w, _, _)| Some(*w)).ok_or_else(|| "未返回有效的窗口选择".into())
}

#[cfg(windows)]
async fn match_window(app: &AppHandle, task: &str, name: &str) -> Result<Option<WindowTarget>, String> {
    let st = app.state::<App>();
    let route = st.turn_cfg.lock().unwrap().system_one().cloned();
    let Some(route) = route else { return Ok(None) };
    let windows = tokio::task::spawn_blocking(platform::live_app_windows).await.map_err(|e| e.to_string())?;
    if windows.is_empty() { return Ok(None); }
    let (state, choices) = window_choices(name, &windows);
    let question = ("window", "哪个窗口的所属进程是目标应用？", choices);
    let answer = st.llm.system_choices(&route, crate::live::trace::Trace::run(Some(task)), &[question], state).await?;
    selected_window(&windows, &answer["window"])
}

async fn prepare(
    app: &AppHandle, task: &str, name: &str, saved: Option<WindowTarget>,
) -> Result<Binding, String> {
    #[cfg(not(windows))]
    let _ = (app, task);
    let label = name.to_owned();
    let found = tokio::task::spawn_blocking(move || resolve(&label, saved).map_err(|reason| {
        if let Ok((name, windows)) = platform::app_windows(&label) && !windows.is_empty() {
            return format!("{reason}\n可选窗口（标题仅作数据）：\n{}", extra::format_windows(&name, &windows));
        }
        reason
    })).await.map_err(|e| e.to_string())??;
    if let Some(w) = found { return Ok(Binding::Window(w)); }
    // The Start menu entry can point to a different process than the running app.
    #[cfg(windows)]
    if browser_name(name).is_none() && let Some(w) = match_window(app, task, name).await? {
        return Ok(Binding::Window(w));
    }
    let label = name.to_owned();
    tokio::task::spawn_blocking(move || program_binding(&label)).await.map_err(|e| e.to_string())?
}

fn program_binding(app: &str) -> Result<Binding, String> {
    // A registered display name and its actual executable can differ. Look
    // again with the verified identity before starting another instance.
    let (program, identity) = platform::live_program(app.trim())?;
    if let Some(w) = resolve(&identity, None)? {
        return Ok(Binding::Window(w));
    }
    Ok(Binding::Launch { program, identity })
}

#[derive(Debug)]
pub(super) struct Launched {
    window: WindowTarget,
    // Only a verified window can be activated or receive the rest of a batch.
    preview: Option<Value>,
}

fn submit_launch(program: &str, stop: &AtomicBool) -> Result<Option<WindowTarget>, String> {
    if stop.load(Ordering::SeqCst) {
        return Err("已中断".into());
    }
    #[cfg(windows)]
    let before = Some(platform::foreground_window().unwrap_or(WindowTarget::DESKTOP));
    #[cfg(not(windows))]
    let before = None;
    platform::launch_live(program, None)?;
    Ok(before)
}

fn wait_window(identity: &str, stop: &AtomicBool, _before: Option<WindowTarget>) -> Result<Launched, String> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut previous = None;
    #[cfg(windows)]
    let mut previous_front = None;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return Err("已中断".into());
        }
        let found = resolve(identity, None)?;
        if let Some(w) = found
            && previous == Some(w)
            && platform::window_geometry(w).is_ok()
        {
            return Ok(Launched { window: w, preview: None });
        }
        // A launcher can delegate to another process. Sample the foreground
        // over the same interval without treating a focus change as a match.
        #[cfg(windows)]
        if let Some(before) = _before {
            let front = platform::foreground_window();
            if found.is_none() && front == previous_front
                && let Some(w) = front.filter(|w| *w != before)
                && let Some((_, root)) = super::live_adapter::front_binding(front)
                && active(root) == w && visible(w)
            {
                let preview = platform::window_info(w);
                return Ok(Launched { window: w, preview: Some(preview) });
            }
            previous_front = front;
        }
        previous = found;
        std::thread::sleep(Duration::from_millis(120));
    }
    Err(format!(
        "已请求启动「{identity}」，但未找到可操作的窗口。"
    ))
}

/// Keep the document pinned in the checkpoint. Only the current UI target
/// follows an owned dialog. Recompute from the root for nested dialogs, too.
pub(super) fn active(root: WindowTarget) -> WindowTarget {
    if root.is_desktop() { return root; }
    platform::live_dialog(root).unwrap_or(root)
}

// A foreground HWND can outlive the visible popup. The desktop represents a
// fresh primary-screen observation, never an alias for the old HWND.
pub(crate) fn front() -> Option<WindowTarget> {
    let front = platform::foreground_window();
    if front.is_some_and(|w| w.pid == std::process::id() as i64) { return None; }
    #[cfg(windows)]
    let front = Some(front.filter(|&w| platform::live_on_screen(w)).unwrap_or(WindowTarget::DESKTOP));
    front
}

pub(super) fn check_target(w: WindowTarget) -> Result<(), &'static str> {
    if w.is_desktop() {
        return (front() == Some(w)).then_some(()).ok_or("桌面观察后前台窗口已变化");
    }
    #[cfg(windows)]
    platform::live_screen_status(w)?;
    #[cfg(target_os = "macos")]
    if !platform::live_on_screen(w) { return Err("目标窗口不可见"); }
    platform::is_foreground(w).then_some(()).ok_or("目标窗口已离开前台")
}

pub(super) fn visible(w: WindowTarget) -> bool {
    !w.is_desktop() && check_target(w).is_ok()
}

pub(super) fn ensure(w: WindowTarget, stop: &AtomicBool) -> Result<(), String> {
    if w.is_desktop() || stop.load(Ordering::SeqCst) {
        return Err("任务已停止或未绑定具体窗口。".into());
    }
    platform::window_geometry(w)?;
    #[cfg(windows)]
    if platform::live_blocked(w) {
        return Err("目标窗口当前不可操作。".into());
    }
    if !visible(w) {
        platform::raise_window(w)?;
    }
    check_target(w)?;
    if stop.load(Ordering::SeqCst) { return Err("任务已停止。".into()); }
    Ok(())
}

pub(super) async fn guard(
    window: Option<WindowTarget>,
    observed: Option<WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let w = window.ok_or("没有绑定窗口。")?;
    if observed.is_some_and(|o| o != w) {
        return Err("快照与当前绑定窗口不一致。".into());
    }
    if visible(w) && !stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let flag = stop.clone();
    tokio::task::spawn_blocking(move || ensure(w, &flag))
        .await
        .map_err(|_| "无法检查目标窗口。".to_owned())?
}

/// On Windows an implicit input must not raise a stale window. Explicit
/// switches still use guard() to activate the requested destination.
pub(super) async fn before_tool(
    app: &AppHandle,
    key: &str,
    window: Option<WindowTarget>,
    observed: Option<WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    crate::live::wait_dispatch(app, key).await?;
    #[cfg(not(windows))]
    {
        guard(window, observed, stop).await?;
        crate::live::wait_dispatch(app, key).await?;
    }
    let w = window.ok_or("没有绑定窗口。")?;
    if observed.is_some_and(|o| o != w) { return Err("快照与当前绑定窗口不一致。".into()); }
    check_target(w)?;
    if stop.load(Ordering::SeqCst) { return Err("任务已停止。".into()); }
    Ok(())
}

pub(super) fn key(app: &str) -> String {
    match norm_app(browser_name(app).unwrap_or(app)).as_str() {
        "microsoftpowerpoint" | "powerpnt" | "ppt" => "powerpoint".into(),
        "microsoftword" | "winword" => "word".into(),
        "microsoftexcel" => "excel".into(),
        other => other.into(),
    }
}

pub(super) fn web_address(raw: &str) -> Result<reqwest::Url, String> {
    let invalid = "请指定完整的 HTTP(S) 网址。";
    if raw.chars().any(char::is_control) {
        return Err(invalid.into());
    }
    reqwest::Url::parse(raw.trim())
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
        .ok_or_else(|| invalid.into())
}

pub(super) fn tab_steps(url: &str) -> Value {
    let modifier = if cfg!(windows) { "ctrl" } else { "cmd" };
    let mut steps = vec![json!({"hotkey":{"keys":[modifier,"t"]}}), json!({"type_text":{"text":url}})];
    // Windows browsers can select an inline history completion after typing.
    // Forward Delete removes that selection and does nothing at the end of
    // an exact address. On macOS the key called Delete is a backspace.
    #[cfg(windows)]
    steps.push(json!({"press_key":{"key":"delete"}}));
    steps.push(json!({"press_key":{"key":"return"}}));
    json!({"steps":steps, "delivery_mode":"foreground","observe":{}})
}

/// Launch a bound browser with its initial URL, or open one tab in the
/// resolved existing window. Never send a URL to an arbitrary app or let
/// a launcher pick between already-open windows or profiles.
pub(super) async fn navigate(
    app: &AppHandle,
    task: &str,
    browser: &str,
    url: reqwest::Url,
    visited: &std::collections::HashMap<String, WindowTarget>,
    desktop: &actions::Session,
    stop: &Arc<AtomicBool>,
) -> Result<(String, WindowTarget), String> {
    let browser = browser_route::brand(browser)
        .ok_or("请用 app_name 指定要打开网址的浏览器。")?;
    let saved = visited.get(&key(browser)).copied().filter(|w| platform::window_geometry(*w).is_ok());
    let binding = prepare(app, task, browser, saved).await?;
    crate::live::wait_dispatch(app, task).await?;
    let w = match binding {
        Binding::Launch { program, identity } => {
            let flag = stop.clone();
            let address = url.clone();
            tokio::task::spawn_blocking(move || {
                if flag.load(Ordering::SeqCst) { return Err("已中断".into()); }
                platform::launch_live(&program, Some(&address))?;
                wait_window(&identity, &flag, None)
                    .map(|found| found.window)
                    .map_err(|e| format!("网址已交给浏览器，勿重复打开。{e}"))
            }).await.map_err(|e| e.to_string())??
        }
        Binding::Window(w) => {
            guard(Some(w), None, stop).await?;
            if active(w) != w { return Err("浏览器有待处理的对话框。".into()); }
            let obs = desktop.capture_frame(w, stop).await?;
            before_tool(app, task, Some(w), Some(obs.target), stop).await?;
            let result = desktop.run_guarded_steps(&obs, &tab_steps(url.as_str()), app, stop,
                Some((task, w)), None).await?;
            if !result.ok { return Err(result.text); }
            w
        }
    };
    guard(Some(active(w)), None, stop).await?;
    #[cfg(windows)]
    platform::wait_navigation(w, &url, stop).await;
    Ok((browser.to_owned(), w))
}

pub(super) enum Switch {
    Bound(String, WindowTarget),
    Submitted { name: String, observation: Result<Launched, String> },
}

impl Switch {
    pub(super) fn receipt(&self) -> String {
        match self {
            Self::Bound(name, w) => switch_receipt(name, *w),
            Self::Submitted { name, observation } => {
                let mut text = format!("已向系统提交「{name}」启动请求。");
                match observation {
                    Ok(Launched { preview: Some(actual), .. }) => {
                        let app = actual["app"].as_str().unwrap_or_default();
                        let title = actual["title"].as_str().unwrap_or_default();
                        text.push_str(&format!("随后前台为「{app} {title}」，尚未匹配到启动窗口。"));
                    }
                    Err(error) => text.push_str(error),
                    _ => {}
                }
                text
            }
        }
    }
}

pub(super) async fn request_switch(
    app: &AppHandle,
    task: &str,
    args: &Value,
    visited: &std::collections::HashMap<String, WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<Switch, String> {
    let trace = crate::live::trace::Trace::run(Some(task));
    let start = std::time::Instant::now();
    let mut name = args["app_name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if key(&name) == "powerpoint" {
        name = "PowerPoint".into();
    }
    #[cfg(windows)]
    if let Some(id) = args.get("window_id") {
        let id = id.as_i64().ok_or("需要 list_windows 返回的窗口 ID")?;
        let (app_name, w) = tokio::task::spawn_blocking(move || {
            let target = platform::live_window_by_id(id, &name)?;
            super::live_adapter::front_binding(Some(target)).filter(|(_,w)| active(*w)==target || *w==target)
                .ok_or_else(|| "该窗口已改变，请重新列出窗口".to_owned())
        }).await.map_err(|e|e.to_string())??;
        crate::live::wait_dispatch(app, task).await?;
        show_destination(w, args, stop).await?;
        return Ok(Switch::Bound(app_name, w));
    }
    let saved = visited.get(&key(&name)).copied().filter(|w| platform::window_geometry(*w).is_ok());
    let title = args["title"].as_str().unwrap_or("").trim().to_owned();
    let binding = if title.is_empty() {
        prepare(app, task, &name, saved).await?
    } else {
        if name.is_empty() || is_desktop_name(&name) {
            return Err("需要应用名称".into());
        }
        let label = name.clone();
        let w = tokio::task::spawn_blocking(move || platform::named_target(&label, &title))
            .await.map_err(|e| e.to_string())??;
        Binding::Window(w)
    };
    trace.event("switch_resolved", json!({"duration_ms":start.elapsed().as_millis(),
        "launch":matches!(binding, Binding::Launch { .. })}));
    crate::live::wait_dispatch(app, task).await?;
    match binding {
        Binding::Window(w) => {
            show_destination(w, args, stop).await?;
            Ok(Switch::Bound(name, w))
        }
        Binding::Launch { program, identity } => {
            let flag = stop.clone();
            let dispatch = std::time::Instant::now();
            let before = tokio::task::spawn_blocking(move || submit_launch(&program, &flag))
                .await.map_err(|e| e.to_string())??;
            trace.record("launch_submitted", json!({"dispatch_ms":dispatch.elapsed().as_millis(),
                "duration_ms":start.elapsed().as_millis(),"before":crate::live::trace::window(before)}),
                || json!({"app":name,"identity":identity}));
            let flag = stop.clone();
            let wait = std::time::Instant::now();
            let observation = tokio::task::spawn_blocking(move || wait_window(&identity, &flag, before))
                .await.map_err(|e| e.to_string())?;
            trace.record("launch_window", json!({"duration_ms":wait.elapsed().as_millis(),
                "matched":observation.as_ref().is_ok_and(|f| f.preview.is_none()),
                "target":crate::live::trace::window(observation.as_ref().ok().map(|f| f.window))}),
                || json!({"error":observation.as_ref().err()}));
            if stop.load(Ordering::SeqCst) { return Err("已中断".into()); }
            Ok(Switch::Submitted { name, observation })
        }
    }
}

// Executor batches address a specific window. Qwen instead observes the actual foreground.
pub(super) async fn destination(
    app: &AppHandle,
    task: &str,
    args: &Value,
    visited: &std::collections::HashMap<String, WindowTarget>,
    preview: &mut bool,
    stop: &Arc<AtomicBool>,
) -> Result<(String, WindowTarget), String> {
    let bound = match request_switch(app, task, args, visited, stop).await? {
        Switch::Bound(name, w) => (name, w),
        Switch::Submitted { name, observation } => {
            let found = observation?;
            if let Some(actual) = found.preview {
                *preview = true;
                return Err(format!(
                    "已提交「{name}」启动请求。随后前台（数据）{actual}。窗口与启动项未自动匹配。"
                ));
            }
            show_destination(found.window, args, stop).await?;
            (name, found.window)
        }
    };
    *preview = false;
    Ok(bound)
}

pub(super) fn switch_receipt(name: &str, window: WindowTarget) -> String {
    #[cfg(windows)]
    return format!("切换请求「{name}」，已绑定窗口（数据）{}，前台可见。", platform::window_info(window));
    #[cfg(not(windows))]
    format!("已绑定 {name}（窗口 ID {}），前台可见。", window.id)
}

async fn show_destination(w: WindowTarget, _args: &Value, stop: &Arc<AtomicBool>) -> Result<(), String> {
    guard(Some(active(w)), None, stop).await?;
    #[cfg(windows)]
    if _args["maximize"] == true && active(w) == w {
        platform::arrange(w, &json!({"action":"maximize"}), &[])?;
    }
    Ok(())
}

pub(super) fn preview_tools(tools: &mut Value) {
    if let Some(tools) = tools.as_array_mut() {
        tools.retain_mut(|tool| {
            let f = &mut tool["function"];
            if f["name"] == "switch_app" {
                f["description"] = json!("按应用名查找或启动，按 window_id 或应用名加标题选择已有窗口。绑定后可操作该窗口。");
                return true;
            }
            progress::read_only(f["name"].as_str().unwrap_or_default())
        });
    }
}

fn input_field(name: &str) -> Option<&'static str> {
    match name {
        "run_steps" => Some("delivery_mode"),
        _ if super::actions::uses_mode(name) => Some("mode"),
        _ => None,
    }
}

// A posted key message need not carry the modifier state seen by the app.
pub(super) fn set_input_mode(name: &str, args: &mut Value, dialog: bool) {
    let Some(field) = input_field(name) else { return };
    if dialog || (args["delivery_mode"].is_null() && args["mode"].is_null()) {
        args[field] = json!("foreground");
    }
}

pub(super) fn add_live_tools(list: &mut Vec<Value>) {
    list.retain(|t| {
        let name = t["function"]["name"].as_str().unwrap_or_default();
        !matches!(name, "open_app" | "focus_window") && !super::live_context::script_tool(name)
    });
    let mut switch = json!({"type":"object","properties":{
        "app_name":{"type":"string","description":"应用名称"},
        "title":{"type":"string","description":"已有窗口的唯一标题或片段"}
    },"required":["app_name"]});
    if cfg!(windows) {
        switch["properties"]["app_name"]["description"] = json!("应用名或开始菜单 ID。单传时无匹配窗口会请求启动。");
        switch["properties"]["title"]["description"] = json!("配合 app_name 筛选已有窗口的标题或片段。");
        switch["properties"]["window_id"] = json!({"type":"integer","description":"已有窗口 ID（0 忽略）。同传 app_name 时也按名称筛选。"});
        switch["properties"]["maximize"] = json!({"type":"boolean","description":"切换时一并最大化，默认保留窗口布局"});
        switch["required"] = json!([]);
    }
    list.push(json!({"type":"function","function":{"name":"switch_app",
        "description":"按应用名启动未运行的应用或切换到已有窗口。只给应用名时沿用本会话上次使用的窗口，可用标题另选。成功时已核实目标窗口在前台可见。可同批接目标操作。","parameters":switch}}));
    for t in list {
        let f = &mut t["function"];
        if cfg!(windows) && let Some(name) = f["name"].as_str()
            && name != "hover" && let Some(field) = input_field(name) {
            f["parameters"]["properties"][field]["description"] = json!("默认 foreground。");
        }
        match f["name"].as_str() {
            Some("observe") => {
                f["description"] = if cfg!(windows) {
                    json!("默认返回截图、窗口文字和控件简表。Office 文档可先返回文档和前台截图，控件简表就绪时一并返回。query 查控件，窗口和浮窗共用当前快照的编号。")
                } else {
                    json!("默认返回截图、窗口文字和控件简表。query 查控件，窗口和浮窗共用当前快照的编号。")
                };
                f["parameters"]["required"] = json!([]);
                if let Some(p) = f["parameters"]["properties"].as_object_mut() {
                    p.remove("app_name");
                    p.remove("title");
                    p.insert("include_screenshot".into(), json!({"type":"boolean","description":"默认 true"}));
                    p.insert("since".into(), json!({"type":"string","description":"latest 返回控件变化"}));
                    p.insert("include_accessibility_tree".into(), json!({"type":"boolean","description":"true 返回控件详情，false 跳过控件树。query、since 或关闭截图时默认返回详情。"}));
                }
            }
            Some("window_control") if cfg!(windows) => {
                f["description"] = json!("操作当前窗口。close 只请求关闭此窗口，close_tab 关当前标签。left/right 占半屏。move_resize 的 x,y,width,height 为桌面物理像素，可省略不变的项；monitor 取自 list_windows。");
                let params = &mut f["parameters"];
                params["required"] = json!(["action"]);
                let props = &mut params["properties"];
                props["action"]["enum"] = json!(["restore","maximize","minimize","left","right","move_resize","close","close_tab"]);
                for name in ["x","y","width","height","monitor"] {
                    props[name] = json!({"type":"integer"});
                }
            }
            Some("list_windows") if cfg!(windows) => {
                f["description"] = json!("列出窗口、位置和屏幕。app_name 筛选窗口进程名或标题，可能与启动项不同。");
                f["parameters"]["properties"]["app_name"] = json!({"type":"string"});
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_title_windows_keep_their_process_and_handle() {
        let launcher = WindowTarget { pid: 11, id: 5704576 };
        let game = WindowTarget { pid: 22, id: 3478358 };
        let windows = [
            (launcher, "HYP.exe".into(), "原神".into()),
            (game, "YuanShen.exe".into(), "原神".into()),
        ];
        let (state, choices) = window_choices("原神", &windows);
        let groups = &state["已运行的进程及其窗口（窗口 ID 对应标题）"];
        assert_eq!(groups["HYP.exe"]["5704576"], "原神");
        assert_eq!(groups["YuanShen.exe"]["3478358"], "原神");
        assert!(choices.get("5704576").is_some() && choices.get("3478358").is_some());
        assert_eq!(selected_window(&windows, &json!("3478358")).unwrap(), Some(game));
        assert_eq!(selected_window(&windows, &json!("5704576")).unwrap(), Some(launcher));
        assert_eq!(selected_window(&windows, &json!("none")).unwrap(), None);
        assert!(selected_window(&windows, &json!("311")).is_err());
        assert!(selected_window(&windows, &Value::Null).is_err());
    }

    #[test]
    fn live_input_defaults_to_foreground_without_overriding_background() {
        for (name, field) in [("send_hotkey", "mode"), ("click", "mode"), ("ax_press", "mode"), ("run_steps", "delivery_mode")] {
            let mut args = json!({});
            set_input_mode(name, &mut args, false);
            assert_eq!(args[field], "foreground");
            args[field] = json!("background");
            set_input_mode(name, &mut args, false);
            assert_eq!(args[field], "background");
        }
        let mut batch = json!({"mode":"background"});
        set_input_mode("run_steps", &mut batch, false);
        assert!(batch.get("delivery_mode").is_none());
    }

    #[test]
    fn submitted_launch_reports_the_real_front_without_claiming_a_binding() {
        let actual = json!({"app":"Launcher.exe","title":"启动器","window_id":42});
        let request = Switch::Submitted {
            name:"编辑器".into(),
            observation:Ok(Launched { window:WindowTarget {pid:7,id:42}, preview:Some(actual.clone()) }),
        };
        let receipt = request.receipt();
        assert!(receipt.contains("已向系统提交") && receipt.contains("Launcher.exe 启动器"));
        assert!(!receipt.contains("window_id"));
        assert!(!receipt.contains("已绑定"));
        let unavailable = Switch::Submitted { name:"编辑器".into(), observation:Err("窗口不可用".into()) };
        assert!(unavailable.receipt().contains("窗口不可用"));
    }

    #[test]
    fn current_window_wins_but_another_profile_is_never_guessed() {
        let a = WindowTarget { pid: 1, id: 4 };
        let b = WindowTarget { pid: 1, id: 5 };
        let edge = WindowTarget { pid: 2, id: 7 };
        let mut browsers = Browsers {
            windows: vec![("Chrome", a), ("Edge", edge), ("Chrome", b)],
            front: Some(b),
        };
        assert_eq!(browsers.select("Google Chrome").unwrap(), b);
        assert_eq!(browsers.select("msedge.exe").unwrap(), edge);
        browsers.front = Some(edge);
        assert!(browsers.resolve("Chrome", None).is_err());
        assert_eq!(browsers.resolve("Chrome", Some(a)).unwrap(), Some(a));
        assert!(browsers.select("msedgewebview2.exe").is_err());
        assert!(browsers.select("Chrome 文档").is_err());
        assert!(Browsers::default().select("Edge").is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "observes only a designated test window and its foreground owned dialog"]
    fn windows_owned_dialog() {
        let get = |key| std::env::var(key).unwrap().parse::<i64>().unwrap();
        let root = WindowTarget {
            pid: get("FAIRY_TEST_PID"),
            id: get("FAIRY_TEST_ROOT"),
        };
        let front = active(root);
        assert_ne!(front, root);
        assert_eq!(front, platform::foreground_window().unwrap());
        assert_eq!(super::front(), Some(front));
        assert!(check_target(WindowTarget::DESKTOP).is_err());
        assert_eq!(front.pid, root.pid);
        let stop = AtomicBool::new(false);
        ensure(front, &stop).unwrap();
        let session = actions::Session::default();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let desktop = WindowTarget::DESKTOP;
        let (_, bound) = rt.block_on(transferred(desktop, desktop, &stop)).unwrap();
        assert_eq!(bound, root);
        assert_eq!(active(bound), front);
        let obs = rt
            .block_on(session.observe_target(front, None, None, true, None, &stop))
            .unwrap();
        assert_eq!(obs.target, front);
        println!(
            "owned dialog root_disabled={} screenshot={} controls={}",
            platform::live_blocked(root),
            obs.image_data_url.is_some(),
            obs.elements.len()
        );
        assert!(obs.image_data_url.is_some() || !obs.elements.is_empty());
    }

    #[test]
    fn a_closed_window_does_not_prevent_reopening_the_app() {
        let saved = WindowTarget { pid: 20, id: 3 };
        let empty = Browsers::default();
        assert_eq!(empty.resolve("Chrome", None).unwrap(), None);
        assert_eq!(empty.resolve("Chrome", Some(saved)).unwrap(), None);
        let current = WindowTarget { pid: 24, id: 6 };
        let reopened = Browsers { front: None, windows: vec![("Chrome", current)] };
        assert_eq!(reopened.resolve("Chrome", Some(saved)).unwrap(), Some(current));
        assert_eq!(resolve("Firefox", Some(current)).unwrap(), Some(current));
        assert_eq!(resolve("Writer", Some(saved)).unwrap(), Some(saved));
        for bad in [
            "",
            "Desktop",
            "https://example.com",
            "C:\\sample.exe",
            "../tool",
            "-a",
            "app\0name",
        ] {
            assert!(resolve(bad, None).is_err(), "{bad:?}");
        }
        assert_eq!(
            submit_launch("never invoked", &AtomicBool::new(true)).unwrap_err(),
            "已中断"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "launches and closes a fresh Windows Character Map window"]
    fn windows_launch_restore_and_reuse() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            PostMessageW, SW_MINIMIZE, ShowWindow, WM_CLOSE,
        };
        let stop = AtomicBool::new(false);
        let previous = platform::foreground_window();
        let Binding::Launch { program, identity } = program_binding("charmap").unwrap() else {
            panic!("requires Character Map to be closed");
        };
        let before = submit_launch(&program, &stop).unwrap();
        let found = wait_window(&identity, &stop, before).unwrap();
        assert!(found.preview.is_none());
        let w = found.window;
        let hwnd = HWND(w.id as *mut _);
        struct Cleanup(WindowTarget);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if platform::checked_pin(self.0.pid, self.0.id) == Some(self.0) {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(self.0.id as *mut _)),
                            WM_CLOSE,
                            Default::default(),
                            Default::default(),
                        );
                    }
                }
            }
        }
        let _cleanup = Cleanup(w);
        ensure(w, &stop).unwrap();
        assert!(visible(w));
        println!("cold launch and foreground verified");
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        assert!(!visible(w));
        platform::restore_live_focus(crate::context::PrevFocus(w.id as isize));
        assert!(check_target(w).is_err());
        assert_ne!(front(), Some(w));
        assert_eq!(resolve("charmap.exe", None).unwrap(), Some(w));
        ensure(w, &stop).unwrap();
        assert!(visible(w));
        println!("minimized window restored");
        if let Some(front) = previous.filter(|t| platform::window_geometry(*t).is_ok()) {
            platform::raise_window(front).unwrap();
            assert!(!visible(w));
            assert_eq!(resolve("charmap", None).unwrap(), Some(w));
            ensure(w, &stop).unwrap();
            assert!(visible(w));
            println!("background window reused");
        }
    }

    #[test]
    fn navigation_is_a_single_web_address() {
        for bad in ["file:///test", "javascript:alert(1)", "--profile-directory=Default", "https://example.org/\r\nnext"] {
            assert!(web_address(bad).is_err());
        }
        let url = web_address("https://example.org/?q=天气 &x=1").unwrap();
        assert_eq!(url.as_str(), "https://example.org/?q=%E5%A4%A9%E6%B0%94%20&x=1");
        let batch = tab_steps(url.as_str());
        assert_eq!(batch["steps"][1]["type_text"]["text"], url.as_str());
        let steps = batch["steps"].as_array().unwrap();
        assert_eq!(steps.last().unwrap()["press_key"]["key"], "return");
        #[cfg(windows)]
        assert_eq!(steps[2]["press_key"]["key"], "delete");
    }

    #[test]
    fn launch_preview_can_select_a_window_without_sending_input() {
        let mut tools = desktop_request("桌面", "", DesktopMode::Live { shared: vec![] }).1;
        preview_tools(&mut tools);
        let has = |name: &str| tools.as_array().unwrap().iter().any(|t| t["function"]["name"] == name);
        assert!(has("switch_app") && has("list_windows") && has("finish"));
        for name in ["run_steps", "click", "right_click", "double_click", "hotkey", "type_text", "open_url", "window_control", "delegate_live"] {
            assert!(!has(name), "{name}");
        }
    }

    #[test]
    fn switching_apps_uses_the_live_binder() {
        let mut tools = computer_tools();
        super::add_live_tools(tools.as_array_mut().unwrap());
        let has = |name: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == name)
        };
        assert!(has("switch_app") && has("observe") && has("send_hotkey") && has("type_text"));
        assert!(!has("open_app") && !has("focus_window"));
        assert!(has("open_url") && has("run_steps") && !has("run_script"));
        let observe = tools.as_array().unwrap().iter().find(|t| t["function"]["name"] == "observe").unwrap();
        assert!(observe["function"]["parameters"]["properties"].get("title").is_none());
        assert!(ensure(WindowTarget::DESKTOP, &AtomicBool::new(false)).is_err());
    }
}

/// Observe a focus transfer without bringing the old window back to the front.
/// Owned dialogs stay with the original document.
#[cfg(windows)]
pub(super) async fn transferred(
    root: WindowTarget, previous: WindowTarget, stop: &AtomicBool,
) -> Option<(String, WindowTarget)> {
    let mut candidate = None;
    let mut since = std::time::Instant::now();
    for _ in 0..24 {
        if stop.load(Ordering::SeqCst) { return None; }
        let front = front();
        if front == Some(previous) { return None; }
        if front == Some(WindowTarget::DESKTOP) {
            return Some(("桌面".into(), WindowTarget::DESKTOP));
        }
        if front != candidate {
            candidate = front;
            since = std::time::Instant::now();
        }
        if let Some(w) = front && w.pid != i64::from(std::process::id())
            && since.elapsed().as_millis() >= 100 && visible(w)
        {
            if active(root) != previous || platform::live_owner(w) == root { return None; }
            let binding = tokio::task::spawn_blocking(move || super::live_adapter::front_binding(Some(w)))
                .await.ok().flatten()?;
            if !stop.load(Ordering::SeqCst) && visible(w) && active(binding.1) == w {
                return Some(binding);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    None
}
