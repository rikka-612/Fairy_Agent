//! Windows 11-task Computer Use benchmark runner (`win_bench11_one`), mirroring
//! macOS `cua_v2_mac11_one` using Fairy's unified Cua Driver 0.73.7 backend (`cua.rs`)
//! + `progress.rs` + built-in headless CDP browser channel (`cdp.rs`).

use super::{actions, platform, Observation};
use crate::config::Config;
use crate::llm::{tool_call_message_with_items, Llm, Outcome, Slot};
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinPoint {
    x: i32,
    y: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetCursorPos(point: *mut WinPoint) -> i32;
}

fn mouse() -> WinPoint {
    let mut pt = WinPoint::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

fn front_pid() -> i64 {
    platform::foreground_window().map(|w| w.pid).unwrap_or(0)
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[ignore]
#[test]
fn win_bench11_one() -> Result<(), String> {
    let spec_path = std::env::var("FAIRY_WIN11_SPEC").map_err(|_| "需要 FAIRY_WIN11_SPEC")?;
    let spec: Value = serde_json::from_str(
        &std::fs::read_to_string(&spec_path).map_err(|e| format!("read spec: {e}"))?,
    )
    .map_err(|e| format!("parse spec: {e}"))?;

    let task_id = spec["task_id"].as_u64().unwrap_or(0);
    let goal = spec["goal"].as_str().ok_or("missing goal")?;
    let allowed_apps: Vec<String> = spec["allowed_apps"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let pinned_pids: std::collections::HashMap<String, i64> = spec["pinned_pids"]
        .as_object()
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_i64()?))).collect())
        .unwrap_or_default();
    let max_rounds = spec["max_rounds"].as_u64().unwrap_or(25) as usize;
    let max_steps = spec["max_steps"].as_u64().unwrap_or(40) as usize;
    let timeout_s = spec["timeout_s"].as_u64().unwrap_or(190);
    let out_json = spec["out_json"].as_str().ok_or("missing out_json")?;
    let out_csv = spec["out_csv"].as_str().ok_or("missing out_csv")?;
    let cdp_url: Option<String> = spec["cdp_url"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let api_key = std::env::var("DEEPSEEK_API_KEY").map_err(|_| "需要 DEEPSEEK_API_KEY")?;
    let use_proxy = std::env::var("HTTPS_PROXY").is_ok() || std::env::var("HTTP_PROXY").is_ok();
    let cfg = Config {
        api_key,
        agent_model: "deepseek-flash".into(),
        agent_fallback_key: false,
        use_proxy,
        ..Config::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let model = Llm::new(&cfg);
    let sink = tauri::ipc::Channel::new(|_| Ok(()));
    let session = actions::Session::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut progress = super::progress::Progress::default();

    // Optional built-in CDP browser channel (background headless Chromium via cdp.rs).
    let cdp_profile_dir = std::path::PathBuf::from(out_json).with_extension("cdp_profile");
    let mut cdp_session: Option<super::cdp::CdpSession> = None;
    let mut cdp_snapshot_id: u64 = 0;
    if let Some(ref url) = cdp_url {
        match super::cdp::CdpSession::launch(&cdp_profile_dir, &stop) {
            Ok(mut cdp) => match cdp.open_url(url, &stop) {
                Ok(_) => {
                    println!("  [WIN T{task_id:02}] CDP browser channel ready at {url}");
                    cdp_session = Some(cdp);
                }
                Err(e) => println!("  [WIN T{task_id:02}] CDP open_url failed: {e}"),
            },
            Err(e) => println!("  [WIN T{task_id:02}] CDP launch failed: {e}"),
        }
    }

    let wanted = [
        "list_windows",
        "observe",
        "run_steps",
        "verify_state",
        "run_script",
        "ax_press",
        "ax_set_value",
        "click",
        "drag",
        "scroll",
        "type_text",
        "send_hotkey",
        "read_text",
        "menu_select",
        "file_dialog",
        "clipboard_read",
        "clipboard_write",
        "wait",
        "note",
        "finish",
    ];
    let mut tool_list = Vec::new();
    for src in [super::computer_tools().as_array().cloned().unwrap_or_default(), super::extra::desktop_tools()] {
        for t in src {
            let name = t["function"]["name"].as_str().unwrap_or_default();
            if wanted.contains(&name) && !tool_list.iter().any(|x: &Value| x["function"]["name"] == name) {
                tool_list.push(t);
            }
        }
    }
    if cdp_session.is_some() {
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_open_url",
                "description": "在 Fairy 内置后台 CDP 浏览器通道中打开指定 URL，默认直接返回页面全文。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": {"type": "string", "description": "要打开的 http/https URL"},
                        "read": {"type": "boolean", "description": "是否同时读取页面全文，默认 true"}
                    },
                    "required": ["url"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_observe",
                "description": "观察当前 CDP 浏览器页面，返回 URL、标题、snapshot_id 和全部可交互 DOM 控件。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "可选：只筛选包含关键词的控件"}
                    }
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_click",
                "description": "点击当前 CDP 浏览器快照中指定 ref_id 的按钮或链接（需先调用 browser_observe）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ref_id": {"type": "integer", "description": "browser_observe 返回的控件编号"}
                    },
                    "required": ["ref_id"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_set_value",
                "description": "直接通过 DOM 设置指定 ref_id 控件的值并触发 input/change 事件（支持 input、textarea、select）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ref_id": {"type": "integer", "description": "browser_observe 返回的控件编号"},
                        "value": {"type": "string", "description": "要写入的值或下拉选项"}
                    },
                    "required": ["ref_id", "value"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_read_text",
                "description": "读取当前 CDP 浏览器页面的纯文本内容和链接。",
                "parameters": {"type": "object", "properties": {}}
            }
        }));
    }
    let all_tools = Value::Array(tool_list);

    let apps_label = allowed_apps.join("、");
    let cdp_hint = if let Some(ref url) = cdp_url {
        format!(
            "\n【重要】网页已在 Fairy 内置后台 CDP 浏览器通道中打开：{url}。\n\
             所有网页读取、导航、填表与点击请直接使用 browser_read_text / browser_open_url / browser_observe / browser_set_value / browser_click（100% 后台零干扰），不要对 Chrome/Edge 调用桌面 observe 或 run_steps。\n\
             桌面工具（observe / run_steps / menu_select / verify_state / file_dialog）仅用于 Notepad 等桌面应用。\n"
        )
    } else {
        String::new()
    };
    let system = format!(
        "你是 Windows 桌面执行器（已接入 Cua Driver 0.73.7）。本题允许操作的应用仅限：{apps_label}。\n\
         严格遵守任务中的每一项约束（例如保留原件、不提交表单、尽量保持后台不抢无关焦点等）。\n\
         Windows 快捷键修饰键为 ctrl（例如 [\"ctrl\",\"s\"]、[\"ctrl\",\"shift\",\"s\"]、[\"ctrl\",\"shift\",\"n\"]）。\n\
         观察时默认 include_screenshot:false。默认优先后台执行，后台明确不支持时才单步借用 foreground。\n\
         若弹出系统打开/保存文件对话框，可直接用 file_dialog 填入完整路径。\n{cdp_hint}{}",
        super::progress::GUIDE
    );
    let mut msgs = vec![
        json!({"role": "system", "content": system}),
        json!({"role": "user", "content": format!("允许应用：{apps_label}\n任务目标：{goal}\n请先确认现状再执行，完成后调用 finish。")}),
    ];

    let app_allowed = |name: &str| -> bool {
        let low = name.trim().to_lowercase();
        if low.is_empty() {
            return true;
        }
        allowed_apps.iter().any(|a| {
            let al = a.to_lowercase();
            low == al
                || low.contains(&al)
                || al.contains(&low)
                || (al.contains("notepad") && (low.contains("记事本") || low.contains("notepad")))
                || (al.contains("explorer") && (low.contains("资源管理器") || low.contains("explorer")))
                || (al.contains("chrome") && low.contains("chrome"))
                || (al.contains("edge") && (low.contains("edge") || low.contains("msedge")))
                || (al.contains("excel") && low.contains("excel"))
                || (al.contains("powerpnt") && (low.contains("powerpoint") || low.contains("powerpnt")))
                || (al.contains("code") && low.contains("code"))
        })
    };
    let resolve_pinned_pid = |name: &str| -> Option<i64> {
        let low = name.trim().to_lowercase();
        pinned_pids
            .iter()
            .find(|(k, _)| low == **k || low.contains(k.as_str()) || k.contains(low.as_str()))
            .map(|(_, &pid)| pid)
    };

    let started = Instant::now();
    let initial_front = front_pid();
    let initial_mouse = mouse();
    let mut last_front = initial_front;
    let mut last_mouse = initial_mouse;

    let mut last_obs: Option<Observation> = None;
    let mut snapshot_id = 0u64;
    let mut rounds = 0usize;
    let mut step_count = 0usize;
    let mut failures = 0usize;
    let mut action_count = 0usize;
    let mut fg_requests = 0usize;
    let mut focus_changes = 0usize;
    let mut pointer_changes = 0usize;
    let mut finished_cleanly = false;
    let mut summary = String::new();
    let mut csv_rows: Vec<String> = Vec::new();
    let mut net_retries = 0usize;

    let mut round = 0usize;
    while round < max_rounds {
        if started.elapsed().as_secs() >= timeout_s || step_count >= max_steps {
            break;
        }
        round += 1;
        rounds = round;
        let mut round_tools = all_tools.clone();
        if let Err(e) = progress.prepare_round(&mut round_tools) {
            println!("  [WIN T{task_id:02} r{round:02}] prepare_round: {e}");
        }
        let outcome = rt.block_on(model.stream_slot(
            &cfg,
            Slot::Agent,
            "low",
            msgs.clone(),
            Some(round_tools.clone()),
            &sink,
        ));
        match outcome {
            Outcome::Failed => {
                net_retries += 1;
                if net_retries <= 5 {
                    round -= 1;
                    pause(1500);
                    continue;
                }
                summary = "模型调用连续失败".into();
                break;
            }
            Outcome::Answer(a) => {
                net_retries = 0;
                let ans = a.trim().to_string();
                match progress.review(&ans) {
                    Ok(None) => {
                        finished_cleanly = true;
                        summary = ans;
                        break;
                    }
                    Ok(Some(hint)) => {
                        msgs.push(json!({"role": "assistant", "content": ans}));
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    Err(e) => {
                        summary = format!("review err: {e}");
                        break;
                    }
                }
            }
            Outcome::Tools { calls, content, reasoning, response_items } => {
                net_retries = 0;
                msgs.push(tool_call_message_with_items(&calls, &content, &reasoning, &response_items));
                let mut done = false;
                let mut interrupted = false;
                for c in &calls {
                    if interrupted || !round_tools.as_array().unwrap().iter().any(|t| t["function"]["name"] == c.name) {
                        interrupted = true;
                        msgs.push(json!({"role":"tool","tool_call_id":c.id,"content":"未执行，请根据当前状态和可用工具继续。"}));
                        continue;
                    }
                    if step_count >= max_steps {
                        done = true;
                        break;
                    }
                    let args = c.json();
                    let is_finish = c.name == "finish";
                    if !is_finish {
                        step_count += 1;
                    }
                    let mode_str = args["mode"]
                        .as_str()
                        .or_else(|| args["delivery_mode"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let step_fg = c.name == "run_steps"
                        && args["steps"].as_array().is_some_and(|steps| {
                            steps.iter().any(|s| {
                                s.to_string().contains("\"delivery_mode\":\"foreground\"")
                                    || s.to_string().contains("\"mode\":\"foreground\"")
                            })
                        });
                    if mode_str == "foreground"
                        || args["foreground_fallback"] == true
                        || args["allow_foreground"] == true
                        || step_fg
                        || c.name == "file_dialog"
                    {
                        fg_requests += 1;
                    }
                    let is_action = !matches!(
                        c.name.as_str(),
                        "observe"
                            | "list_windows"
                            | "read_text"
                            | "note"
                            | "wait"
                            | "verify_state"
                            | "finish"
                            | "clipboard_read"
                            | "browser_observe"
                            | "browser_read_text"
                    );
                    if is_action {
                        action_count += 1;
                    }
                    let app_label = args["app_name"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| last_obs.as_ref().map(|o| o.app_name.clone()))
                        .unwrap_or_default();

                    let mut progress_recorded = false;
                    let (ok, out) = match c.name.as_str() {
                        "finish" => {
                            let s = args["summary"].as_str().unwrap_or("").trim().to_string();
                            match progress.review(&s) {
                                Ok(None) => {
                                    finished_cleanly = true;
                                    summary = s;
                                    done = true;
                                    (true, "OK".into())
                                }
                                Ok(Some(hint)) => (false, hint.into()),
                                Err(e) => {
                                    summary = format!("review err: {e}");
                                    done = true;
                                    (false, e)
                                }
                            }
                        }
                        "list_windows" => {
                            let app = args["app_name"]
                                .as_str()
                                .unwrap_or(allowed_apps.first().map(String::as_str).unwrap_or(""));
                            if !app_allowed(app) {
                                (false, format!("仅限本题应用 {allowed_apps:?}"))
                            } else {
                                let pid = resolve_pinned_pid(app);
                                let app_filter = if pid.is_some() { None } else { Some(app) };
                                match rt.block_on(session.list_windows_driver(pid, app_filter, &stop)) {
                                    Ok(list) if !list.is_empty() => {
                                        let lines: Vec<String> = list
                                            .into_iter()
                                            .map(|(p, wid, an, t)| format!("- [pid={p} wid={wid}] {an}：{t}"))
                                            .collect();
                                        (true, format!("窗口列表：\n{}", lines.join("\n")))
                                    }
                                    _ => match platform::app_windows(app) {
                                        Ok((name, list)) => {
                                            let lines: Vec<String> = list
                                                .into_iter()
                                                .map(|(t, min, fr)| {
                                                    format!(
                                                        "- {t}{}{}",
                                                        if fr { "（最前）" } else { "" },
                                                        if min { "（最小化）" } else { "" }
                                                    )
                                                })
                                                .collect();
                                            (true, format!("「{name}」窗口：\n{}", lines.join("\n")))
                                        }
                                        Err(e) => (false, e),
                                    },
                                }
                            }
                        }
                        "observe" => {
                            let name = args["app_name"]
                                .as_str()
                                .unwrap_or(allowed_apps.first().map(String::as_str).unwrap_or(""))
                                .to_string();
                            if !app_allowed(&name) {
                                (false, format!("仅限本题应用 {allowed_apps:?}"))
                            } else {
                                let title = args["title"].as_str().map(String::from);
                                let query = args["query"].as_str().map(String::from);
                                let since = args["since"].as_str().map(String::from);
                                let include_screenshot = args["include_screenshot"].as_bool().unwrap_or(false);
                                let res = if let Some(pid) = resolve_pinned_pid(&name) {
                                    match rt.block_on(session.list_windows_driver(Some(pid), None, &stop)) {
                                        Ok(wins) => {
                                            let picked = if let Some(ref t) = title {
                                                wins.iter().find(|(_, _, _, wt)| wt == t || wt.contains(t.as_str()))
                                            } else {
                                                wins.first()
                                            };
                                            match picked {
                                                Some(&(p, wid, _, _)) => rt.block_on(session.observe_target(
                                                    super::WindowTarget { pid: p, id: wid },
                                                    query,
                                                    since,
                                                    include_screenshot,
                                                    last_obs.as_ref(),
                                                    &stop,
                                                )),
                                                None => Err(format!("未找到 pid={pid} 的匹配窗口")),
                                            }
                                        }
                                        Err(e) => Err(e),
                                    }
                                } else {
                                    let first_try = rt.block_on(session.observe_with_opts(
                                        name.clone(),
                                        title.clone(),
                                        query.clone(),
                                        since.clone(),
                                        include_screenshot,
                                        last_obs.as_ref(),
                                        &stop,
                                    ));
                                    match first_try {
                                        Ok(obs) => Ok(obs),
                                        Err(err) => {
                                            match rt.block_on(session.list_windows_driver(None, Some(&name), &stop)) {
                                                Ok(wins) if !wins.is_empty() => {
                                                    let picked = if let Some(ref t) = title {
                                                        wins.iter().find(|(_, _, _, wt)| wt == t || wt.contains(t.as_str()))
                                                    } else {
                                                        wins.first()
                                                    };
                                                    if let Some(&(p, wid, _, _)) = picked {
                                                        rt.block_on(session.observe_target(
                                                            super::WindowTarget { pid: p, id: wid },
                                                            query,
                                                            since,
                                                            include_screenshot,
                                                            last_obs.as_ref(),
                                                            &stop,
                                                        ))
                                                    } else {
                                                        Err(err)
                                                    }
                                                }
                                                _ => Err(err),
                                            }
                                        }
                                    }
                                };
                                match res {
                                    Ok(mut obs) => {
                                        snapshot_id += 1;
                                        obs.snapshot_id = snapshot_id;
                                        let text = super::format_observation(&obs);
                                        last_obs = Some(obs);
                                        (true, text)
                                    }
                                    Err(e) => (false, e),
                                }
                            }
                        }
                        "run_steps" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 run_steps".into()),
                            Some(obs) => match rt.block_on(session.run_steps(obs, &args, None, &stop)) {
                                Ok(batch) => {
                                    progress_recorded = true;
                                    batch.apply(&mut progress, &mut last_obs, &mut snapshot_id)
                                }
                                Err(e) => {
                                    last_obs = None;
                                    (false, e)
                                }
                            },
                        },
                        "verify_state" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 verify_state".into()),
                            Some(obs) => {
                                progress_recorded = true;
                                progress.verification_result(rt.block_on(session.verify_state(obs, &args, &stop)))
                            }
                        },
                        "run_script" => {
                            let active_app = last_obs
                                .as_ref()
                                .map(|o| o.app_name.clone())
                                .unwrap_or_else(|| allowed_apps.first().cloned().unwrap_or_default());
                            let active_pid = last_obs.as_ref().map(|o| o.target.pid).filter(|&p| p > 0);
                            let primary = allowed_apps.first().map(String::as_str).unwrap_or("");
                            let res = rt.block_on(session.run_script(
                                primary,
                                Some(active_app.as_str()),
                                active_pid,
                                &args,
                                None,
                                &stop,
                            ));
                            if let Some(obs) = last_obs.as_mut() {
                                obs.invalidate_snapshot();
                            }
                            match res {
                                Ok((ok, text)) => (ok, text),
                                Err(e) => (false, e),
                            }
                        }
                        "menu_select" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 menu_select".into()),
                            Some(obs) => {
                                let path: Vec<String> = args["path"]
                                    .as_array()
                                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                match rt.block_on(session.invoke_menu(obs.target, &path, &stop)) {
                                    Ok(t) => (true, t),
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "read_text" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口".into()),
                            Some(obs) => match rt.block_on(session.read_text(obs, &stop)) {
                                Ok((mut fresh, text)) => {
                                    snapshot_id += 1;
                                    fresh.snapshot_id = snapshot_id;
                                    let controls = super::format_observation(&fresh);
                                    last_obs = Some(fresh);
                                    (true, format!("窗口文字\n{text}\n最新快照\n{controls}"))
                                }
                                Err(e) => (false, e),
                            },
                        },
                        "file_dialog" => {
                            let app = args["app_name"]
                                .as_str()
                                .unwrap_or(allowed_apps.first().map(String::as_str).unwrap_or(""));
                            let path = args["path"].as_str().unwrap_or("");
                            let save = args["mode"].as_str() == Some("save");
                            let confirm = args["confirm"].as_bool().unwrap_or(true);
                            if !app_allowed(app) {
                                (false, format!("仅限本题应用 {allowed_apps:?}"))
                            } else {
                                last_obs = None;
                                match platform::file_dialog(app, path, save, confirm) {
                                    Ok(t) => (true, t),
                                    Err(e) => (false, e),
                                }
                            }
                        }
                        "clipboard_read" => match platform::clipboard_read() {
                            Ok(t) => (true, t),
                            Err(e) => (false, e),
                        },
                        "clipboard_write" => {
                            let text = args["text"].as_str().unwrap_or("");
                            match platform::clipboard_write(text) {
                                Ok(()) => (true, "已写入剪贴板".into()),
                                Err(e) => (false, e),
                            }
                        }
                        "browser_open_url" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                let url = args["url"].as_str().unwrap_or("").trim().to_string();
                                if url.is_empty() {
                                    (false, "url 为空".into())
                                } else {
                                    let read = args["read"].as_bool().unwrap_or(true);
                                    match cdp.open_url(&url, &stop) {
                                        Ok(msg) => {
                                            if read {
                                                match cdp.read_text(14000) {
                                                    Ok(text) => (true, format!("{msg}\n页面文本：\n{text}")),
                                                    Err(e) => (true, format!("{msg}\n读取文本失败：{e}")),
                                                }
                                            } else {
                                                (true, msg)
                                            }
                                        }
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_observe" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                let query = args["query"].as_str().map(String::from);
                                cdp_snapshot_id += 1;
                                match cdp.observe(cdp_snapshot_id, query.as_deref()) {
                                    Ok(obs) => {
                                        let mut lines = vec![
                                            format!("url: {}", obs.url),
                                            format!("title: {}", obs.title),
                                            format!("snapshot_id: {}", obs.snapshot_id),
                                        ];
                                        for el in &obs.elements {
                                            lines.push(format!(
                                                "#{} [{}] \"{}\" value=\"{}\"",
                                                el.id, el.role, el.label, el.value
                                            ));
                                        }
                                        (true, lines.join("\n"))
                                    }
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "browser_click" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                if cdp_snapshot_id == 0 {
                                    (false, "请先调用 browser_observe 获取快照".into())
                                } else {
                                    let ref_id = args["ref_id"].as_u64().unwrap_or(0) as usize;
                                    match cdp.ax_press(cdp_snapshot_id, ref_id) {
                                        Ok(t) => (true, t),
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_set_value" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                if cdp_snapshot_id == 0 {
                                    (false, "请先调用 browser_observe 获取快照".into())
                                } else {
                                    let ref_id = args["ref_id"].as_u64().unwrap_or(0) as usize;
                                    let value = args["value"].as_str().unwrap_or("");
                                    match cdp.ax_set_value(cdp_snapshot_id, ref_id, value) {
                                        Ok(t) => (true, t),
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_read_text" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => match cdp.read_text(16000) {
                                Ok(t) => (true, t),
                                Err(e) => (false, e),
                            },
                        },
                        "wait" => {
                            let ms = args["ms"].as_u64().unwrap_or(500).clamp(100, 5000);
                            pause(ms);
                            (true, format!("已等待 {ms} ms"))
                        }
                        "note" => {
                            let text = args["text"].as_str().unwrap_or("").trim();
                            if text.is_empty() { (false, "note 为空".into()) } else { (true, format!("已记下：{text}")) }
                        }
                        other => match actions::snapshot(last_obs.as_ref(), &args) {
                            Ok(obs) => rt.block_on(actions::run(&session, None, &stop, other, &args, obs)),
                            Err(e) => e.tool_output(),
                        },
                    };

                    if !ok && !is_finish {
                        failures += 1;
                    }
                    let mut nudge_opt: Option<&'static str> = None;
                    interrupted = !ok;
                    if !progress_recorded && !is_finish {
                        nudge_opt = progress.record(&c.name, ok, &out);
                    }

                    let cur_front = front_pid();
                    let cur_mouse = mouse();
                    let front_changed = cur_front != last_front;
                    let mouse_changed = (cur_mouse.x - last_mouse.x).abs() > 2
                        || (cur_mouse.y - last_mouse.y).abs() > 2;
                    if front_changed {
                        focus_changes += 1;
                        last_front = cur_front;
                    }
                    if mouse_changed {
                        pointer_changes += 1;
                        last_mouse = cur_mouse;
                    }
                    let still_initial = cur_front == initial_front;
                    let fail_summary = if ok {
                        String::new()
                    } else {
                        out.replace([',', '\n', '\r'], " ").chars().take(60).collect()
                    };
                    if !is_finish {
                        csv_rows.push(format!(
                            "{task_id},{step_count},{round},{},{},{},{},{},{},{},false,{:.1},{fail_summary}",
                            c.name,
                            app_label.replace(',', " "),
                            mode_str,
                            ok,
                            front_changed,
                            mouse_changed,
                            still_initial,
                            started.elapsed().as_secs_f64()
                        ));
                    }

                    println!(
                        "  [WIN T{:02} r{:02}] {} ok={} -> {}",
                        task_id,
                        round,
                        c.name,
                        ok,
                        out.replace('\n', " ").chars().take(150).collect::<String>()
                    );
                    msgs.push(json!({"role": "tool", "tool_call_id": c.id, "content": out}));
                    if let Some(hint) = nudge_opt {
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    if done {
                        break;
                    }
                }
                if done {
                    break;
                }
            }
        }
    }

    drop(cdp_session);
    if cdp_url.is_some() {
        let _ = std::fs::remove_dir_all(&cdp_profile_dir);
    }

    let report = json!({
        "task_id": task_id,
        "rounds": rounds,
        "steps": step_count,
        "failures": failures,
        "actions": action_count,
        "fg_requests": fg_requests,
        "focus_changes": focus_changes,
        "pointer_changes": pointer_changes,
        "finished_cleanly": finished_cleanly,
        "elapsed_s": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "summary": summary,
    });
    std::fs::write(out_json, serde_json::to_string_pretty(&report).unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(out_csv, csv_rows.join("\n") + if csv_rows.is_empty() { "" } else { "\n" })
        .map_err(|e| e.to_string())?;
    println!("DONE WIN T{task_id:02}: {}", report);
    Ok(())
}
