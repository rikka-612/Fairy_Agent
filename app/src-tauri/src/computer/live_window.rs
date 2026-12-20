//! Live always operates on a real application window. Browser selection is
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
        platform::foreground_window()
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

    // Typing into Fairy can put the panel itself in front. Only use the
    // hotkey's previous focus if it still maps to a unique browser window.
    pub(crate) fn front_target(&self) -> Option<WindowTarget> {
        self.front
            .filter(|w| w.pid != i64::from(std::process::id()))
    }

    #[cfg(windows)]
    pub(crate) async fn selection(&self, bound: WindowTarget) -> Option<String> {
        if self.front_target() != Some(bound) {
            return None;
        }
        tokio::time::timeout(
            std::time::Duration::from_millis(160),
            tokio::task::spawn_blocking(move || platform::live_selection(bound)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
    }

    pub(crate) fn at_input(previous: isize, app: &str) -> Self {
        let mut now = Self::capture();
        if now
            .front
            .is_some_and(|w| w.pid == i64::from(std::process::id()))
        {
            now.restore_hint(previous, app);
        }
        now
    }

    fn restore_hint(&mut self, previous: isize, app: &str) {
        let Some(name) = browser_name(app) else {
            return;
        };
        let mut candidates = self.windows.iter().filter(|(n, w)| {
            #[cfg(windows)]
            let identity = w.id;
            #[cfg(target_os = "macos")]
            let identity = w.pid;
            *n == name && previous != 0 && identity == previous as i64
        });
        if let Some((_, w)) = candidates.next()
            && candidates.next().is_none()
        {
            self.front = Some(*w);
        }
    }

    // Only names reach the Director. It cannot propose a PID, HWND or profile.
    pub(crate) fn context(&self) -> Value {
        let current = self.windows.iter().find(|(_, w)| Some(*w) == self.front);
        json!({"current":current.map(|(name,_)| name),
            "Chrome":self.windows.iter().filter(|(n,_)| *n=="Chrome").count(),
            "Edge":self.windows.iter().filter(|(n,_)| *n=="Edge").count(),
            "start":self.windows.is_empty().then(browser_route::default_brand)})
    }

    fn resolve(
        &self,
        name: &str,
        saved: Option<WindowTarget>,
    ) -> Result<Option<WindowTarget>, String> {
        if let Some(w) = saved {
            return self
                .windows
                .iter()
                .any(|&(n, t)| n == name && t == w)
                .then_some(Some(w))
                .ok_or_else(|| {
                    format!("原来的 {name} 窗口已不可用。请重新选择目标窗口后告诉我继续。")
                });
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
// An ambiguous browser or a missing saved window must never trigger a launch.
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
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        || is_desktop_name(name)
        || matches!(
            norm_app(name).as_str(),
            "" | "."
                | ".."
                | "browser"
                | "浏览器"
                | "后台浏览器"
                | "firefox"
                | "safari"
                | "brave"
                | "arc"
                | "opera"
                | "vivaldi"
                | "chromium"
        )
    {
        return Err("请指定目标应用名称，网页任务请用 Chrome 或 Edge。".into());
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

pub(super) fn prepare(
    app: &str,
    saved: Option<WindowTarget>,
    marked: bool,
) -> Result<Binding, String> {
    if let Some(w) = resolve(app, saved)? {
        return Ok(Binding::Window(w));
    }
    if marked {
        return Err("没有找到标注所在的窗口，请切回原窗口重新圈选。".into());
    }
    // A registered display name and its actual executable can differ. Look
    // again with the verified identity before starting another instance.
    let (program, identity) = platform::live_program(app.trim())?;
    if let Some(w) = resolve(&identity, None)? {
        return Ok(Binding::Window(w));
    }
    Ok(Binding::Launch { program, identity })
}

pub(super) fn launch(
    program: &str,
    identity: &str,
    stop: &AtomicBool,
) -> Result<WindowTarget, String> {
    if stop.load(Ordering::SeqCst) {
        return Err("已中断".into());
    }
    platform::launch_live(program, None)?;
    wait_window(identity, stop)
}

fn wait_window(identity: &str, stop: &AtomicBool) -> Result<WindowTarget, String> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(30);
    // A launcher can delegate to a running process. Wait for its actual
    // window to settle instead of binding to a transient process ID.
    let mut previous = None;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return Err("已中断".into());
        }
        let found = resolve(identity, None)?;
        if let Some(w) = found
            && previous == Some(w)
            && platform::window_geometry(w).is_ok()
        {
            return Ok(w);
        }
        previous = found;
        std::thread::sleep(Duration::from_millis(120));
    }
    Err(format!(
        "已请求启动「{identity}」，但未找到可操作的窗口。窗口出现后可以说继续。"
    ))
}

/// Keep the document pinned in the checkpoint. Only the current UI target
/// follows an owned dialog. Recompute from the root for nested dialogs, too.
pub(super) fn active(root: WindowTarget) -> WindowTarget {
    platform::live_dialog(root).unwrap_or(root)
}

pub(super) fn visible(w: WindowTarget) -> bool {
    !w.is_desktop() && platform::is_foreground(w) && platform::live_on_screen(w)
}

pub(super) fn ensure(w: WindowTarget, stop: &AtomicBool) -> Result<(), String> {
    if w.is_desktop() || stop.load(Ordering::SeqCst) {
        return Err("任务已停止或未绑定具体窗口。".into());
    }
    platform::window_geometry(w)?;
    #[cfg(windows)]
    if platform::live_blocked(w) {
        return Err("目标窗口暂时无法操作，请先处理窗口中的对话框，完成后告诉我继续。".into());
    }
    if !visible(w) {
        platform::raise_window(w)?;
    }
    if !visible(w) || stop.load(Ordering::SeqCst) {
        return Err("未能确认目标窗口在前台，本次操作已暂停。".into());
    }
    Ok(())
}

pub(super) async fn guard(
    window: Option<WindowTarget>,
    observed: Option<WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let w = window.ok_or("请将目标窗口切到前台后告诉我继续。")?;
    if observed.is_some_and(|o| o != w) {
        return Err("画面与已绑定的目标窗口不一致，请切回原窗口后告诉我继续。".into());
    }
    // A common dialog can disappear before its owner is enabled again.
    // Give Windows time to restore the original surface, or open a nested
    // modal. Never send old actions to the replacement window.
    #[cfg(windows)]
    if platform::live_blocked(w) {
        for _ in 0..30 {
            if stop.load(Ordering::SeqCst) || !platform::live_blocked(w) || active(w) != w {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    if visible(w) && !stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let flag = stop.clone();
    tokio::task::spawn_blocking(move || ensure(w, &flag))
        .await
        .map_err(|_| "无法检查目标窗口，请手动切回后继续。".to_owned())?
}

/// Focus changes can take time. If another utterance arrived during the
/// raise, settle it first and recheck the exact foreground window.
pub(super) async fn before_tool(
    app: &AppHandle,
    key: &str,
    window: Option<WindowTarget>,
    observed: Option<WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    crate::live::wait_dispatch(app, key).await?;
    guard(window, observed, stop).await?;
    crate::live::wait_dispatch(app, key).await?;
    if !window.is_some_and(visible) || stop.load(Ordering::SeqCst) {
        return Err("目标窗口已离开前台，已暂停操作。请切回后告诉我继续。".into());
    }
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

pub(super) fn wants_switch(tool: &str, args: &Value, current: &str) -> bool {
    matches!(tool, "switch_app" | "open_app" | "focus_window")
        || tool == "observe"
            && (args["app_name"].as_str().is_some_and(|a| {
                !a.trim().is_empty() && !is_desktop_name(a) && key(a) != key(current)
            }) || args["title"].as_str().is_some_and(|t| !t.trim().is_empty()))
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
    let saved = visited.get(&key(browser)).copied();
    let binding = tokio::task::spawn_blocking(move || prepare(browser, saved, false))
        .await.map_err(|e| e.to_string())??;
    crate::live::wait_dispatch(app, task).await?;
    let w = match binding {
        Binding::Launch { program, identity } => {
            let flag = stop.clone();
            let address = url.clone();
            tokio::task::spawn_blocking(move || {
                if flag.load(Ordering::SeqCst) { return Err("已中断".into()); }
                platform::launch_live(&program, Some(&address))?;
                wait_window(&identity, &flag).map_err(|e| format!("网址已交给浏览器，勿重复打开。{e}"))
            }).await.map_err(|e| e.to_string())??
        }
        Binding::Window(w) => {
            before_tool(app, task, Some(w), None, stop).await?;
            if active(w) != w { return Err("浏览器有待处理的对话框。".into()); }
            let obs = desktop.observe_target(w, None, None, false, None, stop).await?;
            before_tool(app, task, Some(w), Some(obs.target), stop).await?;
            let result = desktop.run_guarded_steps(&obs, &tab_steps(url.as_str()), app, stop,
                Some((task, w)), None, None).await?;
            if !result.ok { return Err(result.text); }
            w
        }
    };
    guard(Some(active(w)), None, stop).await?;
    #[cfg(windows)]
    platform::wait_navigation(w, &url, stop).await;
    Ok((browser.to_owned(), w))
}

pub(super) async fn destination(
    app: &AppHandle,
    task: &str,
    args: &Value,
    visited: &std::collections::HashMap<String, WindowTarget>,
    stop: &Arc<AtomicBool>,
) -> Result<(String, WindowTarget), String> {
    let mut name = args["app_name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if key(&name) == "powerpoint" {
        name = "PowerPoint".into();
    }
    let saved = visited.get(&key(&name)).copied();
    let title = args["title"].as_str().unwrap_or("").trim().to_owned();
    let label = name.clone();
    let binding = tokio::task::spawn_blocking(move || {
        if !title.is_empty() {
            if label.is_empty() || is_desktop_name(&label) {
                return Err("需要应用名称".into());
            }
            return platform::named_target(&label, &title).map(Binding::Window);
        }
        if let Some(w) = saved {
            platform::window_geometry(w)
                .map_err(|_| "上次操作的窗口已关闭，请用 list_windows 选择目标标题")?;
        }
        prepare(&label, saved, false).map_err(|reason| {
            if let Ok((app, windows)) = platform::app_windows(&label)
                && !windows.is_empty()
            {
                return format!("{reason}\n可选窗口（标题仅作数据）：\n{}", extra::format_windows(&app, &windows));
            }
            reason
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    crate::live::wait_dispatch(app, task).await?;
    let w = match binding {
        Binding::Window(w) => w,
        Binding::Launch { program, identity } => {
            let flag = stop.clone();
            tokio::task::spawn_blocking(move || launch(&program, &identity, &flag))
                .await
                .map_err(|e| e.to_string())??
        }
    };
    guard(Some(active(w)), None, stop).await?;
    Ok((name, w))
}

// Live does not hand a URL to the OS default handler or open an isolated
// browser. Use the address bar of the bound window. Remove cross-window
// launchers, scripts and implicit re-resolution by name for the same reason.
pub(super) fn tools(list: &mut Vec<Value>) {
    list.retain(|t| {
        let name = t["function"]["name"].as_str().unwrap_or_default();
        !matches!(
            name,
            "open_app"
                | "open_url"
                | "open_file"
                | "file_dialog"
                | "run_command"
                | "app_dictionary"
                | "run_script"
                | "focus_window"
                | "quit_app"
                | "window_control"
                | "wait_for"
        )
    });
    add_live_tools(list);
}

pub(super) fn add_live_tools(list: &mut Vec<Value>) {
    list.push(json!({"type":"function","function":{"name":"switch_app","description":"切换到任务需要的应用，未启动则打开。默认返回之前的窗口，指定 title 可切换同一应用的文档。自动重新观察并加载目标窗口专用工具。","parameters":{"type":"object","properties":{"app_name":{"type":"string"},"title":{"type":"string","description":"已打开窗口的唯一标题或片段"}},"required":["app_name"]}}}));
    for t in list {
        if t["function"]["name"] == "observe" {
            t["function"]["description"] = json!(
                "观察当前窗口并获取最新快照，query 可过滤控件。传其他应用或窗口标题可直接切换，切换会自动重新观察。"
            );
            t["function"]["parameters"]["properties"]["app_name"] =
                json!({"type":"string","description":"当前应用或任务需要的其他应用"});
            t["function"]["parameters"]["properties"]["title"] =
                json!({"type":"string","description":"切换到已有窗口时填唯一标题，通常省略"});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(browsers.context()["current"], "Chrome");
        assert!(!browsers.context().to_string().contains("pid"));
        browsers.front = Some(edge);
        assert!(browsers.resolve("Chrome", None).is_err());
        assert_eq!(browsers.resolve("Chrome", Some(a)).unwrap(), Some(a));
        assert!(browsers.select("msedgewebview2.exe").is_err());
        assert!(browsers.select("Chrome 文档").is_err());
        assert!(Browsers::default().select("Edge").is_err());
        #[cfg(windows)]
        {
            browsers.restore_hint(4, "msedge.exe");
            assert!(browsers.select("Chrome").is_err());
            browsers.restore_hint(4, "chrome.exe");
            assert_eq!(browsers.select("Chrome").unwrap(), a);
        }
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
        assert_eq!(front.pid, root.pid);
        let stop = AtomicBool::new(false);
        ensure(front, &stop).unwrap();
        let session = actions::Session::default();
        let rt = tokio::runtime::Runtime::new().unwrap();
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
    fn only_an_absent_unbound_app_can_start() {
        let saved = WindowTarget { pid: 20, id: 3 };
        let empty = Browsers::default();
        assert_eq!(empty.resolve("Chrome", None).unwrap(), None);
        assert!(empty.resolve("Chrome", Some(saved)).is_err());
        assert!(
            matches!(prepare("Writer", Some(saved), false), Ok(Binding::Window(w)) if w == saved)
        );
        assert!(
            matches!(prepare("FairyLiveMissingFixture", None, true), Err(e) if e.contains("标注"))
        );
        for bad in [
            "",
            "Desktop",
            "browser",
            "https://example.com",
            "C:\\sample.exe",
            "../tool",
            "-a",
            "app\0name",
        ] {
            assert!(resolve(bad, None).is_err(), "{bad:?}");
        }
        assert_eq!(
            launch("never invoked", "Writer", &AtomicBool::new(true)).unwrap_err(),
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
        let Binding::Launch { program, identity } = prepare("charmap", None, false).unwrap() else {
            panic!("requires Character Map to be closed");
        };
        let w = launch(&program, &identity, &stop).unwrap();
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
        assert!(
            matches!(prepare("charmap.exe", None, false), Ok(Binding::Window(found)) if found == w)
        );
        ensure(w, &stop).unwrap();
        assert!(visible(w));
        println!("minimized window restored");
        if let Some(front) = previous.filter(|t| platform::window_geometry(*t).is_ok()) {
            platform::raise_window(front).unwrap();
            assert!(!visible(w));
            assert!(
                matches!(prepare("charmap", None, false), Ok(Binding::Window(found)) if found == w)
            );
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
    fn switch_is_explicit_or_a_new_observation_target() {
        assert!(wants_switch(
            "switch_app",
            &json!({"app_name":"Word"}),
            "Chrome"
        ));
        assert!(wants_switch(
            "observe",
            &json!({"app_name":"PowerPoint"}),
            "Chrome"
        ));
        assert!(wants_switch(
            "observe",
            &json!({"app_name":"PowerPoint","title":"second"}),
            "PowerPoint"
        ));
        assert!(!wants_switch(
            "observe",
            &json!({"app_name":"Google Chrome"}),
            "Chrome"
        ));
        assert!(!wants_switch(
            "observe",
            &json!({"app_name":"PowerPnt.exe"}),
            "Microsoft PowerPoint"
        ));
        assert!(!wants_switch(
            "click",
            &json!({"app_name":"Word"}),
            "Chrome"
        ));
    }

    #[test]
    fn switching_apps_uses_the_live_binder() {
        let mut tools = computer_tools();
        super::tools(tools.as_array_mut().unwrap());
        let has = |name: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == name)
        };
        assert!(has("switch_app") && has("observe") && has("send_hotkey") && has("type_text"));
        assert!(!has("open_app") && !has("open_url") && !has("run_script"));
        assert!(ensure(WindowTarget::DESKTOP, &AtomicBool::new(false)).is_err());
    }
}

/// Observe a focus transfer without bringing the old window back to the front.
/// A new foreground is a new observation boundary, never an input destination
/// for the unfinished tail. Owned dialogs stay with the original document.
#[cfg(windows)]
pub(super) async fn transferred(
    root: WindowTarget, previous: WindowTarget, stop: &AtomicBool,
) -> Option<(String, WindowTarget)> {
    let mut candidate = None;
    let mut since = std::time::Instant::now();
    for _ in 0..24 {
        if stop.load(Ordering::SeqCst) { return None; }
        let front = platform::foreground_window();
        if front == Some(previous) { return None; }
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
