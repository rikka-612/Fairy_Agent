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

    fn apply_ready(&mut self) -> Option<String> {
        let mut notice = None;
        let log = Trace::session(self.id);
        while self.dialogue.queue.front().is_some_and(|t| !t.ready.is_empty()) {
            let mut turn = self.dialogue.queue.pop_front().unwrap();
            let id = turn.id;
            turn.ready.retain(|d| d.action.is_some() || !d.goal.trim().is_empty() || !d.reply.trim().is_empty());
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
                    && d.goal.is_empty() => return None,
                Action::Resume => {}
            }
        }
        if resume || !d.goal.trim().is_empty() {
            let goal = if !d.goal.trim().is_empty() { d.goal }
                else if resume { self.goal.clone() } else { turn.text.clone() };
            if goal.is_empty() { return Some("当前没有可继续的操作。".into()); }
            self.submit(Utterance {
                goal, resume, operator: None, direct: Vec::new(), window: turn.target, user_turns: self.dialogue.user_history.len(),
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

#[derive(Default)]
struct OmniTurn {
    item: String,
    speaking: bool,
    frames_sent: usize,
    frame_skips: std::collections::BTreeMap<String, usize>,
    stopped: Option<Instant>,
    target: Option<crate::computer::WindowTarget>,
    #[cfg(any(windows, target_os = "macos"))]
    frame: Option<crate::computer::live_vision::ClickFrame>,
}

impl OmniTurn {
    fn receive(&mut self, event: &Value) -> Result<(), String> {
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
            "error" => return Err(format!("实时接口：{}", event["error"]["message"])),
            _ => {}
        }
        Ok(())
    }
}

pub(crate) async fn omni(
    app: &tauri::AppHandle, session: u64, id: &str, key: crate::live::settings::VideoKey,
    mut audio: tokio::sync::mpsc::Receiver<Vec<u8>>, events: tauri::ipc::Channel<crate::voice::Event>,
) -> Result<(), String> {
    use crate::voice::Event;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use tauri::Manager;

    let mut socket = realtime::connect(&key).await?;
    let mut voice = duo::Voice::default();
    let mut scene = Value::Null;
    let send = |e| events.send(e).map_err(|_| "语音输入窗口已关闭");
    let log = Trace::session(session);
    let mut ready = false;
    let mut closing = false;
    let mut turn = OmniTurn::default();
    let mut next_frame = Instant::now();
    let service = app.state::<live::Service>();
    let mut instructions = String::new();
    let mut revision = 0;
    let mut names = Value::Null;
    let mut refresh = true;

    loop {
        let changed = service.1.notified();
        let can_update = turn.speaking || !voice.is_pending();
        if refresh && can_update && !closing {
            refresh = false;
            let (mut context, busy) = {
                let host = service.0.lock().unwrap();
                let s = host.session.as_ref().filter(|s| s.id == session).ok_or("协作会话已结束")?;
                (voice.context(s), s.running.is_some())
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
            let next = duo::chat_instructions(&context);
            if instructions != next {
                let mut update = if revision != 0 { json!({"type":"session.update"}) }
                    else { duo::chat_settings() };
                instructions = next;
                update["session"]["instructions"] = json!(instructions);
                socket.send_event(&update).await?;
                revision += 1;
                names = realtime::name_counts(&context);
                log.event("omni_context", json!({"model":key.model.id(),"recording":id,"revision":revision,
                    "names":names,"busy":busy,"tools":update["session"]["tools"].as_array().map(Vec::len)}));
            }
            scene = context;
        }
        let event = tokio::select! {
            _ = changed => { refresh = true; continue; }
            msg = socket.microphone_event(log, id) => msg?,
            packet = audio.recv(), if ready && !closing => {
                let pcm = match packet {
                    Some(pcm) => pcm,
                    None => {
                        closing = true;
                        if turn.item.is_empty() && !voice.is_pending() { break; }
                        if !turn.speaking { continue; }
                        // Let server VAD finalize the last utterance when the microphone stops.
                        vec![0; 32000]
                    }
                };
                let audio_event = json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(&pcm)});
                #[cfg(any(windows, target_os = "macos"))]
                // Server VAD commits audio and images together. Keep the mic running
                // between turns, but defer the next idle frame until the reply ends.
                let stream_frames = !closing && can_update;
                #[cfg(any(windows, target_os = "macos"))]
                if stream_frames && Instant::now() >= next_frame {
                    let started = Instant::now();
                    let front = crate::computer::live_front();
                    let vision = live::vision(app);
                    if turn.speaking && let Some(v) = &vision { v.pulse(false); }
                    next_frame = started + std::time::Duration::from_secs(1);
                    let attempt = (|| {
                        let w = front.ok_or("没有前台窗口")?;
                        let (image, original) = vision.as_ref().ok_or("画面采集未启动")?.speech_frame(w, true)?;
                        Ok::<_, String>((w, image, original))
                    })();
                    match attempt {
                        Ok((w, frame, original)) => {
                            let capture_ms = started.elapsed().as_millis();
                            socket.send_audio_frame(&audio_event, &frame).await?;
                            turn.frames_sent += 1;
                            log.event("omni_frame",json!({"item":turn.item,"index":turn.frames_sent,"bytes":frame.len(),"speaking":turn.speaking,
                                "target":trace::window(Some(w)),"dimensions":original.dimensions(),
                                "capture_ms":capture_ms,"send_ms":started.elapsed().as_millis()-capture_ms}));
                            continue;
                        }
                        Err(reason) => {
                            let count = turn.frame_skips.entry(reason.clone()).or_default();
                            *count += 1;
                            if *count == 1 {
                                log.event("omni_frame_skipped", json!({"item":turn.item,"target":trace::window(front),
                                    "reason":reason,"capture_ms":started.elapsed().as_millis(),
                                    "vision":vision.as_ref().map(|v|v.status(front))}));
                            }
                        }
                    }
                }
                socket.send_event(&audio_event).await?;
                continue;
            }
        };
        if matches!(event["type"].as_str(),
            Some("response.created" | "response.done" | "conversation.item.input_audio_transcription.completed"
                | "conversation.item.input_audio_transcription.failed"))
        {
            let expired = voice.receive(&event, |input, text| {
                live::transact(app, session, |s| {
                    s.speaking = turn.speaking;
                    if let Some(text) = text { duo::transcript(s, input, text); }
                    Ok(())
                })?;
                if let Some(text) = text { send(Event::Final(text.to_owned()))?; }
                Ok(())
            })?;
            if closing && !turn.speaking && !voice.is_pending() { break; }
            for item in expired {
                socket.send_event(&json!({"type":"conversation.item.delete","item_id":item})).await?;
            }
            refresh = true;
            continue;
        }
        turn.receive(&event)?;
        match event["type"].as_str().unwrap_or_default() {
            "session.updated" => ready = true,
            "input_audio_buffer.speech_started" => {
                live::speech_started(app, session, id)?;
                voice.start(app, session)?;
                refresh = true;
                #[cfg(any(windows, target_os = "macos"))]
                { turn.target = crate::computer::live_front().filter(|w| w.pid != std::process::id() as i64); }
                log.event("omni_speech_started", json!({"item":turn.item,"recording":id,"revision":revision,
                    "names":names,"target":trace::window(turn.target)}));
            }
            "input_audio_buffer.speech_stopped" => {
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(v) = live::vision(app) {
                    v.pulse(true);
                }
                log.event("omni_speech_stopped", json!({"item":turn.item,"frames_sent":turn.frames_sent,
                    "frame_skips":turn.frame_skips,"target":trace::window(turn.target)}));
                voice.commit(app, session, &key, &turn, scene.take());
                turn = OmniTurn::default();
            }
            "conversation.item.input_audio_transcription.delta" | "conversation.item.input_audio_transcription.text"
                if event["item_id"] == turn.item => {
                let text = format!("{}{}",event["text"].as_str().unwrap_or_default(),event["stash"].as_str().unwrap_or_default());
                send(Event::Partial(text))?;
            }
            _ => {}
        }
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
    fn realtime_errors_surface() {
        for (param, message) in [("call_id","Missing call id"),("session","Invalid session")] {
            let event = json!({"type":"error","error":{"param":param,"message":message}});
            assert!(OmniTurn::default().receive(&event).unwrap_err().contains(message));
        }
    }

    #[test]
    fn speech_starts_with_the_new_utterance_only() {
        let mut turn = OmniTurn { item: "old".into(), frames_sent: 3, ..Default::default() };
        turn.receive(&json!({"type":"input_audio_buffer.speech_started","item_id":"new"})).unwrap();
        turn.receive(&json!({"type":"input_audio_buffer.speech_stopped","item_id":"old"})).unwrap();
        assert!(turn.speaking);
        assert_eq!(turn.frames_sent, 0);
        turn.receive(&json!({"type":"input_audio_buffer.speech_stopped","item_id":"new"})).unwrap();
        assert!(!turn.speaking);
    }

    #[test]
    fn input_order_is_preserved_across_keyboard_and_microphone() {
        let mut s = Session::new(1,"桌面".into());
        let a = s.hear("keyboard", "找一张图".into(), None).unwrap();
        let decision = parse::<Decision>(r#"{"goal":"查找一张夜景图"}"#).unwrap();
        s.queue_turn("mic","要夜景".into(),None,vec![decision]);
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
