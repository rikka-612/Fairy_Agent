//! Resolve complete user turns before handing work to the executor. Keep ignored turns
//! out of executor prompts and dialogue history. Detailed local traces include ASR finals.
use super::*;
use crate::live::{Trace, trace};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action { Pause, Resume, Cancel }

#[derive(Deserialize)]
struct Decision {
    responsive: Option<bool>,
    action: Option<Action>,
    #[serde(default)]
    reply: String,
    #[serde(flatten)]
    changes: Changes,
}

pub(in crate::live) const PROMPT: &str = r#"你是 Fairy，和用户对话。结合上下文纠正语音误识别，保留数字、标识和指定原文。简短指令本身也可以是完整要求。
只输出 JSON，只写本次变化。旁聊和噪声返回 {}。用户要求你动手时，创建或更新任务，不要只用 reply 承诺执行。{"reply":"简短回答"} 用于聊天、回答问题或必要的澄清，不追问可选偏好。
用户原话按时间正序排列。语音转写可能识别不准确。原话用于理解意图变化，当前要求以清单为准。对话回复不代表已经执行，执行结果只对应当时的任务。
暂停全部工作、继续、取消全部分别用 {"action":"pause"}、{"action":"resume"}、{"action":"cancel"}。pause 会停止所有工作，本次新增也不会执行。调快用 {"responsive":true}，放慢用 {"responsive":false}。
新任务用 {"create":{"goal":"任务目标","items":["一项要求"]}}。每个能单独完成的对象各写一项，用各自的名称和交付要求区分。只列用户要求的结果，不添加步骤或条件，保留用户指定的先后顺序。
新任务排在前面，完成后自动接回之前的任务。调整任务顺序用 {"order":[任务编号,...]}。需要其他任务的素材时附 "references":[来源任务编号]。
修改已有任务用 {"task":任务编号,"add":["新增要求"]}，目标改变时附 "goal":"更新后的目标"。旧项自动保留，不重复列出。仅用户明确撤销或替换才附 "withdraw":[该任务内的要求id]，替换同时新增。仅用户明确同意某项做不了或不该做才附 "unmet":[{"id":要求id,"reason":"原因"}]。"#;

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
        let q = &mut self.dialogue;
        q.next += 1;
        Trace::session(self.id).record(
            "voice_final",
            json!({
                "ticket":q.next, "recording":recording, "bytes":text.len(), "queued":q.queue.len(),
                "target":trace::window(target)
            }),
            || json!({"speech":text}),
        );
        q.queue.push_back(Final {
            #[cfg(any(windows, target_os = "macos"))]
            warmup: q.warmup.take(),
            id: q.next,
            recording: recording.to_string(),
            text,
            target,
            at: Instant::now(),
        });
        (q.queue.len() == 1).then(|| self.voice_input()).flatten()
    }
    fn voice_input(&self) -> Option<Input> {
        let q = &self.dialogue;
        let turn = q.queue.front()?;
        let current = self.current();
        let task = current.map(|j| {
            json!({"task":j.id,"goal":j.card.task.objective,"plan":j.history.todo.items,"phase":j.card.phase,
                "progress":j.history.progress(),"last_step":j.card.steps.back()})
        });
        let others = self.jobs.iter().filter(|j| Some(j.id) != current.map(|c| c.id))
            .map(|j| {
                let mut info = json!({"task":j.id,"goal":j.card.task.objective,"phase":j.card.phase});
                if !j.terminal() { info["plan"] = json!(j.history.todo.items); }
                info
            }).collect::<Vec<_>>();
        let front = crate::context::probe_ambient();
        let foreground = if front.is_self || front.app.is_empty() { &self.foreground } else { &front.app };
        let context = json!({"current":task,"other_tasks":others,"foreground":foreground,"waiting_for":self.question(),
            "user_history":q.user_history,"last_reply":q.last_reply,"last_result":self.last_result(),
            "turn":turn.id,"source":if turn.recording=="keyboard" {"keyboard"} else {"voice"},"speech":turn.text});
        Trace::session(self.id).record(
            "voice_decision_started",
            json!({
                "ticket":turn.id,"bytes":turn.text.len(),"waiting":!self.question().is_empty(),
                "queue_ms":turn.at.elapsed().as_millis(),
                "slot":"agent","requested_effort":"low"
            }),
            || json!({"context":context,"system":PROMPT}),
        );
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
        let turn = self.dialogue.queue.pop_front().unwrap();
        let log = Trace::session(self.id);
        let mut notice = None;
        if let Some(d) = raw.ok().and_then(parse) {
            log.record("voice_decision", json!({"ticket":id,"action":d.action,
                "elapsed_ms":turn.at.elapsed().as_millis()}), || json!({
                "speech":turn.text,"raw":trace::raw_decision(raw.ok()),"changes":d.changes,
                "reply":d.reply,"responsive":d.responsive
            }));
            if d.action.is_some() || !d.changes.is_empty() || !d.reply.trim().is_empty() {
                log.record("input_received", json!({"source":if turn.recording=="keyboard" {"keyboard"} else {"voice"},
                    "bytes":turn.text.len(),"target":trace::window(turn.target),"recording":turn.recording,
                    "ticket":id,"action":d.action}), ||json!({"text":turn.text,"changes":d.changes}));
                notice = self.apply_voice(d, turn);
            }
        } else {
            log.record(
                "voice_decision_failed",
                json!({"ticket":id,"error":raw.err().unwrap_or("invalid_decision"),
                "elapsed_ms":turn.at.elapsed().as_millis()}),
                || json!({"speech":turn.text,"raw":trace::raw_decision(raw.ok())}),
            );
            notice = Some("刚才那句没听明白，没有执行新指令，请再说一次。".into());
        }
        log.record(
            "voice_decision_applied",
            json!({"ticket":id,"pending":usize::from(self.inbox.is_some()),
            "notice":notice.is_some()}),
            || json!({"notice":notice}),
        );
        (self.voice_input(), notice)
    }
    fn apply_voice(&mut self, d: Decision, turn: Final) -> Option<String> {
        let reply = d.reply.trim();
        let source = if turn.recording == "keyboard" { "键盘输入" } else { "语音转写，可能存在识别错误" };
        self.dialogue.user_history.push(json!({"turn":turn.id,"source":source,"text":turn.text}));
        remember(&mut self.recent, format!("你 · {}", turn.text));
        if !reply.is_empty() {
            self.dialogue.last_reply = Some(json!({"turn":turn.id,"reply":reply}));
            self.note(reply);
        }
        match d.action {
            Some(Action::Cancel | Action::Pause) => {
                self.inbox = None;
                if d.action == Some(Action::Pause) {
                    self.park(Phase::Paused);
                    return Some("已暂停，进度已保留。".into());
                }
                self.retire();
                return Some("已取消当前任务。".into());
            }
            _ => {
                if !d.changes.is_empty() || d.action == Some(Action::Resume) {
                    self.queue_goal(d.changes, turn.target, d.responsive);
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Some(line) = self.inbox.as_mut() { line.warmup = turn.warmup; }
                }
            }
        }
        (!reply.is_empty()).then(|| reply.to_owned())
    }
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
        s.resolve_voice(
            input.id,
            Ok(&json!({"action":action}).to_string()),
        )
        .1
    }
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn warmup_only_follows_its_own_authorized_utterance() {
        let mut s = Session::new(17, "Chrome".into());
        s.dialogue.warmup = Some(Default::default());
        assert!(s.poll().is_none());
        let first = s.hear("mic", "请帮我取图".into(), None).unwrap();
        s.dialogue.warmup = Some(Default::default());
        assert!(s.hear("mic", "小陈你等下".into(), None).is_none());
        s.resolve_voice(first.id, Ok(r#"{"create":{"goal":"请帮我取图","items":["请帮我取图"]}}"#));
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
        s.dialogue.warmup = Some(Default::default());
        s.stop();
        assert!(s.dialogue.warmup.is_none());
        s.resolve_voice(first.id, Ok(r#"{"create":{"goal":"请帮我取图","items":["请帮我取图"]}}"#));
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
        let next = s.resolve_voice(a.id, Ok(r#"{"create":{"goal":"查光刻胶的折射率","items":["查光刻胶的折射率"]}}"#)).0.unwrap();
        assert_eq!(next.context["current"]["plan"][0]["task"], "查光刻胶的折射率");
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
        s.resolve_voice(first.id, Ok(r#"{"create":{"goal":"打开清华邮箱","items":["打开清华邮箱"]}}"#));
        let r = s.poll().unwrap();
        assert_eq!(r.goal, "打开清华邮箱");
        r.checkpoint.todo.update(&json!({"done":[1]})).unwrap();
        s.finish(r, Ok("已打开邮箱页面".into()));
        let ask = s.hear("mic", "登录吧".into(), None).unwrap();
        s.resolve_voice(ask.id, Ok(r#"{"reply":"我这就点登录"}"#));
        let next = s.hear("keyboard", "直接点登录".into(), None).unwrap();
        let history = &next.context["user_history"];
        assert_eq!(history[0]["text"], "打开清华油箱");
        assert!(history[0]["source"].as_str().unwrap().contains("识别错误"));
        assert_eq!(history[1]["text"], "登录吧");
        assert_eq!(next.context["last_reply"]["reply"], "我这就点登录");
        assert_eq!(next.context["last_result"]["result"], "已打开邮箱页面");
        s.resolve_voice(next.id, Ok(r#"{"create":{"goal":"登录","items":["点击登录按钮"]}}"#));
        let task = s.poll().unwrap();
        let mut input = vec![];
        task.checkpoint.todo.remind(&mut input, "Edge", "");
        let text = input[0]["content"].as_str().unwrap();
        assert!(text.find("打开清华油箱").unwrap() < text.find("登录吧").unwrap());
        assert!(text.find("登录吧").unwrap() < text.find("直接点登录").unwrap());
        assert!(text.contains("语音转写，可能存在识别错误") && text.contains("键盘输入"));
        assert!(text.contains("已打开邮箱页面") && !text.contains("我这就点登录"));
        assert_eq!(task.checkpoint.todo.items.pending(), "点击登录按钮");
    }

    #[test]
    fn confirmation_dispatches_a_full_goal_after_either_question_path() {
        for explicit in [true,false] {
            let (mut s, mut run) = start();
            let q = "要保存为 PDF 吗？";
            if explicit { run.checkpoint.question = Some(q.into()); }
            s.finish(run, Ok(q.into()));
            let a = s.hear("mic", "对".into(), None).unwrap();
            if explicit { assert_eq!(a.context["current"]["plan"][0]["task"], "保存这份文稿"); }
            assert_eq!(a.context["waiting_for"], if explicit {q} else {""});
            if !explicit { assert_eq!(a.context["last_result"]["result"], q); }
            s.resolve_voice(a.id, Ok(r#"{"withdraw":[1],"add":["将当前文稿保存为 PDF"]}"#));
            let next = s.poll().unwrap();
            assert_eq!(next.goal, "将当前文稿保存为 PDF");
            assert!(s.question().is_empty());
        }
    }

    #[test]
    fn plan_is_shared_and_new_goal_invalidates_unsent_work() {
        let (mut s, r) = start();
        let a = s.hear("mic", "在干嘛".into(), None).unwrap();
        assert_eq!(a.context["current"]["plan"][0]["task"], "保存这份文稿");
        s.resolve_voice(a.id, Ok(r#"{"reply":"正在保存"}"#));
        assert!(s.dispatch_ready(&r.key).unwrap());
        let b = s.hear("mic", "先写一封信".into(), None).unwrap();
        s.resolve_voice(b.id, Ok(r#"{"create":{"goal":"写信","items":["写信"]}}"#));
        assert!(s.dispatch_ready(&r.key).is_err());
        s.finish(r, Ok("过期的答复".into()));
        let next = s.poll().unwrap();
        assert_eq!(next.goal, "写信");
        assert_eq!(next.checkpoint.todo.other_tasks, ["保存这份文稿"]);
        let q = s.hear("mic", "进度".into(), None).unwrap();
        assert_eq!(q.context["current"]["plan"], json!(next.checkpoint.todo.items));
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
        send(&mut s, "先暂停一下", "pause");
        s.finish(r, Ok("过期".into()));
        assert_eq!(s.view().tasks[0].phase, Phase::Paused);
        assert!(s.poll().is_none());
        send(&mut s, "继续吧", "resume");
        let r = s.poll().unwrap();
        assert!(s.view().tasks[0].task.objective.contains("保存这份文稿"));
        send(&mut s, "这份文稿不用处理了", "cancel");
        s.finish(r, Ok("过期".into()));
        assert!(s.view().current.is_none());
        let a = s.hear("mic", "把它删掉".into(), None).unwrap();
        s.stop();
        s.resolve_voice(a.id, Ok(r#"{"create":{"goal":"请帮我取图","items":["请帮我取图"]}}"#));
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
