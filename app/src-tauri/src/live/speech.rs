//! Resolve complete user turns before handing work to the executor. Keep ignored turns
//! out of executor prompts and dialogue history. Only accepted turns log the original text.
use super::*;
use crate::live::{self, Trace, trace};
use serde::Deserialize;
use serde_json::Value;

#[path = "duo.rs"]
pub(in crate::live) mod duo;

#[path = "realtime.rs"]
pub(crate) mod realtime;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action { Pause, Resume, Cancel }

#[derive(Default, Deserialize)]
pub(in crate::live) struct Decision {
    #[serde(skip)]
    direct: Vec<realtime::DirectCall>,
    #[serde(default)]
    goal: String,
    action: Option<Action>,
    #[serde(default)]
    reply: String,
}

pub(in crate::live) const PROMPT: &str = r#"你是 Fairy，和用户交流，也能操作电脑。结合对话和画面理解用户所指的对象和操作范围。语音转写可能有误。
用 JSON 表达本轮意思。goal 写用户这次希望得到的最终结果，包含具体对象、范围、各项要求和限制。reply 是直接给用户的答复。action 可暂停、继续或取消当前操作，取值 pause、resume 或 cancel。旁聊和噪声返回 {}。"#;

#[derive(Default)]
pub(in crate::live) struct Dialogue {
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    queue: VecDeque<Final>,
    next: u64,
    pub(super) user_history: Vec<Value>,
    last_reply: Option<String>,
}
struct Final {
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    id: u64,
    recording: String,
    text: String,
    target: Option<crate::computer::WindowTarget>,
    at: Instant,
    ready: Vec<Decision>,
}
pub(in crate::live) struct Input {
    pub(in crate::live) id: u64,
    pub(in crate::live) context: Value,
    target: Option<crate::computer::WindowTarget>,
}
impl Dialogue {
    pub(in crate::live) fn reset_queue(&mut self) {
        self.queue.clear();
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.warmup = None;
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub(in crate::live) fn clear_partial(&mut self) {
        self.warmup = None;
    }
}

pub(in crate::live) fn dialogue_text(context: &Value) -> String {
    let mut lines = vec![format!("操作系统　{}", std::env::consts::OS)];
    if let Some(front) = context["foreground"].as_str() { lines.push(format!("前台　{front}")); }
    realtime::desktop_lines(context, &mut lines);
    if let Some(earlier) = context["早先对话"].as_str() { lines.push(format!("早先对话　{earlier}")); }
    if let Some(history) = context["user_history"].as_array() {
        lines.extend(realtime::user_lines(history, ""));
    }
    for (key, label) in [("goal","操作目标"), ("phase","状态"), ("waiting_for","等待回答"),
                         ("result","操作结果"), ("last_reply","上次答复")] {
        if let Some(text) = context[key].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("{label}　{text}"));
        }
    }
    if context["receipt"].is_object() {
        lines.push(format!("最近操作　{}", realtime::action_line(&context["receipt"])));
    } else if let Some(step) = context["last_step"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("最近操作　{step}"));
    }
    if let Some(text) = context["speech"].as_str() {
        let source = if context["source"] == "keyboard" { "键盘" } else { "语音" };
        lines.push(format!("本次{source}输入　{text}"));
    }
    lines.join("\n")
}

fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    let raw = raw.trim().trim_start_matches("```json").trim_matches('`').trim();
    serde_json::from_str(raw).ok()
}

impl Session {
    #[cfg(any(windows, target_os = "macos"))]
    pub(in crate::live) fn prepare_voice(
        &mut self,
        app: &tauri::AppHandle,
        text: &str,
        partial: bool,
    ) {
        if !text.trim().is_empty() {
            self.dialogue
                .warmup
                .get_or_insert_with(Default::default)
                .update(app, self.id, text, partial);
        }
    }

    pub(super) fn voice_busy(&self) -> bool {
        self.speaking || self.duo.opening.is_some() || !self.dialogue.queue.is_empty()
    }
    pub(in crate::live) fn has_turn(&self, id: u64) -> bool {
        self.dialogue.queue.front().is_some_and(|q| q.id == id)
    }
    pub(in crate::live) fn hear(
        &mut self,
        recording: &str,
        text: String,
        target: Option<crate::computer::WindowTarget>,
    ) -> Option<Input> {
        self.queue_turn(recording, text, target, Vec::new());
        (self.dialogue.queue.len() == 1).then(|| self.voice_input()).flatten()
    }
    fn queue_turn(
        &mut self,
        recording: &str,
        text: String,
        target: Option<crate::computer::WindowTarget>,
        ready: Vec<Decision>,
    ) {
        let q = &mut self.dialogue;
        q.next += 1;
        Trace::session(self.id).event(
            "voice_final",
            json!({
                "ticket":q.next, "recording":recording, "bytes":text.len(), "queued":q.queue.len(),
                "target":trace::window(target)
            }),
        );
        q.queue.push_back(Final {
            #[cfg(any(windows, target_os = "macos"))]
            warmup: q.warmup.take(),
            id: q.next,
            recording: recording.to_string(),
            text,
            target,
            at: Instant::now(),
            ready,
        });
    }
    fn desktop_context(&self) -> Value {
        if self.duo.opening.is_some() {
            return json!({"phase":"正在判断本句输入"});
        }
        if let Some(next) = &self.inbox && next.operator.is_some() {
            return json!({"phase":"收到新输入","goal":next.goal});
        }
        json!({"goal":self.goal,"phase":self.phase,"waiting_for":self.question,
            "last_step":self.last_step,"receipt":self.checkpoint.receipt(),"result":self.result})
    }

    fn voice_input(&self) -> Option<Input> {
        let q = &self.dialogue;
        let turn = q.queue.front()?;
        let front = crate::context::probe_ambient();
        let foreground = if front.is_self || front.app.is_empty() { &self.foreground } else { &front.app };
        let mut context = self.desktop_context();
        context["foreground"] = json!(foreground);
        context["user_history"] = json!(q.user_history);
        context["last_reply"] = json!(q.last_reply);
        context["turn"] = json!(turn.id);
        context["source"] = json!(if turn.recording == "keyboard" { "keyboard" } else { "voice" });
        context["speech"] = json!(turn.text);
        Trace::session(self.id).event("voice_decision_started", json!({
            "ticket":turn.id,"bytes":turn.text.len(),"waiting":!self.question.is_empty(),
            "queue_ms":turn.at.elapsed().as_millis(),"source":context["source"]
        }));
        Some(Input {
            id: turn.id,
            target: turn.target,
            context,
        })
    }
    pub(in crate::live) fn resolve_voice(
        &mut self,
        id: u64,
        raw: Result<&str, &str>,
    ) -> (Option<Input>, Option<String>) {
        let decision = raw.and_then(|text| parse::<Decision>(text).ok_or("invalid_decision"));
        self.resolve_turn(id, decision, raw.ok())
    }

    pub(in crate::live) fn resolve_turn(
        &mut self, id: u64, result: Result<Decision, &str>, raw: Option<&str>,
    ) -> (Option<Input>, Option<String>) {
        if !self.has_turn(id) {
            return (None, None);
        }
        let turn = self.dialogue.queue.front_mut().unwrap();
        let log = Trace::session(self.id);
        if let Ok(d) = result {
            log.record("voice_decision", json!({"ticket":id,"action":d.action,
                "elapsed_ms":turn.at.elapsed().as_millis()}), || json!({
                "raw":trace::raw_decision(raw)
            }));
            turn.ready.push(d);
        } else {
            log.record(
                "voice_decision_failed",
                json!({"ticket":id,"error":result.err(),
                "elapsed_ms":turn.at.elapsed().as_millis()}),
                || json!({"raw":trace::raw_decision(raw)}),
            );
            self.dialogue.queue.pop_front();
            let notice = self.apply_ready().or_else(|| Some("刚才那句没听明白，没有执行新指令，请再说一次。".into()));
            return (self.voice_input(), notice);
        }
        let notice = self.apply_ready();
        (self.voice_input(), notice)
    }

    // A native call can arrive while an earlier keyboard turn is still being routed.
    fn apply_ready(&mut self) -> Option<String> {
        let mut notice = None;
        let log = Trace::session(self.id);
        while self.dialogue.queue.front().is_some_and(|t| !t.ready.is_empty()) {
            let mut turn = self.dialogue.queue.pop_front().unwrap();
            let id = turn.id;
            turn.ready.retain(|d| d.action.is_some() || !d.goal.trim().is_empty() || !d.reply.trim().is_empty()
                || !d.direct.is_empty());
            if !turn.ready.is_empty() {
                let source = if turn.recording == "keyboard" { "键盘输入" } else { "语音转写" };
                self.dialogue.user_history.push(json!({"turn":id,"source":source,"text":turn.text}));
            }
            for d in std::mem::take(&mut turn.ready) {
                log.record("input_received", json!({"source":if turn.recording=="keyboard" {"keyboard"} else {"voice"},
                    "bytes":turn.text.len(),"target":trace::window(turn.target),"recording":turn.recording,
                    "ticket":id,"action":d.action}), ||json!({"text":turn.text,"goal":d.goal}));
                notice = self.apply_voice(d, &mut turn).or(notice);
            }
            log.record("voice_decision_applied", json!({"ticket":id,"pending":usize::from(self.inbox.is_some()),
                "notice":notice.is_some()}), || json!({"notice":notice}));
        }
        notice
    }

    fn apply_voice(&mut self, d: Decision, turn: &mut Final) -> Option<String> {
        let resume = d.action == Some(Action::Resume);
        if let Some(action) = d.action {
            match action {
                Action::Pause | Action::Cancel => {
                    if self.running.is_none() && self.inbox.is_none()
                        && !matches!(self.phase, Some(Phase::Paused | Phase::Question | Phase::Failed)) {
                        return Some("当前没有进行中的操作。".into());
                    }
                    self.park(if action == Action::Pause { Phase::Paused } else { Phase::Cancelled });
                    return None;
                }
                Action::Resume if self.running.as_ref().is_some_and(|r| !r.stop.load(Ordering::SeqCst))
                    && d.direct.is_empty() && d.goal.is_empty() => return None,
                Action::Resume => {}
            }
        }
        if resume || !d.direct.is_empty() || !d.goal.trim().is_empty() {
            let goal = if !d.goal.trim().is_empty() { d.goal }
                else if resume { self.goal.clone() } else { turn.text.clone() };
            if goal.is_empty() { return Some("当前没有可继续的操作。".into()); }
            self.submit(Utterance {
                goal, resume, operator: None, direct: d.direct, window: turn.target, user_turns: self.dialogue.user_history.len(),
                #[cfg(any(windows, target_os = "macos"))]
                warmup: turn.warmup.take(),
            });
            return None;
        }
        self.dialogue.last_reply = Some(d.reply.clone());
        self.feedback = d.reply.clone();
        Some(d.reply)
    }
}

fn omni_settings() -> Value {
    let mut tools = realtime::desktop_tools();
    let goal = json!({"type":"string","description":"交给看图端的完整用户请求。把指代写成具体对象，保留用户原话中每一项要求、范围和限制，写到最终结果。"});
    for tool in &mut tools {
        let schema = &mut tool["function"]["parameters"];
        schema["properties"]["goal"] = goal.clone();
        schema["required"].as_array_mut().unwrap().push(json!("goal"));
    }
    tools.push(json!({"type":"function","function":{
        "name":"desktop_request","description":"传达完整目标供看图操作，或暂停、恢复、取消当前操作。",
        "parameters":{"type":"object","properties":{
            "goal":goal,
            "action":{"type":"string","description":"暂停、恢复或取消当前操作。","enum":["pause","resume","cancel"]}
        }}
    }}));
    realtime::voice_settings(tools)
}

fn omni_instructions(context: &Value) -> String {
    format!("{}\n{}你正在和用户交流。结合对话和画面理解指代。操作参数描述眼前这一步。goal 会和用户原话一起交给看图端，回答「这整件事做完时，用户想要什么结果？」环境人声和用户与他人的交谈无需回应或操作。\n{}",
        realtime::COLLABORATION, realtime::POINTER, dialogue_text(context))
}

fn keyboard_settings(context: &Value) -> Value {
    let mut settings = omni_settings();
    let session = &mut settings["session"];
    session["turn_detection"] = Value::Null;
    session["input_audio_transcription"] = Value::Null;
    session["instructions"] = json!(omni_instructions(context));
    settings
}

impl Input {
    pub(in crate::live) async fn realtime(
        &self, app: &tauri::AppHandle, session: u64, key: &crate::live::settings::VideoKey,
    ) -> Result<Decision, String> {
        let trace = Trace::session(session).request(self.id);
        let mut context = self.context.clone();
        // The user's words go in a user message, not the session instructions.
        let text = context["speech"].take();
        #[cfg(any(windows, target_os = "macos"))]
        let mut read = None;
        let prepare = async {
            #[cfg(any(windows, target_os = "macos"))]
            if let Some(target) = self.target {
                context["foreground"] = json!(realtime::window_label(&crate::computer::live_vision::window_info(target)));
                if let Some(vision) = live::vision(app) {
                    #[cfg(windows)]
                    vision.add_desktop_names(Some(target), &mut context);
                    match vision.next_frame(target, Instant::now(), false).await {
                        Ok((jpeg, frame)) => read = Some(vision.prepare_click(app, frame, jpeg)),
                        Err(reason) => trace.event("omni_frame_skipped", json!({"target":trace::window(self.target),"reason":reason})),
                    }
                }
            }
        };
        let (socket, ()) = tokio::join!(realtime::connect(key), prepare);
        let mut socket = socket?;
        #[cfg(any(windows, target_os = "macos"))]
        let image = read.as_ref().map(|r| r.jpeg.as_str());
        #[cfg(not(any(windows, target_os = "macos")))]
        let image = None;
        socket.manual_turn(&keyboard_settings(&context), image, text.as_str()).await?;
        let response = socket.visual_response().await?;
        trace.record("omni_response", json!({"model":key.model.id(),"source":"keyboard",
            "status":response["status"],"frames_sent":usize::from(image.is_some()),
            "names":realtime::name_counts(&context),"usage":response["usage"]}),
            || json!({"output":response["output"]}));
        if response["status"] != "completed" { return Err(format!("实时模型响应失败：{}", response["status"])); }
        let (mut decisions, receipts) = omni_output(&response["output"]);
        let mut decision = decisions.pop().ok_or_else(|| receipts.iter()
            .find_map(|(_, e)| e.as_ref()?["error"].as_str()).unwrap_or("实时模型未返回答复或操作").to_owned())?;
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(first) = decision.direct.first_mut() { first.read = read; }
        Ok(decision)
    }
}

// Transcription and the model response may finish in either order. A new
// speech_started retires the previous response, not the desktop task.
#[derive(Default)]
struct OmniTurn {
    item: String,
    speaking: bool,
    frames_sent: usize,
    frame_skips: std::collections::BTreeMap<String, usize>,
    stopped: Option<Instant>,
    transcript: Option<String>,
    response_id: String,
    response: Option<Value>,
    target: Option<crate::computer::WindowTarget>,
    #[cfg(any(windows, target_os = "macos"))]
    frame: Option<crate::computer::live_vision::ClickFrame>,
    #[cfg(any(windows, target_os = "macos"))]
    read: Option<crate::computer::live_vision::ClickRead>,
}

impl OmniTurn {
    fn response_log(&self, response: &Value) -> Value {
        json!({"item":self.item,"response":response["id"],"current":response["id"] == self.response_id,
            "status":response["status"],"after_speech_ms":self.stopped.map(|t|t.elapsed().as_millis()),
            "frame_attempts":self.frames_sent + self.frame_skips.values().sum::<usize>(),
            "frames_sent":self.frames_sent,"frame_skips":self.frame_skips,
            "video_tokens":response["usage"]["input_tokens_details"]["video_tokens"],"usage":response["usage"]})
    }

    fn receive(&mut self, event: &Value) -> Result<bool, String> {
        let same = event["item_id"] == self.item;
        match event["type"].as_str().unwrap_or_default() {
            "input_audio_buffer.speech_started" => {
                *self = Self { item: event["item_id"].as_str().unwrap_or_default().into(),
                    speaking: true, ..Self::default() };
            }
            "input_audio_buffer.speech_stopped" if same => {
                self.speaking = false;
                self.stopped = Some(Instant::now());
            }
            "conversation.item.input_audio_transcription.completed" if same => {
                self.transcript = Some(event["transcript"].as_str().unwrap_or_default().into());
            }
            "conversation.item.input_audio_transcription.failed" if same => {
                return Err(format!("实时语音转写失败：{}", event["error"]["message"]));
            }
            "response.created" if !self.speaking => {
                self.response_id = event["response"]["id"].as_str().unwrap_or_default().into();
            }
            "response.done" if event["response"]["id"] == self.response_id => {
                let response = &event["response"];
                match response["status"].as_str() {
                    Some("completed") => self.response = Some(response.clone()),
                    Some("cancelled") => return Ok(true),
                    _ => return Err(format!("实时模型响应失败：{}", response["status_details"])),
                }
            }
            // A receipt already in flight can cross the server's speech_started.
            // Qwen rejects just that receipt and keeps the voice socket open.
            "error" if event["error"]["param"] == "call_id"
                && event["error"]["message"].as_str().is_some_and(|m| m.starts_with("Unknown function call id: ")) =>
                return Ok(false),
            "error" => return Err(format!("实时接口：{}", event["error"]["message"])),
            _ => {}
        }
        Ok(self.transcript.is_some() && self.response.is_some())
    }
}

fn omni_output(output: &Value) -> (Vec<Decision>, Vec<(&Value, Option<Value>)>) {
    let mut decision = Decision::default();
    let mut receipts = Vec::new();
    let reply = realtime::message_text(output);
    for item in output.as_array().into_iter().flatten().filter(|i| i["type"] == "function_call") {
        if item["name"] == "next" {
            if decision.goal.is_empty() && let Some(request) = item["arguments"].as_str().and_then(parse::<Decision>) {
                decision.goal = request.goal;
            }
            receipts.push((&item["call_id"], None));
            break;
        }
        let error = if item["name"] == "desktop_request" {
            match item["arguments"].as_str().and_then(parse::<Decision>) {
                Some(request) if request.action.is_some() || !request.goal.trim().is_empty() => {
                    decision.action = request.action;
                    if !request.goal.is_empty() { decision.goal = request.goal; }
                    None
                }
                _ => Some("缺少操作目标或控制指令".to_owned()),
            }
        } else {
            match realtime::direct_call(item) {
                Ok(Some(mut call)) => {
                    if decision.goal.is_empty() { decision.goal = std::mem::take(&mut call.goal); }
                    decision.direct.push(call);
                    continue;
                }
                Ok(None) => Some("未知工具".to_owned()),
                Err(error) => Some(error),
            }
        };
        receipts.push((&item["call_id"], error.map(|e| json!({"error":e}))));
    }
    if !decision.direct.is_empty() && decision.goal.trim().is_empty() {
        decision.goal = reply.trim().to_owned();
    } else if decision.direct.is_empty() && receipts.is_empty() {
        decision.reply = reply;
    }
    let accepted = !decision.direct.is_empty() || !decision.goal.trim().is_empty()
        || decision.action.is_some() || !decision.reply.trim().is_empty();
    (if accepted { vec![decision] } else { Vec::new() }, receipts)
}

#[derive(Default)]
struct OmniHistory {
    // All server items in a turn, including assistant calls and their receipts.
    recent: VecDeque<(Vec<String>, String)>,
    earlier: String,
}

impl OmniHistory {
    fn created(&mut self, item: &Value) {
        if item["role"] == "user" {
            self.recent.push_back(Default::default());
        }
        if let (Some((ids, _)), Some(id)) = (self.recent.back_mut(), item["id"].as_str()) {
            ids.push(id.into());
        }
    }

    fn finish(&mut self, transcript: &str, reply: &str) -> Vec<String> {
        if let Some((_, line)) = self.recent.back_mut() {
            if !transcript.is_empty() { line.push_str(&format!("用户 {transcript}\n")); }
            if !reply.is_empty() { line.push_str(&format!("Fairy {reply}\n")); }
        }
        let mut expired = Vec::new();
        while self.recent.len() > 2 {
            let (ids, line) = self.recent.pop_front().unwrap();
            expired.extend(ids);
            self.earlier.push_str(&line);
        }
        expired
    }

}

pub(crate) async fn omni(
    app: &tauri::AppHandle, session: u64, id: &str, key: crate::live::settings::VideoKey,
    mut audio: tokio::sync::mpsc::Receiver<Vec<u8>>, events: tauri::ipc::Channel<crate::voice::Event>,
) -> Result<(), String> {
    use crate::voice::Event;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::StreamExt;
    use tauri::Manager;

    let mut socket = realtime::microphone(&key).await?;
    let mut duo = (key.model == live::settings::Video::Qwen).then(duo::Voice::default);
    let mut scene = Value::Null;
    let send = |e| events.send(e).map_err(|_| "语音输入窗口已关闭");
    let log = Trace::session(session);
    let mut ready = false;
    let mut closing = false;
    let mut turn = OmniTurn::default();
    let mut history = OmniHistory::default();
    let mut delivered = futures_util::stream::FuturesUnordered::new();
    let mut last_frame = String::new();
    let mut next_frame = Instant::now();
    let service = app.state::<live::Service>();
    let mut instructions = String::new();
    let mut revision = 0;
    let mut names = Value::Null;
    let mut refresh = true;

    loop {
        // Capture the conversation context when speech begins.
        let changed = service.1.notified();
        if refresh && (turn.item.is_empty() || duo.is_some() && !turn.speaking) && !closing {
            refresh = false;
            let (mut context, busy) = {
                let host = service.0.lock().unwrap();
                let s = host.session.as_ref().filter(|s| s.id == session).ok_or("协作会话已结束")?;
                (s.desktop_context(), s.running.is_some())
            };
            #[cfg(any(windows, target_os = "macos"))]
            if let Some(w) = crate::computer::live_front() {
                let info = crate::computer::live_vision::window_info(w);
                context["foreground"] = json!(realtime::window_label(&info));
            }
            #[cfg(windows)]
            if let Some(vision) = live::vision(app) {
                vision.add_desktop_names(crate::computer::live_front(), &mut context);
            }
            if !history.earlier.is_empty() {
                context["早先对话"] = json!(history.earlier);
            }
            if duo.is_some() {
                if revision == 0 {
                    socket.send_event(&json!({"type":"session.update","session":{
                        "modalities":["text"],"input_audio_format":"pcm","sample_rate":16000,
                        "input_audio_transcription":{},"turn_detection":{"type":"server_vad"}
                    }})).await?;
                    revision += 1;
                }
            } else {
                let next = omni_instructions(&context);
                if instructions != next {
                    let mut update = if instructions.is_empty() { omni_settings() } else { json!({"type":"session.update"}) };
                    instructions = next;
                    update["session"]["instructions"] = json!(instructions);
                    socket.send_event(&update).await?;
                    revision += 1;
                    names = realtime::name_counts(&context);
                    log.event("omni_context", json!({"model":key.model.id(),"recording":id,"revision":revision,
                        "names":names,"busy":busy,"tools":update["session"]["tools"].as_array().map(Vec::len)}));
                }
            }
            scene = context;
        }
        let event = tokio::select! {
            _ = changed => { refresh = true; continue; }
            Some(receipt) = delivered.next() => {
                let receipt: Value = receipt;
                socket.send_event(&receipt).await?;
                continue;
            }
            msg = socket.next() => msg?,
            packet = audio.recv(), if ready && !closing => {
                let pcm = match packet {
                    Some(pcm) => pcm,
                    None => {
                        closing = true;
                        if turn.item.is_empty() && !duo.as_ref().is_some_and(duo::Voice::is_pending) { break; }
                        if !turn.speaking { continue; }
                        // Let server VAD finalize the last utterance when the microphone stops.
                        vec![0; 32000]
                    }
                };
                let audio_event = json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(&pcm)});
                if let Some(voice) = &mut duo { voice.audio(&pcm, turn.speaking); }
                socket.send_event(&audio_event).await?;
                #[cfg(any(windows, target_os = "macos"))]
                if turn.speaking && Instant::now() >= next_frame {
                    let started = Instant::now();
                    let front = crate::computer::live_front();
                    let vision = live::vision(app);
                    if let Some(v) = &vision { v.pulse(false); }
                    if duo.is_some() {
                        next_frame = Instant::now() + std::time::Duration::from_secs(1);
                        continue;
                    }
                    let attempt = (|| {
                        let w = front.ok_or("没有前台窗口")?;
                        let (image, original) = vision.as_ref().ok_or("画面采集未启动")?.speech_frame(w, false)?;
                        Ok::<_, String>((w, image, original))
                    })();
                    let (w, frame, original) = match attempt {
                        Ok(frame) => frame,
                        Err(reason) => {
                            let count = turn.frame_skips.entry(reason.clone()).or_default();
                            *count += 1;
                            if *count == 1 {
                                log.event("omni_frame_skipped", json!({"item":turn.item,"target":trace::window(front),
                                    "reason":reason,"capture_ms":started.elapsed().as_millis(),
                                    "vision":vision.as_ref().map(|v|v.status(front))}));
                            }
                            continue;
                        }
                    };
                    next_frame = Instant::now() + std::time::Duration::from_secs(1);
                    if frame != last_frame || turn.target != Some(w) {
                        let capture_ms = started.elapsed().as_millis();
                        let image_event = json!({"type":"input_image_buffer.append","image":frame});
                        socket.send_event(&image_event).await?;
                        turn.frames_sent += 1;
                        log.event("omni_frame",json!({"item":turn.item,"index":turn.frames_sent,"bytes":frame.len(),
                            "target":trace::window(Some(w)),"dimensions":original.dimensions(),
                            "capture_ms":capture_ms,"send_ms":started.elapsed().as_millis()-capture_ms}));
                        last_frame = frame;
                        turn.frame = Some(original);
                        turn.target = Some(w);
                    } else {
                        *turn.frame_skips.entry("画面未变化".into()).or_default() += 1;
                    }
                }
                continue;
            }
        };
        if event["type"] == "response.done" {
            let response = &event["response"];
            let mut fields = turn.response_log(response);
            fields["revision"] = json!(revision);
            fields["names"] = names.clone();
            log.record("omni_response", fields, || json!({"output":response["output"]}));
        }
        if let Some(voice) = &mut duo
            && event["type"] == "conversation.item.input_audio_transcription.completed"
        {
            let item = event["item_id"].as_str().unwrap_or_default();
            let text = event["transcript"].as_str().unwrap_or_default();
            voice.transcription(app, session, item, text, turn.speaking)?;
            send(Event::Final(text.to_owned()))?;
            if item == turn.item { turn = OmniTurn::default(); }
            if closing && !turn.speaking && !voice.is_pending() { break; }
            continue;
        }
        let finished = turn.receive(&event)?;
        match event["type"].as_str().unwrap_or_default() {
            "error" => log.record("omni_receipt_rejected", json!({}), || event["error"].clone()),
            "session.updated" => ready = true,
            "conversation.item.created" if duo.is_none() => history.created(&event["item"]),
            "input_audio_buffer.speech_started" => {
                // Qwen retires outstanding call IDs at voice onset. Drop only the
                // reply listeners. Desktop actions still record their actual results.
                if socket.retires_calls_on_speech() && !delivered.is_empty() {
                    log.event("omni_receipts_retired", json!({"count":delivered.len()}));
                    delivered.clear();
                }
                live::speech_started(app, session, id)?;
                if let Some(voice) = &mut duo {
                    voice.start(app, session, &scene, event["audio_start_ms"].as_u64().unwrap_or(0))?;
                }
                #[cfg(any(windows, target_os = "macos"))]
                { turn.target = crate::computer::live_front().filter(|w| w.pid != std::process::id() as i64); }
                log.event("omni_speech_started", json!({"item":turn.item,"recording":id,"revision":revision,
                    "names":names,"target":trace::window(turn.target)}));
                last_frame.clear();
                next_frame = Instant::now();
            }
            "input_audio_buffer.speech_stopped" => {
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(v) = live::vision(app) {
                    v.pulse(true);
                    if duo.is_none() {
                        turn.read = turn.frame.take().map(|frame| v.prepare_click(app, frame, std::mem::take(&mut last_frame)));
                    }
                }
                if let Some(voice) = &mut duo {
                    voice.commit(app, session, &key, &turn, event["audio_end_ms"].as_u64());
                    refresh = true;
                }
                log.event("omni_speech_stopped", json!({"item":turn.item,"frames_sent":turn.frames_sent,
                    "frame_skips":turn.frame_skips,"target":trace::window(turn.target)}));
            }
            "conversation.item.input_audio_transcription.delta" | "conversation.item.input_audio_transcription.text"
                if event["item_id"] == turn.item => {
                let text = format!("{}{}",event["text"].as_str().unwrap_or_default(),event["stash"].as_str().unwrap_or_default());
                if duo.is_none() { live::speech_partial(app,session,id,&text); }
                send(Event::Partial(text))?;
            }
            _ => {}
        }
        if !finished { continue; }
        let (mut decisions, receipts) = turn.response.as_ref().map(|r| omni_output(&r["output"])).unwrap_or_default();
        for d in &mut decisions {
            for call in &mut d.direct {
                // Any input can change the screen. Only the first action shares this read.
                #[cfg(any(windows, target_os = "macos"))]
                { call.read = turn.read.take(); }
                delivered.push(call.receipt());
            }
        }
        let text = turn.transcript.take().unwrap_or_default();
        let expired = history.finish(&text, decisions.last().map_or("", |d| d.reply.as_str()));
        send(Event::Final(text.clone()))?;
        let mut notice = None;
        let view = live::transact(app, session, |s| {
            if s.microphone.as_deref() != Some(id) { return Err("语音会话已结束".into()); }
            s.speaking = false;
            if !decisions.is_empty() {
                #[cfg(any(windows, target_os = "macos"))]
                if decisions.iter().any(|d| !d.goal.trim().is_empty() && d.direct.is_empty()) {
                    s.prepare_voice(app, &text, false);
                }
                s.queue_turn(id, text, turn.target, decisions);
                notice = s.apply_ready();
            } else {
                #[cfg(any(windows, target_os = "macos"))]
                s.dialogue.clear_partial();
            }
            Ok(())
        })?;
        live::voice_reply(app, session, notice);
        for (call_id, error) in receipts {
            let output = error.unwrap_or_else(|| json!({"phase":view.phase,"feedback":view.feedback}));
            socket.send_event(&realtime::output(call_id, &output)).await?;
        }
        if closing { break; }
        for item in expired {
            socket.send_event(&json!({"type":"conversation.item.delete","item_id":item})).await?;
        }
        turn = OmniTurn::default();
        refresh = true;
    }
    socket.close().await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start() -> (Session, Run) {
        let mut s = Session::new(17, "PowerPoint".into());
        s.enqueue("保存这份文稿".into()).unwrap();
        let run = s.poll().unwrap();
        (s, run)
    }
    fn send(s: &mut Session, text: &str, action: &str) -> Option<String> {
        let input = s.hear("mic", text.into(), None).unwrap();
        s.resolve_voice(input.id, Ok(&json!({"action":action}).to_string())).1
    }

    #[test]
    fn executor_keeps_one_verbatim_request_alongside_progress() {
        let mut s = Session::new(17, "PowerPoint".into());
        let turn = s.hear("keyboard", "保存这份文稿".into(), None).unwrap();
        s.resolve_voice(turn.id, Ok(r#"{"goal":"保存这份文稿"}"#));
        let run = s.poll().unwrap();
        assert!(run.omni);
        let mut input = vec![
            json!({"role":"user","content":run.goal}),
            json!({"role":"tool","content":"已选中窗口 42"}),
        ];
        run.checkpoint.context.remind(&mut input, Some("PowerPoint"), "");
        let request = json!(input).to_string();
        assert_eq!(request.matches(&run.goal).count(), 1);
        assert!(request.contains("键盘输入") && request.contains("已选中窗口 42"));
    }

    #[test]
    fn omni_retires_old_audio_and_keeps_the_original_dialogue() {
        let mut h = OmniHistory::default();
        h.created(&json!({"role":"user","id":"u1"}));
        h.created(&json!({"role":"assistant","id":"a1"}));
        h.created(&json!({"type":"function_call","id":"call"}));
        h.created(&json!({"type":"function_call_output","id":"receipt"}));
        assert!(h.finish("这个是多少", "1728").is_empty());
        h.created(&json!({"role":"user","id":"u2"}));
        assert!(h.finish("加一呢", "1729").is_empty());
        assert!(h.earlier.is_empty());
        h.created(&json!({"role":"user","id":"u3"}));
        assert_eq!(h.finish("换成三页", ""), ["u1", "a1", "call", "receipt"]);
        let sent = h.earlier.clone();
        assert!(sent.contains("这个是多少") && sent.contains("1728") && !sent.contains("1729"));
        h.created(&json!({"role":"user","id":"u4"}));
        assert_eq!(h.finish("暂停", "好的"), ["u2"]);
        assert_eq!(h.earlier, "用户 这个是多少\nFairy 1728\n用户 加一呢\nFairy 1729\n");
    }

    #[test]
    fn late_qwen_receipt_does_not_interrupt_the_next_utterance() {
        let mut turn = OmniTurn::default();
        let rejected = json!({"type":"error","error":{"type":"invalid_request_error","param":"call_id",
            "message":"Unknown function call id: call_old"}});
        for event in [
            json!({"type":"input_audio_buffer.speech_started","item_id":"next"}),
            json!({"type":"input_audio_buffer.speech_stopped","item_id":"next"}),
            json!({"type":"response.created","response":{"id":"r2"}}),
            json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"next","transcript":"按一次回车"}),
            rejected,
        ] { assert!(!turn.receive(&event).unwrap()); }
        let done = json!({"type":"response.done","response":{"id":"r2","status":"completed","output":[
            {"type":"function_call","name":"press_key","call_id":"call_new","arguments":r#"{"key":"Enter"}"#}
        ]}});
        assert!(turn.receive(&done).unwrap());
        assert_eq!(turn.transcript.as_deref(), Some("按一次回车"));
        assert_eq!(turn.response.unwrap()["output"][0]["call_id"], "call_new");
    }

    #[test]
    fn other_realtime_errors_still_surface() {
        for (param, message) in [("call_id","Missing call id"),("session","Invalid session")] {
            let event = json!({"type":"error","error":{"param":param,"message":message}});
            assert!(OmniTurn::default().receive(&event).unwrap_err().contains(message));
        }
    }

    #[test]
    fn omni_joins_only_the_current_transcript_and_complete_response() {
        for transcript_first in [true, false] {
            let mut turn = OmniTurn::default();
            for item in ["old", "new"] {
                for event in [
                    json!({"type":"input_audio_buffer.speech_started","item_id":item}),
                    json!({"type":"input_audio_buffer.speech_stopped","item_id":item}),
                    json!({"type":"response.created","response":{"id":item}}),
                ] { assert!(!turn.receive(&event).unwrap()); }
            }
            let text = |id| json!({"type":"conversation.item.input_audio_transcription.completed",
                "item_id":id,"transcript":"搜一下他的视频"});
            let done = |id| json!({"type":"response.done","response":{"id":id,"status":"completed"}});
            assert!(!turn.receive(&text("old")).unwrap());
            assert!(!turn.receive(&done("old")).unwrap());
            let mut pair = [text("new"), done("new")];
            if !transcript_first { pair.reverse(); }
            assert!(!turn.receive(&pair[0]).unwrap());
            assert!(turn.receive(&pair[1]).unwrap());
            assert_eq!(turn.transcript.unwrap(), "搜一下他的视频");
            assert_eq!(turn.response.unwrap()["id"], "new");
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn a_new_utterance_discards_the_previous_ocr_read() {
        let mut turn = OmniTurn {
            item: "previous".into(),
            read: Some(crate::computer::live_vision::ClickRead {
                #[cfg(windows)]
                gallery: None,
                image: std::sync::Arc::new(image::DynamicImage::new_rgba8(1, 1)),
                jpeg: String::new(),
                target: crate::computer::WindowTarget::DESKTOP,
                geometry: crate::computer::WindowGeometry { rect: (0.,0.,800.,600.), scale: 1. },
                text: tokio::spawn(async { Err("old OCR read".into()) }),
                controls: None,
            }),
            ..Default::default()
        };
        turn.receive(&json!({"type":"input_audio_buffer.speech_started","item_id":"next"})).unwrap();
        assert!(turn.read.is_none());
    }

    fn call(args: &str) -> Value {
        json!([{"type":"function_call","name":"desktop_request","arguments":args,"call_id":"c"}])
    }

    #[test]
    fn omni_logs_sent_frames_separately_from_provider_video_usage() {
        let mut turn = OmniTurn::default();
        turn.receive(&json!({"type":"input_audio_buffer.speech_started","item_id":"one"})).unwrap();
        turn.frames_sent = 1;
        turn.frame_skips.insert("画面未变化".into(), 2);
        let missing = turn.response_log(&json!({"usage":{"input_tokens_details":{"audio_tokens":14}}}));
        assert_eq!(missing["frame_attempts"], 3);
        assert_eq!(missing["frames_sent"], 1);
        assert_eq!(missing.get("video_tokens"), Some(&Value::Null));
        for n in [0, 152] {
            let entry = turn.response_log(&json!({"usage":{"input_tokens_details":{"video_tokens":n}}}));
            assert_eq!(entry["video_tokens"], n);
        }
        turn.receive(&json!({"type":"input_audio_buffer.speech_started","item_id":"two"})).unwrap();
        assert_eq!(turn.response_log(&Value::Null)["frame_attempts"], 0);
    }

    #[test]
    fn next_carries_the_voice_goal_to_a_new_frame_without_input() {
        let output = json!([
            {"type":"function_call","name":"next","arguments":"{\"goal\":\"查看结果\"}","call_id":"n"},
            {"type":"function_call","name":"press_key","arguments":"{\"key\":\"a\"}"}
        ]);
        let (requests, receipts) = omni_output(&output);
        assert_eq!(requests[0].goal, "查看结果");
        assert!(requests[0].direct.is_empty());
        assert_eq!(receipts.len(), 1);
    }

    #[test]
    fn only_voice_desktop_calls_take_the_complete_goal() {
        let voice = omni_settings();
        let visual = realtime::local_settings(&json!({}));
        for tool in realtime::desktop_tools() {
            let name = &tool["function"]["name"];
            for (settings, expected) in [(&voice, true), (&visual, false)] {
                let params = &settings["session"]["tools"].as_array().unwrap().iter()
                    .find(|f| f["function"]["name"] == *name).unwrap()["function"]["parameters"];
                assert_eq!(params["properties"]["goal"].is_object(), expected);
                assert_eq!(params["required"].as_array().unwrap().contains(&json!("goal")), expected);
                assert!(params["properties"].get("reply_to_task").is_none());
            }
        }
        for settings in [voice, visual] {
            assert!(!settings.to_string().contains("update_tasks"));
        }
    }

    #[test]
    fn spoken_intent_and_click_are_kept_together_when_focus_changes() {
        for (args, expected) in [
            (json!({"name":"关闭按钮","goal":"关闭刚打开的文档窗口"}), "关闭刚打开的文档窗口"),
            (json!({"name":"关闭按钮"}), "好，我把文档关掉。"),
        ] {
            let mut s = Session::new(1,"文档".into());
            let output = json!([
                {"type":"message","content":[{"text":"好，我把文档关掉。"}]},
                {"type":"function_call","name":"click","arguments":args.to_string(),"call_id":"c"}
            ]);
            s.queue_turn("mic", "关掉它。".into(), None, omni_output(&output).0);
            assert!(s.apply_ready().is_none());
            let run = s.poll().unwrap();
            assert_eq!(run.goal, expected);
            assert_eq!(run.direct[0].recorded_args(), json!({"name":"关闭按钮"}));
            let state = json!({"本轮目标（模型理解）":run.goal,"用户原话（时间正序）":s.dialogue.user_history,
                "当前前台窗口":{"title":"演示文稿"}});
            let prompt = realtime::local_settings(&state);
            let text = prompt["session"]["instructions"].as_str().unwrap();
            assert!(text.contains("关掉它。") && text.contains(expected) && text.contains("演示文稿"));
            assert!(s.view().result.is_empty());
        }
    }

    #[test]
    fn omni_can_open_an_app_from_the_desktop_without_a_spoken_reply() {
        let mut s = Session::new(17, "桌面".into());
        let output = json!([
            {"type":"function_call","name":"switch_app","arguments":r#"{"app_name":"Chrome"}"#,"call_id":"a"},
            {"type":"message","content":[{"text":"已打开"}]}
        ]);
        let (decisions, receipts) = omni_output(&output);
        assert!(receipts.is_empty());
        s.queue_turn("mic", "打开 Chrome".into(), None, decisions);
        assert!(s.apply_ready().is_none());
        let run = s.poll().unwrap();
        assert!(run.omni);
        assert_eq!(run.direct.len(), 1);
        assert_eq!(run.direct[0].name, "switch_app");
        assert_eq!(run.direct[0].args, json!({"app_name":"Chrome"}));
        assert!(s.view().feedback.is_empty());
    }

    #[test]
    fn all_voice_actions_start_realtime_work_on_the_original_goal() {
        for (name, params) in [
            ("click", json!({"name":"目录"})),
            ("drag", json!({"from_x":80,"from_y":312,"to_x":950,"to_y":636,"hold_ms":460})),
            ("scroll", json!({"direction":"down","amount":2})),
            ("switch_app", json!({"app_name":"Chrome"})),
            ("type_text", json!({"text":" 你好，Fairy ","replace":true,"press_enter":false})),
            ("press_key", json!({"key":"a","modifiers":["ctrl"]})),
        ] {
            let output = json!([{"type":"function_call","name":name,"arguments":params.to_string(),"call_id":"a"}]);
            let mut s = Session::new(1,"桌面".into());
            let original = "打开 Chrome，进入文档，查看版本号";
            s.queue_turn("mic",original.into(),None,omni_output(&output).0);
            assert!(s.apply_ready().is_none());
            let run = s.poll().unwrap();
            assert!(run.omni);
            assert_eq!(run.goal, original);
            assert_eq!(run.direct.len(),1);
            assert_eq!(run.direct[0].args,params);
            assert!(s.poll().is_none());
            s.finish(run, Ok("已完成".into()));
            assert!(s.poll().is_none());
        }
    }

    #[test]
    fn an_incomplete_spoken_acknowledgment_does_not_replace_the_goal() {
        let mut s = Session::new(1, "桌面".into());
        let output = json!([
            {"type":"message","content":[{"text":"好，这就切回浏览器。"}]},
            {"type":"function_call","name":"switch_app","arguments":r#"{"app_name":"浏览器","goal":"在浏览器新标签中打开网页并复制标题"}"#,"call_id":"c"}
        ]);
        s.queue_turn("mic","回去开个新标签看那个网页，再复制标题".into(),None,omni_output(&output).0);
        s.apply_ready();
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "在浏览器新标签中打开网页并复制标题");
        assert_eq!(run.direct[0].args,json!({"app_name":"浏览器"}));
        assert!(s.view().feedback.is_empty());
    }

    #[test]
    fn action_receipts_stay_internal_and_failed_actions_still_surface() {
        let mut s = Session::new(17, "Edge".into());
        let output = json!([
            {"type":"message","content":[{"text":"好，我现在帮你打开。"}]},
            {"type":"function_call","name":"click","arguments":r#"{"name":"详情"}"#,"call_id":"click"}
        ]);
        s.queue_turn("mic","打开详情".into(),None,omni_output(&output).0);
        assert!(s.apply_ready().is_none());
        let run = s.poll().unwrap();
        s.step(&run.key, "点击详情", None);
        s.step(&run.key, "", Some(true));
        assert!(s.view().feedback.is_empty());
        assert!(s.view().result.is_empty());
        assert!(s.matches_run(&run.key));
        let next = s.hear("keyboard","打开设置".into(),None).unwrap();
        assert_eq!(next.context["last_step"], "点击详情（工具返回成功）");
        assert!(next.context["last_reply"].is_null());
        assert_eq!(next.context["result"], "");
        let (_, notice) = s.resolve_voice(next.id, Ok(r#"{"goal":"打开设置","reply":"好的"}"#));
        assert!(notice.is_none());
        s.finish(run, Err("已中断".into()));
        let run = s.poll().unwrap();
        s.finish(run, Err("没有匹配的控件".into()));
        assert_eq!(s.view().feedback, "没有匹配的控件");
    }

    #[test]
    fn both_realtime_and_executor_replies_reach_the_bar_without_an_answer_flag() {
        let mut s = Session::new(17, "Edge".into());
        let change = call(r#"{"goal":"查询下载进度"}"#);
        s.queue_turn("mic","下载到多少了？".into(),None,omni_output(&change).0);
        assert!(s.apply_ready().is_none());
        let run = s.poll().unwrap();
        assert!(run.omni);
        s.finish(run, Ok("进度是 60%".into()));
        assert_eq!(s.view().feedback, "进度是 60%");
        let next = s.hear("keyboard","暂停下载".into(),None).unwrap();
        s.resolve_voice(next.id, Ok(r#"{"goal":"暂停下载"}"#));
        let mut run = s.poll().unwrap();
        run.omni = false;
        let reply = "有两项下载。你想暂停哪一项？";
        s.finish(run, Ok(reply.into()));
        assert_eq!(s.view().feedback, reply);
    }

    #[test]
    fn omni_pointer_uses_one_writer_and_cannot_replay_after_interruption() {
        let (mut s, previous) = start();
        let reply = json!([
            {"type":"function_call","name":"scroll","arguments":r#"{"direction":"up","amount":2}"#,"call_id":"s"},
            {"type":"function_call","name":"click","arguments":r#"{"name":"下一页"}"#,"call_id":"c"}
        ]);
        let (d, immediate) = omni_output(&reply);
        assert!(immediate.is_empty());
        s.queue_turn("mic","往上滚再点下一页".into(),None,d);
        s.apply_ready();
        assert!(previous.stop.load(Ordering::SeqCst));
        assert!(s.poll().is_none());
        s.finish(previous, Ok("过期的结论".into()));
        let run = s.poll().unwrap();
        assert!(run.omni);
        assert_eq!(run.direct[0].args, json!({"direction":"up","amount":2}));
        assert_eq!(run.direct[1].args, json!({"name":"下一页"}));
        assert_eq!(run.goal,"往上滚再点下一页");
        assert!(s.dispatch_ready(&run.key).unwrap());
        s.park(Phase::Paused);
        assert!(s.dispatch_ready(&run.key).is_err());
        s.finish(run, Err("已中断".into()));
        s.queue_turn("mic","继续".into(),None,omni_output(&call(r#"{"action":"resume"}"#)).0);
        s.apply_ready();
        assert!(s.poll().unwrap().direct.is_empty());
    }

    #[test]
    fn omni_invalid_actions_never_reach_the_task_queue() {
        for (name,args) in [("scroll","{}"), ("click",r#"{"x":3}"#), ("click",r#"{"name":" "}"#),
            ("drag",r#"{"from_x":3,"from_y":4,"to_x":5}"#),
            ("switch_app","{}"), ("switch_app",r#"{"app_name":" "}"#), ("run_steps","{}"), ("type_text","{}")] {
            let calls = json!([{"type":"function_call","name":name,"arguments":args,"call_id":"bad"}]);
            let (changes, receipts) = omni_output(&calls);
            assert!(changes.is_empty());
            assert!(receipts[0].1.as_ref().unwrap()["error"].is_string());
        }
    }

    #[test]
    fn omni_combines_text_and_tool_and_reports_when_nothing_was_paused() {
        let mut output = call(r#"{"action":"pause"}"#);
        output.as_array_mut().unwrap().insert(0,json!({"type":"message","content":[{"text":"好，暂停。"}]}));
        let (changes, _) = omni_output(&output);
        assert_eq!(changes.len(), 1);
        let mut s = Session::new(1, "计算器".into());
        s.queue_turn("mic", "先暂停".into(), None, changes);
        assert_eq!(s.apply_ready().unwrap(), "当前没有进行中的操作。");
        assert!(s.poll().is_none());
        assert_eq!(s.dialogue.user_history.len(), 1);
    }

    #[test]
    fn cancelled_response_does_not_apply_a_partial_tool_call() {
        let mut turn = OmniTurn { response_id: "reply".into(), ..Default::default() };
        let done = json!({"type":"response.done","response":{"id":"reply","status":"cancelled",
            "output":call(r#"{"action":"cancel"}"#)}});
        assert!(turn.receive(&done).unwrap());
        assert!(turn.response.is_none());
    }

    #[test]
    fn keyboard_and_microphone_schedule_the_same_first_action() {
        let output = json!([{"type":"function_call","name":"switch_app","call_id":"s",
            "arguments":r#"{"app_name":"编辑器","goal":"打开编辑器"}"#}]);
        let mut typed = Session::new(1, "桌面".into());
        let turn = typed.hear("keyboard", "打开它".into(), None).unwrap();
        let decision = omni_output(&output).0.pop().unwrap();
        typed.resolve_turn(turn.id, Ok(decision), None);
        let mut spoken = Session::new(2, "桌面".into());
        spoken.queue_turn("mic", "打开它".into(), None, omni_output(&output).0);
        spoken.apply_ready();
        for s in [&mut typed, &mut spoken] {
            let run = s.poll().unwrap();
            assert_eq!(run.goal, "打开编辑器");
            assert_eq!(run.direct.len(), 1);
            assert_eq!(run.direct[0].name, "switch_app");
            assert_eq!(run.direct[0].args, json!({"app_name":"编辑器"}));
            assert_eq!(s.dialogue.user_history[0]["text"], "打开它");
        }
    }

    #[test]
    fn input_order_is_preserved_across_keyboard_and_microphone() {
        let mut s = Session::new(1,"桌面".into());
        let a = s.hear("keyboard", "找一张图".into(), None).unwrap();
        let output = call(r#"{"goal":"查找一张夜景图"}"#);
        s.queue_turn("mic","要夜景".into(),None,omni_output(&output).0);
        assert!(s.apply_ready().is_none());
        assert!(s.poll().is_none());
        s.resolve_voice(a.id,Ok(r#"{"goal":"找一张图"}"#));
        assert_eq!(s.poll().unwrap().goal, "查找一张夜景图");
        assert_eq!(s.dialogue.user_history[0]["text"], "找一张图");
        assert_eq!(s.dialogue.user_history[1]["text"], "要夜景");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn warmup_only_follows_its_own_authorized_utterance() {
        let mut s = Session::new(17, "Chrome".into());
        s.dialogue.warmup = Some(Default::default());
        assert!(s.poll().is_none());
        let first = s.hear("mic", "请帮我取图".into(), None).unwrap();
        assert_eq!(s.view().activity, Activity::Working);
        s.dialogue.warmup = Some(Default::default());
        assert!(s.hear("mic", "小陈你等下".into(), None).is_none());
        s.resolve_voice(first.id, Ok(r#"{"goal":"请帮我取图"}"#));
        s.resolve_voice(
            first.id + 1,
            Ok(r#"{}"#),
        );
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "请帮我取图");
        assert!(run.checkpoint.warmup.is_some());
        s.finish(run, Ok("完成".into()));
        s.enqueue("下一个任务".into()).unwrap();
        assert!(s.poll().unwrap().checkpoint.warmup.is_none());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn stopping_discards_partial_and_routing_reads() {
        let mut s = Session::new(17, "Chrome".into());
        s.dialogue.warmup = Some(Default::default());
        let first = s.hear("mic", "请帮我取图".into(), None).unwrap();
        assert_eq!(s.view().activity, Activity::Working);
        s.dialogue.warmup = Some(Default::default());
        s.stop();
        assert!(s.dialogue.warmup.is_none());
        s.resolve_voice(first.id, Ok(r#"{"goal":"请帮我取图"}"#));
        assert!(s.poll().is_none());
    }
    #[test]
    fn side_conversation_and_progress_checks_leave_the_writer_intact() {
        let (mut s, r) = start();
        let first = s
            .hear("mic", "小陈你先别发，等我一下".into(), None)
            .unwrap();
        assert!(s.dispatch_ready(&r.key).unwrap());
        assert!(s.hear("mic", "弄好没".into(), None).is_none());
        let next = s
            .resolve_voice(first.id, Ok(r#"{}"#))
            .0
            .unwrap();
        assert!(next.context.get("consecutive_asides").is_none());
        assert!(next.context.get("seconds_since_dialogue").is_none());
        assert!(!next.context.to_string().contains("小陈"));
        let result = s.resolve_voice(
            next.id,
            Ok(r#"{"reply":"在保存"}"#),
        );
        assert_eq!(result.1.as_deref(), Some("在保存"));
        assert!(!json!(s.view()).to_string().contains("小陈"));
        assert!(s.dispatch_ready(&r.key).unwrap());
        assert!(s.poll().is_none());
    }
    #[test]
    fn uncertainty_asks_without_acting_or_interrupting() {
        let (mut s, r) = start();
        let turn = s.hear("mic", "另一个呢".into(), None).unwrap();
        let (_, reply) = s.resolve_voice(turn.id, Ok(r#"{"reply":"你指哪一个？"}"#));
        assert!(reply.is_some());
        assert!(s.inbox.is_none());
        assert!(!r.stop.load(Ordering::SeqCst));
    }

    #[test]
    fn pause_preserves_goal_cancel_retires_and_stale_decision_cannot_restart() {
        let (mut s, r) = start();
        let turn = s.hear("mic", "先暂停".into(), None).unwrap();
        s.resolve_voice(turn.id, Ok(r#"{"action":"pause"}"#));
        s.finish(r, Ok("过期".into()));
        assert_eq!(s.view().phase, Some(Phase::Paused));
        assert!(s.poll().is_none());
        send(&mut s, "继续吧", "resume");
        let r = s.poll().unwrap();
        assert_eq!(r.goal, "保存这份文稿");
        send(&mut s, "这份文稿不用处理了", "cancel");
        s.finish(r, Ok("过期".into()));
        assert_eq!(s.view().phase, Some(Phase::Cancelled));
        let a = s.hear("mic", "把它删掉".into(), None).unwrap();
        s.stop();
        s.resolve_voice(a.id, Ok(r#"{"goal":"请帮我取图"}"#));
        assert!(s.poll().is_none());
    }
    #[test]
    fn bad_output_does_not_promote_a_transcript_to_a_command() {
        let (mut s, r) = start();
        for raw in [Ok("error"), Ok(r#"{"action":"task"}"#), Err("timeout")] {
            let a = s.hear("mic", "别弄了".into(), None).unwrap();
            assert!(s.resolve_voice(a.id, raw).1.is_some());
            assert!(s.dispatch_ready(&r.key).unwrap());
            assert!(!json!(s.view()).to_string().contains("别弄了"));
        }
    }
}
