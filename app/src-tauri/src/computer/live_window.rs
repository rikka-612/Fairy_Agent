//! Live always operates on a real application window. Browser selection is
//! based on the OS process and window identity, never the page's title.
use super::*;

pub(super) fn browser_name(name: &str) -> Option<&'static str> {
    match norm_app(name).as_str() {
        "chrome" | "googlechrome" | "com.google.chrome" | "谷歌浏览器" => Some("Chrome"),
        "msedge" | "edge" | "microsoftedge" | "com.microsoft.edgemac" => Some("Edge"),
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
        Self {
            front: platform::foreground_window(),
            windows: platform::live_browsers(),
        }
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
            "Edge":self.windows.iter().filter(|(n,_)| *n=="Edge").count()})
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
            .ok_or_else(|| format!("请打开你的 {name} 窗口，切到目标页面后告诉我继续。"))?;
        if Some(first) == self.front || matches.clone().next().is_none() {
            return Ok(first);
        }
        matches
            .find(|w| Some(*w) == self.front)
            .ok_or_else(|| format!("有多个 {name} 窗口。请把要操作的窗口切到前台后告诉我继续。"))
    }
}

pub(super) fn resolve(app: &str, saved: Option<WindowTarget>) -> Result<WindowTarget, String> {
    if let Some(name) = browser_name(app) {
        let browsers = Browsers::capture();
        return match saved {
            Some(w) if browsers.windows.contains(&(name, w)) => Ok(w),
            Some(_) => Err(format!(
                "原来的 {name} 窗口已不可用。请重新选择目标窗口后告诉我继续。"
            )),
            None => browsers.select(name),
        };
    }
    if is_desktop_name(app)
        || matches!(
            norm_app(app).as_str(),
            "browser"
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
        return Err("请指定可见的目标应用，网页任务请用 Chrome 或 Edge。".into());
    }
    if let Some(w) = saved {
        return Ok(w);
    }
    #[cfg(windows)]
    let app = match norm_app(app).as_str() {
        "word" | "microsoftword" => "winword",
        "microsoftexcel" => "excel",
        "powerpoint" | "microsoftpowerpoint" => "powerpnt",
        _ => app,
    };
    let target = platform::app_target(app)
        .map_err(|_| format!("请打开要操作的「{app}」窗口，切到前台后告诉我继续。"))?;
    // A fuzzy lookup such as "Editor" must not accidentally match a browser page.
    if platform::live_browsers().iter().any(|(_, w)| *w == target) {
        return Err("目标名称匹配到网页窗口。请指定 Chrome 或 Edge 及目标页面。".into());
    }
    Ok(target)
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
                | "run_command"
                | "run_script"
                | "focus_window"
                | "quit_app"
                | "window_control"
                | "wait_for"
                | "list_apps"
                | "list_windows"
        )
    });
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
        assert!(browsers.select("chrome").is_err());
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

    #[test]
    fn no_browser_launch_or_unbound_script_in_live() {
        let mut tools = computer_tools();
        super::tools(tools.as_array_mut().unwrap());
        let has = |name: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == name)
        };
        assert!(has("observe") && has("send_hotkey") && has("type_text"));
        assert!(!has("open_app") && !has("open_url") && !has("run_script"));
        assert!(ensure(WindowTarget::DESKTOP, &AtomicBool::new(false)).is_err());
    }
}
