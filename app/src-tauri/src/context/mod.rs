//! Screen context captured at the moment the hotkey is pressed, before our panel shows.

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(windows)]
mod win;

pub mod screen;
#[cfg(windows)]
use win as platform;

/// Opaque handle to the window that had focus, so we can hand focus back on hide.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrevFocus(pub isize);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Snapshot {
    /// Display name of the frontmost app ("Visual Studio Code", "Code.exe").
    pub app: String,
    pub window_title: String,
    pub selected_text: String,
    /// Set when capture was limited, e.g. missing Accessibility permission.
    pub note: Option<String>,
    /// Folder the user is working in, inferred from the frontmost window (the open
    /// file's project, a terminal's directory, a file manager's folder). Empty: unknown.
    pub workspace: String,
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

#[cfg(windows)]
static COPY_FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Allow the next `capture` to read the selection by copying it (Windows, when UI
/// Automation has none). Only for the hotkeys: the user just pressed them in that app,
/// so sending it Ctrl+C is what they meant; not when the panel opens from the dock.
pub fn allow_copy_fallback() {
    #[cfg(windows)]
    COPY_FALLBACK.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(windows)]
pub(crate) fn take_copy_fallback() -> bool {
    COPY_FALLBACK.swap(false, std::sync::atomic::Ordering::SeqCst)
}

pub fn capture() -> (Snapshot, PrevFocus) {
    #[cfg(any(target_os = "macos", windows))]
    {
        let (mut snap, prev, raw_workspace) = platform::capture();
        snap.workspace = raw_workspace
            .or_else(|| path_in_text(&snap.window_title))
            .and_then(|p| workspace_from(&p))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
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

/// Lightweight desktop sample collected by the ambient companion loop (never reads
/// selected text and never takes a screenshot).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AmbientSample {
    pub app: String,
    pub window_title: String,
    pub workspace: String,
    pub fullscreen: bool,
    pub idle_secs: u64,
    pub is_self: bool,
}

pub fn probe_ambient() -> AmbientSample {
    #[cfg(any(target_os = "macos", windows))]
    {
        let (mut sample, raw_workspace) = platform::probe_ambient();
        if !sample.is_self {
            sample.workspace = raw_workspace
                .or_else(|| path_in_text(&sample.window_title))
                .and_then(|p| workspace_from(&p))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        sample
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        AmbientSample::default()
    }
}

/// The window the user is working in right now (macOS: its app's pid; Windows: its
/// HWND), without reading any of its contents.
pub fn front() -> PrevFocus {
    #[cfg(any(target_os = "macos", windows))]
    return platform::front();
    #[cfg(not(any(target_os = "macos", windows)))]
    PrevFocus(0)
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

/// Turn a path from the frontmost window into a workspace folder: a file's folder,
/// widened to its git repository when there is one. The home folder itself and
/// filesystem roots are refused (too broad for an agent to search).
pub fn workspace_from(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = if path.is_dir() { path.to_path_buf() } else { path.parent()?.to_path_buf() };
    if !dir.is_dir() {
        return None;
    }
    let home = home_dir();
    let mut repo = None;
    for d in dir.ancestors() {
        if Some(d) == home.as_deref() || d.parent().is_none() {
            break;
        }
        if d.join(".git").exists() {
            repo = Some(d.to_path_buf());
            break;
        }
    }
    let ws = repo.unwrap_or(dir);
    let too_broad = Some(ws.as_path()) == home.as_deref() || ws.parent().is_none();
    (!too_broad).then_some(ws)
}

/// An absolute path that exists, mentioned in a window title ("D:\\proj\\a.txt - 记事本").
fn path_in_text(text: &str) -> Option<std::path::PathBuf> {
    let starts: Vec<usize> = text
        .char_indices()
        .filter(|&(i, c)| {
            (c == '/' && (i == 0 || text[..i].ends_with(' ')))
                || (c.is_ascii_alphabetic() && text[i + 1..].starts_with(":\\"))
        })
        .map(|(i, _)| i)
        .collect();
    for i in starts {
        let rest = &text[i..];
        let end = [" - ", " — ", " – ", " | "].iter().filter_map(|sep| rest.find(sep)).min().unwrap_or(rest.len());
        let p = std::path::PathBuf::from(rest[..end].trim());
        if p.is_absolute() && p.exists() {
            return Some(p);
        }
    }
    None
}

pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(Into::into)
}

/// Where the agent works when nothing better is known (created on first use).
pub fn fallback_workspace() -> std::path::PathBuf {
    home_dir().unwrap_or_else(std::env::temp_dir).join("RikkaWork")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn workspace_widens_to_git_root_and_refuses_home() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().find(|d| d.join(".git").exists()).unwrap().to_path_buf();
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert_eq!(workspace_from(&file), Some(repo.clone()));
        assert_eq!(workspace_from(&repo.join("app")), Some(repo));
        assert_eq!(workspace_from(&home_dir().unwrap()), None);
        assert_eq!(workspace_from(std::path::Path::new("/")), None);
    }

    #[test]
    fn finds_existing_absolute_path_in_title() {
        let dir = env!("CARGO_MANIFEST_DIR");
        assert_eq!(path_in_text(&format!("{dir} - 编辑器")), Some(PathBuf::from(dir)));
        assert_eq!(path_in_text("Cargo.toml — RikkaAgent"), None);
        assert_eq!(path_in_text("/definitely/not/here - x"), None);
    }
}
