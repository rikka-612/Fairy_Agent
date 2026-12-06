//! User config: `<app config dir>/config.json`, with `DEEPSEEK_API_KEY` env as a fallback.
//! Users never edit it by hand: the first-run window fills in the API key and everything
//! else is set automatically (`onboard.rs`); later changes go through Fairy.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    /// Reasoning effort for Computer Use planning steps.
    pub computer_effort: String,
    /// Route API traffic through the system/env proxy. Off by default: going direct
    /// to api.deepseek.com measured ~1–2 s faster to first token.
    pub use_proxy: bool,
    pub hotkey: String,
    /// Opens the main conversation (the timeline) directly. Empty: none.
    pub main_hotkey: String,
    /// Minutes within which re-summoning in the same app continues the last conversation.
    pub resume_minutes: u64,
    /// Path to the DeepSeek Harness SDK runtime executable (agent mode). Empty: agent mode off.
    pub dsh_runtime: String,
    /// Model the agent runs on.
    pub agent_model: String,
    /// When the agent wants to leave its workspace sandbox: "ask" the user (the eye
    /// asks, the task waits), or "auto" allow it.
    pub approvals: String,
    /// Version of the `approvals` default this file was written with (2: "smart").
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
            main_effort: "medium".into(),
            computer_effort: "medium".into(),
            use_proxy: false,
            hotkey: "Alt+Space".into(),
            main_hotkey: "Alt+Shift+Space".into(),
            resume_minutes: 5,
            dsh_runtime: String::new(),
            agent_model: "deepseek-flash".into(),
            approvals: "smart".into(),
            approvals_v: 2,
            presence: "when_busy".into(),
            proactive_per_day: 3,
            scout_custom_search: false,
            scout_api_key: String::new(),
            companion: true,
            companion_whispers_per_day: 6,
            companion_dwell_capture: true,
            companion_dwell_captures_per_day: 24,
            autostart: true,
            embeddings: true,
        }
    }
}

impl Config {
    /// High-intelligence model for main chat, Computer Use, and deep mode.
    /// Falls back to `model` if `deep_model` is empty.
    pub fn deep_model(&self) -> &str {
        if self.deep_model.trim().is_empty() {
            &self.model
        } else {
            &self.deep_model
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
