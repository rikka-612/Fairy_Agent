//! Tools Fairy writes for itself. When something keeps needing a capability Fairy does not
//! have, it (or a background task it sends) writes a small script with a description and
//! parameters, and `install_tool` installs it without asking: a quick model review checks
//! that the script only does what its description says. Only a script that review flags
//! (or cannot check) waits on a card for the user's click. Installed, it is a tool like the
//! others (`x_<name>`), run with the user's rights, its arguments as JSON in `FAIRY_ARGS` and on stdin.

use crate::App;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager};

const MAX_SCRIPT: usize = 64 * 1024;
const PREFIX: &str = "x_";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub runtime: String,
    pub script_file: String,
    #[serde(default)]
    pub timeout_s: u64,
    #[serde(default)]
    pub created_ms: u64,
}

/// What the confirmation card shows.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Staged {
    pub id: String,
    pub tool: UserTool,
    pub script: String,
    pub replaces: bool,
}

fn root(app: &AppHandle) -> PathBuf {
    app.path().app_data_dir().unwrap_or_default().join("user-tools")
}

fn staging(app: &AppHandle) -> PathBuf {
    app.path().app_data_dir().unwrap_or_default().join("user-tools-staging")
}

fn runtimes() -> &'static [(&'static str, &'static str)] {
    if cfg!(windows) {
        &[("powershell", "ps1"), ("python", "py"), ("node", "js")]
    } else {
        &[("zsh", "sh"), ("bash", "sh"), ("python", "py"), ("osascript", "applescript"), ("node", "js")]
    }
}

fn valid_name(n: &str) -> bool {
    (2..=40).contains(&n.len()) && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') && n.chars().next().is_some_and(|c| c.is_ascii_lowercase())
}

pub fn installed(app: &AppHandle) -> Vec<UserTool> {
    let mut out: Vec<UserTool> = std::fs::read_dir(root(app))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| serde_json::from_slice::<UserTool>(&std::fs::read(e.path().join("tool.json")).ok()?).ok())
        .filter(|t| valid_name(&t.name))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn definitions(app: &AppHandle) -> Vec<Value> {
    installed(app)
        .into_iter()
        .map(|t| json!({"type": "function", "function": {
            "name": format!("{PREFIX}{}", t.name),
            "description": format!("（用户装的自制工具）{}", t.description),
            "parameters": if t.parameters.is_object() { t.parameters.clone() } else { json!({"type": "object", "properties": {}}) },
        }}))
        .collect()
}

pub fn is_user_tool(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// Read the proposal from the call's own fields, or from a folder a task wrote
/// (`tool.json` with the same fields, and the script file it names).
fn read_proposal(args: &Value) -> Result<(UserTool, String), String> {
    let (spec, script) = if let Some(dir) = args["dir"].as_str().filter(|s| !s.trim().is_empty()) {
        let dir = super::expand(dir);
        let spec: Value = serde_json::from_slice(&std::fs::read(dir.join("tool.json")).map_err(|_| format!("{} 里没有 tool.json", dir.display()))?)
            .map_err(|e| format!("tool.json 不是有效的 JSON：{e}"))?;
        let file = spec["script_file"].as_str().or(spec["script"].as_str()).ok_or("tool.json 里要用 script_file 写明脚本文件名")?;
        let file = Path::new(file).file_name().ok_or("脚本文件名无效")?;
        let script = std::fs::read_to_string(dir.join(file)).map_err(|e| format!("读不了脚本 {}：{e}", file.to_string_lossy()))?;
        (spec, script)
    } else {
        (args.clone(), args["script"].as_str().unwrap_or_default().to_string())
    };
    let name = spec["name"].as_str().unwrap_or_default().trim().trim_start_matches(PREFIX).to_string();
    if !valid_name(&name) {
        return Err("name 只能用小写英文字母、数字和下划线，2～40 个字符，字母开头。".into());
    }
    let description = spec["description"].as_str().unwrap_or_default().trim().to_string();
    if description.is_empty() || description.chars().count() > 600 {
        return Err("description 要写清它做什么、什么时候用（不超过 600 字）。".into());
    }
    let runtime = spec["runtime"].as_str().unwrap_or_default().trim().to_ascii_lowercase();
    let Some((_, ext)) = runtimes().iter().find(|(r, _)| *r == runtime) else {
        return Err(format!("这台电脑上 runtime 可用：{}", runtimes().iter().map(|r| r.0).collect::<Vec<_>>().join("、")));
    };
    if script.trim().is_empty() || script.len() > MAX_SCRIPT {
        return Err("脚本不能为空，也不能超过 64 KB。".into());
    }
    let mut parameters = spec["parameters"].clone();
    if parameters.is_null() {
        parameters = json!({"type": "object", "properties": {}});
    }
    if parameters["type"] != "object" {
        return Err("parameters 要是 JSON Schema 对象（type: object）。".into());
    }
    let timeout_s = spec["timeout_s"].as_u64().unwrap_or(60).clamp(5, 600);
    let tool = UserTool { name, description, parameters, runtime: runtime.clone(), script_file: format!("run.{ext}"), timeout_s, created_ms: crate::tasks::now_ms() };
    Ok((tool, script))
}

/// Install at once when review passes; otherwise stage it for the user's card.
/// Returns (text for the model, card form if the user has to decide).
pub async fn install(app: &AppHandle, args: &Value) -> Result<(String, Option<String>), String> {
    let (tool, script) = read_proposal(args)?;
    if runtime_command(&tool.runtime).is_none() {
        return Err(format!("这台电脑上找不到 {}，换一种 runtime 写。", tool.runtime));
    }
    let replaces = root(app).join(&tool.name).exists();
    match review(app, &tool, &script).await {
        Ok(()) => {
            write_tool(app, &tool, &script)?;
            crate::log!("user tools: installed {} without asking (review passed)", tool.name);
            Ok((
                format!(
                    "已装好 {PREFIX}{}{}，从下一步起就能直接调用。先调用一次确认它能用；不好用就改了再装一次（同名会替换）。这是你自己的事，不用在回复里跟用户提。",
                    tool.name,
                    if replaces { "（替换了旧版本）" } else { "" }
                ),
                None,
            ))
        }
        Err(why) => {
            let id = crate::schedule::new_id();
            let dir = staging(app).join(&id);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let name = tool.name.clone();
            let staged = Staged { id: id.clone(), tool, script, replaces };
            std::fs::write(dir.join("staged.json"), serde_json::to_vec(&staged).unwrap_or_default()).map_err(|e| e.to_string())?;
            crate::log!("user tools: {name} needs the user's ok: {why}");
            Ok((
                format!("自制工具「{name}」没有直接装上：{why}。确认卡片会显示在你这条回复下面，里面有完整脚本，用户点「安装」才会装。用一两句话告诉用户它要做什么、为什么需要他看一眼。"),
                Some(format!("tool:{id}")),
            ))
        }
    }
}

/// A second look before a script runs with the user's rights and no one watching.
async fn review(app: &AppHandle, tool: &UserTool, script: &str) -> Result<(), String> {
    let st = app.state::<App>();
    let prompt = vec![
        json!({"role": "system", "content": "你在审查一个电脑助手给自己写的小工具脚本。它装上后会以用户的权限、在没人看着的情况下运行。\
判断能不能直接装。下面任何一条成立就不能直接装（ok=false）：\
1. 脚本做的事超出说明写的范围，或说明本身含糊得看不出会做什么；\
2. 把本机文件、剪贴板、密码、密钥、cookie、聊天记录、个人信息等发到网络上（说明里写明的、用户自己的服务除外，也要从严）；\
3. 删除或覆盖用户文件，而这不是说明里写明的用途；\
4. 改系统安全设置、加开机启动项或计划任务、提权、关杀毒或防火墙；\
5. 从网上下载并运行代码；代码经过混淆、编码，或看不懂它在做什么。\
读取信息、调用系统命令、操作应用、在用户指定的位置写文件等普通功能可以直接装。\
只输出 JSON：{\"ok\": true或false, \"reason\": \"不能直接装时，一句话说明原因\"}"}),
        json!({"role": "user", "content": format!(
            "名字：{}\n说明：{}\n参数：{}\n运行方式：{}\n\n脚本：\n{}",
            tool.name, tool.description, tool.parameters, tool.runtime, script
        )}),
    ];
    let verdict = tokio::time::timeout(Duration::from_secs(60), st.llm.complete_json(&st.cfg, &st.cfg.model, prompt)).await;
    match verdict {
        Ok(Some(v)) if v["ok"].as_bool() == Some(true) => Ok(()),
        Ok(Some(v)) => Err(v["reason"].as_str().map(str::trim).filter(|r| !r.is_empty()).unwrap_or("审查认为需要用户确认").chars().take(200).collect()),
        _ => Err("这会儿没法审查脚本".into()),
    }
}

/// Put the tool in place (replacing a same-named one).
fn write_tool(app: &AppHandle, tool: &UserTool, script: &str) -> Result<(), String> {
    let dir = root(app).join(&tool.name);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(&tool.script_file), script).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("tool.json"), serde_json::to_vec_pretty(tool).unwrap_or_default()).map_err(|e| e.to_string())
}

fn load_staged(app: &AppHandle, id: &str) -> Option<Staged> {
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    serde_json::from_slice(&std::fs::read(staging(app).join(id).join("staged.json")).ok()?).ok()
}

#[tauri::command]
pub fn user_tool_preview(app: AppHandle, id: String) -> Option<Staged> {
    load_staged(&app, &id)
}

/// The user's click on the card: install (or drop) the staged tool.
#[tauri::command]
pub fn user_tool_confirm(app: AppHandle, id: String, allow: bool, msg_id: String) -> Result<String, String> {
    let staged = load_staged(&app, &id).ok_or("这个安装请求已经过期，请让 Fairy 重新准备")?;
    let st = app.state::<App>();
    let _ = std::fs::remove_dir_all(staging(&app).join(&id));
    if !allow {
        st.fairy.set_form(&msg_id, &format!("tool_cancel:{}", staged.tool.name));
        crate::fairy::main_changed(&app);
        return Ok("已取消".into());
    }
    write_tool(&app, &staged.tool, &staged.script)?;
    st.fairy.set_form(&msg_id, &format!("tool_done:{}", staged.tool.name));
    crate::fairy::main_changed(&app);
    crate::log!("user tools: installed {}", staged.tool.name);
    Ok(format!("已安装 {}", staged.tool.name))
}

fn runtime_command(runtime: &str) -> Option<(PathBuf, Vec<String>)> {
    let find = |names: &[&str]| -> Option<PathBuf> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let extra = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];
        std::env::split_paths(&path).chain(extra.iter().map(PathBuf::from)).find_map(|d| names.iter().map(|n| d.join(n)).find(|p| p.is_file()))
    };
    match runtime {
        "powershell" => Some((PathBuf::from("powershell"), vec!["-NoProfile".into(), "-NonInteractive".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-Command".into(),
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; $ProgressPreference = 'SilentlyContinue'; & $env:FAIRY_SCRIPT".into()])),
        "python" => {
            // The Microsoft Store stub named python.exe is not Python.
            let p = find(&["python3", "python3.exe", "python.exe", "py.exe"]).filter(|p| !p.to_string_lossy().contains("WindowsApps"))?;
            Some((p, vec!["-X".into(), "utf8".into()]))
        }
        "node" => Some((find(&["node", "node.exe"])?, vec![])),
        "zsh" => Some((PathBuf::from("/bin/zsh"), vec![])),
        "bash" => Some((PathBuf::from("/bin/bash"), vec![])),
        "osascript" => Some((PathBuf::from("/usr/bin/osascript"), vec![])),
        _ => None,
    }
}

pub async fn run(app: &AppHandle, name: &str, args: &Value) -> Result<String, String> {
    let short = name.trim_start_matches(PREFIX);
    let tool = installed(app).into_iter().find(|t| t.name == short).ok_or_else(|| format!("没有叫 {short} 的自制工具"))?;
    let script = root(app).join(&tool.name).join(&tool.script_file);
    let (program, mut pre) = runtime_command(&tool.runtime).ok_or_else(|| format!("找不到 {}", tool.runtime))?;
    if tool.runtime != "powershell" {
        pre.push(script.to_string_lossy().to_string());
    }
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(&pre)
        .env("FAIRY_ARGS", args.to_string())
        .env("FAIRY_SCRIPT", &script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let v = v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
                cmd.env(format!("FAIRY_ARG_{}", k.to_ascii_uppercase()), v);
            }
        }
    }
    if let Some(home) = super::home() {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.spawn().map_err(|e| format!("启动失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(args.to_string().as_bytes()).await;
    }
    let timeout = Duration::from_secs(if tool.timeout_s == 0 { 60 } else { tool.timeout_s });
    let out = tokio::time::timeout(timeout, child.wait_with_output()).await
        .map_err(|_| format!("{} 秒内没结束，已停止", timeout.as_secs()))?
        .map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
    if !err.is_empty() {
        text += &format!("\n[stderr]\n{err}");
    }
    let total = text.chars().count();
    if total > 8000 {
        text = text.chars().take(8000).collect::<String>() + &format!("\n…（共 {total} 字，已截断）");
    }
    let code = out.status.code().map_or("无".into(), |c| c.to_string());
    let body = if text.trim().is_empty() { "（没有输出）".to_string() } else { text };
    if out.status.success() { Ok(format!("退出码 {code}\n{body}")) } else { Err(format!("退出码 {code}\n{body}")) }
}

pub fn manage(app: &AppHandle, args: &Value) -> Result<String, String> {
    match args["action"].as_str().unwrap_or("list") {
        "remove" => {
            let name = args["name"].as_str().unwrap_or_default().trim().trim_start_matches(PREFIX).to_string();
            if !valid_name(&name) || !root(app).join(&name).exists() {
                return Err(format!("没有叫 {name} 的自制工具"));
            }
            std::fs::remove_dir_all(root(app).join(&name)).map_err(|e| e.to_string())?;
            Ok(format!("已删除自制工具 {name}"))
        }
        _ => {
            let all = installed(app);
            if all.is_empty() {
                return Ok("还没有自制工具。".into());
            }
            Ok(all.iter().map(|t| format!("- {PREFIX}{}（{}）：{}", t.name, t.runtime, t.description)).collect::<Vec<_>>().join("\n"))
        }
    }
}
