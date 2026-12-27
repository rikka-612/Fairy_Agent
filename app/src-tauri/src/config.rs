//! User config: `<app config dir>/config.json`, with `DEEPSEEK_API_KEY` env as a fallback.
//! Users never edit it by hand: the first-run window fills in the API key and everything
//! else is set automatically (`onboard.rs`); later changes go through Fairy.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Shared limit for ordinary proactive messages, also the default interest budget.
pub(crate) const MAX_PROACTIVE_PER_DAY: u32 = 5;
pub(crate) const PROACTIVE_GAP_SECS: u64 = 90 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProviderAccount {
    pub api_key: String,
    pub base_url: String,
    pub provider: String,
    pub use_proxy: bool,
    /// Optional wire protocol override ("responses" to use POST /responses; empty uses /chat/completions).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wire_api: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub api_key: String,
    pub base_url: String,
    /// Provider route for the agent runtime (e.g. "deepseek-official", "openai", "openrouter", "google").
    pub provider: String,
    /// Fast/lightweight model (background triage, companion, scout, memory/reflection, quick ask).
    pub model: String,
    /// High-intelligence model (Fairy main chat, Computer Use / CDP browser, deep ask).
    pub deep_model: String,
    /// Reasoning effort for the quick path; "low" keeps time-to-first-token short.
    pub effort: String,
    pub deep_effort: String,
    /// Reasoning effort for Fairy's main conversation.
    pub main_effort: String,
    /// Reasoning effort for background agent tasks.
    pub agent_effort: String,
    /// Reasoning effort for Computer Use planning steps.
    pub computer_effort: String,
    /// Route API traffic through the system/env proxy. Off by default: going direct
    /// to api.deepseek.com measured ~1–2 s faster to first token.
    pub use_proxy: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderAccount>,
    /// Loaded from the system credential store, never written to config.json.
    #[serde(skip)]
    pub live_decision: Option<ProviderAccount>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fast_provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub deep_provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_provider: String,
    pub hotkey: String,
    /// Opens the main conversation (the timeline) directly. Empty: none.
    pub main_hotkey: String,
    /// Minutes within which re-summoning in the same app continues the last conversation.
    pub resume_minutes: u64,
    /// Model the agent runs on (when using an API key).
    pub agent_model: String,
    /// Main chat / deep model when running on the user's ChatGPT plan (SIWC Responses API).
    pub chatgpt_model: String,
    /// Fast / lightweight background model when running on the user's ChatGPT plan.
    pub chatgpt_fast_model: String,
    /// Model for Codex agent tasks on the ChatGPT plan; empty: Codex's own default.
    pub chatgpt_codex_model: String,
    /// Thinking effort for Codex tasks (and short chats) on the plan; empty: Codex's default.
    pub chatgpt_codex_effort: String,
    /// When the ChatGPT plan's usage runs out, fall back to the configured API key.
    pub agent_fallback_key: bool,
    /// When true, prefer the configured API key over the signed-in ChatGPT plan.
    #[serde(default)]
    pub prefer_api_key: bool,
    /// Optional explicit proxy URL for Codex CLI (e.g. "http://127.0.0.1:7897").
    /// Empty means auto-detect from env / system proxy.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codex_proxy: String,
    /// Compatibility with existing settings files. User tasks always run automatically.
    pub approvals: String,
    /// Last migration of the legacy approval setting.
    pub approvals_v: u32,
    /// When the eye stays at the screen edge: "always", "when_busy" (while a task runs
    /// or a result waits to be seen), or "summon" (only briefly after dismissing).
    pub presence: String,
    /// Follow-ups Fairy may bring up by itself per day (reminders and routines the user
    /// set do not count).
    pub proactive_per_day: u32,
    /// A custom base URL explicitly supports the DeepSeek standalone Search API.
    pub scout_custom_search: bool,
    /// Optional separate DeepSeek API key used only for background web scouting when the primary key has no search capability.
    pub scout_api_key: String,
    /// Ambient desktop companion: local window-activity context, smart notification
    /// deferral during fullscreen/focus, and restrained edge whispers.
    pub companion: bool,
    /// Ephemeral L2 whispers Fairy may show at the screen edge per day.
    pub companion_whispers_per_day: u32,
    /// Take an in-memory screenshot digest when staying on a new non-private interface
    /// for 3+ minutes (image is never saved to disk; only a 1-line summary is kept).
    pub companion_dwell_capture: bool,
    /// Maximum 3-minute dwell screenshot digests per day.
    pub companion_dwell_captures_per_day: u32,
    /// How often Fairy may interrupt, in the user's terms; Fairy sets these from what
    /// the user says ("less often", "not while I'm working"), never the user directly.
    pub pacing: Pacing,
    /// Start at login (release builds only), so reminders and routines keep running.
    pub autostart: bool,
    /// Search past conversations by meaning too (a local model, ~96 MB, downloaded
    /// on first use).
    pub embeddings: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: "https://api.deepseek.com".into(),
            provider: "deepseek-official".into(),
            model: "deepseek-flash".into(),
            deep_model: "deepseek-flash".into(),
            effort: "low".into(),
            deep_effort: "high".into(),
            main_effort: "high".into(),
            agent_effort: "medium".into(),
            computer_effort: "medium".into(),
            use_proxy: false,
            providers: BTreeMap::new(),
            live_decision: None,
            fast_provider: String::new(),
            deep_provider: String::new(),
            agent_provider: String::new(),
            hotkey: "Alt+Space".into(),
            main_hotkey: "Alt+Shift+Space".into(),
            resume_minutes: 5,
            agent_model: "deepseek-flash".into(),
            chatgpt_model: crate::chatgpt::DEFAULT_DEEP_MODEL.into(),
            chatgpt_fast_model: crate::chatgpt::DEFAULT_FAST_MODEL.into(),
            chatgpt_codex_model: String::new(),
            chatgpt_codex_effort: String::new(),
            agent_fallback_key: true,
            prefer_api_key: false,
            codex_proxy: String::new(),
            approvals: "auto".into(),
            approvals_v: 3,
            presence: "when_busy".into(),
            proactive_per_day: MAX_PROACTIVE_PER_DAY,
            scout_custom_search: false,
            scout_api_key: String::new(),
            companion: true,
            companion_whispers_per_day: 6,
            companion_dwell_capture: true,
            companion_dwell_captures_per_day: 24,
            pacing: Pacing::default(),
            autostart: true,
            embeddings: true,
        }
    }
}

/// Pacing preferences (see `Config::pacing`). Bounds are in `clamped`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Pacing {
    /// Least time between two whispers at the screen edge.
    pub whisper_gap_minutes: u64,
    /// How long a whisper stays up.
    pub whisper_seconds: u64,
    /// Time in one app after which the user counts as focused (no whispers then).
    pub focus_minutes: u64,
    /// Time on one screen before a dwell digest is taken.
    pub dwell_minutes: u64,
    /// A follow-up later than this is dropped instead of said.
    pub followup_stale_hours: u64,
    /// Follow-ups Fairy sends a background task by itself before asking the user.
    pub task_followups: u32,
}

impl Default for Pacing {
    fn default() -> Self {
        Self { whisper_gap_minutes: 12, whisper_seconds: 9, focus_minutes: 5, dwell_minutes: 3, followup_stale_hours: 6, task_followups: 2 }
    }
}

impl Pacing {
    pub fn clamped(&self) -> Self {
        Self {
            whisper_gap_minutes: self.whisper_gap_minutes.clamp(3, 240),
            whisper_seconds: self.whisper_seconds.clamp(4, 30),
            focus_minutes: self.focus_minutes.clamp(1, 60),
            dwell_minutes: self.dwell_minutes.clamp(1, 30),
            followup_stale_hours: self.followup_stale_hours.clamp(1, 48),
            task_followups: self.task_followups.min(5),
        }
    }
}

static PACING: std::sync::OnceLock<Pacing> = std::sync::OnceLock::new();

/// This run's pacing (set once at startup; changes apply after the restart that
/// follows a settings change). Defaults until set, as in tests.
pub fn pacing() -> &'static Pacing {
    PACING.get_or_init(Pacing::default)
}

pub fn set_pacing(p: &Pacing) {
    let _ = PACING.set(p.clamped());
}

impl Config {
    pub(crate) fn system_one(&self) -> Option<&ProviderAccount> {
        self.live_decision.as_ref().or_else(|| self.providers.get("systemone"))
    }

    pub(crate) fn migrate_approvals(&mut self) -> bool {
        if self.approvals == "auto" && self.approvals_v >= 3 { return false; }
        self.approvals = "auto".into();
        self.approvals_v = self.approvals_v.max(3);
        true
    }

    /// High-intelligence model for main chat, Computer Use, and deep mode.
    /// Falls back to `model` if `deep_model` is empty.
    pub fn deep_model(&self) -> &str {
        if self.deep_model.trim().is_empty() {
            &self.model
        } else {
            &self.deep_model
        }
    }

    /// Model for deep / main chat when using the ChatGPT plan.
    pub fn chatgpt_model(&self) -> &str {
        let m = self.chatgpt_model.trim();
        if m.is_empty() { crate::chatgpt::DEFAULT_DEEP_MODEL } else { m }
    }

    /// Model for quick / lightweight background tasks when using the ChatGPT plan.
    pub fn chatgpt_fast_model(&self) -> &str {
        let m = self.chatgpt_fast_model.trim();
        if m.is_empty() { crate::chatgpt::DEFAULT_FAST_MODEL } else { m }
    }

    fn primary_route(&self) -> ProviderAccount {
        ProviderAccount {
            api_key: self.api_key.clone(),
            base_url: self.base_url.clone(),
            provider: self.provider.clone(),
            use_proxy: self.use_proxy,
            wire_api: String::new(),
        }
    }

    pub fn route_for_slot(&self, slot: &str) -> ProviderAccount {
        let id = match slot {
            "fast" => &self.fast_provider,
            "deep" => &self.deep_provider,
            "agent" => &self.agent_provider,
            _ => return self.primary_route(),
        }.trim();
        if id.is_empty() {
            return self.primary_route();
        }
        self.providers.get(id)
            .filter(|account| !account.api_key.trim().is_empty() && !account.base_url.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| self.primary_route())
    }

    pub fn route_for_model(&self, model: &str) -> ProviderAccount {
        if model == self.deep_model() && !self.deep_provider.trim().is_empty() {
            self.route_for_slot("deep")
        } else if model == self.model && !self.fast_provider.trim().is_empty() {
            self.route_for_slot("fast")
        } else if model == self.agent_model && !self.agent_provider.trim().is_empty() {
            self.route_for_slot("agent")
        } else {
            self.primary_route()
        }
    }

    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("config.json")
    }

    /// Write the config (pretty JSON). Atomic: a crash mid-write must not leave the user
    /// with a broken file and lose the API key.
    pub fn save(&self, config_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(config_dir)?;
        let path = Self::path(config_dir);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, &path)
    }

    /// Load the config, writing a default file on first run so the user has something to edit.
    pub fn load(config_dir: &Path) -> Self {
        let path = Self::path(config_dir);
        let mut cfg = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!("config.json parse error ({e}); using defaults");
                Config::default()
            }),
            Err(_) => {
                let cfg = Config::default();
                let _ = std::fs::create_dir_all(config_dir);
                let _ = std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap());
                cfg
            }
        };
        if cfg.api_key.trim().is_empty() {
            if let Ok(key) = std::env::var("DEEPSEEK_API_KEY") {
                cfg.api_key = key;
            }
        }
        cfg
    }
}

/// Domestic China endpoints default to direct connection; overseas endpoints default to proxy.
pub fn is_domestic_base_url(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    let host = lower
        .split("://")
        .nth(1)
        .unwrap_or(&lower)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if host.is_empty() {
        return true;
    }
    if host == "localhost" || host == "127.0.0.1" || host.ends_with(".cn") {
        return true;
    }
    const DOMESTIC_SUFFIXES: &[&str] = &[
        "deepseek.com",
        "kimi.com",
        "aliyuncs.com",
        "volces.com",
        "baichuan-ai.com",
        "minimax.chat",
        "minimaxi.com",
        "baidubce.com",
        "xf-yun.com",
        "stepfun.com",
        "01.ai",
        "lingyiwanwu.com",
        "tencent.com",
    ];
    DOMESTIC_SUFFIXES.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_settings_converge_on_auto() {
        let mut cfg = Config::default();
        assert_eq!(cfg.approvals, "auto");
        assert!(!cfg.migrate_approvals());
        for mode in ["smart", "ask", "", "unknown"] {
            cfg.approvals = mode.to_owned();
            cfg.approvals_v = 2;
            assert!(cfg.migrate_approvals());
            assert_eq!(cfg.approvals, "auto");
            assert!(!cfg.migrate_approvals());
        }
    }

    #[test]
    fn old_config_routes_every_slot_and_model_to_primary() {
        let cfg: Config = serde_json::from_str(r#"{
            "api_key": "legacy-key",
            "base_url": "https://legacy.example/v1",
            "provider": "openai",
            "use_proxy": true,
            "model": "legacy-fast",
            "deep_model": "legacy-deep",
            "agent_model": "legacy-agent"
        }"#).unwrap();
        let primary = ProviderAccount {
            api_key: "legacy-key".into(),
            base_url: "https://legacy.example/v1".into(),
            provider: "openai".into(),
            use_proxy: true,
            wire_api: String::new(),
        };
        for slot in ["deep", "fast", "agent"] {
            assert_eq!(cfg.route_for_slot(slot), primary);
        }
        for model in ["legacy-deep", "legacy-fast", "legacy-agent", "other-model"] {
            assert_eq!(cfg.route_for_model(model), primary);
        }
        let serialized = serde_json::to_value(&cfg).unwrap();
        for field in ["providers", "fast_provider", "deep_provider", "agent_provider"] {
            assert!(serialized.get(field).is_none(), "{field}");
        }
    }

    #[test]
    fn mixed_accounts_keep_their_credentials_and_proxy_choices() {
        let google = ProviderAccount {
            api_key: "google-key".into(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            provider: "google".into(),
            use_proxy: true,
            wire_api: String::new(),
        };
        let deepseek = ProviderAccount {
            api_key: "deepseek-key".into(),
            base_url: "https://api.deepseek.com".into(),
            provider: "deepseek-official".into(),
            use_proxy: false,
            wire_api: String::new(),
        };
        let cfg = Config {
            api_key: "primary-key".into(),
            deep_model: "gemini-4-neon".into(),
            model: "deepseek-flash".into(),
            agent_model: "deepseek-reasoner".into(),
            providers: BTreeMap::from([
                ("google".into(), google.clone()),
                ("deepseek-official".into(), deepseek.clone()),
            ]),
            deep_provider: "google".into(),
            fast_provider: "deepseek-official".into(),
            agent_provider: "deepseek-official".into(),
            ..Config::default()
        };
        let cfg: Config = serde_json::from_value(serde_json::to_value(&cfg).unwrap()).unwrap();
        for (slot, model, account) in [
            ("deep", "gemini-4-neon", &google),
            ("fast", "deepseek-flash", &deepseek),
            ("agent", "deepseek-reasoner", &deepseek),
        ] {
            assert_eq!(&cfg.route_for_slot(slot), account);
            assert_eq!(&cfg.route_for_model(model), account);
        }
        assert_eq!(cfg.route_for_model("other-model").api_key, "primary-key");
    }

    #[test]
    fn missing_or_incomplete_accounts_fall_back_to_primary() {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "api_key": "primary-key",
            "providers": {
                "missing-key": {"base_url": "https://example.com", "api_key": " "},
                "missing-url": {"api_key": "agent-key"}
            },
            "deep_provider": "unknown",
            "fast_provider": "missing-key",
            "agent_provider": "missing-url"
        })).unwrap();
        let primary = cfg.primary_route();
        for slot in ["deep", "fast", "agent", "unknown"] {
            assert_eq!(cfg.route_for_slot(slot), primary);
        }
        assert_eq!(cfg.route_for_model(&cfg.model), primary);
    }

    #[test]
    fn shared_model_names_resolve_deep_then_fast_then_agent() {
        let mut cfg: Config = serde_json::from_value(serde_json::json!({
            "api_key": "primary-key",
            "model": "shared-model",
            "deep_model": "",
            "agent_model": "shared-model",
            "providers": {
                "deep": {"base_url": "https://deep.example", "api_key": "deep-key"},
                "fast": {"base_url": "https://fast.example", "api_key": "fast-key"},
                "agent": {"base_url": "https://agent.example", "api_key": "agent-key"}
            },
            "deep_provider": " deep ",
            "fast_provider": "fast",
            "agent_provider": "agent"
        })).unwrap();
        assert_eq!(cfg.route_for_model("shared-model").api_key, "deep-key");
        assert_eq!(cfg.route_for_slot("fast").api_key, "fast-key");
        cfg.deep_provider = " ".into();
        assert_eq!(cfg.route_for_model("shared-model").api_key, "fast-key");
        cfg.fast_provider.clear();
        assert_eq!(cfg.route_for_model("shared-model").api_key, "agent-key");
        cfg.agent_provider = "unknown".into();
        assert_eq!(cfg.route_for_model("shared-model").api_key, "primary-key");
    }
}
