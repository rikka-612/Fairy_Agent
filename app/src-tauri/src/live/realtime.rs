//! The voice connection and a short, task-scoped visual turn share desktop tools.
#[cfg(any(windows, target_os = "macos"))]
use crate::computer::OmniDesktop;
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

pub(super) fn click() -> Value {
    json!({"type":"function","function":{
        "name":"click","description":"按名称或简短描述点击控件，返回操作回执。",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"要操作的控件名称或描述"}
        },"required":["name"]}
    }})
}

pub(super) fn scroll() -> Value {
    json!({"type":"function","function":{
        "name":"scroll","description":"滚动当前窗口。",
        "parameters":{"type":"object","properties":{
            "direction":{"type":"string","description":"滚动方向 up、down、left 或 right"},
            "amount":{"type":"integer","description":"滚动格数，可省略"}
        },"required":["direction"]}
    }})
}

pub(super) fn switch_app() -> Value {
    json!({"type":"function","function":{
        "name":"switch_app","description":"按名称打开应用或切换到已有窗口。",
        "parameters":{"type":"object","properties":{
            "app_name":{"type":"string","description":"应用名称"}
        },"required":["app_name"]}
    }})
}

#[derive(Default)]
pub(crate) struct Direct {
    pub calls: Vec<DirectCall>,
    pub standalone: bool,
}

pub(crate) struct DirectCall {
    pub name: &'static str,
    pub args: Value,
    #[cfg(any(windows, target_os = "macos"))]
    pub controls: Option<crate::computer::live_vision::ClickRead>,
    id: Value,
    reply: Option<oneshot::Sender<Value>>,
}

pub(super) fn direct_call(item: &Value) -> Result<Option<DirectCall>, String> {
    let name = match item["name"].as_str() {
        Some("click") => "click",
        Some("scroll") => "scroll",
        Some("switch_app") => "switch_app",
        _ => return Ok(None),
    };
    let args: Value =
        serde_json::from_str(item["arguments"].as_str().ok_or("缺少参数")?).map_err(|e| e.to_string())?;
    let params = if name == "click" {
        let label = args["name"].as_str().filter(|s| !s.trim().is_empty()).ok_or("点击缺少控件名称")?;
        json!({"name":label})
    } else if name == "switch_app" {
        let app = args["app_name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("缺少应用名称")?;
        json!({"app_name":app})
    } else {
        let direction = args["direction"].as_str().ok_or("缺少滚动方向")?;
        let mut params = json!({"direction":direction});
        if let Some(amount) = args.get("amount") {
            params["amount"] = amount.clone();
        }
        params
    };
    Ok(Some(DirectCall {
        name,
        args: params,
        id: item["call_id"].clone(),
        reply: None,
        #[cfg(any(windows, target_os = "macos"))]
        controls: None,
    }))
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
    #[serde(default)]
    pub handoff: bool,
    #[serde(skip)]
    action: Option<Value>,
}

impl Report {
    pub(crate) fn for_agent(self) -> String {
        match self.action {
            Some(action) => format!("{}\n最近操作回执：{action}", self.result),
            None => self.result,
        }
    }
}

fn final_message(output: &Value) -> Option<Report> {
    if output.as_array()?.iter().any(|item| item["type"] == "function_call") {
        return None;
    }
    let result = message_text(output);
    (!result.trim().is_empty()).then_some(Report { result, handoff: false, action: None })
}

pub(super) fn local_settings(goal: &str) -> Value {
    json!({"type":"session.update","session":{
        "modalities":["text"],"turn_detection":null,"input_audio_transcription":null,
        "video":{"input":{"representation_compact":"normal"}},
        "instructions":format!("你是 Fairy，正在处理局部目标。每轮是当前画面。可按名称点击控件、按方向滚动或按名称打开和切换应用，收到回执和新画面。纯文字是本段的内部结果，结束操作。update_tasks 可以更新进度继续看画面，或交给执行 Agent。目标：{goal}"),
        "tools":[click(),scroll(),switch_app(),{"type":"function","function":{
            "name":"update_tasks","description":"更新本段进度，继续接收新画面或交给执行 Agent。",
            "parameters":{"type":"object","properties":{
                "result":{"type":"string","description":"当前进度、已执行的操作或遇到的问题"},
                "handoff":{"type":"boolean","description":"交给执行 Agent 继续处理"}
            },"required":["result"]}
        }}]
    }})
}

// This connection has no microphone or conversation history. Manual turns let
// the voice connection keep handling corrections while the window changes.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn local(
    app: &tauri::AppHandle,
    key: &str,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    goal: &str,
    desktop: &mut OmniDesktop<'_>,
) -> Result<Report, String> {
    use crate::{computer::until_stopped, live};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let vision = live::vision(app).ok_or("当前 Live 会话已关闭")?;
    let token = api_key().ok_or("未配置千问实时模型")?;
    let start = std::time::Instant::now();
    vision.pulse(false);
    let mut socket = tokio::select! {
        _ = until_stopped(stop) => return Err("已停止".into()),
        value = connect(&token) => value?,
    };
    let mut history = super::OmniHistory::default();
    let trace = live::Trace::run(Some(key));
    trace.event("omni_connected", json!({"duration_ms":start.elapsed().as_millis()}));
    let mut last_action = None;
    macro_rules! send {
        ($event:expr) => {
            socket.send(Message::Text($event.to_string())).await.map_err(|e| e.to_string())?
        };
    }
    let settings = {
        let previous = desktop.receipt.lock().unwrap();
        if previous.is_null() {
            local_settings(goal)
        } else {
            local_settings(&format!("{goal}\n上次操作回执：{previous}"))
        }
    };
    send!(settings);
    // The realtime transport commits a JPEG together with an audio buffer.
    let silence = json!({"type":"input_audio_buffer.append","audio":STANDARD.encode([0u8;3200])});
    // WebSocket delivery is ordered. Send the first frame immediately after
    // session.update without an extra round trip for its acknowledgement.
    let mut after = start;
    loop {
        live::wait_dispatch(app, key).await?;
        let target = desktop.target.ok_or("没有千问任务对应的窗口")?;
        let capture = std::time::Instant::now();
        let image = vision.next_frame(target, after).await?;
        after = std::time::Instant::now();
        let capture_ms = capture.elapsed().as_millis();
        send!(silence);
        send!(json!({"type":"input_image_buffer.append","image":image}));
        send!(json!({"type":"input_audio_buffer.commit"}));
        send!(json!({"type":"response.create"}));
        let mut controls = vision.prepare_click(app, target);
        trace.event(
            "omni_frame_sent",
            json!({"capture_ms":capture_ms,"send_ms":capture.elapsed().as_millis()-capture_ms}),
        );
        let response = loop {
            let message = tokio::select! {
                _ = until_stopped(stop) => return Err("已停止".into()),
                value = socket.next() => value.ok_or("千问实时连接已结束")?.map_err(|e| e.to_string())?,
            };
            let Message::Text(raw) = message else { continue };
            let mut event: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            match event["type"].as_str() {
                Some("error") => return Err(format!("千问实时接口：{}", event["error"]["message"])),
                Some("conversation.item.created") => history.created(&event["item"]),
                Some("response.done") => break event["response"].take(),
                _ => {}
            }
        };
        trace.record(
            "omni_frame_response",
            json!({"status":response["status"],"usage":response["usage"]}),
            || json!({"output":response["output"]}),
        );
        if response["status"] != "completed" {
            return Err(format!("千问画面响应未完成：{}", response["status_details"]));
        }
        if let Some(mut report) = final_message(&response["output"]) {
            report.action = last_action;
            return Ok(report);
        }
        for item in response["output"].as_array().into_iter().flatten() {
            if item["type"] != "function_call" {
                continue;
            }
            if item["name"] == "update_tasks" {
                let mut report: Report = serde_json::from_str(item["arguments"].as_str().unwrap_or_default())
                    .map_err(|e| format!("千问交接参数无效：{e}"))?;
                if report.handoff {
                    report.action = last_action;
                    return Ok(report);
                }
                live::step(app, key, &report.result, None);
                live::step(app, key, &report.result, Some(true));
                send!(output(&item["call_id"], json!({"progress":report.result})));
                continue;
            }
            let result = match direct_call(item) {
                Ok(Some(mut call)) => {
                    call.controls = controls.take();
                    let result = call.apply(app, key, stop, goal, desktop).await;
                    after = std::time::Instant::now();
                    let value = desktop.receipt.lock().unwrap().clone();
                    if result.is_err() && stop.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err("已停止".into());
                    }
                    last_action = Some(value.clone());
                    value
                }
                Ok(None) => json!({"error":"未知工具"}),
                Err(error) => json!({"error":error}),
            };
            send!(output(&item["call_id"], result));
        }
        for id in history.finish("", "") {
            send!(json!({"type":"conversation.item.delete","item_id":id}));
        }
    }
}

impl DirectCall {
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
    ) -> Result<String, String> {
        use crate::live;
        let trace = live::Trace::run(Some(key));
        let started = std::time::Instant::now();
        live::step(app, key, self.name, None);
        trace.record("omni_action", json!({"tool":self.name}), || json!({"args":self.args}));
        let result = if self.name == "switch_app" {
            desktop.switch_app(app, key, &self.args, stop).await
        } else if let (Some(v), Some(target)) = (live::vision(app), desktop.target) {
            v.pointer(app, key, stop, target, goal, &mut self).await
        } else {
            Err("本轮没有绑定前台窗口，操作未发送".into())
        };
        let ok = result.is_ok();
        let text = match &result {
            Ok(t) | Err(t) => t,
        };
        let value = json!({"tool":self.name,"args":self.args,"ok":ok,"result":text});
        *desktop.receipt.lock().unwrap() = value.clone();
        trace.record(
            "omni_action_result",
            json!({"tool":self.name,"ok":ok,"duration_ms":started.elapsed().as_millis()}),
            || value.clone(),
        );
        live::step(app, key, self.name, Some(ok));
        if let Some(reply) = self.reply {
            let _ = reply.send(value);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_finishes_a_local_turn_unless_the_model_is_calling_a_tool() {
        let message = json!({"type":"message","content":[{"text":"已进入"},{"text":"入门页"}]});
        let report = final_message(&json!([message])).unwrap();
        assert_eq!(report.result, "已进入入门页");
        assert!(!report.handoff);
        assert!(final_message(&json!([message, {"type":"function_call","name":"update_tasks"}])).is_none());
    }

    #[test]
    fn targets_are_semantic_even_if_extra_coordinates_are_present() {
        let call = |name: &str, args: Value| {
            direct_call(&json!({"name":name,"arguments":args.to_string()})).unwrap().unwrap()
        };
        let click = call("click", json!({"name":"右侧的预览","x":300,"y":720,"count":2}));
        assert_eq!(click.args, json!({"name":"右侧的预览"}));
        let scroll = call("scroll", json!({"direction":"down","x":2,"y":3}));
        assert_eq!(scroll.args, json!({"direction":"down"}));
        let switch = call("switch_app", json!({"app_name":" Chrome ","window_id":3,"maximize":true}));
        assert_eq!(switch.args, json!({"app_name":"Chrome"}));
        for schema in [super::click(), super::scroll(), super::switch_app()] {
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
