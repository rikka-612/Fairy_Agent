//! Flash decides whether the user is addressing the desktop. It never rewrites their words.
//! Only new user input can start work. The notebook describes what happened.
use super::*;
#[path = "chat.rs"]
mod chat;
#[path = "short.rs"]
mod short;
use crate::live::settings::VideoKey;
use realtime::{DirectCall, Socket};
use tauri::AppHandle;
use tokio::sync::oneshot;

#[derive(Default)]
pub(in crate::live) struct Duo {
    next: u64,
    conversation: String,
    previous_chat: Option<oneshot::Receiver<()>>,
    cancelled_through: tokio::sync::watch::Sender<u64>,
    pub(in crate::live::session) waiting: Option<oneshot::Sender<String>>,
    pub(in crate::live::session) opening: Option<u64>,
    pub(in crate::live::session) facts: Vec<Value>,
    spoken_at: usize,
    summary: String,
    brief: String,
    pub(in crate::live::session) compacted: usize,
    requested: usize,
    summarizing: bool,
}

impl Duo {
    pub(in crate::live::session) fn record(&mut self, fact: Value) {
        self.facts.push(fact);
    }

    pub(in crate::live::session) fn memory(&self) -> Vec<Value> {
        self.notes(None)
    }

    // Parallel analysis already has the current actions in its own timeline.
    pub(super) fn notes(&self, first_receipt: Option<usize>) -> Vec<Value> {
        let mut records = Vec::new();
        if !self.summary.is_empty() {
            records.push(json!({"记事本":self.summary}));
        }
        for (index, fact) in self.facts.iter().enumerate().skip(self.compacted) {
            if first_receipt.is_some_and(|first| index + 1 >= first) && fact.get("工具回执").is_some() { continue; }
            records.push(fact.clone());
        }
        records
    }

    // Bridge the gap while the note is being written, including a question
    // the user may be answering. Screen history stays out of this projection.
    fn brief_before(&self, end: usize) -> String {
        let mut note = self.brief.clone();
        let recent = &self.facts[self.compacted.min(end)..end];
        let start = recent.iter().rposition(|v| v.get("用户原话").is_some()).unwrap_or(0);
        for fact in &recent[start..] {
            for field in ["用户原话", "操作端提问", "执行报告", "执行错误"] {
                if let Some(text) = fact[field].as_str() {
                    note.push_str(&format!("\n{field}　{text}"));
                }
            }
        }
        note
    }

    pub(super) fn realtime_note(&self) -> String {
        self.brief_before(self.spoken_at)
    }

    fn begin_summary(&mut self) -> Option<(usize, Vec<Value>)> {
        if self.summarizing || self.requested == self.facts.len() {
            return None;
        }
        self.summarizing = true;
        self.requested = self.facts.len();
        Some((self.requested, self.memory()))
    }

    fn compact(&mut self, through: usize, response: &Value) {
        self.summarizing = false;
        if let (Some(summary), Some(brief)) = (response["summary"].as_str(), response["realtime"].as_str()) {
            self.summary = summary.to_owned();
            self.brief = brief.to_owned();
            self.compacted = through;
        }
    }
}

// Sequence numbers match transport replies and cancellation only.
#[derive(Clone, Copy)]
pub(super) struct Turn {
    seq: u64,
    first: bool,
}

impl Session {
    pub(in crate::live) fn begin_summary(&mut self) -> Option<(usize, Vec<Value>)> {
        self.duo.begin_summary()
    }

    pub(in crate::live) fn cancel_pending_voice(&mut self) {
        self.duo.opening = None;
        self.duo.previous_chat = None;
        self.duo.cancelled_through.send_replace(self.duo.next);
    }

    pub(in crate::live) fn ask_user(&mut self, key: &str, question: &str) -> Result<Option<oneshot::Receiver<String>>, String> {
        let Some(run) = &self.running else { return Ok(None) };
        if !run.operator || run.key != key || run.stop.load(Ordering::SeqCst) { return Ok(None); }
        if self.inbox.is_some() { return Err("已收到新的用户输入，未发出提问".into()); }
        let (tx, rx) = oneshot::channel();
        self.duo.record(json!({"操作端提问":question}));
        self.duo.waiting = Some(tx);
        self.phase = Some(Phase::Question);
        self.question = question.to_owned();
        Ok(Some(rx))
    }

    fn chat_context(&self) -> Value {
        let mut context = self.desktop_context();
        context["早先对话"] = json!(self.duo.conversation);
        context
    }

    fn begin_duo(&mut self) -> Turn {
        self.duo.next += 1;
        let first = self.duo.opening.is_none() && self.inbox.is_none()
            && !self.running.as_ref().is_some_and(|r| !r.stop.load(Ordering::SeqCst));
        let turn = Turn { seq: self.duo.next, first };
        if first { self.duo.opening = Some(turn.seq); }
        Trace::session(self.id).request(turn.seq).event(
            "duo_input", json!({"first":first,"facts":self.duo.facts.len()}),
        );
        turn
    }

    fn first_action(
        &mut self,
        turn: Turn,
        text: String,
        target: Option<crate::computer::WindowTarget>,
        calls: Vec<DirectCall>,
        stream: Option<realtime::ActionStream>,
    ) {
        if self.duo.opening != Some(turn.seq) { return; }
        self.duo.opening = None;
        if calls.is_empty() && stream.is_none() { return; }
        self.submit(Utterance {
            goal: text, window: target, direct: calls,
            operator: Some(Operator { stream }),
            ..Default::default()
        });
    }
}

pub(super) fn transcript(s: &mut Session, turn: Turn, text: &str) {
    Trace::session(s.id).request(turn.seq).record(
        "input_received", json!({"bytes":text.len(),"first":turn.first}), || json!({"text":text}),
    );
    if turn.seq > *s.duo.cancelled_through.borrow() {
        s.duo.conversation.push_str(&format!("用户　{text}\n"));
    }
}

// Only Flash's decision crosses the chat boundary. The text comes from the
// keyboard or the transcription service, never from tool arguments.
fn forward(s: &mut Session, turn: Turn, text: &str) -> Option<String> {
    if turn.seq <= *s.duo.cancelled_through.borrow() || text.trim().is_empty() { return None; }
    Trace::session(s.id).request(turn.seq).event("duo_forward", json!({"bytes":text.len()}));
    if s.inbox.is_none() { s.duo.spoken_at = s.duo.facts.len(); }
    s.duo.record(json!({"用户原话":text}));
    if let Some(answer) = s.duo.waiting.take() {
        s.question.clear();
        s.phase = Some(Phase::Running);
        if answer.send(text.to_owned()).is_ok() {
            s.goal = text.to_owned();
            return None;
        }
    }
    if s.duo.opening == Some(turn.seq) {
        return Some(s.duo.realtime_note());
    }
    // No desktop input has been sent by a first response still in flight.
    s.duo.opening = None;
    if let Some(input) = &mut s.inbox {
        input.goal.push('\n');
        input.goal.push_str(text);
    } else {
        s.inbox = Some(Utterance {
            goal: text.to_owned(), operator: Some(Operator { stream: None }),
            ..Default::default()
        });
    }
    None
}

fn tool(name: &str, description: &str) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":{}}}})
}

fn operator_settings(scene: String, first: bool, resume: bool) -> Value {
    let mut tools = realtime::desktop_tools();
    tools.push(json!({"type":"function","function":{
        "name":"ask","description":"向用户提问，等待并返回用户原话。",
        "parameters":{"type":"object","properties":{"question":{"type":"string","description":"给用户的问题"}},"required":["question"]}
    }}));
    tools.push(if first {
        tool("ignore", "本句无需操作电脑。")
    } else {
        tool("finish", "单独发出即结束整个任务，停止观察和操作，等待用户再次输入。")
    });
    if resume { tools.push(live::resume_tool()); }
    // The short click command already takes coordinates.
    let commands = tools.iter().filter(|t| t["function"]["name"] != "click_area")
        .map(short::describe).collect::<Vec<_>>().join("\n");
    realtime::visual_settings(
        format!(
            "你是 Fairy 的操作模型，负责判断用户的操作请求和操作电脑。\
             记事本是已经发生的事。结合用户原话和当前画面判断是否需要操作。\
             交流由聊天模型负责。你只通过指令行动，可以用 ask 向用户提问。\
             点击和拖拽坐标按整幅画面归一化，左上角 (0,0)，右下角 (1000,1000)，x 向右，y 向下。点击指令的 x、y 是目标中心坐标。\n\
             每轮最多 {MAX_ACTIONS} 个动作，也可以只观察。每行写完即执行，达到上限后看新画面继续。\n\
             动作格式为纯文本指令，每行一个动作，空格分隔，方括号内为可选参数，文本参数用双引号。\n{commands}\n{scene}"
        ),
        Value::Null,
    )
}

pub(super) fn first_settings(context: &Value, note: &str) -> Value {
    let mut lines = vec![format!("记事本　{note}")];
    if let Some(front) = context["foreground"].as_str() {
        lines.push(format!("当前窗口　{front}"));
    }
    realtime::desktop_lines(context, &mut lines);
    operator_settings(lines.join("\n"), true, false)
}

pub(super) fn working_settings(state: &Value, goal: &str) -> Value {
    let words = state["当前用户原话"].as_str().unwrap_or(goal);
    let mut lines = vec![
        format!("记事本　{}", state["现场摘要"].as_str().unwrap_or_default()),
        format!("当前用户原话　{words}"),
        format!("当前窗口　{}", state["当前前台窗口"]),
    ];
    if let Some(last) = state.get("上次操作回执") {
        lines.push(format!("上次操作回执　{}", realtime::action_line(last)));
    }
    if let Some(plan) = state.get("未发送步骤") {
        lines.push(format!("被打断的计划，以下步骤尚未发送　{plan}"));
    }
    realtime::desktop_lines(state, &mut lines);
    realtime::advice_lines(state, &mut lines);
    operator_settings(lines.join("\n"), false, state.get("未发送步骤").is_some())
}

pub(super) const MAX_ACTIONS: usize = 3;

pub(super) enum Command {
    Step(DirectCall),
    Next,
    Resume,
    End,
}

fn command(name: &str, call: Result<Option<DirectCall>, String>, end: &str) -> Result<Command, String> {
    if name == end {
        Ok(Command::End)
    } else if name == "next" {
        Ok(Command::Next)
    } else if name == "resumeplan" {
        Ok(Command::Resume)
    } else {
        Ok(Command::Step(call?.ok_or("操作模型返回了未知指令")?))
    }
}

#[derive(Default)]
pub(super) struct Lines {
    text: String,
    consumed: usize,
    count: usize,
}

impl Lines {
    // A delta can end in the middle of a coordinate or a quoted string.
    // Only a line boundary or the final text seals the last argument.
    pub(super) fn feed(&mut self, event: &Value, end: &str) -> Result<Vec<Command>, String> {
        let mut ready = Vec::new();
        match event["type"].as_str() {
            Some("response.text.delta") => self.text.push_str(event["delta"].as_str().unwrap_or_default()),
            Some("response.text.done") => {
                if let Some(text) = event["text"].as_str() { self.text = text.to_owned(); }
            }
            Some("response.done") => {
                let output = &event["response"]["output"];
                if self.count == 0 {
                    for item in output.as_array().into_iter().flatten()
                        .filter(|v| v["type"] == "function_call").take(MAX_ACTIONS) {
                        ready.push(command(item["name"].as_str().unwrap_or_default(), realtime::direct_call(item), end)?);
                        if matches!(ready.last(), Some(Command::Next)) { break; }
                    }
                    if !ready.is_empty() { return Ok(ready); }
                }
                let text = realtime::message_text(output);
                if !text.is_empty() { self.text = text; }
            }
            _ => return Ok(ready),
        }
        let final_text = event["type"] != "response.text.delta";
        while self.count < MAX_ACTIONS {
            let rest = self.text.get(self.consumed..).ok_or("操作模型的流式指令与最终文本不一致")?;
            let (name, args, tail) = match short::next(rest, final_text) {
                Ok(Some(step)) => step,
                Ok(None) => break,
                Err(_) if !final_text => break, // the next delta can complete this token
                Err(error) => return Err(error),
            };
            let step = command(name, realtime::action(name, &args), end)?;
            self.consumed = self.text.len() - tail.len();
            ready.push(step);
            if name == "next" { break; }
            self.count += 1;
        }
        if self.count == 0 && ready.is_empty() && event["type"] == "response.done" {
            return Err("操作模型没有返回操作指令。".into());
        }
        Ok(ready)
    }

    pub(super) fn full(&self) -> bool { self.count == MAX_ACTIONS }
    pub(super) fn text(&self) -> &str { &self.text[..self.consumed] }
}

#[cfg(test)]
fn actions(output: &Value, end: &str) -> Result<Option<Vec<DirectCall>>, String> {
    plan_actions(output, end, &mut VecDeque::new())
}

#[cfg(test)]
fn plan_actions(output: &Value, end: &str, pending: &mut VecDeque<DirectCall>) -> Result<Option<Vec<DirectCall>>, String> {
    let mut calls = vec![];
    let steps = Lines::default().feed(&json!({"type":"response.done","response":{"output":output}}), end)?;
    for step in steps {
        match step {
            Command::Step(call) => calls.push(call),
            Command::Next => return Ok(Some(calls)),
            Command::End => (),
            Command::Resume if !pending.is_empty() => calls.extend(pending.drain(..)),
            Command::Resume => return Err("没有待继续的操作".into()),
        }
    }
    Ok((!calls.is_empty()).then_some(calls))
}

pub(super) fn chat_instructions(context: &Value) -> String {
    format!(
        "你是 Fairy 的聊天端。实时操作端和执行 Agent 听不到用户本句。结合对话和当前情况，判断这句话是否说给它们。\
         用户对电脑操作的要求、纠正和对操作端提问的答复可以转交。闲聊和对旁人说的话不转交。\n\
         用 JSON 返回判断。forward 是布尔值，表示是否转交。系统直接传递用户原话，你不写转交内容。\
         reply 只用于极简回答本句明确向你提出的问题，其他时候留空。进展以实际回执为准。\n\n{}\n\n\
         省去解释，不确认，不接话，不追问。", dialogue_text(context)
    )
}

pub(super) fn chat_settings() -> Value {
    let mut update = realtime::voice_settings(vec![]);
    update["session"]["input_audio_format"] = json!("pcm");
    update["session"]["turn_detection"]["interrupt_response"] = json!(false);
    update
}

fn chat_result(s: &mut Session, text: &str) -> Option<String> {
    let reply = crate::llm::clean_reply(text);
    if reply.trim().is_empty() { return None; }
    s.duo.conversation.push_str(&format!("Fairy　{reply}\n"));
    s.dialogue.last_reply = Some(reply.clone());
    s.feedback = reply.clone();
    Some(reply)
}

fn first_stream(socket: Socket, session: u64, turn: Turn, stopped: Option<Instant>) -> realtime::ActionStream {
    socket.actions("ignore", move |response| {
        Trace::session(session).request(turn.seq).record(
            "operator_response",
            json!({"status":response["status"],
                "after_speech_ms":stopped.map(|at| at.elapsed().as_millis()),"usage":response["usage"]}),
            || json!({"output":response["output"]}),
        );
    })
}

async fn apply_first(
    app: &AppHandle,
    session: u64,
    turn: Turn,
    text: String,
    frame: OmniTurn,
    mut stream: realtime::ActionStream,
) -> Result<(), String> {
    let mut calls = Vec::new();
    let start = loop {
        match stream.next().await? {
            Some(Command::Step(call)) => { calls.push(call); break true; }
            Some(Command::Next) => break true,
            Some(Command::End) => (),
            Some(Command::Resume) => return Err("没有待继续的操作".into()),
            None => break false,
        }
    };
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(frame) = frame.frame {
        let source = std::sync::Arc::new(frame);
        source.bind(&mut calls);
        stream.source = Some(source);
    }
    live::transact(app, session, |s| {
        s.first_action(turn, text, frame.target, calls, start.then_some(stream));
        Ok(())
    })?;
    Ok(())
}

fn failed(app: &AppHandle, session: u64, turn: Turn, error: String) {
    Trace::session(session).request(turn.seq).record("operator_failed", json!({}), || json!({"error":error}));
    let _ = live::transact(app, session, |s| {
        if s.duo.opening == Some(turn.seq) {
            s.duo.opening = None;
            s.feedback = error;
        }
        Ok(())
    });
}

async fn open_operator(
    app: &AppHandle, session: u64, key: &VideoKey, turn: Turn, context: &Value,
    target: Option<crate::computer::WindowTarget>, note: &str, text: String, started: Instant,
) -> Result<(), String> {
    let mut frame = OmniTurn { target, stopped: Some(started), ..Default::default() };
    let prepare = async {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(window) = target && let Some(vision) = live::vision(app)
            && let Ok((jpeg, pixels)) = vision.next_frame(window, Instant::now(), true).await
        {
            frame.frame = Some(pixels);
            return Some(jpeg);
        }
        None::<String>
    };
    let (socket, image) = tokio::join!(realtime::connect(key), prepare);
    let mut socket = socket?;
    socket.isolate();
    socket.manual_turn(&first_settings(context, note), image.as_deref(), Some(&text)).await?;
    let stream = first_stream(socket, session, turn, frame.stopped);
    apply_first(app, session, turn, text, frame, stream).await
}

const CONTEXT_MODEL: &str = "gpt-6.1-terra";
const CONTEXT_EFFORT: &str = "medium";

fn summary_request(records: &[Value]) -> [Value; 2] {
    [json!({"role":"system","content":"你为 Fairy 维护连续桌面操作的记事本。把前一份记事本和新增记录整理成 JSON，两项都是中文文本。\
        summary 是给执行端的完整笔记，保留用户说过的话及纠正、涉及的对象、重要观察、操作和实际结果。\
        realtime 是给实时操作端的极简现场摘要，概括当前情境和理解用户指代所需的背景。\
        区分用户原话、模型的观察或推测与工具回执。输入已发送不代表操作成功。只记发生过的事，不列待办或计划。"}),
     json!({"role":"user","content":json!(records).to_string()})]
}

// Updating the notebook cannot wake the desktop writer.
pub(in crate::live) async fn organize(
    app: AppHandle,
    session: u64,
    mut batch: (usize, Vec<Value>),
) {
    use tauri::Manager;
    let st = app.state::<crate::App>();
    let service = app.state::<live::Service>();
    loop {
        let (through, records) = batch;
        let started = Instant::now();
        let cfg = st.turn_cfg.lock().unwrap().clone();
        let request = summary_request(&records);
        let response = st.llm.live_summary(&cfg, CONTEXT_MODEL, CONTEXT_EFFORT, &request).await;
        let next = {
            let mut host = service.0.lock().unwrap();
            let Some(s) = host.session.as_mut().filter(|s| s.id == session) else { return };
            s.duo.compact(through, &response.unwrap_or_default());
            Trace::session(session).event("duo_compact", json!({
                "model":CONTEXT_MODEL,"effort":CONTEXT_EFFORT,"through":through,
                "applied":s.duo.compacted == through, "unsummarized":s.duo.facts.len()-s.duo.compacted,
                "input_bytes":request[1]["content"].as_str().unwrap().len(),
                "summary_bytes":s.duo.summary.len(),"realtime_bytes":s.duo.brief.len(),"duration_ms":started.elapsed().as_millis()
            }));
            s.begin_summary()
        };
        let Some(next) = next else { return };
        batch = next;
    }
}

#[derive(Default)]
pub(super) struct Voice {
    turn: Option<(Turn, Value)>,
    pending: VecDeque<Pending>,
    // Native conversation items in speech order, even when ASR finishes out of order.
    recent: std::collections::BTreeMap<u64, Vec<String>>,
}

struct Pending {
    turn: Turn,
    item: String,
    response_id: Option<String>,
    text: Option<Result<String, String>>,
    response: Option<Value>,
    done: oneshot::Sender<chat::VoiceAnswer>,
}

impl Voice {
    pub(super) fn start(&mut self, app: &AppHandle, session: u64) -> Result<(), String> {
        live::transact(app, session, |s| {
            let context = s.chat_context();
            self.turn = Some((s.begin_duo(), context));
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn context(&self, s: &Session) -> Value {
        // The opening marker belongs to this utterance. Show the desktop state
        // from just before it was set, and live receipts during ongoing work.
        match &self.turn {
            Some((turn, context)) if turn.first => context.clone(),
            _ => s.chat_context(),
        }
    }

    fn enqueue(&mut self, turn: Turn, frame: &OmniTurn) -> chat::Input {
        let (done, answer) = oneshot::channel();
        self.pending.push_back(Pending {
            turn, item: frame.item.clone(), response_id: None, text: None, response: None, done,
        });
        chat::Input::Voice(answer, frame.frames_sent)
    }

    pub(super) fn commit(&mut self, app: &AppHandle, session: u64, key: &VideoKey,
        frame: &OmniTurn, context: Value) {
        let Some((turn, _)) = self.turn.take() else { return };
        let input = self.enqueue(turn, frame);
        chat::start(app, session, key, turn, context, frame.target, input);
    }

    pub(super) fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    // Server VAD creates one response per committed utterance in order.
    // ASR and response.done can cross, even after the next speech_started.
    pub(super) fn receive(&mut self, event: &Value,
        record: impl FnOnce(Turn, Option<&str>) -> Result<(), String>) -> Result<Vec<String>, String> {
        let kind = event["type"].as_str().unwrap_or_default();
        let Some(i) = self.pending.iter().position(|p| match kind {
            "response.created" => p.response_id.is_none(),
            "response.done" => p.response_id.as_deref() == event["response"]["id"].as_str(),
            _ => event["item_id"] == p.item,
        }) else { return Ok(vec![]) };
        let pending = &mut self.pending[i];
        match kind {
            "response.created" => pending.response_id = event["response"]["id"].as_str().map(String::from),
            "response.done" => pending.response = Some(event["response"].clone()),
            "conversation.item.input_audio_transcription.completed" => {
                let text = event["transcript"].as_str().unwrap_or_default();
                record(pending.turn, Some(text))?;
                pending.text = Some(Ok(text.to_owned()));
            }
            "conversation.item.input_audio_transcription.failed" => {
                record(pending.turn, None)?;
                pending.text = Some(Err(format!("实时语音转写失败：{}", event["error"]["message"])));
            }
            _ => {}
        }
        if pending.text.is_none() || pending.response.is_none() { return Ok(vec![]); }
        let pending = self.pending.remove(i).unwrap();
        let response = pending.response.unwrap();
        let mut items = vec![pending.item];
        items.extend(response["output"].as_array().into_iter().flatten()
            .filter_map(|item| item["id"].as_str().map(String::from)));
        let reply = chat::decision(&response);
        let expired = if reply.as_ref().is_some_and(|r| r.forward) {
            self.recent.insert(pending.turn.seq, items);
            if self.recent.len() > 5 { self.recent.pop_first().unwrap().1 } else { vec![] }
        } else {
            items
        };
        let _ = pending.done.send(pending.text.unwrap().map(|text| (text, response, reply)));
        Ok(expired)
    }
}

pub(in crate::live) fn keyboard(
    app: &AppHandle,
    session: u64,
    key: VideoKey,
    text: String,
    target: Option<crate::computer::WindowTarget>,
) -> Result<crate::live::View, String> {
    let mut prepared = None;
    let view = live::transact(app, session, |s| {
        if text.trim().is_empty() {
            return Err("请输入指令".into());
        }
        s.interactive = false;
        let context = s.chat_context();
        let turn = s.begin_duo();
        transcript(s, turn, &text);
        prepared = Some((turn, context));
        Ok(())
    })?;
    let (turn, mut context) = prepared.unwrap();
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(window) = target && let Some(vision) = live::vision(app) {
        context["foreground"] =
            json!(realtime::window_label(&crate::computer::live_vision::window_info(window)));
        vision.add_desktop_names(Some(window), &mut context);
    }
    chat::start(app, session, &key, turn, context, target, chat::Input::Keyboard(text));
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_utterances_join_only_their_own_transcript_and_decision() {
        let mut voice = Voice::default();
        let mut s = Session::new(1, "桌面".into());
        let mut enqueue = |item: &str| {
            let turn = s.begin_duo();
            let frame = OmniTurn { item: item.into(), frames_sent: 2, ..Default::default() };
            let chat::Input::Voice(answer, 2) = voice.enqueue(turn, &frame) else { panic!() };
            answer
        };
        let mut first = enqueue("a");
        let mut second = enqueue("b");
        let mut receive = |event: Value| voice.receive(&event, |turn, text| {
            transcript(&mut s, turn, text.unwrap());
            Ok(())
        }).unwrap();
        for id in ["one", "two"] {
            assert!(receive(json!({"type":"response.created","response":{"id":id}})).is_empty());
        }
        let done = |id: &str| json!({"type":"response.done","response":{"id":id,"output":[
            {"id":id,"type":"message","content":[{"text":r#"{"forward":true}"#}]}
        ]}});
        let asr = |id: &str, text: &str| json!({"type":"conversation.item.input_audio_transcription.completed",
            "item_id":id,"transcript":text});
        assert!(receive(done("one")).is_empty());
        assert!(receive(asr("b", "第二句")).is_empty());
        assert!(first.try_recv().is_err() && second.try_recv().is_err());
        assert!(receive(done("two")).is_empty());
        assert!(receive(asr("a", " 第一句 ")).is_empty());
        let (a, one, _) = first.try_recv().unwrap().unwrap();
        let (b, two, _) = second.try_recv().unwrap().unwrap();
        assert_eq!((a.as_str(), one["id"].as_str()), (" 第一句 ", Some("one")));
        assert_eq!((b.as_str(), two["id"].as_str()), ("第二句", Some("two")));
        assert!(!voice.is_pending());
        assert_eq!(voice.recent.first_key_value().unwrap().1, &["a", "one"]);
    }

    #[test]
    fn voice_keeps_five_forward_decisions_and_expires_all_items_together() {
        let mut voice = Voice::default();
        let mut s = Session::new(1, "桌面".into());
        for i in 1..=8 {
            let item = format!("user{i}");
            let frame = OmniTurn { item: item.clone(), ..Default::default() };
            let _input = voice.enqueue(s.begin_duo(), &frame);
            let mut receive = |event: Value| voice.receive(&event, |_, _| Ok(())).unwrap();
            assert!(receive(json!({"type":"response.created","response":{"id":item}})).is_empty());
            assert!(receive(json!({"type":"response.done","response":{"id":item,"output":[
                {"id":format!("a{i}"),"type":"message","content":[{"text":json!({"forward":i != 6}).to_string()}]},
                {"id":format!("b{i}")}
            ]}})).is_empty());
            let expired = receive(json!({"type":"conversation.item.input_audio_transcription.completed",
                "item_id":item,"transcript":"测试"}));
            if i <= 5 {
                assert!(expired.is_empty());
            } else {
                let old = if i == 6 { 6 } else { i - 6 };
                assert_eq!(expired, [format!("user{old}"),format!("a{old}"),format!("b{old}")]);
            }
        }
    }

    #[test]
    fn failed_transcription_cannot_forward_the_models_words() {
        let mut voice = Voice::default();
        let mut s = Session::new(1, "桌面".into());
        let frame = OmniTurn { item: "user".into(), ..Default::default() };
        let chat::Input::Voice(mut answer, _) = voice.enqueue(s.begin_duo(), &frame) else { panic!() };
        for event in [
            json!({"type":"conversation.item.input_audio_transcription.failed","item_id":"user","error":{"message":"转写中断"}}),
            json!({"type":"response.created","response":{"id":"one"}}),
            json!({"type":"response.done","response":{"id":"one","output":[{"type":"message","id":"reply",
                "content":[{"text":r#"{"forward":true,"reply":"打开画图"}"#}]}]}}),
        ] {
            voice.receive(&event, |_, text| { assert!(text.is_none()); Ok(()) }).unwrap();
        }
        assert!(answer.try_recv().unwrap().unwrap_err().contains("转写中断"));
        assert!(!voice.is_pending());
    }

    #[tokio::test]
    #[ignore = "Calls the signed-in Fairy account with an explicit context replay fixture"]
    async fn compare_live_summaries() {
        let dir = std::path::PathBuf::from(std::env::var_os("FAIRY_CONTEXT_EVAL_DIR").unwrap());
        let cfg = crate::config::Config::load(&dir);
        let account = std::sync::Arc::new(crate::chatgpt::ChatGpt::load(&dir));
        assert!(account.signed_in_with_plan());
        crate::llm::init_chatgpt(account);
        let client = crate::llm::Llm::new(&cfg);
        let source = std::fs::read(std::env::var_os("FAIRY_CONTEXT_REPLAY").unwrap()).unwrap();
        let chunks: Vec<Vec<Value>> = serde_json::from_slice(&source).unwrap();
        for effort in ["low", "medium"] {
            let mut prior = vec![];
            for (i, records) in chunks.iter().enumerate() {
                prior.extend_from_slice(records);
                let request = summary_request(&prior);
                let start = Instant::now();
                let out = client.live_summary(&cfg, CONTEXT_MODEL, effort, &request).await.unwrap();
                let summary = out["summary"].as_str().unwrap();
                println!("context_eval {}", json!({"round":i,"effort":effort,"ms":start.elapsed().as_millis(),
                    "input_chars":request[1]["content"].as_str().unwrap().chars().count(),"summary":summary,"realtime":out["realtime"].as_str().unwrap()}));
                prior = vec![json!({"记事本":summary})];
            }
        }
    }

    fn calls() -> Vec<DirectCall> {
        actions(&json!([{"type":"function_call","name":"switch_app","arguments":r#"{"app_name":"画图","goal":"模型猜测"}"#}]),"ignore").unwrap().unwrap()
    }
    fn start(s: &mut Session) -> Run {
        let first = s.begin_duo();
        assert!(first.first);
        transcript(s, first, "打开画图");
        assert!(forward(s, first, "打开画图").is_some());
        s.first_action(first, "打开画图".into(), None, calls(), None);
        s.poll().unwrap()
    }

    #[test]
    fn fresh_words_cross_finish_once_in_either_order() {
        for finish_first in [true, false] {
            let mut s = Session::new(1, "桌面".into());
            let run = start(&mut s);
            let next = s.begin_duo();
            assert!(!next.first);
            let original = " 然后切到相册\n看第二张。 ";
            if finish_first {
                s.finish(run, Ok(String::new()));
                forward(&mut s, next, original);
            } else {
                forward(&mut s, next, original);
                assert!(s.review(&run.key, false) && s.poll().is_none());
                s.finish(run, Ok(String::new()));
            }
            let now = s.poll().unwrap();
            assert_eq!(now.goal, original);
            assert!(now.direct.is_empty());
            assert!(s.executor_context(&now.key).unwrap().ends_with(original));
            s.finish(now, Ok(String::new()));
            assert!(s.poll().is_none());
        }
    }

    #[test]
    fn current_writer_consumes_forwarded_words_once() {
        let mut s = Session::new(1, "桌面".into());
        let run = start(&mut s);
        let first = s.begin_duo();
        forward(&mut s, first, "不是这个");
        let second = s.begin_duo();
        forward(&mut s, second, "左上角第二个");
        assert!(s.dispatch_ready(&run.key).unwrap());
        assert!(s.ask_user(&run.key, "过时的问题").is_err());
        assert!(s.duo.waiting.is_none() && s.question.is_empty());
        assert!(!s.review("旧连接", true));
        assert!(s.review(&run.key, true));
        assert!(!s.review(&run.key, true));
        let words = "不是这个\n左上角第二个";
        assert!(s.executor_context(&run.key).unwrap().ends_with(words));
        let service = live::Service::default();
        service.0.lock().unwrap().session = Some(s);
        let mut state = json!({});
        realtime::add_user_context(&service, &run.key, &mut state);
        assert_eq!(state["当前用户原话"], words);
        let settings = working_settings(&state, &run.goal);
        let prompt = settings["session"]["instructions"].as_str().unwrap();
        assert!(prompt.contains(words) && prompt.contains("打开画图"));
        assert_eq!(prompt.matches("不是这个").count(), 1);
        let mut host = service.0.lock().unwrap();
        let s = host.session.as_mut().unwrap();
        s.finish(run, Ok(String::new()));
        assert!(chat_result(s, "").is_none());
        assert!(s.poll().is_none());
    }

    #[test]
    fn new_input_during_first_response_replaces_unissued_actions() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        forward(&mut s, first, "画一棵树");
        let next = s.begin_duo();
        forward(&mut s, next, "用蓝色");
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "用蓝色");
        assert!(s.duo.realtime_note().contains("画一棵树"));
        s.first_action(first, "画一棵树".into(), None, calls(), None);
        assert!(run.direct.is_empty() && s.inbox.is_none());
        assert!(!run.stop.load(Ordering::SeqCst));
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn a_question_receives_the_original_words_without_creating_work() {
        let mut s = Session::new(1, "桌面".into());
        let run = start(&mut s);
        let mut rx = s.ask_user(&run.key, "要浅蓝色吗？").unwrap().unwrap();
        let answer = s.begin_duo();
        forward(&mut s, answer, "  对。");
        assert_eq!(rx.try_recv().unwrap(), "  对。");
        assert!(s.duo.realtime_note().contains("要浅蓝色吗？"));
        assert!(s.executor_context(&run.key).unwrap().ends_with("  对。"));
        assert!(s.question.is_empty());
        assert_eq!(s.view().phase, Some(Phase::Running));
        assert!(!s.review(&run.key, false));
        s.finish(run, Ok("还要画什么？".into()));
        assert!(s.poll().is_none());
        assert!(s.duo.brief_before(s.duo.facts.len()).contains("还要画什么？"));
    }

    #[test]
    fn stop_drops_unread_speech_and_late_first_responses() {
        let mut s = Session::new(1, "桌面".into());
        let turn = s.begin_duo();
        s.stop();
        forward(&mut s, turn, "打开画图");
        s.first_action(turn, "打开画图".into(), None, calls(), None);
        assert!(s.poll().is_none());
        let run = start(&mut s);
        let next = s.begin_duo();
        forward(&mut s, next, "画个圆");
        s.stop();
        s.finish(run, Err("已停止".into()));
        assert!(s.poll().is_none());
        assert_eq!(s.view().phase, Some(Phase::Cancelled));
    }

    #[test]
    fn note_updates_do_not_start_work_or_replay_ignored_turns() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        forward(&mut s, first, "看看画图");
        s.first_action(first, "看看画图".into(), None, Vec::new(), None);
        let (through, original) = s.begin_summary().unwrap();
        assert_eq!(original, vec![json!({"用户原话":"看看画图"})]);
        assert!(s.poll().is_none());
        s.duo.compact(through, &json!({"summary":"之前想打开画图，未确认。","realtime":"画图已在前台。"}));
        assert!(s.poll().is_none());
        assert!(s.begin_summary().is_none());
        assert!(s.begin_duo().first);
    }

    #[test]
    fn realtime_uses_replaced_brief_and_latest_receipt_while_executor_keeps_detail() {
        let mut s = Session::new(1, "桌面".into());
        let run = start(&mut s);
        s.step(&run.key, "点击", Some(true));
        let (through, _) = s.begin_summary().unwrap();
        for _ in 0..50 { s.analysis(1, "早先的详细分析"); }
        let next = s.begin_duo();
        forward(&mut s, next, "换成蓝色");
        assert!(s.review(&run.key, true));
        assert!(s.begin_summary().is_none());
        s.duo.compact(through, &json!({"summary":"完整的执行记录","realtime":"正在画图"}));
        let service = live::Service::default();
        service.0.lock().unwrap().session = Some(s);
        let mut state = json!({"当前操作记录数":2,"输入记录（时间正序）":[
            {"result":"旧画面中的动作"}, {"result":"新操作"}],
            "上次操作回执":{"tool":"click","result":"没有按下"}});
        realtime::add_user_context(&service, &run.key, &mut state);
        let realtime = working_settings(&state, &run.goal).to_string();
        assert!(realtime.contains("正在画图") && realtime.contains("换成蓝色") && realtime.contains("没有按下"));
        for old in ["完整的执行记录", "早先的详细分析", "旧画面中的动作"] {
            assert!(!realtime.contains(old));
        }
        let parallel = realtime::scene_lines(&state).join("\n");
        assert!(parallel.contains("完整的执行记录") && parallel.contains("换成蓝色"));
        let mut host = service.0.lock().unwrap();
        let s = host.session.as_mut().unwrap();
        let executor = s.executor_context(&run.key).unwrap();
        assert!(executor.contains("完整的执行记录") && executor.contains("早先的详细分析"));
        let (next, records) = s.begin_summary().unwrap();
        assert_eq!(records[0]["记事本"], "完整的执行记录");
        assert_eq!(records.last().unwrap()["用户原话"], "换成蓝色");
        s.duo.compact(next, &json!({"summary":"蓝色","realtime":"已选择蓝色"}));
        assert_eq!(s.duo.realtime_note(), "已选择蓝色");
        assert!(s.executor_context(&run.key).unwrap().ends_with("换成蓝色"));
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn summary_failure_keeps_receipts_out_of_the_realtime_prompt() {
        let mut d = Duo::default();
        d.record(json!({"用户原话":"查看文档"}));
        d.record(json!({"工具回执":{"result":"历史回执".repeat(100)}}));
        let (through, original) = d.begin_summary().unwrap();
        d.compact(through, &Value::Null);
        assert_eq!(d.memory(), original);
        assert!(!d.brief_before(d.facts.len()).contains("历史回执"));
        assert!(d.begin_summary().is_none());
    }

    #[test]
    fn resumeplan_consumes_only_interrupted_calls_and_accepts_replacement_actions() {
        let resume = json!([{"type":"function_call","name":"resumeplan","arguments":"{}"}]);
        assert!(actions(&resume, "ignore").is_err());
        let mut plan = VecDeque::from(calls());
        let resumed = plan_actions(&resume, "finish", &mut plan).unwrap().unwrap();
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].args["app_name"], "画图");
        assert!(plan_actions(&resume, "finish", &mut plan).is_err());
        let replacement = json!([{"type":"function_call","name":"click","arguments":r#"{"name":"画笔"}"#}]);
        let next = plan_actions(&replacement, "finish", &mut resumed.into()).unwrap().unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].args["name"], "画笔");
    }

    fn line(text: &str) -> Value {
        json!([{"type":"message","content":[{"text":text}]}])
    }

    #[test]
    fn operator_accepts_coordinate_variants_and_preserves_following_steps() {
        for text in [
            "click 568 423 finish", "click(568, 423)", "click x=568 y=423",
            r#"click(568, 423, name="晨雾")"#, "click 568,423", "click_area(568,423)",
        ] {
            let calls = actions(&line(text), "finish").unwrap().unwrap();
            assert_eq!(calls.len(), 1, "{text}");
            assert_eq!(calls[0].name, "click");
            assert_eq!(calls[0].args["x"], 568);
            assert_eq!(calls[0].args["y"], 423);
            assert!(calls[0].args.get("name").is_none());
            assert!(!calls[0].executor_pixels);
        }
        let calls = actions(&line("click 568 423 scroll down 1000\nright_click(140,350)"), "ignore").unwrap().unwrap();
        assert_eq!(calls.iter().map(|c| c.name).collect::<Vec<_>>(), ["click", "scroll", "right_click"]);
        assert_eq!(calls[1].args["amount"], 1000);
        assert_eq!(calls[2].args, json!({"x":140,"y":350}));
        for text in ["click 568", "click -1 423", "click 1001 1", "click x=5 x=10 y=7",
                     "click 100 100 count=2", "click 100 100 2", "double_click 7", "click 7 foo 13", "click(22, 4"] {
            assert!(actions(&line(text), "ignore").is_err(), "{text}");
        }
    }

    #[test]
    fn double_click_is_one_action_and_two_single_clicks_stay_separate() {
        let calls = actions(&line("click 40 60\nclick 40 60\ndouble_click(40, 60)"), "ignore").unwrap().unwrap();
        assert_eq!(calls.iter().map(|c| c.name).collect::<Vec<_>>(), ["click", "click", "double_click"]);
        for call in &calls {
            assert_eq!(call.args, json!({"x":40,"y":60}));
            assert!(!call.executor_pixels);
        }
        assert_eq!(realtime::action_text(calls[0].name, &calls[0].args), "单击 (40, 60)");
        assert_eq!(realtime::action_text(calls[2].name, &calls[2].args), "双击 (40, 60)");
    }

    #[test]
    fn text_flags_preserve_following_actions() {
        let edit = line("type_text \"新名字\" replace\nclick 519 886");
        let calls = actions(&edit, "ignore").unwrap().unwrap();
        assert_eq!(calls[0].args, json!({"text":"新名字","replace":true}));
        assert_eq!(calls[1].name, "click");
        let flags = actions(&line("type_text replace press_enter press_key a"), "finish").unwrap().unwrap();
        assert_eq!(flags[0].args, json!({"text":"replace","press_enter":true}));
        assert_eq!(flags[1].name, "press_key");
        let explicit = actions(&line("type_text example replace=false press_enter=true"), "finish").unwrap().unwrap();
        assert_eq!(explicit[0].args, json!({"text":"example","replace":false,"press_enter":true}));
    }

    #[test]
    fn click_modifiers_belong_to_the_click_and_preserve_the_next_command() {
        for text in ["click 40 60 alt next", "click 40 60 modifiers=alt next", r#"click_area 40 60 ["alt"] next"#] {
            let (name, args, tail) = short::next(text, true).unwrap().unwrap();
            assert_eq!((name, tail), ("click_area", "next"));
            assert_eq!(args, json!({"x":40,"y":60,"modifiers":["alt"]}));
            #[cfg(windows)]
            assert_eq!(realtime::action(name, &args).unwrap().unwrap().args, args);
        }
        let (name, args, tail) = short::next(r#"double_click 40 60 ["ctrl","shift"] next"#, true).unwrap().unwrap();
        assert_eq!((name, tail), ("double_click", "next"));
        assert_eq!(args, json!({"x":40,"y":60,"modifiers":["ctrl","shift"]}));
        #[cfg(windows)]
        assert_eq!(realtime::action(name, &args).unwrap().unwrap().args, args);
        let (_, args, _) = short::next(r#"double_click "按钮" ctrl"#, true).unwrap().unwrap();
        assert_eq!(args, json!({"name":"按钮","modifiers":["ctrl"]}));
        let (_, args, _) = short::next("right_click 40 60 shift", true).unwrap().unwrap();
        assert_eq!(args, json!({"x":40,"y":60,"modifiers":["shift"]}));
        assert!(realtime::action_text("right_click", &args).contains("按住 shift"));
    }

    #[test]
    fn short_hotkeys_keep_their_modifiers_and_neighboring_actions() {
        for text in ["press_key alt + f4", "press_key alt+ f4", "press_key alt +f4", "press_key f4 alt"] {
            let calls = actions(&line(text), "ignore").unwrap().unwrap();
            assert_eq!(calls[0].args, json!({"key":"f4","modifiers":["alt"]}), "{text}");
        }
        let edit = line("click 460 317\npress_key a ctrl\nclick 359 99\npress_key backspace\ntype_text \"轻音少女\"\nfinish");
        let calls = actions(&edit, "finish").unwrap().unwrap();
        assert_eq!(calls.iter().map(|c| c.name).collect::<Vec<_>>(), ["click", "press_key", "click"]);
        assert_eq!(calls[1].args, json!({"key":"a","modifiers":["ctrl"]}));
        let calls = actions(&line("press_key backspace\ntype_text \"轻音少女\"\nfinish"), "finish").unwrap().unwrap();
        assert_eq!(calls[0].args, json!({"key":"backspace"}));
        assert_eq!(calls[1].args["text"], "轻音少女");
        let text = line(r#"press_key Ctrl + Shift + z type_text "alt + f4""#);
        let calls = actions(&text, "ignore").unwrap().unwrap();
        assert_eq!(calls[0].args, json!({"key":"z","modifiers":["Ctrl","Shift"]}));
        assert_eq!(calls[1].args["text"], "alt + f4");
        assert!(actions(&line("press_key ctrl +\nclick 1 2"), "ignore").is_err());
    }

    #[test]
    fn short_actions_keep_quoted_content_and_plan_state() {
        let text = r#"switch_app "Visual Studio Code"
type_text "wait 1\nclick 10 20, \"finish\"" true false
press_key Ctrl+v
press_key "z" ["Ctrl","Shift"]
drag 12 22 37 72
scroll down 3
click "工具 栏"
ask "click 568 423""#;
        let mut calls = Vec::new();
        for batch in text.lines().collect::<Vec<_>>().chunks(MAX_ACTIONS) {
            calls.extend(actions(&line(&batch.join("\n")), "ignore").unwrap().unwrap());
        }
        assert_eq!(calls.len(), 8);
        assert_eq!(calls[0].args["app_name"], "Visual Studio Code");
        assert_eq!(calls[1].args, json!({"text":"wait 1\nclick 10 20, \"finish\"","replace":true,"press_enter":false}));
        assert_eq!(calls[2].args, json!({"key":"v","modifiers":["Ctrl"]}));
        assert_eq!(calls[3].args, json!({"key":"z","modifiers":["Ctrl","Shift"]}));
        assert_eq!(calls[4].args["to_y"], 72);
        assert_eq!(calls[5].args["amount"], 3);
        assert_eq!(calls[6].args["name"], "工具 栏");
        assert_eq!(calls[7].args["question"], "click 568 423");
        let mut pending = VecDeque::from(calls.split_off(6));
        let resumed = plan_actions(&line("resumeplan"), "finish", &mut pending).unwrap().unwrap();
        assert!(pending.is_empty());
        assert_eq!(resumed.len(), 2);
        assert!(actions(&line("ignore"), "ignore").unwrap().is_none());
        assert!(actions(&line("finish"), "finish").unwrap().is_none());
        assert!(actions(&line("resumeplan"), "finish").is_err());
    }

    #[test]
    fn operator_stream_splits_coordinates_and_quoted_text_only_at_command_boundaries() {
        let mut lines = Lines::default();
        let mut feed = |text: &str| lines.feed(&json!({"type":"response.text.delta","delta":text}), "finish").unwrap();
        assert!(feed("click 67").is_empty());
        assert!(feed("1 3").is_empty());
        assert!(feed("55 scr").is_empty());
        let first = feed("oll down 1");
        let Command::Step(click) = &first[0] else { panic!() };
        assert_eq!(click.args, json!({"x":671,"y":355}));
        let second = feed("00\ntype_text '二行\n");
        let Command::Step(scroll) = &second[0] else { panic!() };
        assert_eq!(scroll.args, json!({"direction":"down","amount":100}));
        let third = feed("click 1 2'\n坏掉的第四条");
        let Command::Step(text) = &third[0] else { panic!() };
        assert_eq!(text.args["text"], "二行\nclick 1 2");
        assert!(lines.full());
        assert!(!lines.text().contains("第四条"));
    }

    #[test]
    fn next_ends_only_this_turn_and_preserves_preceding_actions() {
        for text in ["next", "next turn", "next round\nclick 10 20"] {
            assert!(actions(&line(text), "ignore").unwrap().unwrap().is_empty());
        }
        assert!(actions(&line("finish"), "finish").unwrap().is_none());
        assert!(actions(&line("wait 500"), "finish").is_err());
        let calls = actions(&line("type_text \"next\"\nnext\nclick 10 20"), "finish").unwrap().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args["text"], "next");
        let native = json!([
            {"type":"function_call","name":"next","arguments":"{}"},
            {"type":"function_call","name":"click","arguments":"{}"}
        ]);
        assert!(actions(&native, "finish").unwrap().unwrap().is_empty());
    }

    #[test]
    fn chat_streams_video_and_asr_without_desktop_tools() {
        let chat = chat_settings();
        let session = &chat["session"];
        assert_eq!(session["tools"], json!([]));
        assert_eq!(session["input_audio_transcription"]["model"], "qwen3-asr-flash-realtime");
        assert_eq!(session["turn_detection"], json!({"type":"server_vad","interrupt_response":false}));
        assert_eq!(session["video"]["input"]["representation_compact"], "normal");
        let prompt = chat_instructions(&json!({"result":"文件已保存"}));
        assert!(prompt.contains("forward") && prompt.contains("文件已保存") && !prompt.contains("observe"));
        let settings = first_settings(&json!({}), "刚刚切换到画图");
        assert!(settings["session"].get("tools").is_none());
        assert_eq!(settings["session"]["video"]["input"]["representation_compact"], "none");
        assert!(settings["session"]["instructions"].as_str().unwrap().contains("\nignore　"));
        for config in [settings, working_settings(&json!({}), "测试")] {
            let prompt = config["session"]["instructions"].as_str().unwrap();
            assert!(prompt.contains("每轮最多 3 个动作"));
            for command in ["click x y", "double_click x y", "right_click [x y]"] {
                assert!(prompt.contains(&format!("\n{command}")));
            }
            assert!(!prompt.contains("count") && !prompt.contains("click_area"));
        }
        assert!(actions(&json!([{"type":"message","content":[{"text":"好的"}]}]), "ignore").is_err());
    }
}
