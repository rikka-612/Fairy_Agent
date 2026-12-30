//! Chat receives live pixels and speech. Only the original transcript or typed
//! text can reach the desktop, after the model has chosen to forward it.
use super::*;
use tauri::Manager;
use tokio::sync::watch;

pub(super) type VoiceAnswer = Result<(String, Value, Option<ChatReply>), String>;

pub(super) enum Input {
    Voice(oneshot::Receiver<VoiceAnswer>, usize),
    Keyboard(String),
}

// A keyboard turn can arrive with the microphone closed or mid-utterance.
async fn keyboard(
    app: &AppHandle,
    key: &VideoKey,
    context: &Value,
    target: Option<crate::computer::WindowTarget>,
    text: &str,
    log: Trace<'_>,
) -> Result<(Value, usize), String> {
    let prepare = async {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(window) = target && let Some(vision) = live::vision(app) {
            match vision.chat_image(window).await {
                Ok(jpeg) => return Some(jpeg),
                Err(reason) => log.event("omni_frame_skipped", json!({"target":trace::window(target),"reason":reason})),
            }
        }
        None::<String>
    };
    let (socket, image) = tokio::join!(realtime::connect(key), prepare);
    let mut socket = socket?;
    let settings = realtime::visual_settings(chat_instructions(context), json!([]));
    socket.manual_turn(&settings, image.as_deref(), Some(text)).await?;
    Ok((socket.visual_response().await?, usize::from(image.is_some())))
}

// A stop can arrive after a newer utterance has already started.
async fn while_active(mut cancelled: watch::Receiver<u64>, seq: u64, chat: impl Future<Output = ()>) {
    tokio::select! {
        biased;
        _ = cancelled.wait_for(|&through| seq <= through) => {}
        _ = chat => {}
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub(super) struct ChatReply {
    pub(super) forward: bool,
    reply: String,
}

pub(super) fn decision(response: &Value) -> Option<ChatReply> {
    super::super::parse(&realtime::message_text(&response["output"]))
}

enum Response {
    Open(String),
    Reply(Option<String>),
}

fn apply(s: &mut Session, turn: Turn, text: &str, answer: Option<&ChatReply>) -> Response {
    let Some(answer) = answer else { return Response::Reply(None) };
    if answer.forward {
        return match forward(s, turn, text) {
            Some(note) => Response::Open(note),
            None => Response::Reply(None),
        };
    }
    Response::Reply(chat_result(s, &answer.reply))
}

pub(super) fn start(
    app: &AppHandle,
    session: u64,
    key: &VideoKey,
    turn: Turn,
    context: Value,
    target: Option<crate::computer::WindowTarget>,
    input: Input,
) {
    let started = Instant::now();
    // Publish in input order. Desktop actions never hold the next decision.
    let (published, done) = oneshot::channel();
    let (cancelled, previous) = {
        let service = app.state::<live::Service>();
        let mut host = service.0.lock().unwrap();
        let Some(s) = host.session.as_mut().filter(|s| s.id == session) else { return };
        (s.duo.cancelled_through.subscribe(), s.duo.previous_chat.replace(done))
    };
    let app = app.clone();
    let key = key.clone();
    let chat = async move {
        let log = Trace::session(session).request(turn.seq);
        let (source, result) = match input {
            Input::Voice(answer, frames) => ("voice", answer.await
                .unwrap_or_else(|_| Err("实时聊天连接已结束".into()))
                .map(|(text, response, reply)| (text, response, reply, frames))),
            Input::Keyboard(text) => ("keyboard", keyboard(&app, &key, &context, target, &text, log)
                .await.map(|(response, frames)| {
                    let reply = decision(&response);
                    (text, response, reply, frames)
                })),
        };
        let elapsed = started.elapsed().as_millis();
        let result = result.and_then(|(text, response, reply, frames)| {
            log.record("omni_response", json!({"model":key.model.id(),"source":source,"after_speech_ms":elapsed,
                "response":response["id"],"frames_sent":frames,"usage":response["usage"],
                "video_tokens":response["usage"]["input_tokens_details"]["video_tokens"],"status":response["status"]}),
                || json!({"output":response["output"]}));
            if response["status"] != "completed" {
                return Err(format!("实时聊天响应失败：{} {}", response["status"], response["status_details"]));
            }
            Ok((text, reply))
        });
        if let Some(previous) = previous { let _ = previous.await; }
        let mut outcome = Response::Reply(None);
        let _ = live::transact(&app, session, |s| {
            if turn.seq <= *s.duo.cancelled_through.borrow() { return Ok(()); }
            outcome = match &result {
                Ok((text, reply)) => apply(s, turn, text, reply.as_ref()),
                Err(e) => {
                    log.record("duo_chat_failed", json!({"duration_ms":elapsed}), || json!({"error":e}));
                    Response::Reply(Some(e.clone()))
                }
            };
            if matches!(outcome, Response::Reply(_)) && s.duo.opening == Some(turn.seq) {
                s.duo.opening = None;
            }
            Ok(())
        });
        let _ = published.send(());
        match outcome {
            Response::Open(note) => {
                let (text, _) = result.unwrap();
                if let Err(error) = open_operator(&app, session, &key, turn, &context, target, &note, text, started).await {
                    failed(&app, session, turn, error);
                }
            }
            Response::Reply(notice) => live::voice_reply(&app, session, notice),
        }
    };
    tauri::async_runtime::spawn(while_active(cancelled, turn.seq, chat));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(s: &mut Session, turn: Turn, text: &str, raw: &str) -> Response {
        let reply = decision(&json!({"output":[{"type":"message","content":[{"text":raw}]}]}));
        super::apply(s, turn, text, reply.as_ref())
    }

    #[tokio::test]
    async fn user_stop_interrupts_only_the_covered_requests() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        let cancelled = s.duo.cancelled_through.subscribe();
        s.stop();
        let later = s.begin_duo();
        let mut answered = false;
        while_active(cancelled.clone(), first.seq, async {
            panic!("cancelled reply reached the user");
        }).await;
        while_active(cancelled, later.seq, async { answered = true; }).await;
        assert!(answered);
    }

    #[test]
    fn chat_only_displays_explicit_replies_and_cannot_dispatch() {
        let mut s = Session::new(1, "桌面".into());
        let turn = s.begin_duo();
        let msg = r#"{"forward":false,"reply":"11 分。"}"#;
        assert!(matches!(apply(&mut s, turn, "几分？", msg), Response::Reply(Some(text)) if text == "11 分。"));
        let prior = s.duo.conversation.clone();
        for text in ["{}", "正在尝试", "已经关了。", r#"{"reply":""}"#] {
            assert!(matches!(apply(&mut s, turn, "几分？", text), Response::Reply(None)));
            assert_eq!(s.dialogue.last_reply.as_deref(), Some("11 分。"));
            assert_eq!(s.feedback, "11 分。");
            assert_eq!(s.duo.conversation, prior);
            assert!(s.poll().is_none());
        }
    }

    #[test]
    fn conversation_never_enters_the_notebook_or_answers_an_operator_question() {
        let mut s = Session::new(1, "桌面".into());
        let first = s.begin_duo();
        let text = "打开画图";
        transcript(&mut s, first, text);
        let request = r#"{"forward":true}"#;
        assert!(matches!(apply(&mut s, first, text, request), Response::Open(_)));
        let calls = actions(&json!([{"type":"message","content":[{"text":"switch_app \"画图\""}]}]), "ignore").unwrap().unwrap();
        s.first_action(first, text.into(), None, calls, None);
        let run = s.poll().unwrap();
        for asking in [false, true] {
            let mut rx = asking.then(|| s.ask_user(&run.key, "用蓝色吗？").unwrap().unwrap());
            let before = s.duo.memory();
            let turn = s.begin_duo();
            let chat = "小王，晚上吃什么？";
            transcript(&mut s, turn, chat);
            assert!(matches!(apply(&mut s, turn, chat, "{}"), Response::Reply(None)));
            assert_eq!(s.duo.memory(), before);
            assert!(s.duo.conversation.contains(chat));
            assert!(!s.duo.realtime_note().contains(chat));
            assert!(!s.executor_context(&run.key).unwrap().contains(chat));
            assert!(!s.review(&run.key, false));
            if let Some(answer) = &mut rx {
                assert!(matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
                let next = s.begin_duo();
                let original = " 对。 ";
                transcript(&mut s, next, original);
                // Assistant text cannot replace the user's words.
                let reply = r#"{"forward":true,"reply":"模型改写","text":"改写"}"#;
                apply(&mut s, next, original, reply);
                assert_eq!(answer.try_recv().unwrap(), original);
            }
        }
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
    }
}
