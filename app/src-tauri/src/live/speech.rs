//! Resolve complete user turns before handing work to the executor. Keep ignored turns
//! out of executor prompts and dialogue history. Only accepted turns log the original text.
use super::*;
use crate::live::{self, Trace, trace};
use serde::Deserialize;
use serde_json::Value;

#[path = "realtime.rs"]
pub(crate) mod realtime;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action { Pause, Resume, Cancel }

#[derive(Default, Deserialize)]
struct Decision {
    #[serde(skip)]
    direct: Vec<realtime::DirectCall>,
    responsive: Option<bool>,
    action: Option<Action>,
    #[serde(default)]
    reply: String,
    #[serde(flatten)]
    changes: Changes,
}

pub(in crate::live) const PROMPT: &str = r#"你是 Fairy，和用户对话，桌面执行器负责操作电脑。语音转写可能有误，保留用户指定的数字、标识和原文。
只输出本次变化的 JSON。旁聊和噪声返回 {}。操作请求用行动回应，不复述安排或确认完成。只有用户确实提问时才用 reply 直接回答。任务的最终答复会显示给用户。
新任务 {"create":["用户要求"]} 排在前面。修改任务 {"task":任务编号,"add":["新增要求"],"withdraw":[撤销的要求编号]}。未改动的项保留。unmet 为用户已同意不做的项 [{"id":要求编号,"reason":"原因"}]。
order 调整已有任务的编号顺序，references 是素材来源任务编号。action 是字符串，pause 暂停、cancel 取消、resume 继续。task 是任务编号，省略时指当前任务。requirement_id 是任务内的要求编号。responsive 为 true 时用轻量推理，false 时用常规推理。"#;

#[derive(Default)]
pub(in crate::live) struct Dialogue {
    #[cfg(any(windows, target_os = "macos"))]
    warmup: Option<crate::computer::live_warmup::Warmup>,
    queue: VecDeque<Final>,
    next: u64,
    pub(super) user_history: Vec<Value>,
    last_reply: Option<Value>,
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

// Task numbers and requirement numbers are the identifiers the dialogue can edit.
pub(in crate::live) fn dialogue_text(context: &Value) -> String {
    let mut lines = vec![format!("操作系统　{}", std::env::consts::OS)];
    if let Some(front) = context["foreground"].as_str() { lines.push(format!("前台　{front}")); }
    realtime::desktop_lines(context, &mut lines);
    if let Some(earlier) = context["早先对话"].as_str() { lines.push(format!("早先对话　{earlier}")); }
    if let Some(history) = context["user_history"].as_array() {
        lines.extend(realtime::user_lines(history, ""));
    }
    for note in context["memo"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        lines.push(format!("备忘　{note}"));
    }
    let current = &context["current"];
    for task in std::iter::once(current).chain(context["other_tasks"].as_array().into_iter().flatten()) {
        let Some(id) = task["task"].as_u64() else { continue };
        let label = if task["task"] == current["task"] { "当前任务" } else { "其他任务" };
        let phase = match task["phase"].as_str() {
            Some("running") => "进行中", Some("paused") => "已暂停", Some("question") => "等待回答",
            Some("partial") => "部分完成", Some("cancelled") => "已取消", Some("failed") => "失败",
            _ => "已结束",
        };
        lines.push(format!("{label} {id}（{phase}）{}", task["goal"].as_str().unwrap_or_default()));
        for item in task["requirements"].as_array().into_iter().flatten() {
            let state = match item["status"].as_str() {
                Some("withdraw") => "已撤销", Some("unmet") => "用户同意不做", _ => "要求",
            };
            let reason = item["reason"].as_str().unwrap_or_default();
            lines.push(format!("  {state} {}　{} {reason}", item["requirement_id"], item["text"]));
        }
    }
    if let Some(note) = current["progress"]["note"].as_str() { lines.push(format!("任务笔记　{note}")); }
    let receipt = &current["progress"]["receipt"];
    if receipt.is_object() {
        lines.push(format!("最近操作　{}", realtime::action_line(receipt)));
    } else if let Some(step) = current["last_step"].as_str() {
        lines.push(format!("最近操作　{step}"));
    }
    if let Some(q) = context["waiting_for"].as_str().filter(|q| !q.is_empty()) {
        lines.push(format!("当前任务等用户回答　{q}"));
    }
    let last = &context["last_result"];
    if let Some(text) = last["result"].as_str() { lines.push(format!("任务 {} 上次结果　{text}", last["task"])); }
    if let Some(reply) = context["last_reply"]["reply"].as_str() { lines.push(format!("上次答复　{reply}")); }
    if let Some(text) = context["speech"].as_str() {
        let source = if context["source"] == "keyboard" { "键盘" } else { "语音" };
        lines.push(format!("本次{source}输入　{text}"));
    }
    lines.join("\n")
}

fn parse(raw: &str) -> Option<Decision> {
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
        self.speaking || !self.dialogue.queue.is_empty()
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
    fn task_context(&self) -> Value {
        let current = self.current();
        let task = current.map(|j| {
            json!({"task":j.id,"requirements":j.history.todo.items,"phase":j.card.phase,
                "progress":j.history.progress(),"last_step":j.card.actions().next_back()})
        });
        let others = self.jobs.iter().filter(|j| Some(j.id) != current.map(|c| c.id))
            .map(|j| {
                if j.terminal() {
                    json!({"task":j.id,"phase":j.card.phase,"goal":j.card.objective})
                } else {
                    json!({"task":j.id,"phase":j.card.phase,"requirements":j.history.todo.items})
                }
            }).collect::<Vec<_>>();
        json!({"操作系统":std::env::consts::OS,"current":task,"other_tasks":others,"waiting_for":self.question(),
            "last_result":self.last_result(),"memo":self.current_memo()})
    }
    fn voice_input(&self) -> Option<Input> {
        let q = &self.dialogue;
        let turn = q.queue.front()?;
        let front = crate::context::probe_ambient();
        let foreground = if front.is_self || front.app.is_empty() { &self.foreground } else { &front.app };
        let mut context = self.task_context();
        context["foreground"] = json!(foreground);
        context["user_history"] = json!(q.user_history);
        context["last_reply"] = json!(q.last_reply);
        context["turn"] = json!(turn.id);
        context["source"] = json!(if turn.recording == "keyboard" { "keyboard" } else { "voice" });
        context["speech"] = json!(turn.text);
        Trace::session(self.id).event("voice_decision_started", json!({
            "ticket":turn.id,"bytes":turn.text.len(),"waiting":!self.question().is_empty(),
            "queue_ms":turn.at.elapsed().as_millis(),"slot":"agent","requested_effort":"low"
        }));
        Some(Input {
            id: turn.id,
            context,
        })
    }
    pub(in crate::live) fn resolve_voice(
        &mut self,
        id: u64,
        raw: Result<&str, &str>,
    ) -> (Option<Input>, Option<String>) {
        if !self.has_turn(id) {
            return (None, None);
        }
        let turn = self.dialogue.queue.front_mut().unwrap();
        let log = Trace::session(self.id);
        if let Some(d) = raw.ok().and_then(parse) {
            log.record("voice_decision", json!({"ticket":id,"action":d.action,
                "elapsed_ms":turn.at.elapsed().as_millis()}), || json!({
                "raw":trace::raw_decision(raw.ok())
            }));
            turn.ready.push(d);
        } else {
            log.record(
                "voice_decision_failed",
                json!({"ticket":id,"error":raw.err().unwrap_or("invalid_decision"),
                "elapsed_ms":turn.at.elapsed().as_millis()}),
                || json!({"raw":trace::raw_decision(raw.ok())}),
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
            turn.ready.retain(|d| d.action.is_some() || !d.changes.is_empty() || !d.reply.trim().is_empty()
                || !d.direct.is_empty());
            if !turn.ready.is_empty() {
                let source = if turn.recording == "keyboard" { "键盘输入" } else { "语音转写，可能存在识别错误" };
                self.dialogue.user_history.push(json!({"turn":id,"source":source,"text":turn.text}));
            }
            for d in std::mem::take(&mut turn.ready) {
                log.record("input_received", json!({"source":if turn.recording=="keyboard" {"keyboard"} else {"voice"},
                    "bytes":turn.text.len(),"target":trace::window(turn.target),"recording":turn.recording,
                    "ticket":id,"action":d.action}), ||json!({"text":turn.text,"changes":d.changes}));
                notice = self.apply_voice(d, &mut turn).or(notice);
            }
            log.record("voice_decision_applied", json!({"ticket":id,"pending":usize::from(self.inbox.is_some()),
                "notice":notice.is_some()}), || json!({"notice":notice}));
        }
        notice
    }

    fn apply_voice(&mut self, mut d: Decision, turn: &mut Final) -> Option<String> {
        let current = self.current().map(|j| j.id);
        if d.changes.is_empty() && d.action.is_none() && !d.direct.is_empty() {
            if let Some(task) = d.direct.iter().find_map(|call| call.reply_to_task) {
                d.changes.task = Some(task);
                d.changes.add.push(turn.text.clone());
            } else {
                d.changes.create.push(turn.text.clone());
            }
        }
        if let (Some(Action::Resume), Some(id)) = (d.action, d.changes.task) {
            d.changes.order.insert(0, id);
        }
        let task = if !d.changes.is_empty() || d.action == Some(Action::Resume) {
            let id = match self.queue_goal(d.changes, turn.target, d.responsive) {
                Ok(id) => id,
                Err(error) => {
                    self.feedback = error.clone();
                    return Some(error);
                }
            };
            if self.current().is_some_and(|j| j.id == id) && let Some(line) = self.inbox.as_mut() {
                line.direct = d.direct;
                #[cfg(any(windows, target_os = "macos"))]
                { line.warmup = turn.warmup.take(); }
            }
            Some(id)
        } else {
            d.action.and(current)
        };
        if let Some(j) = task.and_then(|id| self.jobs.iter().find(|j| j.id == id)) {
            self.memo_events.push_back(json!({
                "用户":turn.text, "任务":j.id, "本轮目标":j.card.objective,
                "操作":d.action, "原任务":current
            }));
        }
        let reply = match d.action {
            Some(Action::Pause | Action::Cancel) if current.is_none() => "当前没有进行中的任务。",
            Some(Action::Pause) => {
                self.park(current, Phase::Paused);
                ""
            }
            Some(Action::Cancel) => {
                self.park(current, Phase::Cancelled);
                ""
            }
            _ if task.is_some() => "",
            _ => d.reply.trim(),
        };
        if reply.is_empty() { return None; }
        self.dialogue.last_reply = Some(json!({"turn":turn.id,"reply":reply}));
        self.feedback = reply.to_owned();
        Some(reply.into())
    }
}

fn omni_settings() -> Value {
    let mut tools = realtime::desktop_tools();
    for tool in &mut tools {
        let props = &mut tool["function"]["parameters"]["properties"];
        props["reply_to_task"] = json!({
            "type":"integer","description":"用户答复的问题所对应的任务编号。独立请求省略。"
        });
    }
    let list = |description: &str, kind: &str| json!({
        "description":description,"type":"array","items":{"type":kind}
    });
    tools.push(json!({"type":"function","function":{
        "name":"update_tasks",
        "description":"创建或调整任务，可指代画面内容。返回任务状态。",
        "parameters":{"type":"object","properties":{
            "create":list("新任务要求","string"),
            "task":{"type":"integer","description":"当前或其他任务的编号"},
            "responsive":crate::computer::live_todo::responsive_schema(),
            "add":list("追加到 task 的新要求，含已完成任务的后续操作","string"),
            "withdraw":list("撤回的要求编号","integer"),
            "order":list("任务编号顺序","integer"),
            "references":list("素材来源任务编号","integer"),
            "unmet":{"description":"用户同意不做的要求，id 为要求编号","type":"array","items":{"type":"object",
                "properties":{"id":{"type":"integer"},"reason":{"type":"string"}},"required":["id","reason"]}},
            "action":{"description":"暂停当前任务、恢复暂停的 task 或取消当前任务","type":"string","enum":["pause","resume","cancel"]}
        }}
    }}));
    json!({"type":"session.update","session":{
        "modalities":["text"],
        "input_audio_transcription":{"model":"qwen3-asr-flash-realtime"},
        "turn_detection":{"type":"server_vad"},
        "video":{"input":{"representation_compact":"normal"}},
        "tools":tools
    }})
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
                return Err(format!("千问语音转写失败：{}", event["error"]["message"]));
            }
            "response.created" if !self.speaking => {
                self.response_id = event["response"]["id"].as_str().unwrap_or_default().into();
            }
            "response.done" if event["response"]["id"] == self.response_id => {
                let response = &event["response"];
                match response["status"].as_str() {
                    Some("completed") => self.response = Some(response.clone()),
                    Some("cancelled") => return Ok(true),
                    _ => return Err(format!("千问响应失败：{}", response["status_details"])),
                }
            }
            // A receipt already in flight can cross the server's speech_started.
            // Qwen rejects just that receipt and keeps the voice socket open.
            "error" if event["error"]["param"] == "call_id"
                && event["error"]["message"].as_str().is_some_and(|m| m.starts_with("Unknown function call id: ")) =>
                return Ok(false),
            "error" => return Err(format!("千问实时接口：{}", event["error"]["message"])),
            _ => {}
        }
        Ok(self.transcript.is_some() && self.response.is_some())
    }
}

fn omni_output(output: &Value) -> (Vec<Decision>, Vec<(&Value, Option<Value>)>) {
    let mut decisions = Vec::new();
    let mut calls = Vec::new();
    let mut receipts = Vec::new();
    for item in output.as_array().into_iter().flatten() {
        if item["type"] == "function_call" {
            let result = match realtime::direct_call(item) {
                Ok(Some(call)) => {
                    calls.push(call);
                    continue;
                }
                Ok(None) if item["name"] == "update_tasks" => {
                    let args = item["arguments"].as_str().unwrap_or_default();
                    let Ok(d) = serde_json::from_str::<Decision>(args) else {
                        receipts.push((&item["call_id"], Some(json!({"error":"任务参数无效"}))));
                        continue;
                    };
                    if d.action.is_none() && d.changes.is_empty() {
                        receipts.push((&item["call_id"], Some(json!({"error":"没有任务变化"}))));
                        continue;
                    }
                    decisions.push(d);
                    None
                }
                Err(error) => Some(json!({"error":error})),
                _ => Some(json!({"error":"未知工具"})),
            };
            receipts.push((&item["call_id"], result));
        }
    }
    if !calls.is_empty() {
        if decisions.is_empty() { decisions.push(Decision::default()); }
        decisions.last_mut().unwrap().direct = calls;
    } else if receipts.is_empty() {
        let reply = realtime::message_text(output);
        if !reply.trim().is_empty() {
            decisions.push(Decision { reply, ..Default::default() });
        }
    }
    (decisions, receipts)
}

#[derive(Default)]
struct OmniHistory {
    // All server items in a turn, including assistant calls and their receipts.
    recent: VecDeque<(Vec<String>, String)>,
    earlier: String,
    new_chars: usize,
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
            self.new_chars += line.chars().count();
            self.earlier.push_str(&line);
        }
        expired
    }

    fn apply_summary(&mut self, bytes: usize, summary: Option<String>) {
        // More turns can have arrived while the model was working on this prefix.
        if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty() && s.len() < bytes) {
            self.earlier.replace_range(..bytes, &format!("摘要 {s}\n"));
        }
    }
}

async fn summarize_dialogue(app: &tauri::AppHandle, text: String) -> (usize, Option<String>) {
    use tauri::Manager;
    let st = app.state::<crate::App>();
    let cfg = st.turn_cfg.lock().unwrap().clone();
    let messages = vec![
        json!({"role":"system","content":r#"将早先的对话和已有摘要合并为简短的上下文，保留后续指代需要的事实。返回 JSON {"summary":"摘要"}。"#}),
        json!({"role":"user","content":text}),
    ];
    let result = st.llm.complete_json_once(&cfg, &cfg.model, messages).await;
    (text.len(), result.and_then(|v| v["summary"].as_str().map(str::to_owned)))
}

pub(crate) async fn omni(
    app: &tauri::AppHandle, session: u64, id: &str, key: String,
    mut audio: tokio::sync::mpsc::Receiver<Vec<u8>>, events: tauri::ipc::Channel<crate::voice::Event>,
) -> Result<(), String> {
    use crate::voice::Event;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::StreamExt;
    use tauri::Manager;

    let mut socket = realtime::connect(&key).await?;
    let send = |e| events.send(e).map_err(|_| "语音输入窗口已关闭");
    let log = Trace::session(session);
    let mut ready = false;
    let mut closing = false;
    let mut turn = OmniTurn::default();
    let mut history = OmniHistory::default();
    let mut summaries = futures_util::stream::FuturesUnordered::new();
    let mut delivered = futures_util::stream::FuturesUnordered::new();
    let mut last_frame = String::new();
    let mut next_frame = Instant::now();
    let service = app.state::<live::Service>();
    let mut instructions = String::new();
    let mut revision = 0;
    let mut names = Value::Null;
    let mut refresh = true;

    loop {
        // Omni takes the instructions at voice onset, before speech_started is delivered.
        let changed = service.1.notified();
        if refresh && turn.item.is_empty() && !closing {
            refresh = false;
            let mut context = service.0.lock().unwrap().session.as_ref()
                .filter(|s| s.id == session).ok_or("协作会话已结束")?.task_context();
            #[cfg(windows)]
            if let Some(vision) = live::vision(app) {
                vision.add_desktop_names(crate::computer::live_front(), &mut context);
            }
            if !history.earlier.is_empty() {
                context["早先对话"] = json!(history.earlier);
            }
            let next = format!("{}\n{}{}用 update_tasks 创建或调整任务，可与桌面动作同轮调用。单独操作会新建任务。reply_to_task 将回答和操作送回对应任务。操作请求直接用行动回应，不做口头预告或完成确认。只有用户确实提问时才用文字回答。\n{}",
                realtime::COLLABORATION, realtime::COORDINATES, realtime::click_hint(), dialogue_text(&context));
            if instructions != next {
                let mut update = if instructions.is_empty() { omni_settings() } else { json!({"type":"session.update"}) };
                instructions = next;
                update["session"]["instructions"] = json!(instructions);
                socket.voice(&update).await?;
                revision += 1;
                names = realtime::name_counts(&context);
                log.event("omni_context", json!({"model":realtime::model(),"recording":id,"revision":revision,"names":names}));
            }
        }
        let event = tokio::select! {
            _ = changed => { refresh = true; continue; }
            Some(receipt) = delivered.next() => {
                let receipt: Value = receipt;
                socket.voice(&receipt).await?;
                continue;
            }
            Some((bytes, result)) = summaries.next() => {
                let before = history.earlier.len();
                history.apply_summary(bytes, result);
                refresh = true;
                log.event("omni_summary", json!({"before":before,"after":history.earlier.len()}));
                continue;
            }
            msg = socket.next() => msg?,
            packet = audio.recv(), if ready && !closing => {
                let pcm = match packet {
                    Some(pcm) => pcm,
                    None => {
                        closing = true;
                        if turn.item.is_empty() { break; }
                        if !turn.speaking { continue; }
                        // Let server VAD finalize the last utterance when the microphone stops.
                        vec![0; 32000]
                    }
                };
                socket.voice(&json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(pcm)})).await?;
                #[cfg(any(windows, target_os = "macos"))]
                if turn.speaking && Instant::now() >= next_frame {
                    let started = Instant::now();
                    let front = crate::computer::live_front();
                    let vision = live::vision(app);
                    let attempt = (|| {
                        let w = front.ok_or("没有前台窗口")?;
                        let (image, original) = vision.as_ref().ok_or("画面采集未启动")?.speech_frame(w)?;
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
                        socket.voice(&json!({"type":"input_image_buffer.append","image":frame})).await?;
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
        let finished = turn.receive(&event)?;
        match event["type"].as_str().unwrap_or_default() {
            "error" => log.record("omni_receipt_rejected", json!({}), || event["error"].clone()),
            "session.updated" => ready = true,
            "conversation.item.created" => history.created(&event["item"]),
            "input_audio_buffer.speech_started" => {
                // Qwen retires outstanding call IDs at voice onset. Drop only the
                // reply listeners. Desktop actions still record their actual results.
                if realtime::model() == realtime::QWEN && !delivered.is_empty() {
                    log.event("omni_receipts_retired", json!({"count":delivered.len()}));
                    delivered.clear();
                }
                live::speech_started(app, session, id)?;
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
                    turn.read = turn.frame.take().map(|frame| v.prepare_click(app, frame, std::mem::take(&mut last_frame)));
                }
                log.event("omni_speech_stopped", json!({"item":turn.item,"frames_sent":turn.frames_sent,
                    "frame_skips":turn.frame_skips,"target":trace::window(turn.target)}));
            }
            "conversation.item.input_audio_transcription.delta" if event["item_id"] == turn.item => {
                let text = format!("{}{}",event["text"].as_str().unwrap_or_default(),event["stash"].as_str().unwrap_or_default());
                live::speech_partial(app,session,id,&text);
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
                if decisions.iter().any(|d| !d.changes.is_empty() && d.changes.create.is_empty()) {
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
            let output = error.unwrap_or_else(|| json!({"current_task":view.current,"feedback":view.feedback}));
            socket.voice(&realtime::output(call_id, output)).await?;
        }
        if closing { break; }
        for item in expired {
            socket.voice(&json!({"type":"conversation.item.delete","item_id":item})).await?;
        }
        if history.new_chars >= 1000 && summaries.is_empty() {
            history.new_chars = 0;
            summaries.push(summarize_dialogue(app, history.earlier.clone()));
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
        s.resolve_voice(turn.id, Ok(r#"{"create":["保存这份文稿"]}"#));
        let run = s.poll().unwrap();
        assert!(run.omni);
        let mut input = vec![
            json!({"role":"user","content":run.goal}),
            json!({"role":"tool","content":"已选中窗口 42"}),
        ];
        run.checkpoint.todo.remind(&mut input, Some("PowerPoint"), "");
        let request = json!(input).to_string();
        assert_eq!(request.matches(&run.goal).count(), 1);
        assert!(request.contains("键盘输入") && request.contains("已选中窗口 42"));
    }

    #[test]
    fn omni_keeps_two_turns_and_folds_only_the_summarized_prefix() {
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
        let pending = h.earlier.clone();
        h.apply_summary(sent.len(), None);
        h.apply_summary(sent.len(), Some("  ".into()));
        assert_eq!(h.earlier, pending);
        h.apply_summary(sent.len(), Some("数字1728".into()));
        assert_eq!(h.earlier, "摘要 数字1728\n用户 加一呢\nFairy 1729\n");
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
        json!([{"type":"function_call","name":"update_tasks","arguments":args,"call_id":"c"}])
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
    fn omni_exposes_the_same_desktop_and_task_tools_in_both_sessions() {
        let local = realtime::local_settings(&json!({"用户要求":"本轮目标"}));
        assert_eq!(Session::new(1, "桌面".into()).task_context()["操作系统"], std::env::consts::OS);
        assert!(local["session"]["instructions"].as_str().unwrap().contains(std::env::consts::OS));
        for (settings, voice) in [(omni_settings(), true), (local, false)] {
            let mut names = settings["session"]["tools"].as_array().unwrap().iter()
                .map(|t| {
                    let name = t["function"]["name"].as_str().unwrap();
                    let props = &t["function"]["parameters"]["properties"];
                    if name == "update_tasks" {
                        assert!(props.get("realtime_control").is_none());
                        assert!(props.get("executor").is_none());
                        assert!(props.get("answer").is_none());
                        assert_eq!(props["ask_executor"]["type"] == "string", !voice);
                        assert_eq!(props["progress"]["type"] == "string", !voice);
                    } else {
                        assert!(props.get("multi_step_task").is_none());
                        assert_eq!(props["reply_to_task"]["type"] == "integer", voice);
                    }
                    name
                }).collect::<Vec<_>>();
            names.sort();
            if realtime::model() == realtime::GEMINI {
                assert_eq!(names, ["click","click_area","drag","press_key","scroll","switch_app","type_text","update_tasks"]);
            } else {
                assert_eq!(names, ["click","drag","press_key","scroll","switch_app","type_text","update_tasks"]);
            }
        }
        assert_eq!(omni_settings()["session"]["turn_detection"]["type"], "server_vad");
        assert!(realtime::local_settings(&json!({"用户要求":"本轮目标"}))["session"]["turn_detection"].is_null());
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
            assert_eq!(s.jobs.len(),1);
            s.finish(run, Ok("已完成".into()));
            assert!(s.poll().is_none());
        }
    }

    #[test]
    fn direct_call_and_explicit_task_in_one_response_still_share_one_run() {
        let mut s = Session::new(2,"桌面".into());
        let mut output = call(r#"{"create":["访问文档"]}"#);
        output.as_array_mut().unwrap().insert(0,json!({"type":"function_call","name":"switch_app",
            "arguments":r#"{"app_name":"Chrome"}"#,"call_id":"a"}));
        s.queue_turn("mic","打开 Chrome，访问文档".into(),None,omni_output(&output).0);
        s.apply_ready();
        let run = s.poll().unwrap();
        assert!(run.omni);
        assert_eq!(run.direct.len(), 1);
        assert_eq!(s.jobs.len(),1);
        let mut input = Vec::new();
        run.checkpoint.todo.remind(&mut input, Some("桌面"), "");
        assert!(input[0]["content"].as_str().unwrap().contains("打开 Chrome，访问文档"));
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
        s.step(&run.key, "click", Some(true));
        assert!(s.view().feedback.is_empty());
        assert!(s.view().tasks[0].result.is_empty());
        assert!(s.matches_run(&run.key));
        let next = s.hear("keyboard","打开设置".into(),None).unwrap();
        assert!(next.context["last_reply"].is_null());
        assert!(next.context["last_result"].is_null());
        let (_, notice) = s.resolve_voice(next.id, Ok(r#"{"create":["打开设置"],"reply":"好的"}"#));
        assert!(notice.is_none());
        s.finish(run, Err("已中断".into()));
        let run = s.poll().unwrap();
        s.finish(run, Err("没有匹配的控件".into()));
        assert_eq!(s.view().feedback, "没有匹配的控件");
    }

    #[test]
    fn both_realtime_and_executor_replies_reach_the_bar_without_an_answer_flag() {
        let mut s = Session::new(17, "Edge".into());
        let change = call(r#"{"create":["查询下载进度"]}"#);
        s.queue_turn("mic","下载到多少了？".into(),None,omni_output(&change).0);
        assert!(s.apply_ready().is_none());
        let run = s.poll().unwrap();
        assert!(run.omni);
        s.finish(run, Ok("进度是 60%".into()));
        assert_eq!(s.view().feedback, "进度是 60%");
        let next = s.hear("keyboard","暂停下载".into(),None).unwrap();
        s.resolve_voice(next.id, Ok(r#"{"task":1,"add":["暂停下载"]}"#));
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
        s.park(Some(run.checkpoint.todo.task), Phase::Paused);
        assert!(s.dispatch_ready(&run.key).is_err());
        s.finish(run, Err("已中断".into()));
        s.queue_turn("mic","继续".into(),None,omni_output(&call(r#"{"action":"resume"}"#)).0);
        s.apply_ready();
        assert!(s.poll().unwrap().direct.is_empty());
    }

    #[test]
    fn speech_cannot_force_a_transfer_when_creating_or_editing_a_task() {
        let mut s = Session::new(17,"Edge".into());
        let window = crate::computer::WindowTarget {pid:2,id:4};
        let local = omni_output(&call(r#"{"create":["看这行的进度"],"realtime_control":false}"#)).0;
        s.queue_turn("mic","看进度".into(),Some(window),local);
        s.apply_ready();
        let run = s.poll().unwrap();
        assert!(run.omni);
        assert!(s.task_context()["current"].get("realtime_control").is_none());
        let change = omni_output(&call(r#"{"task":1,"add":["比较结果"],"realtime_control":false}"#)).0;
        s.queue_turn("mic","再比较结果".into(),Some(window),change);
        s.apply_ready();
        assert!(run.stop.load(Ordering::SeqCst));
        s.finish(run,Err("已中断".into()));
        let agent = s.poll().unwrap();
        assert!(agent.omni);
        assert_eq!(agent.goal,"看这行的进度\n比较结果");
        assert_eq!(agent.checkpoint.todo.task,1);
        assert_eq!(s.jobs.len(),1);
    }

    #[test]
    fn changing_only_the_deprecated_owner_field_does_not_restart_the_writer() {
        let output = call(r#"{"task":1,"realtime_control":false}"#);
        let (updates, receipts) = omni_output(&output);
        assert!(updates.is_empty());
        assert_eq!(receipts[0].1.as_ref().unwrap()["error"], "没有任务变化");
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
    fn memo_follows_accepted_turns_without_holding_or_restarting_the_writer() {
        let mut s = Session::new(1, "PowerPoint".into());
        let a = s.hear("keyboard", "做十页".into(), None).unwrap();
        let revision = omni_output(&call(r#"{"withdraw":[1],"add":["做五页课件"]}"#)).0;
        s.queue_turn("mic", "改成五页".into(), None, revision);
        s.apply_ready();
        assert!(s.memo_input().is_none());
        s.resolve_voice(a.id, Ok(r#"{"create":["做十页课件"]}"#));
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "做五页课件");
        assert!(s.dispatch_ready(&run.key).unwrap());
        assert_eq!(s.memo_input().unwrap()["变化"]["本轮目标"], "做十页课件");
        s.finish_memo(Some(vec!["十页课件".into()]));
        let next = s.memo_input().unwrap();
        assert_eq!(next["变化"]["用户"], "改成五页");
        assert_eq!(next["备忘录"], json!(["十页课件"]));
        assert!(s.current_memo().is_empty());
        s.finish_memo(Some(vec!["五页科普讲义".into()]));
        assert_eq!(s.task_context()["memo"], json!(["五页科普讲义"]));
        assert!(s.dispatch_ready(&run.key).unwrap());
        s.step(&run.key, "新建演示文稿", None);
        s.step(&run.key, "新建演示文稿", Some(true));
        s.progress("自述已写完五页");
        assert_eq!(json!(s.view().tasks[0].steps)[1], "进度 自述已写完五页");
        assert_eq!(s.task_context()["current"]["last_step"], "工具返回成功 新建演示文稿");
        assert!(!s.task_context().to_string().contains("自述已写完五页"));
        s.finish(run, Ok("已完成".into()));
        let report = &s.memo_input().unwrap()["变化"];
        assert_eq!(report["操作记录"], json!(["工具返回成功 新建演示文稿"]));
        assert_eq!(report["执行端报告"], "已完成");
        s.finish_memo(None);
        assert_eq!(s.task_context()["memo"], json!(["五页科普讲义"]));
        assert!(s.poll().is_none());
        assert!(Session::new(2, String::new()).current_memo().is_empty());
    }

    #[test]
    fn omni_combines_text_and_tool_and_reports_when_nothing_was_paused() {
        let mut output = call(r#"{"action":"pause","task":1}"#);
        output.as_array_mut().unwrap().insert(0,json!({"type":"message","content":[{"text":"好，暂停。"}]}));
        let (changes, _) = omni_output(&output);
        assert_eq!(changes.len(), 1);
        let mut s = Session::new(1, "计算器".into());
        s.queue_turn("mic", "先暂停".into(), None, changes);
        assert_eq!(s.apply_ready().unwrap(), "当前没有进行中的任务。");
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
    fn omni_orders_keyboard_and_voice_changes_and_preserves_originals() {
        let mut s = Session::new(1, "Edge".into());
        let a = s.hear("keyboard", "搜他的原神视频".into(), None).unwrap();
        let output = call(r#"{"task":1,"withdraw":[1],"add":["搜索 HOPICO 的星铁视频"]}"#);
        let (changes, receipts) = omni_output(&output);
        assert_eq!(receipts[0].0, "c");
        let window = crate::computer::WindowTarget { id: 9, pid: 7 };
        s.queue_turn("mic", "换成星铁".into(), Some(window), changes);
        s.apply_ready();
        assert!(s.poll().is_none());
        assert!(s.resolve_voice(a.id, Ok(r#"{"create":["搜他的原神视频"]}"#)).0.is_none());
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "搜索 HOPICO 的星铁视频");
        assert_eq!(s.dialogue.user_history[1]["text"], "换成星铁");
        assert_eq!(s.task_context()["current"]["requirements"][0]["status"], "withdraw");
    }

    #[test]
    fn one_task_can_have_multiple_numbered_requirements() {
        let mut s = Session::new(1, "画图".into());
        let create = omni_output(&call(r#"{"create":["打开画图","画一朵花"]}"#)).0;
        s.queue_turn("mic", "打开画图画一朵花".into(), None, create);
        s.apply_ready();
        let first = s.poll().unwrap();
        let state = &s.task_context()["current"];
        assert_eq!(state["task"], 1);
        assert_eq!(state["requirements"][1], json!({
            "requirement_id":2, "text":"画一朵花", "status":"pending"
        }));
        let text = dialogue_text(&s.task_context());
        assert!(text.contains("当前任务 1（进行中）") && text.contains("要求 2　\"画一朵花\""));
        assert!(!text.contains("requirement_id") && !text.contains("realtime_control"));
        let edit = omni_output(&call(r#"{"task":1,"add":["用蜡笔画"]}"#)).0;
        s.queue_turn("mic", "用蜡笔画".into(), None, edit);
        s.apply_ready();
        s.finish(first, Err("已中断".into()));
        let next = s.poll().unwrap();
        assert_eq!(next.checkpoint.todo.task, 1);
        assert_eq!(next.goal, "打开画图\n画一朵花\n用蜡笔画");
    }

    #[test]
    fn omni_can_update_a_completed_task_while_another_is_paused() {
        let (mut s, ppt) = start();
        assert!(ppt.checkpoint.todo.responsive);
        let mail = omni_output(&call(r#"{"create":["打开邮箱"],"responsive":false}"#)).0;
        s.queue_turn("mic", "打开邮箱".into(), None, mail);
        s.apply_ready();
        s.finish(ppt, Err("已中断".into()));
        let mail = s.poll().unwrap();
        assert!(!mail.checkpoint.todo.responsive);
        s.finish(mail, Ok("已打开邮箱".into()));
        let before = s.task_context()["current"].clone();
        assert_eq!(before["task"], 1);
        let login = omni_output(&call(r#"{"task":2,"add":["登录"]}"#)).0;
        s.queue_turn("mic", "登录吧".into(), None, login);
        s.apply_ready();
        let run = s.poll().unwrap();
        assert_eq!(run.checkpoint.todo.task, 2);
        assert_eq!(run.goal, "登录");
        assert!(!run.checkpoint.todo.responsive);
        s.finish(run, Ok("已登录".into()));
        assert_eq!(s.task_context()["current"], before);
    }

    #[test]
    fn a_change_after_completion_reports_missing_target_or_updates_the_named_task() {
        let (mut s, r) = start();
        s.finish(r, Ok("已完成".into()));
        let missing = omni_output(&call(r#"{"add":["改成 PDF"]}"#)).0;
        s.queue_turn("mic", "改成 PDF".into(), None, missing);
        assert_eq!(s.apply_ready(), Some("没有找到要修改或继续的任务。".into()));
        assert!(s.inbox.is_none());
        let change = omni_output(&call(r#"{"task":1,"add":["改成 PDF"]}"#)).0;
        s.queue_turn("mic", "刚才那个".into(), None, change);
        s.apply_ready();
        let next = s.poll().unwrap();
        assert_eq!(next.checkpoint.todo.task, 1);
        assert_eq!(next.goal, "改成 PDF");
        let mut input = vec![];
        next.checkpoint.todo.remind(&mut input, Some("PowerPoint"), "");
        assert!(!input[0]["content"].as_str().unwrap().contains("已完成"));
    }

    #[test]
    fn omni_reply_error_pause_and_resume_do_not_create_new_tasks() {
        let (mut s, r) = start();
        s.speaking = true;
        assert!(!s.dispatch_ready(&r.key).unwrap());
        let output = call("{");
        let (bad, receipts) = omni_output(&output);
        assert!(bad.is_empty() && receipts[0].1.is_some());
        let reply = omni_output(&json!([{"type":"message","content":[{"type":"text","text":"正在保存"}]}])).0;
        s.speaking = false;
        s.queue_turn("mic", "怎么样了".into(), None, reply);
        assert_eq!(s.apply_ready().unwrap(), "正在保存");
        assert!(s.dispatch_ready(&r.key).unwrap());
        s.queue_turn("mic", "先停下".into(), None, omni_output(&call(r#"{"action":"pause"}"#)).0);
        assert!(s.apply_ready().is_none());
        assert!(s.dispatch_ready(&r.key).is_err());
        s.finish(r, Ok("过期答复".into()));
        assert!(s.poll().is_none());
        s.queue_turn("mic", "接着做".into(), None, omni_output(&call(r#"{"action":"resume"}"#)).0);
        s.apply_ready();
        assert_eq!(s.poll().unwrap().goal, "保存这份文稿");
        assert_eq!(s.jobs.len(), 1);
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
        s.resolve_voice(first.id, Ok(r#"{"create":["请帮我取图"]}"#));
        assert!(s.poll().is_none());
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
        s.resolve_voice(first.id, Ok(r#"{"create":["请帮我取图"]}"#));
        assert!(s.poll().is_none());
    }
    #[test]
    fn side_conversation_and_progress_checks_leave_the_writer_intact() {
        let (mut s, r) = start();
        let first = s
            .hear("mic", "小陈你先别发，等我一下".into(), None)
            .unwrap();
        assert!(!s.dispatch_ready(&r.key).unwrap());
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
    fn normalized_goal_omits_side_talk_and_survives_queued_revisions() {
        let mut s = Session::new(17, "Chrome".into());
        let a = s.hear("mic", "你先吃饭，查光刻胶的折社率".into(), None).unwrap();
        assert!(s.hear("mic", "要可见光范围的".into(), None).is_none());
        let next = s.resolve_voice(a.id, Ok(r#"{"create":["查光刻胶的折射率"]}"#)).0.unwrap();
        assert_eq!(next.context["current"]["requirements"][0]["text"], "查光刻胶的折射率");
        s.resolve_voice(next.id, Ok(r#"{"withdraw":[1],"add":["查询光刻胶在可见光范围的折射率"]}"#));
        let r = s.poll().unwrap();
        assert_eq!(r.goal, "查询光刻胶在可见光范围的折射率");
        assert!(!json!(r.checkpoint.todo).to_string().contains("吃饭"));
        assert!(json!(r.checkpoint.todo).get("requests").is_none());
    }

    #[test]
    fn both_agents_see_ordered_originals_separate_from_replies_and_results() {
        let mut s = Session::new(17, "Edge".into());
        let first = s.hear("mic", "打开清华油箱".into(), None).unwrap();
        s.resolve_voice(first.id, Ok(r#"{"create":["打开清华邮箱"]}"#));
        let r = s.poll().unwrap();
        assert_eq!(r.goal, "打开清华邮箱");
        s.finish(r, Ok("已打开邮箱页面".into()));
        let ask = s.hear("mic", "打开了什么".into(), None).unwrap();
        s.resolve_voice(ask.id, Ok(r#"{"reply":"清华邮箱的登录页"}"#));
        let next = s.hear("keyboard", "直接点登录".into(), None).unwrap();
        let history = &next.context["user_history"];
        assert_eq!(history[0]["text"], "打开清华油箱");
        assert!(history[0]["source"].as_str().unwrap().contains("识别错误"));
        assert_eq!(history[1]["text"], "打开了什么");
        assert_eq!(next.context["last_reply"]["reply"], "清华邮箱的登录页");
        assert_eq!(next.context["last_result"]["result"], "已打开邮箱页面");
        s.resolve_voice(next.id, Ok(r#"{"create":["点击登录按钮"]}"#));
        let task = s.poll().unwrap();
        let mut input = vec![];
        task.checkpoint.todo.remind(&mut input, Some("Edge"), "");
        let text = input[0]["content"].as_str().unwrap();
        assert!(text.find("打开清华油箱").unwrap() < text.find("打开了什么").unwrap());
        assert!(text.find("打开了什么").unwrap() < text.find("直接点登录").unwrap());
        assert!(text.contains("语音转写，可能存在识别错误") && text.contains("键盘输入"));
        assert!(text.contains("已打开邮箱页面") && !text.contains("清华邮箱的登录页"));
        assert_eq!(task.checkpoint.todo.items.pending(), "点击登录按钮");
    }

    #[test]
    fn a_direct_action_can_carry_the_answer_back_to_the_task_that_asked() {
        let (mut s, mut run) = start();
        run.checkpoint.question = Some("保存为什么格式？".into());
        s.finish(run, Ok("保存为什么格式？".into()));
        let output = json!([{"type":"function_call","name":"click",
            "arguments":r#"{"name":"PDF","reply_to_task":1}"#}]);
        let (decisions, _) = omni_output(&output);
        s.queue_turn("mic", "用 PDF 格式".into(), None, decisions);
        assert!(s.apply_ready().is_none());
        let next = s.poll().unwrap();
        assert_eq!(s.jobs.len(), 1);
        assert!(s.question().is_empty());
        assert!(next.goal.contains("保存这份文稿") && next.goal.contains("用 PDF 格式"));
        assert!(next.omni);
        assert_eq!(next.direct[0].args, json!({"name":"PDF"}));
    }

    #[test]
    fn confirmation_dispatches_a_full_goal_after_either_question_path() {
        for explicit in [true,false] {
            let (mut s, mut run) = start();
            let q = "要保存为 PDF 吗？";
            if explicit { run.checkpoint.question = Some(q.into()); }
            s.finish(run, Ok(q.into()));
            let a = s.hear("mic", "对".into(), None).unwrap();
            if explicit { assert_eq!(a.context["current"]["requirements"][0]["text"], "保存这份文稿"); }
            assert_eq!(a.context["waiting_for"], if explicit {q} else {""});
            if !explicit { assert_eq!(a.context["last_result"]["result"], q); }
            let changes = if explicit { r#"{"withdraw":[1],"add":["将当前文稿保存为 PDF"]}"# }
                else { r#"{"create":["将当前文稿保存为 PDF"]}"# };
            s.resolve_voice(a.id, Ok(changes));
            let next = s.poll().unwrap();
            assert_eq!(next.goal, "将当前文稿保存为 PDF");
            assert!(s.question().is_empty());
        }
    }

    #[test]
    fn plan_is_shared_and_new_goal_invalidates_unsent_work() {
        let (mut s, r) = start();
        let a = s.hear("mic", "在干嘛".into(), None).unwrap();
        assert_eq!(a.context["current"]["requirements"][0]["text"], "保存这份文稿");
        s.resolve_voice(a.id, Ok(r#"{"reply":"正在保存"}"#));
        assert!(s.dispatch_ready(&r.key).unwrap());
        let b = s.hear("mic", "先写一封信".into(), None).unwrap();
        s.resolve_voice(b.id, Ok(r#"{"create":["写信"]}"#));
        assert!(s.dispatch_ready(&r.key).is_err());
        s.finish(r, Ok("过期的答复".into()));
        let next = s.poll().unwrap();
        assert_eq!(next.goal, "写信");
        assert_eq!(next.checkpoint.todo.other_tasks, ["保存这份文稿"]);
        let q = s.hear("mic", "进度".into(), None).unwrap();
        assert_eq!(q.context["current"]["requirements"], json!(next.checkpoint.todo.items));
    }

    #[test]
    fn agreed_unmet_is_reported_after_question_without_new_executor_request() {
        let (mut s, mut r) = start();
        r.checkpoint.question = Some("没有权限，是否跳过？".into());
        s.finish(r, Ok("等待".into()));
        let a = s.hear("mic","可以跳过".into(),None).unwrap();
        s.resolve_voice(a.id,Ok(r#"{"unmet":[{"id":1,"reason":"无权限"}]}"#));
        assert!(s.poll().is_none());
        assert_eq!(s.view().feedback,"未完成：保存这份文稿（无权限）");
        assert_eq!(s.view().tasks[0].phase, Phase::Partial);
        assert!(s.view().current.is_none());
        assert!(s.question().is_empty());
    }

    #[test]
    fn pause_preserves_goal_cancel_retires_and_stale_decision_cannot_restart() {
        let (mut s, r) = start();
        let turn = s.hear("mic", "先暂停，恢复时还要导出 PDF".into(), None).unwrap();
        s.resolve_voice(turn.id, Ok(r#"{"action":"pause","add":["导出 PDF"]}"#));
        s.finish(r, Ok("过期".into()));
        assert_eq!(s.view().tasks[0].phase, Phase::Paused);
        assert!(s.poll().is_none());
        send(&mut s, "继续吧", "resume");
        let r = s.poll().unwrap();
        assert_eq!(r.goal, "保存这份文稿\n导出 PDF");
        send(&mut s, "这份文稿不用处理了", "cancel");
        s.finish(r, Ok("过期".into()));
        assert!(s.view().current.is_none());
        let a = s.hear("mic", "把它删掉".into(), None).unwrap();
        s.stop();
        s.resolve_voice(a.id, Ok(r#"{"create":["请帮我取图"]}"#));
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
