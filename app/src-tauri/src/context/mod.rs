//! Screen context captured at the moment the hotkey is pressed, before our panel shows.

use serde::Serialize;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "macos")]
pub use macos::configure_panel;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;

/// Opaque handle to the window that had focus, so we can hand focus back on hide.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrevFocus(pub isize);

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Display name of the frontmost app ("Visual Studio Code", "Code.exe").
    pub app: String,
    pub window_title: String,
    pub selected_text: String,
    /// Set when capture was limited, e.g. missing Accessibility permission.
    pub note: Option<String>,
}

impl Snapshot {
    /// Stable key for the "same app" part of the follow-up rule.
    pub fn app_key(&self) -> &str {
        &self.app
    }

    pub fn is_empty(&self) -> bool {
        self.app.is_empty() && self.window_title.is_empty() && self.selected_text.is_empty()
    }

    /// Compact block prepended to the user's question.
    pub fn to_prompt_block(&self) -> String {
        let mut s = String::from("<screen_context>\n");
        if !self.app.is_empty() {
            s += &format!("<app>{}</app>\n", self.app);
        }
        if !self.window_title.is_empty() {
            s += &format!("<window_title>{}</window_title>\n", self.window_title);
        }
        if !self.selected_text.is_empty() {
            s += &format!("<selected_text>\n{}\n</selected_text>\n", self.selected_text);
        }
        s += "</screen_context>";
        s
    }
}

/// Max characters of selected text we keep (a long selection is still useful, a whole file is not).
const MAX_SELECTION: usize = 20_000;

pub fn capture() -> (Snapshot, PrevFocus) {
    #[cfg(any(target_os = "macos", windows))]
    {
        let (mut snap, prev) = platform::capture();
        if snap.selected_text.chars().count() > MAX_SELECTION {
            snap.selected_text = snap.selected_text.chars().take(MAX_SELECTION).collect::<String>() + "\n…(已截断)";
        }
        (snap, prev)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        (Snapshot { note: Some("当前平台暂不支持上下文采集".into()), ..Default::default() }, PrevFocus(0))
    }
}

/// Give focus back to the window that was active before the panel opened.
pub fn restore_focus(prev: PrevFocus) {
    #[cfg(any(target_os = "macos", windows))]
    platform::restore_focus(prev);
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = prev;
}

/// macOS: ask for Accessibility permission (shows the system prompt once). No-op elsewhere.
pub fn ensure_permissions() {
    // RIKKA_NO_AX_PROMPT=1 skips the prompt (e.g. when launched by a tool rather than the user).
    #[cfg(target_os = "macos")]
    if std::env::var_os("RIKKA_NO_AX_PROMPT").is_none() {
        macos::ensure_trusted();
    }
}
