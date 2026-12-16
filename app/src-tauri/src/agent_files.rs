//! Files created by agent tasks. Deleting an unchanged agent-created file does not
//! need another confirmation from the user; deleting the user's own file still does.

use crate::db::DocStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const DOC: &str = "agent_files";
const MAX_ENTRIES: usize = 5000;
const SKEW_MS: u64 = 3000;
const SCAN_BUDGET: usize = 20_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentFile {
    path: String,
    task_id: String,
    created_ms: u64,
    size: u64,
    hash: String,
}

pub struct AgentFiles {
    doc: DocStore,
    list: Mutex<Vec<AgentFile>>,
}

impl AgentFiles {
    pub fn load(db: std::sync::Arc<crate::db::Db>) -> Self {
        let doc = DocStore::new(db, DOC);
        let mut list: Vec<AgentFile> = doc.load(None).unwrap_or_default();
        list.retain(|f| Path::new(&f.path).is_file());
        Self { doc, list: Mutex::new(list) }
    }
    /// Remember a file the agent just created/added. `path` may be relative to the workspace.
    pub fn record_created(&self, path: &str, workspace: &str, task_id: &str) {
        let Some(p) = resolve_existing(path, workspace) else { return };
        let Ok(meta) = fs::symlink_metadata(&p) else { return };
        if !meta.is_file() || meta.file_type().is_symlink() { return; }
        let Ok(hash) = hash_file(&p) else { return };
        let key = path_key(&p);
        let entry = AgentFile {
            path: key.clone(),
            task_id: task_id.to_string(),
            created_ms: file_created_ms(&meta).unwrap_or_else(now_ms),
            size: meta.len(),
            hash,
        };
        let mut list = self.list.lock().unwrap();
        if let Some(old) = list.iter_mut().find(|e| e.path == key) {
            *old = entry;
        } else {
            list.push(entry);
        }
        trim(&mut list);
        self.doc.save(&*list);
    }

    /// Discover files created under the workspace since the task started (covers files
    /// created by shell commands, which do not emit add file events).
    pub fn refresh_workspace(&self, workspace: &str, task_id: &str, started_ms: u64) {
        let root = Path::new(workspace);
        if !root.is_dir() { return; }
        let since = started_ms.saturating_sub(SKEW_MS);
        let mut found = Vec::new();
        let mut budget = SCAN_BUDGET;
        walk_created(root, root, since, &mut found, &mut budget);
        if found.is_empty() { return; }
        let mut list = self.list.lock().unwrap();
        let mut known: HashSet<String> = list.iter().map(|e| e.path.clone()).collect();
        let mut changed = false;
        for p in found {
            let Some(key) = path_key_opt(&p) else { continue };
            if known.contains(&key) { continue; }
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            if !meta.is_file() || meta.file_type().is_symlink() { continue; }
            let Ok(hash) = hash_file(&p) else { continue };
            known.insert(key.clone());
            list.push(AgentFile {
                path: key,
                task_id: task_id.to_string(),
                created_ms: file_created_ms(&meta).unwrap_or_else(now_ms),
                size: meta.len(),
                hash,
            });
            changed = true;
        }
        if changed {
            trim(&mut list);
            self.doc.save(&*list);
        }
    }
    /// The agent edited a file it already created; keep its fingerprint current.
    pub fn refresh_existing(&self, path: &str, workspace: &str) {
        let Some(p) = resolve_existing(path, workspace) else { return };
        let Ok(meta) = fs::symlink_metadata(&p) else { return };
        if !meta.is_file() || meta.file_type().is_symlink() { return; }
        let key = path_key(&p);
        let mut list = self.list.lock().unwrap();
        if !list.iter().any(|e| e.path == key) { return; }
        let Ok(hash) = hash_file(&p) else { return };
        if let Some(old) = list.iter_mut().find(|e| e.path == key) {
            old.size = meta.len();
            old.hash = hash;
            self.doc.save(&*list);
        }
    }

    /// True only when every target of this delete request is a regular file that this
    /// agent created and that has not changed since it was recorded.
    pub fn allows_deletion(&self, workspace: &str, task_id: &str, started_ms: u64, detail: &str) -> bool {
        let targets = deletion_targets(detail, workspace);
        if targets.is_empty() { return false; }
        self.refresh_workspace(workspace, task_id, started_ms);
        let list = self.list.lock().unwrap();
        targets.iter().all(|target| {
            let Ok(meta) = fs::symlink_metadata(target) else { return false };
            if !meta.is_file() || meta.file_type().is_symlink() { return false; }
            let key = path_key(target);
            let Some(entry) = list.iter().rev().find(|e| e.path == key) else { return false };
            entry.size == meta.len() && hash_file(target).is_ok_and(|h| h == entry.hash)
        })
    }
}

fn trim(list: &mut Vec<AgentFile>) {
    if list.len() > MAX_ENTRIES {
        let drop = list.len() - MAX_ENTRIES;
        list.drain(0..drop);
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn system_time_ms(t: SystemTime) -> Option<u64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

fn file_created_ms(meta: &fs::Metadata) -> Option<u64> {
    meta.created().ok().and_then(system_time_ms)
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn path_key(path: &Path) -> String {
    path_key_opt(path).unwrap_or_default()
}

fn path_key_opt(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string();
    if clean.is_empty() { return None; }
    Some(if cfg!(any(target_os = "windows", target_os = "macos")) { clean.to_lowercase() } else { clean })
}
fn trim_quotes(raw: &str) -> &str {
    raw.trim().trim_matches(|c| c == '"' || c == '\'')
}

fn resolve_existing(raw: &str, workspace: &str) -> Option<PathBuf> {
    let raw = trim_quotes(raw);
    if raw.is_empty() { return None; }
    let p = Path::new(raw);
    let joined = if p.is_absolute() { p.to_path_buf() } else { Path::new(workspace).join(p) };
    let canonical = fs::canonicalize(&joined).ok()?;
    let s = canonical.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        Some(PathBuf::from(stripped))
    } else {
        Some(canonical)
    }
}
fn walk_created(dir: &Path, root: &Path, since: u64, out: &mut Vec<PathBuf>, budget: &mut usize) {
    if *budget == 0 { return; }
    let Ok(meta) = fs::symlink_metadata(dir) else { return };
    if meta.file_type().is_symlink() || !meta.is_dir() { return; }
    if dir != root {
        let recent = |t: Option<SystemTime>| t.and_then(system_time_ms).is_some_and(|ms| ms >= since);
        if !recent(meta.created().ok()) && !recent(meta.modified().ok()) { return; }
    }
    let Ok(iter) = fs::read_dir(dir) else { return };
    for entry in iter.flatten() {
        if *budget == 0 { return; }
        *budget -= 1;
        let p = entry.path();
        let Ok(md) = fs::symlink_metadata(&p) else { continue };
        if md.file_type().is_symlink() { continue; }
        if md.is_dir() {
            walk_created(&p, root, since, out, budget);
        } else if md.is_file() && file_created_ms(&md).is_some_and(|ms| ms >= since) {
            out.push(p);
        }
    }
}
/// Extract the files a delete request wants to remove. Anything that is not an
/// unambiguous single file-delete command returns empty (so the user is still asked).
fn deletion_targets(detail: &str, workspace: &str) -> Vec<PathBuf> {
    let deletes: Vec<&str> = detail
        .lines()
        .filter_map(|line| line.trim().strip_prefix("delete-file:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !deletes.is_empty() {
        let mut out = Vec::new();
        for raw in deletes {
            let Some(p) = resolve_existing(raw, workspace) else { return Vec::new() };
            out.push(p);
        }
        return out;
    }
    simple_delete_command(detail, workspace)
}
fn simple_delete_command(command: &str, workspace: &str) -> Vec<PathBuf> {
    let Some(words) = split_command(command) else { return Vec::new() };
    if words.is_empty() { return Vec::new(); }
    let program = words[0].rsplit(['/', '\\']).next().unwrap_or(&words[0]).to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    // Unwrap a shell launched only to run one simple command (we still reject any
    // operator or compound script inside it).
    if matches!(program, "powershell" | "pwsh" | "cmd" | "bash" | "sh" | "zsh") {
        let mut start = None;
        for (idx, word) in words.iter().enumerate().skip(1) {
            let lower = word.to_ascii_lowercase();
            if matches!(lower.as_str(), "-command" | "-c" | "-lc" | "-ic" | "/c") {
                start = Some(idx + 1);
                break;
            }
        }
        let Some(start) = start else { return Vec::new() };
        if start >= words.len() { return Vec::new(); }
        let script = words[start..].join(" ");
        return simple_delete_command(&script, workspace);
    }
    let mut paths: Vec<&str> = Vec::new();
    let mut i = 1;
    match program {
        "rm" | "unlink" => {
            let mut after_dash = false;
            while i < words.len() {
                let w = words[i].as_str();
                i += 1;
                if !after_dash && w == "--" { after_dash = true; continue; }
                if !after_dash && w.starts_with('-') {
                    if w == "--recursive" || w.chars().skip(1).any(|c| c == 'r' || c == 'R') {
                        return Vec::new();
                    }
                    continue;
                }
                paths.push(w);
            }
        }
        "remove-item" => {
            while i < words.len() {
                let w = words[i].as_str();
                i += 1;
                let lower = w.to_ascii_lowercase();
                if lower == "-recurse" || lower == "-r" || lower.starts_with("-include") || lower.starts_with("-filter") {
                    return Vec::new();
                }
                if lower == "-path" || lower == "-literalpath" {
                    if i >= words.len() { return Vec::new(); }
                    paths.push(words[i].as_str());
                    i += 1;
                    continue;
                }
                if w.starts_with('-') { continue; }
                paths.push(w);
            }
        }
        "del" | "erase" => {
            while i < words.len() {
                let w = words[i].as_str();
                i += 1;
                if w.starts_with('/') {
                    if w.to_ascii_lowercase().contains('s') { return Vec::new(); }
                    continue;
                }
                paths.push(w);
            }
        }
        _ => return Vec::new(),
    }
    if paths.is_empty() { return Vec::new(); }
    let mut out = Vec::new();
    for raw in paths {
        if raw.contains('*') || raw.contains('?') || raw.contains('$') { return Vec::new(); }
        let Some(p) = resolve_existing(raw, workspace) else { return Vec::new() };
        out.push(p);
    }
    out
}
/// Conservative word splitter for a single simple command. Any shell operator or
/// substitution outside quotes rejects the whole command.
fn split_command(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' if quote.is_none() => quote = Some(c),
            c if quote == Some(c) => quote = None,
            '\\' if quote.is_none() => {
                match chars.peek().copied() {
                    Some(n) if n.is_whitespace() || n == '\\' || n == '\'' || n == '"' => {
                        current.push(chars.next().unwrap());
                    }
                    _ => current.push('\\'),
                }
            }
            c if quote.is_none() && (c == ';' || c == '|' || c == '&' || c == '<' || c == '>' || c == '`' || c == '$' || c == '(' || c == ')' || c == '\n') => {
                return None;
            }
            c if quote.is_none() && c.is_whitespace() => {
                if !current.is_empty() { words.push(std::mem::take(&mut current)); }
            }
            _ => current.push(c),
        }
    }
    if quote.is_some() { return None; }
    if !current.is_empty() { words.push(current); }
    Some(words)
}
