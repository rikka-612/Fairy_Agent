//! The voice connection and independent visual turns share desktop tools.
#[cfg(any(windows, target_os = "macos"))]
use crate::computer::OmniDesktop;
#[cfg(any(windows, target_os = "macos"))]
use tauri::Manager;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{client::IntoClientRequest, http::HeaderValue},
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) async fn connect(key: &str) -> Result<Socket, String> {
    const ENDPOINT: &str =
        "wss://cn-beijing.maas.qianwenaiapi.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime";
    let mut request = ENDPOINT.into_client_request().map_err(|e| e.to_string())?;
    let mut auth =
        HeaderValue::from_str(&format!("Bearer {}", key.trim())).map_err(|_| "千问密钥格式无效")?;
    auth.set_sensitive(true);
    request.headers_mut().insert("Authorization", auth);
    connect_async_with_config(request, None, true).await.map(|r| r.0).map_err(|e| e.to_string())
}

pub(super) const DESKTOP_ACTIONS: &str = "你可点击、拖动鼠标、按方向滚动、按名称打开和切换应用、输入文字、使用按键或组合键。点击和拖拽坐标按整幅画面归一化，左上角 (0,0)，右下角 (1000,1000)，x 向右，y 向下。";

fn click() -> Value {
    json!({"type":"function","function":{
        "name":"click","description":"控件、可读文字和图标优先按 name 匹配。提供完整的归一化坐标 x、y 时直接点击该位置，即使同时提供 name。",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"控件的真实名称、画面原文或图标含义。区域和位置描述不属于名称。"},
            "x":{"type":"number"},"y":{"type":"number"}
        }}
    }})
}

pub(crate) fn scroll() -> Value {
    json!({"type":"function","function":{
        "name":"scroll","description":"滚动当前窗口。",
        "parameters":{"type":"object","properties":{
            "direction":{"type":"string","description":"滚动方向 up、down、left 或 right"},
            "amount":{"type":"integer","description":"沿 direction 滚动的距离，以滚轮格数计，省略时为 3 格。"}
        },"required":["direction"]}
    }})
}

fn switch_app() -> Value {
    json!({"type":"function","function":{
        "name":"switch_app","description":"按名称打开应用或切换到已有窗口。",
        "parameters":{"type":"object","properties":{
            "app_name":{"type":"string","description":"应用名称"}
        },"required":["app_name"]}
    }})
}

pub(super) fn desktop_tools() -> Vec<Value> {
    let drag = json!({"type":"function","function":{
        "name":"drag","description":"从归一化坐标 (from_x, from_y) 按下鼠标左键，拖到 (to_x, to_y) 后松开。",
        "parameters":{"type":"object","properties":{
            "from_x":{"type":"number"},"from_y":{"type":"number"},
            "to_x":{"type":"number"},"to_y":{"type":"number"},
            "hold_ms":crate::computer::hold_ms_schema()
        },"required":["from_x","from_y","to_x","to_y"]}
    }});
    let text = json!({"type":"function","function":{
        "name":"type_text","description":"在当前焦点输入文字。",
        "parameters":{"type":"object","properties":{
            "text":{"type":"string","description":"要输入的原文"},
            "replace":{"type":"boolean","description":"输入前全选"},
            "press_enter":{"type":"boolean","description":"输入后按回车"}
        },"required":["text"]}
    }});
    let mut key = json!({"type":"function","function":{
        "name":"press_key","description":"在当前窗口按键或组合键。",
        "parameters":{"type":"object","properties":{
            "key":{"type":"string","description":"键名，也可用 + 连接修饰键和主键"},
            "modifiers":{"type":"array","items":{"type":"string"},"description":"同时按下的修饰键"}
        },"required":["key"]}
    }});
    if cfg!(windows) {
        key["function"]["parameters"]["properties"]["hold_ms"] = crate::computer::hold_ms_schema();
    }
    vec![click(), drag, scroll(), switch_app(), text, key]
}

pub(crate) fn delegate_tool() -> Value {
    let mut click = json!({"name":{"type":"string"},"x":{"type":"number"},"y":{"type":"number"}});
    if cfg!(windows) { click["hold_ms"] = crate::computer::hold_ms_schema(); }
    json!({"type":"function","function":{
        "name":"delegate_live",
        "description":"千问观察当前窗口，画面条件满足时执行一次指定动作，随即返回操作回执。",
        "parameters":{"type":"object","properties":{
            "condition":{"type":"string","description":"等待出现的画面条件"},
            "action":{"type":"object","description":"已确定的一个动作及参数",
                "minProperties":1,"maxProperties":1,"additionalProperties":false,
                "properties":{
                    "click":{"type":"object","description":"可识别的控件优先按 name 点击。提供完整的 x、y 时直接点击执行 Agent 当前完整窗口截图的像素坐标，即使同时提供 name。",
                        "properties":click,
                        "anyOf":[{"required":["name"]},{"required":["x","y"]}]},
                    "scroll":scroll()["function"]["parameters"],
                    "switch_app":switch_app()["function"]["parameters"]
                }}
        },"required":["condition","action"]}
    }})
}

pub(crate) fn delegation(args: &Value) -> Result<(&str, DirectCall), String> {
    let condition = args["condition"].as_str().map(str::trim).filter(|s| !s.is_empty())
        .ok_or("缺少画面条件 condition")?;
    let action = args["action"].as_object().filter(|a| a.len() == 1)
        .ok_or("action 需要一个动作及参数")?;
    let (name, params) = action.iter().next().unwrap();
    let mut call = desktop_call(name, params)?.ok_or("未知的桌面动作")?;
    call.executor_pixels = call.args["x"].is_number();
    Ok((condition, call))
}

#[derive(Default)]
pub(crate) struct Direct {
    pub calls: Vec<DirectCall>,
    pub standalone: bool,
}

pub(crate) struct DirectCall {
    pub name: &'static str,
    pub args: Value,
    pub(crate) executor_pixels: bool,
    pub(super) parallel: bool,
    pub control: Option<Value>,
    #[cfg(any(windows, target_os = "macos"))]
    pub read: Option<crate::computer::live_vision::ClickRead>,
    id: Value,
    reply: Option<oneshot::Sender<Value>>,
}

pub(super) fn direct_call(item: &Value) -> Result<Option<DirectCall>, String> {
    if item["name"] == "update_tasks" { return Ok(None); }
    let args: Value =
        serde_json::from_str(item["arguments"].as_str().ok_or("缺少参数")?).map_err(|e| e.to_string())?;
    let mut call = match item["name"].as_str().unwrap_or_default() {
        "drag" => {
            let mut params = json!({});
            for axis in ["from_x","from_y","to_x","to_y"] {
                if !args[axis].is_number() { return Err(format!("拖拽需要坐标 {axis}")); }
                params[axis] = args[axis].clone();
            }
            if let Some(hold) = args.get("hold_ms") { params["hold_ms"] = hold.clone(); }
            DirectCall::new("drag", params)
        }
        "type_text" => {
            let text = args["text"].as_str().ok_or("缺少输入文字 text")?;
            let mut params = json!({"text":text});
            for flag in ["replace", "press_enter"] {
                if let Some(v) = args.get(flag) {
                    params[flag] = json!(v.as_bool().ok_or_else(|| format!("{flag} 需要布尔值"))?);
                }
            }
            DirectCall::new("type_text", params)
        }
        "press_key" => {
            let chord = args["key"].as_str().ok_or("缺少按键 key")?;
            let mut keys: Vec<_> = chord.split('+').map(str::trim).collect();
            let key = keys.pop().filter(|s| !s.is_empty()).ok_or("缺少按键 key")?;
            if let Some(mods) = args.get("modifiers") {
                for m in mods.as_array().ok_or("modifiers 需要修饰键名称数组")? {
                    keys.push(m.as_str().ok_or("修饰键名称需要是文本")?);
                }
            }
            let mut params = json!({"key":key});
            if !keys.is_empty() { params["modifiers"] = json!(keys); }
            if cfg!(windows) && let Some(hold) = args.get("hold_ms") {
                params["hold_ms"] = hold.clone();
            }
            DirectCall::new("press_key", params)
        }
        name => match desktop_call(name, &args)? {
            Some(call) => call,
            None => return Ok(None),
        },
    };
    call.id = item["call_id"].clone();
    call.parallel = args["parallel"] == true;
    Ok(Some(call))
}

fn desktop_call(name: &str, args: &Value) -> Result<Option<DirectCall>, String> {
    let (name, params) = match name {
        "click" => {
            let mut params = if args["x"].is_number() && args["y"].is_number() {
                json!({"x":args["x"],"y":args["y"]})
            } else if let Some(label) = args["name"].as_str().filter(|s| !s.trim().is_empty()) {
                json!({"name":label})
            } else {
                return Err("点击需要目标名称或完整的坐标 x、y".into());
            };
            if cfg!(windows) && let Some(hold) = args.get("hold_ms") { params["hold_ms"] = hold.clone(); }
            ("click", params)
        }
        "switch_app" => {
            let app = args["app_name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("缺少应用名称")?;
            ("switch_app", json!({"app_name":app}))
        }
        "scroll" => {
            let direction = args["direction"].as_str().ok_or("缺少滚动方向")?;
            let mut params = json!({"direction":direction});
            if let Some(amount) = args.get("amount") {
                params["amount"] = amount.clone();
            }
            ("scroll", params)
        }
        _ => return Ok(None),
    };
    Ok(Some(DirectCall::new(name, params)))
}

pub(super) fn output(id: &Value, value: Value) -> Value {
    json!({"type":"conversation.item.create","item":{
        "type":"function_call_output","call_id":id,"output":value.to_string()
    }})
}

pub(super) fn message_text(output: &Value) -> String {
    output
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"] == "message")
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter_map(|part| part["text"].as_str())
        .collect()
}

pub(crate) fn api_key() -> Option<String> {
    std::env::var("FAIRY_OMNI_API_KEY").ok().filter(|key| !key.trim().is_empty())
}

#[derive(serde::Deserialize)]
pub(crate) struct Report {
    pub result: String,
    pub delegate: Option<String>,
}

fn final_message(output: &Value) -> Option<String> {
    if output.as_array()?.iter().any(|item| item["type"] == "function_call") {
        return None;
    }
    let result = message_text(output);
    (!result.trim().is_empty()).then_some(result)
}

fn visual_settings(instructions: String, tools: Value) -> Value {
    json!({"type":"session.update","session":{
        "modalities":["text"],"turn_detection":null,"input_audio_transcription":null,
        "video":{"input":{"representation_compact":"normal"}},
        "instructions":format!("当前操作系统为 {}。{instructions}", std::env::consts::OS),"tools":tools
    }})
}

// Image turns expire from the realtime conversation. Keep the ordered inputs
// with the goal, including repeated clicks and differences between request and hit.
fn task_state(goal: &str, receipts: &[Value]) -> Value {
    let inputs: Vec<_> = receipts.iter().map(|r| {
        let mut input = json!({"tool":r["tool"],"args":r["args"],"ok":r["ok"],"result":r["result"]});
        if let Some(label) = r["control"].get("label") {
            input[if r["ok"] == false { "匹配目标" } else { "实际目标" }] = label.clone();
        }
        if let Some(role) = r["control"].get("role") {
            input["role"] = role.clone();
        }
        if let Some(line) = r["control"].get("ocr_line") {
            input["所在行"] = line.clone();
        }
        input
    }).collect();
    json!({"本轮目标":goal, "输入记录（时间正序）":inputs})
}

// Each visual turn starts a new connection. The transcript is available
// immediately, including corrections made while the memo is being updated.
fn add_user_context(service: &crate::live::Service, key: &str, state: &mut Value) {
    let host = service.0.lock().unwrap();
    if let Some(s) = host.session.as_ref().filter(|s| s.matches_run(key)) {
        state["用户原话（时间正序）"] = json!(s.dialogue.user_history);
        state["会话备忘录"] = json!(s.current_memo());
    }
}

fn completion_state(mut state: Value, report: &str, image: Result<String, String>) -> Value {
    state["执行报告"] = json!(report);
    match image {
        Ok(jpeg) => json!([
            {"type":"text","text":state.to_string()},
            {"type":"image","image_url":format!("data:image/jpeg;base64,{jpeg}")}
        ]),
        Err(error) => {
            state["画面读取失败"] = json!(error);
            Value::String(state.to_string())
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
async fn review_completion(
    app: &tauri::AppHandle, key: &str, stop: &std::sync::atomic::AtomicBool, goal: &str,
    receipts: &[Value], report: &str, image: Option<String>,
) -> Result<Option<String>, String> {
    let trace = crate::live::trace::Trace::run(Some(key));
    let started = std::time::Instant::now();
    let check = async {
        let st = app.state::<crate::App>();
        let route = st.turn_cfg.lock().unwrap().providers.get("systemone").cloned().ok_or("未配置 SystemOne")?;
        let image = match image {
            Some(jpeg) => Ok(jpeg),
            None => crate::live::vision(app).ok_or("当前 Live 会话已关闭")?.foreground_image().await,
        };
        let mut state = task_state(goal, receipts);
        add_user_context(&app.state::<crate::live::Service>(), key, &mut state);
        let question = ("completion", "结合用户要求（语音转写可能有同音字）、实际操作、执行报告和画面，用户的要求是否全部完成？",
            json!({"已完成":"操作和结果符合用户要求","未完成":"存在明确的漏做、错做或结果不符","不确定":"证据不足，无法判断"}));
        let answer = st.llm.system_choices(&route, trace, &[question], completion_state(state, report, image)).await?;
        Ok::<_, String>(answer["completion"].clone())
    };
    let verdict = tokio::select! {
        _ = crate::computer::until_stopped(stop) => return Err("已停止".into()),
        v = check => v,
    };
    trace.event("omni_completion", json!({"inputs":receipts.len(),"duration_ms":started.elapsed().as_millis(),
        "choice":verdict.as_ref().ok(),"error":verdict.as_ref().err()}));
    Ok(review_feedback(report, verdict.as_ref().ok()))
}

fn review_feedback(report: &str, verdict: Option<&Value>) -> Option<String> {
    verdict.is_some_and(|v| v == "未完成").then(|| format!("{report}\nSystemOne 复核：未完成。"))
}

fn visual_state(goal: &str, history: &[Value], receipt: &Value, progress: &str, errors: &[Value]) -> Value {
    let mut state = task_state(goal, history);
    if !receipt.is_null() { state["上次操作回执"] = receipt.clone(); }
    if !progress.is_empty() { state["上次进度报告"] = json!(progress); }
    if !errors.is_empty() { state["上轮工具错误"] = json!(errors); }
    state
}

pub(super) fn name_counts(state: &Value) -> Value {
    json!({"desktop":state["桌面项目"].as_array().map(Vec::len),
        "taskbar":state["任务栏应用按钮"].as_array().map(Vec::len)})
}

pub(super) fn local_settings(state: &Value) -> Value {
    let mut tools = desktop_tools();
    tools.push(json!({"type":"function","function":{
        "name":"update_tasks","description":"汇报中间进度或交给执行 Agent。即使在 result 中写了“已完成”，任务也会继续。",
        "parameters":{"type":"object","properties":{
            "result":{"type":"string","description":"阶段性进展、剩余要求或遇到的问题"},
            "delegate":{"type":"string","description":"交给执行 Agent 处理的具体事项。省略时继续接收新画面。"}
        },"required":["result"]}
    }}));
    visual_settings(
        format!("你是 Fairy，正在操作当前窗口。{DESKTOP_ACTIONS}每次会收到回执和新画面。\
            执行 Agent 可以按坐标点击、沿指定轨迹拖动鼠标、使用键盘和应用工具，正在同时预写步骤，交接前不会操作。\
            操作回执描述输入发送情况，实际目标是本次输入命中的对象。画面显示操作后的状态。\
            结合操作记录和当前画面，比较之前操作的预期效果和实际变化。没有进展时，重新审视自己对画面和交互方式的理解。\
            交接时会一并传递当前情况和操作记录。文字里的操作不会执行。\n任务上下文：{state}\n\
            对照用户原话和当前画面判断整项任务是否完成。尚有要求未完成时，可继续操作、用 update_tasks 报告进度或填写 delegate 交接。\
            全部要求已经达成时，就在本轮收尾，直接向用户简短报告能确认的结果，不调用任何工具。只有这样的直接回复会触发完成复核。"),
        Value::Array(tools),
    )
}

fn watch_settings(condition: &str) -> Value {
    visual_settings(
        format!("判断最新一帧画面是否满足条件。条件：{condition}\n只输出一个数字。满足输出 1，尚未满足输出 0。"),
        json!([]),
    )
}

fn condition_met(output: &Value) -> Result<bool, String> {
    let text = message_text(output);
    match text.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(format!("未收到画面条件的判断，动作未执行。千问返回：{text}")),
    }
}

// Qwen drops old images and queues tool outputs even after item deletion.
// Each visual decision gets its own session. The microphone stays connected.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn local(
    app: &tauri::AppHandle,
    key: &str,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    goal: &str,
    delegated: Option<DirectCall>,
    completion: Option<String>,
    desktop: &mut OmniDesktop<'_>,
) -> Result<Report, String> {
    use crate::{computer::until_stopped, live};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let vision = live::vision(app).ok_or("当前 Live 会话已关闭")?;
    let token = api_key().ok_or("未配置千问实时模型")?;
    let trace = live::Trace::run(Some(key));
    let mut progress = String::new();
    let mut review = completion.map(|result| (result, None));
    let mut errors = Vec::new();
    let mut frame_index = 0;
    // The realtime transport commits a JPEG together with an audio buffer.
    let silence = json!({"type":"input_audio_buffer.append","audio":STANDARD.encode([0u8;3200])});
    loop {
        live::wait_dispatch(app, key).await?;
        if let Some((result, image)) = review.take() {
            let Some(feedback) = review_completion(app, key, stop, goal, desktop.history, &result, image).await? else {
                return Ok(Report { result, delegate: None });
            };
            progress = feedback;
        }
        frame_index += 1;
        let start = std::time::Instant::now();
        let mut socket = tokio::select! {
            _ = until_stopped(stop) => return Err("已停止".into()),
            value = connect(&token) => value?,
        };
        trace.event("omni_connected", json!({"index":frame_index,"duration_ms":start.elapsed().as_millis()}));
        macro_rules! send {
            ($event:expr) => {
                socket.send(Message::Text($event.to_string())).await.map_err(|e| e.to_string())?
            };
        }
        // The previous action may have changed focus while connecting.
        if !desktop.history.is_empty() { desktop.follow_foreground(app, key); }
        let target = desktop.target.ok_or("没有千问任务对应的窗口")?;
        let capture = std::time::Instant::now();
        let (image, frame) = vision.next_frame(target, capture).await.inspect_err(|error| {
            trace.record("omni_frame_failed", json!({"index":frame_index,"target":live::trace::window(Some(target)),
                "foreground":live::trace::window(crate::computer::live_front()),"capture_ms":capture.elapsed().as_millis(),
                "vision":vision.status(Some(target))}), || json!({"error":error}));
        })?;
        let capture_ms = capture.elapsed().as_millis();
        let dimensions = frame.dimensions();
        let (settings, names) = if delegated.is_some() {
            (watch_settings(goal), Value::Null)
        } else {
            let mut state = visual_state(goal, desktop.history, &desktop.receipt.lock().unwrap(), &progress, &errors);
            add_user_context(&app.state::<live::Service>(), key, &mut state);
            #[cfg(windows)]
            { state["当前前台窗口"] = json!(desktop.foreground_info()); }
            vision.add_desktop_names(Some(target), &mut state);
            trace.record("omni_frame_context", json!({"index":frame_index,"inputs":desktop.history.len(),
                "user_turns":state["用户原话（时间正序）"].as_array().map(Vec::len),
                "memo_lines":state["会话备忘录"].as_array().map(Vec::len),
                "target":live::trace::window(Some(target))}), || json!({
                    "receipt":state["上次操作回执"],"foreground":state["当前前台窗口"],"progress":progress}));
            (local_settings(&state), name_counts(&state))
        };
        errors.clear();
        send!(settings);
        send!(silence);
        send!(json!({"type":"input_image_buffer.append","image":image}));
        send!(json!({"type":"input_audio_buffer.commit"}));
        send!(json!({"type":"response.create"}));
        let sent = std::time::Instant::now();
        trace.event(
            "omni_frame_sent",
            json!({"index":frame_index,"target":live::trace::window(Some(target)),
                "dimensions":dimensions,"bytes":image.len(),"names":names,"capture_ms":capture_ms,
                "send_ms":sent.duration_since(capture).as_millis()-capture_ms}),
        );
        let mut read = if delegated.as_ref().is_none_or(|call| call.name == "click" && call.args["name"].is_string()) {
            Some(vision.prepare_click(app, frame, image))
        } else { None };
        let response = loop {
            let message = tokio::select! {
                _ = until_stopped(stop) => return Err("已停止".into()),
                value = socket.next() => value.ok_or("千问实时连接已结束")?.map_err(|e| e.to_string())?,
            };
            let Message::Text(raw) = message else { continue };
            let mut event: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            match event["type"].as_str() {
                Some("error") => return Err(format!("千问实时接口：{}", event["error"]["message"])),
                Some("response.done") => break event["response"].take(),
                _ => {}
            }
        };
        drop(socket);
        trace.record(
            "omni_frame_response",
            json!({"index":frame_index,"status":response["status"],"response":response["id"],
                "video_tokens":response["usage"]["input_tokens_details"]["video_tokens"],
                "response_ms":sent.elapsed().as_millis(),"duration_ms":start.elapsed().as_millis(),
                "usage":response["usage"]}),
            || json!({"output":response["output"]}),
        );
        if response["status"] != "completed" {
            return Err(format!("千问画面响应未完成：{}", response["status_details"]));
        }
        if delegated.is_some() && !condition_met(&response["output"])? {
            continue;
        }
        if let Some(mut call) = delegated {
            call.read = read;
            let (sent, result) = call.apply(app, key, stop, goal, desktop).await?;
            if !sent { return Err(result); }
            return Ok(Report { result, delegate: None });
        }
        if let Some(result) = final_message(&response["output"]) {
            review = Some((result, read.map(|r| r.jpeg)));
            continue;
        }
        for item in response["output"].as_array().into_iter().flatten() {
            if item["type"] != "function_call" {
                continue;
            }
            if item["name"] == "update_tasks" {
                let report = match serde_json::from_str::<Report>(item["arguments"].as_str().unwrap_or_default()) {
                    Ok(report) => report,
                    Err(e) => {
                        errors.push(json!({"tool":item["name"],"error":e.to_string()}));
                        continue;
                    }
                };
                if report.delegate.as_ref().is_some_and(|task| !task.trim().is_empty()) {
                    return Ok(report);
                }
                live::step(app, key, &report.result, None);
                live::step(app, key, &report.result, Some(true));
                progress = report.result;
                continue;
            }
            match direct_call(item) {
                Ok(Some(mut call)) => {
                    call.read = read.take();
                    let (sent, _) = call.apply(app, key, stop, goal, desktop).await?;
                    if !sent { break; }
                }
                Ok(None) => errors.push(json!({"tool":item["name"],"error":"未知工具"})),
                Err(error) => errors.push(json!({"tool":item["name"],"error":error})),
            }
        }
    }
}

impl DirectCall {
    fn new(name: &'static str, args: Value) -> Self {
        Self {
            name, args, executor_pixels: false, parallel: false, control: None, id: Value::Null, reply: None,
            #[cfg(any(windows, target_os = "macos"))]
            read: None,
        }
    }

    // The executor plans in screenshot pixels. Keep units with the recorded
    // arguments so equal numbers in different spaces are not the same action.
    pub(crate) fn recorded_args(&self) -> Value {
        let mut args = self.args.clone();
        if args["x"].is_number() || args["from_x"].is_number() {
            args["coordinate_space"] = json!(if self.executor_pixels { "截图像素" } else { "画面归一化 0..1000" });
        }
        args
    }

    // Keep listening to the microphone while the desktop writer is busy.
    pub(super) fn receipt(&mut self) -> impl Future<Output = Value> + use<> {
        let (tx, rx) = oneshot::channel();
        self.reply = Some(tx);
        let id = self.id.clone();
        async move {
            output(&id, rx.await.unwrap_or_else(|_| json!({"error":"操作已中断，没有执行回执"})))
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) async fn apply(
        mut self,
        app: &tauri::AppHandle,
        key: &str,
        stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        goal: &str,
        desktop: &mut OmniDesktop<'_>,
    ) -> Result<(bool, String), String> {
        use crate::live;
        let trace = live::Trace::run(Some(key));
        let started = std::time::Instant::now();
        live::step(app, key, self.name, None);
        trace.record("omni_action", json!({"tool":self.name,"parallel":self.parallel,"call_id":self.id,
            "target":live::trace::window(desktop.target)}), || json!({"args":self.args}));
        let result = if self.name == "switch_app" {
            desktop.switch_app(app, key, &self.args, stop).await.map(Some)
        } else if let Some(v) = live::vision(app) {
            v.input(app, key, stop, desktop, goal, &mut self).await
        } else {
            Err("当前 Live 会话已关闭".into())
        };
        let (ok, text) = self.input_result(result);
        if ok { desktop.follow_foreground(app, key); }
        let mut value = json!({"tool":self.name,"args":self.recorded_args(),"ok":ok,"result":text});
        if ok && self.name == "switch_app" && desktop.launch_submitted {
            value["launch_submitted"] = json!(true);
        }
        if let Some(control) = self.control { value["control"] = control; }
        *desktop.receipt.lock().unwrap() = value.clone();
        desktop.history.push(value.clone());
        trace.record(
            "omni_action_result",
            json!({"tool":self.name,"ok":ok,"call_id":self.id,"target":live::trace::window(desktop.target),
                "duration_ms":started.elapsed().as_millis()}),
            || value.clone(),
        );
        live::step(app, key, self.name, Some(ok));
        if let Some(reply) = self.reply {
            let _ = reply.send(value);
        }
        if stop.load(std::sync::atomic::Ordering::SeqCst) { return Err("已停止".into()); }
        Ok((ok, text))
    }

    fn input_result(&self, result: Result<Option<String>, String>) -> (bool, String) {
        match result {
            Ok(Some(text)) => (true, text),
            Ok(None) => (false, format!("没有匹配的点击目标「{}」，点击未发送", self.args["name"].as_str().unwrap_or_default())),
            Err(error) => (false, error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmatched_click_and_failed_tools_return_their_actual_receipts() {
        let click = DirectCall::new("click", json!({"name":"标题"}));
        let (sent, reason) = click.input_result(Ok(None));
        assert!(!sent);
        assert!(reason.contains("标题") && reason.contains("未发送"));
        assert_eq!(click.input_result(Ok(Some("已发送".into()))), (true, "已发送".into()));
        for (tool, error) in [("click", "前台窗口已切换，操作未发送"), ("switch_app", "找不到启动入口")] {
            let call = DirectCall::new(tool, json!({}));
            assert_eq!(call.input_result(Err(error.into())), (false, error.into()));
        }
        let failed = json!({"tool":"click","args":click.args,"ok":false,"result":"窗口切换，未发送","control":{"label":"标题"}});
        let state = visual_state("点击标题", std::slice::from_ref(&failed), &failed, "", &[]);
        assert_eq!(state["上次操作回执"], failed);
        let entry = &state["输入记录（时间正序）"][0];
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["匹配目标"], "标题");
        assert!(entry.get("实际目标").is_none());
    }

    #[test]
    fn visual_turns_keep_corrections_across_direct_calls_and_refresh_the_memo() {
        let service = crate::live::Service::default();
        let mut s = crate::live::Session::new(1, "编辑器".into());
        let output = json!([{"type":"function_call","name":"click","arguments":r#"{"name":"下一页","parallel":true}"#}]);
        let turns = ["逐页查看标记", "略过封面", "继续"];
        let mut previous = None;
        for text in turns {
            s.queue_turn("mic", text.into(), None, super::super::omni_output(&output).0);
            s.apply_ready();
            if let Some(run) = previous { s.finish(run, Err("已中断".into())); }
            previous = s.poll();
        }
        let run = previous.unwrap();
        assert_eq!(run.goal, "继续");
        s.finish_memo(Some(vec!["逐页查看标记".into()]));
        s.finish_memo(None);
        service.0.lock().unwrap().session = Some(s);
        let mut state = visual_state(&run.goal, &[], &Value::Null, "", &[]);
        add_user_context(&service, &run.key, &mut state);
        for (i, text) in turns.iter().enumerate() {
            assert_eq!(state["用户原话（时间正序）"][i]["text"], *text);
        }
        assert_eq!(state["会话备忘录"], json!([]));
        let memo = "逐页查看标记，略过封面";
        service.0.lock().unwrap().session.as_mut().unwrap().finish_memo(Some(vec![memo.into()]));
        add_user_context(&service, &run.key, &mut state);
        assert!(local_settings(&state)["session"]["instructions"].as_str().unwrap().contains(memo));
        let mut review = task_state(&run.goal, &[]);
        add_user_context(&service, &run.key, &mut review);
        let payload = completion_state(review, "已翻页", Ok("jpeg".into()));
        let review: Value = serde_json::from_str(payload[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(review["用户原话（时间正序）"], state["用户原话（时间正序）"]);
        assert_eq!(review["会话备忘录"], json!([memo]));
    }

    #[test]
    fn task_state_keeps_the_actual_sequence_and_requested_targets() {
        let click = json!({"tool":"click","args":{"name":"下一页"},"control":{"label":"1"},
            "result":"click 前台 已发送","ok":true});
        let receipts = [
            click.clone(), click,
            json!({"tool":"scroll","args":{"direction":"down"},"result":"已滚动"}),
            json!({"tool":"click","args":{"name":"返回"},"control":{"label":"返回"},"result":"已发送"}),
        ];
        let state = task_state("翻到第二页再返回", &receipts);
        let inputs = &state["输入记录（时间正序）"];
        assert_eq!(inputs.as_array().unwrap().len(), 4);
        assert_eq!(inputs[0]["args"]["name"], "下一页");
        assert_eq!(inputs[0]["实际目标"], "1");
        assert_eq!(inputs[0], inputs[1]);
        assert_eq!(inputs[2]["args"]["direction"], "down");
        assert_eq!(inputs[3]["实际目标"], "返回");
        assert!(local_settings(&state)["session"]["instructions"].as_str().unwrap().contains("翻到第二页再返回"));

        let payload = completion_state(state.clone(), "已返回", Ok("YWJj".into()));
        assert_eq!(payload[1], json!({"type":"image","image_url":"data:image/jpeg;base64,YWJj"}));
        let review: Value = serde_json::from_str(payload[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(review["执行报告"], "已返回");
        assert!(review.get("操作后的前台画面OCR").is_none());
        assert_eq!(review["输入记录（时间正序）"], *inputs);
    }

    #[test]
    fn independent_turns_include_the_latest_receipt_and_all_previous_actions() {
        let mut history = Vec::new();
        let goal = "依次记录每一步";
        for n in 1..=12 {
            let receipt = json!({"tool":"type_text","args":{"text":n.to_string()},"result":"已发送","ok":true,
                "control":{"label":"输入框","code":n}});
            history.push(receipt.clone());
            let state = visual_state(goal, &history, &receipt, "记录中", &[]);
            assert_eq!(state["本轮目标"], goal);
            assert_eq!(state["上次操作回执"], receipt);
            assert_eq!(state["上次进度报告"], "记录中");
            let steps = state["输入记录（时间正序）"].as_array().unwrap();
            assert_eq!(steps.len(), n);
            assert_eq!(steps[0]["args"]["text"], "1");
            assert_eq!(steps[n - 1]["args"], receipt["args"]);
            assert!(local_settings(&state)["session"]["instructions"].as_str().unwrap().contains(&state.to_string()));
        }
        let error = json!({"tool":"press_key","error":"缺少按键"});
        let state = visual_state(goal, &[], &history[0], "", &[error.clone()]);
        assert_eq!(state["上次操作回执"], history[0]);
        assert_eq!(state["上轮工具错误"][0], error);
        assert!(state.get("上次进度报告").is_none());
    }

    #[test]
    fn visual_turn_carries_a_submitted_launch_and_reports_missing_name_lists() {
        let receipt = json!({"tool":"switch_app","args":{"app_name":"编辑器"},"ok":true,
            "result":"已向系统提交「编辑器」启动请求。","launch_submitted":true});
        let mut state = visual_state("打开编辑器", std::slice::from_ref(&receipt), &receipt, "", &[]);
        assert_eq!(state["上次操作回执"], receipt);
        assert_eq!(name_counts(&state), json!({"desktop":null,"taskbar":null}));
        state["桌面项目"] = json!([]);
        state["任务栏应用按钮"] = json!(["编辑器"]);
        assert_eq!(name_counts(&state), json!({"desktop":0,"taskbar":1}));
        assert!(local_settings(&state)["session"]["instructions"].as_str().unwrap().contains(&state.to_string()));
    }

    #[test]
    fn single_input_review_keeps_the_goal_and_progress_when_capture_fails() {
        let click = json!({"tool":"click","args":{"name":"画笔工具"},"control":{"label":"画笔"},"result":"已发送"});
        let report = "已选中画笔，画布仍为空白";
        let payload = completion_state(task_state("画一个手柄", &[click]), report, Err("窗口已变化".into()));
        let state: Value = serde_json::from_str(payload.as_str().unwrap()).unwrap();
        assert_eq!(state["本轮目标"], "画一个手柄");
        assert_eq!(state["输入记录（时间正序）"][0]["实际目标"], "画笔");
        assert_eq!(state["执行报告"], report);
        assert_eq!(state["画面读取失败"], "窗口已变化");
        let feedback = review_feedback(report, Some(&json!("未完成"))).unwrap();
        let state = visual_state("画一个手柄", &[], &Value::Null, &feedback, &[]);
        let progress = state["上次进度报告"].as_str().unwrap();
        assert!(progress.contains(report) && progress.contains("SystemOne") && progress.contains("未完成"));
    }

    #[test]
    fn only_explicit_incompletion_overrides_a_final_message() {
        for choice in [None, Some(json!("不确定")), Some(json!("已完成")), Some(Value::Null)] {
            assert!(review_feedback("已完成", choice.as_ref()).is_none());
        }
    }

    #[test]
    fn progress_is_distinct_from_a_specific_delegation() {
        let settings = local_settings(&json!({}));
        let update = settings["session"]["tools"].as_array().unwrap().iter()
            .find(|t| t["function"]["name"] == "update_tasks").unwrap();
        let params = &update["function"]["parameters"];
        assert_eq!(params["required"], json!(["result"]));
        assert_eq!(params["properties"]["delegate"]["type"], "string");
        assert!(params["properties"].get("handoff").is_none());
        let progress: Report = serde_json::from_value(json!({"result":"等画面更新"})).unwrap();
        assert!(progress.delegate.is_none());
        let request: Report = serde_json::from_value(json!({"result":"已打开","delegate":"整理文档"})).unwrap();
        assert_eq!(request.delegate.as_deref(), Some("整理文档"));
    }

    #[test]
    fn delegated_action_is_bound_before_watching_and_uses_the_same_parameters() {
        let schema = delegate_tool();
        let parameters = &schema["function"]["parameters"];
        assert_eq!(parameters["required"], json!(["condition", "action"]));
        for (tool, params) in [
            (click(), json!({"name":"继续"})),
            (scroll(), json!({"direction":"down","amount":2})),
            (switch_app(), json!({"app_name":"记事本"})),
        ] {
            let name = tool["function"]["name"].as_str().unwrap();
            assert!(parameters["properties"]["action"]["properties"][name].is_object());
            let args = json!({"condition":"进度条消失","action":{(name):params}});
            let (condition, call) = delegation(&args).unwrap();
            assert_eq!(call.name, name);
            assert_eq!(call.args, params);
            let session = &watch_settings(condition)["session"];
            assert!(session["instructions"].as_str().unwrap().contains("进度条消失"));
            assert_eq!(session["tools"], json!([]));
        }
    }

    #[test]
    fn watcher_returns_one_bit_and_cannot_replace_the_action() {
        let answer = |s: &str| json!([{"type":"message","content":[{"text":s}]}]);
        assert!(!condition_met(&answer("0")).unwrap());
        assert!(condition_met(&answer("1")).unwrap());
        assert!(condition_met(&answer("已完成")).is_err());
        assert!(condition_met(&json!([{"type":"function_call","name":"click"}])).is_err());
    }

    #[test]
    fn delegation_needs_a_condition_and_one_complete_desktop_action() {
        for args in [
            json!({"goal":"做完全部任务"}),
            json!({"condition":" ","action":{"click":{"name":"继续"}}}),
            json!({"condition":"加载完成","action":{"click":{"x":1}}}),
            json!({"condition":"加载完成","action":{"click":{"name":"继续"},"scroll":{"direction":"up"}}}),
            json!({"condition":"加载完成","action":{"update_tasks":{}}}),
        ] {
            assert!(delegation(&args).is_err());
        }
    }

    #[test]
    fn direct_points_are_normalized_and_only_executor_points_are_pixels() {
        let mut point = json!({"x":320,"y":120});
        if cfg!(windows) { point["hold_ms"] = json!(525); }
        let args = json!({"condition":"预览可见","action":{"click":point}});
        let delegated = delegation(&args).unwrap().1;
        assert!(delegated.executor_pixels);
        assert_eq!(delegated.args, point);
        let named = json!({"condition":"预览可见","action":{"click":{"name":"下载","x":320,"y":120,"hold_ms":525}}});
        assert_eq!(delegation(&named).unwrap().1.args, point);
        let direct = direct_call(&json!({"name":"click","arguments":point.to_string()})).unwrap().unwrap();
        assert!(!direct.executor_pixels);
        assert_eq!(direct.args, point);
        assert_ne!(direct.recorded_args(), delegated.recorded_args());
        assert_eq!(direct.recorded_args()["coordinate_space"], "画面归一化 0..1000");
    }

    #[test]
    fn keyboard_arguments_keep_the_input_and_exclude_routing_fields() {
        let call = |name: &str, args: Value| direct_call(&json!({"name":name,"arguments":args.to_string()}));
        let text = call("type_text", json!({"text":" 甲\n乙 ","press_enter":true,"x":4})).unwrap().unwrap();
        assert_eq!(text.args, json!({"text":" 甲\n乙 ","press_enter":true}));
        let key = call("press_key", json!({"key":"Escape","hold_ms":-1,"parallel":true})).unwrap().unwrap();
        assert!(key.parallel);
        assert_eq!(key.args["key"], "Escape");
        assert_eq!(key.args.get("hold_ms"), cfg!(windows).then_some(&json!(-1)));
        let plain = call("press_key", json!({"key":"Return","modifiers":[]})).unwrap().unwrap();
        assert_eq!(plain.args, json!({"key":"Return"}));
        let chord = call("press_key", json!({"key":"Ctrl + Shift + A"})).unwrap().unwrap();
        assert_eq!(chord.args, json!({"key":"A","modifiers":["Ctrl","Shift"]}));
        assert!(call("type_text", json!({"text":12})).is_err());
        assert!(call("press_key", json!({"key":"a","modifiers":"Ctrl"})).is_err());
        assert!(call("press_key", json!({"modifiers":["Ctrl"]})).is_err());
    }

    #[test]
    fn text_finishes_a_local_turn_unless_the_model_is_calling_a_tool() {
        let message = json!({"type":"message","content":[{"text":"已进入"},{"text":"入门页"}]});
        let report = final_message(&json!([message])).unwrap();
        assert_eq!(report, "已进入入门页");
        assert!(final_message(&json!([message, {"type":"function_call","name":"update_tasks"}])).is_none());
    }

    #[test]
    fn complete_coordinates_bypass_name_matching() {
        let call = |name: &str, args: Value| {
            direct_call(&json!({"name":name,"arguments":args.to_string()})).unwrap().unwrap()
        };
        let click = call("click", json!({"name":"右侧的预览","x":300,"y":720,"count":2}));
        assert_eq!(click.args, json!({"x":300,"y":720}));
        assert_eq!(click.recorded_args()["coordinate_space"], "画面归一化 0..1000");
        assert_eq!(call("click", json!({"name":"返回","x":0,"y":0})).args, json!({"x":0,"y":0}));
        assert_eq!(call("click", json!({"name":"返回","x":300})).args, json!({"name":"返回"}));
        let scroll = call("scroll", json!({"direction":"down","x":2,"y":3}));
        assert_eq!(scroll.args, json!({"direction":"down"}));
        let switch = call("switch_app", json!({"app_name":" Chrome ","window_id":3,"maximize":true}));
        assert_eq!(switch.args, json!({"app_name":"Chrome"}));
        let params = &super::click()["function"]["parameters"];
        assert!(!params["required"].as_array().is_some_and(|a| a.contains(&json!("name"))));
        for field in ["name","x","y"] { assert!(params["properties"][field].is_object()); }
        for schema in [super::scroll(), super::switch_app()] {
            let properties = &schema["function"]["parameters"]["properties"];
            assert!(properties.get("x").is_none() && properties.get("y").is_none());
        }
    }

    #[tokio::test]
    async fn tool_outputs_carry_real_receipts_and_report_dropped_work() {
        let mut click = direct_call(&json!({"name":"click","call_id":"p","arguments":r#"{"name":"确定"}"#}))
            .unwrap()
            .unwrap();
        let first = click.receipt();
        let second = click.receipt();
        click.reply.take().unwrap().send(json!({"ok":false,"result":"窗口已切换"})).unwrap();
        assert!(first.await["item"]["output"].as_str().unwrap().contains("中断"));
        let value = second.await;
        assert_eq!(value["item"]["call_id"], "p");
        assert!(value["item"]["output"].as_str().unwrap().contains("窗口已切换"));
    }
}
