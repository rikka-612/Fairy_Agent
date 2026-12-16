//! Only explicit creation events in this running turn confer deletion rights.
//! Never infer authorship from timestamps or import the old scan-based database.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(PartialEq, Eq)]
struct Fingerprint {
    created: SystemTime,
    modified: SystemTime,
    size: u64,
    hash: String,
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() { return None; }
    Some(Fingerprint {
        created: meta.created().ok()?,
        modified: meta.modified().ok()?,
        size: meta.len(),
        hash: hash_file(path).ok()?,
    })
}

#[derive(Default)]
pub struct AgentFiles(Mutex<HashMap<PathBuf, Fingerprint>>);

impl AgentFiles {
    pub fn record_created(&self, path: &str, workspace: &str) {
        let Some(p) = resolve_existing(path, workspace) else { return };
        let Some(initial) = fingerprint(&p) else { return };
        // A repeat notification must never bless subsequent user edits.
        self.0.lock().unwrap().entry(p).or_insert(initial);
    }

    pub fn allows_deletion(&self, workspace: &str, detail: &str) -> bool {
        let targets = deletion_targets(detail, workspace);
        if targets.is_empty() { return false; }
        let list = self.0.lock().unwrap();
        targets.iter().all(|target| {
            let Some(entry) = list.get(target) else { return false };
            fingerprint(target).as_ref() == Some(entry)
        })
    }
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

fn resolve_existing(raw: &str, workspace: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw != raw.trim() || workspace.is_empty() { return None; }
    let root = fs::canonicalize(workspace).ok()?;
    let path = root.join(raw);
    if !fs::symlink_metadata(&path).ok()?.is_file() { return None; }
    let resolved = fs::canonicalize(path).ok()?;
    resolved.starts_with(root).then_some(resolved)
}

fn deletion_targets(detail: &str, workspace: &str) -> Vec<PathBuf> {
    if detail.starts_with("delete-file: ") {
        // Never grant a mixed change or a request for broader filesystem access.
        return detail.lines().map(|line| {
            resolve_existing(line.strip_prefix("delete-file: ")?, workspace)
        }).collect::<Option<Vec<_>>>().unwrap_or_default();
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
        if raw.contains(['*', '?', '$', '[', ']', '{', '}', '`', '~', '%', '!', '\n', '\r']) { return Vec::new(); }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unchanged_explicit_adds_in_this_turn_are_eligible() {
        let root = std::env::temp_dir().join(format!("fairy-authorship-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let workspace = root.to_str().unwrap();
        let files = AgentFiles::default();
        fs::write(root.join("user"), "mine").unwrap();
        fs::write(root.join("agent"), "data").unwrap();
        files.record_created("agent", workspace);
        assert!(!files.allows_deletion(workspace, "rm user"));
        assert!(files.allows_deletion(workspace, "rm agent"));
        assert!(files.allows_deletion(workspace, "delete-file: agent"));
        assert!(!AgentFiles::default().allows_deletion(workspace, "rm agent"));
        assert!(!files.allows_deletion(workspace, "rm agent user"));
        assert!(!files.allows_deletion(workspace, "delete-file: agent\nupdate: user"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("agent"), root.join("link")).unwrap();
            assert!(!files.allows_deletion(workspace, "rm link"));
        }
        fs::write(root.join("agent"), "edit").unwrap();
        files.record_created("agent", workspace);
        assert!(!files.allows_deletion(workspace, "rm agent"));
        fs::remove_dir_all(root).unwrap();
    }
}
