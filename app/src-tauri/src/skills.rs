//! Skills for the background agent: installed into `<DSH_HOME>/skills/<name>/`, where the
//! dsh runtime's filesystem skill provider discovers them (verified: a skill placed there
//! shows up in the agent's skill catalog and is loaded with the `skill` tool).
//!
//! Fairy installs them on the user's request (`install_skill`): the source (a local
//! folder, `.zip` / `.skill` archive or `.md` file, or a GitHub / web URL) is fetched into
//! a staging area and validated, and a card under Fairy's reply shows what it is. Only the
//! user's click on that card installs it: a skill is standing instructions for an agent
//! that can run commands, so the model never approves one by itself.

use crate::App;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager};

const MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024;
const MAX_FILES: usize = 500;
/// Staged skills nobody confirmed are dropped after this long.
const STAGE_TTL_SECS: u64 = 7 * 24 * 3600;
const SCRIPT_EXTS: &[&str] = &["py", "sh", "bash", "ps1", "bat", "cmd", "js", "mjs", "ts", "rb", "pl", "exe", "dll", "so", "dylib"];

/// Tools that may only run in the user's own turns.
pub const USER_ONLY: &[&str] = &["install_skill", "remove_skill"];

fn dsh_home(app: &AppHandle) -> PathBuf {
    app.path().app_data_dir().unwrap_or_default().join("dsh-home")
}

fn skills_dir(app: &AppHandle) -> PathBuf {
    dsh_home(app).join("skills")
}

fn staging_dir(app: &AppHandle) -> PathBuf {
    dsh_home(app).join("skill-staging")
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.split('-').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// A name the runtime accepts, made from a folder or file name ("My Skill_v2" → "my-skill-v2").
fn kebab(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(64).collect()
}

/// `name` and `description` from a SKILL.md YAML front matter (simple `key: value` lines;
/// a folded `description: >` block is joined).
fn front_matter(md: &str) -> (Option<String>, Option<String>) {
    let md = md.trim_start_matches('\u{feff}');
    let mut lines = md.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut desc) = (None, None);
    let mut in_desc_block = false;
    let mut block = Vec::new();
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if in_desc_block {
            if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
                block.push(line.trim().to_string());
                continue;
            }
            in_desc_block = false;
            desc = Some(block.join(" ").trim().to_string());
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        match k.trim() {
            "name" => name = Some(v),
            "description" if v == ">" || v == "|" || v == ">-" || v == "|-" || v.is_empty() => {
                in_desc_block = true;
                block.clear();
            }
            "description" => desc = Some(v),
            _ => {}
        }
    }
    if in_desc_block {
        desc = Some(block.join(" ").trim().to_string());
    }
    (name.filter(|n| !n.is_empty()), desc.filter(|d| !d.is_empty()))
}

/// Body of a SKILL.md without its front matter.
fn body(md: &str) -> &str {
    let t = md.trim_start_matches('\u{feff}');
    if let Some(rest) = t.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            return rest[end + 4..].trim_start_matches(['\r', '\n']);
        }
    }
    t
}

fn new_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("s{:x}{}", crate::tasks::now_ms(), SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// Remove staged skills older than `STAGE_TTL_SECS`.
fn prune_staging(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > STAGE_TTL_SECS);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Where the source points to, once fetched: a directory tree to look for skills in.
struct Fetched {
    root: PathBuf,
    /// Look only below this relative path (a GitHub `tree/<ref>/<path>` URL).
    subpath: PathBuf,
}

fn safe_rel(p: &Path) -> bool {
    p.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Unpack a zip into `dest`, with size, count and path checks.
fn unzip(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("不是有效的 zip：{e}"))?;
    if zip.len() > MAX_FILES * 4 {
        return Err("压缩包里文件太多".into());
    }
    let mut total = 0u64;
    let mut count = 0usize;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| format!("读取压缩包失败：{e}"))?;
        let Some(rel) = f.enclosed_name() else { continue };
        if !safe_rel(&rel) || f.is_symlink() {
            continue;
        }
        let out = dest.join(&rel);
        if f.is_dir() {
            let _ = std::fs::create_dir_all(&out);
            continue;
        }
        count += 1;
        total += f.size();
        if count > MAX_FILES * 4 || total > MAX_TOTAL_BYTES * 4 {
            return Err("压缩包太大".into());
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut buf = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut buf).map_err(|e| format!("解压失败：{e}"))?;
        std::fs::write(&out, buf).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn copy_tree(src: &Path, dest: &Path, budget: &mut (u64, usize)) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(src).map_err(|e| format!("读不了 {}：{e}", src.display()))?.flatten() {
        let ft = e.file_type().map_err(|e| e.to_string())?;
        let name = e.file_name();
        if name == ".git" || ft.is_symlink() {
            continue;
        }
        let to = dest.join(&name);
        if ft.is_dir() {
            copy_tree(&e.path(), &to, budget)?;
        } else {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            budget.0 += len;
            budget.1 += 1;
            if budget.0 > MAX_TOTAL_BYTES || budget.1 > MAX_FILES {
                return Err(format!("太大了：skill 最多 {} 个文件、{} MB", MAX_FILES, MAX_TOTAL_BYTES / 1024 / 1024));
            }
            std::fs::copy(e.path(), &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

async fn download(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let r = http
        .get(url)
        .header("User-Agent", "RikkaAgent-skill-installer")
        .send()
        .await
        .map_err(|e| format!("下载失败（{url}）：{e}"))?;
    if !r.status().is_success() {
        return Err(format!("下载失败（{url}）：{}", r.status()));
    }
    if r.content_length().is_some_and(|n| n > MAX_TOTAL_BYTES * 2) {
        return Err("文件太大".into());
    }
    let bytes = r.bytes().await.map_err(|e| format!("下载失败：{e}"))?;
    if bytes.len() as u64 > MAX_TOTAL_BYTES * 2 {
        return Err("文件太大".into());
    }
    Ok(bytes.to_vec())
}

/// `https://github.com/o/r[/tree|blob/<ref>/<path>]` → (archive URL, subpath).
fn github(url: &str) -> Option<(String, PathBuf)> {
    let rest = url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("http://github.com/"))?;
    let rest = rest.split(['?', '#']).next()?.trim_end_matches('/');
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2 {
        return None;
    }
    let (owner, repo) = (parts[0], parts[1].trim_end_matches(".git"));
    let (reference, sub) = match parts.get(2) {
        Some(&"tree") | Some(&"blob") if parts.len() >= 4 => {
            let mut sub: Vec<&str> = parts[4..].to_vec();
            // A link to the SKILL.md itself means its folder.
            if parts[2] == "blob" && sub.last().is_some_and(|f| f.ends_with(".md")) {
                sub.pop();
            }
            (parts[3].to_string(), sub.join("/"))
        }
        _ => ("HEAD".to_string(), String::new()),
    };
    Some((format!("https://codeload.github.com/{owner}/{repo}/zip/{reference}"), PathBuf::from(sub)))
}

async fn fetch(app: &AppHandle, source: &str, work: &Path) -> Result<Fetched, String> {
    let raw = work.join("raw");
    std::fs::create_dir_all(&raw).map_err(|e| e.to_string())?;
    let s = source.trim().trim_matches('"');
    if s.starts_with("http://") || s.starts_with("https://") {
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(60)).connect_timeout(Duration::from_secs(10));
        if !app.state::<App>().cfg.use_proxy {
            b = b.no_proxy();
        }
        let http = b.build().map_err(|e| e.to_string())?;
        if let Some((zip_url, sub)) = github(s) {
            let bytes = download(&http, &zip_url).await?;
            unzip(&bytes, &raw)?;
            // codeload wraps everything in one "<repo>-<ref>/" folder.
            let mut entries = std::fs::read_dir(&raw).map_err(|e| e.to_string())?.flatten().filter(|e| e.path().is_dir());
            let top = match (entries.next(), entries.next()) {
                (Some(only), None) => only.path(),
                _ => raw.clone(),
            };
            return Ok(Fetched { root: top, subpath: sub });
        }
        let bytes = download(&http, s).await?;
        let lower = s.to_ascii_lowercase();
        let path_part = lower.split(['?', '#']).next().unwrap_or_default().to_string();
        if path_part.ends_with(".md") {
            let stem = path_part.rsplit('/').next().unwrap_or("skill").trim_end_matches(".md").to_string();
            let name = if stem == "skill" { "skill".to_string() } else { kebab(&stem) };
            let dir = raw.join(if name.is_empty() { "skill".into() } else { name });
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("SKILL.md"), bytes).map_err(|e| e.to_string())?;
        } else {
            unzip(&bytes, &raw)?;
        }
        return Ok(Fetched { root: raw, subpath: PathBuf::new() });
    }
    // A local path.
    let p = PathBuf::from(s);
    if !p.exists() {
        return Err(format!("找不到「{s}」：请给出完整路径或网址"));
    }
    if p.is_dir() {
        let mut budget = (0, 0);
        let dest = raw.join(p.file_name().map(|n| n.to_owned()).unwrap_or_else(|| "skill".into()));
        copy_tree(&p, &dest, &mut budget)?;
        return Ok(Fetched { root: raw, subpath: PathBuf::new() });
    }
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "zip" | "skill" => {
            let len = p.metadata().map(|m| m.len()).unwrap_or(0);
            if len > MAX_TOTAL_BYTES * 2 {
                return Err("文件太大".into());
            }
            let bytes = std::fs::read(&p).map_err(|e| e.to_string())?;
            unzip(&bytes, &raw)?;
        }
        "md" => {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("skill");
            let dir = raw.join(kebab(stem));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::copy(&p, dir.join("SKILL.md")).map_err(|e| e.to_string())?;
        }
        _ => return Err("支持的来源：skill 文件夹、.zip / .skill 压缩包、SKILL.md 文件，或 GitHub / 网页链接".into()),
    }
    Ok(Fetched { root: raw, subpath: PathBuf::new() })
}

/// Folders containing a SKILL.md under `root` (up to 5 levels).
fn find_skills(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if dir.join("SKILL.md").is_file() {
            out.push(dir);
            continue; // a skill's own subfolders are its resources
        }
        if depth >= 5 {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != ".git" {
                    stack.push((e.path(), depth + 1));
                }
            }
        }
    }
    out.sort();
    out
}

#[derive(Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Staged {
    id: String,
    name: String,
    description: String,
    source: String,
    files: Vec<(String, u64)>,
    /// SKILL.md without front matter, cut to a preview.
    body: String,
    warnings: Vec<String>,
    /// A skill of the same name is installed and would be replaced.
    replaces: bool,
}

fn list_files(dir: &Path, base: &Path, out: &mut Vec<(String, u64)>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                list_files(&p, base, out);
            } else {
                let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                out.push((rel, e.metadata().map(|m| m.len()).unwrap_or(0)));
            }
        }
    }
}

/// Fetch and validate `source` into the staging area. `pick`: which skill, when the source
/// holds several (a skills repository).
pub async fn stage(app: &AppHandle, source: &str, pick: Option<&str>) -> Result<Staged, String> {
    let staging = staging_dir(app);
    prune_staging(&staging);
    let id = new_id();
    let work = staging.join(&id);
    let result = stage_into(app, source, pick, &id, &work).await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&work);
    }
    result
}

async fn stage_into(app: &AppHandle, source: &str, pick: Option<&str>, id: &str, work: &Path) -> Result<Staged, String> {
    let fetched = fetch(app, source, work).await?;
    if !safe_rel(&fetched.subpath) && fetched.subpath != Path::new("") {
        return Err("链接里的路径不对".into());
    }
    let base = fetched.root.join(&fetched.subpath);
    if !base.exists() {
        return Err(format!("来源里没有「{}」这个目录", fetched.subpath.display()));
    }
    let found = find_skills(&base);
    let named: Vec<(PathBuf, String)> = found
        .into_iter()
        .map(|d| {
            let md = std::fs::read_to_string(d.join("SKILL.md")).unwrap_or_default();
            let n = front_matter(&md).0.unwrap_or_else(|| kebab(&d.file_name().unwrap_or_default().to_string_lossy()));
            (d, n)
        })
        .collect();
    let chosen = match (named.len(), pick.map(str::trim).filter(|p| !p.is_empty())) {
        (0, _) => return Err("来源里没有找到 SKILL.md：skill 是一个含 SKILL.md 的文件夹".into()),
        (1, None) => named[0].clone(),
        (_, Some(p)) => named
            .iter()
            .find(|(_, n)| n == p || kebab(p) == *n)
            .cloned()
            .ok_or_else(|| format!("里面没有叫「{p}」的 skill。有：{}", named.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join("、")))?,
        (_, None) => {
            return Err(format!(
                "这里有 {} 个 skill，请问用户要装哪个（再调用一次并传 name）：{}",
                named.len(),
                named.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join("、")
            ))
        }
    };
    let (dir, _) = chosen;
    let md = std::fs::read_to_string(dir.join("SKILL.md")).map_err(|_| "SKILL.md 不是文本文件".to_string())?;
    let (fm_name, desc) = front_matter(&md);
    let name = fm_name.map(|n| kebab(&n)).filter(|n| valid_name(n)).unwrap_or_else(|| kebab(&dir.file_name().unwrap_or_default().to_string_lossy()));
    if !valid_name(&name) {
        return Err("这个 skill 没有可用的名字（SKILL.md 开头的 name）".into());
    }
    let Some(description) = desc else {
        return Err("SKILL.md 开头缺少 description：助手靠它判断什么时候用这个 skill".into());
    };

    // Final layout: <work>/<name>/... (what gets moved into skills/ on confirmation).
    let ready = work.join("ready").join(&name);
    let mut budget = (0, 0);
    copy_tree(&dir, &ready, &mut budget)?;
    let _ = std::fs::remove_dir_all(work.join("raw"));

    let mut files = Vec::new();
    list_files(&ready, &ready, &mut files);
    files.sort();
    let mut warnings = Vec::new();
    let scripts: Vec<&str> = files
        .iter()
        .filter(|(f, _)| f.rsplit('.').next().is_some_and(|e| SCRIPT_EXTS.contains(&e.to_ascii_lowercase().as_str())))
        .map(|(f, _)| f.as_str())
        .collect();
    if !scripts.is_empty() {
        warnings.push(format!("含 {} 个脚本或程序（{}），助手按 skill 的说明可能会运行它们", scripts.len(), scripts.iter().take(4).cloned().collect::<Vec<_>>().join("、")));
    }
    let lower = md.to_lowercase();
    if ["curl ", "wget ", "invoke-webrequest", "rm -rf", "remove-item", "sudo ", "| sh", "| bash"].iter().any(|k| lower.contains(k)) {
        warnings.push("说明里有下载或删除类命令，安装前请看一眼".into());
    }
    let preview: String = body(&md).chars().take(6000).collect();
    let staged = Staged {
        id: id.to_string(),
        name: name.clone(),
        description: description.chars().take(600).collect(),
        source: source.trim().to_string(),
        files,
        body: preview,
        warnings,
        replaces: skills_dir(app).join(&name).exists(),
    };
    std::fs::write(work.join("meta.json"), serde_json::to_vec(&staged).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    crate::log!("skills: staged {name} from {}", staged.source);
    Ok(staged)
}

impl Staged {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn description(&self) -> &str {
        &self.description
    }
    pub fn replaces(&self) -> bool {
        self.replaces
    }
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }
}

fn load_staged(app: &AppHandle, id: &str) -> Option<Staged> {
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let raw = std::fs::read(staging_dir(app).join(id).join("meta.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// What the confirmation card shows.
#[tauri::command]
pub fn skill_preview(app: AppHandle, id: String) -> Option<Staged> {
    load_staged(&app, &id)
}

/// The user's click on the card: install (or drop) the staged skill.
#[tauri::command]
pub fn skill_confirm(app: AppHandle, id: String, allow: bool, msg_id: String) -> Result<String, String> {
    let staged = load_staged(&app, &id).ok_or("这个安装请求已经过期，请让 Fairy 重新准备")?;
    let work = staging_dir(&app).join(&id);
    let st = app.state::<App>();
    if !allow {
        let _ = std::fs::remove_dir_all(&work);
        st.fairy.set_form(&msg_id, &format!("skill_cancel:{}", staged.name));
        crate::fairy::main_changed(&app);
        return Ok("已取消".into());
    }
    let skills = skills_dir(&app);
    std::fs::create_dir_all(&skills).map_err(|e| e.to_string())?;
    let target = skills.join(&staged.name);
    if target.exists() {
        // Keep the replaced version for a moment's regret.
        let backup = dsh_home(&app).join("skill-trash").join(format!("{}-{}", staged.name, crate::tasks::now_ms()));
        let _ = std::fs::create_dir_all(backup.parent().unwrap_or(&skills));
        std::fs::rename(&target, &backup).map_err(|e| format!("替换旧版本失败：{e}"))?;
    }
    let ready = work.join("ready").join(&staged.name);
    if std::fs::rename(&ready, &target).is_err() {
        let mut budget = (0, 0);
        copy_tree(&ready, &target, &mut budget)?;
    }
    let _ = std::fs::remove_dir_all(&work);
    st.fairy.set_form(&msg_id, &format!("skill_done:{}", staged.name));
    crate::fairy::main_changed(&app);
    crate::log!("skills: installed {}", staged.name);
    Ok(format!("已安装 {}", staged.name))
}

/// Skills that come with the app, installed for the background agent on first run.
/// A copy the user edited is left alone; one the user removed stays removed
/// (`defaults-removed`); an unedited copy follows the app's newer version.
const DEFAULTS: &[(&str, &str)] = &[
    ("literature-review", include_str!("../skills/literature-review/SKILL.md")),
    ("paper-reading", include_str!("../skills/paper-reading/SKILL.md")),
    ("web-research", include_str!("../skills/web-research/SKILL.md")),
    ("academic-writing", include_str!("../skills/academic-writing/SKILL.md")),
];
/// In an installed default's folder: the hash of the version written there.
const DEFAULT_MARK: &str = ".fairy-default";

fn content_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn removed_defaults_path(home: &Path) -> PathBuf {
    home.join("defaults-removed")
}

pub fn install_defaults(app: &AppHandle) {
    sync_defaults(&dsh_home(app));
}

/// The defaults also go to Codex app-server's home (`$CODEX_HOME/skills`), for agent
/// tasks run on the ChatGPT plan (dsh.rs `codex_app_turn`).
pub(crate) fn sync_defaults_into(home: &Path) {
    sync_defaults(home);
}

fn sync_defaults(home: &Path) {
    let removed = std::fs::read_to_string(removed_defaults_path(home)).unwrap_or_default();
    for (name, md) in DEFAULTS {
        if removed.lines().any(|l| l.trim() == *name) {
            continue;
        }
        let dir = home.join("skills").join(name);
        let mark = dir.join(DEFAULT_MARK);
        let new = content_hash(md);
        if dir.exists() {
            // The user's own skill of that name, or a copy they edited: leave it.
            let Ok(written) = std::fs::read_to_string(&mark) else { continue };
            let current = std::fs::read_to_string(dir.join("SKILL.md")).map(|t| content_hash(&t)).unwrap_or_default();
            if current != written.trim() || current == new {
                continue;
            }
        }
        let wrote = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(dir.join("SKILL.md"), md))
            .and_then(|_| std::fs::write(&mark, &new));
        match wrote {
            Ok(()) => crate::log!("skills: default {name} installed"),
            Err(e) => crate::log!("skills: installing default {name} failed: {e}"),
        }
    }
}

/// Installed skills: `(name, description)`.
fn installed(app: &AppHandle) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(skills_dir(app)) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let md = if p.is_dir() { p.join("SKILL.md") } else { p.clone() };
        let Ok(text) = std::fs::read_to_string(&md) else { continue };
        let fallback = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let (n, d) = front_matter(&text);
        out.push((n.unwrap_or(fallback), d.unwrap_or_default()));
    }
    out.sort();
    out
}

pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "list_skills",
            "description": "列出已经给后台助手装上的 skill（技能说明包）。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "install_skill",
            "description": "给后台助手安装一个 skill（含 SKILL.md 的技能说明包）。来源可以是本地文件夹、.zip/.skill 压缩包、SKILL.md 文件路径，或 GitHub / 网页链接。调用后会先下载并检查，在你这条回复下面显示一张确认卡片（名称、说明、文件、内容），用户点「安装」才会真正装上。",
            "parameters": {"type": "object", "properties": {
                "source": {"type": "string", "description": "本地路径或 http(s) 链接，如 https://github.com/anthropics/skills/tree/main/skills/pdf"},
                "name": {"type": "string", "description": "来源里有多个 skill 时，要装的那个的名字"}
            }, "required": ["source"]}
        }}),
        json!({"type": "function", "function": {
            "name": "remove_skill",
            "description": "卸载一个已安装的 skill（用户明确要求时）。",
            "parameters": {"type": "object", "properties": {
                "name": {"type": "string"}
            }, "required": ["name"]}
        }}),
    ]
}

/// `list_skills` / `remove_skill` (`install_skill` is staged by the turn: it needs the card).
pub fn run_tool(app: &AppHandle, name: &str, args: &Value) -> String {
    match name {
        "list_skills" => {
            let list = installed(app);
            if list.is_empty() {
                "还没有安装任何 skill（后台助手自带几个 Office 文档相关的 skill）。".into()
            } else {
                list.iter().map(|(n, d)| format!("- {n}：{}", d.chars().take(120).collect::<String>())).collect::<Vec<_>>().join("\n")
            }
        }
        "remove_skill" => {
            let n = args["name"].as_str().unwrap_or_default().trim().to_string();
            if !valid_name(&n) {
                return format!("没有叫「{n}」的 skill。");
            }
            let dir = skills_dir(app);
            let target = [dir.join(&n), dir.join(format!("{n}.md"))].into_iter().find(|p| p.exists());
            let Some(target) = target else { return format!("没有叫「{n}」的 skill。") };
            if target.join(DEFAULT_MARK).exists() {
                // A default the user removed: do not bring it back on the next start.
                let path = removed_defaults_path(&dsh_home(app));
                let mut list = std::fs::read_to_string(&path).unwrap_or_default();
                list.push_str(&format!("{n}\n"));
                let _ = std::fs::write(&path, list);
            }
            let trash = dsh_home(app).join("skill-trash");
            let _ = std::fs::create_dir_all(&trash);
            match std::fs::rename(&target, trash.join(format!("{n}-{}", crate::tasks::now_ms()))) {
                Ok(()) => format!("已卸载 {n}（新的任务里就不会再用它了）。"),
                Err(e) => format!("卸载失败：{e}"),
            }
        }
        _ => format!("工具 {name} 不可用。"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn defaults_install_update_and_respect_edits_and_removals() {
        let home = std::env::temp_dir().join(format!("fairy-skill-defaults-{}", crate::tasks::now_ms()));
        sync_defaults(&home);
        let lit = home.join("skills/literature-review");
        assert!(lit.join("SKILL.md").exists() && lit.join(DEFAULT_MARK).exists());
        let (name, desc) = front_matter(&std::fs::read_to_string(lit.join("SKILL.md")).unwrap());
        assert_eq!(name.as_deref(), Some("literature-review"));
        assert!(desc.is_some_and(|d| d.contains("文献")));
        // An unedited old version is updated.
        std::fs::write(lit.join("SKILL.md"), "old").unwrap();
        std::fs::write(lit.join(DEFAULT_MARK), content_hash("old")).unwrap();
        sync_defaults(&home);
        assert_ne!(std::fs::read_to_string(lit.join("SKILL.md")).unwrap(), "old");
        // An edited copy is kept.
        std::fs::write(lit.join("SKILL.md"), "my edits").unwrap();
        sync_defaults(&home);
        assert_eq!(std::fs::read_to_string(lit.join("SKILL.md")).unwrap(), "my edits");
        // A removed default stays removed.
        std::fs::remove_dir_all(home.join("skills/paper-reading")).unwrap();
        std::fs::write(removed_defaults_path(&home), "paper-reading\n").unwrap();
        sync_defaults(&home);
        assert!(!home.join("skills/paper-reading").exists());
        // Every default has valid front matter.
        for (n, md) in DEFAULTS {
            assert!(valid_name(n));
            assert_eq!(front_matter(md).0.as_deref(), Some(*n));
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    use super::*;

    #[test]
    fn parses_front_matter_including_folded_description() {
        let md = "---\nname: pdf-tools\ndescription: >\n  Work with PDFs.\n  Extract text.\nlicense: MIT\n---\n# Body\n";
        assert_eq!(front_matter(md), (Some("pdf-tools".into()), Some("Work with PDFs. Extract text.".into())));
        assert_eq!(body(md), "# Body\n");
        assert_eq!(front_matter("# no front matter"), (None, None));
        assert_eq!(front_matter("---\nname: \"x-y\"\ndescription: 'Does X'\n---\n"), (Some("x-y".into()), Some("Does X".into())));
    }

    #[test]
    fn names_follow_the_runtime_rule() {
        assert!(valid_name("pdf") && valid_name("office-docx-2"));
        assert!(!valid_name("PDF") && !valid_name("a--b") && !valid_name("-a") && !valid_name(""));
        assert_eq!(kebab("My Skill_v2"), "my-skill-v2");
    }

    #[test]
    fn github_urls_map_to_archives_and_subpaths() {
        assert_eq!(
            github("https://github.com/anthropics/skills/tree/main/skills/pdf"),
            Some(("https://codeload.github.com/anthropics/skills/zip/main".into(), PathBuf::from("skills/pdf")))
        );
        assert_eq!(
            github("https://github.com/o/r/blob/dev/a/SKILL.md"),
            Some(("https://codeload.github.com/o/r/zip/dev".into(), PathBuf::from("a")))
        );
        assert_eq!(github("https://github.com/o/r.git"), Some(("https://codeload.github.com/o/r/zip/HEAD".into(), PathBuf::new())));
        assert_eq!(github("https://example.com/x"), None);
    }

    #[test]
    fn finds_skill_folders_but_not_inside_a_skill() {
        let root = std::env::temp_dir().join(format!("rikka-skills-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["a", "b/c", "a/scripts"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("a/SKILL.md"), "x").unwrap();
        std::fs::write(root.join("a/scripts/SKILL.md"), "x").unwrap();
        std::fs::write(root.join("b/c/SKILL.md"), "x").unwrap();
        let found: Vec<_> = find_skills(&root).iter().map(|p| p.strip_prefix(&root).unwrap().to_path_buf()).collect();
        assert_eq!(found, vec![PathBuf::from("a"), PathBuf::from("b/c")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
