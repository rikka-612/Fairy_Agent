//! The microphone streams to ASR and, on idle turns, to the realtime operator.
//! A separate Omni request handles each finished utterance alongside execution.
use super::*;
#[path = "chat.rs"]
mod chat;
#[path = "short.rs"]
mod short;
use crate::live::settings::VideoKey;
use realtime::{DirectCall, Socket};
use tauri::AppHandle;
use tokio::sync::{mpsc, oneshot};
use base64::{Engine, engine::general_purpose::STANDARD};

// The first operator response may arrive after another utterance.
pub(in crate::live::session) struct Pending {
    ticket: u64,
    pub(super) text: Option<String>,
    details: String,
}

#[derive(Default)]
pub(in crate::live) struct Duo {
    next: u64,
    conversation: String,
    cancelled_through: tokio::sync::watch::Sender<u64>,
    pub(in crate::live::session) waiting: Option<(u64, oneshot::Sender<String>)>,
    pub(in crate::live::session) pending: Option<Pending>,
    pub(in crate::live::session) queue: VecDeque<Utterance>,
    // A new utterance can start before the previous one is routed.
    routing: std::collections::BTreeMap<u64, String>,
    // The log is append-only for the lifetime of this Live session.
    pub(in crate::live::session) facts: Vec<Value>,
    summary: String,
    pub(in crate::live::session) compacted: usize,
    requested: usize,
    summarizing: bool,
}

impl Duo {
    fn has_task(&self, id: u64) -> bool {
        self.facts.iter().any(|f| f["task_id"] == id && f["用户原话"].is_string())
    }

    pub(in crate::live::session) fn record(&mut self, mut fact: Value) {
        fact["id"] = json!(self.facts.len() + 1);
        self.facts.push(fact);
    }

    fn memory(&self) -> Vec<Value> {
        let mut records = Vec::new();
        if self.compacted != 0 {
            records.push(json!({"截至记录":self.compacted,"摘要":self.summary}));
        }
        records.extend_from_slice(&self.facts[self.compacted..]);
        records
    }

    pub(in crate::live::session) fn context(&self) -> Vec<Value> {
        let mut records = self.memory();
        records.extend(self.routing.iter().map(|(ticket, text)| json!({"话次":ticket,"尚未调度的原话":text})));
        records
    }

    fn begin_summary(&mut self) -> Option<(usize, Vec<Value>)> {
        if self.summarizing || self.requested == self.facts.len() {
            return None;
        }
        self.summarizing = true;
        self.requested = self.facts.len();
        Some((self.requested, self.memory()))
    }

    fn compact(&mut self, through: usize, summary: Option<String>) {
        self.summarizing = false;
        if let Some(text) = summary.filter(|t| !t.trim().is_empty()) {
            self.summary = text;
            self.compacted = through;
        }
    }
}

#[derive(Clone, Copy)]
struct Turn {
    ticket: u64,
    can_reference: bool,
    // None means both models heard this turn, even if the first action
    // finished before the conversation responded.
    working: Option<u64>,
    question: Option<u64>,
}

impl Session {
    pub(in crate::live) fn begin_summary(&mut self) -> Option<(usize, Vec<Value>)> {
        self.duo.begin_summary()
    }

    pub(in crate::live) fn cancel_pending_voice(&mut self) {
        self.cancel_voice_through(self.duo.next);
    }

    fn cancel_voice_through(&mut self, ticket: u64) {
        self.duo.pending = None;
        self.duo.routing.retain(|n, _| *n > ticket);
        self.duo.cancelled_through.send_replace(ticket);
    }

    pub(in crate::live) fn ask_user(&mut self, key: &str, question: &str) -> Option<oneshot::Receiver<String>> {
        let run = self.running.as_ref()?;
        run.operator?;
        if run.key != key || run.stop.load(Ordering::SeqCst) { return None; }
        let (tx, rx) = oneshot::channel();
        self.duo.next += 1;
        self.duo.waiting = Some((self.duo.next, tx));
        self.phase = Some(Phase::Question);
        self.question = question.to_owned();
        Some(rx)
    }

    fn chat_context(&self) -> Value {
        let mut context = self.desktop_context();
        context["早先对话"] = json!(self.duo.conversation);
        context["task_id"] = json!(self.working());
        context["queued"] = json!(self.duo.queue.iter().map(|u|
            json!({"task_id":u.operator.as_ref().map(|op|op.task_id), "用户原话":u.goal})
        ).collect::<Vec<_>>());
        context["已有任务"] = json!(self.duo.facts.iter().filter_map(|f| {
            let id = f["task_id"].as_u64()?;
            let text = f.get("用户原话").or_else(|| f.get("用户补充"))?;
            Some(json!({"task_id":id,"原话":text}))
        }).collect::<Vec<_>>());
        context
    }

    // The transcript may already be in conversation. Keep this turn's original
    // history and screen context while replacing the executor's snapshot.
    fn refresh_chat(&self, context: &mut Value) {
        let mut latest = self.chat_context();
        for field in ["早先对话", "foreground", "桌面项目", "任务栏应用按钮"] {
            if let Some(value) = context.get_mut(field) {
                latest[field] = value.take();
            }
        }
        *context = latest;
    }

    pub(super) fn working(&self) -> Option<u64> {
        self.duo
            .pending
            .as_ref()
            .map(|p| p.ticket)
            .or_else(|| self.inbox.as_ref()?.operator.as_ref().map(|o| o.task_id))
            .or_else(|| self.running.as_ref().filter(|r| !r.stop.load(Ordering::SeqCst))?.operator)
    }

    fn begin_duo(&mut self) -> Turn {
        self.duo.next += 1;
        let turn = Turn { ticket: self.duo.next, working: self.working(),
            can_reference: self.duo.compacted != 0 || has_history(&self.duo.facts),
            question: self.duo.waiting.as_ref().map(|(id, _)| *id) };
        if turn.working.is_none() {
            self.duo.pending = Some(Pending { ticket: turn.ticket, text: None, details: String::new() });
        }
        Trace::session(self.id).event(
            "duo_input",
            json!({"ticket":turn.ticket,"working":turn.working,
            "operator":turn.working.is_none(),"facts":self.duo.facts.len()}),
        );
        turn
    }

    fn first_action(
        &mut self,
        turn: Turn,
        text: String,
        target: Option<crate::computer::WindowTarget>,
        prior: Option<u64>,
        calls: Vec<DirectCall>,
        stream: Option<realtime::ActionStream>,
    ) {
        if !self.duo.pending.as_ref().is_some_and(|p| p.ticket == turn.ticket) {
            return;
        }
        let details = self.duo.pending.take().unwrap().details;
        let review = !details.is_empty();
        if calls.is_empty() && !review && prior.is_none() {
            return;
        }
        if let Some(id) = prior && !self.duo.has_task(id) {
            self.feedback = format!("没有找到任务 {id} 的记录");
            Trace::session(self.id).request(turn.ticket).record(
                "operator_failed", json!({"task_id":id}), || json!({"error":self.feedback}),
            );
            return;
        }
        let task_id = prior.unwrap_or(turn.ticket);
        let kind = if prior.is_some() { "用户补充" } else { "用户原话" };
        self.duo.record(json!({"task_id":task_id,"话次":turn.ticket,(kind):text}));
        // Both models can explicitly amend the same task while this first
        // response is pending. Carry its queued words into the same run.
        let mut goal = text + &details;
        if let Some(id) = prior
            && let Some(index) = self.duo.queue.iter().position(|u| u.operator.as_ref().is_some_and(|op| op.task_id == id))
        {
            let queued = self.duo.queue.remove(index).unwrap();
            goal = format!("{}\n用户补充　{goal}", queued.goal);
        }
        self.submit(Utterance {
            goal,
            window: target,
            direct: calls,
            operator: Some(Operator { ticket: turn.ticket, task_id, stream, review }),
            ..Default::default()
        });
    }

    fn add_details(&mut self, id: u64, ticket: u64, text: &str) -> bool {
        if text.trim().is_empty() { return false; }
        let detail = format!("\n用户补充　{text}");
        if let Some(u) = self.inbox.iter_mut().chain(self.duo.queue.iter_mut())
            .find(|u| u.operator.as_ref().is_some_and(|op| op.task_id == id)) {
            u.goal.push_str(&detail);
            if !u.direct.is_empty() {
                u.operator.as_mut().unwrap().review = true;
            }
        } else if let Some(p) = self.duo.pending.as_mut().filter(|p| p.ticket == id) {
            p.details.push_str(&detail);
            // The first response has no issued actions. Once the transcript is
            // known, the operator can reconsider without waiting for that response.
            if let Some(original) = p.text.take() {
                let goal = format!("{original}{}", p.details);
                self.duo.pending = None;
                self.duo.record(json!({"task_id":id,"话次":id,"用户原话":original}));
                self.submit(Utterance {
                    goal, operator: Some(Operator { ticket: id, task_id: id, stream: None, review: true }),
                    ..Default::default()
                });
            }
        } else if let Some(run) = self.running.as_mut()
            .filter(|r| r.operator == Some(id) && !r.stop.load(Ordering::SeqCst)) {
            run.ticket = run.ticket.max(ticket);
            run.review.get_or_insert(run.details.len());
            run.details.push(text.to_owned());
            if self.duo.waiting.take().is_some() {
                self.phase = Some(Phase::Running);
                self.question.clear();
            }
            self.goal.push_str(&detail);
        } else if self.duo.has_task(id) {
            // The previous writer has left. Only the new words need a decision.
            self.duo.queue.push_back(Utterance::supplement(id, ticket, text.to_owned()));
        } else {
            return false;
        }
        self.duo.record(json!({"task_id":id,"话次":ticket,"用户补充":text}));
        true
    }

    fn control(&mut self, turn: Turn, text: &str, name: &str) -> bool {
        let Some(working) = turn.working else { return false };
        if self.working().is_some_and(|current| current != working) {
            return false;
        }
        match name {
            "forward_user_answer_to_operator" if !text.trim().is_empty() => {
                let Some((_, tx)) = self.duo.waiting.take_if(|(id, _)| Some(*id) == turn.question) else {
                    return false;
                };
                self.phase = Some(Phase::Running);
                let question = std::mem::take(&mut self.question);
                self.duo.record(json!({"task_id":working,"话次":turn.ticket,"操作端提问":question,"用户原话":text}));
                return tx.send(text.to_owned()).is_ok();
            }
            "stop" if self.working().is_some() && !self.running.as_ref().is_some_and(|r| r.ticket > turn.ticket) => {
                // A later utterance can already be in chat or queued when stop returns.
                self.cancel_voice_through(turn.ticket);
                self.duo.queue.retain(|u| u.operator.as_ref().is_some_and(|op| op.ticket > turn.ticket));
                self.park_current(Phase::Cancelled);
                self.duo.record(json!({"话次":turn.ticket,"用户原话":text,"调度回执":"已取消当前任务"}));
            }
            "update" | "append" if !text.trim().is_empty() => {
                let input = Utterance {
                    goal: text.to_owned(),
                    operator: Some(Operator { ticket: turn.ticket, task_id: turn.ticket, stream: None, review: false }),
                    ..Default::default()
                };
                if name == "update" {
                    if let Some(original) = self.duo.pending.take().and_then(|p| p.text) {
                        self.duo.record(json!({"用户原话":original}));
                    }
                    self.submit(input);
                } else {
                    self.duo.queue.push_back(input);
                }
                self.duo.record(json!({"task_id":turn.ticket,"话次":turn.ticket,"用户原话":text,"调度":name}));
            }
            _ => return false,
        }
        true
    }
}

fn tool(name: &str, description: &str) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":{}}}})
}

fn operator_settings(scene: String, first: bool, resume: bool) -> Value {
    let mut tools = realtime::desktop_tools();
    tools.push(json!({"type":"function","function":{
        "name":"ask","description":"向用户提问，当前任务保持运行并等待用户的答复。返回用户原话。",
        "parameters":{"type":"object","properties":{"question":{"type":"string","description":"给用户的问题"}},"required":["question"]}
    }}));
    tools.push(if first {
        tool("ignore", "本句无需操作电脑。")
    } else {
        tool("finish", "结束本次桌面操作。")
    });
    if resume { tools.push(live::resume_tool()); }
    let commands = tools.iter().map(short::describe).collect::<Vec<_>>().join("\n");
    realtime::visual_settings(
        format!(
            "你是 Fairy 的操作模型，负责判断用户的操作请求和操作电脑。\
             会话记录包含历史摘要和后续原始记录，话次是说话顺序。本轮所指的对象可能在当前画面里，也可能在早先的任务中。\
             交流由聊天模型负责。你只通过指令行动，可以用 ask 向用户提问。\
             点击和拖拽坐标按整幅画面归一化，左上角 (0,0)，右下角 (1000,1000)，x 向右，y 向下。click 的 x、y 是目标中心坐标。\n\
             每轮最多 {MAX_ACTIONS} 个动作。每行写完即执行，达到上限后看新画面继续。\n\
             动作格式为纯文本指令，每行一个动作，空格分隔，方括号内为可选参数，文本参数用双引号。\n{commands}\n{scene}"
        ),
        Value::Null,
    )
}

fn has_history(facts: &[Value]) -> bool {
    facts.iter().any(|f| f["task_id"].is_number() || f["摘要"].is_string())
}

pub(super) fn first_settings(context: &Value, facts: &[Value]) -> Value {
    let mut lines = vec![format!("会话记录　{}", json!(facts))];
    if has_history(facts) {
        lines.push(short::describe(&tool("add_details", "将本句原话补充到此前记录中 task_id 对应的任务。可以和本轮操作一起返回。")));
    }
    if let Some(front) = context["foreground"].as_str() {
        lines.push(format!("当前窗口　{front}"));
    }
    realtime::desktop_lines(context, &mut lines);
    operator_settings(lines.join("\n"), true, false)
}

pub(super) fn working_settings(state: &Value, goal: &str) -> Value {
    let n = realtime::summarized_steps(state);
    let actions = state["输入记录（时间正序）"].as_array().map_or(&[][..], Vec::as_slice);
    let mut lines = vec![
        format!("会话记录　{}", state["此前记录"]),
        format!("本轮任务 {} 的用户原话　{goal}", state["本轮任务编号"]),
        format!("本轮第 {} 步起的工具回执　{}", n + 1, json!(&actions[n.min(actions.len())..])),
        format!("当前窗口　{}", state["当前前台窗口"]),
    ];
    if n >= actions.len() && let Some(last) = state.get("上次操作回执") {
        lines.push(format!("上次操作回执　{last}"));
    }
    if let Some(details) = state.get("用户补充") {
        lines.push(format!("本轮用户补充　{details}"));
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
    Resume,
    Prior(u64),
    End,
}

fn command(name: &str, call: Result<Option<DirectCall>, String>, end: &str) -> Result<Command, String> {
    if name == end {
        Ok(Command::End)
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
            let step = if name == "add_details" && end == "ignore" {
                Command::Prior(args["task_id"].as_u64().ok_or("缺少补充的任务编号")?)
            } else {
                command(name, realtime::action(name, &args), end)?
            };
            self.consumed = self.text.len() - tail.len();
            self.count += 1;
            ready.push(step);
        }
        if self.count == 0 && event["type"] == "response.done" {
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
    read_actions(output, end, pending, &mut None)
}

#[cfg(test)]
fn read_actions(output: &Value, end: &str, pending: &mut VecDeque<DirectCall>, prior: &mut Option<u64>) -> Result<Option<Vec<DirectCall>>, String> {
    let mut calls = vec![];
    let steps = Lines::default().feed(&json!({"type":"response.done","response":{"output":output}}), end)?;
    for step in steps {
        match step {
            Command::Step(call) => calls.push(call),
            Command::End => (),
            Command::Prior(id) => *prior = Some(id),
            Command::Resume if !pending.is_empty() => calls.extend(pending.drain(..)),
            Command::Resume => return Err("没有待继续的操作".into()),
        }
    }
    Ok((!calls.is_empty() || prior.is_some()).then_some(calls))
}

pub(super) fn chat_settings(context: &Value, busy: bool) -> Value {
    let mut tools = Vec::new();
    let mode = if busy {
        tools.extend([
            tool("stop", "停止正在判断或执行的任务，取消待执行任务。"),
            tool("update", "用用户本句原话更新当前任务，停止旧操作。"),
            tool("append", "将用户本句原话排到队尾，作为一项独立任务。"),
            json!({"type":"function","function":{"name":"add_details",
                "description":"将用户本句原话补充到指定任务。当前任务会重新审视未发步骤，待办保留原顺序。已结束的任务也可补充，执行端会结合原记录和新要求继续判断。",
                "parameters":{"type":"object","properties":{"task_id":{"type":"integer","description":"接收补充的任务编号"}},"required":["task_id"]}}}),
        ]);
        if let Some(q) = context["waiting_for"].as_str().filter(|q| !q.is_empty()) {
            tools.push(tool("forward_user_answer_to_operator", &format!(
                "将用户本句原话交给执行端，作为用户本人对「{q}」的答复。此工具不会发送助手说的话。")));
        }
        "本句尚未交给执行端。你可调用工具转交原话或调整任务，调用后立即结束，不附文字。"
    } else {
        "执行端已收到本句。用户让电脑做事时你只输出 {}。"
    };
    tools.push(tool("observe", "获取当前前台窗口的截图，供回答依赖画面的问题。"));
    let mut instructions = format!(
        "你是 Fairy，默认静默。{mode}\n\
         只回答本句明确向你提出的问题，用 JSON 的 reply 字段极简作答，仅回答所问。\
         进展以实际回执为准。仅在答题缺少必要画面时调用 observe。\n\n{}", dialogue_text(context)
    );
    if busy {
        instructions.push_str(&format!("\n已有任务　{}\n当前任务编号　{}\n待办　{}", context["已有任务"], context["task_id"], context["queued"]));
    }
    instructions.push_str("\n\n省去解释，不确认，不接话，不追问。调度只调工具。其余非提问只输出 {}。");
    json!({"session":{"instructions":instructions,"tools":tools}})
}

fn chat_result(s: &mut Session, turn: Turn, text: &str, output: &Value) -> (Option<String>, Vec<Value>) {
    s.duo.routing.remove(&turn.ticket);
    let mut receipts = vec![];
    let mut dispatched = false;
    for call in output.as_array().into_iter().flatten().filter(|i| i["type"] == "function_call") {
        let name = call["name"].as_str().unwrap_or_default();
        let target = match name {
            "add_details" => call["arguments"].as_str().and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|args| args["task_id"].as_u64()),
            "append" | "update" => Some(turn.ticket),
            _ => turn.working,
        };
        let handled = !dispatched && if name == "add_details" {
            turn.working.is_some() && target.is_some_and(|id| s.add_details(id, turn.ticket, text))
        } else {
            s.control(turn, text, name)
        };
        dispatched |= handled;
        receipts.push(json!({"role":"tool","tool_call_id":call["call_id"],
            "content":json!({"调度已受理":handled,"对应任务":target}).to_string()}));
        Trace::session(s.id).event("duo_control", json!({"ticket":turn.ticket,"name":name,"task_id":target,"applied":handled}));
    }
    if !receipts.is_empty() {
        return (None, receipts);
    }
    // Only the answer belongs in the bubble and subsequent conversation.
    let Some(answer) = super::parse(&realtime::message_text(output)) else {
        return (None, receipts);
    };
    let reply = crate::llm::clean_reply(&answer.reply);
    if !reply.trim().is_empty() {
        s.duo.conversation.push_str(&format!("Fairy　{reply}\n"));
        s.dialogue.last_reply = Some(reply.clone());
        s.feedback = reply.clone();
        return (Some(reply), receipts);
    }
    (None, receipts)
}

fn transcript(s: &mut Session, turn: Turn, text: &str) {
    Trace::session(s.id).request(turn.ticket).record(
        "input_received",
        json!({"bytes":text.len(),"shared":turn.working.is_none()}),
        || json!({"text":text}),
    );
    s.duo.conversation.push_str(&format!("用户　{text}\n"));
    if turn.working.is_some() && turn.ticket > *s.duo.cancelled_through.borrow() {
        s.duo.routing.insert(turn.ticket, text.to_owned());
    }
    if let Some(pending) = s.duo.pending.as_mut().filter(|p| p.ticket == turn.ticket) {
        pending.text = Some(text.to_owned());
    }
}

fn first_stream(socket: Socket, session: u64, turn: Turn, stopped: Option<Instant>) -> realtime::ActionStream {
    socket.actions("ignore", move |response| {
        Trace::session(session).request(turn.ticket).record(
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
    let mut prior = None;
    let mut calls = Vec::new();
    while let Some(step) = stream.next().await? {
        match step {
            Command::Step(call) => calls.push(call),
            Command::Prior(id) => prior = Some(id),
            Command::End => (),
            Command::Resume => return Err("没有待继续的操作".into()),
        }
        // add_details can follow clicks. Resolve the task before submitting it.
        if !turn.can_reference && !calls.is_empty() { break; }
    }
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(frame) = frame.frame {
        let source = std::sync::Arc::new(frame);
        source.bind(&mut calls);
        stream.source = Some(source);
    }
    live::transact(app, session, |s| {
        s.first_action(turn, text, frame.target, prior, calls, Some(stream));
        Ok(())
    })?;
    Ok(())
}

fn failed(app: &AppHandle, session: u64, turn: Turn, error: String) {
    Trace::session(session).request(turn.ticket).record("operator_failed", json!({}), || json!({"error":error}));
    let _ = live::transact(app, session, |s| {
        if s.duo.pending.as_ref().is_some_and(|p| p.ticket == turn.ticket) {
            s.duo.pending = None;
            s.feedback = error;
        }
        Ok(())
    });
}

enum Input {
    Media(Value),
    Commit(OmniTurn),
    Transcript(String),
}

async fn listen(
    app: &AppHandle,
    session: u64,
    turn: Turn,
    key: VideoKey,
    settings: Value,
    mut rx: mpsc::UnboundedReceiver<Input>,
) -> Result<(), String> {
    let mut socket = realtime::connect(&key).await?;
    socket.isolate();
    socket.send_event(&settings).await?;
    let frame = loop {
        match rx.recv().await {
            Some(Input::Media(event)) => socket.send_event(&event).await?,
            Some(Input::Commit(frame)) => break frame,
            _ => return Err("语音未完成".into()),
        }
    };
    socket.send_event(&json!({"type":"input_audio_buffer.commit"})).await?;
    socket.send_event(&json!({"type":"response.create"})).await?;
    let stream = first_stream(socket, session, turn, frame.stopped);
    let text = rx.recv().await;
    let Some(Input::Transcript(text)) = text else {
        return Err("没有收到语音转写".into());
    };
    apply_first(app, session, turn, text, frame, stream).await
}

const CONTEXT_MODEL: &str = "gpt-6.1-terra";
const CONTEXT_EFFORT: &str = "medium";

fn summary_request(records: &[Value]) -> [Value; 2] {
    [json!({"role":"system","content":"你为 Fairy 整理连续桌面操作的历史。把先前摘要和新增记录合成一份简短的中文摘要，输出 JSON，summary 字段为文本。\
        话次表示说话顺序，task_id 表示所关联的任务。保留可供后续回指的任务编号、对象、用户要求和纠正、关键发现及实际进展。\
        区分用户原话、模型的观察或推测、工具回执。建议和已发出的输入不代表操作成功。你只写历史，不制定计划。"}),
     json!({"role":"user","content":json!(records).to_string()})]
}

// Publishing a prefix never polls the dispatcher, wakes a writer or changes
// which task owns the desktop. New records coalesce while the request runs.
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
        let summary = response.as_ref().and_then(|v| v["summary"].as_str()).map(str::to_owned);
        let next = {
            let mut host = service.0.lock().unwrap();
            let Some(s) = host.session.as_mut().filter(|s| s.id == session) else { return };
            s.duo.compact(through, summary);
            Trace::session(session).event("duo_compact", json!({
                "model":CONTEXT_MODEL,"effort":CONTEXT_EFFORT,"through":through,
                "applied":s.duo.compacted == through, "pending":s.duo.facts.len()-s.duo.compacted,
                "input_bytes":request[1]["content"].as_str().unwrap().len(),
                "summary_bytes":s.duo.summary.len(),"duration_ms":started.elapsed().as_millis()
            }));
            s.begin_summary()
        };
        let Some(next) = next else { return };
        batch = next;
    }
}

struct Transcription {
    turn: Turn,
    operator: Option<mpsc::UnboundedSender<Input>>,
    chat: oneshot::Sender<String>,
}

#[derive(Default)]
pub(super) struct Voice {
    turn: Option<(Turn, Value)>,
    // Retain the onset while the transcription service detects speech.
    prefix: VecDeque<(u64, Vec<u8>)>,
    bytes: u64,
    pcm: Vec<u8>,
    stream: Option<mpsc::UnboundedSender<Input>>,
    pending: std::collections::HashMap<String, Transcription>,
}

impl Voice {
    pub(super) fn audio(&mut self, event: &Value, pcm: &[u8], speaking: bool) {
        self.bytes += pcm.len() as u64;
        if speaking {
            self.pcm.extend_from_slice(pcm);
            if let Some(tx) = &self.stream {
                let _ = tx.send(Input::Media(event.clone()));
            }
        } else {
            self.prefix.push_back((self.bytes, pcm.to_vec()));
            while self.prefix.front().is_some_and(|(end, _)| end + 32000 < self.bytes) {
                self.prefix.pop_front();
            }
        }
    }

    pub(super) fn has_operator(&self) -> bool {
        self.stream.is_some()
    }

    pub(super) fn image(&self, event: &Value) {
        if let Some(tx) = &self.stream {
            let _ = tx.send(Input::Media(event.clone()));
        }
    }

    pub(super) fn start(&mut self, app: &AppHandle, session: u64, key: &VideoKey,
        scene: &Value, start_ms: u64) -> Result<(), String> {
        let mut first = None;
        live::transact(app, session, |s| {
            let mut context = s.chat_context();
            context["foreground"] = scene["foreground"].clone();
            let turn = s.begin_duo();
            if turn.working.is_none() {
                first = Some((turn, first_settings(scene, &s.duo.context())));
            }
            self.turn = Some((turn, context));
            Ok(())
        })?;
        self.pcm.clear();
        for (_, pcm) in self.prefix.drain(..).filter(|(end, _)| *end > start_ms * 32) {
            self.pcm.extend_from_slice(&pcm);
        }
        if let Some((turn, settings)) = first {
            let (tx, rx) = mpsc::unbounded_channel();
            if !self.pcm.is_empty() {
                let _ = tx.send(Input::Media(json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(&self.pcm)})));
            }
            self.stream = Some(tx);
            let key = key.clone();
            let app = app.clone();
            tokio::spawn(async move {
                if let Err(error) = listen(&app, session, turn, key, settings, rx).await {
                    failed(&app, session, turn, error);
                }
            });
        }
        Ok(())
    }

    pub(super) fn commit(&mut self, app: &AppHandle, session: u64, key: &VideoKey,
        frame: &mut OmniTurn, end_ms: Option<u64>) {
        let Some((turn, context)) = self.turn.take() else { return };
        let operator = self.stream.take();
        if let Some(tx) = &operator {
            let _ = tx.send(Input::Commit(OmniTurn {
                stopped: frame.stopped,
                target: frame.target,
                #[cfg(any(windows, target_os = "macos"))]
                frame: frame.frame.take(),
                ..Default::default()
            }));
        }
        let (chat, rx) = oneshot::channel();
        self.pending.insert(frame.item.clone(), Transcription { turn, operator, chat });
        let mut pcm = std::mem::take(&mut self.pcm);
        if let Some(end) = end_ms {
            pcm.truncate(pcm.len().saturating_sub(self.bytes.saturating_sub(end * 32) as usize));
        }
        chat::start(app, session, key, turn, context, chat::Input::Voice(pcm, rx));
    }

    pub(super) fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn transcription(&mut self, app: &AppHandle, session: u64,
        item: &str, text: &str, speaking: bool) -> Result<(), String> {
        let Some(job) = self.pending.remove(item) else { return Ok(()) };
        live::transact(app, session, |s| {
            s.speaking = speaking;
            transcript(s, job.turn, text);
            Ok(())
        })?;
        if let Some(tx) = job.operator {
            let _ = tx.send(Input::Transcript(text.to_owned()));
        }
        let _ = job.chat.send(text.to_owned());
        Ok(())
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
        let facts = s.duo.context();
        transcript(s, turn, &text);
        prepared = Some((turn, context, facts));
        Ok(())
    })?;
    let (turn, mut context, facts) = prepared.unwrap();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut frame = OmniTurn { target, stopped: Some(Instant::now()), ..Default::default() };
        #[cfg(any(windows, target_os = "macos"))]
        let vision = live::vision(&app);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(window) = target && let Some(vision) = &vision {
            context["foreground"] =
                json!(realtime::window_label(&crate::computer::live_vision::window_info(window)));
            vision.add_desktop_names(Some(window), &mut context);
        }
        chat::start(&app, session, &key, turn, context.clone(), chat::Input::Keyboard(text.clone()));
        let operator = async {
            if turn.working.is_some() {
                return Ok(());
            }
            #[cfg(any(windows, target_os = "macos"))]
            let image = if let Some(window) = target && let Some(vision) = vision
                && let Ok((jpeg, pixels)) = vision.next_frame(window, Instant::now(), true).await
            {
                frame.frame = Some(pixels);
                Some(jpeg)
            } else { None };
            #[cfg(not(any(windows, target_os = "macos")))]
            let image: Option<String> = None;
            let mut socket = realtime::connect(&key).await?;
            socket.isolate();
            socket.manual_turn(&first_settings(&context, &facts), image.as_deref(), Some(&text)).await?;
            let stream = first_stream(socket, session, turn, frame.stopped);
            apply_first(&app, session, turn, text.clone(), frame, stream).await
        };
        if let Err(error) = operator.await {
            failed(&app, session, turn, error);
        }
    });
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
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
                    "input_chars":request[1]["content"].as_str().unwrap().chars().count(),"summary":summary}));
                prior = vec![json!({"摘要":summary})];
            }
        }
    }

    fn calls() -> Vec<DirectCall> {
        actions(&json!([{"type":"function_call","name":"switch_app","arguments":r#"{"app_name":"画图","goal":"模型猜测"}"#}]),"ignore").unwrap().unwrap()
    }
    fn start(s: &mut Session) -> (Turn, Run) {
        let turn = s.begin_duo();
        let text = "打开画图";
        transcript(s, turn, text);
        s.first_action(turn, text.into(), None, None, calls(), None);
        (turn, s.poll().unwrap())
    }

    #[test]
    fn chat_displays_only_the_answer_and_dispatches_only_structured_calls() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let turn = s.begin_duo();
        for leaked in ["<tool_call>\n<function=computer_use>\n</function>\n</tool_call>",
                       "<tool_call>\n<function=computer_use>\n<parameter=coordinate"] {
            let output = line(&json!({"reply":format!("画图。 {leaked}")}).to_string());
            let (reply, receipts) = chat_result(&mut s, turn, "刚才我让你打开什么？", &output);
            assert_eq!(reply.as_deref(), Some("画图。"));
            assert_eq!(s.dialogue.last_reply.as_deref(), Some("画图。"));
            assert_eq!(s.feedback, "画图。");
            assert!(receipts.is_empty() && s.dispatch_ready(&run.key).unwrap());
        }
        let output = json!([{"type":"message","content":[{"text":"<tool_call>"}]},
            {"type":"function_call","name":"stop","call_id":"stop1","arguments":"{}"}]);
        let (reply, receipts) = chat_result(&mut s, turn, "停一下", &output);
        assert!(reply.is_none());
        assert_eq!(receipts.len(), 1);
        assert!(s.dispatch_ready(&run.key).is_err());
    }

    #[test]
    fn job_finishing_mid_sentence_is_visible_before_routing() {
        let mut s = Session::new(1, "桌面".into());
        let (_, mut run) = start(&mut s);
        let turn = s.begin_duo();
        let mut context = s.chat_context();
        run.omni = false;
        s.finish(run, Ok("已导出到报告目录".into()));
        s.refresh_chat(&mut context);
        assert_eq!(context["result"], "已导出到报告目录");
        assert!(context["task_id"].is_null());
        let settings = chat_settings(&context, turn.working.is_some());
        let prompt = settings["session"]["instructions"].as_str().unwrap();
        assert!(!prompt.contains("执行端正在工作") && !prompt.contains("执行端也收到了用户原话"));
        assert!(s.control(turn, "再做一份英文版", "append"));
        assert_eq!(s.poll().unwrap().goal, "再做一份英文版");
    }

    #[test]
    fn new_receipt_keeps_the_original_turn_and_scene() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let turn = s.begin_duo();
        let mut context = s.chat_context();
        context["foreground"] = json!("编辑器");
        context["桌面项目"] = json!(["会议笔记"]);
        let earlier = context["早先对话"].clone();
        transcript(&mut s, turn, "导出成功了吗");
        s.step(&run.key, "导出", Some(false));
        s.refresh_chat(&mut context);
        assert_eq!(context["last_step"], "导出（未确认）");
        assert_eq!(context["早先对话"], earlier);
        assert_eq!(context["foreground"], "编辑器");
        assert_eq!(context["桌面项目"], json!(["会议笔记"]));
    }

    #[test]
    fn both_models_see_public_analysis_separately_from_execution_reports() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let update = s.begin_duo();
        assert!(s.control(update, "改成蓝色", "update"));
        s.finish(run, Err("已停止".into()));
        let mut next = s.poll().unwrap();
        s.analysis(1, "看左侧工具栏");
        let state = json!({"此前记录":s.duo.context(),
            "输入记录（时间正序）":[{"tool":"click","result":"点击未发送"}],
            "当前前台窗口":"画图","last_reply":"聊天内容",
            (realtime::ADVICE):{"发起分析时已有的操作记录数":1,"消息":"看左侧工具栏"}});
        let settings = working_settings(&state, &next.goal);
        let prompt = settings["session"]["instructions"].as_str().unwrap();
        for text in ["打开画图", "改成蓝色", "点击未发送", "看左侧工具栏", "第 1 步后"] {
            assert!(prompt.contains(text), "{prompt}");
        }
        assert!(!prompt.contains("聊天内容"));
        assert_eq!(s.duo.facts.last().unwrap()["执行端分析"], "看左侧工具栏");
        assert!(s.executor_context(&next.key).unwrap().contains("打开画图"));
        assert!(next.checkpoint.context.shared.contains("改成蓝色"));
        next.omni = false;
        s.finish(next, Ok("已完成绘制".into()));
        assert_eq!(s.result, "已完成绘制");
        assert_eq!(s.duo.facts.last().unwrap()["执行报告"], "已完成绘制");
    }

    #[test]
    fn chat_cannot_start_or_repeat_an_idle_action() {
        let mut s = Session::new(1, "桌面".into());
        let (turn, run) = start(&mut s);
        assert_eq!(run.goal, "打开画图");
        assert!(!s.control(turn, "再开一次", "append"));
        s.finish(run, Ok("模型推断".into()));
        assert!(s.view().feedback.is_empty());
        assert!(!s.control(turn, "再开一次", "update"));
        assert!(s.poll().is_none());
        let turn = s.begin_duo();
        let output = json!([{"type":"function_call","name":"ignore","arguments":"{}"}]);
        assert!(actions(&output, "ignore").unwrap().is_none());
        s.first_action(turn, "你好".into(), None, None, vec![], None);
        assert!(s.poll().is_none());
        assert_eq!(s.view().activity, Activity::Waiting);
    }

    #[test]
    fn ignored_speech_is_chat_only_even_during_background_summary() {
        let mut s = Session::new(1, "画图".into());
        let (_, run) = start(&mut s);
        s.finish(run, Ok(String::new()));
        let (through, original) = s.begin_summary().unwrap();
        let turn = s.begin_duo();
        transcript(&mut s, turn, "周末天气怎样");
        let chat = line(r#"{"reply":"你在哪个城市？"}"#);
        chat_result(&mut s, turn, "周末天气怎样", &chat);
        assert_eq!(s.duo.facts, original);
        s.first_action(turn, "周末天气怎样".into(), None, None, vec![], None);
        s.duo.compact(through, Some("任务 1 打开画图".into()));
        assert_eq!(s.duo.facts, original);
        assert!(s.begin_summary().is_none());
        assert_eq!(s.dialogue.last_reply.as_deref(), Some("你在哪个城市？"));
        let next = first_settings(&s.desktop_context(), &s.duo.context()).to_string();
        assert!(next.contains("打开画图"));
        assert!(!next.contains("周末") && !next.contains("城市"));
    }

    #[test]
    fn a_new_pending_request_never_inherits_the_previous_cancelled_state() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        s.park(Phase::Cancelled);
        s.finish(run, Err("已停止".into()));
        let next = s.begin_duo();
        let pending = s.desktop_context();
        assert!(pending["goal"].is_null());
        assert_eq!(pending["phase"], "正在判断本轮输入");
        transcript(&mut s, next, "打开计算器");
        let context = s.desktop_context();
        assert_eq!(context["goal"], "打开计算器");
        assert!(!context.to_string().contains("画图"));
        assert!(s.working().is_some());
    }

    #[test]
    fn stop_while_thinking_invalidates_the_first_action_without_closing_the_mic() {
        let mut s = Session::new(1, "桌面".into());
        s.microphone = Some("mic".into());
        let first = s.begin_duo();
        assert_eq!(s.view().activity, Activity::Working);
        let stop = s.begin_duo();
        assert_eq!(stop.working, Some(first.ticket));
        let control = json!([{"type":"function_call","name":"stop","call_id":"stop1","arguments":"{}"}]);
        let (_, receipts) = chat_result(&mut s, stop, "不用了", &control);
        assert_eq!(receipts[0]["tool_call_id"], "stop1");
        let receipt: Value = serde_json::from_str(receipts[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(receipt["调度已受理"], true);
        s.first_action(first, "打开画图".into(), None, None, calls(), None);
        assert!(s.poll().is_none());
        assert_eq!(s.microphone.as_deref(), Some("mic"));
        assert_eq!(s.view().phase, Some(Phase::Cancelled));
    }

    #[test]
    fn stop_reply_leaves_later_chat_and_queued_work_intact() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let old = s.begin_duo();
        assert!(s.control(old, "导出草稿", "append"));
        let stop = s.begin_duo();
        let later = s.begin_duo();
        let speaking = s.begin_duo();
        assert!(s.control(later, "打开日历", "append"));
        assert!(s.control(stop, "先停一下", "stop"));
        assert!(s.dispatch_ready(&run.key).is_err());
        assert_eq!(*s.duo.cancelled_through.borrow(), stop.ticket);
        assert!(speaking.ticket > *s.duo.cancelled_through.borrow());
        s.finish(run, Err("已停止".into()));
        assert_eq!(s.poll().unwrap().goal, "打开日历");
        let prior = s.duo.context();
        assert_eq!(prior[0]["用户原话"], "打开画图");
        let cancelled = prior.last().unwrap();
        assert_eq!(cancelled["用户原话"], "先停一下");
        assert_eq!(cancelled["调度回执"], "已取消当前任务");
        assert!(s.duo.queue.is_empty());
        s.stop();
        assert_eq!(*s.duo.cancelled_through.borrow(), speaking.ticket);
    }

    #[test]
    fn update_and_append_use_verbatim_speech_and_one_writer() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let side = s.begin_duo();
        chat_result(&mut s, side, "你好", &json!([{"type":"message","content":[{"text":"聊天答复"}]}]));
        assert!(s.dispatch_ready(&run.key).unwrap());
        let extra = s.begin_duo();
        assert!(s.control(extra, "然后打开 Word", "append"));
        assert!(s.dispatch_ready(&run.key).unwrap());
        let update = s.begin_duo();
        chat_result(
            &mut s,
            update,
            "换成蓝色",
            &json!([{"type":"function_call","name":"update",
            "arguments":r#"{"goal":"擅自改写"}"#}]),
        );
        assert!(s.dispatch_ready(&run.key).is_err());
        assert!(s.poll().is_none());
        s.finish(run, Err("旧操作结束".into()));
        let second = s.poll().unwrap();
        assert_eq!(second.goal, "换成蓝色");
        assert!(!s.control(side, "过期的停止", "stop"));
        assert!(!json!(s.duo.facts).to_string().contains("聊天答复"));
        assert!(!json!(s.duo.facts).to_string().contains("擅自改写"));
        s.finish(second, Ok(String::new()));
        let third = s.poll().unwrap();
        assert_eq!(third.goal, "然后打开 Word");
        s.finish(third, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn compaction_publishes_just_the_prefix_and_coalesces_later_records() {
        let mut d = Duo::default();
        d.record(json!({"用户原话":"我画的是圣诞树"}));
        d.record(json!({"工具回执":{"tool":"wait","ok":true}}));
        let (through, _) = d.begin_summary().unwrap();
        assert!(d.begin_summary().is_none());
        d.record(json!({"工具回执":{"tool":"click","ok":false,"result":"没有匹配目标"}}));
        let snapshot = d.facts.clone();
        assert!(d.begin_summary().is_none());
        d.compact(through, Some("用户画的是圣诞树".into()));
        assert_eq!(d.facts, snapshot);
        let (next, records) = d.begin_summary().unwrap();
        assert_eq!(records, vec![json!({"截至记录":2,"摘要":"用户画的是圣诞树"}),snapshot[2].clone()]);
        d.compact(next, None);
        assert_eq!(d.context(), records);
        assert!(d.begin_summary().is_none());
        let prompt = first_settings(
            &json!({"goal":"模型猜测","last_reply":"已成功","result":"已画好",
            "foreground":"画图"}),
            &d.context(),
        )
        .to_string();
        assert!(prompt.contains("圣诞树") && prompt.contains("没有匹配目标"));
        for excluded in ["模型猜测", "已成功", "已画好", "desktop_request", "reply"] {
            assert!(!prompt.contains(excluded));
        }
    }

    #[test]
    fn delayed_chat_and_operator_amend_the_same_task_once_without_waiting_for_memory() {
        let mut s = Session::new(1, "桌面".into());
        let (original, run) = start(&mut s);
        let (through, _) = s.begin_summary().unwrap();
        let late = s.begin_duo();
        s.finish(run, Ok(String::new()));
        let detail = "给角色背上书包";
        transcript(&mut s, late, detail);
        let next = s.begin_duo();
        let first = first_settings(&s.desktop_context(), &s.duo.context()).to_string();
        assert!(first.contains(detail) && first.contains("尚未调度"));
        let (_, controls) = chat_result(&mut s, late, detail, &json!([{"type":"function_call",
            "name":"add_details","arguments":json!({"task_id":original.ticket}).to_string()}]));
        assert!(controls[0]["content"].as_str().unwrap().contains("true"));
        assert!(s.poll().is_none());
        assert_eq!(json!(s.duo.context()).to_string().matches(detail).count(), 1);
        let text = "点到他的装扮";
        transcript(&mut s, next, text);
        s.first_action(next, text.into(), None, Some(original.ticket), calls(), None);
        let run = s.poll().unwrap();
        assert_eq!(s.working(), Some(original.ticket));
        assert_eq!(run.goal, format!("{detail}\n用户补充　{text}"));
        assert_eq!(run.direct.len(), 1);
        assert!(s.executor_context(&run.key).unwrap().contains(detail));
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
        s.duo.compact(through, Some("任务 1 打开画图".into()));
        assert!(s.poll().is_none());
        assert!(json!(s.duo.context()).to_string().contains(detail));
    }

    #[test]
    fn separate_task_sees_accepted_words_while_their_writer_is_still_queued() {
        let mut s = Session::new(1, "桌面".into());
        let (original, run) = start(&mut s);
        let late = s.begin_duo();
        s.finish(run, Ok(String::new()));
        let next = s.begin_duo();
        let words = "把封面换成横版";
        assert!(s.add_details(original.ticket, late.ticket, words));
        s.first_action(next, "查一下尺寸".into(), None, None, calls(), None);
        let now = s.poll().unwrap();
        assert!(s.executor_context(&now.key).unwrap().contains(words));
        assert_eq!(s.working(), Some(next.ticket));
        s.finish(now, Ok(String::new()));
        let later = s.poll().unwrap();
        assert_eq!(s.working(), Some(original.ticket));
        assert_eq!(later.goal, words);
        s.finish(later, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn active_models_refresh_a_shared_summary_without_repeating_covered_actions() {
        let service = live::Service::default();
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        s.step(&run.key, "画线", Some(true));
        let (through, _) = s.begin_summary().unwrap();
        let correction = s.begin_duo();
        assert!(s.add_details(first.ticket, correction.ticket, "改成浅蓝色"));
        s.analysis(1, "目前选中的是铅笔");
        s.step(&run.key, "检查", Some(false));
        assert!(s.begin_summary().is_none());
        let mut state = json!({"当前操作记录数":2, "输入记录（时间正序）":[
            {"result":"旧操作已派发"}, {"result":"新操作没有发送"}]});
        service.0.lock().unwrap().session = Some(s);
        realtime::add_user_context(&service, &run.key, &mut state);
        let pending = working_settings(&state, &run.goal).to_string();
        assert!(pending.contains("旧操作已派发") && pending.contains("改成浅蓝色"));
        let executor = {
            let mut host = service.0.lock().unwrap();
            let s = host.session.as_mut().unwrap();
            s.duo.compact(through, Some("任务 1 已尝试画线".into()));
            assert_eq!(s.working(), Some(first.ticket));
            s.executor_context(&run.key).unwrap()
        };
        realtime::add_user_context(&service, &run.key, &mut state);
        let operator = working_settings(&state, &run.goal).to_string();
        for shared in ["已尝试画线", "改成浅蓝色", "目前选中的是铅笔"] {
            assert!(operator.contains(shared) && executor.contains(shared));
        }
        assert!(!operator.contains("旧操作已派发"));
        assert!(operator.contains("新操作没有发送"));
        assert_eq!(realtime::summarized_steps(&state), 1);
        assert_eq!(state["输入记录（时间正序）"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn only_the_waiting_question_gets_the_users_own_answer() {
        let mut s = Session::new(1, "桌面".into());
        let (_, run) = start(&mut s);
        let before = s.begin_duo();
        let forward = "forward_user_answer_to_operator";
        assert!(!chat_settings(&s.chat_context(), true).to_string().contains(forward));
        let mut answer = s.ask_user(&run.key, "画在哪一边？").unwrap();
        assert!(chat_settings(&s.chat_context(), true).to_string().contains(forward));
        assert!(!s.control(before, "前一句", forward));
        let clarify = s.begin_duo();
        chat_result(&mut s, clarify, "你觉得呢？", &line(r#"{"reply":"右边。"}"#));
        assert_eq!(s.view().question, "画在哪一边？");
        let reply = s.begin_duo();
        chat_result(&mut s, reply, "就左边吧", &json!([{"type":"function_call","name":forward,
            "arguments":r#"{"answer":"右边"}"#}]));
        assert_eq!(answer.try_recv().unwrap(), "就左边吧");
        assert!(s.dispatch_ready(&run.key).unwrap());
        assert_eq!(s.view().phase, Some(Phase::Running));
        assert!(!json!(s.duo.facts).to_string().contains("右边"));
        let mut second = s.ask_user(&run.key, "画多大？").unwrap();
        assert!(!s.control(clarify, "过期答复", forward));
        let stop = s.begin_duo();
        assert!(s.control(stop, "停一下", "stop"));
        assert_eq!(second.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(s.dispatch_ready(&run.key).is_err());
    }

    #[test]
    fn supplement_during_initial_generation_retires_the_late_response() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        transcript(&mut s, first, "画一棵树");
        assert!(s.add_details(first.ticket, s.duo.next, "用蓝色"));
        let run = s.poll().unwrap();
        assert_eq!(run.goal, "画一棵树\n用户补充　用蓝色");
        assert!(run.direct.is_empty());
        s.first_action(first, "画一棵树".into(), None, None, calls(), None);
        assert!(s.inbox.is_none() && !run.stop.load(Ordering::SeqCst));
    }

    #[test]
    fn only_the_supplemented_plan_is_interrupted() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        assert!(s.add_details(first.ticket, s.duo.next, "用蓝色"));
        s.first_action(first, "画一棵树".into(), None, None, calls(), None);
        let run = s.poll().unwrap();
        assert!(run.goal.contains("用蓝色"));
        let service = live::Service::default();
        service.0.lock().unwrap().session = Some(s);
        assert!(!service.review("过期任务", true));
        assert!(service.review(&run.key, true));
        assert!(!service.review(&run.key, false));
        {
            let mut host = service.0.lock().unwrap();
            let s = host.session.as_mut().unwrap();
            let queued = s.begin_duo();
            assert!(s.control(queued, "再画一棵", "append"));
            assert!(s.add_details(queued.ticket, s.duo.next, "在右侧"));
            assert!(s.running.as_ref().unwrap().review.is_none());
            assert!(s.add_details(first.ticket, s.duo.next, "用蜡笔画"));
            assert!(s.add_details(first.ticket, s.duo.next, "浅蓝色"));
            assert_eq!(s.details(&run.key).unwrap(), ["用蜡笔画", "浅蓝色"]);
            assert!(s.poll().is_none());
        }
        assert!(service.review(&run.key, true));
        assert!(!service.review(&run.key, true));
        assert!(!run.stop.load(Ordering::SeqCst));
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

    #[test]
    fn late_details_amend_the_completed_task_with_its_receipt_and_no_replayed_input() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        s.duo.record(json!({"task_id":first.ticket,"工具回执":{"tool":"switch_app","result":"画图已在前台"}}));
        let late = s.begin_duo();
        let mut context = s.chat_context();
        let old_key = run.key.clone();
        s.finish(run, Ok(String::new()));
        let (through, _) = s.begin_summary().unwrap();
        s.duo.compact(through, Some("任务 1 打开画图，画图已在前台".into()));
        s.refresh_chat(&mut context);
        assert!(context["task_id"].is_null());
        assert_eq!(context["已有任务"][0]["task_id"], first.ticket);
        let text = "把线条调细一点";
        let (reply, receipts) = chat_result(&mut s, late, text, &json!([{"type":"function_call",
            "name":"add_details","arguments":json!({"task_id":first.ticket}).to_string()}]));
        let receipt: Value = serde_json::from_str(receipts[0]["content"].as_str().unwrap()).unwrap();
        assert!(reply.is_none());
        assert_eq!(receipt, json!({"调度已受理":true,"对应任务":first.ticket}));
        let next = s.poll().unwrap();
        assert_ne!(old_key, next.key);
        assert_eq!(s.working(), Some(first.ticket));
        assert_eq!(next.goal, text);
        assert!(next.direct.is_empty());
        let context = s.executor_context(&next.key).unwrap();
        assert!(context.contains("画图已在前台"));
        assert!(context.contains("打开画图"));
        assert_eq!(s.duo.facts.last().unwrap()["用户补充"], text);
        s.finish(next, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn finish_only_carries_forward_the_details_the_writer_did_not_read() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        let one = s.begin_duo();
        assert!(s.add_details(first.ticket, one.ticket, "背景用蓝色"));
        assert!(s.review(&run.key, true));
        let two = s.begin_duo();
        assert!(s.add_details(first.ticket, two.ticket, "加一条白线"));
        assert!(s.review(&run.key, false));
        s.finish(run, Ok(String::new()));
        let next = s.poll().unwrap();
        assert_eq!(s.working(), Some(first.ticket));
        assert_eq!(next.goal, "加一条白线");
        assert!(next.direct.is_empty());
        let notes = s.duo.facts.iter().filter_map(|f| f["用户补充"].as_str()).collect::<Vec<_>>();
        assert_eq!(notes, ["背景用蓝色", "加一条白线"]);
        s.finish(next, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn editing_an_earlier_task_during_other_work_keeps_its_own_identity_and_order() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        let later = s.begin_duo();
        assert!(s.control(later, "查列车时刻", "append"));
        s.finish(run, Ok(String::new()));
        let train = s.poll().unwrap();
        let edit = s.begin_duo();
        assert!(!s.add_details(999, edit.ticket, "无此记录"));
        assert!(s.add_details(first.ticket, edit.ticket, "给画面加个边框"));
        let more = s.begin_duo();
        assert!(s.add_details(first.ticket, more.ticket, "用深绿色"));
        assert!(s.dispatch_ready(&train.key).unwrap());
        assert!(s.details(&train.key).is_none() && s.poll().is_none());
        assert_eq!(s.duo.queue.len(), 1);
        s.finish(train, Ok(String::new()));
        let edit = s.poll().unwrap();
        assert_eq!(s.working(), Some(first.ticket));
        assert_eq!(edit.goal, "给画面加个边框\n用户补充　用深绿色");
        assert!(!edit.goal.contains("列车"));
        s.finish(edit, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn missing_task_reference_reports_the_rejected_id_and_releases_the_turn() {
        let mut s = Session::new(1, "桌面".into());
        let turn = s.begin_duo();
        s.first_action(turn, "补充图片".into(), None, Some(turn.ticket), vec![], None);
        assert_eq!(s.feedback, format!("没有找到任务 {} 的记录", turn.ticket));
        assert!(s.poll().is_none());
        assert!(s.begin_duo().working.is_none());
    }

    #[test]
    fn idle_operator_can_continue_a_finished_task_without_a_second_chat_dispatch() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        s.finish(run, Ok(String::new()));
        let settings = first_settings(&s.desktop_context(), &s.duo.facts);
        assert!(settings["session"]["instructions"].as_str().unwrap().contains("add_details task_id"));
        for (command, count) in [("add_details 1", 0), ("add_details 1\nclick 234 560", 1)] {
            let turn = s.begin_duo();
            assert!(turn.working.is_none());
            let mut prior = None;
            let calls = read_actions(&line(command), "ignore", &mut VecDeque::new(), &mut prior).unwrap().unwrap();
            s.first_action(turn, "把标题居中".into(), None, prior, calls, None);
            let resumed = s.poll().unwrap();
            assert_eq!(resumed.direct.len(), count);
            assert_eq!(s.working(), Some(first.ticket));
            assert_eq!(s.duo.facts.last().unwrap()["task_id"], first.ticket);
            assert!(!s.control(turn, "重复操作", "append"));
            s.finish(resumed, Ok(String::new()));
            assert!(s.poll().is_none());
        }
    }

    #[test]
    fn stop_does_not_cancel_a_later_edit_of_the_same_finished_task() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        let stop = s.begin_duo();
        let edit = s.begin_duo();
        s.finish(run, Ok(String::new()));
        assert!(s.add_details(first.ticket, edit.ticket, "把边框换成虚线"));
        let next = s.poll().unwrap();
        assert!(!s.control(stop, "停一下", "stop"));
        assert!(s.dispatch_ready(&next.key).unwrap());
    }

    #[test]
    fn supplements_follow_the_target_id_without_creating_or_restarting_work() {
        let mut s = Session::new(1, "桌面".into());
        let (first, run) = start(&mut s);
        let photo = s.begin_duo();
        assert!(s.control(photo, "然后找张照片", "append"));
        let ticket = s.begin_duo();
        assert!(s.control(ticket, "最后查车票", "append"));
        let mut add = |id, text| {
            let turn = s.begin_duo();
            let (_, receipts) = chat_result(&mut s, turn, text, &json!([{"type":"function_call","name":"add_details",
                "arguments":json!({"task_id":id,"details":"模型的改写"}).to_string()}]));
            let receipt: Value = serde_json::from_str(receipts[0]["content"].as_str().unwrap()).unwrap();
            assert_eq!(receipt["对应任务"], id);
        };
        add(ticket.ticket, "周六的");
        add(photo.ticket, "要横版的");
        add(first.ticket, "画一棵树");
        assert_eq!(s.details(&run.key).unwrap(), ["画一棵树"]);
        assert!(s.review(&run.key, true));
        assert!(s.dispatch_ready(&run.key).unwrap());
        assert_eq!(s.chat_context()["queued"][1]["task_id"], ticket.ticket);
        s.finish(run, Ok(String::new()));
        let next = s.poll().unwrap();
        assert_eq!(next.goal, "然后找张照片\n用户补充　要横版的");
        s.finish(next, Ok(String::new()));
        let last = s.poll().unwrap();
        assert_eq!(last.goal, "最后查车票\n用户补充　周六的");
        s.finish(last, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    fn line(text: &str) -> Value {
        json!([{"type":"message","content":[{"text":text}]}])
    }

    #[test]
    fn operator_accepts_coordinate_variants_and_preserves_following_steps() {
        for text in [
            "click 568 423 finish", "click(568, 423)", "click x=568 y=423", "click 568 423 count=1",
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
        let calls = actions(&line("click 568 423 wait 1000\nright_click(140,350)"), "ignore").unwrap().unwrap();
        assert_eq!(calls.iter().map(|c| c.name).collect::<Vec<_>>(), ["click", "wait", "right_click"]);
        assert_eq!(calls[1].args["ms"], 1000);
        assert_eq!(calls[2].args, json!({"x":140,"y":350}));
        for text in ["click 568", "click -1 423", "click 1001 1", "click x=5 x=10 y=7",
                     "click 100 100 count=0", "click 7 foo 13", "click(22, 4"] {
            assert!(actions(&line(text), "ignore").is_err(), "{text}");
        }
    }

    #[test]
    fn text_flags_preserve_following_actions_and_task_reference() {
        let edit = line("type_text \"新名字\" replace\nclick 519 886\nadd_details 8");
        let mut prior = None;
        let calls = read_actions(&edit, "ignore", &mut VecDeque::new(), &mut prior).unwrap().unwrap();
        assert_eq!(prior, Some(8));
        assert_eq!(calls[0].args, json!({"text":"新名字","replace":true}));
        assert_eq!(calls[1].name, "click");
        let flags = actions(&line("type_text replace press_enter wait 3000"), "finish").unwrap().unwrap();
        assert_eq!(flags[0].args, json!({"text":"replace","press_enter":true}));
        assert_eq!(flags[1].name, "wait");
        let explicit = actions(&line("type_text example replace=false press_enter=true"), "finish").unwrap().unwrap();
        assert_eq!(explicit[0].args, json!({"text":"example","replace":false,"press_enter":true}));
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
        assert!(feed("55 wai").is_empty());
        let first = feed("t 1");
        let Command::Step(click) = &first[0] else { panic!() };
        assert_eq!(click.args, json!({"x":671,"y":355}));
        let second = feed("00\ntype_text '二行\n");
        let Command::Step(wait) = &second[0] else { panic!() };
        assert_eq!(wait.args, json!({"ms":100}));
        let third = feed("click 1 2'\n坏掉的第四条");
        let Command::Step(text) = &third[0] else { panic!() };
        assert_eq!(text.args["text"], "二行\nclick 1 2");
        assert!(lines.full());
        assert!(!lines.text().contains("第四条"));
    }

    #[test]
    fn only_busy_conversation_exposes_task_controls() {
        let names = |settings: Value| {
            settings["session"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let idle = names(chat_settings(&json!({}), false));
        let working = names(chat_settings(&json!({}), true));
        for name in ["stop", "update", "append"] {
            assert!(!idle.contains(&name.to_owned()));
            assert!(working.contains(&name.to_owned()));
        }
        assert_eq!(idle, ["observe"]);
        assert!(working.contains(&"observe".into()));
        assert!(!working.contains(&"ignore".into()));
        assert!(!working.contains(&"click".into()));
        assert!(!working.contains(&"retain".into()));
        assert!(!idle.contains(&"retain".into()));
        let settings = first_settings(&json!({}), &[]);
        assert!(!settings.to_string().contains("\"goal\""));
        assert!(settings["session"].get("tools").is_none());
        assert_eq!(settings["session"]["video"]["input"]["representation_compact"], "none");
        assert!(settings["session"]["instructions"].as_str().unwrap().contains("\nignore　"));
        for config in [settings, working_settings(&json!({}), "测试")] {
            assert!(config["session"]["instructions"].as_str().unwrap().contains("每轮最多 3 个动作"));
        }
        assert!(actions(&json!([{"type":"message","content":[{"text":"好的"}]}]), "ignore").is_err());
    }
}
