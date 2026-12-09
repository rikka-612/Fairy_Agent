//! Files: find them (the system's search index first, a walk of the user's folders when
//! that has nothing), list a folder, open or reveal, move / copy / rename / make folders /
//! move to the trash (never deleted outright), undo the last batch, zip and unzip.

use super::{expand, home, unique_path};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const KINDS: &[(&str, &[&str])] = &[
    ("image", &["png", "jpg", "jpeg", "gif", "heic", "webp", "bmp", "tif", "tiff", "svg", "raw", "cr2", "nef", "dng"]),
    ("pdf", &["pdf"]),
    ("document", &["doc", "docx", "pdf", "txt", "md", "rtf", "pages", "odt", "wps", "tex"]),
    ("spreadsheet", &["xls", "xlsx", "csv", "numbers", "ods", "et"]),
    ("presentation", &["ppt", "pptx", "key", "odp", "dps"]),
    ("video", &["mp4", "mov", "mkv", "avi", "wmv", "flv", "webm", "m4v"]),
    ("audio", &["mp3", "wav", "m4a", "flac", "aac", "ogg", "wma", "aiff"]),
    ("archive", &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz"]),
    ("code", &["rs", "py", "js", "ts", "tsx", "java", "c", "cpp", "h", "go", "swift", "kt", "rb", "php", "cs", "sh", "ps1"]),
];

fn kind_ok(path: &Path, kind: &str) -> bool {
    if kind.is_empty() {
        return true;
    }
    if kind == "folder" {
        return path.is_dir();
    }
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    KINDS.iter().find(|(k, _)| *k == kind).is_none_or(|(_, exts)| exts.contains(&ext.as_str()))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn skip_component(name: &str) -> bool {
    name.starts_with('.')
        || matches!(name, "node_modules" | "Library" | "AppData" | "target" | "__pycache__" | "$RECYCLE.BIN" | "System Volume Information")
}

fn hidden_path(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str().to_str().is_some_and(skip_component))
}

pub fn format_size(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{:.1} KB", n as f64 / 1024.0),
        n if n < 1024 * 1024 * 1024 => format!("{:.1} MB", n as f64 / 1048576.0),
        n => format!("{:.2} GB", n as f64 / 1073741824.0),
    }
}

fn describe(p: &Path) -> String {
    let meta = std::fs::metadata(p).ok();
    let when = meta.as_ref().and_then(|m| m.modified().ok())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    let size = meta.as_ref().filter(|m| m.is_file()).map(|m| format_size(m.len())).unwrap_or_else(|| "文件夹".into());
    format!("{}｜{size}｜{when}", p.display())
}

/// Candidates from the system's search index (Spotlight / Windows Search).
fn index_search(query: &str, scope: &Path, days: u64) -> Result<Vec<PathBuf>, String> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("/usr/bin/mdfind");
        // By time alone, the whole home folder is mostly caches: look where people keep files.
        let home = super::home().unwrap_or_default();
        if query.is_empty() && scope == home {
            for d in ["Desktop", "Documents", "Downloads", "Pictures", "Movies", "Music"] {
                if home.join(d).is_dir() {
                    cmd.arg("-onlyin").arg(home.join(d));
                }
            }
        } else {
            cmd.arg("-onlyin").arg(scope);
        }
        if query.is_empty() {
            cmd.arg(format!("kMDItemFSContentChangeDate >= $time.today(-{})", days.max(1)));
        } else {
            cmd.arg(query);
        }
        let out = super::output_with_timeout(cmd, Duration::from_secs(15))?;
        Ok(String::from_utf8_lossy(&out).lines().take(20000).map(PathBuf::from).collect())
    }
    #[cfg(windows)]
    {
        let script = r#"
$q = $env:FAIRY_Q; $scope = $env:FAIRY_SCOPE.Replace('\','/'); $days = [int]$env:FAIRY_DAYS
$c = New-Object -ComObject ADODB.Connection
$c.Open("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';")
$w = @("SCOPE='file:$scope'")
if ($q) { $e = $q.Replace("'", "''").Replace('"', ''); $w += "(System.FileName LIKE '%$e%' OR CONTAINS('`"$e`"'))" }
if ($days -gt 0) { $d = (Get-Date).AddDays(-$days).ToUniversalTime().ToString('yyyy-MM-dd HH:mm:ss'); $w += "System.DateModified >= '$d'" }
$rs = $c.Execute("SELECT TOP 1500 System.ItemPathDisplay FROM SYSTEMINDEX WHERE " + ($w -join ' AND ') + " ORDER BY System.DateModified DESC")
while (-not $rs.EOF) { $rs.Fields.Item(0).Value; $rs.MoveNext() }
"#;
        let scope_s = scope.to_string_lossy().to_string();
        let days_s = days.to_string();
        let out = super::powershell(script, &[("FAIRY_Q", query), ("FAIRY_SCOPE", &scope_s), ("FAIRY_DAYS", &days_s)], Duration::from_secs(20))?;
        Ok(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (query, scope, days);
        Err("没有系统搜索".into())
    }
}

/// Walk `roots` for names containing every term of `query` (or anything recent).
fn walk_search(roots: &[PathBuf], query: &str, days: u64, kind: &str, limit: usize) -> Vec<PathBuf> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let since = (days > 0).then(|| SystemTime::now() - Duration::from_secs(days * 86400));
    let started = Instant::now();
    let mut out = Vec::new();
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        if started.elapsed() > Duration::from_secs(10) || visited > 400_000 || out.len() >= limit * 20 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            visited += 1;
            let name = e.file_name().to_string_lossy().to_string();
            if skip_component(&name) {
                continue;
            }
            let p = e.path();
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            let lower = name.to_lowercase();
            let name_ok = !terms.is_empty() && terms.iter().all(|t| lower.contains(t));
            let recent_ok = terms.is_empty() && since.is_some_and(|s| modified(&p).is_some_and(|m| m >= s)) && !is_dir;
            if (name_ok || recent_ok) && kind_ok(&p, kind) && since.is_none_or(|s| modified(&p).is_some_and(|m| m >= s)) {
                out.push(p.clone());
            }
            if is_dir && depth < 8 {
                stack.push((p, depth + 1));
            }
        }
    }
    out
}

pub fn find_files(args: &Value) -> Result<String, String> {
    let query = args["query"].as_str().unwrap_or_default().trim().to_string();
    let kind = args["kind"].as_str().unwrap_or_default().trim().to_string();
    let days = args["modified_within_days"].as_u64().unwrap_or(0);
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    if query.is_empty() && days == 0 {
        return Err("请给出 query（文件名或内容里的词），或 modified_within_days（最近几天改过的）。".into());
    }
    let home = home().ok_or("找不到用户主目录")?;
    let folder = args["folder"].as_str().map(expand).filter(|p| p.is_dir());
    let scope = folder.clone().unwrap_or_else(|| home.clone());
    let since = (days > 0).then(|| SystemTime::now() - Duration::from_secs(days * 86400));
    let keep = |p: &PathBuf| {
        p.exists() && (folder.is_some() || !hidden_path(p.strip_prefix(&home).unwrap_or(p)))
            && kind_ok(p, &kind)
            && since.is_none_or(|s| modified(p).is_some_and(|m| m >= s))
    };
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let name_hit = |p: &PathBuf| {
        let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        terms.iter().all(|t| n.contains(t))
    };
    let indexed: Vec<PathBuf> = index_search(&query, &scope, days).unwrap_or_default().into_iter().filter(|p| keep(p)).collect();
    // Names first: the index also matches words inside files, loosely.
    let (mut names, mut content): (Vec<PathBuf>, Vec<PathBuf>) = indexed.into_iter().partition(|p| terms.is_empty() || name_hit(p));
    if names.is_empty() {
        // The index can lag behind new files, or be off.
        let roots: Vec<PathBuf> = match &folder {
            Some(f) => vec![f.clone()],
            None => ["Desktop", "Documents", "Downloads", "Pictures", "Movies", "Videos", "Music"]
                .iter().map(|d| home.join(d)).filter(|p| p.is_dir()).collect(),
        };
        names = walk_search(&roots, &query, days, &kind, limit).into_iter().filter(|p| keep(p)).collect();
    }
    for list in [&mut names, &mut content] {
        list.sort_by_key(|p| std::cmp::Reverse(modified(p)));
        list.dedup();
    }
    content.retain(|p| !names.contains(p));
    if names.is_empty() && content.is_empty() {
        return Ok(format!("没找到（范围 {}）。可以换个关键词、放宽类型或时间。", scope.display()));
    }
    let mut out = String::new();
    if !names.is_empty() {
        let label = if terms.is_empty() { "符合条件的" } else { "文件名匹配的" };
        out += &format!("{label} {} 个（最近修改的在前{}）：\n", names.len(), if names.len() > limit { format!("，列出前 {limit} 个") } else { String::new() });
        for p in names.iter().take(limit) {
            out += &format!("- {}\n", describe(p));
        }
    }
    let room = if names.is_empty() { limit } else { (limit / 2).max(5) };
    if !content.is_empty() {
        out += &format!("内容里提到这些词的 {} 个（匹配较宽，仅供参考{}）：\n", content.len(), if content.len() > room { format!("，列出前 {room} 个") } else { String::new() });
        for p in content.iter().take(room) {
            out += &format!("- {}\n", describe(p));
        }
    }
    Ok(out)
}

pub(crate) fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), name.to_lowercase().chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

pub fn list_folder(args: &Value) -> Result<String, String> {
    let dir = expand(args["path"].as_str().unwrap_or_default());
    if !dir.is_dir() {
        return Err(format!("不是文件夹：{}", dir.display()));
    }
    let pattern = args["pattern"].as_str().unwrap_or("*").trim();
    let pattern = if pattern.is_empty() { "*" } else { pattern };
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir).map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| wildcard(pattern, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    match args["sort"].as_str().unwrap_or("name") {
        "modified" => entries.sort_by_key(|p| std::cmp::Reverse(modified(p))),
        "size" => entries.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))),
        _ => entries.sort(),
    }
    let total = entries.len();
    let mut out = format!("{} 里有 {total} 项{}：\n", dir.display(), if pattern != "*" { format!("匹配 {pattern}") } else { String::new() });
    for p in entries.iter().take(300) {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let line = describe(p);
        let rest = line.split_once('｜').map(|x| x.1).unwrap_or_default();
        out += &format!("- {name}{}｜{rest}\n", if p.is_dir() { "/" } else { "" });
    }
    if total > 300 {
        out += &format!("…另有 {} 项未列出，可用 pattern 筛选\n", total - 300);
    }
    Ok(out)
}

pub fn open_path(args: &Value) -> Result<String, String> {
    let p = expand(args["path"].as_str().unwrap_or_default());
    if !p.exists() {
        return Err(format!("找不到：{}", p.display()));
    }
    let reveal = args["reveal"].as_bool().unwrap_or(false);
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("/usr/bin/open");
        if reveal {
            c.arg("-R");
        }
        c.arg(&p).spawn().map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("explorer.exe");
        if reveal {
            c.raw_arg(format!("/select,\"{}\"", p.display()));
        } else {
            c.arg(&p);
        }
        c.spawn().map_err(|e| e.to_string())?;
    }
    Ok(format!("已{}：{}", if reveal { "在文件夹中显示" } else { "打开" }, p.display()))
}

// ---------- recent files ----------

fn screenshot_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![super::shots::pictures_dir()];
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/defaults").args(["read", "com.apple.screencapture", "location"]).output();
        let custom = out.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty());
        dirs.push(custom.map(|c| expand(&c)).unwrap_or_else(|| home.join("Desktop")));
    }
    #[cfg(windows)]
    for d in ["Pictures\\Screenshots", "OneDrive\\Pictures\\Screenshots", "OneDrive\\图片\\Screenshots", "Videos\\Captures"] {
        dirs.push(home.join(d));
    }
    dirs
}

fn is_screenshot_name(name: &str) -> bool {
    let l = name.to_lowercase();
    ["截屏", "截图", "屏幕快照", "screenshot", "screen shot", "cleanshot", "snipaste", "录屏", "屏幕录制", "screen recording"].iter().any(|k| l.contains(k))
}

fn newest_in(dirs: &[PathBuf], keep: impl Fn(&Path) -> bool, since: SystemTime) -> Vec<(PathBuf, SystemTime)> {
    let mut out: Vec<(PathBuf, SystemTime)> = dirs
        .iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| !p.file_name().unwrap_or_default().to_string_lossy().starts_with('.') && keep(p))
        .filter_map(|p| modified(&p).filter(|m| *m >= since).map(|m| (p, m)))
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// Files the user opened lately, newest first (macOS: Spotlight's last-used date;
/// Windows: the Recent folder's shortcuts).
fn recently_opened(home: &Path, days: u64) -> Vec<(PathBuf, String)> {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("/usr/bin/mdfind");
        c.arg("-onlyin").arg(home).arg(format!("kMDItemLastUsedDate >= $time.today(-{days})"));
        let paths: Vec<PathBuf> = super::output_with_timeout(c, Duration::from_secs(15))
            .map(|o| String::from_utf8_lossy(&o).lines().map(PathBuf::from).collect())
            .unwrap_or_default();
        let paths: Vec<PathBuf> = paths.into_iter()
            .filter(|p| p.is_file() && !hidden_path(p.strip_prefix(home).unwrap_or(p)) && !p.extension().is_some_and(|e| e == "app"))
            .take(400)
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let mut c = std::process::Command::new("/usr/bin/mdls");
        c.args(["-raw", "-name", "kMDItemLastUsedDate"]).args(&paths);
        let raw = super::output_with_timeout(c, Duration::from_secs(20)).unwrap_or_default();
        let dates: Vec<String> = String::from_utf8_lossy(&raw).split('\0').map(|s| s.trim().to_string()).collect();
        let mut out: Vec<(PathBuf, String)> = paths.into_iter().zip(dates.into_iter().chain(std::iter::repeat(String::new())))
            .map(|(p, d)| {
                // "2026-12-09 13:02:11 +0000" → local time.
                let local = chrono::DateTime::parse_from_str(&d, "%Y-%m-%d %H:%M:%S %z").map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
                (p, local)
            })
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1));
        out
    }
    #[cfg(windows)]
    {
        let _ = home;
        let script = format!(r#"
$sh = New-Object -ComObject WScript.Shell
$since = (Get-Date).AddDays(-{days})
Get-ChildItem "$env:APPDATA\Microsoft\Windows\Recent\*.lnk" | Where-Object {{ $_.LastWriteTime -ge $since }} | Sort-Object LastWriteTime -Descending | Select-Object -First 150 | ForEach-Object {{
  $t = $sh.CreateShortcut($_.FullName).TargetPath
  if ($t -and (Test-Path -LiteralPath $t -PathType Leaf)) {{ $t + '|' + $_.LastWriteTime.ToString('yyyy-MM-dd HH:mm') }}
}}"#);
        super::powershell(&script, &[], Duration::from_secs(30)).unwrap_or_default()
            .lines()
            .filter_map(|l| l.rsplit_once('|').map(|(p, t)| (PathBuf::from(p.trim()), t.trim().to_string())))
            .collect()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (home, days);
        Vec::new()
    }
}

pub fn recent_files(args: &Value) -> Result<String, String> {
    let which = args["which"].as_str().unwrap_or("all");
    let days = args["days"].as_u64().unwrap_or(3).clamp(1, 90);
    let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 50) as usize;
    let kind = args["kind"].as_str().unwrap_or_default();
    let home = home().ok_or("找不到用户主目录")?;
    let since = SystemTime::now() - Duration::from_secs(days * 86400);
    let when = |t: SystemTime| chrono::DateTime::<chrono::Local>::from(t).format("%m-%d %H:%M").to_string();
    let mut out = String::new();
    if matches!(which, "downloads" | "all") {
        let partial = ["crdownload", "part", "download", "tmp", "partial"];
        let list = newest_in(&[home.join("Downloads")], |p| {
            let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
            !partial.contains(&ext.as_str()) && kind_ok(p, kind)
        }, since);
        out += &format!("最近下载（{} 天内 {} 个）：\n", days, list.len());
        for (p, t) in list.iter().take(limit) {
            out += &format!("- {}｜{}\n", when(*t), describe(p));
        }
    }
    if matches!(which, "screenshots" | "all") {
        let dirs = screenshot_dirs(&home);
        let fairy = super::shots::pictures_dir();
        let list = newest_in(&dirs, |p| p.starts_with(&fairy) || is_screenshot_name(&p.file_name().unwrap_or_default().to_string_lossy()), since);
        out += &format!("最近截图和录屏（{} 个）：\n", list.len());
        for (p, t) in list.iter().take(limit) {
            out += &format!("- {}｜{}\n", when(*t), describe(p));
        }
    }
    if matches!(which, "opened" | "all") {
        let list: Vec<(PathBuf, String)> = recently_opened(&home, days).into_iter().filter(|(p, _)| kind_ok(p, kind)).collect();
        if !list.is_empty() {
            out += &format!("最近打开过的文件（{} 个）：\n", list.len());
            for (p, t) in list.iter().take(limit) {
                out += &format!("- {t}｜{}\n", describe(p));
            }
        } else {
            // The system kept no record of opened files: what was edited lately is the
            // next best thing. Only the kinds people mean by "that file".
            let doc_kinds = ["document", "spreadsheet", "presentation", "pdf", "image"];
            let edited: Vec<PathBuf> = index_search("", &home, days).unwrap_or_default().into_iter()
                .filter(|p| p.is_file() && !hidden_path(p.strip_prefix(&home).unwrap_or(p)))
                .filter(|p| if kind.is_empty() { doc_kinds.iter().any(|k| kind_ok(p, k)) } else { kind_ok(p, kind) })
                .collect();
            let mut edited: Vec<(PathBuf, SystemTime)> = edited.into_iter().filter_map(|p| modified(&p).map(|m| (p, m))).collect();
            edited.sort_by_key(|x| std::cmp::Reverse(x.1));
            out += &format!("系统没有记录最近打开的文件，下面是最近改过的文档和图片（{} 个）：\n", edited.len());
            for (p, t) in edited.iter().take(limit) {
                out += &format!("- {}｜{}\n", when(*t), describe(p));
            }
        }
    }
    if out.is_empty() {
        return Err("which 只能是 downloads、screenshots、opened 或 all".into());
    }
    Ok(out)
}

// ---------- changing files ----------

enum Undo {
    Moved { from: PathBuf, to: PathBuf },
    Copied { to: PathBuf },
    Made { dir: PathBuf },
    Trashed { from: PathBuf, now: Option<PathBuf> },
}

static LAST_BATCH: Mutex<Vec<Undo>> = Mutex::new(Vec::new());

fn copy_any(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)?.flatten() {
            copy_any(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn move_any(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // Another volume: copy, then remove the original.
    copy_any(from, to)?;
    if from.is_dir() { std::fs::remove_dir_all(from) } else { std::fs::remove_file(from) }
}

/// Move to the Trash / Recycle Bin. Returns where it went when the system says.
pub fn trash(p: &Path) -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "macos")]
    {
        use crate::context::macos::ns_string;
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        unsafe {
            let fm_cls = AnyClass::get(c"NSFileManager").ok_or("NSFileManager")?;
            let url_cls = AnyClass::get(c"NSURL").ok_or("NSURL")?;
            let fm: *mut AnyObject = msg_send![fm_cls, defaultManager];
            let url: *mut AnyObject = msg_send![url_cls, fileURLWithPath: ns_string(&p.to_string_lossy())];
            let mut result: *mut AnyObject = std::ptr::null_mut();
            let ok: bool = msg_send![fm, trashItemAtURL: url, resultingItemURL: &mut result, error: std::ptr::null_mut::<*mut AnyObject>()];
            if !ok {
                return Err(format!("没能移到废纸篓：{}", p.display()));
            }
            if result.is_null() {
                return Ok(None);
            }
            let path: *mut AnyObject = msg_send![result, path];
            let c: *const std::ffi::c_char = if path.is_null() { std::ptr::null() } else { msg_send![path, UTF8String] };
            Ok((!c.is_null()).then(|| PathBuf::from(std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned())))
        }
    }
    #[cfg(windows)]
    {
        // After deleting, find the item in the Recycle Bin ($R… file) so undo can move it back.
        let script = r#"Add-Type -AssemblyName Microsoft.VisualBasic
$p = $env:FAIRY_PATH
$parent = [IO.Path]::GetDirectoryName($p)
$ext = [IO.Path]::GetExtension($p)
$stem = [IO.Path]::GetFileNameWithoutExtension($p)
if (Test-Path -LiteralPath $p -PathType Container) { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($p, 'OnlyErrorDialogs', 'SendToRecycleBin') }
else { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($p, 'OnlyErrorDialogs', 'SendToRecycleBin') }
$rb = (New-Object -ComObject Shell.Application).Namespace(0xA)
$hit = @($rb.Items()) | Where-Object {
  $_.ExtendedProperty('System.Recycle.DeletedFrom') -eq $parent -and [IO.Path]::GetExtension($_.Path) -eq $ext -and $_.Name.StartsWith($stem)
} | Sort-Object { $_.ExtendedProperty('System.Recycle.DateDeleted') } -Descending | Select-Object -First 1
if ($hit) { $hit.Path }"#;
        let ps = p.to_string_lossy().to_string();
        let out = super::powershell(script, &[("FAIRY_PATH", &ps)], Duration::from_secs(60))?;
        if p.exists() {
            return Err(format!("没能移到回收站：{}", p.display()));
        }
        let now = out.lines().map(str::trim).rfind(|l| !l.is_empty()).map(PathBuf::from).filter(|x| x.exists());
        Ok(now)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = p;
        Err("当前平台不支持".into())
    }
}

/// One operation; `to` is resolved against `from`'s folder for a bare new name.
fn one(op: &Value, done: &mut Vec<Undo>) -> Result<String, String> {
    let kind = op["op"].as_str().unwrap_or_default();
    let from = op["from"].as_str().map(expand);
    let to_raw = op["to"].as_str().unwrap_or_default().trim();
    match kind {
        "mkdir" => {
            let dir = expand(if to_raw.is_empty() { op["from"].as_str().unwrap_or_default() } else { to_raw });
            if dir.exists() {
                return Ok(format!("已存在：{}", dir.display()));
            }
            // Remember the topmost folder created, so undo removes them all.
            let mut top = dir.clone();
            while let Some(parent) = top.parent().filter(|p| !p.exists()) {
                top = parent.to_path_buf();
            }
            std::fs::create_dir_all(&dir).map_err(|e| format!("建文件夹失败：{e}"))?;
            done.push(Undo::Made { dir: top });
            Ok(format!("新建文件夹 {}", dir.display()))
        }
        "trash" => {
            let from = from.ok_or("缺少 from")?;
            if !from.exists() {
                return Err(format!("找不到：{}", from.display()));
            }
            let now = trash(&from)?;
            done.push(Undo::Trashed { from: from.clone(), now });
            Ok(format!("移到废纸篓：{}", from.display()))
        }
        "move" | "copy" | "rename" => {
            let from = from.ok_or("缺少 from")?;
            if !from.exists() {
                return Err(format!("找不到：{}", from.display()));
            }
            if to_raw.is_empty() {
                return Err("缺少 to".into());
            }
            let bare = !to_raw.contains('/') && !to_raw.contains('\\') && !to_raw.starts_with('~');
            let mut to = if bare && kind == "rename" { from.with_file_name(to_raw) } else { expand(to_raw) };
            if to.is_dir() && kind != "rename" {
                to = to.join(from.file_name().unwrap_or_default());
            }
            if to == from {
                return Ok(format!("没变：{}", from.display()));
            }
            if to.exists() {
                return Err(format!("目标已存在，没有覆盖：{}", to.display()));
            }
            if let Some(parent) = to.parent().filter(|p| !p.exists()) {
                let mut top = parent.to_path_buf();
                while let Some(pp) = top.parent().filter(|p| !p.exists()) {
                    top = pp.to_path_buf();
                }
                std::fs::create_dir_all(parent).map_err(|e| format!("建文件夹失败：{e}"))?;
                done.push(Undo::Made { dir: top });
            }
            if kind == "copy" {
                copy_any(&from, &to).map_err(|e| format!("复制失败：{e}"))?;
                done.push(Undo::Copied { to: to.clone() });
                Ok(format!("复制 {} → {}", from.display(), to.display()))
            } else {
                move_any(&from, &to).map_err(|e| format!("移动失败：{e}"))?;
                done.push(Undo::Moved { from: from.clone(), to: to.clone() });
                Ok(format!("{} {} → {}", if kind == "rename" { "改名" } else { "移动" }, from.display(), to.display()))
            }
        }
        other => Err(format!("不认识的操作 {other}（可用 move / copy / rename / mkdir / trash）")),
    }
}

pub fn file_ops(args: &Value) -> Result<String, String> {
    let ops = args["ops"].as_array().ok_or("缺少 ops")?;
    if ops.is_empty() || ops.len() > 500 {
        return Err("ops 要有 1～500 项".into());
    }
    let mut done = Vec::new();
    let mut lines = Vec::new();
    let mut failed = None;
    for (i, op) in ops.iter().enumerate() {
        match one(op, &mut done) {
            Ok(l) => lines.push(l),
            Err(e) => {
                failed = Some(format!("第 {} 项失败：{e}", i + 1));
                break;
            }
        }
    }
    let n = lines.len();
    *LAST_BATCH.lock().unwrap() = done;
    let mut out = format!("完成 {n}/{} 项", ops.len());
    if let Some(f) = &failed {
        out += &format!("，{f}，后面的没有做");
    }
    out += "。";
    let shown: Vec<&String> = lines.iter().take(30).collect();
    for l in shown {
        out += &format!("\n- {l}");
    }
    if n > 30 {
        out += &format!("\n…另有 {} 项", n - 30);
    }
    out += "\n用户想撤销可以调用 file_undo。";
    if failed.is_some() && n == 0 { Err(out) } else { Ok(out) }
}

/// Remove `dir` if it holds nothing but empty folders (and Finder's .DS_Store).
fn remove_empty_tree(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return !dir.exists() };
    for e in rd.flatten() {
        let p = e.path();
        let ok = if p.is_dir() { remove_empty_tree(&p) } else { e.file_name() == ".DS_Store" && std::fs::remove_file(&p).is_ok() };
        if !ok {
            return false;
        }
    }
    std::fs::remove_dir(dir).is_ok()
}

pub fn file_undo() -> Result<String, String> {
    let batch = std::mem::take(&mut *LAST_BATCH.lock().unwrap());
    if batch.is_empty() {
        return Err("没有可撤销的文件操作（只能撤销最近一批）。".into());
    }
    let mut ok = 0;
    let mut problems = Vec::new();
    for u in batch.into_iter().rev() {
        let r: Result<(), String> = match u {
            Undo::Moved { from, to } => {
                if from.exists() { Err(format!("{} 已有同名文件", from.display())) } else { move_any(&to, &from).map_err(|e| e.to_string()) }
            }
            Undo::Copied { to } => trash(&to).map(|_| ()),
            Undo::Made { dir } => {
                if remove_empty_tree(&dir) { Ok(()) } else { Err(format!("{} 里还有别的东西，没有删", dir.display())) }
            }
            Undo::Trashed { from, now: Some(now) } => move_any(&now, &from).map_err(|e| e.to_string()).map(|()| {
                // Windows keeps the item's details beside it ($I… next to $R…).
                let name = now.file_name().unwrap_or_default().to_string_lossy().to_string();
                if let Some(rest) = name.strip_prefix("$R") {
                    let _ = std::fs::remove_file(now.with_file_name(format!("$I{rest}")));
                }
            }),
            Undo::Trashed { from, now: None } => Err(format!("{} 在回收站里，请从回收站还原", from.display())),
        };
        match r {
            Ok(()) => ok += 1,
            Err(e) => problems.push(e),
        }
    }
    let mut out = format!("已撤销 {ok} 项。");
    if !problems.is_empty() {
        out += &format!("没撤销的：{}", problems.join("；"));
    }
    Ok(out)
}

// ---------- archives ----------

fn add_to_zip<W: std::io::Write + std::io::Seek>(zip: &mut zip::ZipWriter<W>, path: &Path, name: &str, count: &mut usize) -> Result<(), String> {
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
    if path.is_dir() {
        zip.add_directory(format!("{name}/"), opts).map_err(|e| e.to_string())?;
        let mut kids: Vec<_> = std::fs::read_dir(path).map_err(|e| e.to_string())?.flatten().collect();
        kids.sort_by_key(|e| e.file_name());
        for e in kids {
            let child = e.file_name().to_string_lossy().to_string();
            if child == ".DS_Store" {
                continue;
            }
            add_to_zip(zip, &e.path(), &format!("{name}/{child}"), count)?;
        }
    } else {
        zip.start_file(name, opts).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::open(path).map_err(|e| format!("{}：{e}", path.display()))?;
        std::io::copy(&mut f, zip).map_err(|e| e.to_string())?;
        *count += 1;
    }
    Ok(())
}

pub fn archive(args: &Value) -> Result<String, String> {
    let op = args["op"].as_str().unwrap_or_default();
    let paths: Vec<PathBuf> = args["paths"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).map(expand).collect()).unwrap_or_default();
    let first = paths.first().ok_or("缺少 paths")?;
    if let Some(missing) = paths.iter().find(|p| !p.exists()) {
        return Err(format!("找不到：{}", missing.display()));
    }
    match op {
        "zip" => {
            let dest = match args["dest"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(d) => expand(d),
                None => {
                    let stem = if paths.len() == 1 { first.file_stem().unwrap_or_default().to_string_lossy().to_string() } else { "压缩包".into() };
                    first.parent().unwrap_or(Path::new(".")).join(format!("{stem}.zip"))
                }
            };
            let dest = unique_path(&dest);
            let file = std::fs::File::create(&dest).map_err(|e| format!("建不了 {}：{e}", dest.display()))?;
            let mut zip = zip::ZipWriter::new(file);
            let mut count = 0;
            for p in &paths {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                if let Err(e) = add_to_zip(&mut zip, p, &name, &mut count) {
                    let _ = std::fs::remove_file(&dest);
                    return Err(format!("压缩失败：{e}"));
                }
            }
            zip.finish().map_err(|e| e.to_string())?;
            let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            *LAST_BATCH.lock().unwrap() = vec![Undo::Copied { to: dest.clone() }];
            Ok(format!("已压缩 {count} 个文件 → {}（{}）", dest.display(), format_size(size)))
        }
        "unzip" => {
            let dest = match args["dest"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(d) => expand(d),
                None => unique_path(&first.with_extension("")),
            };
            std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            let is_zip = first.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("zip"));
            if is_zip {
                let f = std::fs::File::open(first).map_err(|e| e.to_string())?;
                let mut z = zip::ZipArchive::new(f).map_err(|e| format!("不是有效的 zip：{e}"))?;
                z.extract(&dest).map_err(|e| format!("解压失败：{e}"))?;
            } else {
                // tar.gz, 7z, rar…: the system's bsdtar (macOS, Windows 10+) reads most.
                let mut c = std::process::Command::new("tar");
                c.arg("-xf").arg(first).arg("-C").arg(&dest);
                super::hide_console(&mut c);
                let out = c.output().map_err(|e| format!("解压失败：{e}"))?;
                if !out.status.success() {
                    return Err(format!("解压失败（这种格式可能需要别的软件）：{}", String::from_utf8_lossy(&out.stderr).trim()));
                }
            }
            *LAST_BATCH.lock().unwrap() = vec![Undo::Copied { to: dest.clone() }];
            let n = std::fs::read_dir(&dest).map(|r| r.count()).unwrap_or(0);
            Ok(format!("已解压到 {}（顶层 {n} 项）", dest.display()))
        }
        other => Err(format!("op 只能是 zip 或 unzip，不是 {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard("*.pdf", "发票.PDF"));
        assert!(wildcard("IMG_*", "img_0012.jpg"));
        assert!(!wildcard("*.pdf", "a.pdfx"));
        assert!(wildcard("*", "x"));
    }

    #[test]
    fn ops_and_undo() {
        let root = std::env::temp_dir().join(format!("fairy-kit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let r = file_ops(&serde_json::json!({"ops": [
            {"op": "mkdir", "to": root.join("新/子").to_string_lossy()},
            {"op": "rename", "from": root.join("a.txt").to_string_lossy(), "to": "b.txt"},
            {"op": "move", "from": root.join("b.txt").to_string_lossy(), "to": root.join("新").to_string_lossy()},
        ]})).unwrap();
        assert!(r.contains("完成 3/3"), "{r}");
        assert!(root.join("新/b.txt").exists());
        file_undo().unwrap();
        assert!(root.join("a.txt").exists());
        assert!(!root.join("新").exists());
        // No overwrite.
        std::fs::write(root.join("c.txt"), "c").unwrap();
        let e = file_ops(&serde_json::json!({"ops": [{"op": "rename", "from": root.join("a.txt").to_string_lossy(), "to": "c.txt"}]}));
        assert!(e.is_err());
        // Zip round trip.
        let z = archive(&serde_json::json!({"op": "zip", "paths": [root.join("a.txt").to_string_lossy(), root.join("c.txt").to_string_lossy()]})).unwrap();
        assert!(z.contains("2 个文件"), "{z}");
        let u = archive(&serde_json::json!({"op": "unzip", "paths": [root.join("压缩包.zip").to_string_lossy()]})).unwrap();
        assert!(root.join("压缩包/c.txt").exists(), "{u}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod live {
    /// Moves a file to this computer's Trash / Recycle Bin and back (run in the user's session).
    #[test]
    #[ignore]
    fn trash_live() {
        let dir = super::home().unwrap().join("Documents").join(format!("fairy-trash-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("要删的 文件.txt");
        std::fs::write(&f, "x").unwrap();
        let r = super::file_ops(&serde_json::json!({"ops": [{"op": "trash", "from": f.to_string_lossy()}]}));
        println!("trash: {r:?}");
        assert!(!f.exists());
        println!("undo: {:?}", super::file_undo());
        assert!(f.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
