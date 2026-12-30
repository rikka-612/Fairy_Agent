//! Voice and visual sessions share desktop tools.
#[cfg(any(windows, target_os = "macos"))]
use crate::computer::OmniDesktop;
#[cfg(any(windows, target_os = "macos"))]
use tauri::Manager;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use super::duo::{Command, Lines, MAX_ACTIONS, NOTEBOOK};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

use crate::live::settings::{Video, VideoKey, GEMINI, QWEN};

pub(crate) struct Socket {
    isolated: bool,
    items: Vec<String>,
    ws: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    gemini: Option<Gemini>,
    visual_context: Option<(String, Value)>,
    frame_id: Option<String>,
    frame_notices: String,
}

fn handshake(credential: &VideoKey) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    let google = credential.model == Video::Gemini;
    let key = &credential.secret;
    let (url, header, value) = if google {
        ("wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
            "x-goog-api-key", key.trim().to_owned())
    } else {
        ("wss://cn-beijing.maas.qianwenaiapi.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime",
            "Authorization", format!("Bearer {}", key.trim()))
    };
    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    let mut auth = HeaderValue::from_str(&value).map_err(|_| "实时模型密钥格式无效")?;
    auth.set_sensitive(true);
    request.headers_mut().insert(header, auth);
    Ok(request)
}

pub(super) async fn connect(credential: &VideoKey) -> Result<Socket, String> {
    let request = handshake(credential)?;
    let (ws, _) = connect_async_with_config(request, None, true).await.map_err(|e| e.to_string())?;
    Ok(Socket { ws, isolated: false, items: Vec::new(), gemini: (credential.model == Video::Gemini).then(Gemini::default), visual_context: None, frame_id: None, frame_notices: String::new() })
}

// A connection being opened or draining a previous response. Dropping the
// Live task also stops the handshake or reader.
pub(crate) struct VisualConnection<'a> {
    token: &'a VideoKey,
    task: tokio::task::JoinHandle<Result<Socket, String>>,
}

pub(crate) fn preconnect(token: &VideoKey) -> VisualConnection<'_> {
    let key = token.clone();
    VisualConnection { token, task: tokio::spawn(async move { connect(&key).await }) }
}

pub(crate) fn continuing(token: &VideoKey, mut socket: Socket) -> VisualConnection<'_> {
    // The first keyboard turn cached the idle tools. Send the working tools
    // with the first frame. A plan interruption can change them again.
    socket.visual_context = None;
    VisualConnection { token, task: tokio::spawn(async move { Ok(socket) }) }
}

impl VisualConnection<'_> {
    async fn ready(&mut self) -> Result<Socket, String> {
        (&mut self.task).await.map_err(|e| e.to_string())?
    }

    fn try_ready(&mut self) -> Option<Result<Socket, String>> {
        use futures_util::FutureExt;
        self.ready().now_or_never()
    }
}

impl Drop for VisualConnection<'_> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// Adapt the Live wire format at the socket boundary. Execution, receipts and
// completion review consume the same events and tool arguments for both models.
#[derive(Default)]
struct Gemini {
    turn: u64,
    transcript: String,
    reply: String,
    usage: Value,
    calls: Vec<Value>,
    names: std::collections::HashMap<String, String>,
    events: std::collections::VecDeque<Value>,
}

impl Gemini {
    fn setup(session: &Value, voice: bool) -> Value {
        let mut setup = json!({
            "model":format!("models/{GEMINI}"), "generationConfig":{"responseModalities":["AUDIO"]},
            "outputAudioTranscription":{}, "systemInstruction":{"parts":[{"text":session["instructions"]}]}
        });
        if voice { setup["inputAudioTranscription"] = json!({}); }
        let mut tools = Vec::new();
        for tool in session["tools"].as_array().into_iter().flatten() {
            let mut declaration = tool["function"].clone();
            // A microphone receipt updates context. The visual loop owns further actions.
            if voice { declaration["behavior"] = json!("NON_BLOCKING"); }
            tools.push(declaration);
        }
        if !tools.is_empty() { setup["tools"] = json!([{"functionDeclarations":tools}]); }
        json!({"setup":setup})
    }

    fn input(&mut self, event: &Value) -> Result<Value, String> {
        let session = &event["session"];
        Ok(match event["type"].as_str() {
            Some("session.update") if session["tools"].is_array() => Self::setup(session, true),
            Some("session.update") => Self::context_update(&session["instructions"]),
            Some("input_audio_buffer.append") => json!({"realtimeInput":{"audio":{
                "mimeType":"audio/pcm;rate=16000","data":event["audio"]
            }}}),
            Some("input_image_buffer.append") => json!({"realtimeInput":{"video":{
                "mimeType":"image/jpeg","data":event["image"]
            }}}),
            Some("conversation.item.create") => {
                let item = &event["item"];
                let id = item["call_id"].as_str().ok_or("Gemini 回执缺少调用 ID")?;
                let name = self.names.remove(id).ok_or("Gemini 回执找不到对应调用")?;
                let result: Value = serde_json::from_str(item["output"].as_str().unwrap_or_default()).map_err(|e| e.to_string())?;
                Self::receipt(&item["call_id"], &json!(name), &result)
            }
            _ => return Err(format!("不支持的 Gemini 输入事件 {}", event["type"])),
        })
    }

    fn context_update(instructions: &Value) -> Value {
        json!({"contextUpdate":{"systemInstruction":{"parts":[{"text":instructions}]}}})
    }

    fn receipt(id: &Value, name: &Value, result: &Value) -> Value {
        json!({"toolResponse":{"functionResponses":[{
            "id":id,"name":name,"response":result,"scheduling":"SILENT"
        }]}})
    }

    fn receive(&mut self, mut event: Value) {
        if event.get("setupComplete").is_some() {
            self.events.push_back(json!({"type":"session.updated"}));
        }
        match event["voiceActivity"]["type"].as_str() {
            Some("ACTIVITY_START") => {
                self.turn += 1;
                self.transcript.clear();
                self.reply.clear();
                self.calls.clear();
                self.events.push_back(json!({"type":"input_audio_buffer.speech_started","item_id":self.turn.to_string()}));
            }
            Some("ACTIVITY_END") => {
                let id = self.turn.to_string();
                self.events.push_back(json!({"type":"input_audio_buffer.speech_stopped","item_id":id}));
                self.events.push_back(json!({"type":"response.created","response":{"id":id}}));
            }
            _ => {}
        }
        if let Some(usage) = event.get_mut("usageMetadata") { self.usage = usage.take(); }
        let content = &event["serverContent"];
        if let Some(t) = content["inputTranscription"]["text"].as_str() {
            self.transcript.push_str(t);
            self.events.push_back(json!({"type":"conversation.item.input_audio_transcription.delta",
                "item_id":self.turn.to_string(),"text":self.transcript}));
        }
        if let Some(t) = content["outputTranscription"]["text"].as_str() { self.reply.push_str(t); }
        for call in event["toolCall"]["functionCalls"].as_array().into_iter().flatten() {
            let id = &call["id"];
            let name = &call["name"];
            self.calls.push(json!({"type":"function_call","call_id":id,"name":name,"arguments":call["args"].to_string()}));
        }
        if content["interrupted"] == true {
            self.reply.clear();
            self.calls.clear();
            self.usage = Value::Null;
            self.events.push_back(json!({"type":"response.done","response":{
                "id":self.turn.to_string(),"status":"cancelled"
            }}));
            return;
        }
        if content["turnComplete"] != true { return; }
        let id = self.turn.to_string();
        if self.turn != 0 {
            self.events.push_back(json!({"type":"conversation.item.input_audio_transcription.completed",
                "item_id":id,"transcript":self.transcript}));
            for call in &self.calls {
                if let (Some(id), Some(name)) = (call["call_id"].as_str(), call["name"].as_str()) {
                    self.names.insert(id.to_owned(), name.to_owned());
                }
            }
        }
        let mut output = std::mem::take(&mut self.calls);
        if !self.reply.is_empty() {
            output.push(json!({"type":"message","content":[{"text":std::mem::take(&mut self.reply)}]}));
        }
        let mut usage = self.usage.take();
        if let Some(details) = usage["promptTokensDetails"].as_array() {
            let video: u64 = details.iter().filter(|d| d["modality"] == "IMAGE" || d["modality"] == "VIDEO")
                .filter_map(|d| d["tokenCount"].as_u64()).sum();
            usage["input_tokens_details"]["video_tokens"] = json!(video);
        }
        self.events.push_back(json!({"type":"response.done","response":{
            "id":id,"status":"completed","output":output,"usage":usage
        }}));
    }
}

impl Socket {
    pub(super) fn isolate(&mut self) {
        self.isolated = true;
    }

    // Each frame carries its own context.
    // Remove the native audio, pictures, assistant text and proposed calls together.
    async fn clear_items(&mut self) -> Result<(), String> {
        for id in std::mem::take(&mut self.items) {
            self.write(&json!({"type":"conversation.item.delete","item_id":id})).await?;
        }
        Ok(())
    }

    async fn write(&mut self, value: &Value) -> Result<(), String> {
        use futures_util::SinkExt;
        self.ws.send(Message::Text(value.to_string())).await.map_err(|e| e.to_string())
    }

    pub(super) async fn send_event(&mut self, event: &Value) -> Result<(), String> {
        if let Some(gemini) = &mut self.gemini {
            let input = gemini.input(event)?;
            self.write(&input).await
        } else {
            self.write(event).await
        }
    }

    pub(super) async fn send_audio_frame(&mut self, audio: &Value, frame: &str) -> Result<(), String> {
        use futures_util::SinkExt;
        let image = json!({"type":"input_image_buffer.append","image":frame});
        if self.gemini.is_some() {
            self.send_event(audio).await?;
            return self.send_event(&image).await;
        }
        // Flush the two Qwen messages together so capture and encoding cannot
        // straddle a server-side audio commit.
        let image = Message::Text(image.to_string());
        self.ws.feed(Message::Text(audio.to_string())).await.map_err(|e| e.to_string())?;
        self.ws.send(image).await.map_err(|e| e.to_string())
    }

    pub(super) async fn microphone_event(&mut self, log: crate::live::Trace<'_>, recording: &str) -> Result<Value, String> {
        loop {
            let event = self.next().await?;
            // A frame already in flight can still cross a VAD commit. Qwen
            // rejects just that frame and continues the same audio stream.
            if self.gemini.is_none() && event["type"] == "error"
                && event["error"]["message"] == "Error append image before append audio."
            {
                log.event("omni_frame_rejected", json!({"recording":recording,"error":event["error"]}));
                continue;
            }
            return Ok(event);
        }
    }

    async fn update_visual(&mut self, settings: &Value) -> Result<bool, String> {
        let mut instructions = settings["session"]["instructions"].as_str().unwrap().to_owned();
        instructions.push_str(&self.frame_notices);
        let tools = &settings["session"]["tools"];
        if let Some((prior, previous_tools)) = &self.visual_context && previous_tools == tools {
            if *prior == instructions { return Ok(false); }
            // Both protocols accept an instruction update without starting a turn.
            self.send_event(&json!({"type":"session.update","session":{"instructions":instructions}})).await?;
        } else if self.gemini.is_some() {
            self.write(&Gemini::setup(&settings["session"], false)).await?;
            if self.next().await?["type"] != "session.updated" {
                return Err("Gemini Live 初始化未完成".into());
            }
        } else {
            let mut update = settings.clone();
            update["session"]["instructions"] = json!(instructions);
            self.write(&update).await?;
        }
        self.visual_context = Some((instructions, tools.clone()));
        Ok(true)
    }

    async fn visual(&mut self, settings: &Value, image: &str) -> Result<(), String> {
        self.manual_turn(settings, Some(image), None).await
    }

    pub(super) async fn manual_turn(&mut self, settings: &Value, image: Option<&str>, text: Option<&str>) -> Result<(), String> {
        self.clear_items().await?;
        // Qwen counts prior images as input again. The current context travels in the instructions.
        if let Some(id) = self.frame_id.take() {
            self.write(&json!({"type":"conversation.item.delete","item_id":id})).await?;
        }
        self.update_visual(settings).await?;
        if self.gemini.is_some() {
            let mut parts = Vec::new();
            if let Some(image) = image { parts.push(json!({"inlineData":{"mimeType":"image/jpeg","data":image}})); }
            if let Some(text) = text { parts.push(json!({"text":text})); }
            return self.write(&json!({"clientContent":{"turns":[{"role":"user","parts":parts}],"turnComplete":true}})).await;
        }
        use base64::{Engine, engine::general_purpose::STANDARD};
        use futures_util::SinkExt;
        static SILENCE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            json!({"type":"input_audio_buffer.append","audio":STANDARD.encode([0u8;3200])}).to_string()
        });
        // Keep separate WebSocket messages in order. response.create flushes the batch.
        if let Some(image) = image {
            for event in [
                SILENCE.clone(),
                json!({"type":"input_image_buffer.append","image":image}).to_string(),
                json!({"type":"input_audio_buffer.commit"}).to_string(),
            ] {
                self.ws.feed(Message::Text(event)).await.map_err(|e| e.to_string())?;
            }
        }
        // Qwen consumes the frame through its media buffer and text as a user item.
        if let Some(text) = text {
            self.write(&json!({"type":"conversation.item.create","item":{
                "type":"message","role":"user","content":[{"type":"input_text","text":text}]
            }})).await?;
        }
        self.write(&json!({"type":"response.create"})).await
    }

    async fn visual_event(&mut self) -> Result<Value, String> {
        loop {
            let event = self.next().await?;
            match event["type"].as_str() {
                Some("conversation.item.created") if self.isolated => {
                    if let Some(id) = event["item"]["id"].as_str() { self.items.push(id.to_owned()); }
                }
                Some("conversation.item.created") if event["item"]["role"] == "user" => {
                    self.frame_id = event["item"]["id"].as_str().map(str::to_owned);
                }
                Some("error") => return Err(format!("千问实时接口：{}", event["error"]["message"])),
                Some("response.done" | "response.text.delta" | "response.text.done") => return Ok(event),
                _ => {}
            }
        }
    }

    pub(super) async fn visual_response(&mut self) -> Result<Value, String> {
        loop {
            let mut event = self.visual_event().await?;
            if event["type"] == "response.done" {
                self.frame_notices.clear();
                return Ok(event["response"].take());
            }
        }
    }

    // Keep reading while the desktop executes the streamed actions.
    pub(super) fn actions(mut self, end: &'static str, record: impl FnOnce(&Value) + Send + 'static) -> ActionStream {
        let (tx, rx) = mpsc::unbounded_channel();
        let (updates, mut settings) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut lines = Lines::default();
            loop {
                let event = tokio::select! {
                    event = self.visual_event() => event?,
                    Some(update) = settings.recv() => {
                        self.update_visual(&update).await?;
                        continue;
                    }
                };
                let done = event["type"] == "response.done";
                if done && event["response"]["status"] != "completed" {
                    record(&event["response"]);
                    return Err(format!("操作模型响应失败：{}", event["response"]["status"]));
                }
                let steps = match lines.feed(&event, end) {
                    Ok(steps) => steps,
                    Err(error) => {
                        record(&json!({"status":"parse_error","output":[event]}));
                        // Only an active task has a next frame for the error receipt.
                        if end == "ignore" { return Err(error); }
                        if !done { self.visual_response().await?; }
                        self.frame_notices = format!("\n上轮指令解析错误　{error}");
                        return Ok(self);
                    }
                };
                let next = matches!(steps.last(), Some(Command::Next));
                for step in steps { let _ = tx.send(step); }
                if done {
                    record(&event["response"]);
                    self.frame_notices.clear();
                    return Ok(self);
                }
                if next || lines.full() {
                    self.write(&json!({"type":"response.cancel"})).await?;
                    let status = if next { "next_turn" } else { "action_limit" };
                    record(&json!({"status":status,"output":[{"type":"message","content":[{"text":lines.text()}]}]}));
                    // Discard late text through response.done, keeping the item IDs
                    // so manual_turn can clear this turn before reusing the socket.
                    self.visual_response().await?;
                    return Ok(self);
                }
            }
        });
        ActionStream {
            rx, task: Some(task), updates, socket: None,
            #[cfg(any(windows, target_os = "macos"))]
            source: None,
        }
    }

    async fn visual_receipt(&mut self, id: &Value, name: &Value, result: &Value) -> Result<&'static str, String> {
        if self.gemini.is_some() {
            self.write(&Gemini::receipt(id, name, result)).await?;
            return Ok("SILENT");
        }
        // Qwen's manual turns queue a separate response for each function_call_output.
        // Actions and reviews are already in the next frame. Add only the missing feedback.
        if let Some(error) = result["error"].as_str() {
            self.frame_notices.push_str(&format!("\n工具错误　{error}"));
        }
        if result["progress_recorded"] == true { self.frame_notices.push_str("\n进度已记录"); }
        if result["ask_executor"].is_string() { self.frame_notices.push_str("\n向执行 Agent 的求助已排队"); }
        Ok("NEXT_FRAME")
    }

    pub(super) async fn next(&mut self) -> Result<Value, String> {
        use futures_util::StreamExt;
        loop {
            if let Some(event) = self.gemini.as_mut().and_then(|g| g.events.pop_front()) { return Ok(event); }
            let message = self.ws.next().await.ok_or("实时连接已结束")?.map_err(|e| e.to_string())?;
            let event: Value = match message {
                Message::Text(s) => serde_json::from_str(&s),
                Message::Binary(data) if self.gemini.is_some() => serde_json::from_slice(&data),
                Message::Close(reason) => return Err(format!("{} 连接已关闭：{reason:?}", if self.gemini.is_some() { GEMINI } else { QWEN })),
                _ => continue,
            }.map_err(|e| e.to_string())?;
            if let Some(gemini) = &mut self.gemini {
                if let Some(err) = event.get("error") { return Err(format!("Gemini Live：{err}")); }
                gemini.receive(event);
            } else {
                return Ok(event);
            }
        }
    }

    pub(super) async fn close(&mut self) -> Result<(), String> {
        self.ws.close(None).await.map_err(|e| e.to_string())
    }
}

pub(super) const POINTER: &str = "点击和拖拽坐标按整幅画面归一化，左上角 (0,0)，右下角 (1000,1000)，x 向右，y 向下。左键单击能用控件名、可读文字或图标含义指明目标时，用 click 的 name 定位。没有可识别名称的区域才用 click_area。左键双击用 double_click。右键单击用 right_click。";

pub(super) const COLLABORATION: &str = "你是 Fairy 的实时模型，负责观察画面、快速响应和操作桌面。
执行 Agent 在后台分析，能帮助你理解场景、定位目标、规划操作和排查错误。它的建议可能基于较早的画面，位置和状态可能变化，方法和策略仍可能适用。结合最新画面和操作结果判断。";

pub(crate) fn click_modifiers_schema() -> Value {
    json!({"type":"array","items":{"type":"string"},"description":"修饰键名称数组。前台点击时，在移动鼠标前按下，点击结束后松开。"})
}

fn click() -> Value {
    let mut tool = json!({"type":"function","function":{
        "name":"click","description":"按名称匹配并左键单击当前画面中可见的控件、文字或图标。每次调用只点击一个目标，不会为寻找隐藏目标自动展开菜单或切换页面。",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"用控件的真实名称、画面原文或图标含义指明这一步要点击的可见对象。若最终目标尚未显示，结合当前画面判断下一步点什么。"}
        },"required":["name"]}
    }});
    if cfg!(windows) {
        tool["function"]["parameters"]["properties"]["modifiers"] = click_modifiers_schema();
    }
    tool
}

pub(crate) fn scroll() -> Value {
    json!({"type":"function","function":{
        "name":"scroll","description":"滚动当前窗口。",
        "parameters":{"type":"object","properties":{
            "direction":{"type":"string","description":"滚动方向 up、down、left 或 right"},
            "amount":{"type":"integer","description":"滚动格数，可省略"}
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
    let mut area = json!({"type":"function","function":{
        "name":"click_area","description":"左键单击没有可识别名称的画面区域。",
        "parameters":{"type":"object","properties":{
            "x":{"type":"number"},"y":{"type":"number"}
        },"required":["x","y"]}
    }});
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
        "name":"press_key","description":"在当前窗口按键或组合键。同一修饰键只按一次。",
        "parameters":{"type":"object","properties":{
            "key":{"type":"string","description":"键名，也可用 + 连接修饰键和主键"},
            "modifiers":{"type":"array","items":{"type":"string"},"description":"同时按下的修饰键"}
        },"required":["key"]}
    }});
    if cfg!(windows) {
        area["function"]["parameters"]["properties"]["modifiers"] = click_modifiers_schema();
        key["function"]["parameters"]["properties"]["hold_ms"] = crate::computer::hold_ms_schema();
    }
    let pointer = |name: &str, description: &str| {
        let mut tool = json!({"type":"function","function":{
            "name":name,"description":description,
            "parameters":{"type":"object","properties":{
                "name":{"type":"string","description":"可见的控件名、文字或图标含义"},
                "x":{"type":"number"},"y":{"type":"number"}
            },"required":[]}
        }});
        if cfg!(windows) {
            tool["function"]["parameters"]["properties"]["modifiers"] = click_modifiers_schema();
        }
        tool
    };
    let double = pointer("double_click", "在当前窗口左键双击。用 name 指明可见目标，或提供画面坐标 x、y（左上角 0,0，右下角 1000,1000）。");
    let right = pointer("right_click", "在当前窗口右键单击一次。用 name 指明可见目标，或提供画面坐标 x、y（左上角 0,0，右下角 1000,1000）。是否出现菜单取决于应用。");
    let next = json!({"type":"function","function":{
        "name":"next","description":"结束本轮（next turn），已提交的动作执行后，看新画面继续当前任务，不额外等待。",
        "parameters":{"type":"object","properties":{},"required":[]}
    }});
    vec![click(), area, double, right, drag, scroll(), switch_app(), text, key, next]
}

pub(crate) fn delegate_tool() -> Value {
    let mut click = json!({"name":{"type":"string"},"x":{"type":"number"},"y":{"type":"number"}});
    if cfg!(windows) {
        click["hold_ms"] = crate::computer::hold_ms_schema();
        click["modifiers"] = click_modifiers_schema();
    }
    json!({"type":"function","function":{
        "name":"delegate_live",
        "description":"实时模型观察当前窗口，画面条件满足时执行一次指定动作并返回回执。判断条件已失效时，不执行动作并返回原因。",
        "parameters":{"type":"object","properties":{
            "condition":{"type":"string","description":"等待出现的画面条件"},
            "action":{"type":"object","description":"已确定的一个动作及参数",
                "minProperties":1,"maxProperties":1,"additionalProperties":false,
                "properties":{
                    "click":{"type":"object","description":"name 按名称匹配目标，x、y 按执行 Agent 当前完整窗口截图的像素坐标点击。同时提供名称和完整坐标时使用坐标。",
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

pub(crate) struct ActionStream {
    rx: mpsc::UnboundedReceiver<Command>,
    task: Option<tokio::task::JoinHandle<Result<Socket, String>>>,
    updates: mpsc::UnboundedSender<Value>,
    pub(crate) socket: Option<Socket>,
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) source: Option<std::sync::Arc<crate::computer::live_vision::ClickFrame>>,
}

impl ActionStream {
    // Drop the old command receiver immediately. The reader still owns its socket
    // through response.done and can clear this turn's item IDs on subsequent use.
    fn drain(mut self, token: &VideoKey) -> VisualConnection<'_> {
        VisualConnection { token, task: self.task.take().unwrap() }
    }

    pub(super) async fn next(&mut self) -> Result<Option<Command>, String> {
        if let Some(command) = self.rx.recv().await { return Ok(Some(command)); }
        if let Some(task) = &mut self.task {
            self.socket = Some(task.await.map_err(|e| e.to_string())??);
            self.task = None;
        }
        Ok(None)
    }
}

impl Drop for ActionStream {
    fn drop(&mut self) {
        if let Some(task) = &self.task { task.abort(); }
    }
}

pub(crate) struct DirectCall {
    pub name: &'static str,
    pub args: Value,
    pub(crate) executor_pixels: bool,
    pub(super) goal: String,
    pub control: Option<Value>,
    pub hit: Option<String>,
    pub interrupted: bool,
    #[cfg(any(windows, target_os = "macos"))]
    pub read: Option<crate::computer::live_vision::ClickRead>,
    #[cfg(any(windows, target_os = "macos"))]
    pub source: Option<std::sync::Arc<crate::computer::live_vision::ClickFrame>>,
    id: Value,
    reply: Option<oneshot::Sender<Value>>,
}

pub(super) fn direct_call(item: &Value) -> Result<Option<DirectCall>, String> {
    if item["name"] == "report" { return Ok(None); }
    let args: Value =
        serde_json::from_str(item["arguments"].as_str().ok_or("缺少参数")?).map_err(|e| e.to_string())?;
    let Some(mut call) = action(item["name"].as_str().unwrap_or_default(), &args)? else { return Ok(None) };
    call.id = item["call_id"].clone();
    call.goal = args["goal"].as_str().unwrap_or_default().trim().to_owned();
    Ok(Some(call))
}

pub(super) fn action(name: &str, args: &Value) -> Result<Option<DirectCall>, String> {
    let call = match name {
        "ask" => {
            let question = args["question"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("缺少问题")?;
            DirectCall::new("ask", json!({"question":question}))
        }
        "click" | "click_area" => {
            let mut params = if name == "click" {
                let label = args["name"].as_str().filter(|s| !s.trim().is_empty()).ok_or("点击需要目标名称 name")?;
                json!({"name":label})
            } else {
                if !args["x"].is_number() || !args["y"].is_number() { return Err("区域点击需要坐标 x、y".into()); }
                json!({"x":args["x"],"y":args["y"]})
            };
            if cfg!(windows) && let Some(keys) = args.get("modifiers") { params["modifiers"] = keys.clone(); }
            DirectCall::new("click", params)
        }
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
                    keys.push(m.as_str().ok_or("修饰键名称需要是文本")?.trim());
                }
            }
            let mut seen = std::collections::HashSet::new();
            keys.retain(|m| seen.insert(m.to_ascii_lowercase()));
            let mut params = json!({"key":key});
            if !keys.is_empty() { params["modifiers"] = json!(keys); }
            if cfg!(windows) && let Some(hold) = args.get("hold_ms") {
                params["hold_ms"] = hold.clone();
            }
            DirectCall::new("press_key", params)
        }
        name => return desktop_call(name, args),
    };
    Ok(Some(call))
}

fn desktop_call(name: &str, args: &Value) -> Result<Option<DirectCall>, String> {
    let (name, params) = match name {
        "click" | "double_click" | "right_click" => {
            let mut params = if args["x"].is_number() && args["y"].is_number() {
                json!({"x":args["x"],"y":args["y"]})
            } else if let Some(label) = args["name"].as_str().filter(|s| !s.trim().is_empty()) {
                json!({"name":label})
            } else {
                return Err("点击需要目标名称或完整的坐标 x、y".into());
            };
            if cfg!(windows) && let Some(keys) = args.get("modifiers") { params["modifiers"] = keys.clone(); }
            match name {
                "double_click" => ("double_click", params),
                "right_click" => ("right_click", params),
                _ => {
                    if cfg!(windows) && let Some(hold) = args.get("hold_ms") { params["hold_ms"] = hold.clone(); }
                    ("click", params)
                }
            }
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

pub(super) fn output(id: &Value, value: &Value) -> Value {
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

#[derive(Default, serde::Deserialize)]
pub(crate) struct Report {
    #[serde(default, rename = "progress")]
    pub result: String,
    ask_executor: Option<String>,
    #[serde(skip)]
    pub takeover: Option<String>,
    pub question: Option<String>,
    finish: Option<String>,
}

impl Report {
    fn transfer(reason: String) -> Self {
        Self { takeover: Some(reason), ..Default::default() }
    }

    fn delegated(receipt: &Value) -> Self {
        let result = if receipt["tool"] == "click" {
            result_text(receipt)
        } else {
            receipt["result"].as_str().unwrap().to_owned()
        };
        Self { result, ..Default::default() }
    }

    fn acknowledgement(&self) -> Value {
        let mut receipt = if self.result.is_empty() { json!({"ok":true}) } else { json!({"progress_recorded":true}) };
        if self.ask_executor.is_some() {
            receipt["ask_executor"] = json!("已排队");
        }
        receipt
    }
}

fn final_message(output: &Value) -> Option<String> {
    if output.as_array()?.iter().any(|item| item["type"] == "function_call") {
        return None;
    }
    let result = message_text(output);
    (!result.trim().is_empty()).then_some(result)
}

pub(super) fn voice_settings(tools: Vec<Value>) -> Value {
    json!({"type":"session.update","session":{
        "modalities":["text"],
        "input_audio_transcription":{"model":"qwen3-asr-flash-realtime"},
        "turn_detection":{"type":"server_vad"},
        "video":{"input":{"representation_compact":"normal"}},
        "tools":tools
    }})
}

pub(super) fn visual_settings(instructions: String, tools: Value) -> Value {
    let compact = if tools.is_null() { "none" } else { "normal" };
    let mut settings = json!({"type":"session.update","session":{
        "modalities":["text"],"turn_detection":null,"input_audio_transcription":null,
        "video":{"input":{"representation_compact":compact}},
        "instructions":format!("当前操作系统为 {}。{instructions}", std::env::consts::OS)
    }});
    if !tools.is_null() { settings["session"]["tools"] = tools; }
    settings
}

// Image turns expire from the realtime conversation. Keep the ordered inputs
// with the goal, including repeated clicks and differences between request and hit.
fn task_state(goal: &str, receipts: &[Value]) -> Value {
    let inputs: Vec<_> = receipts.iter().map(|r| {
        let mut input = json!({"tool":r["tool"],"args":r["args"],"ok":r["ok"],"result":r["result"]});
        if let Some(hit) = r.get("落点控件") {
            input["落点控件"] = hit.clone();
        }
        if r["control"].get("tracking").is_some() {
            input["追踪落点"] = r["control"].clone();
        }
        if let Some(label) = r["control"].get("label") {
            // A gallery number identifies a crop, not the control that received the input.
            let matched = r["ok"] == false || r.get("落点控件").is_some() || r["control"]["role"] == "图册区域";
            input[if matched { "匹配目标" } else { "实际目标" }] = label.clone();
        }
        if let Some(role) = r["control"].get("role") {
            input["role"] = role.clone();
        }
        if let Some(line) = r["control"].get("ocr_line") {
            input["所在行"] = line.clone();
        }
        input
    }).collect();
    json!({(GOAL):goal, "输入记录（时间正序）":inputs})
}

pub(super) fn add_user_context(service: &crate::live::Service, key: &str, state: &mut Value) {
    let host = service.0.lock().unwrap();
    if let Some(s) = &host.session && let Some(run) = s.running.as_ref().filter(|r| r.key == key) {
        if run.operator {
            state["当前用户原话"] = json!(s.goal);
            state["现场摘要"] = json!(s.duo.realtime_note());
            state["此前记录"] = Value::Array(s.duo.notes(run.receipts.first().copied()));
            state["已整理操作数"] = json!(run.receipts.partition_point(|n| *n <= s.duo.compacted));
        } else {
            state["用户原话（时间正序）"] = json!(&s.dialogue.user_history[..run.user_turns]);
        }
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
) -> Result<Option<Report>, String> {
    let trace = crate::live::trace::Trace::run(Some(key));
    let started = std::time::Instant::now();
    let check = async {
        let st = app.state::<crate::App>();
        let route = st.turn_cfg.lock().unwrap().system_one().cloned().ok_or("未配置 SystemOne")?;
        let image = match image {
            Some(jpeg) => Ok(jpeg),
            None => crate::live::vision(app).ok_or("当前 Live 会话已关闭")?.foreground_image().await,
        };
        let mut state = task_state(goal, receipts);
        add_user_context(&app.state::<crate::live::Service>(), key, &mut state);
        let question = ("completion", "结合用户原话、操作记录、执行报告和画面，判断本轮进展。",
            json!({"已完成":"操作和结果符合用户要求","未完成":"存在明确的漏做、错做或结果不符","不确定":"证据不足，无法判断",
                "提问":"执行报告本身在询问用户，等待答复以继续当前任务。"}));
        let answer = st.llm.system_choices(&route, trace, &[question], completion_state(state, report, image)).await?;
        Ok::<_, String>(answer["completion"].clone())
    };
    let verdict = tokio::select! {
        _ = crate::computer::until_stopped(stop) => return Err("已停止".into()),
        v = check => v,
    };
    trace.event("omni_completion", json!({"inputs":receipts.len(),"duration_ms":started.elapsed().as_millis(),
        "choice":verdict.as_ref().ok(),"error":verdict.as_ref().err()}));
    Ok(reviewed_report(report, verdict.as_ref().ok()))
}

fn reviewed_report(report: &str, verdict: Option<&Value>) -> Option<Report> {
    match verdict.and_then(Value::as_str) {
        Some("未完成") => None,
        Some("提问") => Some(Report { question: Some(report.into()), ..Default::default() }),
        _ => Some(Report { result: report.into(), ..Default::default() }),
    }
}

const REVIEW: &str = "SystemOne 最近一次完成复核";

fn incomplete_review(inputs: usize) -> Value {
    json!({"结果":"未完成","复核时的操作记录数":inputs})
}

fn visual_state(goal: &str, history: &[Value], receipt: &Value, review: Option<usize>) -> Value {
    let mut state = json!({(GOAL):goal,"输入记录（时间正序）":history,"当前操作记录数":history.len()});
    if !receipt.is_null() { state["上次操作回执"] = receipt.clone(); }
    if let Some(inputs) = review { state[REVIEW] = incomplete_review(inputs); }
    state
}

pub(super) fn name_counts(state: &Value) -> Value {
    json!({"desktop":state["桌面项目"].as_array().map(Vec::len),
        "taskbar":state["任务栏应用按钮"].as_array().map(Vec::len)})
}

// The ledger and SystemOne keep the full evidence. Both agents see the same
// description of an input, including the distinction between match and hit.
pub(crate) fn action_text(name: &str, args: &Value) -> String {
    let mut action = match name {
        "click" | "double_click" | "right_click" => {
            let verb = match name {
                "double_click" => "双击",
                "right_click" => "右键点击",
                _ => "单击",
            };
            if args["name"].is_string() { format!("{verb} {}", args["name"]) }
            else { format!("{verb} ({}, {})", args["x"], args["y"]) }
        }
        "drag" => format!("从 ({}, {}) 拖到 ({}, {})", args["from_x"], args["from_y"], args["to_x"], args["to_y"]),
        "type_text" => format!("{}输入 {}{}", if args["replace"] == true { "全选后" } else { "" },
            args["text"], if args["press_enter"] == true { " 并回车" } else { "" }),
        "press_key" => {
            let mut keys: Vec<_> = args["modifiers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            keys.extend(args["key"].as_str());
            format!("按 {}", keys.join("+"))
        }
        "scroll" => format!("滚动 {}{}", args["direction"].as_str().unwrap_or_default(),
            args.get("amount").map(|v| format!(" {v} 格")).unwrap_or_default()),
        "switch_app" => format!("切换到 {}", args["app_name"]),
        "ask" => format!("向用户提问 {}", args["question"]),
        _ => name.to_owned(),
    };
    if let Some(space) = args["coordinate_space"].as_str() { action.push_str(&format!("（{space}）")); }
    if matches!(name, "click" | "double_click" | "right_click") && let Some(keys) = args["modifiers"].as_array() && !keys.is_empty() {
        action.push_str(&format!("，按住 {}", keys.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("+")));
    }
    if let Some(ms) = args.get("hold_ms") { action.push_str(&format!("，按住 {ms} 毫秒")); }
    action
}

pub(crate) fn result_text(r: &Value) -> String {
    let text = r["result"].as_str().unwrap_or_default();
    let mut result = match r["ok"].as_bool() {
        Some(false) => format!("操作失败，{text}"),
        Some(true) if !r["args"].is_object() || r["launch_submitted"] == true || r["tool"] == "ask" => text.to_owned(),
        Some(true) if r["tool"] == "switch_app" => "已绑定窗口，前台可见".into(),
        Some(true) => "输入已发送".into(),
        None => text.to_owned(),
    };
    let control = &r["control"];
    if r["ok"] == true && let Some(method) = control["tracking"].as_str()
        && let (Some(x), Some(y)) = (control["x"].as_f64(), control["y"].as_f64()) {
        result.push_str(&format!("，{method} 追踪落点 ({x:.2}, {y:.2})"));
    }
    if control["role"] != "图册区域" && let Some(label) = control["label"].as_str()
        && Some(label) != r["args"]["name"].as_str() {
        result.push_str(&format!("，匹配 {label}"));
    }
    if let Some(hit) = r["落点控件"].as_str() { result.push_str(&format!("，实际落点 {hit}")); }
    if let Some(window) = r["操作窗口"].as_str() { result.push_str(&format!("，操作窗口「{window}」")); }
    if let Some(change) = r["观察变化"].as_str() { result.push_str(&format!("，{change}")); }
    result
}

fn public_receipt(r: &Value) -> Value {
    json!({"ok":r["ok"], "result":result_text(r)})
}

pub(crate) fn action_line(r: &Value) -> String {
    if let Some(app) = r["app"].as_str() {
        return format!("{app}　{}", result_text(r));
    }
    let action = action_text(r["tool"].as_str().unwrap_or_default(), &r["args"]);
    format!("{action}，{}", result_text(r))
}

pub(crate) fn user_lines(turns: &[Value], goal: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        let text = turn["text"].as_str().unwrap_or_default();
        // With history, omitting the current quote leaves only older requests
        // labelled as the user's words next to the inferred goal.
        if turns.len() == 1 && text == goal && turn["source"] == "键盘输入" {
            lines.push("本轮来源　键盘输入".into());
            continue;
        }
        let source = turn["source"].as_str().unwrap_or_default();
        let when = if i + 1 == turns.len() && !goal.is_empty() { "本轮" } else { "此前" };
        lines.push(format!("用户原话（{when}，{source}）「{text}」"));
    }
    lines
}

pub(super) fn desktop_lines(state: &Value, lines: &mut Vec<String>) {
    #[cfg(windows)]
    lines.extend(crate::computer::cursor_constraint());
    for field in ["桌面项目", "任务栏应用按钮"] {
        if let Some(names) = state[field].as_array() && !names.is_empty() {
            lines.push(format!("{field}　{}", names.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("、")));
        }
    }
}

pub(super) fn window_label(info: &Value) -> String {
    ["app", "title"].iter().filter_map(|&k| info[k].as_str()).collect::<Vec<_>>().join(" ")
}

const GOAL: &str = "本轮目标（模型理解）";

pub(crate) fn goal_line(goal: &str) -> String {
    format!("{GOAL}　{goal}")
}

pub(crate) fn scene_lines(state: &Value) -> Vec<String> {
    let goal = state[GOAL].as_str().unwrap_or_default();
    let turns = state["用户原话（时间正序）"].as_array().map_or(&[][..], Vec::as_slice);
    let mut lines = user_lines(turns, goal);
    if let Some(prior) = state.get("此前记录") {
        lines.push(format!("{NOTEBOOK}　{prior}"));
        lines.push(format!("当前用户原话　{}", state["当前用户原话"].as_str().unwrap_or(goal)));
    } else {
        lines.push(goal_line(goal));
    }
    let window = &state["当前前台窗口"];
    if window.is_object() {
        lines.push(format!("当前窗口　{}", window_label(window)));
        if let Some(tabs) = window["tabs"].as_str() { lines.push(tabs.to_owned()); }
    }
    if state["当前操作记录数"] == 0 && state["上次操作回执"].is_object() {
        lines.push(format!("此前操作　{}", action_line(&state["上次操作回执"])));
    }
    lines
}

pub(crate) const ADVICE: &str = "执行 Agent 建议";

pub(crate) fn step_label(n: u64) -> String {
    if n == 0 { "操作前".into() } else { format!("第 {n} 步后") }
}

fn visual_context(state: &Value) -> String {
    let mut lines = scene_lines(state);
    desktop_lines(state, &mut lines);
    for (i, action) in state["输入记录（时间正序）"].as_array().into_iter().flatten().enumerate() {
        lines.push(format!("{}. {}", i + 1, action_line(action)));
    }
    if let Some(count) = state[REVIEW]["复核时的操作记录数"].as_u64() {
        lines.push(format!("完成复核（{}）　任务未完成", step_label(count)));
    }
    advice_lines(state, &mut lines);
    lines.join("\n")
}

pub(super) fn advice_lines(state: &Value, lines: &mut Vec<String>) {
    if let Some(message) = state[ADVICE]["消息"].as_str() {
        let n = state[ADVICE]["发起分析时已有的操作记录数"].as_u64().unwrap();
        lines.push(format!("{ADVICE}（依据{}的画面）　{message}", step_label(n)));
    }
}

pub(super) fn local_settings(state: &Value) -> Value {
    let mut tools = desktop_tools();
    tools.push(json!({"type":"function","function":{
        "name":"report","description":"说明进展、向执行 Agent 求助、向用户提问或报告完成结果。",
        "parameters":{"type":"object","properties":{
            "progress":{"type":"string","description":"记录中间进度，继续接收画面和建议，可只观察。"},
            "ask_executor":{"type":"string","description":"向执行 Agent 说明困难或需要的协助。"},
            "question":{"type":"string","description":"请用户回答的问题，暂停任务等待答复。"},
            "finish":{"type":"string","description":"整项任务完成后向用户报告可确认的结果，触发完成复核。"}
        }}
    }}));
    visual_settings(
        format!("{COLLABORATION}\n{POINTER}\n\
            每次收到新画面时，你可以执行操作，也可以等待画面变化。无需每轮都进行操作。\n\
            文字里的操作不会执行。输入已发送只说明操作已投递。结合用户要求、操作记录和最新画面判断实际进展。此处不播放语音。\n{}",
            visual_context(state)),
        Value::Array(tools),
    )
}

fn watch_settings(condition: &str) -> Value {
    visual_settings(
        format!("判断最新一帧画面是否满足条件。条件：{condition}\n满足时只输出 1，尚未满足、继续等时只输出 0。条件已失效时输出 2 和失效原因。"),
        json!([]),
    )
}

fn condition_met(output: &Value) -> Result<bool, String> {
    let text = message_text(output);
    match text.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        expired if expired.starts_with('2') => Err(format!("委托条件已失效，未执行动作。实时模型返回：{expired}")),
        _ => Err(format!("未收到画面条件的判断，动作未执行。实时模型返回：{text}")),
    }
}

fn trace_plan(trace: crate::live::Trace<'_>, state: &Value, route: &str) {
    if let Some(note) = state.get(ADVICE) {
        trace.record("executor_parallel_shared", json!({"route":route,"age_ms":note["请求发起距今毫秒"],
            "based_on_inputs":note["发起分析时已有的操作记录数"],"inputs":state["当前操作记录数"]}),
            || note["消息"].clone());
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
pub(crate) struct DirectPlan {
    pub calls: std::collections::VecDeque<DirectCall>,
    pub observed: Option<crate::computer::WindowTarget>,
    pub previous: Option<(&'static str, Value)>,
    pub truncated: bool,
}

#[cfg(any(windows, target_os = "macos"))]
impl DirectPlan {
    fn next_call(&mut self, operator: bool) -> Option<DirectCall> {
        let call = self.calls.pop_front()?;
        if operator && self.previous.as_ref().is_some_and(|(name, args)| *name == call.name && *args == call.args) {
            self.previous = None;
            self.calls.clear();
            self.truncated = true;
            return None;
        }
        Some(call)
    }

    // Frame zero is the initial utterance. Later frames can carry unsent
    // steps from an interrupted plan; only resumeplan releases those steps.
    pub(crate) async fn drive(&mut self, app: &tauri::AppHandle, key: &str,
        stop: &std::sync::Arc<std::sync::atomic::AtomicBool>, goal: &str,
        desktop: &mut OmniDesktop<'_>, frame: usize, mut stream: Option<&mut ActionStream>,
        mut context: Option<(&mut Value, &str)>, refresh: impl Future<Output = ()>) -> Result<Option<Report>, String> {
        use crate::{computer::until_stopped, live};
        tokio::pin!(refresh);
        let mut deciding = true;
        let trace = live::Trace::run(Some(key));
        let mut sent = 0;
        let mut execute = frame == 0;
        let observed = if frame == 0 { self.observed } else { desktop.target };
        'stream: loop {
            while execute && !self.calls.is_empty() {
                live::wait_dispatch(app, key).await?;
                if live::plan_changed(app, key) { break 'stream; }
                if let Some(plan) = &mut desktop.parallel {
                    if let Some(reason) = plan.collect(trace).await { return Ok(Some(Report::transfer(reason))); }
                    if plan.review_plan { break 'stream; }
                }
                let Some(mut call) = self.next_call(stream.is_some()) else {
                    trace.event("omni_repeat_truncated", json!({"index":frame,"inputs":desktop.history.len()}));
                    return Ok(None);
                };
                #[cfg(windows)]
                { desktop.post_click = None; }
                let result = call.apply(app, key, stop, goal, desktop, frame, self.observed).await?;
                if matches!(result, Applied::Interrupted) {
                    self.calls.push_front(call);
                    break 'stream;
                }
                self.previous = Some((call.name, call.args));
                if matches!(result, Applied::Failed(_)) {
                    if live::plan_changed(app, key) { break 'stream; }
                    self.calls.clear();
                    return Ok(None);
                }
                sent += 1;
            }
            let Some(reader) = stream.as_deref_mut() else { return Ok(None) };
            let step = tokio::select! {
                biased;
                _ = until_stopped(stop) => return Err("已停止".into()),
                _ = live::until_plan_change(app, key) => break,
                decision = async { desktop.parallel.as_mut().unwrap().receive(trace).await }, if desktop.parallel.is_some() => {
                    if let Some(reason) = decision { return Ok(Some(Report::transfer(reason))); }
                    let plan = desktop.parallel.as_mut().unwrap();
                    if plan.review_plan { break; }
                    if let Some((state, jpeg)) = &mut context {
                        add_user_context(&app.state::<live::Service>(), key, state);
                        plan.share(app, key, state, jpeg, frame);
                        if reader.updates.send(super::duo::working_settings(state, goal)).is_ok() {
                            trace_plan(trace, state, "context_update");
                        }
                    }
                    continue;
                }
                step = reader.next() => step?,
                // A complete command owns its stream, including the rest of its batch.
                _ = &mut refresh, if deciding => return Ok(None),
            };
            deciding = false;
            match step {
                None => return Ok(None),
                Some(Command::End) if sent == 0 && frame != 0 => return Ok(Some(Report::default())),
                Some(Command::Next | Command::End) => continue,
                Some(Command::Resume) => {
                    if self.calls.is_empty() { return Err("没有待继续的操作".into()); }
                    trace.event("plan_resumed", json!({"remaining":self.calls.len()}));
                }
                Some(Command::Step(mut call)) => {
                    if sent == MAX_ACTIONS { return Ok(None); }
                    self.observed = observed;
                    if let Some(source) = &reader.source { source.bind(std::slice::from_mut(&mut call)); }
                    self.calls = [call].into();
                }
            }
            execute = true;
        }
        // While input was in flight the reader may already have decoded more
        // steps. Include them in the interrupted plan, never dispatch them here.
        if execute && let Some(reader) = stream {
            while sent + self.calls.len() < MAX_ACTIONS && let Ok(Command::Step(mut call)) = reader.rx.try_recv() {
                if let Some(source) = &reader.source { source.bind(std::slice::from_mut(&mut call)); }
                self.calls.push_back(call);
            }
        }
        Ok(None)
    }

    fn review(&mut self, state: &mut Value) {
        if std::mem::take(&mut self.truncated) {
            state["重复操作已截断"] = json!(true);
        }
        if !self.calls.is_empty() {
            state["未发送步骤"] = json!(self.calls.iter().map(|c|
                json!({"tool":c.name,"args":c.recorded_args()})).collect::<Vec<_>>());
        }
    }
}

// A delegated condition checks each frame independently.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn local(
    app: &tauri::AppHandle,
    mut connecting: VisualConnection<'_>,
    key: &str,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    goal: &str,
    delegated: Option<DirectCall>,
    mut pending: DirectPlan,
    desktop: &mut OmniDesktop<'_>,
) -> Result<Report, String> {
    use crate::{computer::until_stopped, live};
    let vision = live::vision(app).ok_or("当前 Live 会话已关闭")?;
    let trace = live::Trace::run(Some(key));
    let mut incomplete_at = None;
    // Only a visual model's final response can request a completion review.
    let mut review: Option<(String, Option<String>, Option<Value>)> = None;
    let mut frame_index = 0;
    let token = connecting.token;
    let reuse = delegated.is_none();
    let operator = delegated.is_none() && token.model == Video::Qwen;
    let mut spare = operator.then(|| preconnect(token));
    let mut replacement = None;
    let frame_settings = |state: &Value| {
        if operator { super::duo::working_settings(state, goal) } else { local_settings(state) }
    };
    let mut session: Option<Socket> = None;
    'frames: loop {
        live::wait_dispatch(app, key).await?;
        if delegated.is_some() && live::plan_changed(app, key) {
            return Err("用户补充了要求，条件动作未发送".into());
        }
        let new_input = operator && live::take_plan_change(app, key);
        if new_input {
            pending.previous = None;
            pending.truncated = false;
            replacement = None;
            if let Some(plan) = &mut desktop.parallel { plan.interrupt(); }
            trace.event("plan_interrupted", json!({"remaining":pending.calls.len()}));
        }
        if let Some((result, image, id)) = review.take() {
            if let Some(report) = review_completion(app, key, stop, goal, desktop.history, &result, image).await? {
                return Ok(report);
            }
            // Only an explicit "未完成" continues the loop. Keep it separate from the model's report.
            let inputs = desktop.history.len();
            incomplete_at = Some(inputs);
            if let Some(plan) = &mut desktop.parallel { plan.incomplete(frame_index, inputs, result); }
            if let (Some(socket), Some(id)) = (&mut session, id) {
                let feedback = json!({"复核":format!("{}，任务未完成", step_label(inputs as u64))});
                socket.visual_receipt(&id, &json!("report"), &feedback).await?;
            }
        }
        if let Some(plan) = &mut desktop.parallel && let Some(reason) = plan.collect(trace).await {
            return Ok(Report::transfer(reason));
        }
        frame_index += 1;
        let start = std::time::Instant::now();
        let resumed = session.is_some();
        if !resumed {
            let prewarmed = connecting.task.is_finished();
            let mut socket = tokio::select! {
                _ = until_stopped(stop) => return Err("已停止".into()),
                value = connecting.ready() => value?,
            };
            trace.event("omni_connected", json!({"model":token.model.id(),"index":frame_index,
                "prewarmed":prewarmed,"duration_ms":start.elapsed().as_millis()}));
            if operator { socket.isolate(); }
            session = Some(socket);
        }
        let socket = session.as_mut().unwrap();
        // The previous action may have changed focus.
        if delegated.is_none() { desktop.follow_foreground(app, key); }
        let target = desktop.target.ok_or("没有实时任务对应的窗口")?;
        let capture = std::time::Instant::now();
        let changed = replacement.take();
        #[cfg(windows)]
        let tabs = delegated.is_none().then(|| tokio::task::spawn_blocking(move || {
            crate::computer::live_vision::tab_summary(target)
        }));
        #[cfg(windows)]
        let post_click = match desktop.post_click.take() {
            Some(shot) if operator && !new_input && changed.is_none() => shot.ready(target).await,
            _ => None,
        };
        #[cfg(not(windows))]
        let post_click = None;
        let prefetched = post_click.is_some();
        let observation = match post_click {
            Some(frame) => Ok(frame),
            None => vision.next_frame(target, changed.unwrap_or(capture), operator).await,
        };
        let (mut image, frame) = match observation {
            Ok(frame) => frame,
            Err(error) => {
                let front = crate::computer::live_front();
                trace.record("omni_frame_failed", json!({"index":frame_index,"target":live::trace::window(Some(target)),
                    "foreground":live::trace::window(front),"capture_ms":capture.elapsed().as_millis(),
                    "vision":vision.status(Some(target))}), || json!({"error":error}));
                if delegated.is_none() && front != Some(target) { continue; }
                return Err(error);
            }
        };
        let capture_ms = capture.elapsed().as_millis();
        let dimensions = frame.dimensions();
        let (source, pixels) = if operator {
            (Some(frame), None)
        } else {
            let pixels = delegated.as_ref()
                .is_none_or(|call| matches!(call.name, "click" | "double_click" | "right_click") && call.args["name"].is_string())
                .then(|| vision.read_pixels(app, frame));
            (None, pixels)
        };
        #[cfg(windows)]
        let mut tabs_wait_ms = 0;
        #[cfg(not(windows))]
        let tabs_wait_ms = 0;
        let (settings, names, mut state) = if delegated.is_some() {
            (watch_settings(goal), Value::Null, Value::Null)
        } else {
            let front = crate::computer::live_vision::window_info(target);
            #[cfg(windows)]
            let mut front = front;
            #[cfg(windows)]
            if let Some(read) = tabs {
                let start = std::time::Instant::now();
                if let Ok(Some(text)) = read.await { front["tabs"] = json!(text); }
                tabs_wait_ms = start.elapsed().as_millis();
            }
            let service = app.state::<live::Service>();
            let scene = window_label(&front);
            if let Some(last) = desktop.history.last_mut() {
                observe_change(last, target, &scene);
                *desktop.receipt.lock().unwrap() = last.clone();
            }
            let mut state = visual_state(goal, desktop.history, &desktop.receipt.lock().unwrap(), incomplete_at);
            if let Some(plan) = &mut desktop.parallel && let Some(reason) = plan.collect(trace).await {
                return Ok(Report::transfer(reason));
            }
            add_user_context(&service, key, &mut state);
            state["当前前台窗口"] = front;
            pending.review(&mut state);
            if let Some(plan) = &mut desktop.parallel {
                if new_input || pending.calls.is_empty() {
                    plan.share(app, key, &mut state, &image, frame_index);
                } else {
                    plan.update(&mut state);
                }
            }
            vision.add_desktop_names(Some(target), &mut state);
            trace.record("omni_frame_context", json!({"index":frame_index,"inputs":desktop.history.len(),
                "user_turns":state["用户原话（时间正序）"].as_array().map(Vec::len),
                "target":live::trace::window(Some(target))}), || json!({
                    "receipt":state["上次操作回执"],"foreground":state["当前前台窗口"],"review":state[REVIEW]}));
            (frame_settings(&state), name_counts(&state), state)
        };
        let sending = std::time::Instant::now();
        tokio::select! {
            _ = until_stopped(stop) => return Err("已停止".into()),
            result = socket.visual(&settings, &image) => result?,
        }
        let sent = std::time::Instant::now();
        trace_plan(trace, &state, "frame");
        trace.event(
            "omni_frame_sent",
            json!({"index":frame_index,"target":live::trace::window(Some(target)),
                "session_reused":resumed,"dimensions":dimensions,"bytes":image.len(),"names":names,"capture_ms":capture_ms,
                "after_release":prefetched,
                "tabs_wait_ms":tabs_wait_ms,"write_ms":sent.duration_since(sending).as_millis(),
                "send_ms":sent.duration_since(capture).as_millis()-capture_ms}),
        );
        let mut read = pixels.map(|start_controls| start_controls(std::mem::take(&mut image)));
        if !reuse { connecting = preconnect(token); }
        let run = key.to_owned();
        let model = token.model.id();
        let record = move |response: &Value| {
            live::Trace::run(Some(&run)).record(
                "omni_frame_response",
                json!({"model":model,"index":frame_index,"status":response["status"],"response":response["id"],
                    "video_tokens":response["usage"]["input_tokens_details"]["video_tokens"],
                    "response_ms":sent.elapsed().as_millis(),"duration_ms":start.elapsed().as_millis(),
                    "usage":response["usage"]}),
                || json!({"output":response["output"]}),
            );
        };
        if let Some(source) = source {
            let source = std::sync::Arc::new(source);
            let notices = socket.frame_notices.clone();
            let mut stream = session.take().unwrap().actions("finish", record);
            stream.source = Some(source.clone());
            // At the first change for this frame, take an idle socket immediately.
            // Waiting for a busy socket here would let an animation queue more work.
            let refresh = async {
                if let Some(connection) = &mut spare {
                    let at = vision.changed_since(&source, sent).await;
                    match connection.try_ready() {
                        Some(Ok(mut socket)) => {
                            socket.isolate();
                            socket.frame_notices = notices;
                            session = Some(socket);
                            replacement = Some(at);
                            return;
                        }
                        Some(Err(error)) => {
                            trace.record("omni_spare_failed", json!({"index":frame_index}), || json!({"error":error}));
                            spare = None;
                        }
                        None => trace.event("omni_spare_busy", json!({"index":frame_index})),
                    }
                }
                std::future::pending().await
            };
            if let Some(report) = pending.drive(app, key, stop, goal, desktop, frame_index, Some(&mut stream),
                Some((&mut state, &image)), refresh).await? {
                return Ok(report);
            }
            if replacement.is_some() {
                spare = Some(stream.drain(token));
                trace.event("omni_frame_superseded", json!({"index":frame_index,"next":frame_index+1}));
                continue;
            }
            session = stream.socket.take();
            if session.is_none() { connecting = preconnect(token); }
            continue;
        }
        let response = loop {
            tokio::select! {
                biased;
                _ = until_stopped(stop) => return Err("已停止".into()),
                _ = live::until_plan_change(app, key), if delegated.is_some() => {
                    return Err("用户补充了要求，条件动作未发送".into());
                }
                decision = async { desktop.parallel.as_mut().unwrap().receive(trace).await }, if desktop.parallel.is_some() => {
                    if let Some(reason) = decision {
                        return Ok(Report::transfer(reason));
                    }
                    let plan = desktop.parallel.as_mut().unwrap();
                    if plan.review_plan {
                        // The response in flight was started without the correction.
                        session = None;
                        connecting = preconnect(token);
                        continue 'frames;
                    }
                    // The visual turn may already contain progress newer than this draft.
                    // Reuse its captured frame without waiting for another model response.
                    let jpeg = read.as_ref().map_or(&image, |r| &r.jpeg);
                    plan.share(app, key, &mut state, jpeg, frame_index);
                    if socket.update_visual(&frame_settings(&state)).await? {
                        trace_plan(trace, &state, "context_update");
                    }
                }
                value = socket.visual_response() => break value?,
            }
        };
        if !reuse { session = None; }
        record(&response);
        if response["status"] != "completed" {
            return Err(format!("实时画面响应未完成：{}", response["status_details"]));
        }
        if delegated.is_some() && !condition_met(&response["output"])? {
            continue;
        }
        if let Some(mut call) = delegated {
            call.read = read;
            return match call.apply(app, key, stop, goal, desktop, frame_index, Some(target)).await? {
                Applied::Done(receipt) => Ok(Report::delegated(&receipt)),
                Applied::Failed(error) => Err(error),
                Applied::Interrupted => Err("用户补充了要求，条件动作未发送".into()),
            };
        }
        let inputs = desktop.history.len();
        if let Some(result) = final_message(&response["output"]) {
            if let Some(plan) = &mut desktop.parallel {
                plan.timeline.record(frame_index, inputs, "文字报告完成");
            }
            review = Some((result, read.map(|r| r.jpeg), None));
            continue;
        }
        if !response["output"].as_array().is_some_and(|items| items.iter().any(|i| i["type"] == "function_call"))
            && let Some(plan) = &mut desktop.parallel {
            plan.timeline.record(frame_index, inputs, "空响应");
        }
        for item in response["output"].as_array().into_iter().flatten() {
            if item["type"] != "function_call" {
                continue;
            }
            if let Some(plan) = &mut desktop.parallel && let Some(reason) = plan.collect(trace).await {
                return Ok(Report::transfer(reason));
            }
            let result = if item["name"] == "next" {
                json!({"ok":true})
            } else if item["name"] == "report" {
                match serde_json::from_str::<Report>(item["arguments"].as_str().unwrap_or_default()) {
                    Ok(report) => {
                        if report.question.is_some() {
                            return Ok(report);
                        }
                        if let Some(result) = report.finish {
                            if let Some(plan) = &mut desktop.parallel {
                                plan.timeline.record(frame_index, desktop.history.len(), "报告完成");
                            }
                            review = Some((result, read.map(|r| r.jpeg), Some(item["call_id"].clone())));
                            break;
                        }
                        let receipt = report.acknowledgement();
                        let plan = desktop.parallel.as_mut().unwrap();
                        if let Some(question) = report.ask_executor {
                            trace.record("omni_ask_executor", json!({"index":frame_index}), || json!({"message":question}));
                            plan.timeline.record(frame_index, desktop.history.len(), "求助");
                            plan.ask(question);
                        }
                        if !report.result.is_empty() {
                            plan.progress(frame_index, desktop.history.len(), report.result);
                        }
                        receipt
                    }
                    Err(e) => json!({"error":e.to_string()}),
                }
            } else {
                match direct_call(item) {
                    Ok(Some(mut call)) => {
                        call.read = read.take();
                        match call.apply(app, key, stop, goal, desktop, frame_index, Some(target)).await? {
                            Applied::Interrupted => json!({"ok":false,"error":"操作未发送，等待重新判断"}),
                            _ => public_receipt(&desktop.receipt.lock().unwrap()),
                        }
                    }
                    Ok(None) => json!({"error":"未知工具"}),
                    Err(error) => json!({"error":error}),
                }
            };
            if let Some(error) = result["error"].as_str() && let Some(plan) = &mut desktop.parallel {
                plan.timeline.record(frame_index, desktop.history.len(), &format!("操作错误　{error}"));
            }
            if let Some(socket) = &mut session {
                let scheduling = socket.visual_receipt(&item["call_id"], &item["name"], &result).await?;
                trace.event("omni_tool_response",json!({"call_id":item["call_id"],"tool":item["name"],
                    "ok":result["ok"],"progress_recorded":result["progress_recorded"],
                    "error":result["error"],"scheduling":scheduling}));
            }
            if result["ok"] == false || item["name"] == "next" { break; }
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn observe_change(receipt: &mut Value, current: crate::computer::WindowTarget, scene: &str) {
    let old = &receipt["window"];
    let (Some(pid), Some(id)) = (old["pid"].as_i64(), old["id"].as_i64()) else { return };
    let before = crate::computer::WindowTarget { pid, id };
    if current != before {
        let status = crate::computer::live_vision::previous_window_status(before).unwrap_or("前台窗口已变化");
        receipt["观察变化"] = json!(format!("{status}，前台变为「{scene}」"));
    } else if receipt["操作窗口"] != scene && !scene.is_empty() {
        receipt["观察变化"] = json!(format!("同一窗口标题变为「{scene}」"));
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) enum Applied {
    Done(Value),
    Failed(String),
    Interrupted,
}

impl DirectCall {
    fn new(name: &'static str, args: Value) -> Self {
        Self {
            name, args, executor_pixels: false, goal: String::new(), control: None, hit: None, interrupted: false,
            id: Value::Null, reply: None,
            #[cfg(any(windows, target_os = "macos"))]
            read: None,
            #[cfg(any(windows, target_os = "macos"))]
            source: None,
        }
    }

    pub(crate) fn has_coordinates(&self) -> bool {
        self.args["x"].is_number() || self.args["from_x"].is_number()
    }

    // The executor plans in screenshot pixels. Keep units with the recorded
    // arguments so equal numbers in different spaces are not the same action.
    pub(crate) fn recorded_args(&self) -> Value {
        let mut args = self.args.clone();
        if self.has_coordinates() {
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
            output(&id, &rx.await.unwrap_or_else(|_| json!({"error":"操作已中断，没有执行回执"})))
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) async fn apply(
        &mut self,
        app: &tauri::AppHandle,
        key: &str,
        stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        goal: &str,
        desktop: &mut OmniDesktop<'_>,
        frame: usize,
        observed: Option<crate::computer::WindowTarget>,
    ) -> Result<Applied, String> {
        use crate::live;
        let trace = live::Trace::run(Some(key));
        let started = std::time::Instant::now();
        live::step(app, key, self.name, None);
        let before = desktop.target;
        let origin = before.map(crate::computer::live_vision::window_info);
        trace.record("omni_action", json!({"tool":self.name,"call_id":self.id,
            "target":live::trace::window(desktop.target)}), || json!({"args":self.args}));
        let result = if self.name == "ask" {
            live::ask(app, key, self.args["question"].as_str().unwrap()).await
        } else if self.name == "switch_app" {
            desktop.switch_app(app, key, &self.args, stop).await.map(Some)
        } else if observed != desktop.target && self.has_coordinates() {
            Err("操作对应的窗口已切换，输入未发送".into())
        } else if let Some(v) = live::vision(app) {
            v.input(app, key, stop, desktop, goal, self).await
        } else {
            Err("当前 Live 会话已关闭".into())
        };
        if std::mem::take(&mut self.interrupted) {
            self.hit = None;
            self.control = None;
            return Ok(Applied::Interrupted);
        }
        let (ok, mut text) = self.input_result(result);
        desktop.follow_foreground(app, key);
        if !ok && observed != desktop.target {
            text.push_str(match desktop.target {
                Some(w) if w.is_desktop() => "\n已解除原窗口绑定，当前观察范围为桌面。",
                Some(_) => "\n当前观察范围已切换到新的前台窗口。",
                None => "\n当前没有可操作的外部窗口。",
            });
        }
        let mut value = self.action_receipt(ok, &text);
        if let Some(info) = origin {
            value["window"] = live::trace::window(before);
            value["操作窗口"] = json!(window_label(&info));
        }
        if ok && self.name == "switch_app" && desktop.launch_submitted {
            value["launch_submitted"] = json!(true);
        }
        *desktop.receipt.lock().unwrap() = value.clone();
        desktop.history.push(value.clone());
        if let Some(plan) = &mut desktop.parallel {
            plan.timeline.input(frame, desktop.history.len(), ok);
        }
        trace.record(
            "omni_action_result",
            json!({"tool":self.name,"ok":ok,"call_id":self.id,"target":live::trace::window(desktop.target),
                "duration_ms":started.elapsed().as_millis()}),
            || value.clone(),
        );
        live::step(app, key, self.name, Some(ok));
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(public_receipt(&value));
        }
        if stop.load(std::sync::atomic::Ordering::SeqCst) { return Err("已停止".into()); }
        Ok(if ok { Applied::Done(value) } else { Applied::Failed(text) })
    }

    fn action_receipt(&mut self, ok: bool, text: &str) -> Value {
        let mut value = json!({"tool":self.name,"args":self.recorded_args(),"ok":ok,"result":text});
        if let Some(control) = self.control.take() { value["control"] = control; }
        if ok && let Some(hit) = self.hit.take() { value["落点控件"] = Value::String(hit); }
        value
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
    fn live_credentials_follow_the_session_provider() {
        let google = handshake(&VideoKey { model: Video::Gemini, secret: "google-test".into() }).unwrap();
        assert_eq!(google.uri().host(), Some("generativelanguage.googleapis.com"));
        assert_eq!(google.headers()["x-goog-api-key"], "google-test");
        assert!(!google.headers().contains_key("authorization"));
        let qwen = handshake(&VideoKey { model: Video::Qwen, secret: "qwen-test".into() }).unwrap();
        assert_eq!(qwen.uri().host(), Some("cn-beijing.maas.qianwenaiapi.com"));
        assert_eq!(qwen.headers()["authorization"], "Bearer qwen-test");
        assert!(!qwen.headers().contains_key("x-goog-api-key"));
        assert!(qwen.headers()["authorization"].is_sensitive());
        assert!(google.headers()["x-goog-api-key"].is_sensitive());
    }

    #[test]
    fn gemini_uses_the_live_tools_and_refreshes_voice_context_without_a_second_setup() {
        let mut g = Gemini::default();
        let mut voice = super::super::omni_settings();
        voice["session"]["instructions"] = json!("当前窗口");
        let setup = g.input(&voice).unwrap();
        let declarations = setup["setup"]["tools"][0]["functionDeclarations"].as_array().unwrap();
        let tools = voice["session"]["tools"].as_array().unwrap();
        assert_eq!(declarations.len(), tools.len());
        for (decl, tool) in declarations.iter().zip(tools) {
            assert_eq!(decl["name"], tool["function"]["name"]);
            assert_eq!(decl["parameters"], tool["function"]["parameters"]);
            assert_eq!(decl["behavior"], "NON_BLOCKING");
        }
        let update = g.input(&json!({"type":"session.update","session":{"instructions":"新窗口"}})).unwrap();
        assert_eq!(update, json!({"contextUpdate":{"systemInstruction":{"parts":[{"text":"新窗口"}]}}}));
        let watch = Gemini::setup(&watch_settings("窗口已打开")["session"], false);
        assert!(watch["setup"].get("tools").is_none());
        assert!(watch["setup"].get("inputAudioTranscription").is_none());
    }

    #[test]
    fn gemini_forwards_both_the_transcript_and_the_goal_to_vision() {
        let mut g = Gemini::default();
        g.receive(json!({"voiceActivity":{"type":"ACTIVITY_START"}}));
        g.receive(json!({"serverContent":{"inputTranscription":{"text":"把它"}}}));
        g.receive(json!({"voiceActivity":{"type":"ACTIVITY_END"}}));
        g.receive(json!({"serverContent":{"inputTranscription":{"text":"关掉"}}}));
        g.receive(json!({"toolCall":{"functionCalls":[{"id":"c","name":"click",
            "args":{"name":"关闭","goal":"关闭刚打开的文档，保留编辑器"}}]}}));
        g.receive(json!({"serverContent":{"turnComplete":true}}));
        let mut turn = super::super::OmniTurn::default();
        for event in g.events { turn.receive(&event).unwrap(); }
        let decisions = super::super::omni_output(&turn.response.unwrap()["output"]).0;
        let mut s = crate::live::Session::new(1, "编辑器".into());
        s.queue_turn("mic", turn.transcript.unwrap(), None, decisions);
        s.apply_ready();
        let run = s.poll().unwrap();
        assert_eq!(run.direct[0].recorded_args(), json!({"name":"关闭"}));
        let state = json!({(GOAL):run.goal,"用户原话（时间正序）":s.dialogue.user_history});
        let setup = Gemini::setup(&local_settings(&state)["session"], false);
        let instruction = setup["setup"]["systemInstruction"]["parts"][0]["text"].as_str().unwrap();
        assert!(instruction.contains("「把它关掉」\n本轮目标（模型理解）　关闭刚打开的文档，保留编辑器"));
        assert!(!setup.to_string().contains("update_tasks"));
    }

    #[test]
    fn gemini_keeps_voice_turns_separate_and_routes_delayed_receipts_to_their_calls() {
        let mut g = Gemini::default();
        g.receive(json!({"voiceActivity":{"type":"ACTIVITY_START"}}));
        g.receive(json!({"serverContent":{"inputTranscription":{"text":"向上"}}}));
        g.receive(json!({"voiceActivity":{"type":"ACTIVITY_END"}}));
        g.receive(json!({"serverContent":{"inputTranscription":{"text":"滚两格"}}}));
        g.receive(json!({"toolCall":{"functionCalls":[{"id":"a","name":"scroll","args":{"direction":"up","amount":2}}]}}));
        g.receive(json!({"serverContent":{"turnComplete":true},"usageMetadata":{"promptTokensDetails":[
            {"modality":"AUDIO","tokenCount":22},{"modality":"IMAGE","tokenCount":255}
        ]}}));
        let mut turn = super::super::OmniTurn::default();
        let mut done = false;
        for event in g.events.drain(..) { done = turn.receive(&event).unwrap(); }
        assert!(done);
        assert_eq!(turn.transcript.as_deref(), Some("向上滚两格"));
        let response = turn.response.unwrap();
        assert_eq!(response["usage"]["input_tokens_details"]["video_tokens"], 255);
        let action = direct_call(&response["output"][0]).unwrap().unwrap();
        assert_eq!(action.args, json!({"direction":"up","amount":2}));
        g.receive(json!({"voiceActivity":{"type":"ACTIVITY_START"}}));
        let result = json!({"ok":false,"result":"窗口已变化"});
        let receipt = g.input(&output(&action.id, &result)).unwrap();
        assert_eq!(receipt["toolResponse"]["functionResponses"][0],
            json!({"id":"a","name":"scroll","response":result,"scheduling":"SILENT"}));
        assert!(g.transcript.is_empty());
        g.receive(json!({"serverContent":{"outputTranscription":{"text":"尚未说完"}}}));
        g.receive(json!({"serverContent":{"interrupted":true}}));
        assert_eq!(g.events.back().unwrap()["response"]["status"], "cancelled");
        assert!(g.reply.is_empty());
    }

    #[tokio::test]
    async fn ending_direct_work_cancels_an_unused_visual_handshake() {
        let token = VideoKey { model: Video::Qwen, secret: String::new() };
        let connection = VisualConnection { token: &token, task: tokio::spawn(std::future::pending()) };
        let handshake = connection.task.abort_handle();
        drop(connection);
        tokio::task::yield_now().await;
        assert!(handshake.is_finished());
    }

    async fn visual_pair(google: bool) -> (Socket, WebSocketStream<tokio::net::TcpStream>) {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let ws = WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(client), Role::Client, None).await;
        let api = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        (Socket { ws, isolated: false, items: Vec::new(), gemini: google.then(Gemini::default), visual_context: None, frame_id: None, frame_notices: String::new() }, api)
    }

    async fn read_event(api: &mut WebSocketStream<tokio::net::TcpStream>) -> Value {
        use futures_util::StreamExt;
        let msg = api.next().await.unwrap().unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn microphone_frames_follow_fresh_audio_without_a_manual_commit() {
        let (mut socket, mut api) = visual_pair(false).await;
        for (audio, frame) in [("first", "before"), ("second", "after")] {
            let packet = json!({"type":"input_audio_buffer.append","audio":audio});
            socket.send_audio_frame(&packet, frame).await.unwrap();
            assert_eq!(read_event(&mut api).await, packet);
            assert_eq!(read_event(&mut api).await, json!({"type":"input_image_buffer.append","image":frame}));
        }
    }

    #[tokio::test]
    async fn rejected_vad_frame_keeps_the_mic_open_and_other_errors_visible() {
        use futures_util::SinkExt;
        let (mut socket, mut api) = visual_pair(false).await;
        let rejected = json!({"type":"error","error":{"type":"invalid_request_error",
            "message":"Error append image before append audio."}});
        let next = json!({"type":"input_audio_buffer.speech_started","item_id":"next"});
        let other = json!({"type":"error","error":{"type":"invalid_request_error","message":"Invalid session"}});
        for event in [&rejected, &next, &other, &rejected] {
            api.send(Message::Text(event.to_string())).await.unwrap();
        }
        let log = crate::live::Trace::default();
        assert_eq!(socket.microphone_event(log, "mic").await.unwrap(), next);
        assert_eq!(socket.microphone_event(log, "mic").await.unwrap(), other);
        assert_eq!(socket.next().await.unwrap(), rejected);
    }

    #[tokio::test]
    async fn operator_stream_cancels_on_third_action_while_second_waits_in_queue() {
        use futures_util::SinkExt;
        let (socket, mut api) = visual_pair(false).await;
        let mut stream = socket.actions("finish", |response| assert_eq!(response["status"], "action_limit"));
        let delta = |s: &str| Message::Text(json!({"type":"response.text.delta","delta":s}).to_string());
        api.send(delta("click 130 456\npress_")).await.unwrap();
        let Some(Command::Step(first)) = stream.next().await.unwrap() else { panic!() };
        assert_eq!(first.args, json!({"x":130,"y":456}));
        api.send(delta("key a\nclick 467 678\npress_key b\nclick 111 333\npress_key")).await.unwrap();
        let cancel = tokio::time::timeout(std::time::Duration::from_secs(2), read_event(&mut api)).await.unwrap();
        assert_eq!(cancel["type"], "response.cancel");
        for expected in ["press_key", "click"] {
            let Some(Command::Step(step)) = stream.next().await.unwrap() else { panic!() };
            assert_eq!(step.name, expected);
        }
        api.send(delta("\nclick 12 34\n")).await.unwrap();
        api.send(Message::Text(json!({"type":"response.done","response":{"status":"cancelled"}}).to_string())).await.unwrap();
        assert!(stream.next().await.unwrap().is_none());
        assert!(stream.socket.is_some());
    }

    #[tokio::test]
    async fn next_cuts_the_stream_without_a_newline_and_discards_the_tail() {
        use futures_util::SinkExt;
        for (prefix, tail) in [("", ""), ("click 30 70 ", ""), ("click 30 70\n", "\nclick 40 80\nbad")] {
            let (mut socket, mut api) = visual_pair(false).await;
            socket.isolate();
            let mut stream = socket.actions("finish", move |response| {
                assert_eq!(response["status"], "next_turn");
                assert_eq!(message_text(&response["output"]), format!("{prefix}next"));
            });
            for delta in [format!("{prefix}ne"), format!("xt{tail}")] {
                api.send(Message::Text(json!({"type":"response.text.delta","delta":delta}).to_string())).await.unwrap();
            }
            let cancel = tokio::time::timeout(std::time::Duration::from_secs(2), read_event(&mut api)).await.unwrap();
            assert_eq!(cancel["type"], "response.cancel");
            if !prefix.is_empty() { assert!(matches!(stream.next().await, Ok(Some(Command::Step(_))))); }
            assert!(matches!(stream.next().await, Ok(Some(Command::Next))));
            for event in [
                json!({"type":"conversation.item.created","item":{"id":"old"}}),
                json!({"type":"response.text.delta","delta":"\nclick 40 80\n"}),
                json!({"type":"response.done","response":{"status":"completed"}}),
            ] {
                api.send(Message::Text(event.to_string())).await.unwrap();
            }
            assert!(stream.next().await.unwrap().is_none());
            let mut socket = stream.socket.take().unwrap();
            socket.manual_turn(&visual_settings("新画面".into(), Value::Null), Some("new"), None).await.unwrap();
            assert_eq!(read_event(&mut api).await, json!({"type":"conversation.item.delete","item_id":"old"}));
            assert_eq!(read_event(&mut api).await["type"], "session.update");
        }
    }

    #[tokio::test]
    async fn operator_keeps_the_valid_prefix_and_reports_a_broken_tail_on_the_next_frame() {
        use futures_util::SinkExt;
        let (socket, mut api) = visual_pair(false).await;
        let mut stream = socket.actions("finish", |response| assert_eq!(response["status"], "parse_error"));
        for event in [
            json!({"type":"response.text.delta","delta":"click 27 84\npress_key"}),
            json!({"type":"response.text.done","text":"click 27 84\npress_key"}),
            json!({"type":"response.done","response":{"status":"completed"}}),
        ] {
            api.send(Message::Text(event.to_string())).await.unwrap();
        }
        assert!(matches!(stream.next().await, Ok(Some(Command::Step(_)))));
        assert!(stream.next().await.unwrap().is_none());
        let mut socket = stream.socket.take().unwrap();
        let settings = visual_settings("最新画面".into(), Value::Null);
        socket.update_visual(&settings).await.unwrap();
        let prompt = read_event(&mut api).await;
        let text = prompt["session"]["instructions"].as_str().unwrap();
        assert!(text.contains("上轮指令解析错误") && !text.contains("click 27 84"));
        let mut stream = socket.actions("finish", |_| {});
        let event = json!({"type":"response.done","response":{"status":"completed",
            "output":[{"type":"message","content":[{"text":"next"}]}]}});
        api.send(Message::Text(event.to_string())).await.unwrap();
        assert!(matches!(stream.next().await, Ok(Some(Command::Next))));
        assert!(stream.next().await.unwrap().is_none());
        assert!(stream.socket.as_ref().unwrap().frame_notices.is_empty());
    }

    #[tokio::test]
    async fn prose_is_not_an_action_or_a_decision_to_start_or_finish() {
        use futures_util::SinkExt;
        for end in ["ignore", "finish"] {
            let (socket, mut api) = visual_pair(false).await;
            let mut stream = socket.actions(end, |response| assert_eq!(response["status"], "parse_error"));
            let event = json!({"type":"response.done","response":{"status":"completed",
                "output":[{"type":"message","content":[{"text":"正在加载。"}]}]}});
            api.send(Message::Text(event.to_string())).await.unwrap();
            if end == "ignore" {
                assert!(stream.next().await.is_err());
            } else {
                assert!(stream.next().await.unwrap().is_none());
                assert!(stream.socket.as_ref().unwrap().frame_notices.contains("未知操作指令"));
            }
        }
    }

    #[tokio::test]
    async fn superseded_clicks_cannot_enter_the_active_stream_or_the_next_turn() {
        use futures_util::SinkExt;
        let token = VideoKey { model: Video::Qwen, secret: String::new() };
        let (mut old, mut old_api) = visual_pair(false).await;
        old.isolate();
        let (current, mut api) = visual_pair(false).await;
        let mut spare = old.actions("finish", |_| {}).drain(&token);
        let mut active = current.actions("finish", |_| {});
        let send = |v: Value| Message::Text(v.to_string());
        let click = |x| send(json!({"type":"response.text.delta","delta":format!("click {x} 300\n")}));
        let done = || send(json!({"type":"response.done","response":{"status":"completed"}}));

        // The replacement can act before the first socket has answered.
        api.send(click(200)).await.unwrap();
        let Some(Command::Step(step)) = active.next().await.unwrap() else { panic!() };
        assert_eq!(step.args["x"], 200);
        old_api.send(send(json!({"type":"conversation.item.created","item":{"id":"obsolete"}}))).await.unwrap();
        old_api.send(click(100)).await.unwrap();
        old_api.send(done()).await.unwrap();
        api.send(done()).await.unwrap();
        assert!(active.next().await.unwrap().is_none());

        let mut reused = spare.ready().await.unwrap();
        reused.visual(&visual_settings("当前画面".into(), Value::Null), "new").await.unwrap();
        assert_eq!(read_event(&mut old_api).await, json!({"type":"conversation.item.delete","item_id":"obsolete"}));
        let mut next = reused.actions("finish", |_| {});
        old_api.send(click(400)).await.unwrap();
        old_api.send(done()).await.unwrap();
        let Some(Command::Step(step)) = next.next().await.unwrap() else { panic!() };
        assert_eq!(step.args["x"], 400);
        assert!(next.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_second_handoff_can_pass_a_slow_replacement_without_replaying_it() {
        use futures_util::SinkExt;
        let token = VideoKey { model: Video::Qwen, secret: String::new() };
        let (first, mut api) = visual_pair(false).await;
        let (second, mut slow_api) = visual_pair(false).await;
        let mut spare = first.actions("finish", |_| {}).drain(&token);
        let slow = second.actions("finish", |_| {});
        let done = || Message::Text(json!({"type":"response.done","response":{"status":"completed"}}).to_string());
        let click = |x| Message::Text(json!({"type":"response.text.delta","delta":format!("click {x} 300\n")}).to_string());

        // Both sockets are in flight. Checking availability must not consume either.
        assert!(spare.try_ready().is_none());
        api.send(click(100)).await.unwrap();
        api.send(done()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !spare.task.is_finished() { tokio::task::yield_now().await; }
        }).await.unwrap();

        // The first socket can take a new view while the second is still thinking.
        let mut current = spare.try_ready().unwrap().unwrap().actions("finish", |_| {});
        let mut draining = slow.drain(&token);
        assert!(draining.try_ready().is_none());
        slow_api.send(click(200)).await.unwrap();
        slow_api.send(done()).await.unwrap();
        api.send(click(300)).await.unwrap();
        api.send(done()).await.unwrap();
        let Some(Command::Step(step)) = current.next().await.unwrap() else { panic!() };
        assert_eq!(step.args["x"], 300);
        assert!(current.next().await.unwrap().is_none());
        draining.ready().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_an_interrupted_operator_stops_the_reader() {
        use futures_util::StreamExt;
        let (socket, mut api) = visual_pair(false).await;
        let reader = socket.actions("finish", |_| panic!("interrupted turn completed"));
        tokio::task::yield_now().await;
        drop(reader);
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), api.next()).await.unwrap();
        assert!(!matches!(closed, Some(Ok(Message::Text(_)))));
    }

    #[tokio::test]
    async fn first_turn_reuses_socket_without_replaying_final_text() {
        use futures_util::SinkExt;
        let (mut socket, mut api) = visual_pair(false).await;
        socket.isolate();
        let mut stream = socket.actions("ignore", |_| {});
        let text = "click 130 456\npress_key a";
        for event in [
            json!({"type":"conversation.item.created","item":{"id":"first"}}),
            json!({"type":"response.text.delta","delta":text}),
            json!({"type":"response.text.done","text":text}),
            json!({"type":"response.done","response":{"status":"completed",
                "output":[{"type":"message","content":[{"text":text}]}]}}),
        ] {
            api.send(Message::Text(event.to_string())).await.unwrap();
        }
        for expected in ["click", "press_key"] {
            let Some(Command::Step(step)) = stream.next().await.unwrap() else { panic!() };
            assert_eq!(step.name, expected);
        }
        assert!(stream.next().await.unwrap().is_none());
        assert_eq!(stream.socket.as_ref().unwrap().items, ["first"]);
    }

    #[test]
    fn qwen_repeat_cuts_the_queued_tail_without_leaving_a_resumable_plan() {
        let mut plan = DirectPlan::default();
        let steps = Lines::default().feed(&json!({
            "type":"response.text.delta","delta":"click 967 40\nclick 967 40\npress_key F5\n"
        }), "finish").unwrap();
        for command in steps {
            let Command::Step(call) = command else { panic!() };
            plan.calls.push_back(call);
        }
        assert_eq!(plan.calls.len(), 3);
        let first = plan.next_call(true).unwrap();
        assert_eq!(first.name, "click");
        plan.previous = Some((first.name, first.args));
        assert!(plan.next_call(true).is_none());
        assert!(plan.calls.is_empty());
        let mut state = json!({});
        plan.review(&mut state);
        assert!(state.get("未发送步骤").is_none());
        assert!(super::super::duo::working_settings(&state, "查看活动").to_string().contains("已截断"));
        let mut next = json!({});
        plan.review(&mut next);
        assert!(next.get("重复操作已截断").is_none());
    }

    #[test]
    fn qwen_allows_the_same_action_after_one_truncated_turn() {
        let mut plan = DirectPlan::default();
        for allowed in [true, false, true, false] {
            plan.calls.push_back(DirectCall::new("press_key", json!({"key":"F5"})));
            let call = plan.next_call(true);
            assert_eq!(call.is_some(), allowed);
            if let Some(call) = call { plan.previous = Some((call.name, call.args)); }
            let mut state = json!({});
            plan.review(&mut state);
            assert_eq!(state["重复操作已截断"] == true, !allowed);
        }
    }

    #[test]
    fn qwen_checks_exact_actions_across_frames_and_leaves_other_inputs_alone() {
        let mut plan = DirectPlan::default();
        for (name, args) in [
            ("press_key", json!({"key":"F5"})),
            ("press_key", json!({"key":"F1"})),
            ("click", json!({"x":967,"y":40})),
            ("click", json!({"x":967,"y":41})),
            ("double_click", json!({"x":967,"y":41})),
        ] {
            plan.calls.push_back(DirectCall::new(name, args.clone()));
            let first = plan.next_call(true).unwrap();
            plan.previous = Some((first.name, first.args));
            plan.calls.push_back(DirectCall::new(name, args));
            assert!(plan.next_call(false).is_some());
        }
    }

    #[tokio::test]
    async fn resumeplan_is_added_and_removed_on_the_same_operator_socket() {
        let (mut socket, mut api) = visual_pair(false).await;
        let mut pending = DirectPlan::default();
        for interrupted in [false, true, false] {
            let mut state = json!({"当前用户原话":"用蜡笔画"});
            if interrupted {
                pending.calls.push_back(DirectCall::new("click", json!({"name":"三角形"})));
                state[ADVICE] = json!({"发起分析时已有的操作记录数":0,"消息":"当前是形状工具栏"});
            }
            pending.review(&mut state);
            let settings = super::super::duo::working_settings(&state, "画小孩");
            assert!(socket.update_visual(&settings).await.unwrap());
            let sent = read_event(&mut api).await;
            let prompt = sent["session"]["instructions"].as_str().unwrap();
            assert_eq!(prompt.contains("\nresumeplan　"), interrupted);
            assert_eq!(prompt.contains("三角形"), interrupted);
            assert_eq!(prompt.contains("当前是形状工具栏"), interrupted);
            assert!(prompt.contains("用蜡笔画"));
            pending.calls.clear();
        }
    }

    #[tokio::test]
    async fn continuing_keyboard_task_replaces_ignore_with_finish_on_the_same_socket() {
        let (mut socket, mut api) = visual_pair(false).await;
        let idle = super::super::duo::first_settings(&json!({}), "");
        assert!(idle["session"]["instructions"].as_str().unwrap().contains("\nignore　"));
        socket.manual_turn(&idle, None, Some("切回画图")).await.unwrap();
        assert_eq!(read_event(&mut api).await, idle);
        assert_eq!(read_event(&mut api).await["type"], "conversation.item.create");
        assert_eq!(read_event(&mut api).await["type"], "response.create");
        let token = VideoKey { model: Video::Qwen, secret: String::new() };
        let mut connection = continuing(&token, socket);
        let mut socket = (&mut connection.task).await.unwrap().unwrap();
        let working = super::super::duo::working_settings(&json!({}), "切回画图");
        socket.update_visual(&working).await.unwrap();
        let sent = read_event(&mut api).await;
        let prompt = sent["session"]["instructions"].as_str().unwrap();
        assert!(prompt.contains("\nfinish　"));
        assert!(!prompt.contains("\nignore　"));
    }

    #[tokio::test]
    async fn operator_reuses_socket_without_native_reasoning_or_audio() {
        use futures_util::SinkExt;
        let (mut socket, mut api) = visual_pair(false).await;
        socket.isolate();
        for (id,role) in [("audio","user"),("reasoning","assistant"),("call","assistant")] {
            let event = json!({"type":"conversation.item.created","item":{"id":id,"role":role}});
            api.send(Message::Text(event.to_string())).await.unwrap();
        }
        api.send(Message::Text(json!({"type":"response.done","response":{"status":"completed"}}).to_string())).await.unwrap();
        socket.visual_response().await.unwrap();
        socket.manual_turn(&visual_settings("操作原文".into(),json!([])),None,Some("当前画面")).await.unwrap();
        for id in ["audio","reasoning","call"] {
            assert_eq!(read_event(&mut api).await,json!({"type":"conversation.item.delete","item_id":id}));
        }
        assert_eq!(read_event(&mut api).await["type"],"session.update");
        assert_eq!(read_event(&mut api).await["item"]["content"][0]["text"],"当前画面");
        assert_eq!(read_event(&mut api).await["type"],"response.create");
    }

    #[tokio::test]
    async fn keyboard_turn_sends_a_user_message_with_the_voice_tools() {
        use futures_util::SinkExt;
        let text = "打开应用\n继续上一项工作";
        let settings = super::super::keyboard_settings(&json!({"foreground":"桌面"}));
        assert_eq!(settings["session"]["tools"], super::super::omni_settings()["session"]["tools"]);
        assert!(settings["session"]["turn_detection"].is_null());
        for google in [false, true] {
            for frame in [None, Some("jpeg")] {
                let (mut socket, mut api) = visual_pair(google).await;
                if google {
                    api.send(Message::Text(json!({"setupComplete":{}}).to_string())).await.unwrap();
                }
                socket.manual_turn(&settings, frame, Some(text)).await.unwrap();
                let setup = read_event(&mut api).await;
                assert!(!setup.to_string().contains("继续上一项工作"));
                if google {
                    let input = read_event(&mut api).await;
                    let turn = &input["clientContent"]["turns"][0];
                    assert_eq!(turn["role"], "user");
                    assert_eq!(turn["parts"][usize::from(frame.is_some())]["text"], text);
                    if frame.is_some() { assert_eq!(turn["parts"][0]["inlineData"]["data"], "jpeg"); }
                    assert_eq!(input["clientContent"]["turnComplete"], true);
                } else {
                    if frame.is_some() {
                        assert_eq!(read_event(&mut api).await["type"], "input_audio_buffer.append");
                        assert_eq!(read_event(&mut api).await["image"], "jpeg");
                        assert_eq!(read_event(&mut api).await["type"], "input_audio_buffer.commit");
                    }
                    let input = read_event(&mut api).await;
                    assert_eq!(input["item"]["role"], "user");
                    assert_eq!(input["item"]["content"][0], json!({"type":"input_text","text":text}));
                    assert_eq!(read_event(&mut api).await["type"], "response.create");
                }
            }
        }
    }

    #[tokio::test]
    async fn both_visual_sessions_update_advice_and_return_receipts_without_triggering_another_turn() {
        use futures_util::SinkExt;
        for google in [false, true] {
            let (mut socket, mut api) = visual_pair(google).await;
            let mut state = visual_state("继续当前任务", &[], &Value::Null, None);
            let first = local_settings(&state);
            if google {
                api.send(Message::Text(json!({"setupComplete":{}}).to_string())).await.unwrap();
            }
            assert!(socket.update_visual(&first).await.unwrap());
            let setup = read_event(&mut api).await;
            assert_eq!(setup, if google { Gemini::setup(&first["session"], false) } else { first.clone() });
            assert!(!socket.update_visual(&first).await.unwrap());
            if let Some(g) = &mut socket.gemini {
                g.receive(json!({"toolCall":{"functionCalls":[{
                    "id":"a","name":"report","args":{"ask_executor":"当前目标在哪里"}
                }]}}));
            }
            state[ADVICE] = json!({"消息":"目标已移动","发起分析时已有的操作记录数":0});
            let changed = local_settings(&state);
            assert!(socket.update_visual(&changed).await.unwrap());
            let update = read_event(&mut api).await;
            let instruction = &changed["session"]["instructions"];
            assert!(instruction.as_str().unwrap().contains("目标已移动"));
            assert_eq!(update, if google { Gemini::context_update(instruction) } else {
                json!({"type":"session.update","session":{"instructions":instruction}})
            });
            if let Some(g) = &mut socket.gemini {
                g.receive(json!({"serverContent":{"turnComplete":true}}));
                let output = socket.visual_response().await.unwrap()["output"].take();
                assert_eq!(output[0]["call_id"], "a");
                assert_eq!(output.as_array().unwrap().len(), 1);
            }
            let failed = json!({"error":"缺少按键"});
            let route = socket.visual_receipt(&json!("a"), &json!("report"), &failed).await.unwrap();
            if google {
                assert_eq!(route, "SILENT");
                assert_eq!(read_event(&mut api).await, Gemini::receipt(&json!("a"), &json!("report"), &failed));
            } else {
                assert_eq!(route, "NEXT_FRAME");
                assert!(socket.update_visual(&changed).await.unwrap());
                let event = read_event(&mut api).await;
                assert_eq!(event["type"], "session.update");
                let text = event["session"]["instructions"].as_str().unwrap();
                assert!(text.contains("目标已移动") && text.contains("缺少按键"));
            }
        }
    }

    #[tokio::test]
    async fn qwen_replaces_only_the_old_visual_frame_and_keeps_the_click_receipt() {
        use futures_util::SinkExt;
        let (mut socket, mut api) = visual_pair(false).await;
        let mut history = Vec::new();
        let receipt = json!({"tool":"click","args":{"name":"菜单"},"ok":true,"落点控件":"按钮「菜单」"});
        for i in 0..12 {
            let settings = local_settings(&visual_state("打开菜单", &history, &Value::Null, None));
            let jpeg = format!("frame-{i}");
            socket.visual(&settings, &jpeg).await.unwrap();
            if i == 0 {
                assert_eq!(read_event(&mut api).await, settings);
            } else {
                assert_eq!(read_event(&mut api).await, json!({"type":"conversation.item.delete","item_id":format!("image-{}",i-1)}));
                let update = read_event(&mut api).await;
                assert_eq!(update["type"], "session.update");
                let context = update["session"]["instructions"].as_str().unwrap();
                assert_eq!(context.matches("实际落点 按钮「菜单」").count(), i);
            }
            use base64::{Engine, engine::general_purpose::STANDARD};
            assert_eq!(read_event(&mut api).await, json!({"type":"input_audio_buffer.append","audio":STANDARD.encode([0u8;3200])}));
            assert_eq!(read_event(&mut api).await["image"], jpeg);
            assert_eq!(read_event(&mut api).await["type"], "input_audio_buffer.commit");
            assert_eq!(read_event(&mut api).await["type"], "response.create");
            for event in [
                json!({"type":"conversation.item.created","item":{"id":format!("image-{i}"),"role":"user"}}),
                json!({"type":"conversation.item.created","item":{"id":"call","type":"function_call"}}),
                json!({"type":"response.done","response":{"status":"completed"}}),
            ] { api.send(Message::Text(event.to_string())).await.unwrap(); }
            assert_eq!(socket.visual_response().await.unwrap()["status"], "completed");
            socket.visual_receipt(&json!(i), &json!("click"), &public_receipt(&receipt)).await.unwrap();
            history.push(receipt.clone());
        }
    }

    #[test]
    fn gemini_receives_each_point_in_call_order_even_when_the_label_repeats() {
        let mut history = vec![];
        for (id, hit) in ["按钮「上页」", "按钮「上页」", "按钮「下页」"].into_iter().enumerate() {
            let mut call = DirectCall::new("click", json!({"x":500,"y":400}));
            call.hit = Some(hit.into());
            let receipt = call.action_receipt(true, "已发送");
            assert!(receipt.get("control").is_none());
            let reply = Gemini::receipt(&json!(id), &json!("click"), &public_receipt(&receipt));
            let sent = &reply["toolResponse"]["functionResponses"][0];
            assert_eq!(sent["id"], id);
            assert_eq!(sent["response"], json!({"ok":true,"result":format!("输入已发送，实际落点 {hit}")}));
            history.push(receipt);
        }
        let state = visual_state("翻页", &history, history.last().unwrap(), None);
        let inputs = state["输入记录（时间正序）"].as_array().unwrap();
        assert_eq!(inputs, &history);
        assert_eq!(state["上次操作回执"]["落点控件"], "按钮「下页」");
    }

    #[test]
    fn visual_prompt_shows_the_missed_target_and_advice_once_without_driver_or_planning_data() {
        let mut click = DirectCall::new("click", json!({"name":"Get started"}));
        click.control = Some(json!({"label":"Get started","role":"链接","pid":42,"window":17,
            "frame":[100,200,300,400],"ocr_line":"整行候选文字"}));
        click.hit = Some("链接「New app」".into());
        let receipt = click.action_receipt(true, "底层输入结果");
        let goal = "打开引导页";
        let mut state = visual_state(goal, std::slice::from_ref(&receipt), &receipt, Some(1));
        state["当前前台窗口"] = json!({"app":"浏览器","title":"工作台","window_id":17});
        state["用户原话（时间正序）"] = json!([{"text":"保留当前页面","source":"语音输入"}]);
        state[ADVICE] = json!({"消息":"入口在左上角","发起分析时已有的操作记录数":1,"请求发起距今毫秒":4000});
        let setup = Gemini::setup(&local_settings(&state)["session"], false);
        let text = setup["setup"]["systemInstruction"]["parts"][0]["text"].as_str().unwrap();
        for fact in [goal, "保留当前页面", "浏览器 工作台", "Get started", "实际落点 链接「New app」",
            "完成复核（第 1 步后）　任务未完成", "依据第 1 步后的画面", "入口在左上角"] {
            assert_eq!(text.matches(fact).count(), 1, "{text}");
        }
        for hidden in ["tool", "args", "control", "frame", "window_id", "pid", "整行候选文字",
            "底层输入结果", "毫秒", "接手", "decide_execution", "预写"] {
            assert!(!text.contains(hidden), "{text}");
        }
        assert_eq!(state["输入记录（时间正序）"][0], receipt);
        assert_eq!(task_state(goal, &[receipt])["输入记录（时间正序）"][0]["所在行"], "整行候选文字");
    }

    #[test]
    fn compact_results_keep_errors_and_distinguish_match_from_hit() {
        let mut r = json!({"tool":"click","args":{"name":"打开"},"ok":true,
            "control":{"role":"按钮","label":"打开方式"},
            "落点控件":"按钮「更多」"});
        assert_eq!(result_text(&r), "输入已发送，匹配 打开方式，实际落点 按钮「更多」");
        r["control"] = json!({"role":"图册区域","label":"图册第3格"});
        assert_eq!(result_text(&r), "输入已发送，实际落点 按钮「更多」");
        let error = json!({"tool":"switch_app","args":{"app_name":"编辑器"},"ok":true,
            "launch_submitted":true,"result":"已提交启动请求。窗口不可用"});
        assert!(action_line(&error).contains("窗口不可用"));
        let previous = json!({"app":"浏览器","tool":"click","ok":false,"result":"窗口已关闭"});
        assert_eq!(action_line(&previous), "浏览器　操作失败，窗口已关闭");
    }

    #[test]
    fn click_receipt_distinguishes_a_match_from_the_point_and_omits_unsent_hits() {
        let mut call = DirectCall::new("click", json!({"name":"打开"}));
        call.control = Some(json!({"label":"打开"}));
        call.hit = Some("按钮「取消」".into());
        let state = task_state("打开", &[call.action_receipt(true, "已发送")]);
        let entry = &state["输入记录（时间正序）"][0];
        assert_eq!(entry["匹配目标"], "打开");
        assert_eq!(entry["落点控件"], "按钮「取消」");
        assert!(entry.get("实际目标").is_none());
        call.hit = Some("按钮「取消」".into());
        assert!(call.action_receipt(false, "未发送").get("落点控件").is_none());
    }

    #[test]
    fn gemini_keeps_usage_with_its_visual_turn() {
        let mut g = Gemini::default();
        g.receive(json!({"usageMetadata":{"promptTokensDetails":[{"modality":"IMAGE","tokenCount":1080}]}}));
        g.receive(json!({"serverContent":{"turnComplete":true}}));
        assert_eq!(g.events.pop_front().unwrap()["response"]["usage"]["input_tokens_details"]["video_tokens"], 1080);
        g.receive(json!({"serverContent":{"turnComplete":true}}));
        assert!(g.events.pop_front().unwrap()["response"]["usage"].is_null());
    }

    #[test]
    fn gemini_visual_turn_returns_the_full_report_only_after_the_turn_ends() {
        let mut g = Gemini::default();
        for text in ["已经","完成"] {
            g.receive(json!({"serverContent":{"outputTranscription":{"text":text}}}));
        }
        assert!(g.events.is_empty());
        g.receive(json!({"serverContent":{"turnComplete":true}}));
        assert_eq!(final_message(&g.events.pop_front().unwrap()["response"]["output"]).as_deref(), Some("已经完成"));
    }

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
        let state = visual_state("点击标题", std::slice::from_ref(&failed), &failed, None);
        assert_eq!(state["上次操作回执"], failed);
        let entry = &state["输入记录（时间正序）"][0];
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["control"]["label"], "标题");
        assert!(visual_context(&state).contains("窗口切换，未发送"));
        assert!(entry.get("实际目标").is_none());
    }

    #[test]
    fn current_typed_request_stays_visible_even_when_it_matches_the_goal() {
        let turns = [
            json!({"source":"键盘输入","text":"打开 Chrome"}),
            json!({"source":"键盘输入","text":"打开 Edge"}),
        ];
        assert_eq!(user_lines(&turns, "打开 Edge"), [
            "用户原话（此前，键盘输入）「打开 Chrome」",
            "用户原话（本轮，键盘输入）「打开 Edge」",
        ]);
    }

    #[test]
    fn visual_turns_and_review_keep_the_users_words_and_resolved_goal() {
        let service = crate::live::Service::default();
        let mut s = crate::live::Session::new(1, "编辑器".into());
        let output = json!([{"type":"function_call","name":"click","arguments":r#"{"name":"下一页","goal":"略过封面，逐页查看标记"}"#}]);
        let turns = ["逐页查看标记", "略过封面", "继续"];
        let mut previous = None;
        for text in turns {
            s.queue_turn("mic", text.into(), None, super::super::omni_output(&output).0);
            s.apply_ready();
            if let Some(run) = previous { s.finish(run, Err("已中断".into())); }
            previous = s.poll();
        }
        let run = previous.unwrap();
        assert_eq!(run.goal, "略过封面，逐页查看标记");
        let later = json!([{"type":"message","content":[{"text":"还在进行中。"}]}]);
        s.queue_turn("mic", "进度怎么样了".into(), None, super::super::omni_output(&later).0);
        s.apply_ready();
        service.0.lock().unwrap().session = Some(s);
        let mut state = visual_state(&run.goal, &[], &Value::Null, None);
        add_user_context(&service, &run.key, &mut state);
        for (i, text) in turns.iter().enumerate() {
            assert_eq!(state["用户原话（时间正序）"][i]["text"], *text);
        }
        let settings = local_settings(&state);
        let prompt = settings["session"]["instructions"].as_str().unwrap();
        assert!(prompt.contains("「继续」\n本轮目标（模型理解）　略过封面，逐页查看标记"));
        assert!(prompt.contains("用户原话（本轮") && prompt.contains("用户原话（此前"));
        assert!(!prompt.contains("进度怎么样了"));
        assert!(!prompt.contains("备忘"));
        let mut review = task_state(&run.goal, &[]);
        add_user_context(&service, &run.key, &mut review);
        let payload = completion_state(review, "已翻页", Ok("jpeg".into()));
        let review: Value = serde_json::from_str(payload[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(review["用户原话（时间正序）"], state["用户原话（时间正序）"]);
        assert_eq!(review["本轮目标（模型理解）"], run.goal);
    }

    #[test]
    fn completion_keeps_the_gallery_match_separate_from_the_actual_hit() {
        let mut receipt = json!({"tool":"click","args":{"name":"目录"},"ok":true,
            "control":{"role":"图册区域","label":"图册第7格"}});
        for hit in [None, Some("按钮「返回」")] {
            if let Some(name) = hit { receipt["落点控件"] = json!(name); }
            let state = task_state("选择目录", std::slice::from_ref(&receipt));
            let payload = completion_state(state, "已选择", Ok("jpeg".into()));
            let review: Value = serde_json::from_str(payload[0]["text"].as_str().unwrap()).unwrap();
            let input = &review["输入记录（时间正序）"][0];
            assert_eq!(input["匹配目标"], "图册第7格");
            assert!(input.get("图册中心控件").is_none());
            assert_eq!(input["落点控件"].as_str(), hit);
            assert!(input.get("实际目标").is_none());
        }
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
    fn visual_turns_include_the_latest_receipt_and_all_previous_actions() {
        let mut history = Vec::new();
        let goal = "依次记录每一步";
        for n in 1..=12 {
            let receipt = json!({"tool":"type_text","args":{"text":n.to_string()},"result":"已发送","ok":true,
                "control":{"label":"输入框","code":n}});
            history.push(receipt.clone());
            let state = visual_state(goal, &history, &receipt, Some(1));
            assert_eq!(state[GOAL], goal);
            assert_eq!(state["上次操作回执"], receipt);
            assert_eq!(state[REVIEW], json!({"结果":"未完成","复核时的操作记录数":1}));
            assert!(state.get("上次进度报告").is_none());
            assert_eq!(state["当前操作记录数"], n);
            let steps = state["输入记录（时间正序）"].as_array().unwrap();
            assert_eq!(steps.len(), n);
            assert_eq!(steps[0]["args"]["text"], "1");
            assert_eq!(steps[n - 1]["args"], receipt["args"]);
            let text = visual_context(&state);
            assert_eq!(text.matches("输入已发送").count(), n);
            assert!(text.contains("完成复核（第 1 步后）　任务未完成"));
        }
        let state = visual_state(goal, &[], &history[0], None);
        assert_eq!(state["上次操作回执"], history[0]);
        assert!(state.get(REVIEW).is_none());
    }

    #[test]
    fn visual_turn_carries_a_submitted_launch_and_reports_missing_name_lists() {
        let receipt = json!({"tool":"switch_app","args":{"app_name":"编辑器"},"ok":true,
            "result":"已向系统提交「编辑器」启动请求。","launch_submitted":true});
        let mut state = visual_state("打开编辑器", std::slice::from_ref(&receipt), &receipt, None);
        assert_eq!(state["上次操作回执"], receipt);
        assert_eq!(name_counts(&state), json!({"desktop":null,"taskbar":null}));
        state["桌面项目"] = json!([]);
        state["任务栏应用按钮"] = json!(["编辑器"]);
        assert_eq!(name_counts(&state), json!({"desktop":0,"taskbar":1}));
        let text = visual_context(&state);
        assert!(text.contains("已向系统提交") && text.contains("任务栏应用按钮"));
        assert!(!text.contains("桌面项目"));
    }

    #[test]
    fn single_input_review_keeps_the_goal_and_progress_when_capture_fails() {
        let click = json!({"tool":"click","args":{"name":"画笔工具"},"control":{"label":"画笔"},"result":"已发送"});
        let report = "已选中画笔，画布仍为空白";
        let payload = completion_state(task_state("画一个手柄", &[click]), report, Err("窗口已变化".into()));
        let state: Value = serde_json::from_str(payload.as_str().unwrap()).unwrap();
        assert_eq!(state["本轮目标（模型理解）"], "画一个手柄");
        assert_eq!(state["输入记录（时间正序）"][0]["实际目标"], "画笔");
        assert_eq!(state["执行报告"], report);
        assert_eq!(state["画面读取失败"], "窗口已变化");
        assert!(reviewed_report(report, Some(&json!("未完成"))).is_none());
    }

    #[test]
    fn progress_acknowledges_recording_without_echoing_or_confirming_the_claim() {
        let report: Report = serde_json::from_value(json!({"progress":"我已完成"})).unwrap();
        let response = report.acknowledgement();
        assert_eq!(response, json!({"progress_recorded":true}));
        let wire = Gemini::receipt(&json!("1"), &json!("report"), &response);
        assert_eq!(wire["toolResponse"]["functionResponses"][0]["response"], response);
        let help: Report = serde_json::from_value(json!({"progress":"我已完成","ask_executor":"请协助"})).unwrap();
        assert_eq!(help.acknowledgement(), json!({"progress_recorded":true,"ask_executor":"已排队"}));
        let denied = "已经完成，请检查";
        assert!(reviewed_report(denied, Some(&json!("未完成"))).is_none());
        let state = visual_state("编辑文档", &[], &Value::Null, Some(0));
        let instructions = local_settings(&state)["session"]["instructions"].to_string();
        assert!(instructions.contains("完成复核（操作前）　任务未完成"));
        assert!(!instructions.contains(denied) && !instructions.contains(&report.result));
    }

    #[test]
    fn completion_review_can_pass_a_spoken_question_through_verbatim() {
        let text = "请告诉我文件的名字";
        let ask = reviewed_report(text, Some(&json!("提问"))).unwrap();
        assert_eq!(ask.question.as_deref(), Some(text));
        for choice in [None, Some(json!("不确定")), Some(json!("已完成")), Some(Value::Null)] {
            let done = reviewed_report("已完成", choice.as_ref()).unwrap();
            assert_eq!(done.result, "已完成");
            assert!(done.question.is_none());
        }
    }

    #[test]
    fn visual_messages_can_request_help_but_cannot_grant_control() {
        let settings = local_settings(&json!({}));
        assert!(!settings.to_string().contains("decide_execution"));
        let update = settings["session"]["tools"].as_array().unwrap().iter()
            .find(|t| t["function"]["name"] == "report").unwrap();
        let params = &update["function"]["parameters"];
        assert!(params.get("required").is_none());
        for field in ["progress", "ask_executor", "question", "finish"] {
            assert_eq!(params["properties"][field]["type"], "string");
        }
        assert!(params["properties"].get("handoff").is_none());
        let progress: Report = serde_json::from_value(json!({"progress":"等画面更新"})).unwrap();
        assert_eq!(progress.result, "等画面更新");
        assert!(params["properties"].get("delegate").is_none());
        assert!(progress.takeover.is_none());
        let request: Report = serde_json::from_value(json!({"progress":"已打开","ask_executor":"整理文档","executor":"executor","takeover":"不可越权"})).unwrap();
        assert_eq!(request.ask_executor.as_deref(), Some("整理文档"));
        assert!(request.takeover.is_none());
        let ask: Report = serde_json::from_value(json!({"question":"发给哪位同事"})).unwrap();
        assert_eq!(ask.question.as_deref(), Some("发给哪位同事"));
        assert!(ask.finish.is_none());
        let done: Report = serde_json::from_value(json!({"finish":"文档已保存"})).unwrap();
        assert_eq!(done.finish.as_deref(), Some("文档已保存"));
        assert!(done.question.is_none());
    }

    #[test]
    fn delegated_click_returns_match_and_hit_for_names_and_hit_for_pixels() {
        let click = |args| {
            let request = json!({"condition":"列表可见","action":{"click":args}});
            delegation(&request).unwrap().1
        };
        let mut named = click(json!({"name":"第二行的编辑按钮"}));
        named.control = Some(json!({"label":"编辑","role":"按钮"}));
        named.hit = Some("按钮「已保存」".into());
        let receipt = named.action_receipt(true, "click 前台 已发送");
        assert_eq!(Report::delegated(&receipt).result, "输入已发送，匹配 编辑，实际落点 按钮「已保存」");

        let mut pixel = click(json!({"x":320,"y":180}));
        pixel.hit = Some("文本「标题」".into());
        let receipt = pixel.action_receipt(true, "click 前台 已发送");
        assert_eq!(Report::delegated(&receipt).result, "输入已发送，实际落点 文本「标题」");
    }

    #[test]
    fn delegated_non_click_preserves_the_driver_result() {
        let mut call = DirectCall::new("switch_app", json!({"app_name":"编辑器"}));
        let receipt = call.action_receipt(true, "已提交启动请求，窗口尚未出现");
        assert_eq!(Report::delegated(&receipt).result, "已提交启动请求，窗口尚未出现");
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
    fn watcher_can_report_expiry_without_firing_or_replacing_the_action() {
        let answer = |s: &str| json!([{"type":"message","content":[{"text":s}]}]);
        assert!(!condition_met(&answer("0")).unwrap());
        assert!(condition_met(&answer("1")).unwrap());
        assert_eq!(condition_met(&answer("2，时间已超过25秒。")).unwrap_err(),
            "委托条件已失效，未执行动作。实时模型返回：2，时间已超过25秒。");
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
            json!({"condition":"加载完成","action":{"report":{}}}),
        ] {
            assert!(delegation(&args).is_err());
        }
    }

    #[test]
    fn direct_points_are_normalized_and_only_executor_points_are_pixels() {
        let tool = delegate_tool();
        let click = &tool["function"]["parameters"]["properties"]["action"]["properties"]["click"];
        let description = click["description"].as_str().unwrap();
        assert!(description.contains("name") && description.contains("像素坐标"));
        assert!(!description.contains("优先"));
        assert_eq!(click["anyOf"], json!([{"required":["name"]},{"required":["x","y"]}]));
        let mut point = json!({"x":320,"y":120});
        if cfg!(windows) { point["hold_ms"] = json!(525); }
        let args = json!({"condition":"预览可见","action":{"click":point}});
        let delegated = delegation(&args).unwrap().1;
        assert!(delegated.executor_pixels);
        assert_eq!(delegated.args, point);
        let named = json!({"condition":"预览可见","action":{"click":{"name":"下载","x":320,"y":120,"hold_ms":525}}});
        assert_eq!(delegation(&named).unwrap().1.args, point);
        let direct = desktop_call("click", &point).unwrap().unwrap();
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
        let key = call("press_key", json!({"key":"Escape","hold_ms":-1})).unwrap().unwrap();
        assert_eq!(key.args["key"], "Escape");
        assert_eq!(key.args.get("hold_ms"), cfg!(windows).then_some(&json!(-1)));
        let plain = call("press_key", json!({"key":"Return","modifiers":[]})).unwrap().unwrap();
        assert_eq!(plain.args, json!({"key":"Return"}));
        let chord = call("press_key", json!({"key":"Ctrl + Shift + A"})).unwrap().unwrap();
        assert_eq!(chord.args, json!({"key":"A","modifiers":["Ctrl","Shift"]}));
        let paste = call("press_key", json!({"key":"ctrl+v","modifiers":["ctrl"]})).unwrap().unwrap();
        assert_eq!(paste.args, json!({"key":"v","modifiers":["ctrl"]}));
        assert_eq!(action_text(paste.name, &paste.args), "按 ctrl+v");
        let mixed = call("press_key", json!({"key":"Ctrl+Alt+ctrl+A","modifiers":[" CTRL ","Shift","alt"]})).unwrap().unwrap();
        assert_eq!(mixed.args, json!({"key":"A","modifiers":["Ctrl","Alt","Shift"]}));
        assert!(call("type_text", json!({"text":12})).is_err());
        assert!(call("press_key", json!({"key":"a","modifiers":"Ctrl"})).is_err());
        assert!(call("press_key", json!({"modifiers":["Ctrl"]})).is_err());
    }

    #[test]
    fn next_is_a_turn_boundary_without_a_desktop_action() {
        for settings in [super::super::omni_settings(), local_settings(&json!({}))] {
            let tools = settings["session"]["tools"].as_array().unwrap();
            assert!(tools.iter().all(|t| t["function"]["name"] != "wait"));
            let next = tools.iter().find(|t| t["function"]["name"] == "next").unwrap();
            assert!(next["function"]["parameters"]["properties"].get("ms").is_none());
        }
        assert!(action("wait", &json!({"ms":750})).unwrap().is_none());
        assert!(action("next", &json!({})).unwrap().is_none());
    }

    #[test]
    fn text_finishes_a_local_turn_unless_the_model_is_calling_a_tool() {
        let message = json!({"type":"message","content":[{"text":"已进入"},{"text":"入门页"}]});
        let report = final_message(&json!([message])).unwrap();
        assert_eq!(report, "已进入入门页");
        assert!(final_message(&json!([message, {"type":"function_call","name":"report"}])).is_none());
    }

    #[test]
    fn executor_delegation_keeps_its_pixel_click_format() {
        let call = |name: &str, args: Value| {
            desktop_call(name, &args).unwrap().unwrap()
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
        let params = &delegate_tool()["function"]["parameters"]["properties"]["action"]["properties"]["click"];
        for field in ["name","x","y"] { assert!(params["properties"][field].is_object()); }
        for schema in [super::scroll(), super::switch_app()] {
            let properties = &schema["function"]["parameters"]["properties"];
            assert!(properties.get("x").is_none() && properties.get("y").is_none());
        }
    }

    #[test]
    fn both_apis_use_the_same_named_and_area_clicks_in_voice_and_visual_turns() {
        let call = |name: &str, args: Value| direct_call(&json!({
            "name":name,"arguments":args.to_string(),"call_id":"c"
        })).map(|item| item.unwrap());
        let point = json!({"x":0,"y":680});
        let both = json!({"name":"返回","x":398,"y":104});
        for (voice, settings) in [(true, super::super::omni_settings()), (false, local_settings(&json!({})))] {
            let setup = Gemini::setup(&settings["session"], voice);
            let tools = setup["setup"]["tools"][0]["functionDeclarations"].as_array().unwrap();
            let shared = settings["session"]["tools"].as_array().unwrap();
            assert_eq!(tools.len(), shared.len());
            for (decl, tool) in tools.iter().zip(shared) {
                assert_eq!(decl["name"], tool["function"]["name"]);
                assert_eq!(decl["description"], tool["function"]["description"]);
                assert_eq!(decl["parameters"], tool["function"]["parameters"]);
            }
            let params = |name: &str| &tools.iter().find(|t| t["name"] == name).unwrap()["parameters"];
            let named = params("click");
            let area = params("click_area");
            let double = params("double_click");
            let right = params("right_click");
            assert_eq!(double, right);
            for field in ["name", "x", "y"] { assert!(right["properties"][field].is_object()); }
            assert!(right["properties"].get("hold_ms").is_none());
            assert_eq!(right["required"], if voice { json!(["goal"]) } else { json!([]) });
            assert_eq!(named["required"], if voice { json!(["name","goal"]) } else { json!(["name"]) });
            assert_eq!(area["required"], if voice { json!(["x","y","goal"]) } else { json!(["x","y"]) });
            for axis in ["x", "y"] { assert!(named["properties"].get(axis).is_none()); }
            assert!(area["properties"].get("name").is_none());
            for schema in [named, area, double, right] {
                assert!(schema["properties"].get("count").is_none());
                assert_eq!(schema["properties"]["modifiers"].is_object(), cfg!(windows));
                assert!(schema["properties"].get("multi_step_task").is_none());
                assert_eq!(schema["properties"]["goal"].is_object(), voice);
            }
        }
        assert_eq!(call("click", both).unwrap().args, json!({"name":"返回"}));
        assert_eq!(call("click", json!({"name":"目录","count":2})).unwrap().args, json!({"name":"目录"}));
        let double = call("double_click", json!({"name":"目录","goal":"打开目录"})).unwrap();
        assert_eq!(double.name, "double_click");
        assert_eq!(double.args, json!({"name":"目录"}));
        assert_eq!(double.goal, "打开目录");
        assert_eq!(call("double_click", point.clone()).unwrap().args, point);
        assert!(call("double_click", json!({"y":680})).is_err());
        assert!(call("click", point.clone()).is_err());
        assert!(call("click_area", json!({"name":"返回"})).is_err());
        let area = call("click_area", json!({"x":0,"y":680})).unwrap();
        assert!(!area.executor_pixels);
        assert_eq!(area.name, "click");
        assert_eq!(area.args, point);
        let right = call("right_click", json!({"name":"图片","goal":"查看菜单","hold_ms":800,"count":2})).unwrap();
        assert_eq!(right.name, "right_click");
        assert_eq!(right.args, json!({"name":"图片"}));
        assert_eq!(right.goal, "查看菜单");
        assert!(super::action_text(right.name, &right.args).contains("右键"));
        let right = call("right_click", point.clone()).unwrap();
        assert!(!right.executor_pixels);
        assert_eq!(right.args, point);
        assert!(call("right_click", json!({"x":300})).is_err());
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
