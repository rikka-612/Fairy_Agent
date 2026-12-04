//! First run and settings, with as little for the user to do as possible.
//!
//! - First run (no API key): a small welcome window with the eye asks for the DeepSeek
//!   API key and nothing else. The key is checked against the API, and everything else is
//!   worked out automatically: direct connection or the system proxy, which models the
//!   account offers, the agent runtime shipped with the app, a global hotkey that is
//!   actually free. Then the app restarts into its normal state and Fairy says hello.
//! - There is no settings screen. Later changes go through Fairy (`get_settings`,
//!   `update_settings`, and `api_key_setup`, which shows a key form in the chat so the
//!   key never goes through the model). Settings take effect after an automatic restart,
//!   once no task is running.

use crate::config::Config;
use crate::App;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Written when a key was just set up: the next start greets the user (once).
const WELCOME_MARKER: &str = "welcome-pending";

/// Tried in order when the configured hotkey is taken by another app.
pub const FALLBACK_HOTKEYS: &[&str] = &["Alt+Space", "Ctrl+Alt+Space", "Ctrl+Shift+Space", "Alt+Shift+F"];

/// The hotkeys that actually got registered this run (for the greeting).
static ACTIVE_HOTKEYS: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));

pub fn set_active_hotkeys(hotkey: &str, main_hotkey: &str) {
    *ACTIVE_HOTKEYS.lock().unwrap() = (hotkey.to_string(), main_hotkey.to_string());
}

fn config_dir(app: &AppHandle) -> PathBuf {
    app.path().app_config_dir().unwrap_or_default()
}

/// The agent runtime shipped inside the app (bundle resource `runtime/`), if present.
fn bundled_runtime(app: &AppHandle) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "deepseek-harness-sdk-runtime-win-x64.exe"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "deepseek-harness-sdk-runtime-darwin-arm64"
    } else if cfg!(target_os = "macos") {
        "deepseek-harness-sdk-runtime-darwin-x64"
    } else {
        return None;
    };
    let p = app.path().resource_dir().ok()?.join("runtime").join(name);
    p.is_file().then_some(p)
}

/// Settings that can be derived instead of asked for, fixed up on every start (an app
/// update moves the bundled runtime, a hand-edited path may have gone stale).
pub fn auto_configure(app: &AppHandle, cfg: &mut Config) {
    // Files from before auto review hold the old default "ask" (nobody chose it): move
    // them to "smart" once.
    if cfg.approvals_v < 2 {
        if cfg.approvals == "ask" {
            cfg.approvals = "smart".into();
        }
        cfg.approvals_v = 2;
        let _ = cfg.save(&config_dir(app));
        crate::log!("onboard: approvals -> {}", cfg.approvals);
    }
    let current = cfg.dsh_runtime.trim().to_string();
    if !current.is_empty() && Path::new(&current).is_file() {
        return;
    }
    let Some(bundled) = bundled_runtime(app) else { return };
    let b = bundled.to_string_lossy().into_owned();
    if b == current {
        return;
    }
    crate::log!("onboard: agent runtime -> {b}");
    cfg.dsh_runtime = b;
    if let Err(e) = cfg.save(&config_dir(app)) {
        crate::log!("onboard: saving config failed: {e}");
    }
}

/// Persist a hotkey that had to replace the configured one (it was taken).
pub fn remember_hotkey(app: &AppHandle, hotkey: &str) {
    let dir = config_dir(app);
    let mut cfg = Config::load(&dir);
    if cfg.hotkey != hotkey {
        cfg.hotkey = hotkey.to_string();
        let _ = cfg.save(&dir);
    }
}

/// Show the first-run window (or bring it back to the front).
pub fn show_welcome(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("welcome") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let a = crate::uiscale::applied();
    let built = WebviewWindowBuilder::new(app, "welcome", WebviewUrl::App("index.html".into()))
        .title("Fairy")
        .inner_size(440.0 * a, 560.0 * a)
        .resizable(false)
        .maximizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .center()
        .focused(true)
        .build();
    match built {
        Ok(w) => crate::uiscale::apply_zoom_to(&w),
        Err(e) => crate::log!("onboard: welcome window failed: {e}"),
    }
}

/// The user closed the welcome window: without a key nothing can work, so quit.
#[tauri::command]
pub fn welcome_close(app: AppHandle) {
    if app.state::<App>().cfg.api_key.trim().is_empty() {
        app.exit(0);
    } else if let Some(w) = app.get_webview_window("welcome") {
        let _ = w.close();
    }
}

/// After the restart that followed a fresh key: say hello and open the main conversation.
pub fn greet_if_new(app: &AppHandle) {
    let marker = config_dir(app).join(WELCOME_MARKER);
    if !marker.exists() {
        return;
    }
    let _ = std::fs::remove_file(&marker);
    let (hotkey, main_hotkey) = ACTIVE_HOTKEYS.lock().unwrap().clone();
    let mut text = String::from("你好，我是 Fairy，已经准备好了。\n\n");
    if !hotkey.is_empty() {
        text += &format!("- 任何时候按 **{hotkey}** 叫我出来，问当前屏幕上的东西或者随手交代件事。\n");
    }
    if !main_hotkey.is_empty() {
        text += &format!("- 按 **{main_hotkey}** 直接打开这里，和我接着聊。\n");
    }
    text += "- 需要动手的活（整理文件、查资料、操作软件），我会派助手在后台做，做完告诉你。\n\n\
想改什么（快捷键、开机自启、要不要我主动提醒、换 API Key……）直接跟我说就行。";
    let st = app.state::<App>();
    st.fairy.say(&text);
    crate::fairy::main_changed(app);
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1200));
        let h2 = h.clone();
        let _ = h.run_on_main_thread(move || crate::show_main(&h2));
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyCheck {
    ok: bool,
    error: Option<String>,
    /// Works, but the user should know (e.g. no balance left).
    warning: Option<String>,
    /// The hotkey to tell the user about.
    hotkey: String,
}

enum Probe {
    Ok(Vec<String>),
    BadKey,
    Network(String),
    Other(String),
}

async fn probe(base: &str, key: &str, proxy: bool) -> (Probe, Option<reqwest::Client>) {
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(12)).connect_timeout(Duration::from_secs(6));
    if !proxy {
        b = b.no_proxy();
    }
    let Ok(http) = b.build() else { return (Probe::Other("网络组件初始化失败".into()), None) };
    let res = http.get(format!("{base}/models")).bearer_auth(key).send().await;
    let p = match res {
        Err(e) => Probe::Network(e.to_string()),
        Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => Probe::BadKey,
        Ok(r) if !r.status().is_success() => Probe::Other(format!("DeepSeek 返回了 {}", r.status())),
        Ok(r) => {
            let v: Value = r.json().await.unwrap_or_default();
            let ids = v["data"]
                .as_array()
                .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            Probe::Ok(ids)
        }
    };
    (p, Some(http))
}

/// Keep `current` when the account offers it, else the first offered model matching one
/// of `prefer`, else the first offered one.
fn pick_model(current: &str, ids: &[String], prefer: &[&str]) -> String {
    if ids.is_empty() || ids.iter().any(|i| i == current) {
        return current.to_string();
    }
    prefer
        .iter()
        .find_map(|p| ids.iter().find(|i| i.contains(p)))
        .or_else(|| ids.first())
        .cloned()
        .unwrap_or_else(|| current.to_string())
}

/// Check an API key and, if it works, configure everything around it. The caller then
/// restarts the app (`setup_finish`).
#[tauri::command]
pub async fn setup_api_key(app: AppHandle, key: String, msg_id: Option<String>) -> KeyCheck {
    let fail = |e: &str| KeyCheck { ok: false, error: Some(e.to_string()), warning: None, hotkey: String::new() };
    let key = key.trim().trim_start_matches("Bearer ").trim().to_string();
    if key.is_empty() {
        return fail("请先粘贴 API Key");
    }
    if key.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return fail("API Key 里有空格或中文字符，请重新复制一次");
    }
    let dir = config_dir(&app);
    let mut cfg = Config::load(&dir);
    let first_run = cfg.api_key.trim().is_empty();
    let base = cfg.base_url.trim_end_matches('/').to_string();

    // Direct first (faster); the system proxy only if direct cannot get through.
    let (mut result, mut http) = probe(&base, &key, false).await;
    let mut use_proxy = false;
    if let Probe::Network(direct_err) = &result {
        crate::log!("onboard: direct check failed ({direct_err}), trying the system proxy");
        let (r2, h2) = probe(&base, &key, true).await;
        if !matches!(r2, Probe::Network(_)) {
            use_proxy = true;
            result = r2;
            http = h2;
        }
    }
    let ids = match result {
        Probe::Ok(ids) => ids,
        Probe::BadKey => return fail("这个 API Key 不能用：请确认复制完整，并且没有在 DeepSeek 开放平台删除它"),
        Probe::Network(e) => {
            crate::log!("onboard: network: {e}");
            return fail("连不上 DeepSeek：请检查网络（如果平时上网要开代理，先打开代理再试）");
        }
        Probe::Other(e) => return fail(&format!("暂时无法验证：{e}，请稍后再试")),
    };
    crate::log!("onboard: key ok, models {ids:?}, proxy {use_proxy}");

    let mut warning = None;
    if let Some(http) = http {
        if let Ok(r) = http.get(format!("{base}/user/balance")).bearer_auth(&key).send().await {
            if let Ok(v) = r.json::<Value>().await {
                if v["is_available"].as_bool() == Some(false) {
                    warning = Some("Key 有效，但账户余额不足：充值后 Fairy 才能回答。".to_string());
                }
            }
        }
    }

    cfg.api_key = key;
    cfg.use_proxy = use_proxy;
    cfg.model = pick_model(&cfg.model, &ids, &["flash", "chat"]);
    cfg.agent_model = pick_model(&cfg.agent_model, &ids, &["flash", "chat"]);
    cfg.deep_model = pick_model(&cfg.deep_model, &ids, &["flash", "pro", "chat"]);
    if let Err(e) = cfg.save(&dir) {
        return fail(&format!("保存设置失败：{e}"));
    }
    auto_configure(&app, &mut cfg);
    if first_run {
        let _ = std::fs::write(dir.join(WELCOME_MARKER), b"");
    }
    // Asked for in the chat: that form is done (it must not come back after the restart).
    if let Some(id) = msg_id.filter(|id| !id.is_empty()) {
        if let Some(st) = app.try_state::<App>() {
            st.fairy.set_form(&id, "apikey_done");
        }
    }
    let hotkey = {
        let (h, _) = ACTIVE_HOTKEYS.lock().unwrap().clone();
        if h.is_empty() { cfg.hotkey.clone() } else { h }
    };
    KeyCheck { ok: true, error: None, warning, hotkey }
}

/// Restart into the configured app (after `setup_api_key`).
#[tauri::command]
pub fn setup_finish(app: AppHandle) {
    crate::log!("onboard: restarting with the new settings");
    app.restart();
}

// ---- Settings through Fairy ----------------------------------------------------------

pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "get_settings",
            "description": "查看 Fairy 当前的设置（快捷键、开机自启、主动提醒、桌面陪伴、模型等）。用户问到设置或想改设置前先看一眼。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "update_settings",
            "description": "按用户的要求修改设置，只传要改的项。保存后应用会在没有任务进行时自动重启生效（几秒钟）。API Key 不在这里改，用 api_key_setup。",
            "parameters": {"type": "object", "properties": {
                "hotkey": {"type": "string", "description": "叫出 Fairy 的全局快捷键，如 Alt+Space、Ctrl+Alt+Space、Ctrl+Shift+K"},
                "main_hotkey": {"type": "string", "description": "直接打开主对话的快捷键；空字符串表示不要"},
                "autostart": {"type": "boolean", "description": "开机自动启动"},
                "presence": {"type": "string", "enum": ["always", "when_busy", "summon"], "description": "屏幕边缘的眼睛：always 一直在；when_busy 有任务或有结果没看时在（默认）；summon 只在需要你确认时出现"},
                "approvals": {"type": "string", "enum": ["smart", "ask", "auto"], "description": "后台助手要越出工作目录操作时：smart 常规操作由 Fairy 审查后直接放行，删除/改系统/装软件/外发数据等才问用户（默认）；ask 每次都问；auto 全部直接允许。Computer Use 始终要用户点确认，不受影响"},
                "proactive_per_day": {"type": "integer", "description": "Fairy 每天最多主动提起几件事（0 = 不主动）"},
                "companion": {"type": "boolean", "description": "桌面陪伴：了解用户最近在用什么软件、全屏/开会时不打扰、偶尔在屏幕边缘轻声提示"},
                "companion_whispers_per_day": {"type": "integer", "description": "屏幕边缘轻提示每天最多几次（0 = 不要）"},
                "companion_dwell_capture": {"type": "boolean", "description": "在一个界面停留 3 分钟以上时截一张图让模型总结一句（图不保存）"},
                "model": {"type": "string", "description": "日常对话用的模型"},
                "deep_model": {"type": "string", "description": "深度模式用的模型"},
                "agent_model": {"type": "string", "description": "后台助手用的模型"},
                "use_proxy": {"type": "boolean", "description": "访问 DeepSeek 时走系统代理"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "api_key_setup",
            "description": "用户要更换 DeepSeek API Key 时调用：会在你这条回复下面显示一个填写框，用户在框里粘贴新 Key。不要让用户把 Key 发在聊天里。",
            "parameters": {"type": "object", "properties": {}}
        }}),
    ]
}

/// Settings tools only in turns the user started themself (never in a turn about mail
/// or a task's report, whose text someone else wrote).
pub const USER_ONLY: &[&str] = &["update_settings", "api_key_setup"];

fn mask(key: &str) -> String {
    let n = key.chars().count();
    if n <= 8 {
        "（已设置）".into()
    } else {
        format!("{}…{}", key.chars().take(3).collect::<String>(), key.chars().skip(n - 4).collect::<String>())
    }
}

pub fn run_tool(app: &AppHandle, name: &str, args: &Value) -> String {
    let dir = config_dir(app);
    match name {
        "get_settings" => {
            let c = Config::load(&dir);
            let (hotkey, main_hotkey) = ACTIVE_HOTKEYS.lock().unwrap().clone();
            json!({
                "hotkey": if hotkey.is_empty() { c.hotkey.clone() } else { hotkey },
                "main_hotkey": if main_hotkey.is_empty() { c.main_hotkey.clone() } else { main_hotkey },
                "autostart": c.autostart,
                "presence": c.presence,
                "approvals": c.approvals,
                "proactive_per_day": c.proactive_per_day,
                "companion": c.companion,
                "companion_whispers_per_day": c.companion_whispers_per_day,
                "companion_dwell_capture": c.companion_dwell_capture,
                "model": c.model,
                "deep_model": c.deep_model,
                "agent_model": c.agent_model,
                "use_proxy": c.use_proxy,
                "api_key": mask(&c.api_key),
                "agent_runtime": if c.dsh_runtime.trim().is_empty() { "未安装" } else { "已就绪" },
            })
            .to_string()
        }
        "update_settings" => match apply(&dir, args) {
            Ok(changed) if changed.is_empty() => "没有要改的项。".into(),
            Ok(changed) => {
                let busy = restart_when_idle(app);
                format!(
                    "已保存：{}。{}请用一句话告诉用户改了什么，并说会自动重启一下（几秒钟，对话和任务都不会丢）。",
                    changed.join("、"),
                    if busy { "现在有任务在进行，会等它们做完再重启。" } else { "几秒后自动重启生效。" }
                )
            }
            Err(e) => format!("没有保存：{e}"),
        },
        "api_key_setup" => "填写框已经显示在你这条回复下面。请用户把新的 API Key 粘贴到框里，不要发在聊天里。".into(),
        _ => format!("工具 {name} 不可用。"),
    }
}

/// Validate and write the requested changes; returns what changed (for the reply).
fn apply(dir: &Path, args: &Value) -> Result<Vec<String>, String> {
    let mut c = Config::load(dir);
    let mut changed = Vec::new();
    let s = |k: &str| args.get(k).and_then(Value::as_str).map(|v| v.trim().to_string());
    let b = |k: &str| args.get(k).and_then(Value::as_bool);
    let n = |k: &str| args.get(k).and_then(Value::as_u64);
    let check_hotkey = |h: &str| {
        h.parse::<tauri_plugin_global_shortcut::Shortcut>()
            .map(|_| ())
            .map_err(|_| format!("「{h}」不是有效的快捷键，写法如 Alt+Space、Ctrl+Shift+K"))
    };
    if let Some(h) = s("hotkey").filter(|h| !h.is_empty() && *h != c.hotkey) {
        check_hotkey(&h)?;
        c.hotkey = h;
        changed.push(format!("快捷键改为 {}", c.hotkey));
    }
    if let Some(h) = s("main_hotkey").filter(|h| *h != c.main_hotkey) {
        if !h.is_empty() {
            check_hotkey(&h)?;
        }
        changed.push(if h.is_empty() { "不再使用主对话快捷键".into() } else { format!("主对话快捷键改为 {h}") });
        c.main_hotkey = h;
    }
    if let Some(v) = b("autostart").filter(|v| *v != c.autostart) {
        c.autostart = v;
        changed.push(if v { "开机自启".into() } else { "不再开机自启".into() });
    }
    if let Some(v) = s("presence").filter(|v| *v != c.presence) {
        if !["always", "when_busy", "summon"].contains(&v.as_str()) {
            return Err(format!("presence 只能是 always / when_busy / summon，不能是「{v}」"));
        }
        changed.push(format!("边缘眼睛模式改为 {v}"));
        c.presence = v;
    }
    if let Some(v) = s("approvals").filter(|v| *v != c.approvals) {
        if !["smart", "ask", "auto"].contains(&v.as_str()) {
            return Err(format!("approvals 只能是 smart / ask / auto，不能是「{v}」"));
        }
        changed.push(match v.as_str() {
            "auto" => "助手越出工作目录时不再询问".into(),
            "ask" => "助手越出工作目录时每次都问你".into(),
            _ => "常规操作由 Fairy 审查放行，有风险的才问你".into(),
        });
        c.approvals = v;
    }
    if let Some(v) = n("proactive_per_day").map(|v| v.min(20) as u32).filter(|v| *v != c.proactive_per_day) {
        c.proactive_per_day = v;
        changed.push(format!("每天主动提起最多 {v} 件"));
    }
    if let Some(v) = b("companion").filter(|v| *v != c.companion) {
        c.companion = v;
        changed.push(if v { "打开桌面陪伴".into() } else { "关闭桌面陪伴".into() });
    }
    if let Some(v) = n("companion_whispers_per_day").map(|v| v.min(30) as u32).filter(|v| *v != c.companion_whispers_per_day) {
        c.companion_whispers_per_day = v;
        changed.push(format!("边缘轻提示每天最多 {v} 次"));
    }
    if let Some(v) = b("companion_dwell_capture").filter(|v| *v != c.companion_dwell_capture) {
        c.companion_dwell_capture = v;
        changed.push(if v { "打开停留截图摘要".into() } else { "关闭停留截图摘要".into() });
    }
    for (k, label) in [("model", "日常模型"), ("deep_model", "深度模型"), ("agent_model", "助手模型")] {
        if let Some(v) = s(k).filter(|v| !v.is_empty()) {
            let slot = match k {
                "model" => &mut c.model,
                "deep_model" => &mut c.deep_model,
                _ => &mut c.agent_model,
            };
            if *slot != v {
                changed.push(format!("{label}改为 {v}"));
                *slot = v;
            }
        }
    }
    if let Some(v) = b("use_proxy").filter(|v| *v != c.use_proxy) {
        c.use_proxy = v;
        changed.push(if v { "访问 DeepSeek 走系统代理".into() } else { "访问 DeepSeek 直连".into() });
    }
    if !changed.is_empty() {
        c.save(dir).map_err(|e| format!("写入设置失败：{e}"))?;
    }
    Ok(changed)
}

static RESTART_PENDING: AtomicBool = AtomicBool::new(false);

/// Restart to apply saved settings, once no task is running (a restart would interrupt
/// it). Returns whether it has to wait for tasks.
pub fn restart_when_idle(app: &AppHandle) -> bool {
    let busy = app.state::<App>().tasks.active_count() > 0;
    if RESTART_PENDING.swap(true, Ordering::SeqCst) {
        return busy;
    }
    let h = app.clone();
    std::thread::spawn(move || {
        // Let Fairy's reply finish and be saved first.
        std::thread::sleep(Duration::from_secs(5));
        while h.state::<App>().tasks.active_count() > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        crate::log!("onboard: restarting to apply settings");
        h.restart();
    });
    busy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_offered_models_and_replaces_missing_ones() {
        let ids = vec!["deepseek-flash".to_string(), "deepseek-v4-pro".to_string()];
        assert_eq!(pick_model("deepseek-flash", &ids, &["flash"]), "deepseek-flash");
        assert_eq!(pick_model("deepseek-chat", &ids, &["flash", "chat"]), "deepseek-flash");
        assert_eq!(pick_model("deepseek-reasoner", &ids, &["pro"]), "deepseek-v4-pro");
        assert_eq!(pick_model("x", &[], &["flash"]), "x");
    }

    #[test]
    fn settings_are_validated_and_only_changes_are_written() {
        let dir = std::env::temp_dir().join(format!("rikka-onboard-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Config::default().save(&dir).unwrap();
        assert!(apply(&dir, &json!({"hotkey": "Alt+Space"})).unwrap().is_empty());
        assert!(apply(&dir, &json!({"hotkey": "not a key!!"})).is_err());
        assert!(apply(&dir, &json!({"presence": "sometimes"})).is_err());
        let ch = apply(&dir, &json!({"hotkey": "Ctrl+Shift+K", "autostart": false, "main_hotkey": ""})).unwrap();
        assert_eq!(ch.len(), 3);
        let c = Config::load(&dir);
        assert_eq!(c.hotkey, "Ctrl+Shift+K");
        assert!(!c.autostart && c.main_hotkey.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn masks_the_key() {
        assert_eq!(mask("sk-1234567890abcd"), "sk-…abcd");
        assert_eq!(mask(""), "（已设置）");
    }
}
