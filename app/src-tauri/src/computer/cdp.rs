//! Headless Chrome DevTools Protocol (CDP) backend for background browser Computer Use.
//!
//! Runs a dedicated, isolated Chromium/Chrome/Edge process (`--headless=new`, ephemeral
//! loopback debugging port) so browser tasks execute 100% in the background without ever
//! stealing user focus, mouse, or keyboard. Zero external runtime or extra crate deps.

use super::UiElement;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const VIEWPORT_W: f64 = 1280.0;
const VIEWPORT_H: f64 = 900.0;

/// Locate an installed Chromium-based browser binary (Chrome, Edge, Brave, Chromium).
pub(crate) fn find_browser() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = vec![
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into(),
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser".into(),
        "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
    ];

    #[cfg(windows)]
    let candidates: Vec<PathBuf> = {
        let mut v = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Ok(base) = std::env::var(env_key) {
                let p = PathBuf::from(base);
                v.push(p.join(r"Google\Chrome\Application\chrome.exe"));
                v.push(p.join(r"Microsoft\Edge\Application\msedge.exe"));
                v.push(p.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
                v.push(p.join(r"Chromium\Application\chrome.exe"));
            }
        }
        v
    };

    #[cfg(not(any(target_os = "macos", windows)))]
    let candidates: Vec<PathBuf> = vec![
        "/usr/bin/google-chrome".into(),
        "/usr/bin/chromium".into(),
        "/usr/bin/chromium-browser".into(),
    ];

    candidates.into_iter().find(|p| p.is_file())
}

/// Whether `app_name` refers to a browser that should be driven via CDP.
pub(crate) fn is_cdp_browser(app_name: &str) -> bool {
    let n: String = app_name.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if n.contains("safari") || n.contains("firefox") {
        return false;
    }
    let matches_name = n == "arc"
        || ["chrome", "chromium", "edge", "brave", "opera", "vivaldi", "browser", "浏览器"]
            .iter()
            .any(|b| n.contains(b));
    matches_name && find_browser().is_some()
}

pub(crate) struct CdpObservation {
    pub snapshot_id: u64,
    pub url: String,
    pub title: String,
    pub elements: Vec<UiElement>,
    pub image_data_url: Option<String>,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CdpFrame {
    pub url: String,
    pub title: String,
    pub image: String,
    pub width: u32,
    pub height: u32,
}

/// An isolated background Chromium session connected over localhost CDP WebSocket.
pub(crate) struct CdpSession {
    child: Child,
    ws: LocalWs,
    next_id: u64,
}

impl Drop for CdpSession {
    fn drop(&mut self) {
        let _ = self.call("Browser.close", json!({}));
        let _ = self.ws.close();
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl CdpSession {
    /// Launch a headless Chromium instance using a persistent isolated profile directory
    /// (cookies & logins survive across tasks without touching the user's main browser).
    pub(crate) fn launch(profile_dir: &Path, stop: &AtomicBool) -> Result<Self, String> {
        let bin = find_browser().ok_or("未找到可用的 Chrome/Edge 浏览器，无法启动后台 CDP")?;
        std::fs::create_dir_all(profile_dir).map_err(|e| format!("无法创建 CDP 配置目录：{e}"))?;
        // Remove any stale port file left by an earlier run before launching.
        let _ = std::fs::remove_file(profile_dir.join("DevToolsActivePort"));

        let mut cmd = Command::new(&bin);
        cmd.args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--disable-extensions",
            "--mute-audio",
            &format!("--window-size={},{}", VIEWPORT_W as u32, VIEWPORT_H as u32),
            &format!("--user-data-dir={}", profile_dir.display()),
            "about:blank",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| format!("启动后台浏览器失败：{e}"))?;
        let port = match wait_for_port(profile_dir, &mut child, stop) {
            Ok(port) => port,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let ws_path = match wait_for_page_ws(port, stop) {
            Ok(path) => path,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let ws = match LocalWs::connect(port, &ws_path) {
            Ok(ws) => ws,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let mut session = Self { child, ws, next_id: 1 };
        session.call("Page.enable", json!({}))?;
        session.call("Runtime.enable", json!({}))?;
        session.call("Emulation.setDeviceMetricsOverride", json!({
            "width": VIEWPORT_W as u32,
            "height": VIEWPORT_H as u32,
            "deviceScaleFactor": 1,
            "mobile": false,
        }))?;
        crate::log!("cdp: launched persistent headless browser on 127.0.0.1:{port}");
        Ok(session)
    }

    pub(crate) fn snapshot_frame(&mut self) -> Result<CdpFrame, String> {
        let info = self.eval_value("({ url: location.href || '', title: document.title || '' })")?;
        let url = info["url"].as_str().unwrap_or_default().to_string();
        let title = info["title"].as_str().unwrap_or_default().to_string();
        let shot = self.call("Page.captureScreenshot", json!({
            "format": "jpeg",
            "quality": 70,
        }))?;
        let b64 = shot["data"].as_str().ok_or("截图未返回图像数据")?;
        Ok(CdpFrame {
            url,
            title,
            image: format!("data:image/jpeg;base64,{b64}"),
            width: VIEWPORT_W as u32,
            height: VIEWPORT_H as u32,
        })
    }

    pub(crate) fn go_back(&mut self) -> Result<(), String> {
        let _ = self.eval_value("history.back()");
        Ok(())
    }

    pub(crate) fn reload(&mut self) -> Result<(), String> {
        self.call("Page.reload", json!({}))?;
        Ok(())
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({ "id": id, "method": method, "params": params });
        self.ws.send_text(&req.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if Instant::now() > deadline {
                return Err(format!("CDP 调用 {method} 超时"));
            }
            let text = self.ws.read_text()?;
            let msg: Value = serde_json::from_str(&text)
                .map_err(|e| format!("CDP 响应 JSON 解析失败：{e}"))?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // ignore async CDP events
            }
            if let Some(err) = msg.get("error") {
                let m = err["message"].as_str().unwrap_or("unknown error");
                return Err(format!("CDP {method} 失败：{m}"));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn eval_value(&mut self, expression: &str) -> Result<Value, String> {
        let res = self.call("Runtime.evaluate", json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": false,
        }))?;
        if let Some(exc) = res.get("exceptionDetails") {
            let text = exc["text"].as_str().unwrap_or("JS exception");
            return Err(format!("页面脚本执行失败：{text}"));
        }
        Ok(res["result"]["value"].clone())
    }

    pub(crate) fn open_url(&mut self, url: &str, stop: &AtomicBool) -> Result<String, String> {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("URL 必须以 http:// 或 https:// 开头".into());
        }
        self.call("Page.navigate", json!({ "url": url }))?;
        // Wait briefly for the document to settle (up to 4s), respecting cancellation.
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(350));
        while start.elapsed() < Duration::from_secs(4) {
            if stop.load(Ordering::SeqCst) {
                return Err("已停止".into());
            }
            if let Ok(Value::String(state)) = self.eval_value("document.readyState") {
                if state == "complete" || state == "interactive" {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let title = self.eval_value("document.title").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        Ok(if title.is_empty() { format!("已在后台打开 {url}") } else { format!("已在后台打开 {url}（{title}）") })
    }

    pub(crate) fn observe(&mut self, snapshot_id: u64, query: Option<&str>) -> Result<CdpObservation, String> {
        let query_json = serde_json::to_string(&query.unwrap_or("").trim().to_lowercase()).unwrap_or_else(|_| "\"\"".into());
        let js = format!(r#"(() => {{
            const q = {query_json};
            const vw = window.innerWidth || {VIEWPORT_W};
            const vh = window.innerHeight || {VIEWPORT_H};
            const snap = "{snapshot_id}";
            const sel = 'a,button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="searchbox"],[role="tab"],[role="menuitem"],[role="checkbox"],[role="radio"],[role="option"],[onclick]';
            const nodes = Array.from(document.querySelectorAll(sel));
            const out = [];
            let nextId = 1;
            for (const el of nodes) {{
                if (out.length >= 120) break;
                const style = window.getComputedStyle(el);
                if (style.display === 'none' || style.visibility === 'hidden' || parseFloat(style.opacity) === 0) continue;
                const r = el.getBoundingClientRect();
                if (r.width < 2 || r.height < 2) continue;
                if (r.bottom <= 0 || r.right <= 0 || r.top >= vh || r.left >= vw) continue;
                const tag = el.tagName.toLowerCase();
                const role = el.getAttribute('role') || (tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'input' ? ('input:' + (el.type || 'text')) : tag);
                const label = (el.getAttribute('aria-label') || el.getAttribute('title') || el.getAttribute('placeholder') || el.innerText || el.value || '').replace(/\s+/g, ' ').trim().slice(0, 100);
                const val = (tag === 'input' || tag === 'textarea' || tag === 'select') ? String(el.value || '').slice(0, 120) : '';
                if (!label && !val && tag !== 'input' && tag !== 'textarea') continue;
                if (q && !label.toLowerCase().includes(q) && !val.toLowerCase().includes(q)) continue;
                const id = nextId++;
                el.setAttribute('data-fairy-ref', snap + '-' + id);
                const nx = Math.max(0, Math.min(1000, Math.round((r.left / vw) * 1000)));
                const ny = Math.max(0, Math.min(1000, Math.round((r.top / vh) * 1000)));
                const nw = Math.max(1, Math.min(1000, Math.round((r.width / vw) * 1000)));
                const nh = Math.max(1, Math.min(1000, Math.round((r.height / vh) * 1000)));
                const actions = (tag === 'input' || tag === 'textarea' || el.isContentEditable) ? ['click', 'set_value'] : ['click'];
                out.push({{ id, role, label, value: val, actions, frame: [nx, ny, nw, nh] }});
            }}
            return {{ title: document.title || '', url: location.href || '', elements: out }};
        }})()"#);

        let info = self.eval_value(&js)?;
        let title = info["title"].as_str().unwrap_or_default().to_string();
        let url = info["url"].as_str().unwrap_or_default().to_string();
        let mut elements = Vec::new();
        if let Some(arr) = info["elements"].as_array() {
            for item in arr {
                let id = item["id"].as_u64().unwrap_or(0) as usize;
                let frame = item["frame"].as_array().filter(|f| f.len() == 4).map(|f| {
                    (
                        f[0].as_i64().unwrap_or(0) as i32,
                        f[1].as_i64().unwrap_or(0) as i32,
                        f[2].as_i64().unwrap_or(1) as i32,
                        f[3].as_i64().unwrap_or(1) as i32,
                    )
                });
                let actions = item["actions"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                elements.push(UiElement {
                    id,
                    role: item["role"].as_str().unwrap_or_default().to_string(),
                    label: item["label"].as_str().unwrap_or_default().to_string(),
                    value: item["value"].as_str().unwrap_or_default().to_string(),
                    actions,
                    frame,
                    path: Vec::new(),
                    #[cfg(any(target_os = "macos", windows))]
                    identity: super::platform::ElementIdentity::default_empty(),
                });
            }
        }

        let shot = self.call("Page.captureScreenshot", json!({
            "format": "jpeg",
            "quality": 76,
        }));
        let image_data_url = shot
            .ok()
            .and_then(|v| v["data"].as_str().map(|b64| format!("data:image/jpeg;base64,{b64}")));

        Ok(CdpObservation { snapshot_id, url, title, elements, image_data_url })
    }

    pub(crate) fn zoom(&mut self, nx: f64, ny: f64, nw: f64, nh: f64) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        let w = (nw.clamp(10.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let h = (nh.clamp(10.0, 1000.0) / 1000.0) * VIEWPORT_H;
        let res = self.call("Page.captureScreenshot", json!({
            "format": "jpeg",
            "quality": 85,
            "clip": { "x": x, "y": y, "width": w.min(VIEWPORT_W - x).max(10.0), "height": h.min(VIEWPORT_H - y).max(10.0), "scale": 2 }
        }))?;
        let b64 = res["data"].as_str().ok_or("放大截图未返回图像数据")?;
        Ok(format!("data:image/jpeg;base64,{b64}"))
    }

    pub(crate) fn ax_press(&mut self, snapshot_id: u64, ref_id: usize) -> Result<String, String> {
        let token = format!("{snapshot_id}-{ref_id}");
        let js = format!(r#"(() => {{
            const el = document.querySelector('[data-fairy-ref="{token}"]');
            if (!el) return null;
            el.scrollIntoView({{ block: 'center', inline: 'center' }});
            const r = el.getBoundingClientRect();
            return [r.left + r.width / 2, r.top + r.height / 2];
        }})()"#);
        let pos = self.eval_value(&js)?;
        let Some(arr) = pos.as_array().filter(|a| a.len() == 2) else {
            return Err("找不到该快照编号对应的页面元素，请重新 observe".into());
        };
        let (x, y) = (arr[0].as_f64().unwrap_or(0.0), arr[1].as_f64().unwrap_or(0.0));
        self.dispatch_click_px(x, y, "left", 1)?;
        std::thread::sleep(Duration::from_millis(200));
        Ok(format!("已在后台点击元素 #{ref_id}"))
    }

    pub(crate) fn ax_set_value(&mut self, snapshot_id: u64, ref_id: usize, value: &str) -> Result<String, String> {
        let token = format!("{snapshot_id}-{ref_id}");
        let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
        let js = format!(r#"(() => {{
            const el = document.querySelector('[data-fairy-ref="{token}"]');
            if (!el) return false;
            el.focus();
            if ('value' in el) {{
                const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
                const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
                if (setter) setter.call(el, {val_json}); else el.value = {val_json};
            }} else if (el.isContentEditable) {{
                el.textContent = {val_json};
            }} else {{
                return false;
            }}
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            return true;
        }})()"#);
        if self.eval_value(&js)?.as_bool() != Some(true) {
            return Err("找不到或无法写入该元素，请重新 observe".into());
        }
        Ok(format!("已在后台向元素 #{ref_id} 写入文本"))
    }

    fn dispatch_click_px(&mut self, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
        let btn = match button {
            "right" => "right",
            "middle" => "middle",
            _ => "left",
        };
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
        for n in 1..=count.clamp(1, 3) {
            self.call("Input.dispatchMouseEvent", json!({
                "type": "mousePressed", "x": x, "y": y, "button": btn, "clickCount": n
            }))?;
            self.call("Input.dispatchMouseEvent", json!({
                "type": "mouseReleased", "x": x, "y": y, "button": btn, "clickCount": n
            }))?;
        }
        Ok(())
    }

    pub(crate) fn click(&mut self, nx: f64, ny: f64, button: &str, count: u32) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.dispatch_click_px(x, y, button, count)?;
        std::thread::sleep(Duration::from_millis(180));
        Ok(format!("已在后台点击 ({nx:.0}, {ny:.0})"))
    }

    pub(crate) fn hover(&mut self, nx: f64, ny: f64) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
        Ok(format!("已在后台悬停 ({nx:.0}, {ny:.0})"))
    }

    pub(crate) fn drag(&mut self, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<String, String> {
        let (sx, sy) = ((fx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W, (fy.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H);
        let (ex, ey) = ((tx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W, (ty.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H);
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": sx, "y": sy }))?;
        self.call("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": sx, "y": sy, "button": "left", "clickCount": 1 }))?;
        for i in 1..=8 {
            let t = i as f64 / 8.0;
            self.call("Input.dispatchMouseEvent", json!({
                "type": "mouseMoved", "x": sx + (ex - sx) * t, "y": sy + (ey - sy) * t, "buttons": 1
            }))?;
        }
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": ex, "y": ey, "button": "left", "clickCount": 1 }))?;
        Ok(format!("已在后台从 ({fx:.0}, {fy:.0}) 拖拽到 ({tx:.0}, {ty:.0})"))
    }

    pub(crate) fn scroll(&mut self, nx: f64, ny: f64, dx: i32, dy: i32) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.call("Input.dispatchMouseEvent", json!({
            "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy
        }))?;
        std::thread::sleep(Duration::from_millis(120));
        Ok(format!("已在后台滚动 (dy={dy}, dx={dx})"))
    }

    pub(crate) fn type_text(&mut self, text: &str, replace: bool, press_enter: bool) -> Result<String, String> {
        if replace {
            let _ = self.send_hotkey("a", &["ctrl".into()], 1);
            let _ = self.send_hotkey("backspace", &[], 1);
        }
        if !text.is_empty() {
            self.call("Input.insertText", json!({ "text": text }))?;
        }
        if press_enter {
            self.send_hotkey("enter", &[], 1)?;
        }
        Ok(if press_enter { "已在后台输入文本并回车".into() } else { "已在后台输入文本".into() })
    }

    pub(crate) fn send_hotkey(&mut self, key: &str, modifiers: &[String], repeat: u64) -> Result<String, String> {
        let mut mask = 0u32;
        for m in modifiers {
            match m.to_lowercase().as_str() {
                "alt" | "option" => mask |= 1,
                "ctrl" | "control" => mask |= 2,
                "mod" => mask |= if cfg!(target_os = "macos") { 4 } else { 2 },
                "cmd" | "command" | "meta" => mask |= 4,
                "shift" => mask |= 8,
                _ => {}
            }
        }
        let (dom_key, code, vk) = cdp_key(key);
        for _ in 0..repeat.clamp(1, 30) {
            self.call("Input.dispatchKeyEvent", json!({
                "type": "rawKeyDown", "key": dom_key, "code": code,
                "windowsVirtualKeyCode": vk, "modifiers": mask
            }))?;
            self.call("Input.dispatchKeyEvent", json!({
                "type": "keyUp", "key": dom_key, "code": code,
                "windowsVirtualKeyCode": vk, "modifiers": mask
            }))?;
        }
        Ok("已在后台发送快捷键".into())
    }

    pub(crate) fn read_text(&mut self, max: usize) -> Result<String, String> {
        let text = self.eval_value("document.body ? document.body.innerText : ''")?
            .as_str()
            .unwrap_or_default()
            .to_string();
        if text.trim().is_empty() {
            return Err("这个页面暂时读不到文字，可尝试截图或滚动".into());
        }
        let clipped: String = text.chars().take(max).collect();
        let count = clipped.chars().count();
        Ok(format!("页面文字（{count} 字{}）：\n{clipped}", if count >= max { "，已截断" } else { "" }))
    }
}

fn cdp_key(key: &str) -> (String, String, u32) {
    match key.to_lowercase().as_str() {
        "enter" | "return" => ("Enter".into(), "Enter".into(), 13),
        "tab" => ("Tab".into(), "Tab".into(), 9),
        "escape" | "esc" => ("Escape".into(), "Escape".into(), 27),
        "backspace" => ("Backspace".into(), "Backspace".into(), 8),
        "delete" => ("Delete".into(), "Delete".into(), 46),
        "space" | " " => (" ".into(), "Space".into(), 32),
        "up" | "arrowup" => ("ArrowUp".into(), "ArrowUp".into(), 38),
        "down" | "arrowdown" => ("ArrowDown".into(), "ArrowDown".into(), 40),
        "left" | "arrowleft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37),
        "right" | "arrowright" => ("ArrowRight".into(), "ArrowRight".into(), 39),
        "home" => ("Home".into(), "Home".into(), 36),
        "end" => ("End".into(), "End".into(), 35),
        "pageup" => ("PageUp".into(), "PageUp".into(), 33),
        "pagedown" => ("PageDown".into(), "PageDown".into(), 34),
        other if other.len() == 1 => {
            let ch = other.chars().next().unwrap();
            let upper = ch.to_ascii_uppercase();
            let code = if upper.is_ascii_alphabetic() { format!("Key{upper}") } else if upper.is_ascii_digit() { format!("Digit{upper}") } else { other.into() };
            (other.into(), code, upper as u32)
        }
        other => (other.into(), other.into(), 0),
    }
}

fn wait_for_port(profile_dir: &Path, child: &mut Child, stop: &AtomicBool) -> Result<u16, String> {
    let port_file = profile_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("后台浏览器提前退出（{status}）"));
        }
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            if let Some(first) = text.lines().next() {
                if let Ok(port) = first.trim().parse::<u16>() {
                    if port > 0 {
                        return Ok(port);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Err("等待后台浏览器 CDP 端口超时".into())
}

fn wait_for_page_ws(port: u16, stop: &AtomicBool) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        if let Ok(body) = http_get_local(port, "/json/list") {
            if let Ok(Value::Array(targets)) = serde_json::from_str::<Value>(&body) {
                if let Some(ws_url) = targets
                    .iter()
                    .find(|t| t["type"].as_str() == Some("page"))
                    .and_then(|t| t["webSocketDebuggerUrl"].as_str())
                {
                    if let Some(idx) = ws_url.find("/devtools/") {
                        return Ok(ws_url[idx..].to_string());
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("未找到后台浏览器的页面调试目标".into())
}

fn http_get_local(port: u16, path: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse::<usize>().ok();
            }
        }
    }
    if let Some(len) = content_length {
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).map_err(|e| e.to_string())?;
        String::from_utf8(body).map_err(|e| e.to_string())
    } else {
        let mut body = String::new();
        let _ = reader.read_to_string(&mut body);
        Ok(body)
    }
}

/// Minimal RFC 6455 client for loopback CDP (`ws://127.0.0.1:<port>/devtools/...`).
struct LocalWs {
    stream: TcpStream,
    mask_seq: u32,
}

impl LocalWs {
    fn connect(port: u16, path: &str) -> Result<Self, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .map_err(|e| format!("连接 CDP WebSocket 失败：{e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

        let key = B64.encode(b"fairy-cdp-16byte");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .map_err(|e| format!("CDP 握手写入失败：{e}"))?;

        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).map_err(|e| format!("CDP 握手读取失败：{e}"))?;
        if !status.contains("101") {
            return Err(format!("CDP 握手被拒绝：{}", status.trim()));
        }
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).map_err(|e| format!("CDP 握手头读取失败：{e}"))?;
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        // Unwrap inner stream (handshake response has no body).
        let stream = reader.into_inner();
        Ok(Self { stream, mask_seq: 0x1357_9bdf })
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        self.mask_seq = self.mask_seq.wrapping_mul(1664525).wrapping_add(1013904223);
        let mask = self.mask_seq.to_le_bytes();
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            header.push(0x80 | (len as u8));
        } else if len <= 65535 {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        header.extend_from_slice(&mask);
        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i & 3]);
        }
        self.stream.write_all(&header).and_then(|()| self.stream.write_all(&masked))
            .map_err(|e| format!("CDP 发送失败：{e}"))
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn close(&mut self) -> Result<(), String> {
        self.send_frame(0x8, &[])
    }

    fn read_text(&mut self) -> Result<String, String> {
        let mut message = Vec::new();
        loop {
            let mut head = [0u8; 2];
            self.stream.read_exact(&mut head).map_err(|e| format!("CDP 读取帧头失败：{e}"))?;
            let fin = (head[0] & 0x80) != 0;
            let opcode = head[0] & 0x0f;
            let masked = (head[1] & 0x80) != 0;
            let mut len = (head[1] & 0x7f) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.stream.read_exact(&mut ext).map_err(|e| format!("CDP 读取帧长失败：{e}"))?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.stream.read_exact(&mut ext).map_err(|e| format!("CDP 读取帧长失败：{e}"))?;
                len = u64::from_be_bytes(ext);
            }
            if len > 32 * 1024 * 1024 {
                return Err("CDP 帧超过 32 MiB 上限".into());
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m).map_err(|e| format!("CDP 读取掩码失败：{e}"))?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            if len > 0 {
                self.stream.read_exact(&mut payload).map_err(|e| format!("CDP 读取帧体失败：{e}"))?;
            }
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            match opcode {
                0x9 => {
                    // Ping -> Pong
                    let _ = self.send_frame(0xA, &payload);
                }
                0xA => {} // Pong
                0x8 => return Err("CDP 连接已关闭".into()),
                0x1 | 0x0 => {
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message).map_err(|e| format!("CDP UTF-8 解码失败：{e}"));
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdp_key_maps_common_keys() {
        assert_eq!(cdp_key("enter"), ("Enter".into(), "Enter".into(), 13));
        assert_eq!(cdp_key("a"), ("a".into(), "KeyA".into(), 'A' as u32));
        assert_eq!(cdp_key("ArrowDown"), ("ArrowDown".into(), "ArrowDown".into(), 40));
    }

    #[test]
    fn safari_and_firefox_do_not_route_to_cdp() {
        assert!(!is_cdp_browser("Safari"));
        assert!(!is_cdp_browser("Firefox"));
        assert!(!is_cdp_browser("Finder"));
    }

    #[test]
    #[ignore]
    fn live_cdp_smoke_test() {
        let dir = std::env::temp_dir().join(format!("fairy-cdp-smoke-{}", std::process::id()));
        let stop = AtomicBool::new(false);
        let mut sess = CdpSession::launch(&dir, &stop).expect("launch CDP");
        let frame = sess.snapshot_frame().expect("snapshot frame");
        assert!(frame.image.starts_with("data:image/jpeg;base64,"));
        let obs = sess.observe(1, None).expect("observe");
        assert!(obs.image_data_url.is_some());
        drop(sess);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
