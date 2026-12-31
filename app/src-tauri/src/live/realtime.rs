//! Both realtime providers feed one desktop command stream.
#[cfg(any(windows, target_os = "macos"))]
use crate::computer::OmniDesktop;
#[cfg(any(windows, target_os = "macos"))]
use tauri::Manager;
use serde_json::{Value, json};
use tokio::sync::mpsc;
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

impl VisualConnection<'_> {
    pub(super) async fn ready(&mut self) -> Result<Socket, String> {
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

// Adapt Gemini Live to the shared event stream at the socket boundary.
#[derive(Default)]
struct Gemini {
    turn: u64,
    transcript: String,
    reply: String,
    usage: Value,
    events: std::collections::VecDeque<Value>,
}

impl Gemini {
    fn setup(session: &Value, voice: bool) -> Value {
        let mut setup = json!({
            "model":format!("models/{GEMINI}"), "generationConfig":{"responseModalities":["AUDIO"]},
            "outputAudioTranscription":{}, "systemInstruction":{"parts":[{"text":session["instructions"]}]}
        });
        if voice { setup["inputAudioTranscription"] = json!({}); }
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
            _ => return Err(format!("不支持的 Gemini 输入事件 {}", event["type"])),
        })
    }

    fn context_update(instructions: &Value) -> Value {
        json!({"contextUpdate":{"systemInstruction":{"parts":[{"text":instructions}]}}})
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
        if let Some(t) = content["outputTranscription"]["text"].as_str() {
            self.reply.push_str(t);
            if self.turn == 0 {
                self.events.push_back(json!({"type":"response.text.delta","delta":t}));
            }
        }
        let interrupted = content["interrupted"] == true;
        if !interrupted && content["turnComplete"] != true { return; }
        let id = self.turn.to_string();
        if self.turn != 0 {
            self.events.push_back(json!({"type":"conversation.item.input_audio_transcription.completed",
                "item_id":id,"transcript":self.transcript}));
        }
        if interrupted {
            self.reply.clear();
            self.usage = Value::Null;
            self.events.push_back(json!({"type":"response.done","response":{"id":id,"status":"cancelled"}}));
            return;
        }
        let mut output = Vec::new();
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
            // Gemini has no per-item deletion on the microphone connection.
            if event["type"] == "conversation.item.delete" { return Ok(()); }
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
            let mut session = settings["session"].clone();
            session["instructions"] = json!(instructions);
            self.write(&Gemini::setup(&session, false)).await?;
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
                    // Gemini has no response.cancel. Both readers discard the tail through turn end.
                    if self.gemini.is_none() { self.write(&json!({"type":"response.cancel"})).await?; }
                    let status = if next { "next_turn" } else { "action_limit" };
                    record(&json!({"status":status,"output":[{"type":"message","content":[{"text":lines.text()}]}]}));
                    // The queue is complete. Capture can start while the reader
                    // drains the tail and collects item IDs for the next turn.
                    drop(tx);
                    self.visual_response().await?;
                    return Ok(self);
                }
            }
        });
        ActionStream {
            rx, task: Some(task), updates,
            #[cfg(any(windows, target_os = "macos"))]
            source: None,
        }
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
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) source: Option<std::sync::Arc<crate::computer::live_vision::ClickFrame>>,
}

impl ActionStream {
    // Drop the old command receiver immediately. The reader still owns its socket
    // through response.done and can clear this turn's item IDs on subsequent use.
    fn drain(mut self, token: &VideoKey) -> VisualConnection<'_> {
        VisualConnection { token, task: self.task.take().unwrap() }
    }

    pub(crate) fn after_actions(self, token: &VideoKey) -> VisualConnection<'_> {
        if self.rx.is_closed() && self.rx.is_empty() {
            self.drain(token)
        } else {
            // Interrupted with commands still arriving or queued.
            preconnect(token)
        }
    }

    pub(super) async fn next(&mut self) -> Option<Command> {
        self.rx.recv().await
    }

    pub(super) async fn finish(&mut self) -> Result<Socket, String> {
        self.task.as_mut().unwrap().await.map_err(|e| e.to_string())?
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
    pub control: Option<Value>,
    pub hit: Option<String>,
    pub interrupted: bool,
    #[cfg(any(windows, target_os = "macos"))]
    pub read: Option<crate::computer::live_vision::ClickRead>,
    #[cfg(any(windows, target_os = "macos"))]
    pub source: Option<std::sync::Arc<crate::computer::live_vision::ClickFrame>>,
    id: Value,
}

pub(super) fn direct_call(item: &Value) -> Result<Option<DirectCall>, String> {
    let args: Value =
        serde_json::from_str(item["arguments"].as_str().ok_or("缺少参数")?).map_err(|e| e.to_string())?;
    let Some(mut call) = action(item["name"].as_str().unwrap_or_default(), &args)? else { return Ok(None) };
    call.id = item["call_id"].clone();
    Ok(Some(call))
}

pub(super) fn action(name: &str, args: &Value) -> Result<Option<DirectCall>, String> {
    let call = match name {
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

#[derive(Default)]
pub(crate) struct Report {
    pub result: String,
    pub takeover: Option<String>,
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

fn visual_state(goal: &str, history: &[Value], receipt: &Value) -> Value {
    let mut state = json!({(GOAL):goal,"输入记录（时间正序）":history,"当前操作记录数":history.len()});
    if !receipt.is_null() { state["上次操作回执"] = receipt.clone(); }
    state
}

pub(super) fn name_counts(state: &Value) -> Value {
    json!({"desktop":state["桌面项目"].as_array().map(Vec::len),
        "taskbar":state["任务栏应用按钮"].as_array().map(Vec::len)})
}

// Both agents see the same distinction between the requested target and the actual hit.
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
        Some(true) if !r["args"].is_object() || r["launch_submitted"] == true => text.to_owned(),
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

pub(super) fn advice_lines(state: &Value, lines: &mut Vec<String>) {
    if let Some(message) = state[ADVICE]["消息"].as_str() {
        let n = state[ADVICE]["发起分析时已有的操作记录数"].as_u64().unwrap();
        lines.push(format!("{ADVICE}（依据{}的画面）　{message}", step_label(n)));
    }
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
                step = reader.next() => step,
                // A complete command owns its stream, including the rest of its batch.
                _ = &mut refresh, if deciding => return Ok(None),
            };
            deciding = false;
            match step {
                None => return Ok(None),
                // Frame zero uses ignore. On working frames finish hands off
                // even when it follows an action in the same response.
                Some(Command::End) if frame != 0 => return Ok(Some(Report {
                    result: "实时操作模型已发出 finish，操作权已交给你（Terra）。".into(),
                    ..Report::transfer("实时操作模型发出 finish".into())
                })),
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
    let mut frame_index = 0;
    let token = connecting.token;
    let operator = delegated.is_none();
    let mut spare = operator.then(|| preconnect(token));
    let mut replacement = None;
    let mut session: Option<Socket> = None;
    loop {
        live::wait_dispatch(app, key).await?;
        if !operator && live::plan_changed(app, key) {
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
        if let Some(plan) = &mut desktop.parallel && let Some(reason) = plan.collect(trace).await {
            return Ok(Report::transfer(reason));
        }
        frame_index += 1;
        let start = std::time::Instant::now();
        // The previous action may have changed focus.
        if operator { desktop.follow_foreground(app, key); }
        let target = desktop.target.ok_or("没有实时任务对应的窗口")?;
        let capture = std::time::Instant::now();
        let changed = replacement.take();
        #[cfg(windows)]
        let tabs = operator.then(|| tokio::task::spawn_blocking(move || {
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
                if operator && front != Some(target) { continue; }
                return Err(error);
            }
        };
        let capture_ms = capture.elapsed().as_millis();
        // Opening a connection and draining the previous response both run
        // concurrently with capture. Never write a new turn before either ends.
        let waiting = std::time::Instant::now();
        if session.is_none() {
            let prewarmed = connecting.task.is_finished();
            let mut socket = tokio::select! {
                _ = until_stopped(stop) => return Err("已停止".into()),
                value = connecting.ready() => value?,
            };
            if socket.visual_context.is_none() {
                trace.event("omni_connected", json!({"model":token.model.id(),"index":frame_index,
                    "prewarmed":prewarmed,"duration_ms":waiting.elapsed().as_millis()}));
            }
            if operator { socket.isolate(); }
            session = Some(socket);
        }
        let socket = session.as_mut().unwrap();
        let resumed = socket.visual_context.is_some();
        let wait_ms = waiting.elapsed().as_millis();
        let dimensions = frame.dimensions();
        let (source, pixels) = if operator {
            (Some(frame), None)
        } else {
            let pixels = delegated.as_ref()
                .is_some_and(|call| matches!(call.name, "click" | "double_click" | "right_click") && call.args["name"].is_string())
                .then(|| vision.read_pixels(app, frame));
            (None, pixels)
        };
        #[cfg(windows)]
        let mut tabs_wait_ms = 0;
        #[cfg(not(windows))]
        let tabs_wait_ms = 0;
        let (settings, names, mut state) = if !operator {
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
            let mut state = visual_state(goal, desktop.history, &desktop.receipt.lock().unwrap());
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
                    "receipt":state["上次操作回执"],"foreground":state["当前前台窗口"]}));
            (super::duo::working_settings(&state, goal), name_counts(&state), state)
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
                "after_release":prefetched,"socket_wait_ms":wait_ms,
                "tabs_wait_ms":tabs_wait_ms,"write_ms":sent.duration_since(sending).as_millis(),
                "send_ms":sent.duration_since(capture).as_millis()-capture_ms}),
        );
        let read = pixels.map(|start_controls| start_controls(std::mem::take(&mut image)));
        if !operator { connecting = preconnect(token); }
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
            connecting = stream.after_actions(token);
            continue;
        }
        // delegate_live watches for a condition before sending Terra's specified action.
        let response = tokio::select! {
            biased;
            _ = until_stopped(stop) => return Err("已停止".into()),
            _ = live::until_plan_change(app, key) => return Err("用户补充了要求，条件动作未发送".into()),
            value = socket.visual_response() => value?,
        };
        session = None;
        record(&response);
        if response["status"] != "completed" {
            return Err(format!("实时画面响应未完成：{}", response["status_details"]));
        }
        if !condition_met(&response["output"])? {
            continue;
        }
        let mut call = delegated.unwrap();
        call.read = read;
        return match call.apply(app, key, stop, goal, desktop, frame_index, Some(target)).await? {
            Applied::Done(receipt) => Ok(Report::delegated(&receipt)),
            Applied::Failed(error) => Err(error),
            Applied::Interrupted => Err("用户补充了要求，条件动作未发送".into()),
        };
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
            name, args, executor_pixels: false, control: None, hit: None, interrupted: false,
            id: Value::Null,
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
        let result = if self.name == "switch_app" {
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
    fn gemini_microphone_uses_the_shared_chat_prompt_without_desktop_tools() {
        let mut g = Gemini::default();
        let mut voice = super::super::duo::chat_settings();
        let prompt = super::super::duo::chat_instructions(&json!({"foreground":"桌面"}));
        voice["session"]["instructions"] = json!(prompt);
        let setup = g.input(&voice).unwrap();
        assert_eq!(setup["setup"]["systemInstruction"]["parts"][0]["text"], prompt);
        assert!(setup["setup"].get("tools").is_none());
        assert!(setup["setup"]["inputAudioTranscription"].is_object());
        let update = g.input(&json!({"type":"session.update","session":{"instructions":"新窗口"}})).unwrap();
        assert_eq!(update, json!({"contextUpdate":{"systemInstruction":{"parts":[{"text":"新窗口"}]}}}));
        let watch = Gemini::setup(&watch_settings("窗口已打开")["session"], false);
        assert!(watch["setup"].get("tools").is_none());
        assert!(watch["setup"].get("inputAudioTranscription").is_none());
    }

    #[test]
    fn gemini_pairs_the_original_words_and_chat_decision_by_turn() {
        let mut g = Gemini::default();
        for n in 1..=2 {
            g.receive(json!({"voiceActivity":{"type":"ACTIVITY_START"}}));
            g.receive(json!({"serverContent":{"inputTranscription":{"text":"向上"}}}));
            g.receive(json!({"voiceActivity":{"type":"ACTIVITY_END"}}));
            g.receive(json!({"serverContent":{"inputTranscription":{"text":"滚两格"}}}));
            let result = json!({"forward":true}).to_string();
            g.receive(json!({"serverContent":{"outputTranscription":{"text":result}}}));
            g.receive(json!({"serverContent":{"turnComplete":true}}));
            let events = g.events.drain(..).collect::<Vec<_>>();
            let id = n.to_string();
            assert_eq!(events[0]["type"], "input_audio_buffer.speech_started");
            assert_eq!(events[1]["text"], "向上");
            assert_eq!(events[2]["type"], "input_audio_buffer.speech_stopped");
            assert_eq!(events[3]["response"]["id"], id);
            assert_eq!(events[4]["text"], "向上滚两格");
            assert_eq!(events[5]["transcript"], "向上滚两格");
            for i in [0, 1, 2, 4, 5] { assert_eq!(events[i]["item_id"], id); }
            assert_eq!(events[6]["response"]["id"], id);
            assert_eq!(message_text(&events[6]["response"]["output"]), result);
        }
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
        let Some(Command::Step(first)) = stream.next().await else { panic!() };
        assert_eq!(first.args, json!({"x":130,"y":456}));
        api.send(delta("key a\nclick 467 678\npress_key b\nclick 111 333\npress_key")).await.unwrap();
        let cancel = tokio::time::timeout(std::time::Duration::from_secs(2), read_event(&mut api)).await.unwrap();
        assert_eq!(cancel["type"], "response.cancel");
        for expected in ["press_key", "click"] {
            let Some(Command::Step(step)) = stream.next().await else { panic!() };
            assert_eq!(step.name, expected);
        }
        assert!(tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.unwrap().is_none());
        let token = VideoKey { model: Video::Qwen, secret: String::new() };
        let mut connection = stream.after_actions(&token);
        assert!(connection.try_ready().is_none());
        api.send(delta("\nclick 12 34\n")).await.unwrap();
        api.send(Message::Text(json!({"type":"response.done","response":{"status":"cancelled"}}).to_string())).await.unwrap();
        connection.ready().await.unwrap();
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
            if !prefix.is_empty() { assert!(matches!(stream.next().await, Some(Command::Step(_)))); }
            assert!(matches!(stream.next().await, Some(Command::Next)));
            assert!(tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.unwrap().is_none());
            let token = VideoKey { model: Video::Qwen, secret: String::new() };
            let mut connection = stream.after_actions(&token);
            assert!(connection.try_ready().is_none());
            for event in [
                json!({"type":"conversation.item.created","item":{"id":"old"}}),
                json!({"type":"response.text.delta","delta":"\nclick 40 80\n"}),
                json!({"type":"response.done","response":{"status":"completed"}}),
            ] {
                api.send(Message::Text(event.to_string())).await.unwrap();
            }
            let mut socket = connection.ready().await.unwrap();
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
        assert!(matches!(stream.next().await, Some(Command::Step(_))));
        assert!(stream.next().await.is_none());
        let mut socket = stream.finish().await.unwrap();
        let settings = visual_settings("最新画面".into(), Value::Null);
        socket.update_visual(&settings).await.unwrap();
        let prompt = read_event(&mut api).await;
        let text = prompt["session"]["instructions"].as_str().unwrap();
        assert!(text.contains("上轮指令解析错误") && !text.contains("click 27 84"));
        let mut stream = socket.actions("finish", |_| {});
        let event = json!({"type":"response.done","response":{"status":"completed",
            "output":[{"type":"message","content":[{"text":"next"}]}]}});
        api.send(Message::Text(event.to_string())).await.unwrap();
        assert!(matches!(stream.next().await, Some(Command::Next)));
        assert!(stream.next().await.is_none());
        assert!(stream.finish().await.unwrap().frame_notices.is_empty());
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
                assert!(stream.next().await.is_none());
                assert!(stream.finish().await.is_err());
            } else {
                assert!(stream.next().await.is_none());
                assert!(stream.finish().await.unwrap().frame_notices.contains("未知操作指令"));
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
        let Some(Command::Step(step)) = active.next().await else { panic!() };
        assert_eq!(step.args["x"], 200);
        old_api.send(send(json!({"type":"conversation.item.created","item":{"id":"obsolete"}}))).await.unwrap();
        old_api.send(click(100)).await.unwrap();
        old_api.send(done()).await.unwrap();
        api.send(done()).await.unwrap();
        assert!(active.next().await.is_none());
        active.finish().await.unwrap();

        let mut reused = spare.ready().await.unwrap();
        reused.visual(&visual_settings("当前画面".into(), Value::Null), "new").await.unwrap();
        assert_eq!(read_event(&mut old_api).await, json!({"type":"conversation.item.delete","item_id":"obsolete"}));
        let mut next = reused.actions("finish", |_| {});
        old_api.send(click(400)).await.unwrap();
        old_api.send(done()).await.unwrap();
        let Some(Command::Step(step)) = next.next().await else { panic!() };
        assert_eq!(step.args["x"], 400);
        assert!(next.next().await.is_none());
        next.finish().await.unwrap();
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
        let Some(Command::Step(step)) = current.next().await else { panic!() };
        assert_eq!(step.args["x"], 300);
        assert!(current.next().await.is_none());
        current.finish().await.unwrap();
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
            let Some(Command::Step(step)) = stream.next().await else { panic!() };
            assert_eq!(step.name, expected);
        }
        assert!(stream.next().await.is_none());
        assert_eq!(stream.finish().await.unwrap().items, ["first"]);
    }

    #[test]
    fn operator_repeat_cuts_the_queued_tail_without_leaving_a_resumable_plan() {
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
    fn operator_allows_the_same_action_after_one_truncated_turn() {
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
    fn operator_checks_exact_actions_across_frames_and_leaves_other_inputs_alone() {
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
        let working = super::super::duo::working_settings(&json!({}), "切回画图");
        socket.update_visual(&working).await.unwrap();
        let sent = read_event(&mut api).await;
        let prompt = sent["session"]["instructions"].as_str().unwrap();
        assert!(prompt.contains("\nfinish　") && prompt.contains("Terra 接手"));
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
    async fn keyboard_turn_sends_the_original_user_message_on_both_transports() {
        use futures_util::SinkExt;
        let text = "打开应用\n继续上一项工作";
        let settings = super::super::duo::first_settings(&json!({"foreground":"桌面"}), "");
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
                let sent = if google { &setup["setup"]["systemInstruction"]["parts"][0]["text"] }
                    else { &setup["session"]["instructions"] };
                assert_eq!(sent, &settings["session"]["instructions"]);
                assert!(sent.as_str().unwrap().contains("ignore　"));
                assert!(!setup.to_string().contains("desktop_request"));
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
    async fn both_transports_stream_the_same_actions_and_finish_once() {
        use futures_util::SinkExt;
        use super::super::duo::{first_settings, working_settings};
        for google in [false, true] {
            let (mut socket, mut api) = visual_pair(google).await;
            socket.isolate();
            if google {
                api.send(Message::Text(json!({"setupComplete":{}}).to_string())).await.unwrap();
            }
            let idle = first_settings(&json!({}), "");
            socket.update_visual(&idle).await.unwrap();
            let _ = read_event(&mut api).await;
            let mut state = json!({"上次操作回执":{"tool":"click","args":{"x":400,"y":200},
                "ok":true,"落点控件":"按钮「菜单」"}});
            state[ADVICE] = json!({"消息":"看菜单","发起分析时已有的操作记录数":1});
            let work = working_settings(&state, "打开菜单");
            socket.update_visual(&work).await.unwrap();
            let update = read_event(&mut api).await;
            let prompt = if google { &update["contextUpdate"]["systemInstruction"]["parts"][0]["text"] }
                else { &update["session"]["instructions"] };
            assert_eq!(prompt, &work["session"]["instructions"]);
            let prompt = prompt.as_str().unwrap();
            assert!(prompt.contains("按钮「菜单」") && prompt.contains("看菜单"));
            assert!(prompt.contains("finish　") && !prompt.contains("ignore　"));
            for name in ["reply", "ask", "report", "desktop_request"] {
                assert!(!prompt.contains(name));
            }
            let mut stream = socket.actions("finish", |_| {});
            let delta = |text| Message::Text(if google {
                json!({"serverContent":{"outputTranscription":{"text":text}}})
            } else { json!({"type":"response.text.delta","delta":text}) }.to_string());
            api.send(delta("right_click 123 456\npress_")).await.unwrap();
            // A complete command is delivered before the provider ends the turn.
            let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.unwrap();
            let Some(Command::Step(click)) = first else { panic!() };
            assert_eq!((click.name, click.args), ("right_click", json!({"x":123,"y":456})));
            api.send(delta("key 2\nfinish")).await.unwrap();
            let done = if google { json!({"serverContent":{"turnComplete":true}}) }
                else { json!({"type":"response.done","response":{"status":"completed"}}) };
            api.send(Message::Text(done.to_string())).await.unwrap();
            let Some(Command::Step(key)) = stream.next().await else { panic!() };
            assert_eq!((key.name, key.args), ("press_key", json!({"key":"2"})));
            assert!(matches!(stream.next().await, Some(Command::End)));
            assert!(stream.next().await.is_none());
            stream.finish().await.unwrap();
        }
    }

    #[tokio::test]
    async fn neither_operator_can_ask_reply_or_finish_by_reporting() {
        use futures_util::SinkExt;
        for google in [false, true] {
            for text in [r#"ask "继续吗？""#, r#"reply "好了""#, "report finish", "已完成"] {
                let (socket, mut api) = visual_pair(google).await;
                let mut stream = socket.actions("finish", |result| assert_eq!(result["status"], "parse_error"));
                let event = if google {
                    json!({"serverContent":{"outputTranscription":{"text":text},"turnComplete":true}})
                } else {
                    json!({"type":"response.done","response":{"status":"completed",
                        "output":[{"type":"message","content":[{"text":text}]}]}})
                };
                api.send(Message::Text(event.to_string())).await.unwrap();
                assert!(stream.next().await.is_none());
                assert!(stream.finish().await.unwrap().frame_notices.contains("解析错误"));
            }
        }
    }

    #[tokio::test]
    async fn gemini_discards_the_tail_at_next_or_three_actions_without_sending_qwen_events() {
        use futures_util::SinkExt;
        for (actions, expected) in [("next", 0), ("press_key a\npress_key b\npress_key c\n", 3)] {
            let (socket, mut api) = visual_pair(true).await;
            let mut stream = socket.actions("finish", |_| {});
            for text in [actions, "\nclick 1 2\n"] {
                let event = json!({"serverContent":{"outputTranscription":{"text":text}}});
                api.send(Message::Text(event.to_string())).await.unwrap();
            }
            for _ in 0..expected {
                assert!(matches!(stream.next().await, Some(Command::Step(_))));
            }
            if expected == 0 { assert!(matches!(stream.next().await, Some(Command::Next))); }
            assert!(tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.unwrap().is_none());
            let token = VideoKey { model: Video::Gemini, secret: String::new() };
            let mut connection = stream.after_actions(&token);
            assert!(connection.try_ready().is_none());
            api.send(Message::Text(json!({"serverContent":{"turnComplete":true}}).to_string())).await.unwrap();
            let mut socket = connection.ready().await.unwrap();
            socket.send_event(&json!({"type":"conversation.item.delete","item_id":"old"})).await.unwrap();
            socket.send_event(&json!({"type":"input_audio_buffer.append","audio":"next"})).await.unwrap();
            assert_eq!(read_event(&mut api).await["realtimeInput"]["audio"]["data"], "next");
        }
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
        let entry = call.action_receipt(true, "已发送");
        assert_eq!(entry["control"]["label"], "打开");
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
        let state = visual_state("点击标题", std::slice::from_ref(&failed), &failed);
        assert_eq!(state["上次操作回执"], failed);
        let entry = &state["输入记录（时间正序）"][0];
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["control"]["label"], "标题");
        assert!(super::super::duo::working_settings(&state, "点击标题").to_string().contains("窗口切换，未发送"));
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
        let tools = desktop_tools();
        assert!(tools.iter().all(|t| t["function"]["name"] != "wait"));
        let next = tools.iter().find(|t| t["function"]["name"] == "next").unwrap();
        assert!(next["function"]["parameters"]["properties"].get("ms").is_none());
        assert!(action("wait", &json!({"ms":750})).unwrap().is_none());
        assert!(action("next", &json!({})).unwrap().is_none());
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
    fn named_and_area_calls_keep_only_desktop_parameters() {
        let call = |name: &str, args: Value| direct_call(&json!({
            "name":name,"arguments":args.to_string(),"call_id":"c"
        })).map(|item| item.unwrap());
        let point = json!({"x":0,"y":680});
        let both = json!({"name":"返回","x":398,"y":104});
        assert_eq!(call("click", both).unwrap().args, json!({"name":"返回"}));
        assert_eq!(call("click", json!({"name":"目录","count":2})).unwrap().args, json!({"name":"目录"}));
        let double = call("double_click", json!({"name":"目录","goal":"打开目录"})).unwrap();
        assert_eq!(double.name, "double_click");
        assert_eq!(double.args, json!({"name":"目录"}));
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
        assert!(super::action_text(right.name, &right.args).contains("右键"));
        let right = call("right_click", point.clone()).unwrap();
        assert!(!right.executor_pixels);
        assert_eq!(right.args, point);
        assert!(call("right_click", json!({"x":300})).is_err());
    }
}
