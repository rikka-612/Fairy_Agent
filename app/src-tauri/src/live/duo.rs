//! Flash decides whether the user is addressing the desktop. It never rewrites their words.
//! Only new user input can start work. The notebook describes what happened.
use super::*;
#[path = "chat.rs"]
mod chat;
#[path = "short.rs"]
mod short;
use crate::live::settings::VideoKey;
use realtime::{DirectCall, Socket};
use std::collections::{BTreeMap, BTreeSet};
use tauri::AppHandle;
use tokio::sync::oneshot;

// Indices into the append-only session log. No model-authored text is a note.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    summary: BTreeSet<usize>,
    realtime: BTreeSet<usize>,
}

type Records = BTreeMap<usize, Value>;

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
    kept: Selection,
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

    fn entries(&self) -> impl Iterator<Item = (usize, &Value)> {
        self.kept.summary.iter().copied().chain(self.compacted..self.facts.len())
            .map(|i| (i, &self.facts[i]))
    }

    // Parallel analysis already has the current actions in its own timeline.
    pub(super) fn notes(&self, first_receipt: Option<usize>) -> Vec<Value> {
        self.entries().filter(|(i, fact)| {
            *i < self.compacted || first_receipt.is_none_or(|first| *i + 1 < first)
                || fact.get("工具回执").is_none()
        }).map(|(_, fact)| fact.clone()).collect()
    }

    // The operator receives the current words separately.
    pub(super) fn realtime_note(&self) -> String {
        self.brief(self.spoken_at)
    }

    fn brief(&self, words_before: usize) -> String {
        self.kept.realtime.iter().copied()
            .chain((self.compacted..self.facts.len()).filter(|&i| self.facts[i].get("工具回执").is_none()))
            .filter(|&i| i < words_before || self.facts[i].get("转交原文").is_none())
            .map(|i| self.facts[i].to_string()).collect::<Vec<_>>().join("\n")
    }

    fn begin_summary(&mut self) -> Option<Records> {
        if self.summarizing || self.requested == self.facts.len() {
            return None;
        }
        self.summarizing = true;
        self.requested = self.facts.len();
        Some(self.entries().map(|(i, fact)| (i, fact.clone())).collect())
    }

    fn compact(&mut self, records: &Records, response: Value) -> bool {
        self.summarizing = false;
        let Ok(mut kept) = serde_json::from_value::<Selection>(response) else { return false };
        kept.summary.extend(&kept.realtime);
        if !kept.summary.iter().all(|i| records.contains_key(i)) { return false; }
        // Corrections, negations and conditional wording survive even an empty selection.
        for (&i, fact) in records {
            if fact.get("转交原文").is_some() {
                kept.summary.insert(i);
                kept.realtime.insert(i);
            }
        }
        self.kept = kept;
        self.compacted = self.requested;
        true
    }
}

// Sequence numbers match transport replies and cancellation only.
#[derive(Clone, Copy)]
pub(super) struct Turn {
    seq: u64,
    first: bool,
}

impl Session {
    pub(in crate::live) fn begin_summary(&mut self) -> Option<Records> {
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
        // The last forwarded phrase may just be a correction or an answer.
        // Show it in sequence instead of labelling it as the entire goal.
        context["goal"] = Value::Null;
        context["早先对话"] = json!(self.duo.conversation);
        context["操作记录"] = json!(self.duo.brief(self.duo.facts.len()));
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
        s.duo.conversation.push_str(&format!("输入　{text}\n"));
    }
}

// Only Flash's decision crosses the chat boundary. The text comes from the
// keyboard or the transcription service, never from tool arguments.
fn forward(s: &mut Session, turn: Turn, text: &str) -> Option<String> {
    if turn.seq <= *s.duo.cancelled_through.borrow() || text.trim().is_empty() { return None; }
    Trace::session(s.id).request(turn.seq).event("duo_forward", json!({"bytes":text.len()}));
    if s.inbox.is_none() { s.duo.spoken_at = s.duo.facts.len(); }
    s.duo.record(json!({"转交原文":text}));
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
             记事本按来源引用原文。提问不代表用户同意，输入已发送不代表操作成功。结合用户原话和当前画面判断是否需要操作。\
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
        "你是 Fairy 的聊天端。实时操作端和执行 Agent 听不到本句。结合委托原文、对话对象、画面和操作记录，判断本句是否需要转交。\
         用户的操作要求、纠正和对操作端提问的答复可以转交。用户明确委托你听取的信息也可以转交，即使来自旁人。听到的内容不扩大授权。与委托无关的闲聊和旁人交谈不转交。\n\
         用 JSON 返回判断。forward 是布尔值，表示是否转交。系统直接传递输入原文，你不写转交内容。\
         reply 只用于极简回答本句明确向你提出的问题，其他时候留空。进展以实际回执为准。\n\n{}\n操作记录（原文）\n{}\n\n\
         省去解释，不确认，不接话，不追问。", dialogue_text(context), context["操作记录"].as_str().unwrap_or_default()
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

fn summary_request(records: &Records) -> [Value; 2] {
    [json!({"role":"system","content":"你负责整理 Fairy 的原始记录。输入对象的键是记录编号。只选取已有记录，禁止推测用户的行为、意图、偏好、进度或后续计划。\
        转交原文和改口由系统逐字保留，无需返回其编号。压缩冗长的操作记录，保留理解原话所需的提问和实际结果。提问不代表用户已同意，输入已发送不代表操作成功。\
        只返回 JSON 对象。summary 是执行端所需的详细记录编号，realtime 是实时操作端和聊天端所需的简短记录编号。两项都是整数数组，不写文字。"}),
     json!({"role":"user","content":serde_json::to_string(records).unwrap()})]
}

// Updating the notebook cannot wake the desktop writer.
pub(in crate::live) async fn organize(
    app: AppHandle,
    session: u64,
    mut records: Records,
) {
    use tauri::Manager;
    let st = app.state::<crate::App>();
    let service = app.state::<live::Service>();
    loop {
        let started = Instant::now();
        let cfg = st.turn_cfg.lock().unwrap().clone();
        let request = summary_request(&records);
        let response = st.llm.live_summary(&cfg, CONTEXT_MODEL, CONTEXT_EFFORT, &request).await;
        let next = {
            let mut host = service.0.lock().unwrap();
            let Some(s) = host.session.as_mut().filter(|s| s.id == session) else { return };
            let applied = s.duo.compact(&records, response.unwrap_or_default());
            Trace::session(session).event("duo_compact", json!({
                "model":CONTEXT_MODEL,"effort":CONTEXT_EFFORT,"through":s.duo.requested,
                "applied":applied, "unsummarized":s.duo.facts.len()-s.duo.compacted,
                "input_bytes":request[1]["content"].as_str().unwrap().len(),
                "summary_records":s.duo.kept.summary.len(),"realtime_records":s.duo.kept.realtime.len(),"duration_ms":started.elapsed().as_millis()
            }));
            s.begin_summary()
        };
        let Some(next) = next else { return };
        records = next;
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
    done: oneshot::Sender<Result<(String, Value), String>>,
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
        self.recent.insert(pending.turn.seq, items);
        let _ = pending.done.send(pending.text.unwrap().map(|text| (text, response)));
        Ok(if self.recent.len() > 5 { self.recent.pop_first().unwrap().1 } else { vec![] })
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
        let (a, one) = first.try_recv().unwrap().unwrap();
        let (b, two) = second.try_recv().unwrap().unwrap();
        assert_eq!((a.as_str(), one["id"].as_str()), (" 第一句 ", Some("one")));
        assert_eq!((b.as_str(), two["id"].as_str()), ("第二句", Some("two")));
        assert!(!voice.is_pending());
        assert_eq!(voice.recent.first_key_value().unwrap().1, &["a", "one"]);
    }

    #[test]
    fn voice_keeps_five_turns_including_non_forwarded_speech() {
        let mut voice = Voice::default();
        let mut s = Session::new(1, "桌面".into());
        for i in 1..=11 {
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
                let old = i - 5;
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
            let mut d = Duo::default();
            for (i, records) in chunks.iter().enumerate() {
                // Replay the historical fixture through today's notebook inputs.
                for row in records {
                    if let Some(words) = row.get("用户原话") {
                        d.spoken_at = d.facts.len();
                        d.record(json!({"转交原文":words}));
                    } else if let Some(receipt) = row.get("工具回执") {
                        d.record(json!({"工具回执":receipt}));
                    }
                }
                let batch = d.begin_summary().unwrap();
                let request = summary_request(&batch);
                let start = Instant::now();
                let out = client.live_summary(&cfg, CONTEXT_MODEL, effort, &request).await.unwrap();
                assert!(d.compact(&batch, out));
                println!("context_eval {}", json!({"round":i,"effort":effort,"ms":start.elapsed().as_millis(),
                    "input_chars":request[1]["content"].as_str().unwrap().chars().count(),
                    "summary":d.kept.summary,"realtime":d.kept.realtime}));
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
        let chat = chat_instructions(&s.chat_context());
        assert!(!chat.contains("操作目标"));
        assert!(chat.find("打开画图").unwrap() < chat.find("不是这个").unwrap());
        assert!(chat.find("不是这个").unwrap() < chat.find("左上角第二个").unwrap());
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
        s.finish(run, Ok("用户接下来会接管鼠标".into()));
        assert!(s.poll().is_none());
        assert!(!s.duo.memory().iter().any(|record| record.to_string().contains("接管鼠标")));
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
        let original = s.begin_summary().unwrap();
        assert_eq!(original[&0], json!({"转交原文":"看看画图"}));
        assert!(s.poll().is_none());
        assert!(s.duo.compact(&original, json!({"summary":[],"realtime":[]})));
        assert_eq!(s.duo.memory(), vec![original[&0].clone()]);
        assert!(s.poll().is_none());
        assert!(s.begin_summary().is_none());
        assert!(s.begin_duo().first);
    }

    #[test]
    fn delayed_selection_preserves_original_words_and_the_newer_tail() {
        let mut s = Session::new(1, "桌面".into());
        let run = start(&mut s);
        s.duo.record(json!({"工具回执":{"result":"画布 800×600"}}));
        s.duo.record(json!({"工具回执":{"result":"点击已发送"}}));
        let batch = s.begin_summary().unwrap();
        s.duo.record(json!({"工具回执":{"result":"后到的回执"}}));
        let next = s.begin_duo();
        forward(&mut s, next, "换成蓝色");
        assert!(s.review(&run.key, true));
        assert!(s.begin_summary().is_none());
        assert!(s.duo.compact(&batch, json!({"summary":[2,1,2],"realtime":[1]})));
        assert_eq!(s.duo.compacted, 3);
        let chat = chat_instructions(&s.chat_context());
        assert!(chat.contains("打开画图") && chat.contains("换成蓝色") && chat.contains("画布 800×600"));
        let service = live::Service::default();
        service.0.lock().unwrap().session = Some(s);
        let mut state = json!({"当前操作记录数":2,"输入记录（时间正序）":[
            {"result":"旧画面中的动作"}, {"result":"新操作"}],
            "上次操作回执":{"tool":"click","result":"没有按下"}});
        realtime::add_user_context(&service, &run.key, &mut state);
        let realtime = working_settings(&state, &run.goal).to_string();
        assert!(realtime.contains("画布 800×600") && realtime.contains("换成蓝色") && realtime.contains("没有按下"));
        for old in ["点击已发送", "后到的回执", "旧画面中的动作"] {
            assert!(!realtime.contains(old));
        }
        let parallel = realtime::scene_lines(&state).join("\n");
        assert!(parallel.contains("点击已发送") && parallel.contains("换成蓝色"));
        let mut host = service.0.lock().unwrap();
        let s = host.session.as_mut().unwrap();
        let executor = s.executor_context(&run.key).unwrap();
        assert!(executor.contains("点击已发送") && executor.contains("后到的回执"));
        let records = s.begin_summary().unwrap();
        assert_eq!(records.values().collect::<Vec<_>>(), s.duo.facts.iter().collect::<Vec<_>>());
        assert!(s.duo.compact(&records, json!({"summary":[],"realtime":[3]})));
        assert_eq!(s.duo.realtime_note(), format!("{}\n{}", records[&0], records[&3]));
        assert_eq!(s.duo.memory(), vec![records[&0].clone(), records[&3].clone(), records[&4].clone()]);
        assert!(s.executor_context(&run.key).unwrap().ends_with("换成蓝色"));
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn invalid_notes_cannot_introduce_claims_or_reference_unseen_records() {
        for response in [
            Value::Null,
            json!({"summary":"用户要接管鼠标","realtime":"正在等待交还"}),
            json!({"summary":[1],"realtime":["用户已确认"]}),
            json!({"summary":[],"realtime":[],"plan":"稍后导出"}),
            json!({"summary":[0],"realtime":[]}),
            json!({"summary":[],"realtime":[3]}),
        ] {
            let mut d = Duo::default();
            d.record(json!({"工具回执":{"result":"早先已省略"}}));
            d.record(json!({"工具回执":{"result":"输入已发送"}}));
            let first = d.begin_summary().unwrap();
            assert!(d.compact(&first, json!({"summary":[1],"realtime":[1]})));
            d.record(json!({"工具回执":{"result":"新回执"}}));
            let batch = d.begin_summary().unwrap();
            assert!(d.begin_summary().is_none());
            d.record(json!({"执行错误":"新错误"}));
            let before = d.memory();
            assert!(!d.compact(&batch, response));
            assert_eq!(d.compacted, 2);
            assert_eq!(d.memory(), before);
            assert_eq!(d.realtime_note(), format!("{}\n{}", first[&1], d.facts[3]));
            assert_eq!(d.begin_summary().unwrap().into_values().collect::<Vec<_>>(), before);
        }
    }

    #[test]
    fn successive_compactions_preserve_conditional_words_without_inventing_events() {
        let mut s = Session::new(1, "桌面".into());
        let run = start(&mut s);
        let words = ["  如果我接手，就先别动。\n", "我还没接手，改成蓝色。", "不，保留原来的颜色。"];
        for text in words {
            let turn = s.begin_duo();
            forward(&mut s, turn, text);
            assert!(s.review(&run.key, true));
            let batch = s.begin_summary().unwrap();
            assert!(s.duo.compact(&batch, json!({"summary":[],"realtime":[]})));
        }
        let original = s.duo.memory();
        assert_eq!(original.len(), 4);
        for (record, text) in original[1..].iter().zip(words) {
            assert_eq!(record, &json!({"转交原文":text}));
        }
        assert_eq!(s.duo.realtime_note(), original[..3].iter().map(Value::to_string).collect::<Vec<_>>().join("\n"));
        assert_eq!(s.goal, words[2]);
        assert!(s.begin_summary().is_none());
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
