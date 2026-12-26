//! Desktop executor tools beyond look-and-click: waiting for something to show up,
//! reading text off the screen (OCR), asking the user a question mid-task, windows,
//! menus, file dialogs, quitting an app and an app's scripting dictionary.

use super::ask::Reply;
use super::{actions, check_scope, is_desktop_name, platform, until_stopped, Observation, Scope};
use crate::kit::ocr;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::AppHandle;

pub(super) fn desktop_tools() -> Vec<Value> {
    let mut tools = vec![
        json!({"type": "function", "function": {
            "name": "wait_for",
            "description": "等某样东西出现（或消失）再继续，代替反复 wait + observe：导出/下载/加载/转圈结束、弹窗出现、某段文字出现。可以等文字（先查无障碍树，查不到再截图识字）或等某个窗口标题。到了就立刻返回，超时也返回。之后请重新 observe。",
            "parameters": {"type": "object", "properties": {
                "text": {"type": "string", "description": "要等的文字，如「导出完成」「已发送」"},
                "window_title": {"type": "string", "description": "要等的窗口标题（含这几个字即可），如「另存为」"},
                "gone": {"type": "boolean", "description": "true 表示等它消失（如「正在加载」），默认 false"},
                "app_name": {"type": "string", "description": "在哪个应用里等，默认目标应用；填「桌面」看整个屏幕"},
                "timeout_s": {"type": "integer", "description": "最多等几秒，默认 30，最多 180"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "find_text",
            "description": "识别当前快照中的文字，返回每行文字、中心和边界框。坐标相对整张截图归一化到 0..1000。",
            "parameters": {"type": "object", "properties": {
                "text": {"type": "string", "description": "只找含这段文字的行；不填返回全部"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "ask_user",
            "description": "做到一半需要用户拿主意或补充信息时用（选哪个文件/账号、几个选项选哪个、缺个数字或名字）。问题会转给用户，等用户回答（最多 20 分钟）后把回答交给你。只问真正需要用户决定的事，能自己查到的先自己查。",
            "parameters": {"type": "object", "properties": {
                "question": {"type": "string", "description": "一句话问清楚，必要时列出选项"}
            }, "required": ["question"]}
        }}),
        json!({"type": "function", "function": {
            "name": "list_windows",
            "description": "列出应用的所有窗口（标题、是否最小化、是否在最前）。应用开了好几个窗口/文档、observe 看到的不是想要的那个时先用它。",
            "parameters": {"type": "object", "properties": {
                "app_name": {"type": "string", "description": "默认目标应用"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "focus_window",
            "description": "把应用里标题含某段文字的窗口切到最前面（会取消最小化），然后重新 observe。",
            "parameters": {"type": "object", "properties": {
                "title": {"type": "string", "description": "窗口标题里的几个字"},
                "app_name": {"type": "string", "description": "默认目标应用"}
            }, "required": ["title"]}
        }}),
        json!({"type": "function", "function": {
            "name": "quit_app",
            "description": "正常退出应用（等同 Cmd+Q / 点关闭，有未保存内容时应用会自己问）。只在任务需要时用，比如重启应用让设置生效、关掉卡死的窗口。",
            "parameters": {"type": "object", "properties": {
                "app_name": {"type": "string", "description": "默认目标应用"}
            }}
        }}),
        json!({"type": "function", "function": {
            "name": "file_dialog",
            "description": "「打开 / 保存 / 选择文件」对话框已经弹出时，直接把路径填进去，不用一级级点文件夹。先 observe 确认对话框已经出来、在最前面。save 时 path 写完整的保存路径（含文件名）。之后 observe 确认。",
            "parameters": {"type": "object", "properties": {
                "path": {"type": "string", "description": "完整路径，如 /Users/me/Desktop/报告.pdf 或 C:\\Users\\me\\Desktop\\报告.pdf"},
                "mode": {"type": "string", "enum": ["open", "save"], "description": "open：选中并打开这个文件或文件夹；save：存到这个路径"},
                "confirm": {"type": "boolean", "description": "填完是否直接按回车确认（打开/保存），默认 true"},
                "app_name": {"type": "string", "description": "对话框属于哪个应用，默认目标应用"}
            }, "required": ["path", "mode"]}
        }}),
        json!({"type": "function", "function": {
            "name": "app_dictionary",
            "description": if cfg!(target_os = "macos") {
                "查应用能不能用 AppleScript 脚本控制、能做哪些命令（它的脚本字典）。批量、重复、精确的操作（批量导出、改一堆格式、取数据）用脚本远比点界面快和稳：查到后用 run_command 跑 osascript。"
            } else {
                "查应用有没有 COM 自动化接口（如 Word.Application、Excel.Application）。批量、重复、精确的操作用脚本远比点界面快和稳：查到后用 run_command 跑 PowerShell 或 JScript（cscript）调用它。"
            },
            "parameters": {"type": "object", "properties": {
                "app_name": {"type": "string", "description": "默认目标应用"}
            }}
        }}),
    ];
    if cfg!(any(target_os = "macos", windows)) {
        tools.push(json!({"type": "function", "function": {
            "name": "menu_select",
            "description": "通过 Cua Driver 在后台调用最近观察的应用菜单。逐级填写准确菜单名，随后观察结果。",
            "parameters": {"type": "object", "properties": {
                "path": {"type": "array", "items": {"type": "string"}, "description": "从顶层菜单到目标项"}
            }, "required": ["path"]}
        }}));
    }
    tools
}

pub(super) fn is_extra(name: &str) -> bool {
    matches!(
        name,
        "wait_for" | "find_text" | "ask_user" | "list_windows" | "focus_window" | "quit_app" | "file_dialog" | "app_dictionary" | "menu_select"
    )
}

/// Everything a handler may touch in the executor's loop.
pub(super) struct Ctx<'a> {
    pub desktop: &'a actions::Session,
    pub app: &'a AppHandle,
    pub task_id: &'a str,
    pub stop: &'a Arc<AtomicBool>,
    pub target_app: &'a str,
    pub scope: &'a Scope,
    pub last_obs: &'a mut Option<Observation>,
    pub is_live: bool,
    /// Time spent waiting on the user, which does not count against the run time.
    pub paused: &'a mut Duration,
}

fn reply(r: Result<String, String>) -> Reply {
    match r {
        Ok(text) => Reply { ok: true, text },
        Err(text) => Reply { ok: false, text },
    }
}

/// Runs `name` if it is one of these tools.
pub(super) async fn run_desktop(mut ctx: Ctx<'_>, name: &str, args: &Value) -> Option<Result<Reply, String>> {
    let target_app = ctx.target_app;
    let app_arg = || args["app_name"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(target_app).to_string();
    let r = match name {
        "wait_for" => wait_for(&mut ctx, app_arg(), args).await,
        "find_text" => Ok(reply(find_text(ctx.last_obs.as_ref(), args, ctx.is_live).await)),
        "ask_user" => super::ask::ask_user(ctx.app, ctx.task_id, ctx.stop, args, &mut *ctx.paused).await,
        "list_windows" => {
            let n = app_arg();
            Ok(reply(match scoped(&ctx, &n).await {
                Err(e) => Err(e),
                Ok(()) => blocking(move || platform::app_windows(&n).map(|(app, list)| format_windows(&app, &list))).await,
            }))
        }
        "focus_window" => {
            let n = app_arg();
            let title = args["title"].as_str().unwrap_or_default().to_string();
            match scoped(&ctx, &n).await {
                Err(e) => Ok(Reply { ok: false, text: e }),
                Ok(()) => {
                    *ctx.last_obs = None;
                    let (ok, text) = actions::launch(ctx.app, ctx.stop, move || platform::focus_window(&n, &title)).await;
                    Ok(Reply { ok, text })
                }
            }
        }
        "quit_app" => {
            let n = app_arg();
            match scoped(&ctx, &n).await {
                Err(e) => Ok(Reply { ok: false, text: e }),
                Ok(()) => {
                    *ctx.last_obs = None;
                    crate::log!("computer: quit_app {n}");
                    Ok(reply(blocking(move || platform::quit_app(&n)).await))
                }
            }
        }
        #[cfg(any(target_os = "macos", windows))]
        "menu_select" => {
            let path = serde_json::from_value::<Vec<String>>(args["path"].clone()).unwrap_or_default();
            let result = match ctx.last_obs.as_ref().filter(|obs| !obs.target.is_desktop()) {
                Some(obs) if !args["app_name"].as_str().is_some_and(|n| !super::names_match(n, &obs.app_name)) => {
                    match scoped(&ctx, target_app).await {
                        Ok(()) => ctx.desktop.invoke_menu(obs.target, &path, ctx.stop).await,
                        Err(e) => Err(e),
                    }
                }
                _ => Err("请先 observe 菜单所在的应用窗口".into()),
            };
            Ok(reply(result))
        }
        "file_dialog" => {
            let n = app_arg();
            Ok(file_dialog(&mut ctx, n, args).await)
        }
        "app_dictionary" => {
            let n = app_arg();
            Ok(reply(blocking(move || app_dictionary(&n)).await))
        }
        _ => return None,
    };
    Some(r)
}

async fn scoped(ctx: &Ctx<'_>, name: &str) -> Result<(), String> {
    if is_desktop_name(name) {
        return Err("这里要填具体的应用名".into());
    }
    check_scope(ctx.scope, name).await
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()))
}

pub(super) fn format_windows(app: &str, list: &[(String, bool, bool)]) -> String {
    if list.is_empty() {
        return format!("「{app}」现在没有窗口");
    }
    let mut out = format!("「{app}」的窗口（{} 个）：", list.len());
    for (title, minimized, front) in list {
        let title = if title.is_empty() { "（无标题）" } else { title };
        out += &format!("\n- {title}{}{}", if *front { "（最前）" } else { "" }, if *minimized { "（已最小化）" } else { "" });
    }
    out
}

/// Lowercase without spaces, so OCR spacing and case don't matter.
pub(super) fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

// ---------- wait_for ----------

async fn wait_for(ctx: &mut Ctx<'_>, app_name: String, args: &Value) -> Result<Reply, String> {
    let text = args["text"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let title = args["window_title"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if text.is_none() && title.is_none() {
        return Ok(Reply { ok: false, text: "要给 text 或 window_title 其中一个".into() });
    }
    if title.is_some() && is_desktop_name(&app_name) {
        return Ok(Reply { ok: false, text: "等窗口标题要填具体的应用名".into() });
    }
    if !is_desktop_name(&app_name) {
        if let Err(e) = check_scope(ctx.scope, &app_name).await {
            return Ok(Reply { ok: false, text: e });
        }
    }
    let gone = args["gone"].as_bool().unwrap_or(false);
    let timeout = Duration::from_secs(args["timeout_s"].as_u64().unwrap_or(30).clamp(1, 180));
    let what = match (&text, &title) {
        (Some(t), _) => format!("文字「{t}」"),
        (_, Some(t)) => format!("窗口「{t}」"),
        _ => unreachable!(),
    };
    let started = Instant::now();
    let mut polls = 0u32;
    loop {
        polls += 1;
        // OCR is the slow part: every poll for the first few, then every other one.
        let use_ocr = polls <= 3 || polls % 2 == 0;
        let seen = present(ctx.desktop, ctx.stop, &app_name, text.as_deref(), title.as_deref(), use_ocr).await;
        if seen == Some(!gone) {
            *ctx.last_obs = None;
            let secs = started.elapsed().as_secs_f64();
            return Ok(Reply { ok: true, text: format!("{what}{}（等了 {secs:.1} 秒），请重新 observe", if gone { "已经消失" } else { "已经出现" }) });
        }
        if started.elapsed() >= timeout {
            *ctx.last_obs = None;
            return Ok(Reply {
                ok: false,
                text: format!("等了 {} 秒，{what}{}。请 observe 看看现在是什么情况", timeout.as_secs(), if seen.is_none() { "无法确认" } else if gone { "还在" } else { "还没出现" }),
            });
        }
        let sleep = tokio::time::sleep(Duration::from_millis(800));
        if let futures_util::future::Either::Right(_) = futures_util::future::select(Box::pin(sleep), Box::pin(until_stopped(ctx.stop))).await {
            return Err("已停止".into());
        }
        if ctx.stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
    }
}

/// Whether the text (in the accessibility tree, else on screen) or the window is there now.
async fn present(
    desktop: &actions::Session, stop: &AtomicBool, app_name: &str,
    text: Option<&str>, title: Option<&str>, use_ocr: bool,
) -> Option<bool> {
    if let Some(title) = title {
        let needle = squash(title);
        let app = app_name.to_owned();
        return blocking(move || platform::app_windows(&app)).await
            .ok().map(|(_, list)| list.iter().any(|(t, _, _)| squash(t).contains(&needle)));
    }
    let text = text?;
    let needle = squash(text);
    let obs = desktop.observe(app_name.into(), Some(text.into()), stop).await.ok()?;
    let hit = |s: &str| squash(s).contains(&needle);
    #[cfg(target_os = "macos")]
    if obs.visible_text.lines().any(hit) { return Some(true); }
    if obs.elements.iter().any(|e| hit(&e.label) || hit(&e.value)) { return Some(true); }
    // A skipped or failed read cannot confirm that the text disappeared.
    if !use_ocr { return None; }
    recognize(&obs).await.ok().map(|lines| lines.iter().any(|l| hit(&l.text)))
}

#[cfg(windows)]
pub(super) async fn click_text(obs: &Observation, reuse: bool) -> Result<Vec<ocr::Line>,String> {
    if reuse && obs.capture.original.is_some() { return recognize(obs).await; }
    let w = obs.target;
    blocking(move || ocr::recognize_bgra(&crate::context::foreground_bgra(w.id, w.pid, platform::window_geometry(w)?.rect)?)).await
}

pub(super) async fn recognize(obs: &Observation) -> Result<Vec<ocr::Line>,String> {
    if let Some(frame) = obs.capture.original.clone() {
        #[cfg(windows)]
        return blocking(move || ocr::recognize_bgra(&frame)).await;
        #[cfg(target_os = "macos")]
        return blocking(move || ocr::recognize(&frame)).await;
    }
    let frame = obs.screenshot().await?;
    blocking(move || ocr::recognize(&frame)).await
}

#[cfg(test)]
fn present_live(app_name: &str, text: Option<&str>, title: Option<&str>, ocr: bool) -> bool {
    tauri::async_runtime::block_on(present(&actions::Session::default(), &AtomicBool::new(false), app_name, text, title, ocr)).expect("observation failed")
}

// ---------- find_text ----------

async fn find_text(last_obs: Option<&Observation>, args: &Value, live: bool) -> Result<String, String> {
    let obs = last_obs.ok_or("先 observe 目标窗口，再识别它上面的字")?;
    let snapshot = obs.snapshot_id;
    let lines = recognize(obs).await?;
    let want = args["text"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let hits: Vec<&ocr::Line> = match want {
        Some(w) => {
            let n = squash(w);
            lines.iter().filter(|l| squash(&l.text).contains(&n)).collect()
        }
        None => lines.iter().collect(),
    };
    if hits.is_empty() {
        return Err(match want {
            Some(w) => format!("截图上没识别到「{w}」（共识别出 {} 行字）", lines.len()),
            None => "截图上没识别到文字".into(),
        });
    }
    let (width, height) = if live { obs.live_size() } else { (1000, 1000) };
    let x = |v: f64| (v * width as f64).round() as i64;
    let y = |v: f64| (v * height as f64).round() as i64;
    let mut out = format!("识别到 {} 行（snapshot_id {snapshot}）", hits.len());
    for l in hits.iter().take(200) {
        out += &format!("\n「{}」 中心 ({}, {}) 框 x{} y{} 宽{} 高{}", l.text, x(l.x + l.w / 2.0), y(l.y + l.h / 2.0), x(l.x), y(l.y), x(l.w), y(l.h));
    }
    if hits.len() > 200 {
        out += &format!("\n……还有 {} 行没列出，用 text 缩小范围", hits.len() - 200);
    }
    Ok(out)
}

// ---------- file_dialog ----------

async fn file_dialog(ctx: &mut Ctx<'_>, app_name: String, args: &Value) -> Reply {
    let path = args["path"].as_str().unwrap_or_default().trim().trim_matches('"').to_string();
    if path.is_empty() {
        return Reply { ok: false, text: "path 是空的".into() };
    }
    if let Err(e) = scoped(ctx, &app_name).await {
        return Reply { ok: false, text: e };
    }
    let save = args["mode"].as_str() == Some("save");
    let confirm = args["confirm"].as_bool().unwrap_or(true);
    *ctx.last_obs = None;
    let (ok, text) = actions::launch(ctx.app, ctx.stop, move || platform::file_dialog(&app_name, &path, save, confirm)).await;
    Reply { ok, text: format!("{text}。请 observe 确认（文件名、位置对不对，有没有弹「是否替换」）") }
}

// ---------- app_dictionary ----------

#[cfg(target_os = "macos")]
fn app_dictionary(app_name: &str) -> Result<String, String> {
    let path = platform::app_path(app_name).ok_or_else(|| format!("找不到「{app_name}」装在哪（试试 list_apps 里的英文名）"))?;
    let (ok, out, _, _) = crate::kit::run_raw(
        {
            let mut c = std::process::Command::new("/usr/bin/sdef");
            c.arg(&path);
            c
        },
        Duration::from_secs(20),
    )?;
    let xml = String::from_utf8_lossy(&out);
    if !ok || !xml.contains("<dictionary") {
        return Ok(format!(
            "「{app_name}」没有 AppleScript 字典（不可脚本化）。只能点界面；或者用 System Events 发快捷键、点菜单（osascript -e 'tell application \"System Events\" to tell process \"…\" to …'），或 menu_select。"
        ));
    }
    Ok(summarize_sdef(app_name, &xml))
}

/// Suites with their commands (and what they do) and object classes, from sdef XML.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn summarize_sdef(app_name: &str, xml: &str) -> String {
    let attr = |tag: &str, name: &str| -> Option<String> {
        // `split` took the tag name and its space off: put the space back.
        let tag = format!(" {tag}");
        let tag = tag.as_str();
        let start = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = tag[start..].find('"')? + start;
        Some(tag[start..end].replace("&amp;", "&").replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">"))
    };
    let mut out = format!("「{app_name}」可以用 AppleScript 控制。用 run_command 跑：osascript -e 'tell application \"{app_name}\" to …'（多行用 heredoc）。字典：");
    let mut budget = 7000usize;
    for suite in xml.split("<suite ").skip(1) {
        let head = &suite[..suite.find('>').unwrap_or(0)];
        let sname = attr(head, "name").unwrap_or_default();
        if sname == "Standard Suite" || sname == "Type Definitions" || head.contains("hidden=\"yes\"") {
            continue;
        }
        let body = &suite[..suite.find("</suite>").unwrap_or(suite.len())];
        let mut commands = Vec::new();
        for tag in body.split("<command ").skip(1) {
            let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
            if tag.contains("hidden=\"yes\"") {
                continue;
            }
            let Some(n) = attr(tag, "name") else { continue };
            let d: String = attr(tag, "description").unwrap_or_default().chars().take(70).collect();
            commands.push(if d.is_empty() { n } else { format!("{n}（{d}）") });
        }
        // Classes and the classes this suite extends, with their properties.
        let mut classes = Vec::new();
        for chunk in body.split("<class").skip(1) {
            let (is_ext, rest) = match chunk.strip_prefix("-extension ") {
                Some(r) => (true, r),
                None => match chunk.strip_prefix(' ') {
                    Some(r) => (false, r),
                    None => continue,
                },
            };
            let tag = &rest[..rest.find('>').unwrap_or(rest.len())];
            if tag.contains("hidden=\"yes\"") {
                continue;
            }
            let Some(n) = attr(tag, if is_ext { "extends" } else { "name" }) else { continue };
            let props: Vec<String> = rest.split("<property ").skip(1).filter_map(|p| attr(&p[..p.find('>').unwrap_or(p.len())], "name")).take(12).collect();
            classes.push(if props.is_empty() { n } else { format!("{n}（{}）", props.join("、")) });
        }
        if commands.is_empty() && classes.is_empty() {
            continue;
        }
        let block = format!("\n【{sname}】\n命令：{}\n对象及属性：{}", if commands.is_empty() { "（只有标准命令）".into() } else { commands.join("；") }, classes.join("；"));
        if block.len() > budget {
            out += "\n……（字典很长，以上是前面几个套件；要细节可以 run_command 跑 sdef 加 grep）";
            break;
        }
        budget -= block.len();
        out += &block;
    }
    out += "\n另外所有可脚本化应用都支持标准命令：open、close、save、quit、count、make、delete、get/set 属性。";
    out
}

#[cfg(windows)]
fn app_dictionary(app_name: &str) -> Result<String, String> {
    let stem = platform::app_path(app_name).unwrap_or_else(|| app_name.to_string());
    let known: &[(&str, &str)] = &[
        ("winword", "Word.Application"),
        ("word", "Word.Application"),
        ("excel", "Excel.Application"),
        ("powerpnt", "PowerPoint.Application"),
        ("powerpoint", "PowerPoint.Application"),
        ("outlook", "Outlook.Application"),
        ("msaccess", "Access.Application"),
        ("visio", "Visio.Application"),
        ("wps", "KWps.Application"),
        ("et", "KET.Application"),
        ("wpp", "KWPP.Application"),
        ("photoshop", "Photoshop.Application"),
        ("illustrator", "Illustrator.Application"),
        ("acrobat", "AcroExch.App"),
        ("explorer", "Shell.Application"),
    ];
    let lower = stem.to_lowercase();
    let mut progids: Vec<String> = known.iter().filter(|(k, _)| lower == *k || lower.contains(k)).map(|(_, p)| p.to_string()).collect();
    // Also any registered ProgID naming the app.
    let script = r#"$n = $env:FAIRY_APP
Get-ChildItem -Path Registry::HKEY_CLASSES_ROOT -ErrorAction SilentlyContinue |
  Where-Object { $_.PSChildName -match '^[A-Za-z][\w]*\.[A-Za-z][\w]*$' -and $_.PSChildName -like "*$n*" } |
  Where-Object { Test-Path ("Registry::HKEY_CLASSES_ROOT\" + $_.PSChildName + "\CLSID") } |
  Select-Object -First 15 -ExpandProperty PSChildName"#;
    if lower.len() >= 3 {
        if let Ok(out) = crate::kit::powershell(script, &[("FAIRY_APP", &stem)], Duration::from_secs(30)) {
            progids.extend(out.lines().map(str::trim).filter(|l| !l.is_empty() && *l != "dummy").map(str::to_string));
        }
    }
    progids.dedup();
    if progids.is_empty() {
        return Ok(format!(
            "没找到「{app_name}」的 COM 自动化接口。只能点界面；或者看看它有没有命令行参数（run_command 跑 \"<exe> /?\" 或 --help）。"
        ));
    }
    Ok(format!(
        "「{app_name}」可能可以用这些 COM 接口控制：{}\n用 run_command 试：$o = New-Object -ComObject {0}; $o | Get-Member 看它有哪些方法和属性。PowerShell 调 Office 报类型库错误时，改写成 JScript 存成 .js 用 cscript //nologo 运行（new ActiveXObject(\"{0}\")）。用完记得 Quit()。",
        progids.join("、"),
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn sdef_summary_lists_commands_and_classes() {
        let xml = r#"<dictionary><suite name="Standard Suite"><command name="open"/></suite>
<suite name="Notes Suite" code="note"><command name="show" description="Show an object &amp; select it"/>
<command name="secret" hidden="yes"/><class name="note"><property name="body"/></class><class name="folder"/>
<class-extension extends="application"><property name="selection"/></class-extension></suite></dictionary>"#;
        let s = super::summarize_sdef("Notes", xml);
        assert!(s.contains("【Notes Suite】"), "{s}");
        assert!(s.contains("show（Show an object & select it）"), "{s}");
        assert!(s.contains("note（body）；folder；application（selection）"), "{s}");
        assert!(!s.contains("secret") && !s.contains("Standard Suite"), "{s}");
    }

    #[test]
    fn windows_list_reads_well() {
        let s = super::format_windows("Word", &[("报告.docx".into(), false, true), (String::new(), true, false)]);
        assert!(s.contains("报告.docx（最前）") && s.contains("（无标题）（已最小化）"), "{s}");
    }

    #[test]
    fn squash_ignores_space_and_case() {
        assert!(super::squash("Export  Done").contains(&super::squash("export done")));
    }
}

/// Drives TextEdit for a few seconds: `cargo test --lib desktop_extra_live -- --ignored --nocapture --test-threads=1`
#[cfg(all(test, target_os = "macos"))]
mod live {
    use super::platform;

    #[test]
    #[ignore]
    fn quit_textedit() {
        println!("{:?}", platform::quit_app("TextEdit"));
    }

    #[test]
    #[ignore]
    fn desktop_extra_live() {
        let dict = super::app_dictionary("TextEdit").unwrap();
        println!("{}", dict.chars().take(400).collect::<String>());
        assert!(dict.contains("【"), "{dict}");

        platform::open_app("TextEdit").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let session = super::actions::Session::default();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let target = platform::app_target("TextEdit").unwrap();
        let invoke = |path: &[String]| tauri::async_runtime::block_on(session.invoke_menu(target, path, &stop));
        assert!(invoke(&["No Such Menu".into(), "Missing".into()]).is_err());

        let (name, windows) = platform::app_windows("TextEdit").unwrap();
        println!("{}", super::format_windows(&name, &windows));
        assert!(!windows.is_empty());
        let title = windows[0].0.clone();
        println!("{:?}", platform::focus_window("TextEdit", &title));

        let obs = tauri::async_runtime::block_on(super::actions::Session::default().observe("TextEdit".into(), None, &std::sync::atomic::AtomicBool::new(false))).unwrap();
        let lines = tauri::async_runtime::block_on(super::recognize(&obs)).unwrap();
        println!("OCR: {:?}", lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>());
        assert!(!lines.is_empty(), "the window title at least");
        assert!(super::present_live("TextEdit", None, Some(&title), false));
        assert!(!super::present_live("TextEdit", Some("zzqx-not-there"), None, true));

        println!("{:?}", platform::quit_app("TextEdit"));
    }
}

/// Notepad and Word on Windows: `cargo test --lib desktop_extra_win_live -- --ignored --nocapture`
#[cfg(all(test, windows))]
mod win_live {
    use super::platform;

    #[test]
    #[ignore]
    fn desktop_extra_win_live() {
        println!("{}", super::app_dictionary("winword").unwrap());
        let _ = std::process::Command::new("notepad.exe").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        let (name, windows) = platform::app_windows("notepad").unwrap();
        println!("{}", super::format_windows(&name, &windows));
        assert!(!windows.is_empty());
        let title = windows[0].0.clone();
        println!("{:?}", platform::focus_window("notepad", &title));
        assert!(super::present_live("notepad", None, Some(&title), false));
        let obs = platform::observe_app("notepad", None).unwrap();
        let lines = tauri::async_runtime::block_on(super::recognize(&obs)).unwrap();
        println!("OCR: {:?}", lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>());
        assert!(!lines.is_empty());
        let quit = platform::quit_app("notepad");
        println!("{quit:?}");
        assert!(quit.is_ok());
    }
}
