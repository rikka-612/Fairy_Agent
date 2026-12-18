//! Direct browser previews and desktop operations owned by the calling task.

use super::cdp;
use crate::{tasks::TaskState, App};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio::sync::watch;

const MAX_VIEWPORT: u32 = 4096;
const MAX_DELAY_MS: u64 = 60_000;

pub(crate) fn browser_schema() -> Value {
    json!({"type": "object", "properties": {
        "action": {"type": "string", "enum": ["open", "navigate", "screenshot", "eval", "read_text", "click", "type", "close"]},
        "url": {"type": "string", "description": "Required for open/navigate. HTTP(S) URL or file:///absolute/path/to/page.html."},
        "width": {"type": "integer", "minimum": 1, "maximum": MAX_VIEWPORT, "description": "Viewport width in CSS pixels for open/navigate. Defaults to 1280 on a new browser."},
        "height": {"type": "integer", "minimum": 1, "maximum": MAX_VIEWPORT, "description": "Viewport height in CSS pixels for open/navigate. Defaults to 900 on a new browser."},
        "path": {"type": "string", "description": "Screenshot PNG destination. Relative paths resolve in the Codex workspace. Omit to save to a temporary file."},
        "delay_ms": {"type": "integer", "minimum": 0, "maximum": MAX_DELAY_MS, "description": "Wait this long before taking a screenshot."},
        "expression": {"type": "string", "description": "JavaScript expression for eval. Return a JSON-serializable value."},
        "selector": {"type": "string", "description": "CSS selector for click, or instead provide both x and y."},
        "x": {"type": "number", "minimum": 0, "description": "Click x coordinate in viewport CSS pixels."},
        "y": {"type": "number", "minimum": 0, "description": "Click y coordinate in viewport CSS pixels."},
        "text": {"type": "string", "description": "Text to type into the focused page element."}
    }, "required": ["action"], "additionalProperties": false})
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum BrowserAction {
    #[serde(alias = "open")]
    Navigate { url: String, width: Option<u32>, height: Option<u32> },
    Screenshot { path: Option<PathBuf>, delay_ms: Option<u64> },
    Eval { expression: String },
    ReadText,
    Click { selector: Option<String>, x: Option<f64>, y: Option<f64> },
    Type { text: String },
    Close,
}

impl BrowserAction {
    pub(crate) fn parse(args: &Value) -> Result<Self, String> {
        let mut action: Self = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        match &mut action {
            Self::Navigate { url, width, height } => {
                if width.iter().chain(height.iter()).any(|n| !(1..=MAX_VIEWPORT).contains(n)) {
                    return Err(format!("Viewport dimensions must be between 1 and {MAX_VIEWPORT}"));
                }
                let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
                match parsed.scheme() {
                    "http" | "https" => (),
                    "file" if parsed.host().is_none() && parsed.to_file_path().is_ok() => (),
                    _ => return Err("Use an http(s) URL or a local file:/// URL".into()),
                }
                *url = parsed.into();
            }
            Self::Screenshot { delay_ms, .. } if delay_ms.is_some_and(|n| n > MAX_DELAY_MS) => {
                return Err(format!("delay_ms must be at most {MAX_DELAY_MS}"));
            }
            Self::Click { selector, x, y } => match (selector, x, y) {
                (Some(selector), None, None) if !selector.trim().is_empty() => (),
                (None, Some(x), Some(y)) if *x >= 0.0 && *y >= 0.0 => (),
                _ => return Err("Provide a CSS selector or both x and y for click".into()),
            },
            _ => (),
        }
        Ok(action)
    }
}

pub(crate) struct BrowserResult {
    pub value: Value,
    pub png: Option<String>,
}

/// A preview lives for one Codex turn, including all its MCP requests. It has a fresh
/// profile so concurrent turns cannot navigate each other's pages or use saved logins.
pub(crate) struct Preview {
    workspace: PathBuf,
    id: String,
    closed: AtomicBool,
    session: Mutex<Option<PreviewSession>>,
    screenshots: AtomicU64,
}

struct PreviewSession {
    cdp: cdp::CdpSession,
    profile: PathBuf,
    width: u32,
    height: u32,
}

static PREVIEWS: Mutex<Vec<Weak<Preview>>> = Mutex::new(Vec::new());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

impl Preview {
    pub(crate) fn new(workspace: &Path, id: String) -> Arc<Self> {
        let preview = Arc::new(Self {
            workspace: workspace.to_path_buf(),
            id,
            closed: AtomicBool::new(false),
            session: Mutex::new(None),
            screenshots: AtomicU64::new(0),
        });
        let mut previews = PREVIEWS.lock().unwrap();
        preview.closed.store(SHUTTING_DOWN.load(Ordering::Acquire), Ordering::Release);
        previews.retain(|p| p.strong_count() > 0);
        previews.push(Arc::downgrade(&preview));
        preview
    }

    pub(crate) async fn run(self: Arc<Self>, app: &AppHandle, action: BrowserAction) -> Result<BrowserResult, String> {
        let profiles = app.path().app_data_dir().map_err(|e| e.to_string())?.join("cdp-previews");
        tokio::task::spawn_blocking(move || self.dispatch(&profiles, action))
            .await.map_err(|e| e.to_string())?
    }

    fn dispatch(&self, profiles: &Path, action: BrowserAction) -> Result<BrowserResult, String> {
        let mut slot = self.session.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err("The Codex turn has ended".into());
        }
        if matches!(action, BrowserAction::Close) {
            Self::close_session(&mut slot);
            return Ok(BrowserResult { value: json!({"closed": true}), png: None });
        }
        if matches!(action, BrowserAction::Navigate { .. }) && slot.is_none() {
            let profile = profiles.join(&self.id);
            match cdp::CdpSession::launch_preview(&profile, &self.closed) {
                Ok(cdp) => {
                    *slot = Some(PreviewSession { cdp, profile, width: cdp::VIEWPORT_W as u32, height: cdp::VIEWPORT_H as u32 });
                }
                Err(e) => {
                    let _ = std::fs::remove_dir_all(profile);
                    return Err(e);
                }
            }
        }
        let session = slot.as_mut().ok_or("Open a page with cdp_browser first")?;
        let page = &mut session.cdp;
        let value = match action {
            BrowserAction::Navigate { url, width, height } => {
                let width = width.unwrap_or(session.width);
                let height = height.unwrap_or(session.height);
                if (width, height) != (session.width, session.height) {
                    page.set_viewport(width, height)?;
                    (session.width, session.height) = (width, height);
                }
                page.navigate(&url, &self.closed)?;
                page.eval_value("({url: location.href, title: document.title, width: innerWidth, height: innerHeight})")?
            }
            BrowserAction::Screenshot { path, delay_ms } => {
                let deadline = Instant::now() + Duration::from_millis(delay_ms.unwrap_or(0));
                while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                    if self.closed.load(Ordering::Acquire) {
                        return Err("The Codex turn has ended".into());
                    }
                    std::thread::sleep(wait.min(Duration::from_millis(50)));
                }
                let title = page.eval_value("document.title")?;
                let png = page.capture_png()?;
                if self.closed.load(Ordering::Acquire) {
                    return Err("The Codex turn has ended".into());
                }
                let path = path.map(|p| self.workspace.join(p)).unwrap_or_else(|| {
                    let n = self.screenshots.fetch_add(1, Ordering::Relaxed);
                    std::env::temp_dir().join(format!("fairy-cdp-{}-{n}.png", self.id))
                });
                let bytes = B64.decode(&png).map_err(|e| format!("Invalid CDP screenshot: {e}"))?;
                std::fs::write(&path, bytes).map_err(|e| format!("Could not save {}: {e}", path.display()))?;
                return Ok(BrowserResult { value: json!({"path": path.to_string_lossy(), "title": title}), png: Some(png) });
            }
            BrowserAction::Eval { expression } => json!({"result": page.evaluate(&expression, true)?}),
            BrowserAction::ReadText => json!({"text": page.eval_value("document.body?.innerText ?? ''")?}),
            BrowserAction::Click { selector, x, y } => {
                let (x, y) = match selector {
                    Some(selector) => {
                        let point = page.eval_value(&format!(r#"(() => {{
                            const el = document.querySelector({});
                            if (!el) return null;
                            el.scrollIntoView({{block: 'center', inline: 'center', behavior: 'instant'}});
                            const r = el.getBoundingClientRect();
                            const left = Math.max(0, r.left), right = Math.min(innerWidth, r.right);
                            const top = Math.max(0, r.top), bottom = Math.min(innerHeight, r.bottom);
                            if (left >= right || top >= bottom) return null;
                            const x = (left + right) / 2, y = (top + bottom) / 2;
                            return el.contains(document.elementFromPoint(x, y)) ? [x, y] : null;
                        }})()"#, json!(selector)))?;
                        point[0].as_f64().zip(point[1].as_f64()).ok_or("No visible element matched the selector")?
                    }
                    None => x.zip(y).ok_or("Provide both x and y")?,
                };
                page.dispatch_click_px(x, y, "left", 1)?;
                json!({"clicked": true})
            }
            BrowserAction::Type { text } => {
                page.type_text(&text, false, false)?;
                json!({"typed": true})
            }
            BrowserAction::Close => unreachable!(),
        };
        Ok(BrowserResult { value, png: None })
    }

    fn close_session(slot: &mut Option<PreviewSession>) {
        if let Some(PreviewSession { cdp, profile, .. }) = slot.take() {
            drop(cdp);
            let _ = std::fs::remove_dir_all(profile);
        }
    }

    pub(crate) fn stop(self: &Arc<Self>) {
        self.closed.store(true, Ordering::Release);
        let preview = self.clone();
        tauri::async_runtime::spawn_blocking(move || Self::close_session(&mut preview.session.lock().unwrap()));
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        Self::close_session(self.session.get_mut().unwrap_or_else(|e| e.into_inner()));
    }
}

/// Tauri may exit without dropping its managed state or joining blocking workers.
pub(crate) fn shutdown_previews() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    let previews: Vec<_> = PREVIEWS.lock().unwrap().iter().filter_map(Weak::upgrade).collect();
    for preview in &previews {
        preview.closed.store(true, Ordering::Release);
    }
    for preview in previews {
        Preview::close_session(&mut preview.session.lock().unwrap());
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesktopRequest {
    target_app: String,
    goal: String,
    #[serde(default)]
    browser_mode: super::browser_route::Mode,
}

impl DesktopRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, String> {
        let mut request: Self = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        request.target_app = request.target_app.trim().to_owned();
        request.goal = request.goal.trim().to_owned();
        if request.target_app.is_empty() || request.goal.is_empty() {
            return Err("Provide a nonempty target_app and goal".into());
        }
        Ok(request)
    }

    pub(crate) async fn run(
        self, app: &AppHandle, task_id: &str, mut cancelled: watch::Receiver<bool>,
    ) -> Result<Value, String> {
        let route = super::Route::choose(&self.target_app, self.browser_mode, &self.goal)?;
        let target = route.target(&self.target_app).to_owned();
        let goal = self.goal;
        let app = app.clone();
        let id = task_id.to_owned();
        // Keep cleanup alive if the MCP HTTP client disappears. A dropped turn
        // signals cancellation, including while waiting for another desktop run.
        tauri::async_runtime::spawn(async move {
            let st = app.state::<App>();
            let check = || {
                let task = st.tasks.get(&id).ok_or("没有绑定的任务")?;
                if task.state != TaskState::Running { return Err("任务已停止"); }
                if task.mail_source.is_some() { return Err("邮件附件任务不能操作桌面"); }
                Ok(())
            };
            check()?;
            let _guard = tokio::select! {
                biased;
                _ = cancelled.wait_for(|v| *v) => return Err("任务已停止".to_string()),
                lock = st.computer.run_lock.lock() => lock,
            };
            let stop = st.computer.register_stop(&id);
            if let Err(reason) = check() {
                st.computer.unregister_stop(&id);
                return Err(reason.into());
            }
            crate::log!("computer: inline start task={id} target={target}");
            let result = {
                let work = super::execute_authorized(&app, &id, &target, &goal, &stop, route);
                tokio::pin!(work);
                tokio::select! {
                    biased;
                    _ = async { let _ = cancelled.wait_for(|v| *v).await; } => {
                        stop.store(true, Ordering::SeqCst);
                        work.await
                    }
                    out = &mut work => out,
                }
            };
            st.computer.unregister_stop(&id);
            if stop.load(Ordering::SeqCst) { return Err("任务已停止".to_string()); }
            match result {
                Ok(answer) => Ok(json!({"task_id":id,"state":"done","answer":answer,"error":null})),
                Err(error) => Ok(json!({"task_id":id,"state":"failed","answer":"","error":error})),
            }
        }).await.map_err(|e| e.to_string())?
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "calls the configured short-chat model to verify tool selection"]
    async fn live_short_desktop_routing() {
        use crate::llm::{self, Llm, Outcome, Slot};
        let dir = std::path::PathBuf::from(std::env::var_os("SCOUT_LIVE_CONFIG_DIR").unwrap());
        let cfg = crate::config::Config::load(&dir);
        let client = Llm::new(&cfg);
        let channel = tauri::ipc::Channel::new(|_| Ok(()));
        for text in ["打开我的chrome，然后打开一个2048，我看看你能玩到多少分",
                     "用我的 Edge 打开 Rust 官网，读一下入口标题"] {
            let messages = vec![json!({"role":"system","content":crate::session::SYSTEM_PROMPT}),
                json!({"role":"user","content":text})];
            let out = client.stream_slot(&cfg, Slot::Agent, &cfg.agent_effort, messages,
                llm::quick_tools(true, true, true), &channel).await;
            let Outcome::Tools { calls, .. } = out else { panic!("missing desktop call") };
            println!("proposed={:?}", calls.iter().map(|c| &c.name).collect::<Vec<_>>());
            assert_eq!(calls.len(), 1);
            assert_eq!(llm::quick_desktop_index(&calls), Some(0));
            assert_eq!(calls[0].name, "computer_use");
            let req = DesktopRequest::parse(&calls[0].json()).unwrap();
            let route = super::super::Route::choose(&req.target_app, req.browser_mode, &req.goal).unwrap();
            assert!(matches!(route, super::super::Route::Personal(_)));
            assert_eq!(route.target(&req.target_app), if text.contains("Edge") { "Microsoft Edge" } else { "Google Chrome" });
            println!("model={} tool={} target={}", cfg.agent_model, calls[0].name, route.target(&req.target_app));
        }
    }

    #[test]
    #[ignore = "requires installed Chromium and permission to launch an isolated headless process"]
    fn mcp_computer_tools_browser_preview_live() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target").join(format!("test-cdp-preview-{}", std::process::id()));
        let _fixture = Fixture(workspace.clone());
        std::fs::create_dir_all(&workspace).unwrap();
        let html = workspace.join("test page.html");
        std::fs::write(&html, r#"<!doctype html><title>CDP preview</title>
            <button id="button" style="position:absolute;left:10px;top:10px;width:100px;height:30px"
                onclick="this.textContent = Number(this.textContent) + 1">0</button>
            <p style="margin-top:60px">Visible text</p><p hidden>Hidden text</p>
            <input id="input">"#).unwrap();
        let url = reqwest::Url::from_file_path(&html).unwrap();
        let profiles = workspace.join("profiles");
        let browser = Preview::new(&workspace, "profile".into());
        let run = |args| browser.dispatch(&profiles, BrowserAction::parse(&args).unwrap()).unwrap();

        let page = run(json!({"action": "open", "url": url.as_str(), "width": 400, "height": 300}));
        assert_eq!(page.value["title"], "CDP preview");
        assert_eq!(page.value["width"], 400);
        let text = run(json!({"action": "read_text"}));
        assert!(text.value["text"].as_str().unwrap().contains("Visible text"));
        assert!(!text.value["text"].as_str().unwrap().contains("Hidden text"));
        run(json!({"action": "click", "selector": "#button"}));
        run(json!({"action": "click", "x": 50, "y": 20}));
        assert_eq!(run(json!({"action": "eval", "expression": "document.querySelector('#button').textContent"})).value["result"], "2");
        run(json!({"action": "click", "selector": "#input"}));
        run(json!({"action": "type", "text": "Hello 世界"}));
        assert_eq!(run(json!({"action": "eval", "expression": "Promise.resolve(document.querySelector('#input').value)"})).value["result"], "Hello 世界");
        run(json!({"action": "eval", "expression": "setTimeout(() => { document.title = 'Delayed capture' }, 100)"}));
        let shot = run(json!({"action": "screenshot", "path": "preview.png", "delay_ms": 200}));
        assert_eq!(shot.value["title"], "Delayed capture");
        let saved = workspace.join("preview.png");
        assert_eq!(shot.value["path"], saved.to_string_lossy().as_ref());
        assert_eq!(std::fs::read(&saved).unwrap(), B64.decode(shot.png.unwrap()).unwrap());
        assert_eq!(image::image_dimensions(saved).unwrap(), (400, 300));
        run(json!({"action": "close"}));
        assert!(!profiles.join("profile").exists());
    }
}
