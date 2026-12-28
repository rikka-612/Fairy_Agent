//! Headless Chrome DevTools Protocol (CDP) backend for background browser Computer Use.
//!
//! Runs a dedicated, isolated Chromium/Chrome/Edge process (`--headless=new`, ephemeral
//! loopback debugging port) so browser tasks execute 100% in the background without ever
//! stealing user focus, mouse, or keyboard. Zero external runtime or extra crate deps.

#[path="web_ops.rs"]
pub(super) mod workflow;
use super::UiElement;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) const VIEWPORT_W: f64 = 1280.0;
pub(super) const VIEWPORT_H: f64 = 900.0;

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
    names_cdp_browser(app_name) && find_browser().is_some()
}

/// Match browser names by whole word, so "Ledger", "Knowledge" or "Cooperate" are
/// not mistaken for Edge or Opera.
fn names_cdp_browser(app_name: &str) -> bool {
    let n = app_name.trim().to_lowercase();
    if n.contains("浏览器") {
        return !n.contains("safari") && !n.contains("firefox");
    }
    let words: Vec<&str> = n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if words.iter().any(|w| matches!(*w, "safari" | "firefox")) {
        return false;
    }
    words.iter().any(|w| {
        matches!(*w, "chrome" | "chromium" | "edge" | "msedge" | "brave" | "opera" | "vivaldi" | "arc" | "browser"
            | "googlechrome" | "microsoftedge" | "bravebrowser")
    })
}

pub(crate) struct CdpObservation {
    pub snapshot_id: u64,
    pub url: String,
    pub title: String,
    pub text_digest: String,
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
    flow: workflow::Flow,
    child: Child,
    ws: LocalWs,
    /// DevTools port, and the page (tab) this session drives.
    port: u16,
    target: String,
    next_id: u64,
    allow_downloads: bool,
    /// What the last native dialog asked and how it was answered, for the next tool result.
    dialog_note: Option<String>,
    /// Accept (instead of decline) the next confirm/prompt the page opens.
    accept_dialog: bool,
    /// Downloads under way (by guid), and those finished or failed since last reported.
    downloads: std::collections::HashMap<String, Download>,
    downloads_done: Vec<String>,
    downloads_failed: Vec<String>,
}

/// A download under way, from the browser's progress events.
struct Download {
    name: String,
    received: u64,
    total: u64,
    /// When `received` last grew (or the download began).
    changed: Instant,
}

/// A download still under way, as reported to the task.
pub(crate) struct PendingDownload {
    pub name: String,
    pub received: u64,
    pub total: u64,
    /// How long since it last received any bytes.
    pub idle: Duration,
}

/// Downloads finished (full paths) and failed (file names) since the last report, and
/// those still under way.
#[derive(Default)]
pub(crate) struct DownloadReport {
    pub done: Vec<String>,
    pub failed: Vec<String>,
    pub pending: Vec<PendingDownload>,
}

/// Make the profile download PDFs instead of showing them in Chrome's viewer (the
/// viewer swallows a PDF link, so "Download PDF" never saved a file), and never ask
/// where to save. Read at launch, merged into the profile's own preferences.
fn prefer_pdf_downloads(profile_dir: &Path) {
    let path = profile_dir.join("Default").join("Preferences");
    let mut prefs: Value = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    if !prefs.is_object() {
        prefs = json!({});
    }
    prefs["plugins"]["always_open_pdf_externally"] = json!(true);
    prefs["download"]["prompt_for_download"] = json!(false);
    if let Some(dir) = download_dir() {
        prefs["download"]["default_directory"] = json!(dir.to_string_lossy());
    }
    let _ = std::fs::create_dir_all(profile_dir.join("Default"));
    if let Ok(text) = serde_json::to_string(&prefs) {
        let _ = std::fs::write(&path, text);
    }
}

/// A finished download for the task: its path, size, and whether it is what its
/// name says (a PDF that is really an error page is caught here, not by another task).
fn describe_file(path: &str) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return format!("{path}（找不到这个文件）");
    };
    let mut head = [0u8; 512];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = &head[..n];
    let size = meta.len();
    let size_text = if size >= 1_048_576 { format!("{:.1} MB", size as f64 / 1_048_576.0) } else { format!("{:.0} KB", size as f64 / 1024.0) };
    let lower = String::from_utf8_lossy(head).to_lowercase();
    let kind = if head.starts_with(b"%PDF") {
        "PDF 文件头正常".to_string()
    } else if lower.trim_start().starts_with("<!doctype html") || lower.trim_start().starts_with("<html") {
        "注意：内容是网页（HTML），不是真正的文件，多半是错误页或登录页".to_string()
    } else if path.to_lowercase().ends_with(".pdf") {
        "注意：扩展名是 .pdf，但文件头不是 PDF".to_string()
    } else {
        String::new()
    };
    if kind.is_empty() { format!("{path}（{size_text}）") } else { format!("{path}（{size_text}，{kind}）") }
}

/// Where the background browser saves downloads: `<home>/Downloads/Fairy`.
pub(crate) fn download_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(std::path::PathBuf::from(home).join("Downloads").join("Fairy"))
}

impl Drop for CdpSession {
    fn drop(&mut self) {
        // Browser.close is the last request. Wait for the owned process instead of
        // waiting for a reply on a page socket that Chrome is about to close.
        let _ = self.ws.send_text(&json!({"id": self.next_id, "method": "Browser.close"}).to_string());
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
        Self::launch_in_profile(profile_dir, stop, true)
    }

    pub(super) fn launch_preview(profile_dir: &Path, stop: &AtomicBool) -> Result<Self, String> {
        Self::launch_in_profile(profile_dir, stop, false)
    }

    fn launch_in_profile(profile_dir: &Path, stop: &AtomicBool, allow_downloads: bool) -> Result<Self, String> {
        let bin = find_browser().ok_or("未找到可用的 Chrome/Edge 浏览器，无法启动后台 CDP")?;
        std::fs::create_dir_all(profile_dir).map_err(|e| format!("无法创建 CDP 配置目录：{e}"))?;
        if allow_downloads {
            prefer_pdf_downloads(profile_dir);
        }
        let (mut child, port) = match start_browser(&bin, profile_dir, stop) {
            Ok(started) => started,
            // A headless browser left behind by an earlier Fairy (force-quit, crash)
            // still holds the profile, so a new one hands over to it and exits. Clear
            // it out and try once more.
            Err(e) if e.starts_with(EARLY_EXIT) && kill_profile_orphans(profile_dir) => {
                crate::log!("cdp: cleared a leftover browser holding the CDP profile");
                std::thread::sleep(Duration::from_millis(600));
                start_browser(&bin, profile_dir, stop)?
            }
            Err(e) => return Err(e),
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
        Self::finish_launch(child, ws, port, page_id(&ws_path), allow_downloads)
    }

    fn finish_launch(child: Child, ws: LocalWs, port: u16, target: String, allow_downloads: bool) -> Result<Self, String> {
        let mut session = Self {
            flow: Default::default(), child, ws, port, target, next_id: 1, allow_downloads, dialog_note: None, accept_dialog: false,
            downloads: Default::default(), downloads_done: Vec::new(), downloads_failed: Vec::new(),
        };
        session.setup_page()?;
        crate::log!("cdp: launched persistent headless browser on 127.0.0.1:{port}");
        Ok(session)
    }

    /// Ready the page this session is attached to.
    fn setup_page(&mut self) -> Result<(), String> {
        let session = self;
        session.call("Page.enable", json!({}))?;
        session.call("Runtime.enable", json!({}))?;
        // Headless Chrome refuses downloads unless told where to put them: a task that
        // clicked "Download PDF" got nothing and kept trying.
        if !session.allow_downloads {
            let deny = json!({"behavior": "deny"});
            if session.call("Browser.setDownloadBehavior", deny.clone()).is_err() {
                session.call("Page.setDownloadBehavior", deny)?;
            }
        } else if let Some(dir) = download_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.to_string_lossy().to_string();
            let browser = session.call("Browser.setDownloadBehavior", json!({"behavior": "allow", "downloadPath": path, "eventsEnabled": true}));
            if browser.is_err() {
                let _ = session.call("Page.setDownloadBehavior", json!({"behavior": "allow", "downloadPath": path}));
            }
        }
        // The session drives a single tab: links and window.open that would start a
        // new one navigate this one instead, so the task never loses its page.
        session.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": SAME_TAB_JS }))?;
        session.set_viewport(VIEWPORT_W as u32, VIEWPORT_H as u32)
    }

    pub(super) fn set_viewport(&mut self, width: u32, height: u32) -> Result<(), String> {
        self.call("Emulation.setDeviceMetricsOverride", json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": 1,
            "mobile": false,
        }))?;
        Ok(())
    }
}

/// "/devtools/page/ABC" → "ABC".
fn page_id(ws_path: &str) -> String {
    ws_path.rsplit('/').next().unwrap_or_default().to_string()
}

/// Helpers shared by page scripts: open shadow roots, element lookup by snapshot ref,
/// and what is on top at a point.
const DEEP_JS: &str = r#"
    // The page plus its open shadow roots and same-origin iframes.
    const fairyRoots = () => { const out = [document]; for (let i = 0; i < out.length && out.length < 300; i++) for (const e of out[i].querySelectorAll('*')) {
        if (e.shadowRoot) out.push(e.shadowRoot);
        if (e.tagName === 'IFRAME' || e.tagName === 'FRAME') { try { if (e.contentDocument) out.push(e.contentDocument); } catch {} }
    } return out; };
    const fairyAll = sel => fairyRoots().flatMap(r => Array.from(r.querySelectorAll(sel)));
    const fairyRef = token => fairyAll('[data-fairy-ref="' + token + '"]')[0] || null;
    // Where an element's document sits in the top page (non-zero inside iframes).
    const fairyOffset = el => { let x = 0, y = 0; for (let w = el.ownerDocument.defaultView; w && w.frameElement; w = w.parent) { const f = w.frameElement.getBoundingClientRect(); x += f.left + w.frameElement.clientLeft; y += f.top + w.frameElement.clientTop; } return { x, y }; };
    const fairyStyle = el => el.ownerDocument.defaultView.getComputedStyle(el);
    // A styled checkbox or radio hides its input under the label; act on the label.
    const fairyBox = el => {
        const r = el.getBoundingClientRect();
        if ((r.width >= 2 && r.height >= 2 && fairyStyle(el).opacity !== '0') || !el.labels) return el;
        return Array.from(el.labels).find(l => { const b = l.getBoundingClientRect(); return b.width >= 2 && b.height >= 2; }) || el;
    };
    const fairyHit = (doc, x, y) => { let h = doc.elementFromPoint(x, y); while (h && h.shadowRoot) { const i = h.shadowRoot.elementFromPoint(x, y); if (!i || i === h) break; h = i; } return h; };
    const fairyContains = (a, n) => { for (let c = n; c; c = c.parentNode || c.host) if (c === a) return true; return false; };
    // A link's address, short: same-site ones as a path.
    const fairyHref = a => { const h = a.getAttribute('href') || ''; if (!h || h.startsWith('#') || /^javascript:/i.test(h)) return '';
        try { const u = new URL(h, location.href); return (u.origin === location.origin ? u.pathname + u.search : u.href).slice(0, 160); } catch { return ''; } };
"#;

const SAME_TAB_JS: &str = r#"(() => {
    const go = url => { if (url) location.assign(new URL(url, location.href).href); return window; };
    window.open = url => go(url);
    const self = el => { const t = el.getAttribute('target') || (document.querySelector('base[target]') ? 'base' : ''); if (t && t !== '_self') el.setAttribute('target', '_self'); };
    document.addEventListener('click', e => { const a = e.composedPath().find(n => n.tagName === 'A' && n.href); if (a && !a.hasAttribute('download')) self(a); }, true);
    document.addEventListener('submit', e => self(e.target), true);
})();"#;

const EARLY_EXIT: &str = "后台浏览器提前退出";

/// Launch the headless browser and wait for its DevTools port.
fn start_browser(bin: &Path, profile_dir: &Path, stop: &AtomicBool) -> Result<(Child, u16), String> {
    // Remove any stale port file left by an earlier run before launching.
    let _ = std::fs::remove_file(profile_dir.join("DevToolsActivePort"));
    {
        let mut cmd = Command::new(bin);
        // No ambient component downloads in isolated, local-only benchmark profiles.
        #[cfg(test)]
        if std::env::var_os("FAIRY_COMPUTER_PINNED_READ").is_some(){
            cmd.args(["--disable-background-networking","--disable-component-update"]);
        }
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
        // A scripted run (evaldrive) has its own HOME, without the login keychain;
        // Chrome then never opened its DevTools port.
        #[cfg(target_os = "macos")]
        if std::env::var_os("RIKKA_EVAL_DIR").is_some() || std::env::var_os("FAIRY_MOCK_KEYCHAIN").is_some() {
            cmd.arg("--use-mock-keychain");
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| format!("启动后台浏览器失败：{e}"))?;
        match wait_for_port(profile_dir, &mut child, stop) {
            Ok(port) => Ok((child, port)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }
}

/// Stop browsers still running on Fairy's private CDP profile. The profile is used
/// by nothing else, so anything holding it is a leftover of ours.
fn kill_profile_orphans(profile_dir: &Path) -> bool {
    let flag = format!("--user-data-dir={}", profile_dir.display());
    #[cfg(unix)]
    {
        // pkill matches an extended regex; escape the path literally.
        let pattern: String = flag.chars().flat_map(|c| {
            let special = "\\.^$|?*+()[]{}".contains(c);
            special.then_some('\\').into_iter().chain(std::iter::once(c))
        }).collect();
        Command::new("/usr/bin/pkill").args(["-f", "--", &pattern]).status().is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let script = format!(
            "$f='{}'; $p = Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -and $_.CommandLine.Contains($f) }}; \
             $p | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}; if ($p) {{ exit 0 }} else {{ exit 1 }}",
            flag.replace('\'', "''"),
        );
        Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(0x0800_0000).status().is_ok_and(|s| s.success())
    }
    #[cfg(not(any(unix, windows)))]
    { let _ = flag; false }
}

impl CdpSession {
    pub(super) fn capture_png(&mut self) -> Result<String, String> {
        self.front();
        let shot = self.call("Page.captureScreenshot", json!({"format": "png"}))?;
        shot["data"].as_str().map(str::to_owned).ok_or_else(|| "CDP returned no screenshot data".into())
    }

    pub(crate) fn snapshot_frame(&mut self) -> Result<CdpFrame, String> {
        let info = self.eval_value("({ url: location.href || '', title: document.title || '' })")?;
        let url = info["url"].as_str().unwrap_or_default().to_string();
        let title = info["title"].as_str().unwrap_or_default().to_string();
        self.front();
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

    // Chromium can reach CDNs that reject the OS TLS stack. Read only the
    // requested resource, without navigating or executing server content.
    pub(super) fn image_bytes(&mut self, url: &str, max: usize, stop: &AtomicBool) -> Result<Vec<u8>, String> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let frame = self.call("Page.getFrameTree", json!({}))?;
        let response = self.call("Network.loadNetworkResource", json!({
            "frameId":frame["frameTree"]["frame"]["id"], "url":url,
            "options":{"disableCache":false,"includeCredentials":false}
        }))?;
        let resource = &response["resource"];
        let Some(handle) = resource["stream"].as_str() else {
            return Err(format!("浏览器取图失败 {} {}",resource["httpStatusCode"],resource["netErrorName"]));
        };
        let mut bytes = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            let chunk = self.call("IO.read",json!({"handle":handle,"size":262144}))?;
            let data = chunk["data"].as_str().ok_or("无图片数据")?;
            if chunk["base64Encoded"] == true {
                bytes.extend(STANDARD.decode(data).map_err(|_|"浏览器返回图片数据损坏")?);
            } else {
                bytes.extend_from_slice(data.as_bytes());
            }
            if bytes.len()>max {return Err("图片过大".into());}
            if chunk["eof"] == true {
                let _ = self.call("IO.close",json!({"handle":handle}));
                return Ok(bytes);
            }
            if data.is_empty() {break;}
        }
        Err("图片读取被中断".into())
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
            if msg["method"] == "Page.javascriptDialogOpening" {
                self.answer_dialog(&msg["params"])?;
                continue;
            }
            self.note_download(&msg);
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

    /// Keep track of downloads from the browser's events.
    fn note_download(&mut self, msg: &Value) {
        let p = &msg["params"];
        let guid = p["guid"].as_str().unwrap_or_default().to_string();
        match msg["method"].as_str() {
            Some("Browser.downloadWillBegin" | "Page.downloadWillBegin") => {
                let name = p["suggestedFilename"].as_str().unwrap_or("download").to_string();
                self.downloads.insert(guid, Download { name, received: 0, total: 0, changed: Instant::now() });
            }
            Some("Browser.downloadProgress" | "Page.downloadProgress") => {
                let state = p["state"].as_str().unwrap_or_default();
                if state == "inProgress" {
                    if let Some(d) = self.downloads.get_mut(&guid) {
                        let received = p["receivedBytes"].as_u64().unwrap_or(d.received);
                        if received > d.received {
                            d.changed = Instant::now();
                        }
                        d.received = received;
                        d.total = p["totalBytes"].as_u64().unwrap_or(d.total);
                    }
                    return;
                }
                let Some(d) = self.downloads.remove(&guid) else { return };
                if state == "completed" {
                    // Chrome renames a file that already exists ("x (1).pdf"); newer
                    // versions say where it went.
                    let path = p["filePath"].as_str().filter(|s| !s.is_empty()).map(str::to_string).or_else(|| {
                        download_dir().map(|dir| dir.join(&d.name).to_string_lossy().to_string())
                    });
                    if let Some(path) = path {
                        self.downloads_done.push(describe_file(&path));
                    }
                } else if state == "canceled" {
                    self.downloads_failed.push(d.name);
                }
            }
            _ => {}
        }
    }

    /// Downloads finished or failed since the last call, and those still under way
    /// (events are read while calls wait, so this makes one cheap call first).
    pub(crate) fn take_downloads(&mut self) -> DownloadReport {
        if !self.downloads.is_empty() {
            let _ = self.eval_value("1");
        }
        let mut pending: Vec<PendingDownload> = self
            .downloads
            .values()
            .map(|d| PendingDownload { name: d.name.clone(), received: d.received, total: d.total, idle: d.changed.elapsed() })
            .collect();
        pending.sort_by(|a, b| a.name.cmp(&b.name));
        DownloadReport {
            done: std::mem::take(&mut self.downloads_done),
            failed: std::mem::take(&mut self.downloads_failed),
            pending,
        }
    }

    pub(super) fn eval_value(&mut self, expression: &str) -> Result<Value, String> {
        self.evaluate(expression, false)
    }

    pub(super) fn evaluate(&mut self, expression: &str, await_promise: bool) -> Result<Value, String> {
        let res = self.call("Runtime.evaluate", json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": await_promise,
        }))?;
        if let Some(exc) = res.get("exceptionDetails") {
            let text = exc["exception"]["description"].as_str().or_else(|| exc["text"].as_str()).unwrap_or("JS exception");
            return Err(format!("页面脚本执行失败：{text}"));
        }
        Ok(res["result"]["value"].clone())
    }

    pub(crate) fn open_url(&mut self, url: &str, stop: &AtomicBool) -> Result<String, String> {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("URL 必须以 http:// 或 https:// 开头".into());
        }
        self.navigate(url, stop)
    }

    /// The caller validates allowed URL schemes before navigating.
    pub(super) fn navigate(&mut self, url: &str, stop: &AtomicBool) -> Result<String, String> {
        let nav = self.call("Page.navigate", json!({ "url": url }))?;
        if let Some(err) = nav["errorText"].as_str().filter(|_| nav["isDownload"] != true) {
            return Err(format!("无法打开 {url}：{err}"));
        }
        // A file link (PDF set to download, zip): the page stays as it was, and the
        // step's download check reports the file.
        if nav["isDownload"].as_bool() == Some(true) {
            return Ok(self.noted(format!("{url} 是文件，已开始下载")));
        }
        // Wait for the document to become ready and settle (up to 4s), respecting cancellation.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            if stop.load(Ordering::SeqCst) {
                return Err("已停止".into());
            }
            if let Ok(Value::String(state)) = self.eval_value("document.readyState") {
                if state == "complete" || state == "interactive" {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        self.wait_settled(450, 80);
        let title = self.eval_value("document.title").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        let out = if title.is_empty() { format!("已在后台打开 {url}") } else { format!("已在后台打开 {url}（{title}）") };
        Ok(self.noted(out))
    }

    /// Condition-based wait: resolves after two animation frames and `quiet_ms` of DOM
    /// stillness (capped at `max_ms`), avoiding rigid fixed sleeps on fast pages while
    /// still letting slow SPA updates finish before observing.
    pub(crate) fn wait_settled(&mut self, max_ms: u64, quiet_ms: u64) {
        let js = format!(
            r#"(async () => {{
                const maxMs = {max_ms};
                const quietMs = {quiet_ms};
                const raf = () => new Promise(r => requestAnimationFrame(() => r()));
                await raf();
                await raf();
                await new Promise(resolve => {{
                    let done = false;
                    let quietTimer = null;
                    let capTimer = null;
                    const finish = () => {{
                        if (done) return;
                        done = true;
                        if (quietTimer !== null) clearTimeout(quietTimer);
                        if (capTimer !== null) clearTimeout(capTimer);
                        try {{ observer.disconnect(); }} catch (_) {{}}
                        resolve(true);
                    }};
                    const observer = new MutationObserver(() => {{
                        if (done) return;
                        if (quietTimer !== null) clearTimeout(quietTimer);
                        quietTimer = setTimeout(finish, quietMs);
                    }});
                    try {{
                        if (document.documentElement) {{
                            observer.observe(document.documentElement, {{ childList: true, subtree: true, attributes: true, characterData: true }});
                        }} else {{
                            finish();
                            return;
                        }}
                    }} catch (_) {{
                        finish();
                        return;
                    }}
                    quietTimer = setTimeout(finish, quietMs);
                    capTimer = setTimeout(finish, maxMs);
                }});
                return true;
            }})()"#
        );
        if self
            .call(
                "Runtime.evaluate",
                json!({ "expression": js, "awaitPromise": true, "returnByValue": true }),
            )
            .is_err()
        {
            std::thread::sleep(Duration::from_millis(max_ms.min(80)));
        }
    }

    pub(crate) fn observe(&mut self, snapshot_id: u64, query: Option<&str>) -> Result<CdpObservation, String> {
        self.observe_inner(snapshot_id, query, true)
    }

    pub(crate) fn observe_text(&mut self, snapshot_id: u64, query: Option<&str>) -> Result<CdpObservation, String> {
        self.observe_inner(snapshot_id, query, false)
    }

    fn observe_inner(&mut self, snapshot_id: u64, query: Option<&str>, include_screenshot: bool) -> Result<CdpObservation, String> {
        let query_json = serde_json::to_string(&query.unwrap_or("").trim().to_lowercase()).unwrap_or_else(|_| "\"\"".into());
        let js = format!(r#"(() => {{
            const q = {query_json};
            const vw = window.innerWidth || {VIEWPORT_W};
            const vh = window.innerHeight || {VIEWPORT_H};
            const snap = "{snapshot_id}";
            {DEEP_JS}
            const roles = ['button','link','textbox','searchbox','combobox','listbox','option','tab','menuitem','menuitemcheckbox','menuitemradio','checkbox','radio','switch','treeitem','gridcell','slider','spinbutton'];
            const sel = 'a[href],button,input:not([type="hidden"]),textarea,select,summary,[contenteditable]:not([contenteditable="false"]),[tabindex]:not([tabindex="-1"]),[onclick],'
                + roles.map(r => '[role="' + r + '"]').join(',');
            // Open shadow roots included: web-component pages keep their controls there.
            const nodes = [...new Set(fairyAll(sel))];
            // A control's own words: aria-labelledby, then <label> without nested controls.
            const labelled = el => {{
                const ids = (el.getAttribute('aria-labelledby') || '').split(/\s+/).filter(Boolean)
                    .map(id => el.getRootNode().getElementById?.(id)?.textContent || '').join(' ');
                if (ids.trim()) return ids;
                return Array.from(el.labels || [], l => {{
                    const c = l.cloneNode(true);
                    c.querySelectorAll('input,select,textarea,button').forEach(n => n.remove());
                    return c.textContent;
                }}).join(' ');
            }};
            const out = [];
            let nextId = 1;
            for (const el of nodes) {{
                if (out.length >= 150) break;
                const style = fairyStyle(el);
                if (style.display === 'none' || style.visibility === 'hidden') continue;
                const box = fairyBox(el);
                if (box === el && parseFloat(style.opacity) === 0) continue;
                const local = box.getBoundingClientRect();
                const off = fairyOffset(box);
                const r = {{ left: local.left + off.x, top: local.top + off.y, width: local.width, height: local.height,
                    right: local.right + off.x, bottom: local.bottom + off.y }};
                if (r.width < 2 || r.height < 2) continue;
                // A search looks over the whole page (pressing scrolls the element into
                // view); a plain observe lists what is on screen.
                const onScreen = !(r.bottom <= 0 || r.right <= 0 || r.top >= vh || r.left >= vw);
                if (!onScreen && !q) continue;
                const tag = el.tagName.toLowerCase();
                const role = el.getAttribute('role') || (tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'input' ? ('input:' + (el.type || 'text')) : el.isContentEditable ? 'textbox' : tag);
                // Never hand secrets to the model: passwords, card data and one-time codes.
                const secret = tag === 'input' && ((el.type || '').toLowerCase() === 'password'
                    || /password|cc-|one-time-code/i.test(el.getAttribute('autocomplete') || ''));
                const label = (el.getAttribute('aria-label') || labelled(el) || el.getAttribute('title') || el.getAttribute('placeholder') || (tag === 'select' ? '' : el.innerText) || (secret ? '' : el.value) || '').replace(/\s+/g, ' ').trim().slice(0, 100);
                const val = secret ? (el.value ? '（已填写，内容隐藏）' : '')
                    : (tag === 'input' || tag === 'textarea' || tag === 'select') ? String(el.value || '').slice(0, 120)
                    : el.isContentEditable ? String(el.innerText || '').slice(0, 120) : '';
                if (!label && !val && tag !== 'input' && tag !== 'textarea' && tag !== 'select') continue;
                // Rows repeat the same short control ("编辑", "收藏"); say which row it is in.
                const row = el.closest('tr,li,[role="row"],[role="listitem"],article');
                const context = row && row !== el ? String(row.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 50) : '';
                let shown = context && label.length <= 12 && !context.startsWith(label) ? label + '（' + context + '）' : label;
                if (tag === 'select' && !el.multiple) {{
                    const choices = Array.from(el.options).filter(o => !o.matches(':disabled')).map(o => o.label);
                    shown += ' 可选 ' + choices.join(' / ').slice(0, 180);
                }}
                if (q && !shown.toLowerCase().includes(q) && !val.toLowerCase().includes(q)) continue;
                // Where a link goes, so the task can open it directly.
                const link = tag === 'a' ? fairyHref(el) : '';
                if (link) shown += ' ⟨' + link + '⟩';
                const id = nextId++;
                el.setAttribute('data-fairy-ref', snap + '-' + id);
                const nx = Math.max(0, Math.min(1000, Math.round((r.left / vw) * 1000)));
                const ny = Math.max(0, Math.min(1000, Math.round((r.top / vh) * 1000)));
                const nw = Math.max(1, Math.min(1000, Math.round((r.width / vw) * 1000)));
                const nh = Math.max(1, Math.min(1000, Math.round((r.height / vh) * 1000)));
                const actions = (tag === 'input' || tag === 'textarea' || tag === 'select' || el.isContentEditable) ? ['click', 'set_value'] : ['click'];
                out.push({{ id, role, label: shown, value: val, actions, frame: onScreen ? [nx, ny, nw, nh] : null }});
            }}
            const text = (document.body ? document.body.innerText : '').replace(/\s+/g, ' ').trim().slice(0, 4000);
            return {{ title: document.title || '', url: location.href || '', text, elements: out }};
        }})()"#, DEEP_JS = DEEP_JS);

        let info = self.eval_value(&js)?;
        let title = info["title"].as_str().unwrap_or_default().to_string();
        let url = info["url"].as_str().unwrap_or_default().to_string();
        let text_digest = info["text"].as_str().unwrap_or_default().to_string();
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
                    #[cfg(windows)]
                    path: Vec::new(),
                    #[cfg(any(target_os = "macos", windows))]
                    identity: super::platform::ElementIdentity::default_empty(),
                });
            }
        }

        let image_data_url = if include_screenshot {
            self.front();
            let shot = self.call("Page.captureScreenshot", json!({
                "format": "jpeg",
                "quality": 76,
            }));
            shot.ok()
                .and_then(|v| v["data"].as_str().map(|b64| format!("data:image/jpeg;base64,{b64}")))
        } else {
            None
        };

        Ok(CdpObservation { snapshot_id, url, title, text_digest, elements, image_data_url })
    }

    pub(crate) fn zoom(&mut self, nx: f64, ny: f64, nw: f64, nh: f64) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        let w = (nw.clamp(10.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let h = (nh.clamp(10.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.front();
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
            {DEEP_JS}
            const ref = fairyRef('{token}');
            if (!ref) return null;
            const el = fairyBox(ref);
            el.scrollIntoView({{ block: 'center', inline: 'center' }});
            const r = el.getBoundingClientRect();
            const lx = r.left + r.width / 2, ly = r.top + r.height / 2;
            const off = fairyOffset(el);
            const x = lx + off.x, y = ly + off.y;
            // Whatever sits on top at that point receives the click: a banner or a
            // modal would swallow it, so say so instead of clicking blind.
            const hit = fairyHit(el.ownerDocument, lx, ly);
            const ownLabel = hit && Array.from(el.labels || []).some(l => fairyContains(l, hit));
            if (hit && !ownLabel && !fairyContains(el, hit) && !fairyContains(hit, el)) {{
                const what = (hit.getAttribute('aria-label') || hit.innerText || hit.tagName.toLowerCase()).replace(/\s+/g, ' ').trim().slice(0, 40);
                return {{ covered: what }};
            }}
            return [x, y];
        }})()"#, DEEP_JS = DEEP_JS);
        let pos = self.eval_value(&js)?;
        if let Some(cover) = pos["covered"].as_str() {
            return Err(format!(
                "元素 #{ref_id} 被其他内容遮住（「{cover}」），现在点击会落在遮挡物上，所以没有点。请先关闭弹窗或横幅，或稍等后重新 observe 再点。"
            ));
        }
        let Some(arr) = pos.as_array().filter(|a| a.len() == 2) else {
            return Err("找不到该快照编号对应的页面元素，请重新 observe".into());
        };
        let (x, y) = (arr[0].as_f64().unwrap_or(0.0), arr[1].as_f64().unwrap_or(0.0));
        self.dispatch_click_px(x, y, "left", 1)?;
        self.wait_settled(280, 50);
        let out = format!("已在后台点击元素 #{ref_id}");
        Ok(self.noted(out))
    }

    pub(crate) fn ax_set_value(&mut self, snapshot_id: u64, ref_id: usize, value: &str) -> Result<String, String> {
        let token = format!("{snapshot_id}-{ref_id}");
        let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
        let js = format!(r#"(() => {{
            {DEEP_JS}
            const el = fairyRef('{token}');
            if (!el) return false;
            const value = {val_json};
            if (el.tagName === 'SELECT') {{
                if (el.multiple || el.matches(':disabled')) return '只支持可用的单选下拉框';
                const matches = Array.from(el.options).filter(o => o.value === value || o.label.trim() === value.trim());
                if (matches.length !== 1 || matches[0].matches(':disabled')) return '没有唯一且可用的匹配选项';
                const option = matches[0];
                if (option.selected) return true;
                el.selectedIndex = option.index;
                el.dispatchEvent(new Event('input', {{ bubbles: true, composed: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return el.isConnected && option.selected && el.options[el.selectedIndex] === option
                    || '已触发选择，页面未确认结果，请重新 observe';
            }}
            el.focus();
            const doc = el.ownerDocument;
            if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') {{
                const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
                Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
            }} else if (el.isContentEditable) {{
                // Rich editors keep their own document model and follow editing input
                // (beforeinput / editing commands), not direct DOM writes.
                const range = doc.createRange();
                range.selectNodeContents(el);
                const selection = doc.getSelection();
                selection.removeAllRanges();
                selection.addRange(range);
                const before = new InputEvent('beforeinput', {{ bubbles: true, cancelable: true, composed: true,
                    inputType: value ? 'insertText' : 'deleteContentBackward', data: value || null }});
                if (el.dispatchEvent(before)) {{
                    const done = value ? doc.execCommand('insertText', false, value) : doc.execCommand('delete');
                    if (!done) {{ el.textContent = value; el.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: value }})); }}
                }}
                return true;
            }} else {{
                return false;
            }}
            el.dispatchEvent(new InputEvent('input', {{ bubbles: true, composed: true, inputType: 'insertText', data: value }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            return true;
        }})()"#, DEEP_JS = DEEP_JS);
        match self.eval_value(&js)? {
            Value::Bool(true) => Ok(format!("已在后台设置元素 #{ref_id} 的值")),
            Value::String(reason) => Err(reason),
            _ => Err("找不到或无法写入该元素，请重新 observe".into()),
        }
    }

    /// Accept the next confirm/prompt the page opens (the agent's `accept_dialog`).
    pub(crate) fn accept_next_dialog(&mut self) {
        self.accept_dialog = true;
    }

    /// A native dialog blocks the page (and every later call) until answered. Alerts
    /// and "leave this page?" prompts are accepted. A confirm or prompt is declined
    /// unless the agent asked to accept it: the page is asking a question the user
    /// never saw, and the tool result says so.
    fn answer_dialog(&mut self, params: &Value) -> Result<(), String> {
        let kind = params["type"].as_str().unwrap_or("alert");
        let message: String = params["message"].as_str().unwrap_or("").chars().take(120).collect();
        let accept = match kind {
            "confirm" | "prompt" => std::mem::take(&mut self.accept_dialog),
            _ => true,
        };
        let id = self.next_id;
        self.next_id += 1;
        let mut answer = json!({ "id": id, "method": "Page.handleJavaScriptDialog", "params": { "accept": accept } });
        if kind == "prompt" && accept {
            answer["params"]["promptText"] = params["defaultPrompt"].clone();
        }
        self.ws.send_text(&answer.to_string())?;
        self.dialog_note = Some(match (kind, accept) {
            ("confirm" | "prompt", false) => format!(
                "页面弹出确认框「{message}」，已自动取消，所以这一步没有生效。只有这正是用户要做的事时，才调用 accept_dialog，然后重做刚才的操作。"
            ),
            ("confirm" | "prompt", true) => format!("页面弹出确认框「{message}」，已按你的要求确认。"),
            ("beforeunload", _) => "页面提示有未保存的修改，已确认离开。".into(),
            _ => format!("页面弹出提示「{message}」，已关闭。"),
        });
        Ok(())
    }

    /// Append what a dialog did during the last action to a tool result.
    fn noted(&mut self, out: String) -> String {
        match self.dialog_note.take() {
            Some(note) => format!("{out}。{note}"),
            None => out,
        }
    }

    /// Keep the session's page in front: a headless page in the background stops
    /// producing frames, and screenshots then hang.
    fn front(&mut self) {
        let _ = self.call("Page.bringToFront", json!({}));
    }

    pub(super) fn dispatch_click_px(&mut self, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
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
        self.wait_settled(260, 50);
        let out = format!("已在后台点击 ({nx:.0}, {ny:.0})");
        Ok(self.noted(out))
    }

    /// Wait until a text/URL condition holds (used by `run_steps` preconditions & postconditions).
    fn wait_condition(&mut self, cond: &Value, default_timeout_ms: u64, stop: &AtomicBool) -> Result<(), String> {
        let Some(obj) = cond.as_object() else {
            return Ok(());
        };
        let present = obj.get("text_present").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let absent = obj.get("text_absent").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let url_contains = obj.get("url_contains").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        if present.is_none() && absent.is_none() && url_contains.is_none() {
            return Ok(());
        }
        let timeout_ms = obj.get("timeout_ms").and_then(Value::as_u64).unwrap_or(default_timeout_ms).min(8000);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if stop.load(Ordering::SeqCst) {
                return Err("已停止".into());
            }
            let mut ok = true;
            if let Some(needle) = present {
                if !self.has_text(needle).unwrap_or(false) {
                    ok = false;
                }
            }
            if ok {
                if let Some(needle) = absent {
                    if self.has_text(needle).unwrap_or(false) {
                        ok = false;
                    }
                }
            }
            if ok {
                if let Some(sub) = url_contains {
                    let cur = self.eval_value("location.href || ''").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
                    if !cur.to_lowercase().contains(&sub.to_lowercase()) {
                        ok = false;
                    }
                }
            }
            if ok {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let mut parts = Vec::new();
                if let Some(s) = present { parts.push(format!("未出现「{s}」")); }
                if let Some(s) = absent { parts.push(format!("仍包含「{s}」")); }
                if let Some(s) = url_contains { parts.push(format!("URL 不含「{s}」")); }
                return Err(format!("条件未满足（超时 {timeout_ms}ms）：{}", parts.join("；")));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Execute a conditional batch of browser steps (`wait_for` precondition, action,
    /// optional `read_text`, and `expect` postcondition). Stops immediately on the first
    /// failed step or unsatisfied assertion, and finishes with a lightweight `observe_text`.
    pub(crate) fn run_steps(
        &mut self,
        snapshot_id: &mut u64,
        steps: &[Value],
        stop: &AtomicBool,
    ) -> Result<(bool, String, Option<CdpObservation>), String> {
        if steps.is_empty() {
            return Err("steps 不能为空".into());
        }
        if steps.len() > 12 {
            return Err("单次 browser run_steps 最多 12 步".into());
        }
        let mut lines: Vec<String> = Vec::new();
        let mut all_ok = true;
        let mut executed = 0usize;

        for (idx, step) in steps.iter().enumerate() {
            let num = idx + 1;
            if stop.load(Ordering::SeqCst) {
                all_ok = false;
                lines.push(format!("{num}. 已停止，本步及后续步骤未执行。"));
                break;
            }
            if let Some(wf) = step.get("wait_for") {
                if let Err(e) = self.wait_condition(wf, 3000, stop) {
                    all_ok = false;
                    lines.push(format!("{num}. [前置条件失败，已熔断] {e}"));
                    break;
                }
            }

            let step_res: Result<String, String> = if let Some(u) = step.get("open_url") {
                let url = u.as_str().or_else(|| u["url"].as_str()).unwrap_or("").trim();
                if url.is_empty() { Err("open_url 缺少 url".into()) } else { self.open_url(url, stop) }
            } else if let Some(c) = step.get("click") {
                if let Some(ref_id) = c["ref_id"].as_u64() {
                    if *snapshot_id == 0 {
                        Err("请先 observe 获取快照".into())
                    } else {
                        self.ax_press(*snapshot_id, ref_id as usize)
                    }
                } else if let (Some(x), Some(y)) = (c["x"].as_f64(), c["y"].as_f64()) {
                    self.click(x, y, c["button"].as_str().unwrap_or("left"), c["count"].as_u64().unwrap_or(1) as u32)
                } else {
                    Err("click 需要 ref_id 或 (x, y)".into())
                }
            } else if let Some(sv) = step.get("set_value") {
                let ref_id = sv["ref_id"].as_u64().unwrap_or(0) as usize;
                let value = sv["value"].as_str().unwrap_or("");
                if *snapshot_id == 0 || ref_id == 0 {
                    Err("set_value 需要有效 ref_id 且先 observe".into())
                } else {
                    self.ax_set_value(*snapshot_id, ref_id, value)
                }
            } else if let Some(tt) = step.get("type_text") {
                let text = tt.as_str().or_else(|| tt["text"].as_str()).unwrap_or("");
                let replace = tt["replace"].as_bool().unwrap_or(false);
                let enter = tt["press_enter"].as_bool().unwrap_or(false);
                self.type_text(text, replace, enter)
            } else if let Some(hk) = step.get("press_key").or_else(|| step.get("send_hotkey")) {
                let key = hk.as_str().or_else(|| hk["key"].as_str()).unwrap_or("");
                let mods: Vec<String> = hk["modifiers"].as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let repeat = super::key_repeat(hk);
                self.send_hotkey(key, &mods, repeat)
            } else if let Some(sc) = step.get("scroll") {
                let x = sc["x"].as_f64().unwrap_or(500.0);
                let y = sc["y"].as_f64().unwrap_or(500.0);
                let dx = sc["delta_x"].as_i64().unwrap_or(0) as i32;
                let dy = sc["delta_y"].as_i64().unwrap_or(600) as i32;
                self.scroll(x, y, dx, dy)
            } else if step.get("read_text").is_some() {
                let max_chars = step["read_text"].as_u64().unwrap_or(4000).clamp(500, 12000) as usize;
                self.read_text(max_chars)
            } else {
                Err("不支持的步骤类型（支持 open_url / click / set_value / type_text / press_key / scroll / read_text）".into())
            };

            match step_res {
                Ok(msg) => {
                    executed += 1;
                    let mut entry = format!("{num}. ok: {msg}");
                    if let Some(exp) = step.get("expect") {
                        if let Err(e) = self.wait_condition(exp, 1500, stop) {
                            all_ok = false;
                            lines.push(format!("{entry}\n   [后置断言失败，已熔断] {e}"));
                            break;
                        }
                        entry.push_str(" [expect ok]");
                    }
                    // Optional per-step page text capture (great for multi-page research batches).
                    if step.get("open_url").is_some() || step.get("click").is_some() {
                        if let Some(rt) = step.get("read_text") {
                            let max_chars = rt.as_u64()
                                .or_else(|| rt.as_bool().filter(|b| *b).map(|_| 3500))
                                .unwrap_or(0)
                                .min(8000) as usize;
                            if max_chars > 0 {
                                if let Ok(txt) = self.read_text(max_chars) {
                                    entry.push_str("\n   ");
                                    entry.push_str(&txt);
                                }
                            }
                        }
                    }
                    lines.push(entry);
                }
                Err(e) => {
                    all_ok = false;
                    lines.push(format!("{num}. 失败（已熔断）：{e}"));
                    break;
                }
            }
        }

        *snapshot_id += 1;
        let obs = if stop.load(Ordering::SeqCst) {
            None
        } else {
            self.observe_text(*snapshot_id, None).ok()
        };
        let header = format!(
            "browser_run_steps: {executed}/{} 步完成（{}）",
            steps.len(),
            if all_ok { "全部通过" } else { "中途熔断" }
        );
        let mut out = format!("{header}\n{}", lines.join("\n"));
        if let Some(ref o) = obs {
            out.push_str(&format!("\n\n[最终页面] snapshot_id={} url={} title={}", o.snapshot_id, o.url, o.title));
            if !o.text_digest.is_empty() {
                let excerpt: String = o.text_digest.chars().take(500).collect();
                out.push_str("\n页面文本摘要：");
                out.push_str(&excerpt);
            }
        }
        Ok((all_ok, out, obs))
    }

    pub(crate) fn hover(&mut self, nx: f64, ny: f64) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
        Ok(format!("已在后台悬停 ({nx:.0}, {ny:.0})"))
    }

    pub(crate) fn drag(&mut self, fx: f64, fy: f64, tx: f64, ty: f64, hold_ms: Option<u64>) -> Result<String, String> {
        let (sx, sy) = ((fx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W, (fy.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H);
        let (ex, ey) = ((tx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W, (ty.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H);
        self.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": sx, "y": sy }))?;
        self.call("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": sx, "y": sy, "button": "left", "clickCount": 1 }))?;
        let movement = super::drag_motion(&[(sx, sy), (ex, ey)], hold_ms).try_for_each(|(x, y)| {
            self.call("Input.dispatchMouseEvent", json!({
                "type": "mouseMoved", "x": x, "y": y, "button": "left", "buttons": 1
            })).map(|_| ())
        });
        let release = self.call("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": ex, "y": ey, "button": "left", "clickCount": 1 }));
        movement.and(release)?;
        Ok(format!("已在后台从 ({fx:.0}, {fy:.0}) 拖拽到 ({tx:.0}, {ty:.0})"))
    }

    pub(crate) fn scroll(&mut self, nx: f64, ny: f64, dx: i32, dy: i32) -> Result<String, String> {
        let x = (nx.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_W;
        let y = (ny.clamp(0.0, 1000.0) / 1000.0) * VIEWPORT_H;
        self.call("Input.dispatchMouseEvent", json!({
            "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy
        }))?;
        self.wait_settled(200, 45);
        Ok(format!("已在后台滚动 (dy={dy}, dx={dx})"))
    }

    pub(crate) fn type_text(&mut self, text: &str, replace: bool, press_enter: bool) -> Result<String, String> {
        if replace {
            // Select the focused field's content directly; keyboard select-all differs
            // by platform (and Ctrl+A does nothing in a macOS text field).
            let selected = self.eval_value(r#"(() => {
                let el = document.activeElement;
                while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
                if (!el || !(el.isContentEditable || /^(INPUT|TEXTAREA)$/.test(el.tagName))) return false;
                return document.execCommand('selectAll');
            })()"#).ok().and_then(|v| v.as_bool()).unwrap_or(false);
            if !selected {
                self.send_hotkey("a", &["mod".into()], 1)?;
            }
            if text.is_empty() {
                self.send_hotkey("backspace", &[], 1)?;
            }
        }
        if !text.is_empty() {
            // Replaces the current selection, if any.
            self.call("Input.insertText", json!({ "text": text }))?;
        }
        if press_enter {
            self.send_hotkey("enter", &[], 1)?;
        }
        let out = if press_enter { "已在后台输入文本并回车".to_string() } else { "已在后台输入文本".to_string() };
        Ok(self.noted(out))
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
        let text = key_text(&dom_key, mask);
        let commands = edit_commands(&dom_key, mask);
        let mut down = json!({
            // A key that produces text must be a `keyDown` carrying that text, or the
            // page never sees keypress/input (Enter would not submit a form).
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": dom_key, "code": code,
            "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": mask
        });
        if let Some(text) = &text {
            down["text"] = json!(text);
            down["unmodifiedText"] = json!(text);
        }
        if !commands.is_empty() {
            down["commands"] = json!(commands);
        }
        for _ in 0..repeat {
            self.call("Input.dispatchKeyEvent", down.clone())?;
            self.call("Input.dispatchKeyEvent", json!({
                "type": "keyUp", "key": dom_key, "code": code,
                "windowsVirtualKeyCode": vk, "modifiers": mask
            }))?;
        }
        Ok(self.noted("已在后台发送快捷键".into()))
    }

    pub(crate) fn read_text(&mut self, max: usize) -> Result<String, String> {
        // Links are written inline as 「文字 ⟨地址⟩」, so the task can open one directly
        // instead of scrolling and searching for it (marks added for the read only).
        let js = format!(r#"(() => {{
            {DEEP_JS}
            if (!document.body) return {{ url: location.href, text: '' }};
            const added = [];
            for (const a of document.querySelectorAll('a[href]')) {{
                const link = fairyHref(a);
                if (!link || (a.innerText || '').trim().length < 2) continue;
                const mark = document.createElement('span');
                mark.textContent = ' ⟨' + link + '⟩';
                a.appendChild(mark);
                added.push(mark);
            }}
            const text = document.body.innerText;
            for (const m of added) m.remove();
            return {{ url: location.href, text }};
        }})()"#, DEEP_JS = DEEP_JS);
        let res = self.eval_value(&js)?;
        let text = res["text"].as_str().unwrap_or_default().to_string();
        let url = res["url"].as_str().unwrap_or_default();
        if text.trim().is_empty() {
            return Err("这个页面暂时读不到文字，可尝试截图或滚动".into());
        }
        let clipped: String = text.chars().take(max).collect();
        let count = clipped.chars().count();
        Ok(format!(
            "网址：{url}\n页面文字（{count} 字{}；链接写作「文字 ⟨地址⟩」，可直接 open_url）：\n{clipped}",
            if count >= max { "，已截断" } else { "" }
        ))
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
            let vk = if upper.is_ascii_alphanumeric() { upper as u32 } else { 0 };
            (other.into(), code, vk)
        }
        other => (other.into(), other.into(), 0),
    }
}

/// Text a key press produces, if any. Only unmodified (or shift-only) presses type.
fn key_text(dom_key: &str, mask: u32) -> Option<String> {
    if mask & (1 | 2 | 4) != 0 {
        return None;
    }
    match dom_key {
        "Enter" => Some("\r".into()),
        _ if dom_key.chars().count() == 1 => {
            Some(if mask & 8 != 0 { dom_key.to_uppercase() } else { dom_key.to_string() })
        }
        _ => None,
    }
}

/// Editing shortcuts (select all, copy, paste...) are not triggered by synthesized key
/// events on macOS; Chrome needs them spelled out as editor commands there.
fn edit_commands(dom_key: &str, mask: u32) -> Vec<&'static str> {
    if !cfg!(target_os = "macos") || mask & (2 | 4) == 0 || mask & 1 != 0 {
        return Vec::new();
    }
    let shift = mask & 8 != 0;
    match dom_key.to_lowercase().as_str() {
        "a" => vec!["selectAll"],
        "c" => vec!["copy"],
        "x" => vec!["cut"],
        "v" => vec!["paste"],
        "z" if shift => vec!["redo"],
        "z" => vec!["undo"],
        "y" => vec!["redo"],
        _ => Vec::new(),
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
            return Err(format!("{EARLY_EXIT}（{status}）"));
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
    let started = Instant::now();
    let deadline = started + Duration::from_secs(15);
    let mut asked_for_tab = false;
    while Instant::now() < deadline {
        // A browser restoring a profile (or slow to open its first tab) can come up with
        // no page at all: ask it for a blank one instead of failing the task.
        if !asked_for_tab && started.elapsed() > Duration::from_secs(3) {
            asked_for_tab = true;
            match http_local(port, "PUT", "/json/new?about:blank") {
                Ok(_) => crate::log!("cdp: no page target after 3s, opened a blank tab"),
                Err(e) => crate::log!("cdp: no page target after 3s, could not open one: {e}"),
            }
        }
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
    crate::log!("cdp: still no page target after 15s");
    Err("后台浏览器启动后一直没有可用的页面（等了 15 秒）".into())
}

fn http_get_local(port: u16, path: &str) -> Result<String, String> {
    http_local(port, "GET", path)
}

fn http_local(port: u16, method: &str, path: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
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
    fn browser_names_match_whole_words_only() {
        for name in ["Google Chrome", "Microsoft Edge", "msedge.exe", "Arc", "Brave Browser", "Chrome 浏览器", "浏览器"] {
            assert!(names_cdp_browser(name), "{name}");
        }
        for name in ["Ledger Live", "Knowledge Base", "Cooperate", "Archive Utility", "Safari 浏览器", "Firefox"] {
            assert!(!names_cdp_browser(name), "{name}");
        }
    }

    #[test]
    fn typing_keys_carry_text_and_mac_shortcuts_carry_commands() {
        assert_eq!(key_text("Enter", 0).as_deref(), Some("\r"));
        assert_eq!(key_text("a", 8).as_deref(), Some("A"));
        assert_eq!(key_text("a", 4), None);
        assert_eq!(key_text("Backspace", 0), None);
        let select_all = edit_commands("a", 4);
        if cfg!(target_os = "macos") {
            assert_eq!(select_all, ["selectAll"]);
        } else {
            assert!(select_all.is_empty());
        }
        assert!(edit_commands("a", 0).is_empty());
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

    // ------------------------------------------------------------------ end to end

    /// Drives the background browser the way the agent's tools do, against the fixture
    /// sites of `app/tests/e2e` (run `node tests/e2e/cdp.mjs`, which serves them).
    #[test]
    #[ignore]
    fn e2e_cdp_session() {
        let Ok(base) = std::env::var("FAIRY_E2E_SITE") else { return };
        let port: u16 = base.rsplit(':').next().unwrap().trim_end_matches('/').parse().unwrap();
        let root = std::env::temp_dir().join(format!("fairy-cdp-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stop = AtomicBool::new(false);
        let mut s = CdpSession::launch(&root.join("profile"), &stop).expect("launch CDP");
        let mut snapshot = 0u64;
        let mut results: Vec<(String, Result<String, String>)> = Vec::new();
        let mut run = |name: &str, s: &mut CdpSession, f: &mut dyn FnMut(&mut CdpSession, &mut u64) -> Result<String, String>| {
            let started = Instant::now();
            let outcome = f(s, &mut snapshot).map(|note| format!("{note}（{:.1}s）", started.elapsed().as_secs_f32()));
            println!("{} {name}  {}", if outcome.is_ok() { "PASS" } else { "FAIL" }, outcome.as_ref().unwrap_or_else(|e| e));
            results.push((name.to_string(), outcome));
        };
        let url = |path: &str| format!("{base}{path}");
        let log = || -> Vec<Value> {
            serde_json::from_str(&http_get_local(port, "/__log").unwrap_or_default()).unwrap_or_default()
        };
        let logged = |kind: &str, check: &dyn Fn(&Value) -> bool| log().iter().any(|e| e["kind"] == kind && check(e));
        let version = |v: &str| { let _ = http_get_local(port, &format!("/__version?v={v}")); };
        fn wait(what: &str, secs: u64, mut ok: impl FnMut() -> bool) -> Result<(), String> {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline {
                if ok() { return Ok(()) }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(format!("等待超时：{what}"))
        }
        // Observe and pick an element by its label (as the model would from the list).
        fn pick(s: &mut CdpSession, snap: &mut u64, matches: &dyn Fn(&UiElement) -> bool) -> Result<usize, String> {
            *snap += 1;
            let obs = s.observe(*snap, None)?;
            obs.elements.iter().find(|e| matches(e)).map(|e| e.id).ok_or_else(|| {
                let seen: Vec<_> = obs.elements.iter().map(|e| format!("{}「{}」", e.role, e.label)).collect();
                format!("观察结果里找不到目标；看到：{}", seen.join("、"))
            })
        }
        let path = |s: &mut CdpSession| s.eval_value("location.pathname").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();

        run("C01 登录：表单标签可见、密码不外泄、回车提交", &mut s, &mut |s, snap| {
            s.open_url(&url("/login"), &stop)?;
            let user = pick(s, snap, &|e| e.label.contains("用户名"))?;
            s.ax_set_value(*snap, user, "rikka")?;
            let password = pick(s, snap, &|e| e.label.contains("密码"))?;
            s.ax_press(*snap, password)?;
            s.type_text("fixture-pass", false, false)?;
            *snap += 1;
            let obs = s.observe(*snap, None)?;
            if obs.elements.iter().any(|e| e.value.contains("fixture-pass") || e.label.contains("fixture-pass")) {
                return Err("观察结果里出现了密码原文".into());
            }
            s.send_hotkey("enter", &[], 1)?;
            wait("登录后进入首页", 8, || path(s) == "/app/home")?;
            Ok("回车提交成功".into())
        });

        run("C02 替换输入框内容（macOS 全选）后下单", &mut s, &mut |s, snap| {
            version("A");
            s.open_url(&url("/shop"), &stop)?;
            let qty = pick(s, snap, &|e| e.role.starts_with("input"))?;
            s.ax_press(*snap, qty)?;
            s.type_text("3", true, false)?;
            let value = s.eval_value("document.getElementById('qty').value")?;
            if value != "3" { return Err(format!("替换后数量是 {value}，应为 3")) }
            let buy = pick(s, snap, &|e| e.label == "提交订单")?;
            s.ax_press(*snap, buy)?;
            wait("下单请求", 5, || logged("order", &|e| e["qty"] == "3"))?;
            Ok("数量 3".into())
        });

        run("C03 单页搜索：回车触发 keydown 处理、读取结果", &mut s, &mut |s, snap| {
            s.open_url(&url("/spa"), &stop)?;
            let q = pick(s, snap, &|e| e.label.contains("搜索"))?;
            s.ax_press(*snap, q)?;
            s.type_text("rust", false, true)?;
            wait("搜索结果", 5, || logged("search", &|e| e["q"] == "rust"))?;
            std::thread::sleep(Duration::from_millis(400));
            let text = s.read_text(4000)?;
            if !text.contains("rust 入门") { return Err(format!("页面文字里没有搜索结果：{}", &text.chars().take(120).collect::<String>())) }
            Ok("结果已读取".into())
        });

        run("C04 只响应 mousedown 的下拉框（延迟出现选项）", &mut s, &mut |s, snap| {
            version("B");
            s.open_url(&url("/dropdown"), &stop)?;
            let combo = pick(s, snap, &|e| e.role == "combobox")?;
            s.ax_press(*snap, combo)?;
            std::thread::sleep(Duration::from_millis(900));
            let high = pick(s, snap, &|e| e.role == "option" && e.label == "高")?;
            s.ax_press(*snap, high)?;
            let save = pick(s, snap, &|e| e.label == "保存设置")?;
            s.ax_press(*snap, save)?;
            wait("保存请求", 5, || logged("priority", &|e| e["value"] == "高"))?;
            Ok("选中「高」".into())
        });

        run("C05 两层 Shadow DOM 里的输入框和按钮", &mut s, &mut |s, snap| {
            s.open_url(&url("/shadow"), &stop)?;
            let city = pick(s, snap, &|e| e.label.contains("城市"))?;
            s.ax_set_value(*snap, city, "杭州")?;
            let go = pick(s, snap, &|e| e.label == "查询天气")?;
            s.ax_press(*snap, go)?;
            wait("天气请求", 5, || logged("weather", &|e| e["city"] == "杭州"))?;
            Ok("查询杭州".into())
        });

        run("C06 自带数据模型的富文本编辑器 + 回车发送聊天", &mut s, &mut |s, snap| {
            s.open_url(&url("/compose"), &stop)?;
            let editor = pick(s, snap, &|e| e.label.contains("正文"))?;
            s.ax_set_value(*snap, editor, "你好世界")?;
            let save = pick(s, snap, &|e| e.label == "存为草稿")?;
            s.ax_press(*snap, save)?;
            wait("草稿内容为「你好世界」", 5, || logged("draft", &|e| e["text"] == "你好世界"))?;
            let chat = pick(s, snap, &|e| e.label.contains("聊天"))?;
            s.ax_press(*snap, chat)?;
            s.type_text("收到", false, true)?;
            wait("聊天消息", 5, || logged("chat", &|e| e["text"] == "收到"))?;
            Ok("草稿和聊天都已发送".into())
        });

        run("C07 按钮被 Cookie 横幅遮住：不能误点横幅", &mut s, &mut |s, snap| {
            version("B");
            s.open_url(&url("/shop"), &stop)?;
            let before = log().len();
            let buy = pick(s, snap, &|e| e.label == "提交订单")?;
            let first = s.ax_press(*snap, buy);
            std::thread::sleep(Duration::from_millis(500));
            let ordered = log()[before..].iter().any(|e| e["kind"] == "order");
            if first.is_ok() && !ordered {
                return Err("点击被横幅挡住，却报告「已点击」".into());
            }
            if ordered { return Ok("遮挡时直接点中了按钮".into()) }
            std::thread::sleep(Duration::from_millis(3500));
            let buy = pick(s, snap, &|e| e.label == "提交订单")?;
            s.ax_press(*snap, buy)?;
            wait("下单请求", 5, || logged("order", &|_| true))?;
            Ok(format!("先如实报告遮挡（{}），横幅消失后下单成功", first.err().unwrap_or_default()))
        });

        run("C08 快捷键：⌘A 全选后删除", &mut s, &mut |s, snap| {
            s.open_url(&url("/compose"), &stop)?;
            let chat = pick(s, snap, &|e| e.label.contains("聊天"))?;
            s.ax_press(*snap, chat)?;
            s.type_text("待删除的文字", false, false)?;
            s.send_hotkey("a", &["mod".into()], 1)?;
            s.send_hotkey("backspace", &[], 1)?;
            let value = s.eval_value("document.getElementById('chat').value")?;
            if value != "" { return Err(format!("全选删除后还剩「{value}」")) }
            Ok("已清空".into())
        });

        run("C09 新标签页链接：任务应能跟到打开的文档", &mut s, &mut |s, snap| {
            version("A");
            s.open_url(&url("/spa"), &stop)?;
            let q = pick(s, snap, &|e| e.label.contains("搜索"))?;
            s.ax_press(*snap, q)?;
            s.type_text("tauri", false, true)?;
            std::thread::sleep(Duration::from_millis(600));
            let link = pick(s, snap, &|e| e.role == "link" && e.label.contains("tauri 进阶"))?;
            s.ax_press(*snap, link)?;
            wait("进入文档页", 6, || path(s).starts_with("/doc/"))?;
            let text = s.read_text(500)?;
            if !text.contains("tauri") { return Err("文档页内容不对".into()) }
            Ok("在同一会话中打开了文档".into())
        });

        run("C10 滚动、局部放大、后退", &mut s, &mut |s, snap| {
            s.open_url(&url("/notes"), &stop)?;
            s.scroll(500.0, 500.0, 0, 600)?;
            std::thread::sleep(Duration::from_millis(300));
            let y = s.eval_value("scrollY")?.as_f64().unwrap_or(0.0);
            if y <= 0.0 { return Err("滚动没有生效".into()) }
            let zoom = s.zoom(0.0, 0.0, 400.0, 300.0)?;
            if !zoom.starts_with("data:image/jpeg") { return Err("放大截图无效".into()) }
            s.open_url(&url("/shop"), &stop)?;
            s.go_back()?;
            wait("后退到笔记页", 5, || path(s) == "/notes")?;
            let _ = snap;
            Ok(format!("滚动到 {y}px"))
        });

        drop(s);
        // C11: a browser left behind by a crashed Fairy must not block the next task.
        let orphan_profile = root.join("orphan");
        let started = Instant::now();
        let outcome = (|| {
            let first = CdpSession::launch(&orphan_profile, &stop)?;
            std::mem::forget(first); // the process keeps running, as after a crash
            let second = CdpSession::launch(&orphan_profile, &stop)?;
            drop(second);
            Ok::<_, String>(format!("残留进程已清理并重新启动（{:.1}s）", started.elapsed().as_secs_f32()))
        })();
        kill_profile_orphans(&orphan_profile);
        println!("{} C11 上次异常退出残留的浏览器  {}", if outcome.is_ok() { "PASS" } else { "FAIL" }, outcome.as_ref().unwrap_or_else(|e| e));
        results.push(("C11 上次异常退出残留的浏览器".into(), outcome));

        let _ = std::fs::remove_dir_all(&root);
        let failed: Vec<_> = results.iter().filter(|(_, r)| r.is_err()).map(|(n, _)| n.as_str()).collect();
        println!("\n{}/{} passed", results.len() - failed.len(), results.len());
        assert!(failed.is_empty(), "failed: {failed:?}");
    }

    /// Batch 2: long flows through the agent's tools (see `app/tests/e2e/cdp.mjs long`).
    #[test]
    #[ignore]
    fn e2e_cdp_long_flows() {
        let Ok(base) = std::env::var("FAIRY_E2E_SITE") else { return };
        let port: u16 = base.rsplit(':').next().unwrap().trim_end_matches('/').parse().unwrap();
        let root = std::env::temp_dir().join(format!("fairy-cdp-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stop = AtomicBool::new(false);
        let mut s = CdpSession::launch(&root.join("profile"), &stop).expect("launch CDP");
        let mut snapshot = 0u64;
        let mut results: Vec<(String, Result<String, String>)> = Vec::new();
        let url = |path: &str| format!("{base}{path}");
        let log = || -> Vec<Value> { serde_json::from_str(&http_get_local(port, "/__log").unwrap_or_default()).unwrap_or_default() };
        let last = |kind: &str| log().into_iter().rev().find(|e| e["kind"] == kind);
        let version = |v: &str| { let _ = http_get_local(port, &format!("/__version?v={v}")); };
        fn wait(what: &str, secs: u64, mut ok: impl FnMut() -> bool) -> Result<(), String> {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline {
                if ok() { return Ok(()) }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(format!("等待超时：{what}"))
        }
        fn pick(s: &mut CdpSession, snap: &mut u64, query: Option<&str>, matches: &dyn Fn(&UiElement) -> bool) -> Result<usize, String> {
            *snap += 1;
            let obs = s.observe(*snap, query)?;
            obs.elements.iter().find(|e| matches(e)).map(|e| e.id).ok_or_else(|| {
                let seen: Vec<_> = obs.elements.iter().map(|e| format!("{}「{}」", e.role, e.label)).collect();
                format!("观察结果里找不到目标；看到：{}", seen.join("、"))
            })
        }
        fn press(s: &mut CdpSession, snap: &mut u64, query: Option<&str>, matches: &dyn Fn(&UiElement) -> bool) -> Result<String, String> {
            let id = pick(s, snap, query, matches)?;
            let out = s.ax_press(*snap, id)?;
            std::thread::sleep(Duration::from_millis(250));
            Ok(out)
        }
        fn set(s: &mut CdpSession, snap: &mut u64, label: &str, value: &str) -> Result<String, String> {
            let id = pick(s, snap, None, &|e| e.label.contains(label) && e.actions.iter().any(|a| a == "set_value"))?;
            s.ax_set_value(*snap, id, value)
        }
        let path = |s: &mut CdpSession| s.eval_value("location.pathname + location.search").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        let mut run = |name: &str, s: &mut CdpSession, f: &mut dyn FnMut(&mut CdpSession, &mut u64) -> Result<String, String>| {
            let started = Instant::now();
            let outcome = f(s, &mut snapshot).map(|note| format!("{note}（{:.1}s）", started.elapsed().as_secs_f32()));
            println!("{} {name}  {}", if outcome.is_ok() { "PASS" } else { "FAIL" }, outcome.as_ref().unwrap_or_else(|e| e));
            results.push((name.to_string(), outcome));
        };

        run("D1 报销弹窗两步向导（文本/数字/下拉/单选/复选/多行）", &mut s, &mut |s, snap| {
            version("B");
            s.open_url(&url("/expense"), &stop)?;
            press(s, snap, None, &|e| e.label == "新建报销")?;
            std::thread::sleep(Duration::from_millis(800));
            set(s, snap, "标题", "高铁票")?;
            set(s, snap, "金额", "553")?;
            set(s, snap, "类别", "交通")?;
            set(s, snap, "日期", "2026-12-07")?;
            press(s, snap, None, &|e| e.label.contains("公司卡"))?;
            press(s, snap, None, &|e| e.label.starts_with("下一步"))?;
            press(s, snap, None, &|e| e.label.contains("我确认以上信息真实"))?;
            set(s, snap, "说明", "上海到杭州")?;
            press(s, snap, None, &|e| e.label == "提交报销")?;
            wait("提交", 5, || last("claim2").is_some_and(|c| c["title"] == "高铁票"))?;
            let c = last("claim2").unwrap();
            let got = [&c["amount"], &c["category"], &c["date"], &c["pay"], &c["confirm"], &c["note"]].map(|v| v.to_string()).join(",");
            if got != r#""553","交通","2026-12-07","公司卡",true,"上海到杭州""# { return Err(format!("提交的内容不对：{got}")) }
            Ok("全部字段正确".into())
        });

        run("D2 订单：筛选 → 翻页 → 勾两行 → 批量发货（原生 confirm）", &mut s, &mut |s, snap| {
            version("A");
            s.open_url(&url("/orders"), &stop)?;
            press(s, snap, None, &|e| e.role == "combobox")?;
            press(s, snap, None, &|e| e.role == "option" && e.label == "待发货")?;
            wait("筛选生效", 6, || path(s).contains("page=1"))?;
            std::thread::sleep(Duration::from_millis(300));
            press(s, snap, None, &|e| e.label == "下一页")?;
            wait("翻到第 2 页", 6, || path(s).contains("page=2"))?;
            std::thread::sleep(Duration::from_millis(300));
            press(s, snap, None, &|e| e.label.contains("#1039"))?;
            press(s, snap, None, &|e| e.label.contains("#1042"))?;
            let ship = pick(s, snap, None, &|e| e.label == "批量发货")?;
            let outcome = s.ax_press(*snap, ship)?;
            std::thread::sleep(Duration::from_millis(500));
            let shipped = last("ship").is_some_and(|e| e["ids"] == "1039,1042");
            if shipped { return Ok("确认框被直接接受并发货（未经确认）".into()) }
            if !outcome.contains("确认框") { return Err(format!("确认框没有被报告；工具返回：{outcome}")) }
            s.accept_next_dialog();
            let ship = pick(s, snap, None, &|e| e.label == "批量发货")?;
            s.ax_press(*snap, ship)?;
            wait("发货请求", 5, || last("ship").is_some_and(|e| e["ids"] == "1039,1042"))?;
            Ok("确认框先如实报告，明确接受后发货".into())
        });

        run("D3 同源 iframe 里的请假表单", &mut s, &mut |s, snap| {
            s.open_url(&url("/portal"), &stop)?;
            std::thread::sleep(Duration::from_millis(500));
            set(s, snap, "天数", "2")?;
            set(s, snap, "原因", "搬家")?;
            press(s, snap, None, &|e| e.label == "提交请假")?;
            wait("请假请求", 5, || last("leave").is_some_and(|e| e["reason"] == "搬家" && e["days"] == "2"))?;
            Ok("iframe 内操作成功".into())
        });

        run("D4 无限滚动：找到第 35 条并收藏（每条按钮同名）", &mut s, &mut |s, snap| {
            s.open_url(&url("/feed"), &stop)?;
            for _ in 0..15 {
                *snap += 1;
                if s.observe(*snap, Some("第 35 条"))?.elements.iter().any(|e| e.label.contains("收藏")) { break }
                s.scroll(500.0, 500.0, 0, 800)?;
                std::thread::sleep(Duration::from_millis(500));
            }
            press(s, snap, Some("第 35 条"), &|e| e.label.contains("收藏"))?;
            wait("收藏请求", 5, || last("star").is_some_and(|e| e["id"] == "35"))?;
            Ok("收藏了第 35 条".into())
        });

        run("D5 长表单 9 种控件 → 保存 → 未保存离开（beforeunload）", &mut s, &mut |s, snap| {
            s.open_url(&url("/profile"), &stop)?;
            set(s, snap, "姓名", "林檎")?;
            set(s, snap, "邮箱", "ringo@example.test")?;
            set(s, snap, "年龄", "28")?;
            set(s, snap, "生日", "1998-03-14")?;
            set(s, snap, "城市", "深圳")?;
            press(s, snap, None, &|e| e.role == "input:radio" && e.label == "女")?;
            press(s, snap, None, &|e| e.role == "input:checkbox" && e.label == "跑步")?;
            press(s, snap, None, &|e| e.role == "input:checkbox" && e.label == "摄影")?;
            set(s, snap, "简介", "周末爬山")?;
            set(s, snap, "签名", "—— 林檎")?;
            press(s, snap, None, &|e| e.label == "保存资料")?;
            wait("保存", 5, || last("profile").is_some_and(|p| p["name"] == "林檎"))?;
            let p = last("profile").unwrap();
            let got = ["email", "age", "birthday", "city", "gender", "hobby", "bio", "sig"].map(|k| p[k].as_str().unwrap_or("").to_string()).join("|");
            if got != "ringo@example.test|28|1998-03-14|深圳|女|跑步,摄影|周末爬山|—— 林檎" { return Err(format!("保存的内容不对：{got}")) }
            set(s, snap, "简介", "改了但没保存")?;
            let started = Instant::now();
            s.open_url(&url("/notes"), &stop)?;
            if path(s) != "/notes" { return Err(format!("离开页面被拦住，现在在 {}", path(s))) }
            Ok(format!("全部字段正确；未保存离开用了 {:.1}s", started.elapsed().as_secs_f32()))
        });

        drop(s);
        let _ = std::fs::remove_dir_all(&root);
        let failed: Vec<_> = results.iter().filter(|(_, r)| r.is_err()).map(|(n, _)| n.as_str()).collect();
        println!("\n{}/{} passed", results.len() - failed.len(), results.len());
        assert!(failed.is_empty(), "failed: {failed:?}");
    }
}

#[cfg(test)]
mod download_live {
    /// Live: a PDF link lands in Downloads/Fairy.
    /// `cargo test --lib cdp_download_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cdp_download_live() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let profile = std::env::temp_dir().join("fairy-cdp-download-test");
        let mut s = super::CdpSession::launch(&profile, &stop).expect("launch");
        let r = s.open_url("https://arxiv.org/pdf/1706.03762", &stop);
        println!("open_url: {r:?}");
        let mut got = Vec::new();
        for _ in 0..20 {
            let r = s.take_downloads();
            got.extend(r.done);
            if !got.is_empty() && r.pending.is_empty() { break; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        println!("downloads: {got:?}");
        assert!(got.iter().any(|p| p.contains("PDF 文件头正常")), "no PDF downloaded");
    }

    /// Live: page text carries link addresses, and a search finds off-screen elements.
    /// `cargo test --lib cdp_links_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cdp_links_live() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let profile = std::env::temp_dir().join("fairy-cdp-links-test");
        let mut s = super::CdpSession::launch(&profile, &stop).expect("launch");
        s.open_url("https://www.nature.com/nature/research-articles", &stop).expect("open");
        let text = s.read_text(20_000).expect("read");
        let links = text.matches("⟨/articles/").count();
        println!("{}", text.chars().take(1500).collect::<String>());
        println!("article links in text: {links}, chars {}", text.chars().count());
        assert!(links >= 5, "page text has no article links");
        let obs = s.observe(1, Some("article")).expect("observe");
        let off = obs.elements.iter().filter(|e| e.frame.is_none()).count();
        println!("search found {} elements, {off} off screen", obs.elements.len());
        for e in obs.elements.iter().take(5) { println!("  #{} {} {:?}", e.id, e.label, e.frame); }
        assert!(off > 0, "search did not reach below the fold");
    }
}

// ---------- tabs, file upload, extraction ----------

impl CdpSession {
    /// Open page tabs (id, title, url), in a stable order.
    fn page_targets(&self) -> Result<Vec<(String, String, String)>, String> {
        let body = http_local(self.port, "GET", "/json/list")?;
        let list: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let mut out: Vec<(String, String, String)> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"].as_str() == Some("page"))
            .map(|t| (t["id"].as_str().unwrap_or_default().to_string(), t["title"].as_str().unwrap_or_default().to_string(), t["url"].as_str().unwrap_or_default().to_string()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Drive another tab from now on.
    fn attach(&mut self, id: &str) -> Result<(), String> {
        self.clear_web();
        let ws = LocalWs::connect(self.port, &format!("/devtools/page/{id}"))?;
        let mut old = std::mem::replace(&mut self.ws, ws);
        let _ = old.close();
        self.target = id.to_string();
        self.setup_page()?;
        let _ = http_local(self.port, "GET", &format!("/json/activate/{id}"));
        Ok(())
    }

    fn describe_tabs(&self) -> Result<String, String> {
        let tabs = self.page_targets()?;
        let mut out = format!("标签页（{} 个）：", tabs.len());
        for (i, (id, title, url)) in tabs.iter().enumerate() {
            let title = if title.is_empty() { "（无标题）" } else { title.as_str() };
            let url: String = url.chars().take(120).collect();
            out += &format!("\n[{i}] {title} — {url}{}", if *id == self.target { "（当前）" } else { "" });
        }
        Ok(out)
    }

    /// list / new / switch / close / back / forward / reload.
    pub(crate) fn tabs(&mut self, action: &str, index: Option<usize>, url: Option<&str>, stop: &AtomicBool) -> Result<String, String> {
        let pick = |tabs: &[(String, String, String)], index: Option<usize>| -> Result<String, String> {
            let i = index.ok_or("要给 index（list 里的编号）")?;
            tabs.get(i).map(|t| t.0.clone()).ok_or_else(|| format!("没有编号 {i} 的标签页，先 list 看看"))
        };
        match action {
            "list" => self.describe_tabs(),
            "new" => {
                let body = http_local(self.port, "PUT", "/json/new?about:blank")?;
                let id = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["id"].as_str().map(str::to_string)).ok_or("开新标签页失败")?;
                self.attach(&id)?;
                let opened = match url.map(str::trim).filter(|u| !u.is_empty()) {
                    Some(u) => self.open_url(u, stop)?,
                    None => "开了一个空白标签页".into(),
                };
                Ok(format!("{opened}\n（原来的页面还在别的标签页里，tabs(switch) 可以切回去）\n{}", self.describe_tabs()?))
            }
            "switch" => {
                let id = pick(&self.page_targets()?, index)?;
                self.attach(&id)?;
                Ok(format!("已切到这个标签页，请 observe\n{}", self.describe_tabs()?))
            }
            "close" => {
                let tabs = self.page_targets()?;
                if tabs.len() <= 1 {
                    return Err("只剩这一个标签页，不能关".into());
                }
                let id = match index {
                    Some(_) => pick(&tabs, index)?,
                    None => self.target.clone(),
                };
                let _ = http_local(self.port, "GET", &format!("/json/close/{id}"));
                if id == self.target {
                    let next = tabs.iter().find(|t| t.0 != id).map(|t| t.0.clone()).unwrap_or_default();
                    std::thread::sleep(Duration::from_millis(200));
                    self.attach(&next)?;
                    return Ok(format!("已关闭当前标签页，切到了剩下的那个，请 observe\n{}", self.describe_tabs()?));
                }
                std::thread::sleep(Duration::from_millis(200));
                Ok(format!("已关闭\n{}", self.describe_tabs()?))
            }
            "back" | "forward" => {
                let _ = self.eval_value(if action == "back" { "history.back()" } else { "history.forward()" });
                std::thread::sleep(Duration::from_millis(900));
                let here = self.eval_value("document.title + ' — ' + location.href").ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                Ok(format!("已{}：{here}。请 observe", if action == "back" { "后退" } else { "前进" }))
            }
            "reload" => {
                self.reload()?;
                std::thread::sleep(Duration::from_millis(1200));
                Ok("已刷新，请 observe".into())
            }
            other => Err(format!("不认识的 action「{other}」")),
        }
    }

    /// Put files into a file input: the element `ref_id` of the snapshot (or the file
    /// input inside / next to it), else the page's only file input.
    pub(crate) fn upload_file(&mut self, snapshot_id: u64, ref_id: Option<usize>, paths: &[String]) -> Result<String, String> {
        let token = ref_id.map(|r| format!("{snapshot_id}-{r}")).unwrap_or_default();
        let js = format!(r#"(() => {{
            {DEEP_JS}
            const isFile = e => e && e.tagName === 'INPUT' && (e.type || '').toLowerCase() === 'file';
            const ref = '{token}' ? fairyRef('{token}') : null;
            let el = null;
            if ('{token}' && !ref) return null;
            if (ref) {{
                if (isFile(ref)) el = ref;
                if (!el && ref.querySelector) el = ref.querySelector('input[type=file]');
                if (!el && isFile(ref.control)) el = ref.control;
                for (let c = ref.parentElement, i = 0; !el && c && i < 4; c = c.parentElement, i++) {{
                    const found = c.querySelectorAll('input[type=file]'); if (found.length > 1) return null;
                    if (found.length === 1 && c !== document.body) el = found[0];
                }}
            }}
            if (!el && !ref) {{ const all = fairyAll('input[type=file]'); if (all.length === 1) el = all[0]; }}
            return el && !el.disabled && !el.webkitdirectory && (el.multiple || {count} === 1) ? el : null;
        }})()"#, DEEP_JS = DEEP_JS, count=paths.len());
        let res = self.call("Runtime.evaluate", json!({"expression": js, "returnByValue": false}))?;
        let object_id = res["result"]["objectId"].as_str().map(str::to_string).ok_or(
            "页面上找不到上传文件的输入框。有些网站要先点「上传」按钮才会出现，点了再 observe 后重试；拖拽上传区一般旁边也有隐藏的输入框，用那个区域的编号",
        )?;
        self.call("DOM.setFileInputFiles", json!({"files": paths, "objectId": object_id}))?;
        let check = self.call("Runtime.callFunctionOn", json!({
            "functionDeclaration": "function() { return Array.from(this.files || []).map(f => f.name).join('、'); }",
            "objectId": object_id,
            "returnByValue": true,
        }))?;
        let names = check["result"]["value"].as_str().unwrap_or_default().to_string();
        if names.is_empty() {
            return Err("文件没放进去（输入框没有收到文件），请 observe 看看".into());
        }
        std::thread::sleep(Duration::from_millis(400));
        Ok(self.noted(format!("已把 {names} 放进上传框。网站一般还要点「上传/提交」才会真正上传，请 observe 确认")))
    }

    /// Tables (as rows), links or lists of the page, straight from the DOM.
    pub(crate) fn extract(&mut self, kind: &str, query: Option<&str>) -> Result<Value, String> {
        let q = serde_json::to_string(&query.unwrap_or("").trim().to_lowercase()).unwrap_or_else(|_| "\"\"".into());
        let kind_json = serde_json::to_string(kind).unwrap_or_default();
        let js = format!(r#"(() => {{
            {DEEP_JS}
            const q = {q}, kind = {kind_json};
            const txt = e => (e.innerText || e.textContent || '').replace(/\s+/g, ' ').trim();
            const want = s => !q || s.toLowerCase().includes(q);
            if (kind === 'tables') {{
                const out = [];
                for (const t of fairyAll('table, [role=table], [role=grid], [role=treegrid]')) {{
                    if (out.length >= 20) break;
                    if (t.tagName !== 'TABLE' && t.closest('table')) continue;
                    const rows = [];
                    const trs = t.tagName === 'TABLE' ? Array.from(t.rows) : Array.from(t.querySelectorAll('[role=row]'));
                    for (const tr of trs.slice(0, 3000)) {{
                        if (t.tagName === 'TABLE' && tr.closest('table') !== t) continue;
                        const cells = tr.tagName === 'TR' ? Array.from(tr.cells) : Array.from(tr.querySelectorAll('[role=cell],[role=gridcell],[role=columnheader],[role=rowheader]'));
                        const row = [];
                        for (const c of cells) {{ row.push(txt(c)); for (let k = 1; k < (c.colSpan || 1) && k < 50; k++) row.push(''); }}
                        if (row.some(x => x)) rows.push(row);
                    }}
                    if (rows.length < 2) continue;
                    const cap = t.caption ? txt(t.caption) : (t.getAttribute('aria-label') || '');
                    if (!want(cap + ' ' + rows.slice(0, 50).flat().join(' '))) continue;
                    out.push({{ caption: cap.slice(0, 80), rows }});
                }}
                return out;
            }}
            if (kind === 'links') {{
                const seen = new Set(), out = [];
                for (const a of fairyAll('a[href]')) {{
                    const href = a.href; if (!href || /^javascript:/i.test(href) || seen.has(href)) continue;
                    const t = txt(a) || a.getAttribute('aria-label') || a.title || '';
                    if (!want(t + ' ' + href)) continue;
                    seen.add(href); out.push([t.slice(0, 120), href]);
                    if (out.length >= 500) break;
                }}
                return out;
            }}
            const out = [];
            for (const l of fairyAll('ul, ol, dl')) {{
                const items = Array.from(l.children).filter(c => c.tagName === 'LI' || c.tagName === 'DT' || c.tagName === 'DD').map(txt).filter(Boolean);
                if (items.length < 3 || l.closest('nav, header, footer')) continue;
                if (!want(items.join(' '))) continue;
                out.push(items.slice(0, 300).map(s => s.slice(0, 300)));
                if (out.length >= 30) break;
            }}
            return out;
        }})()"#, DEEP_JS = DEEP_JS);
        self.eval_value(&js)
    }
}

impl CdpSession {
    /// Whether the page (with its frames and shadow roots) shows `text` now.
    pub(crate) fn has_text(&mut self, text: &str) -> Result<bool, String> {
        let needle = serde_json::to_string(&text.split_whitespace().collect::<String>().to_lowercase()).unwrap_or_default();
        let js = format!(r#"(() => {{
            {DEEP_JS}
            const n = {needle};
            return fairyRoots().some(r => ((r.body || r).innerText || r.textContent || '').replace(/\s+/g, '').toLowerCase().includes(n));
        }})()"#, DEEP_JS = DEEP_JS);
        Ok(self.eval_value(&js)?.as_bool().unwrap_or(false))
    }
}

/// The result of `extract` for the model, and the tables as CSV files when asked.
pub(crate) fn format_extract(kind: &str, value: &Value, save: bool) -> (bool, String) {
    let items = value.as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        let what = match kind { "tables" => "表格", "links" => "链接", _ => "列表" };
        return (false, format!("页面上没找到符合的{what}。数据可能是图片或画布，或还没加载出来（wait_for 后再试），也可以 read_text 读全文"));
    }
    const BUDGET: usize = 16_000;
    let mut out = String::new();
    match kind {
        "tables" => {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
            out += &format!("找到 {} 个表格：", items.len());
            for (i, t) in items.iter().enumerate() {
                let rows: Vec<Vec<String>> = t["rows"].as_array().into_iter().flatten()
                    .map(|r| r.as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or_default().to_string()).collect())
                    .collect();
                let csv: String = rows.iter().map(|r| r.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join("\n");
                let caption = t["caption"].as_str().filter(|c| !c.is_empty()).map(|c| format!("「{c}」")).unwrap_or_default();
                out += &format!("\n\n[表 {}]{caption} {} 行 × {} 列", i + 1, rows.len(), rows.iter().map(Vec::len).max().unwrap_or(0));
                if save {
                    if let Some(dir) = download_dir() {
                        let _ = std::fs::create_dir_all(&dir);
                        let path = dir.join(format!("表格-{stamp}-{}.csv", i + 1));
                        // A BOM so Excel reads the Chinese right.
                        match std::fs::write(&path, format!("\u{feff}{csv}\n")) {
                            Ok(()) => out += &format!("，已存为 {}", path.display()),
                            Err(e) => out += &format!("，保存失败：{e}"),
                        }
                    }
                }
                if out.len() < BUDGET {
                    let room = BUDGET - out.len();
                    let shown: String = csv.chars().take(room).collect();
                    out += &format!("\n{shown}");
                    if shown.len() < csv.len() {
                        out += "\n……（太长已截断；save=true 存成 CSV 文件拿完整数据）";
                    }
                }
            }
        }
        "links" => {
            out += &format!("找到 {} 个链接：", items.len());
            for l in &items {
                let line = format!("\n{} ⟨{}⟩", l[0].as_str().unwrap_or_default(), l[1].as_str().unwrap_or_default());
                if out.len() + line.len() > BUDGET {
                    out += "\n……（太多已截断，用 query 缩小范围）";
                    break;
                }
                out += &line;
            }
        }
        _ => {
            out += &format!("找到 {} 个列表：", items.len());
            for (i, l) in items.iter().enumerate() {
                let body: Vec<&str> = l.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let block = format!("\n\n[列表 {}]\n- {}", i + 1, body.join("\n- "));
                if out.len() + block.len() > BUDGET {
                    out += "\n……（太长已截断，用 query 缩小范围）";
                    break;
                }
                out += &block;
            }
        }
    }
    (true, out)
}

fn csv_cell(c: &str) -> String {
    if c.contains([',', '"', '\n', '\r']) { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.to_string() }
}

#[cfg(test)]
mod extract_tests {
    #[test]
    fn tables_become_csv() {
        let v = serde_json::json!([{"caption": "成绩", "rows": [["姓名", "分数"], ["张三, 李四", "9\"5"]]}]);
        let (ok, s) = super::format_extract("tables", &v, false);
        assert!(ok);
        assert!(s.contains("「成绩」 2 行 × 2 列"), "{s}");
        assert!(s.contains("姓名,分数\n\"张三, 李四\",\"9\"\"5\""), "{s}");
        assert!(!super::format_extract("links", &serde_json::json!([]), false).0);
    }
}

#[cfg(test)]
mod new_tools_live {
    use super::*;

    /// Serves one page (with a table, a file input and a delayed message) on a free port.
    fn serve() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if req.starts_with("GET /two") {
                    "<html><head><title>第二页</title></head><body><p>second page</p></body></html>".to_string()
                } else {
                    r#"<html><head><title>测试页</title></head><body>
<table><caption>成绩</caption><tr><th>姓名</th><th>分数</th></tr><tr><td>张三</td><td>95</td></tr><tr><td>李四, Jr</td><td>88</td></tr></table>
<ul><li>甲</li><li>乙</li><li>丙</li></ul>
<a href="/two">第二页</a>
<label>附件 <input type="file" id="f" multiple></label>
<div id="msg"></div>
<script>setTimeout(() => document.getElementById('msg').textContent = '加载完成', 1500)</script>
</body></html>"#.to_string()
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        port
    }

    #[test]
    #[ignore]
    fn cdp_select_live() {
        let root = std::env::temp_dir().join(format!("fairy-select-{}", std::process::id()));
        let stop = AtomicBool::new(false);
        let mut s = CdpSession::launch(&root.join("profile"), &stop).unwrap();
        s.open_url(&format!("http://127.0.0.1:{}/", serve()), &stop).unwrap();
        s.eval_value(r#"document.body.innerHTML = `<select aria-label="Color" onchange="window.changes++">
            <option value="">Choose</option><option value="b">Blue</option>
            <option disabled>Gray</option><option>Red</option><option>Red</option></select>`;
            window.changes = 0"#).unwrap();
        let page = s.observe(1, Some("Color")).unwrap();
        let el = &page.elements[0];
        assert!(el.label.contains("Blue") && !el.label.contains("Gray"));
        for bad in ["Gray", "Red", "Missing"] {
            assert!(s.ax_set_value(1, el.id, bad).is_err());
        }
        s.ax_set_value(1, el.id, "Blue").unwrap();
        s.ax_set_value(1, el.id, "b").unwrap();
        assert_eq!(s.eval_value("window.changes").unwrap(), 1);
        assert_eq!(s.eval_value("document.querySelector('select').value").unwrap(), "b");
        drop(s);
        let _ = std::fs::remove_dir_all(root);
    }

    /// `cargo test --lib cdp_new_tools_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cdp_new_tools_live() {
        let port = serve();
        let root = std::env::temp_dir().join(format!("fairy-cdp-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stop = AtomicBool::new(false);
        let mut s = CdpSession::launch(&root.join("profile"), &stop).expect("launch");
        let base = format!("http://127.0.0.1:{port}");
        s.open_url(&format!("{base}/"), &stop).unwrap();

        // wait_for: the message shows up after 1.5 s.
        assert!(!s.has_text("加载完成").unwrap());
        let t = Instant::now();
        while !s.has_text("加载 完成").unwrap() {
            assert!(t.elapsed() < Duration::from_secs(5), "text never appeared");
            std::thread::sleep(Duration::from_millis(200));
        }
        println!("wait_for ok after {:?}", t.elapsed());

        let tables = s.extract("tables", None).unwrap();
        let (ok, text) = format_extract("tables", &tables, true);
        println!("{text}");
        assert!(ok && text.contains("姓名,分数") && text.contains("\"李四, Jr\",88") && text.contains(".csv"));
        let saved = text.split("已存为 ").nth(1).and_then(|r| r.lines().next()).unwrap().trim().to_string();
        std::fs::remove_file(&saved).expect("the CSV was written");
        let links = format_extract("links", &s.extract("links", Some("第二")).unwrap(), false).1;
        println!("{links}");
        assert!(links.contains("/two"));
        let lists = format_extract("lists", &s.extract("lists", None).unwrap(), false).1;
        assert!(lists.contains("- 乙"), "{lists}");

        let file = root.join("附件.txt");
        std::fs::write(&file, "hello").unwrap();
        let out = s.upload_file(0, None, &[file.to_string_lossy().to_string()]).unwrap();
        println!("{out}");
        assert!(out.contains("附件.txt"));

        let out = s.tabs("new", None, Some(&format!("{base}/two")), &stop).unwrap();
        println!("{out}");
        assert!(out.contains("（当前）") && s.has_text("second page").unwrap());
        let list = s.page_targets().unwrap();
        assert_eq!(list.len(), 2);
        let first = list.iter().position(|t| t.2.ends_with(':') || !t.2.ends_with("/two")).unwrap();
        s.tabs("switch", Some(first), None, &stop).unwrap();
        assert!(s.has_text("加载完成").unwrap(), "switched back to the first page");
        let out = s.tabs("close", None, None, &stop).unwrap();
        println!("{out}");
        assert!(s.has_text("second page").unwrap(), "closing the current tab moves to the other");
        assert!(s.tabs("close", None, None, &stop).is_err(), "the last tab stays");
        s.open_url(&format!("{base}/"), &stop).unwrap();
        println!("{}", s.tabs("back", None, None, &stop).unwrap());
        assert!(s.has_text("second page").unwrap());
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}
