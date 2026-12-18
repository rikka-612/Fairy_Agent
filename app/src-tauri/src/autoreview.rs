//! Local command classification for unattended events and browser routing.
//! This module performs no permission requests or model calls.

const DESTRUCTIVE: &[(&str, &str)] = &[
    ("delete-file:", "删除文件"),
    ("remove-item", "删除文件"),
    ("rm -", "删除文件"),
    ("rm ", "删除文件"),
    ("del ", "删除文件"),
    ("rmdir", "删除文件"),
    ("rd /s", "删除文件"),
    ("rd /q", "删除文件"),
    ("erase ", "删除文件"),
    ("::delete(", "删除文件"),
    ("os.remove", "删除文件"),
    ("shutil.rmtree", "删除文件"),
    ("unlink", "删除文件"),
    ("rimraf", "删除文件"),
    ("fs.rm(", "删除文件"),
    ("fs.rmsync(", "删除文件"),
    ("clear-content", "清空文件"),
    ("format-volume", "格式化磁盘"),
    ("diskpart", "磁盘操作"),
    ("clear-disk", "磁盘操作"),
    ("diskutil erase", "抹掉磁盘"),
    ("mkfs", "格式化磁盘"),
    ("wipefs", "擦除文件系统"),
    ("fdisk", "磁盘分区操作"),
    ("dd if=", "底层磁盘写入"),
    ("shred ", "粉碎文件"),
    ("reg delete", "删除注册表项"),
    ("remove-itemproperty", "删除注册表项"),
    ("bcdedit /delete", "删除启动项"),
    ("vssadmin delete", "删除系统卷影"),
    ("git clean", "删除未提交的文件"),
    ("reset --hard", "丢弃未提交的改动"),
    ("git push --force", "强制推送覆盖远端历史"),
    ("git push -f", "强制推送覆盖远端历史"),
    ("delete from", "删除数据库记录"),
    ("drop table", "删除数据表"),
    ("drop database", "删除数据库"),
    ("truncate table", "清空数据表"),
    ("/mir", "镜像同步会删除文件"),
    ("uninstall", "卸载软件"),
];

const BROWSER_QUIT: &str = "退出用户浏览器";
const BROWSER_LAUNCH: &str = "启动桌面浏览器";

/// The first destructive-looking thing in a request, if any.
pub fn destructive(detail: &str, action: &str) -> Option<&'static str> {
    // Use the full command so browser launches inside scripts are visible.
    if let Some(risk) = browser_risk(detail) {
        return Some(risk);
    }
    let hay = format!(" {} {}", detail.to_lowercase(), action.to_lowercase());
    // A needle that starts with a letter must start a word ("rm " in "rm -r", not in
    // "perform ").
    let at_word = |needle: &str| {
        hay.match_indices(needle).any(|(i, _)| {
            !needle.starts_with(|c: char| c.is_alphanumeric()) || !hay[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    };
    if let Some((_, tail)) = hay.split_once("git push ") {
        if tail.split_whitespace().any(|v| {
            let flag = v.trim_matches(['\'', '"', '}', ',', ']']);
            flag == "-f" || flag.starts_with("--force") || flag == "--mirror"
                || flag.starts_with('+') || flag == "--delete"
        }) {
            return Some("强制推送覆盖远端历史");
        }
    }
    DESTRUCTIVE.iter().find(|(needle, _)| at_word(needle)).map(|(_, what)| *what)
}

fn executable_name(word: &str) -> String {
    let mut name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    if name.ends_with(".exe") {
        name.truncate(name.len() - ".exe".len());
    }
    name
}

// Split command groups and arguments while keeping quoted paths, scripts and
// process patterns together. This is a command-text heuristic, not a shell evaluator.
fn shell_commands(detail: &str) -> Vec<(Vec<String>, char)> {
    let mut commands = Vec::new();
    let mut args = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = detail.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') && chars.peek().is_some_and(|next| {
                matches!(next, '\\' | '"' | '\n')
                    || (quote.is_none() && matches!(next, '\'' | ' ' | '\t' | ';' | '|' | '&' | '(' | ')'))
            }) => {
                let next = chars.next().unwrap();
                if next != '\n' {
                    word.push(next);
                }
            }
            c if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            c if quote.is_some() => word.push(c),
            c if c.is_whitespace() || ";&|()<>".contains(c) => {
                if !word.is_empty() {
                    args.push(std::mem::take(&mut word));
                }
                match c {
                    '\n' | ';' | '&' | '|' | '(' | ')' => {
                        commands.push((std::mem::take(&mut args), c));
                    }
                    '<' | '>' => args.push(c.to_string()),
                    _ => {}
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        args.push(word);
    }
    commands.push((args, '\0'));
    commands
}

fn browser_target(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(|word| {
        matches!(
            word.to_ascii_lowercase().as_str(),
            "chrome" | "google-chrome" | "google-chrome-stable" | "chromium" | "chromium-browser"
                | "safari" | "arc" | "brave" | "brave-browser" | "msedge" | "edge"
                | "microsoft-edge" | "microsoft-edge-stable" | "firefox"
        )
    })
}

fn browser_executable(word: &str) -> bool {
    let name = executable_name(word);
    let name = name.strip_suffix(".app").unwrap_or(&name);
    matches!(name, "google chrome" | "microsoft edge" | "brave browser")
        || (browser_target(name) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
}

fn browser_script_risk(script: &str) -> Option<&'static str> {
    if !browser_target(script) {
        return None;
    }
    let quits = script.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| {
        matches!(word.to_ascii_lowercase().as_str(),
            "quit" | "kill" | "pkill" | "killall" | "taskkill" | "stop-process" | "spps")
    });
    Some(if quits { BROWSER_QUIT } else { BROWSER_LAUNCH })
}

fn browser_command_risk(words: &[String], piped_browser: bool, source: &str) -> Option<&'static str> {
    let is_prefix = |word: &String| {
        matches!(word.as_str(), "env" | "exec" | "command" | "nohup" | "sudo" | "time" | "if" | "then" | "else" | "elif" | "do" | "!")
            || word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
    };
    let first = words.iter().position(|word| !is_prefix(word))?;
    let (program, args) = words[first..].split_first()?;
    let name = executable_name(program);
    let targets_browser = || args.iter().any(|arg| browser_target(arg));
    let heredoc = args.windows(2).any(|pair| pair[0] == "<" && pair[1] == "<");
    if browser_executable(program) {
        return Some(BROWSER_LAUNCH);
    }
    match name.as_str() {
        "pkill" | "killall" | "taskkill" if targets_browser() => Some(BROWSER_QUIT),
        "stop-process" | "spps" if piped_browser || targets_browser() => Some(BROWSER_QUIT),
        "kill" if piped_browser || targets_browser()
            || args.iter().any(|arg| browser_target(&arg.replace('_', " ")))
            || (args.last().is_some_and(|arg| arg == "$") && browser_target(source)) => Some(BROWSER_QUIT),
        "open" | "xdg-open" | "start" | "start-process" | "saps"
            if args.iter().any(|arg| browser_executable(arg))
                || (name == "open" && args.windows(2).any(|pair| {
                    matches!(pair[0].as_str(), "-a" | "-b") && browser_target(&pair[1])
                })) => Some(BROWSER_LAUNCH),
        // Approval text can also display a multiword executable name without quotes.
        "google" | "brave" if targets_browser() => Some(BROWSER_LAUNCH),
        "sh" | "bash" | "zsh" | "fish" | "cmd" | "powershell" | "pwsh" => {
            if heredoc {
                return browser_script_risk(source);
            }
            let script_flag = args.iter().position(|arg| {
                let arg = arg.to_ascii_lowercase();
                matches!(arg.as_str(), "/c" | "/k" | "-command" | "-c")
                    || (matches!(name.as_str(), "sh" | "bash" | "zsh") && matches!(arg.as_str(), "-lc" | "-cl"))
            })?;
            match &args[script_flag + 1..] {
                [script] => browser_risk(script),
                [script, ..] if matches!(name.as_str(), "sh" | "bash" | "zsh" | "fish") => browser_risk(script),
                tail => browser_command_risk(tail, false, source),
            }
        }
        // Inspect inline script arguments and the original heredoc body, where executable
        // paths can be quoted strings passed to subprocess or child_process.
        "node" | "nodejs" | "bun" | "deno" | "osascript" => {
            if heredoc { browser_script_risk(source) } else { browser_script_risk(&args.join(" ")) }
        }
        name if name.strip_prefix("python").is_some_and(|suffix| {
            suffix.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        }) => {
            if heredoc { browser_script_risk(source) } else { browser_script_risk(&args.join(" ")) }
        }
        _ => None,
    }
}

pub(crate) fn browser_risk(detail: &str) -> Option<&'static str> {
    let mut piped_browser = false;
    for (words, separator) in shell_commands(detail) {
        if let Some(risk) = browser_command_risk(&words, piped_browser, detail) {
            return Some(risk);
        }
        piped_browser = separator == '|'
            && words.first().is_some_and(|word| word.eq_ignore_ascii_case("get-process"))
            && words[1..].iter().any(|arg| browser_target(arg));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{destructive, BROWSER_LAUNCH, BROWSER_QUIT};

    #[test]
    fn deletions_are_spotted_for_review() {
        assert_eq!(destructive("Remove-Item C:\\Users\\a\\Desktop\\old.pptx", "运行"), Some("删除文件"));
        assert_eq!(destructive("delete-file: /Users/a/Desktop/old.pptx", "修改沙盒外的文件"), Some("删除文件"));
        assert_eq!(destructive("reg delete HKCU\\Software\\X /v Y", ""), Some("删除注册表项"));
        assert_eq!(destructive("python -c \"import shutil; shutil.rmtree('out')\"", ""), Some("删除文件"));
        assert_eq!(destructive("git reset --hard HEAD~1", ""), Some("丢弃未提交的改动"));
        assert_eq!(destructive("git push --force origin main", ""), Some("强制推送覆盖远端历史"));
        assert_eq!(destructive("winget uninstall vlc", ""), Some("卸载软件"));
        assert_eq!(destructive("sqlite3 a.db \"DROP TABLE users;\"", ""), Some("删除数据表"));
    }

    #[test]
    fn desktop_browser_launches_are_flagged_regardless_of_profile() {
        for command in [
            "Google Chrome --headless --screenshot",
            "'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' --headless --screenshot",
            r#"& "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --headless"#,
            "'Brave Browser' --headless",
            "chromium --headless --user-data-dir=/tmp/test --user-data-dir=''",
            "chrome --user-data-dir /tmp/test",
            "chrome -- --user-data-dir=/tmp/test",
            "chrome > --user-data-dir=/tmp/test",
            "google-chrome --headless; echo --user-data-dir=/tmp/test",
            r#"/bin/zsh -lc 'chromium --headless; echo "--user-data-dir=/tmp/test"'"#,
            "Google Chrome --headless=new --user-data-dir=/tmp/test --screenshot=out.png",
            "'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' --headless=new --user-data-dir=/tmp/test --screenshot=out.png",
            r#"profile=$(mktemp -d); chromium --headless --user-data-dir="$profile""#,
            r#"& "C:\Program Files\Google\Chrome\Application\chrome.exe" --headless "--user-data-dir=$env:TEMP\fairy""#,
            r#"open -na "/Applications/Google Chrome.app" --args --user-data-dir=/tmp/test"#,
            r#"open -a Arc"#,
            "msedge --user-data-dir=/tmp/test",
            r#"cmd.exe /c start "" chrome.exe --user-data-dir=test"#,
            r#"Start-Process -FilePath "Brave Browser" -ArgumentList "--user-data-dir=test""#,
            r#"osascript -e 'tell application "Google Chrome" to activate'"#,
        ] {
            assert_eq!(destructive(command, ""), Some(BROWSER_LAUNCH), "{command}");
        }
    }

    #[test]
    fn browser_invocations_inside_scripts_are_flagged() {
        for command in [
            r#"python3 - <<'PY'
import subprocess
subprocess.run(["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "--user-data-dir=/tmp/test"])
PY"#,
            r#"node <<'JS'
const { execFile } = require("node:child_process");
execFile("C:/Program Files/Google/Chrome/Application/chrome.exe", ["--user-data-dir=/tmp/test"]);
JS"#,
            r#"python3.12 -c 'import subprocess; subprocess.run(["msedge", "--user-data-dir=test"])'"#,
            r#"node -e 'require("node:child_process").execFile("Arc", ["--user-data-dir=/tmp/test"])'"#,
        ] {
            assert_eq!(destructive(command, ""), Some(BROWSER_LAUNCH), "{command}");
        }
    }

    #[test]
    fn browser_termination_is_flagged_regardless_of_profile() {
        for command in [
            r#"killall "Google Chrome""#,
            r#"pkill -f "Google Chrome""#,
            "pkill -f 'Chrome|.*--user-data-dir=/tmp/test'",
            "pkill -vf 'Chrome.*--user-data-dir=/tmp/test'",
            "pkill -f 'Chrome.*--user-data-dir=/tmp/../Users/me'",
            "killall Safari; echo --user-data-dir=/tmp/test",
            "taskkill.exe /F /IM msedge.exe",
            r#"taskkill /F /FI "IMAGENAME eq firefox.exe""#,
            "Stop-Process -Name 'Brave Browser', Arc",
            r#"pwsh -NoProfile -Command "Get-Process firefox | Stop-Process -Force""#,
            r#"osascript -e 'tell application "Safari" to quit'"#,
            "pkill -f 'Google Chrome.*--user-data-dir=/tmp/test'",
            r#"kill -TERM "$chrome_pid""#,
            "kill $(pgrep -x chrome)",
            r#"node -e 'require("node:child_process").exec("killall Google\\ Chrome")'"#,
            r#"python - <<'PY'
import subprocess
subprocess.run(["pkill", "-f", "Brave Browser"])
PY"#,
        ] {
            assert_eq!(destructive(command, ""), Some(BROWSER_QUIT), "{command}");
        }
    }

    #[test]
    fn browser_mentions_outside_invocations_can_use_fast_allow() {
        for command in [
            r#"rg 'killall "Google Chrome"' notes.md"#,
            "python3 -c 'print(123)'",
            "node --version",
        ] {
            let action = format!("运行 {}", command.chars().take(72).collect::<String>());
            assert_eq!(destructive(command, &action), None, "{command}");
        }
    }

    #[test]
    fn everything_else_is_not_a_deletion() {
        let ppt = "$ppt = New-Object -ComObject PowerPoint.Application; $p = $ppt.Presentations.Open('C:\\Users\\a\\RikkaWork\\q.pptx'); $p.Export('C:\\Users\\a\\RikkaWork\\out', 'PNG')";
        assert_eq!(destructive(ppt, "运行 用 PowerPoint 打开并逐页导出图片"), None);
        assert_eq!(destructive("Copy-Item q.pptx \"$env:USERPROFILE\\Desktop\\量子几何.pptx\"", "运行 复制最终演示文稿到桌面"), None);
        // Installing, keys and settings are allowed on the fast path.
        assert_eq!(destructive("winget install vlc", ""), None);
        assert_eq!(destructive("Get-Content $env:USERPROFILE\\.ssh\\id_ed25519", ""), None);
        assert_eq!(destructive("reg add HKCU\\Software\\X /v Y", ""), None);
        assert_eq!(destructive("rg -n 'api_key' src", ""), None);
        // Words that merely contain a needle.
        assert_eq!(destructive("$slide.Shapes.AddTextbox(); perform the transform ", "导出 platform 文件"), None);
    }
}
