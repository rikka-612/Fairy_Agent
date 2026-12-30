//! Screen context captured at the moment the hotkey is pressed, before our panel shows.

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub(crate) use win::{desktop_bgra, foreground_bgra};
#[cfg(windows)]
mod win_capture;
#[cfg(windows)]
pub(crate) use win_capture::WindowChanges;
#[cfg(windows)]
mod win_client;
#[cfg(any(windows, test))]
mod win_visible;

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
    /// Exact local file currently open in the frontmost window (e.g. a PDF, Word, PPT,
    /// or code file), captured silently so the model can read surrounding context on demand.
    pub file_path: String,
    /// Current web page URL when the frontmost window is a browser, captured silently
    /// so the model can fetch surrounding context on demand.
    pub url: String,
}

impl Snapshot {
    /// Stable key for the "same app" part of the follow-up rule.
    pub fn app_key(&self) -> &str {
        &self.app
    }

    pub fn is_empty(&self) -> bool {
        self.app.is_empty()
            && self.window_title.is_empty()
            && self.selected_text.is_empty()
            && self.file_path.is_empty()
            && self.url.is_empty()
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
        if !self.file_path.is_empty() {
            s += &format!("<file_path>{}</file_path>\n", self.file_path);
        }
        if !self.url.is_empty() {
            s += &format!("<url>{}</url>\n", self.url);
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

static COPY_FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Allow the next `capture` to read the selection by copying it (Windows, when UI
/// Automation has none). Only for the hotkeys: the user just pressed them in that app,
/// so sending it Ctrl+C is what they meant; not when the panel opens from the dock.
pub fn allow_copy_fallback() {
    COPY_FALLBACK.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[allow(dead_code)]
pub(crate) fn take_copy_fallback() -> bool {
    COPY_FALLBACK.swap(false, std::sync::atomic::Ordering::SeqCst)
}

pub fn capture() -> (Snapshot, PrevFocus) {
    #[cfg(any(target_os = "macos", windows))]
    {
        let (mut snap, prev, raw_workspace) = platform::capture();
        // If a browser is viewing a local file (e.g. a PDF via file:///...), treat it as file_path.
        if snap.file_path.is_empty() && snap.url.starts_with("file://") {
            if let Some(p) = file_url_to_local_path(&snap.url) {
                if p.is_file() {
                    snap.file_path = p.to_string_lossy().into_owned();
                    snap.url.clear();
                }
            }
        }
        // Fall back to raw_workspace (if it points to a file) or an absolute path in the window title.
        let title_path = path_in_text(&snap.window_title);
        if snap.file_path.is_empty() {
            if let Some(p) = raw_workspace.as_ref().filter(|p| p.is_file()).or_else(|| title_path.as_ref().filter(|p| p.is_file())) {
                snap.file_path = p.to_string_lossy().into_owned();
            }
        }
        snap.workspace = raw_workspace
            .or(title_path)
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

/// Decode a `file://` URL to a local filesystem path (works on both macOS and Windows).
pub(crate) fn file_url_to_local_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = if cfg!(windows) {
        url.strip_prefix("file:///").or_else(|| url.strip_prefix("file://"))?
    } else {
        url.strip_prefix("file://localhost").or_else(|| url.strip_prefix("file://"))?
    };
    // Drop query/fragment if any (e.g. `file:///a/b.pdf#page=3`).
    let rest = rest.split(['#', '?']).next().unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(if cfg!(windows) && bytes[i] == b'/' { b'\\' } else { bytes[i] });
        i += 1;
    }
    Some(String::from_utf8(out).ok()?.into())
}

/// Score how well a candidate file path matches the active window title.
/// Returns 0 when unrelated; higher means a stronger match (exact filename > stem).
#[allow(dead_code)]
pub(crate) fn title_match_score(path: &std::path::Path, window_title: &str) -> usize {
    let title_l = window_title.to_lowercase();
    if title_l.is_empty() {
        return 0;
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let name_l = name.to_lowercase();
        if name_l.chars().count() >= 3 && title_l.contains(&name_l) {
            return 1000 + name_l.len();
        }
    }
    if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
        let stem_l = stem.to_lowercase();
        if stem_l.chars().count() >= 3 && title_l.contains(&stem_l) {
            return 500 + stem_l.len();
        }
    }
    0
}

/// Common document / reading / code extensions used when disambiguating open files.
#[allow(dead_code)]
pub(crate) fn is_readable_doc_ext(ext: &str) -> bool {
    matches!(
        ext,
        "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "csv" | "tsv"
            | "rtf" | "odt" | "odp" | "ods" | "pages" | "key" | "numbers" | "wps" | "et" | "dps"
            | "epub" | "md" | "markdown" | "txt" | "tex" | "bib" | "ipynb"
            | "json" | "yaml" | "yml" | "toml" | "xml" | "html" | "htm"
            | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "java" | "go" | "swift" | "kt" | "rb" | "sh" | "sql"
    )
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

    #[test]
    fn prompt_block_includes_file_path_and_url() {
        let s = Snapshot {
            app: "Preview".into(),
            window_title: "paper.pdf".into(),
            file_path: "/Users/me/paper.pdf".into(),
            url: "https://arxiv.org/abs/2401.12345".into(),
            selected_text: "eigenvalue".into(),
            ..Default::default()
        };
        let block = s.to_prompt_block();
        assert!(block.contains("<file_path>/Users/me/paper.pdf</file_path>"));
        assert!(block.contains("<url>https://arxiv.org/abs/2401.12345</url>"));
        assert!(block.contains("<selected_text>\neigenvalue\n</selected_text>"));
    }

    #[test]
    fn title_match_prefers_exact_filename() {
        let p = PathBuf::from("/Users/me/docs/quantum_report.docx");
        assert!(title_match_score(&p, "quantum_report.docx - Word") > title_match_score(&p, "quantum_report - Word"));
        assert_eq!(title_match_score(&p, "unrelated.pdf"), 0);
    }
}
