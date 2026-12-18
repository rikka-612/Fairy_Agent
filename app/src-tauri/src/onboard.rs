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

use crate::config::{Config, ProviderAccount, MAX_PROACTIVE_PER_DAY, PROACTIVE_GAP_SECS};
use crate::App;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Written when a key was just set up: the next start greets the user (once).
const WELCOME_MARKER: &str = "welcome-pending";
const DEEPSEEK_BASE: &str = "https://api.deepseek.com";

/// Tried in order when the configured hotkey is taken by another app.
pub const FALLBACK_HOTKEYS: &[&str] = &["Alt+Space", "Ctrl+Alt+Space", "Ctrl+Shift+Space", "Alt+Shift+F"];

/// The hotkeys that actually got registered this run (for the greeting).
static ACTIVE_HOTKEYS: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));

// Serialize config updates so a key probe finishing later cannot overwrite another slot.
pub(crate) static CONFIG_UPDATE: Mutex<()> = Mutex::new(());

pub fn set_active_hotkeys(hotkey: &str, main_hotkey: &str) {
    *ACTIVE_HOTKEYS.lock().unwrap() = (hotkey.to_string(), main_hotkey.to_string());
}

fn config_dir(app: &AppHandle) -> PathBuf {
    app.path().app_config_dir().unwrap_or_default()
}

/// Settings that can be derived instead of asked for, fixed up on every start.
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
}

/// Persist a hotkey that had to replace the configured one (it was taken).
pub fn remember_hotkey(app: &AppHandle, hotkey: &str) {
    let dir = config_dir(app);
    let _update = CONFIG_UPDATE.lock().unwrap();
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
        .inner_size(760.0 * a, 620.0 * a)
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

/// The user closed the welcome window: without a key or a ChatGPT sign-in nothing can work, so quit.
#[tauri::command]
pub fn welcome_close(app: AppHandle) {
    if !app.state::<App>().is_configured() {
        app.exit(0);
    } else if let Some(w) = app.get_webview_window("welcome") {
        let _ = w.close();
    }
}

/// Build Fairy's first-open self-introduction for the main conversation.
pub fn intro_text() -> String {
    let (hotkey, main_hotkey) = ACTIVE_HOTKEYS.lock().unwrap().clone();
    let mut text = String::from("你好，我是 Fairy，住在你桌面上的 AI 助手，很高兴认识你。\n\n");
    if !hotkey.is_empty() {
        text += &format!("- **随时叫我**：按 **{hotkey}** 就能呼出我，问当前屏幕上的东西，或者随手交代一件事。\n");
    }
    if !main_hotkey.is_empty() {
        text += &format!("- **回到主对话**：按 **{main_hotkey}** 直接打开这里，和我继续聊。\n");
    }
    text += "- **连接邮箱**：支持接入你的邮箱（QQ / 163 / Gmail / iCloud 等 IMAP 邮箱），我可以帮你留意重要新邮件、自动把会议邀请和截止时间加进日程提醒。想接的话直接跟我说「帮我接邮箱」就行。\n\
- **连接个人微信**：想在手机上随时和我对话、派活或收任务完成提醒，直接说「帮我连微信」，用个人微信扫个码就能绑上。\n\
- **动手办事**：整理文件、查资料、后台浏览网页或操作软件这些活，我会派助手在后台做，做完告诉你。\n\
- **顺手留意新动态**：平时聊到喜欢的演出、展览、游戏或作品，我会在后台帮你盯着，有好消息主动告诉你。\n\n\
想改什么设置（快捷键、开机自启、主动提醒频率、换 API Key……）也直接跟我说就好。";
    text
}

/// Ensure Fairy introduces herself the first time the user opens an empty main conversation.
pub fn ensure_intro(app: &AppHandle) {
    let st = app.state::<App>();
    if !st.is_configured() || st.fairy.has_visible_messages() {
        return;
    }
    st.fairy.say_intro_if_empty(&intro_text());
}

/// After the restart that followed a fresh key: open the compact eye + input bar.
pub fn greet_if_new(app: &AppHandle) {
    let marker = config_dir(app).join(WELCOME_MARKER);
    if !marker.exists() {
        return;
    }
    let _ = std::fs::remove_file(&marker);
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        let h2 = h.clone();
        let _ = h.run_on_main_thread(move || crate::summon(&h2, None, false));
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyCheck {
    ok: bool,
    has_search: bool,
    error: Option<String>,
    /// Works, but the user should know (e.g. no balance left).
    warning: Option<String>,
    /// The hotkey to tell the user about.
    hotkey: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchKeyCheck {
    ok: bool,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeKeyProbe {
    ok: bool,
    error: Option<String>,
    warning: Option<String>,
    provider: String,
    base_url: String,
    use_proxy: bool,
    has_search: bool,
    models: Vec<String>,
    default_model: String,
    efforts: Vec<String>,
    default_effort: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeSlotConfig {
    pub api_key: String,
    pub provider: String,
    pub base_url: String,
    pub use_proxy: bool,
    pub model: String,
    pub effort: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeEnv {
    pub codex_available: bool,
    pub codex_proxy: Option<String>,
}

#[tauri::command]
pub fn welcome_env() -> WelcomeEnv {
    let cfg = Config::default();
    WelcomeEnv {
        codex_available: crate::dsh::find_codex_bin().is_some(),
        codex_proxy: crate::dsh::resolve_codex_proxy(&cfg),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeConfigInput {
    pub deep: Option<WelcomeSlotConfig>,
    pub agent: Option<WelcomeSlotConfig>,
    pub fast: Option<WelcomeSlotConfig>,
    pub search_key: Option<String>,
    pub chatgpt_model: Option<String>,
    pub chatgpt_fast_model: Option<String>,
    /// Codex tasks and short chats on the plan; empty: Codex's own default.
    pub chatgpt_codex_model: Option<String>,
    /// Codex tasks' thinking effort on the plan ("" = Codex's default).
    pub chatgpt_codex_effort: Option<String>,
}

enum Probe {
    Ok(Vec<String>),
    BadKey,
    Network(String),
    Other(String),
}

async fn probe(base: &str, key: &str, proxy: bool) -> (Probe, Option<reqwest::Client>) {
    let mut b = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(6))
        .user_agent(crate::llm::USER_AGENT);
    if !proxy {
        b = b.no_proxy();
    }
    let Ok(http) = b.build() else { return (Probe::Other("网络组件初始化失败".into()), None) };
    // OpenRouter's /models endpoint is public and returns 200 for any key, so verify
    // authentication against /auth/key first.
    if base.contains("openrouter.ai") {
        match http.get(format!("{base}/auth/key")).bearer_auth(key).send().await {
            Err(e) => return (Probe::Network(e.to_string()), Some(http)),
            Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => return (Probe::BadKey, Some(http)),
            Ok(r) if !r.status().is_success() => return (Probe::Other(format!("OpenRouter 返回了 {}", r.status())), Some(http)),
            Ok(_) => {}
        }
    }
    let res = http.get(format!("{base}/models")).bearer_auth(key).send().await;
    let p = match res {
        Err(e) => Probe::Network(e.to_string()),
        Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => Probe::BadKey,
        Ok(r) if !r.status().is_success() => Probe::Other(format!("服务返回了 {}", r.status())),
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
#[derive(Clone, Copy)]
struct ProviderSpec {
    id: &'static str,
    base_url: &'static str,
    fast: &'static [&'static str],
    deep: &'static [&'static str],
    has_search: bool,
}

const PROVIDERS: &[ProviderSpec] = &[
    ProviderSpec { id: "deepseek-official", base_url: DEEPSEEK_BASE, fast: &["deepseek-flash", "deepseek-chat", "flash", "chat"], deep: &["deepseek-flash", "deepseek-reasoner", "deepseek-pro", "flash", "chat"], has_search: true },
    ProviderSpec { id: "google", base_url: "https://generativelanguage.googleapis.com/v1beta/openai", fast: &["gemini-4-hydrogen", "gemini-4-neon", "gemini-3.8-flash", "flash"], deep: &["gemini-4-neon", "gemini-4-carbon", "pro", "flash"], has_search: false },
    ProviderSpec { id: "openai", base_url: "https://api.openai.com/v1", fast: &["gpt-luna", "gpt-5-mini", "gpt-4.1-mini", "mini"], deep: &["gpt-6.2-astra", "gpt-6.1-sol", "gpt-sol", "gpt-5", "o3"], has_search: false },
    ProviderSpec { id: "openrouter", base_url: "https://openrouter.ai/api/v1", fast: &["deepseek/deepseek-flash", "google/gemini-4-hydrogen", "google/gemini-4-neon", "anthropic/claude-haiku-5.5", "openai/gpt-luna", "flash", "mini"], deep: &["google/gemini-4-neon", "anthropic/claude-fable-5.2", "anthropic/claude-opus-5.5", "openai/gpt-6.2-astra", "deepseek/deepseek-flash", "pro"], has_search: false },
    ProviderSpec { id: "dashscope", base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", fast: &["qwen3.8-flash", "qwen3.6-plus", "qwen-plus", "qwen-turbo", "qwen"], deep: &["qwen3.8-max", "qwen-max", "qwen3.8-flash", "qwen"], has_search: false },
    ProviderSpec { id: "zhipu", base_url: "https://open.bigmodel.cn/api/paas/v4", fast: &["glm-5.3-flash", "glm-5.4", "glm-5", "glm-4-flash", "glm"], deep: &["glm-5.4", "glm-5.3", "glm-5", "glm-4-plus", "glm"], has_search: false },
    // Kimi Code (the Kimi membership's coding plan): its own keys and gateway, apart from
    // the Moonshot open platform. Thinking can not be turned off on k3.1-pro.
    ProviderSpec { id: "kimi-code", base_url: "https://api.kimi.com/coding/v1", fast: &["kimi-for-coding", "k3.1-pro"], deep: &["k3.1-pro", "kimi-for-coding"], has_search: false },
    ProviderSpec { id: "kimi-code-intl", base_url: "https://api.kimi.ai/coding/v1", fast: &["kimi-for-coding", "k3.1-pro"], deep: &["k3.1-pro", "kimi-for-coding"], has_search: false },
    ProviderSpec { id: "moonshot", base_url: "https://api.moonshot.cn/v1", fast: &["kimi-k3", "kimi-k2.5", "kimi-k2", "moonshot"], deep: &["kimi-k3.1-pro", "kimi-k3", "kimi-k2.5", "moonshot"], has_search: false },
    ProviderSpec { id: "siliconflow", base_url: "https://api.siliconflow.cn/v1", fast: &["DeepSeek-V4", "DeepSeek-V3", "Qwen", "deepseek", "chat"], deep: &["DeepSeek-V4", "DeepSeek-R1", "DeepSeek-V3", "deepseek"], has_search: false },
    ProviderSpec { id: "groq", base_url: "https://api.groq.com/openai/v1", fast: &["llama-3.3-70b", "llama-3.1-8b", "llama"], deep: &["deepseek-r1", "llama-3.3-70b", "llama"], has_search: false },
    ProviderSpec { id: "xai", base_url: "https://api.x.ai/v1", fast: &["grok-4", "grok-3-mini", "grok"], deep: &["grok-4", "grok-3", "grok"], has_search: false },
    ProviderSpec { id: "mistral", base_url: "https://api.mistral.ai/v1", fast: &["mistral-small", "mistral-medium", "mistral"], deep: &["mistral-large", "magistral", "mistral"], has_search: false },
    ProviderSpec { id: "together", base_url: "https://api.together.xyz/v1", fast: &["DeepSeek-V4", "DeepSeek-V3", "Llama-3.3-70B", "Llama"], deep: &["DeepSeek-V4", "DeepSeek-R1", "DeepSeek-V3", "Llama"], has_search: false },
    ProviderSpec { id: "fireworks", base_url: "https://api.fireworks.ai/inference/v1", fast: &["deepseek-v4", "deepseek-v3", "llama-v3p3", "llama"], deep: &["deepseek-v4", "deepseek-r1", "deepseek-v3", "llama"], has_search: false },
    ProviderSpec { id: "cerebras", base_url: "https://api.cerebras.ai/v1", fast: &["llama-3.3-70b", "llama3.1-8b", "llama"], deep: &["llama-3.3-70b", "qwen", "llama"], has_search: false },
    ProviderSpec { id: "minimax", base_url: "https://api.minimax.chat/v1", fast: &["MiniMax-M", "MiniMax-Text-01", "MiniMax"], deep: &["MiniMax-M", "MiniMax-Text-01", "MiniMax"], has_search: false },
    ProviderSpec { id: "stepfun", base_url: "https://api.stepfun.com/v1", fast: &["step-2-mini", "step-1-8k", "step"], deep: &["step-2-16k", "step-r1", "step"], has_search: false },
    ProviderSpec { id: "yi", base_url: "https://api.lingyiwanwu.com/v1", fast: &["yi-lightning", "yi-large", "yi"], deep: &["yi-large", "yi-lightning", "yi"], has_search: false },
    ProviderSpec { id: "volcengine", base_url: "https://ark.cn-beijing.volces.com/api/v3", fast: &["doubao", "deepseek"], deep: &["deepseek", "doubao"], has_search: false },
];

/// Fast prefix / format hint so distinctive keys hit their exact provider first without extra requests.
fn hinted_provider(key: &str) -> Option<&'static ProviderSpec> {
    let find = |id: &str| PROVIDERS.iter().find(|p| p.id == id);
    if key.starts_with("sk-or-v1-") {
        return find("openrouter");
    }
    if key.starts_with("sk-kimi-") {
        return find("kimi-code");
    }
    if key.starts_with("AIza") || key.starts_with("AQ.") {
        return find("google");
    }
    if key.starts_with("gsk_") {
        return find("groq");
    }
    if key.starts_with("xai-") {
        return find("xai");
    }
    if key.starts_with("sk-proj-") {
        return find("openai");
    }
    if key.starts_with("fw_") {
        return find("fireworks");
    }
    if key.starts_with("csk-") {
        return find("cerebras");
    }
    if key.starts_with("tgp_v1_") {
        return find("together");
    }
    // Zhipu keys: 32 hex chars + '.' + suffix
    if let Some((left, right)) = key.split_once('.') {
        if left.len() == 32 && left.chars().all(|c| c.is_ascii_hexdigit()) && !right.is_empty() && right.chars().all(|c| c.is_ascii_alphanumeric()) {
            return find("zhipu");
        }
    }
    // Volcengine Ark keys: UUID v4 (8-4-4-4-12)
    let parts: Vec<&str> = key.split('-').collect();
    if parts.len() == 5 && [8, 4, 4, 4, 12].iter().enumerate().all(|(i, &n)| parts[i].len() == n && parts[i].chars().all(|c| c.is_ascii_hexdigit())) {
        return find("volcengine");
    }
    None
}

async fn probe_auto(base: &str, key: &str) -> (Probe, Option<reqwest::Client>, bool) {
    // Domestic models prefer direct connection; overseas models default to system proxy.
    let first_proxy = !crate::config::is_domestic_base_url(base);
    let (mut result, mut http) = probe(base, key, first_proxy).await;
    let mut use_proxy = first_proxy;
    if let Probe::Network(first_err) = &result {
        let next_proxy = !first_proxy;
        crate::log!(
            "onboard: {} check failed for {base} ({first_err}), trying {}",
            if first_proxy { "proxy" } else { "direct" },
            if next_proxy { "system proxy" } else { "direct connection" },
        );
        let (r2, h2) = probe(base, key, next_proxy).await;
        if !matches!(r2, Probe::Network(_)) {
            use_proxy = next_proxy;
            result = r2;
            http = h2;
        }
    }
    (result, http, use_proxy)
}

fn store_api_key(cfg: &mut Config, slot: &str, account: ProviderAccount, spec: Option<&ProviderSpec>, ids: &[String]) {
    let provider_id = spec.map_or("custom", |s| s.id);
    let fast_prefs = spec.map_or(&["flash", "chat", "gpt-4o"][..], |s| s.fast);
    let deep_prefs = spec.map_or(&["pro", "flash", "chat", "gpt-4o"][..], |s| s.deep);
    cfg.providers.insert(provider_id.into(), account.clone());

    match slot {
        "deep" => {
            cfg.deep_provider = provider_id.into();
            cfg.deep_model = pick_model("", ids, deep_prefs);
        }
        "fast" => {
            cfg.fast_provider = provider_id.into();
            cfg.model = pick_model("", ids, fast_prefs);
        }
        "agent" => {
            cfg.agent_provider = provider_id.into();
            cfg.agent_model = pick_model("", ids, deep_prefs);
        }
        _ => {
            if cfg.api_key.trim().is_empty() {
                cfg.fast_provider.clear();
                cfg.deep_provider.clear();
                cfg.agent_provider.clear();
            }
            cfg.api_key = account.api_key;
            cfg.base_url = account.base_url;
            cfg.provider = account.provider;
            cfg.use_proxy = account.use_proxy;
            if cfg.fast_provider.trim().is_empty() {
                cfg.model = pick_model(&cfg.model, ids, fast_prefs);
            }
            if cfg.deep_provider.trim().is_empty() {
                cfg.deep_model = pick_model(&cfg.deep_model, ids, deep_prefs);
            }
            if cfg.agent_provider.trim().is_empty() {
                cfg.agent_model = pick_model(&cfg.agent_model, ids, deep_prefs);
            }
        }
    }
}

#[tauri::command]
pub async fn setup_api_key(app: AppHandle, key: String, msg_id: Option<String>, slot: Option<String>) -> KeyCheck {
    let fail = |e: &str| KeyCheck { ok: false, has_search: false, error: Some(e.to_string()), warning: None, hotkey: String::new() };
    let slot = slot.as_deref().unwrap_or("primary");
    let primary = slot == "primary";
    if !matches!(slot, "primary" | "deep" | "fast" | "agent") {
        return fail("API Key 槽位必须是 primary、deep、fast 或 agent");
    }
    let key = key.trim().trim_start_matches("Bearer ").trim().to_string();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return fail("Invalid API key");
    }
    let dir = config_dir(&app);
    let cfg = Config::load(&dir);
    let first_run = cfg.api_key.trim().is_empty();
    let hint = hinted_provider(&key);
    let mut base = if primary {
        cfg.base_url.trim_end_matches('/').to_string()
    } else {
        hint.map_or(DEEPSEEK_BASE, |p| p.base_url).to_string()
    };
    let mut matched_spec = PROVIDERS.iter().find(|p| base == p.base_url || base.strip_prefix(p.base_url).is_some_and(|suffix| suffix.starts_with('/')));

    // A key that looks like a known provider's goes there first, even when replacing
    // the main key (a Kimi Code key after a DeepSeek one).
    let (mut result, mut http, mut use_proxy) = if let Some(hint) = hint.filter(|_| primary) {
        let (r, h, p) = probe_auto(hint.base_url, &key).await;
        if matches!(r, Probe::Ok(_)) {
            base = hint.base_url.to_string();
            matched_spec = Some(hint);
            (r, h, p)
        } else {
            probe_auto(&base, &key).await
        }
    } else {
        probe_auto(&base, &key).await
    };

    // Try the known endpoints when an unrecognized key fails on the default endpoint.
    // Re-detect from the default endpoint; never for a custom endpoint the user set.
    let known = |b: &str| b.trim().is_empty() || PROVIDERS.iter().any(|p| b.trim_end_matches('/').starts_with(p.base_url));
    let auto_detect = !primary || first_run || known(&cfg.base_url);
    let usable = |p: &Probe| matches!(p, Probe::Ok(ids) if primary || !ids.is_empty());
    if auto_detect && !usable(&result) && known(&base) {
        let futs = PROVIDERS
            .iter()
            .filter(|spec| Some(spec.id) != matched_spec.map(|s| s.id))
            .map(|spec| {
                let k = key.clone();
                async move {
                    let (r, h, p) = probe_auto(spec.base_url, &k).await;
                    (spec, r, h, p)
                }
            });
        for (spec, r, h, p) in futures_util::future::join_all(futs).await {
            if usable(&r) {
                base = spec.base_url.to_string();
                matched_spec = Some(spec);
                result = r;
                http = h;
                use_proxy = p;
                break;
            }
        }
    }

    let ids = match result {
        Probe::Ok(ids) if !primary && ids.is_empty() => return fail("这个供应商没有返回可用模型，无法绑定这个槽位。"),
        Probe::Ok(ids) => ids,
        Probe::BadKey => return fail("Invalid API key"),
        Probe::Network(e) => {
            crate::log!("onboard: network: {e}");
            return fail("Invalid API key");
        }
        Probe::Other(e) => return fail(&format!("Invalid API key ({e})")),
    };
    let provider = matched_spec.map_or("deepseek-official", |s| s.id);
    crate::log!("onboard: key ok for {slot} on {provider} ({base}), models {} total, proxy {use_proxy}", ids.len());

    let is_official_deepseek = base == DEEPSEEK_BASE || base.strip_prefix(DEEPSEEK_BASE).is_some_and(|suffix| suffix.starts_with('/'));
    let mut warning = None;
    if is_official_deepseek {
        if let Some(http) = &http {
            if let Ok(r) = http.get(format!("{base}/user/balance")).bearer_auth(&key).send().await {
                if let Ok(v) = r.json::<Value>().await {
                    if v["is_available"].as_bool() == Some(false) {
                        warning = Some("Key 有效，但账户余额不足：充值后 Fairy 才能回答。".to_string());
                    }
                }
            }
        }
    }

    let cfg = {
        let _update = CONFIG_UPDATE.lock().unwrap();
        let mut cfg = Config::load(&dir);
        let welcome = primary && cfg.api_key.trim().is_empty();
        let account = ProviderAccount { api_key: key, base_url: base, provider: provider.into(), use_proxy, wire_api: String::new() };
        store_api_key(&mut cfg, slot, account, matched_spec, &ids);
        if let Err(e) = cfg.save(&dir) {
            return fail(&format!("保存设置失败：{e}"));
        }
        auto_configure(&app, &mut cfg);
        if welcome {
            let _ = std::fs::write(dir.join(WELCOME_MARKER), b"");
        }
        cfg
    };
    let has_search = (primary && (is_official_deepseek || matched_spec.is_some_and(|s| s.has_search)))
        || !cfg.scout_api_key.trim().is_empty()
        || crate::scout::search_url_for(&cfg.base_url, cfg.scout_custom_search).is_some();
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
    KeyCheck { ok: true, has_search, error: None, warning, hotkey }
}

fn filter_chat_models(ids: &[String], prefer: &[&str]) -> Vec<String> {
    const NON_CHAT: &[&str] = &[
        "embedding", "embed", "whisper", "tts", "dall-e", "moderation",
        "babbage", "davinci", "sora", "imagen", "veo", "lyria", "aqa",
        "realtime", "transcribe", "speech", "rerank",
    ];
    let mut deduped: Vec<String> = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        let clean = trimmed.strip_prefix("models/").unwrap_or(trimmed);
        if !clean.is_empty() && !deduped.iter().any(|x| x == clean) {
            deduped.push(clean.to_string());
        }
    }
    let chat_only: Vec<String> = deduped
        .iter()
        .filter(|id| {
            let lower = id.to_ascii_lowercase();
            !NON_CHAT.iter().any(|bad| lower.contains(bad))
        })
        .cloned()
        .collect();
    let pool = if chat_only.is_empty() { deduped } else { chat_only };
    let mut ordered: Vec<String> = Vec::with_capacity(pool.len());
    for pref in prefer {
        for id in &pool {
            if id.contains(pref) && !ordered.iter().any(|x| x == id) {
                ordered.push(id.clone());
            }
        }
    }
    for id in pool {
        if !ordered.iter().any(|x| x == &id) {
            ordered.push(id);
        }
    }
    ordered.truncate(60);
    ordered
}

pub(crate) fn provider_model_defaults(route: &crate::config::ProviderAccount) -> impl Iterator<Item = &'static str> {
    PROVIDERS.iter()
        .filter(move |p| p.id == route.provider || p.base_url == route.base_url.trim_end_matches('/'))
        .flat_map(|p| p.deep.iter().chain(p.fast).copied())
        .filter(|model| model.contains('-'))
}

pub(crate) fn supported_efforts(provider: &str, model: &str) -> Vec<String> {
    if provider == "zhipu" {
        return vec!["none".into(), "high".into()];
    }
    if provider.starts_with("kimi-code") {
        // Kimi Code: low / high / max; "none" would be refused by k3.1-pro.
        return vec!["low".into(), "high".into(), "max".into()];
    }
    let lower = model.to_ascii_lowercase();
    if provider == "deepseek-official" && (lower.contains("reasoner") || lower.contains("r1")) {
        return vec!["low".into(), "medium".into(), "high".into()];
    }
    if provider == "openai" && (lower.starts_with("o1") || lower.starts_with("o3") || lower.starts_with("o4")) {
        return vec!["low".into(), "medium".into(), "high".into()];
    }
    vec!["none".into(), "low".into(), "medium".into(), "high".into()]
}

pub(crate) fn default_effort_for_slot(slot: &str, efforts: &[String]) -> String {
    let want = match slot {
        "deep" => "high",
        "agent" => "medium",
        "fast" => "low",
        _ => "high",
    };
    if efforts.iter().any(|e| e == want) {
        return want.to_string();
    }
    if want == "medium" && efforts.iter().any(|e| e == "high") {
        return "high".to_string();
    }
    if slot == "fast" && efforts.iter().any(|e| e == "none") {
        return "none".to_string();
    }
    efforts.last().cloned().unwrap_or_else(|| "high".to_string())
}

/// Probe an API key during first-run Welcome onboarding without mutating config.
/// Detects the provider, available chat models, and supported reasoning efforts.
#[tauri::command]
pub async fn probe_welcome_key(key: String, slot: String) -> WelcomeKeyProbe {
    let fail = |e: &str| WelcomeKeyProbe {
        ok: false,
        error: Some(e.to_string()),
        warning: None,
        provider: String::new(),
        base_url: String::new(),
        use_proxy: false,
        has_search: false,
        models: Vec::new(),
        default_model: String::new(),
        efforts: Vec::new(),
        default_effort: String::new(),
    };
    if !matches!(slot.as_str(), "deep" | "agent" | "fast") {
        return fail("Invalid slot");
    }
    let key = key.trim().trim_start_matches("Bearer ").trim().to_string();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return fail("Invalid API key");
    }

    let hint = hinted_provider(&key);
    let mut base = hint.map_or(DEEPSEEK_BASE, |p| p.base_url).to_string();
    let mut matched_spec = hint.or_else(|| PROVIDERS.iter().find(|p| p.id == "deepseek-official"));

    let (mut result, mut http, mut use_proxy) = probe_auto(&base, &key).await;

    let usable = |p: &Probe| matches!(p, Probe::Ok(ids) if !ids.is_empty());
    // A key whose look suggested a provider may still belong to another (Kimi Code's
    // overseas gateway, a reseller): try the rest too.
    if !usable(&result) {
        let futs = PROVIDERS
            .iter()
            .filter(|spec| Some(spec.id) != matched_spec.map(|s| s.id))
            .map(|spec| {
                let k = key.clone();
                async move {
                    let (r, h, p) = probe_auto(spec.base_url, &k).await;
                    (spec, r, h, p)
                }
            });
        for (spec, r, h, p) in futures_util::future::join_all(futs).await {
            if usable(&r) {
                base = spec.base_url.to_string();
                matched_spec = Some(spec);
                result = r;
                http = h;
                use_proxy = p;
                break;
            }
        }
    }

    let ids = match result {
        Probe::Ok(ids) if ids.is_empty() => return fail("No models available for this key"),
        Probe::Ok(ids) => ids,
        Probe::BadKey => return fail("Invalid API key"),
        Probe::Network(e) => {
            crate::log!("onboard: welcome probe network error: {e}");
            return fail("Invalid API key");
        }
        Probe::Other(e) => return fail(&format!("Invalid API key ({e})")),
    };

    let provider = matched_spec.map_or("deepseek-official", |s| s.id);
    let prefs = match slot.as_str() {
        "deep" => matched_spec.map_or(&["pro", "flash", "chat"][..], |s| s.deep),
        _ => matched_spec.map_or(&["flash", "chat", "mini"][..], |s| s.fast),
    };
    let models = filter_chat_models(&ids, prefs);
    let default_model = pick_model("", &models, prefs);
    let efforts = supported_efforts(provider, &default_model);
    let default_effort = default_effort_for_slot(&slot, &efforts);
    let is_official_deepseek = base == DEEPSEEK_BASE || base.strip_prefix(DEEPSEEK_BASE).is_some_and(|suffix| suffix.starts_with('/'));
    let has_search = is_official_deepseek || matched_spec.is_some_and(|s| s.has_search);

    let mut warning = None;
    if is_official_deepseek {
        if let Some(http) = &http {
            if let Ok(r) = http.get(format!("{base}/user/balance")).bearer_auth(&key).send().await {
                if let Ok(v) = r.json::<Value>().await {
                    if v["is_available"].as_bool() == Some(false) {
                        warning = Some("Key 有效，但账户余额不足。".to_string());
                    }
                }
            }
        }
    }

    crate::log!(
        "onboard: welcome probe ok for {slot} on {provider} ({base}), models={} default={default_model} effort={default_effort} proxy={use_proxy}",
        models.len()
    );

    WelcomeKeyProbe {
        ok: true,
        error: None,
        warning,
        provider: provider.to_string(),
        base_url: base,
        use_proxy,
        has_search,
        models,
        default_model,
        efforts,
        default_effort,
    }
}

/// Persist all Welcome onboarding slots (Main Chat, Agent, Background/Quick + optional Search key).
#[tauri::command]
pub async fn save_welcome_config(app: AppHandle, input: WelcomeConfigInput) -> Result<(), String> {
    let clean_key = |s: &str| s.trim().trim_start_matches("Bearer ").trim().to_string();
    let chatgpt_ready = app.state::<crate::App>().chatgpt.ready();
    let deep_slot = input.deep.as_ref().filter(|s| !clean_key(&s.api_key).is_empty());
    if deep_slot.is_none() && !chatgpt_ready {
        return Err("Sign in with ChatGPT or provide a Main chat API key".into());
    }

    let dir = config_dir(&app);
    let _update = CONFIG_UPDATE.lock().unwrap();
    let mut cfg = Config::load(&dir);

    if let Some(m) = input.chatgpt_model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.chatgpt_model = m.to_string();
    }
    if let Some(m) = input.chatgpt_fast_model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.chatgpt_fast_model = m.to_string();
    }
    app.state::<crate::App>().chatgpt.set_model_overrides(
        input.chatgpt_model.clone(),
        input.chatgpt_fast_model.clone(),
    );
    if let Some(m) = input.chatgpt_codex_model.as_deref().map(str::trim) {
        cfg.chatgpt_codex_model = m.to_string();
        app.state::<crate::App>().chatgpt.set_codex_override(m);
    }
    if let Some(e) = input.chatgpt_codex_effort.as_deref().map(str::trim) {
        let e = if ["low", "medium", "high", "xhigh"].contains(&e) { e } else { "" };
        cfg.chatgpt_codex_effort = e.to_string();
        app.state::<crate::App>().chatgpt.set_codex_effort_override(e);
    }

    let mut register_slot = |slot_cfg: &WelcomeSlotConfig| -> ProviderAccount {
        let key = clean_key(&slot_cfg.api_key);
        let provider = if slot_cfg.provider.trim().is_empty() {
            "deepseek-official".to_string()
        } else {
            slot_cfg.provider.trim().to_string()
        };
        let base_url = if slot_cfg.base_url.trim().is_empty() {
            DEEPSEEK_BASE.to_string()
        } else {
            slot_cfg.base_url.trim_end_matches('/').to_string()
        };
        let account = ProviderAccount {
            api_key: key,
            base_url,
            provider: provider.clone(),
            use_proxy: slot_cfg.use_proxy,
            wire_api: String::new(),
        };
        cfg.providers.insert(provider, account.clone());
        account
    };

    let mut deepseek_key_from_slots: Option<String> = None;

    if let Some(deep) = deep_slot {
        let deep_acc = register_slot(deep);
        cfg.api_key = deep_acc.api_key.clone();
        cfg.base_url = deep_acc.base_url.clone();
        cfg.provider = deep_acc.provider.clone();
        cfg.use_proxy = deep_acc.use_proxy;
        cfg.deep_provider = deep_acc.provider.clone();
        if !deep.model.trim().is_empty() {
            cfg.deep_model = deep.model.trim().to_string();
        }
        if !deep.effort.trim().is_empty() {
            cfg.main_effort = deep.effort.trim().to_string();
            cfg.deep_effort = deep.effort.trim().to_string();
        }
        if deep_acc.provider == "deepseek-official" {
            deepseek_key_from_slots = Some(deep_acc.api_key);
        }
    } else if let Some(deep) = input.deep.as_ref() {
        if !deep.effort.trim().is_empty() {
            cfg.main_effort = deep.effort.trim().to_string();
            cfg.deep_effort = deep.effort.trim().to_string();
        }
    }

    if let Some(agent) = input.agent.as_ref().filter(|s| !clean_key(&s.api_key).is_empty()) {
        let acc = register_slot(agent);
        cfg.agent_provider = acc.provider.clone();
        if !agent.model.trim().is_empty() {
            cfg.agent_model = agent.model.trim().to_string();
        }
        if !agent.effort.trim().is_empty() {
            cfg.agent_effort = agent.effort.trim().to_string();
        }
        if deepseek_key_from_slots.is_none() && acc.provider == "deepseek-official" {
            deepseek_key_from_slots = Some(acc.api_key);
        }
    } else if deep_slot.is_some() {
        cfg.agent_provider = cfg.deep_provider.clone();
        cfg.agent_model = cfg.deep_model.clone();
    }

    if let Some(fast) = input.fast.as_ref().filter(|s| !clean_key(&s.api_key).is_empty()) {
        let acc = register_slot(fast);
        cfg.fast_provider = acc.provider.clone();
        if !fast.model.trim().is_empty() {
            cfg.model = fast.model.trim().to_string();
        }
        if !fast.effort.trim().is_empty() {
            cfg.effort = fast.effort.trim().to_string();
        }
        if deepseek_key_from_slots.is_none() && acc.provider == "deepseek-official" {
            deepseek_key_from_slots = Some(acc.api_key);
        }
    } else if let Some(fast) = input.fast.as_ref() {
        if !fast.effort.trim().is_empty() {
            cfg.effort = fast.effort.trim().to_string();
        }
        if deep_slot.is_some() {
            cfg.fast_provider = cfg.deep_provider.clone();
            cfg.model = cfg.deep_model.clone();
        }
    } else if deep_slot.is_some() {
        cfg.fast_provider = cfg.deep_provider.clone();
        cfg.model = cfg.deep_model.clone();
    }

    if let Some(sk) = input.search_key.as_deref().map(clean_key).filter(|s| !s.is_empty()) {
        cfg.scout_api_key = sk;
    } else if cfg.provider != "deepseek-official" {
        if let Some(ds_key) = deepseek_key_from_slots {
            cfg.scout_api_key = ds_key;
        }
    }

    cfg.save(&dir).map_err(|e| format!("保存设置失败：{e}"))?;
    auto_configure(&app, &mut cfg);
    let _ = std::fs::write(dir.join(WELCOME_MARKER), b"");
    Ok(())
}

/// Validate and save a separate DeepSeek API key for background web search.
#[tauri::command]
pub async fn setup_search_key(app: AppHandle, key: String) -> SearchKeyCheck {
    let fail = |e: &str| SearchKeyCheck { ok: false, error: Some(e.to_string()) };
    let key = key.trim().trim_start_matches("Bearer ").trim().to_string();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return fail("Invalid API key");
    }
    let ds = DEEPSEEK_BASE;
    let (mut result, _) = probe(ds, &key, false).await;
    if matches!(result, Probe::Network(_)) {
        let (r2, _) = probe(ds, &key, true).await;
        if !matches!(r2, Probe::Network(_)) {
            result = r2;
        }
    }
    if !matches!(result, Probe::Ok(_)) {
        return fail("Invalid API key");
    }
    let dir = config_dir(&app);
    let _update = CONFIG_UPDATE.lock().unwrap();
    let mut cfg = Config::load(&dir);
    cfg.scout_api_key = key;
    if let Err(e) = cfg.save(&dir) {
        return fail(&format!("保存设置失败：{e}"));
    }
    SearchKeyCheck { ok: true, error: None }
}

/// Restart into the configured app (after `setup_api_key`).
#[tauri::command]
pub fn setup_finish(app: AppHandle) {
    crate::log!("onboard: restarting with the new settings");
    restart(&app);
}

/// Restart the app. A dev build run by a loop script (`FAIRY_DEV_LOOP` set, as by
/// misaka's FairyDev task) leaves a `dev-restart` marker and exits instead: a
/// restarted process would lose `tauri dev`'s front-end server and its console, so
/// the script starts `tauri dev` again when it sees the marker.
pub fn restart(app: &AppHandle) {
    if cfg!(debug_assertions) && std::env::var_os("FAIRY_DEV_LOOP").is_some() {
        if let Ok(dir) = app.path().app_config_dir() {
            let _ = std::fs::write(dir.join("dev-restart"), b"");
        }
        app.exit(0);
        return;
    }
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
                "approvals": {"type": "string", "enum": ["smart", "ask", "auto"], "description": "用户发起的任务和工具审批。后台助手越出工作目录时，smart 本地规则快路径对非删除/高危操作直接放行，只有删除、清空、格式化、强推等危险操作才由轻量模型复核，涉及任务外已有数据时才问用户（默认）；ask 每次都问；auto 自动批准用户发起的任务，包括桌面和个人浏览器操作、截图、录屏、剪贴板和工作流。系统权限和登录仍需自行处理"},
                "proactive_per_day": {"type": "integer", "description": format!("非紧急主动消息每天共用最多 {MAX_PROACTIVE_PER_DAY} 条，间隔至少 {} 分钟。兴趣还受 watch_settings 限制。设为 0 关闭主动跟进及兴趣推送，不影响用户设置的提醒", PROACTIVE_GAP_SECS / 60)},
                "companion": {"type": "boolean", "description": "桌面陪伴：了解用户最近在用什么软件、全屏/开会时不打扰、偶尔在屏幕边缘轻声提示"},
                "companion_whispers_per_day": {"type": "integer", "description": "屏幕边缘轻提示每天最多几次（0 = 不要）"},
                "companion_dwell_capture": {"type": "boolean", "description": "在一个界面停留 3 分钟以上时截一张图让模型总结一句（图不保存）"},
                "pacing": {"type": "object", "description": "打扰节奏。用户不知道这些参数，他只会说“提示太频繁了”“我专心干活时别打扰”“提醒过了很久就别补了”这类话：你按他的意思自己定数字，改完用一句人话说变成了什么样，别报参数名。", "properties": {
                    "whisper_gap_minutes": {"type": "integer", "description": "两次屏幕边缘轻提示至少隔几分钟（3-240，默认 12）"},
                    "whisper_seconds": {"type": "integer", "description": "轻提示显示几秒后自己消失（4-30，默认 9）"},
                    "focus_minutes": {"type": "integer", "description": "在同一个软件里连续用多久算专注、专注时不打扰（1-60 分钟，默认 5）"},
                    "dwell_minutes": {"type": "integer", "description": "在一个界面停留多久才截图总结一句（1-30 分钟，默认 3）"},
                    "followup_stale_hours": {"type": "integer", "description": "跟进晚了多少小时就不再说（1-48，默认 6）"},
                    "task_followups": {"type": "integer", "description": "后台任务汇报后，你最多自己追问几次再来问用户（0-5，默认 2）"}
                }},
                "model": {"type": "string", "description": "轻量/后台模型（邮件分类、记忆提炼、陪伴感知与快速提问）"},
                "deep_model": {"type": "string", "description": "高智能主力模型（主对话与深度模式）"},
                "agent_model": {"type": "string", "description": "后台干活助手（代码/文件/脚本任务）、浏览器和桌面操控任务、短对话用的模型"},
                "chatgpt_codex_model": {"type": "string", "description": "用 ChatGPT 套餐时 Codex 后台任务用的模型（空字符串 = Codex 默认）"},
                "agent_fallback_key": {"type": "boolean", "description": "ChatGPT 套餐额度用完时，后台任务是否自动改用 API Key 接着做（默认开）"},
                "codex_proxy": {"type": "string", "description": "Codex CLI 使用的代理地址（如 http://127.0.0.1:7897）；空字符串表示自动读取系统代理"},
                "fast_provider": {"type": "string", "description": "轻量槽位的供应商 ID，须在 configured_providers 中；空字符串使用主默认供应商"},
                "deep_provider": {"type": "string", "description": "主对话与深度槽位的供应商 ID，须在 configured_providers 中；空字符串使用主默认供应商"},
                "agent_provider": {"type": "string", "description": "后台干活助手的供应商 ID，须在 configured_providers 中；空字符串使用主默认供应商"},
                "use_proxy": {"type": "boolean", "description": "访问主默认供应商时走系统代理"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "api_key_setup",
            "description": "用户要设置或更换 API Key 时调用：会在你这条回复下面显示填写框，用户在框里粘贴新 Key。不要让用户把 Key 发在聊天里。",
            "parameters": {"type": "object", "properties": {
                "slot": {"type": "string", "enum": ["primary", "deep", "fast", "agent", "voice"], "description": "voice 用于豆包语音转写，deep 用于主对话与深度模型，fast 用于轻量后台与短对话，agent 用于后台干活助手，primary 为主默认供应商。密钥必须由用户在表单填写。"}
            }}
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
            let g = app.state::<crate::App>().chatgpt.status();
            let chatgpt = if g.signed_in {
                format!("已登录 {}{}", g.email, if g.plan_usage { "（后台任务用 ChatGPT 套餐）" } else { "（未允许使用套餐额度）" })
            } else {
                "未登录".to_string()
            };
            let (hotkey, main_hotkey) = ACTIVE_HOTKEYS.lock().unwrap().clone();
            let configured_providers: Vec<_> = c.providers.iter().map(|(id, account)| json!({
                "id": id,
                "base_url": account.base_url,
                "use_proxy": account.use_proxy,
                "api_key": mask(&account.api_key),
            })).collect();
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
                "pacing": c.pacing.clamped(),
                "model": c.model,
                "deep_model": c.deep_model,
                "agent_model": c.agent_model,
                "chatgpt_model": app.state::<App>().chatgpt.active_deep_model(&c),
                "chatgpt_fast_model": app.state::<App>().chatgpt.active_fast_model(&c),
                "chatgpt_codex_model": app.state::<App>().chatgpt.active_codex_model(&c).unwrap_or_else(|| "（Codex 默认）".into()),
                "agent_fallback_key": c.agent_fallback_key,
                "chatgpt": chatgpt,
                "codex_proxy": c.codex_proxy,
                "codex_cli": if crate::dsh::find_codex_bin().is_some() { "已就绪" } else { "未找到" },
                "fast_provider": c.fast_provider,
                "deep_provider": c.deep_provider,
                "agent_provider": c.agent_provider,
                "configured_providers": configured_providers,
                "use_proxy": c.use_proxy,
                "api_key": mask(&c.api_key),
                "wechat_connected": app.state::<App>().wechat.is_connected(),
                "wechat_ready_to_push": !app.state::<App>().wechat.snapshot().context_token.is_empty(),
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
        "api_key_setup" if args["slot"] == "voice" => "已显示豆包语音配置。请用户在密码框内验证并保存，无需重启。".into(),
        "api_key_setup" => "填写框已经显示在你这条回复下面。请用户把新的 API Key 粘贴到框里，不要发在聊天里。".into(),
        _ => format!("工具 {name} 不可用。"),
    }
}

/// Validate and write the requested changes; returns what changed (for the reply).
fn apply(dir: &Path, args: &Value) -> Result<Vec<String>, String> {
    let _update = CONFIG_UPDATE.lock().unwrap();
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
            "auto" => "用户发起的任务自动批准，包括桌面、个人浏览器、截图和工作流".into(),
            "ask" => "助手越出工作目录时每次都问你".into(),
            _ => "非删除等危险操作直接自动放行，涉及删除或毁坏数据时才复核或问你".into(),
        });
        c.approvals = v;
    }
    if let Some(v) = n("proactive_per_day").map(|v| v.min(u64::from(MAX_PROACTIVE_PER_DAY)) as u32).filter(|v| *v != c.proactive_per_day) {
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
    if let Some(p) = args.get("pacing").filter(|p| p.is_object()) {
        let mut next = c.pacing.clone();
        let get = |k: &str| p.get(k).and_then(Value::as_u64);
        if let Some(v) = get("whisper_gap_minutes") { next.whisper_gap_minutes = v; }
        if let Some(v) = get("whisper_seconds") { next.whisper_seconds = v; }
        if let Some(v) = get("focus_minutes") { next.focus_minutes = v; }
        if let Some(v) = get("dwell_minutes") { next.dwell_minutes = v; }
        if let Some(v) = get("followup_stale_hours") { next.followup_stale_hours = v; }
        if let Some(v) = get("task_followups") { next.task_followups = v.min(5) as u32; }
        let next = next.clamped();
        if next != c.pacing.clamped() {
            changed.push("调整了打扰节奏".into());
            c.pacing = next;
        }
    }
    for (k, label) in [
        ("model", "轻量模型"),
        ("deep_model", "主力/深度模型"),
        ("agent_model", "助手模型"),
        ("chatgpt_model", "ChatGPT 主对话模型"),
        ("chatgpt_fast_model", "ChatGPT 轻量/后台模型"),
    ] {
        if let Some(v) = s(k).filter(|v| !v.is_empty()) {
            let slot = match k {
                "model" => &mut c.model,
                "deep_model" => &mut c.deep_model,
                "agent_model" => &mut c.agent_model,
                "chatgpt_model" => &mut c.chatgpt_model,
                _ => &mut c.chatgpt_fast_model,
            };
            if *slot != v {
                changed.push(format!("{label}改为 {v}"));
                *slot = v;
            }
        }
    }
    // Codex tasks on the plan: a model, or empty for Codex's own default.
    if let Some(v) = s("chatgpt_codex_model").filter(|v| *v != c.chatgpt_codex_model) {
        changed.push(if v.is_empty() { "Codex 任务改用 Codex 默认模型".into() } else { format!("Codex 任务模型改为 {v}") });
        c.chatgpt_codex_model = v;
    }
    for (key, label, current) in [
        ("fast_provider", "轻量槽位", &mut c.fast_provider),
        ("deep_provider", "主对话与深度槽位", &mut c.deep_provider),
        ("agent_provider", "后台干活助手", &mut c.agent_provider),
    ] {
        if let Some(id) = s(key) {
            if !id.is_empty() && !c.providers.contains_key(&id) {
                return Err(format!("{key} 的供应商「{id}」还没配置，请先用 api_key_setup 绑定 API Key"));
            }
            if id != *current {
                let target = if id.is_empty() { "主默认供应商" } else { &id };
                changed.push(format!("{label}改用{target}"));
                *current = id;
            }
        }
    }
    if let Some(v) = b("agent_fallback_key").filter(|v| *v != c.agent_fallback_key) {
        c.agent_fallback_key = v;
        changed.push(if v { "ChatGPT 额度用完时改用 API Key 接着做".into() } else { "ChatGPT 额度用完时不再改用 API Key".into() });
    }
    if let Some(v) = s("codex_proxy") {
        if v != c.codex_proxy {
            c.codex_proxy = v.clone();
            changed.push(if v.is_empty() { "Codex 代理改为自动检测".into() } else { format!("Codex 代理改为 {v}") });
        }
    }
    if let Some(v) = b("use_proxy").filter(|v| *v != c.use_proxy) {
        c.use_proxy = v;
        changed.push(if v { "访问主默认供应商走系统代理".into() } else { "访问主默认供应商直连".into() });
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
        restart(&h);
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
        assert_eq!(c.proactive_per_day, 5);
        for (requested, expected) in [(0, 0), (3, 3), (5, 5), (99, 5)] {
            apply(&dir, &json!({"proactive_per_day": requested})).unwrap();
            assert_eq!(Config::load(&dir).proactive_per_day, expected);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_bind_and_clear_each_provider_and_reject_unknown_ids() {
        let dir = std::env::temp_dir().join(format!("rikka-provider-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config { api_key: "primary-key".into(), ..Config::default() };
        let google = hinted_provider("AIza-test").unwrap();
        let deepseek = PROVIDERS.iter().find(|p| p.id == "deepseek-official").unwrap();
        store_api_key(&mut cfg, "deep", test_account(google, true), Some(google), &["gemini-4-neon".into()]);
        store_api_key(&mut cfg, "fast", test_account(deepseek, false), Some(deepseek), &["deepseek-flash".into()]);
        cfg.save(&dir).unwrap();

        let changes = apply(&dir, &json!({
            "deep_provider": "deepseek-official",
            "fast_provider": "google",
            "agent_provider": "deepseek-official"
        })).unwrap();
        assert_eq!(changes.len(), 3);
        let saved = Config::load(&dir);
        assert_eq!(saved.deep_provider, "deepseek-official");
        assert_eq!(saved.fast_provider, "google");
        assert_eq!(saved.agent_provider, "deepseek-official");

        let file = Config::path(&dir);
        let before = std::fs::read(&file).unwrap();
        for field in ["deep_provider", "fast_provider", "agent_provider"] {
            let args = json!({(field): "unconfigured", "model": "other-model"});
            let error = apply(&dir, &args).unwrap_err();
            assert!(error.contains(field) && error.contains("unconfigured"));
            assert_eq!(std::fs::read(&file).unwrap(), before);
        }

        let clear = json!({"deep_provider": "", "fast_provider": "", "agent_provider": ""});
        assert_eq!(apply(&dir, &clear).unwrap().len(), 3);
        assert!(apply(&dir, &clear).unwrap().is_empty());
        let saved = Config::load(&dir);
        assert!(saved.deep_provider.is_empty() && saved.fast_provider.is_empty() && saved.agent_provider.is_empty());
        assert_eq!(saved.providers, cfg.providers);
        for slot in ["deep", "fast", "agent"] {
            assert_eq!(saved.route_for_slot(slot).api_key, "primary-key");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_account(spec: &ProviderSpec, use_proxy: bool) -> ProviderAccount {
        ProviderAccount {
            api_key: format!("test-key-for-{}", spec.id),
            base_url: spec.base_url.into(),
            provider: spec.id.into(),
            use_proxy,
            wire_api: String::new(),
        }
    }

    #[test]
    fn key_setup_picks_models_by_slot_and_preserves_existing_overrides() {
        let google = hinted_provider("AIza-test").unwrap();
        let deepseek = PROVIDERS.iter().find(|p| p.id == "deepseek-official").unwrap();
        let google_account = test_account(google, true);
        let deepseek_account = test_account(deepseek, false);
        let google_models = ["deepseek-flash".into(), "gemini-4-hydrogen".into(), "gemini-4-neon".into()];
        let deepseek_models = ["deepseek-flash".into()];
        let mut cfg = Config {
            fast_provider: "stale".into(),
            deep_provider: "stale".into(),
            agent_provider: "stale".into(),
            ..Config::default()
        };
        store_api_key(&mut cfg, "primary", deepseek_account.clone(), Some(deepseek), &deepseek_models);
        assert!(cfg.deep_provider.is_empty() && cfg.fast_provider.is_empty() && cfg.agent_provider.is_empty());
        assert_eq!(cfg.providers.get(deepseek.id), Some(&deepseek_account));

        store_api_key(&mut cfg, "deep", google_account.clone(), Some(google), &google_models);
        assert_eq!(cfg.deep_model, "gemini-4-neon");
        assert_eq!(cfg.model, "deepseek-flash");
        assert_eq!(cfg.agent_model, "deepseek-flash");
        store_api_key(&mut cfg, "fast", google_account.clone(), Some(google), &google_models);
        assert_eq!(cfg.model, "gemini-4-hydrogen");
        store_api_key(&mut cfg, "agent", google_account.clone(), Some(google), &google_models);
        assert_eq!(cfg.agent_model, "gemini-4-neon");
        assert_eq!(cfg.route_for_slot("primary"), deepseek_account);
        assert_eq!(cfg.providers.get(google.id), Some(&google_account));

        let deepseek_account = ProviderAccount { api_key: "new-primary-key".into(), ..deepseek_account };
        store_api_key(&mut cfg, "primary", deepseek_account.clone(), Some(deepseek), &deepseek_models);
        assert_eq!(cfg.route_for_slot("primary"), deepseek_account);
        assert_eq!(cfg.providers.get(deepseek.id), Some(&deepseek_account));
        for slot in ["deep", "fast", "agent"] {
            assert_eq!(cfg.route_for_slot(slot), google_account);
        }
        assert_eq!(cfg.deep_model, "gemini-4-neon");
        assert_eq!(cfg.model, "gemini-4-hydrogen");
        assert_eq!(cfg.agent_model, "gemini-4-neon");
    }

    #[test]
    fn masks_the_key() {
        assert_eq!(mask("sk-1234567890abcd"), "sk-…abcd");
        assert_eq!(mask(""), "（已设置）");
    }

    #[test]
    fn hints_distinctive_provider_keys() {
        assert_eq!(hinted_provider("sk-or-v1-abc").map(|p| p.id), Some("openrouter"));
        assert_eq!(hinted_provider("sk-kimi-dummy").map(|p| p.id), Some("kimi-code"));
        assert_eq!(supported_efforts("kimi-code-intl", "k3.1-pro"), vec!["low", "high", "max"]);
        assert_eq!(default_effort_for_slot("agent", &supported_efforts("kimi-code", "k3.1-pro")), "high");
        assert_eq!(hinted_provider("AIzaSyDummyKey").map(|p| p.id), Some("google"));
        assert_eq!(hinted_provider("gsk_dummy").map(|p| p.id), Some("groq"));
        assert_eq!(hinted_provider("xai-dummy").map(|p| p.id), Some("xai"));
        assert_eq!(hinted_provider("sk-proj-dummy").map(|p| p.id), Some("openai"));
        assert_eq!(hinted_provider("fw_dummy").map(|p| p.id), Some("fireworks"));
        assert_eq!(hinted_provider("csk-dummy").map(|p| p.id), Some("cerebras"));
        assert_eq!(hinted_provider("tgp_v1_dummy").map(|p| p.id), Some("together"));
        assert_eq!(hinted_provider("0123456789abcdef0123456789abcdef.AbCd12").map(|p| p.id), Some("zhipu"));
        assert_eq!(hinted_provider("12345678-1234-1234-1234-123456789abc").map(|p| p.id), Some("volcengine"));
        assert_eq!(hinted_provider("sk-generic123456").map(|p| p.id), None);
    }
}
