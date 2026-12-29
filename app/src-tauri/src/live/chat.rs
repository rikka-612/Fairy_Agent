//! Flash starts without images. Only its observe call reads the foreground.
//! Flash chooses whether to forward the original input. It has no desktop controls.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::OnceLock;
use tauri::Manager;
use tokio::sync::watch;

const MODEL: &str = "qwen3.8-omni-flash";
const ENDPOINT: &str =
    "https://cn-beijing.maas.qianwenaiapi.com/compatible-mode/v1/chat/completions";

pub(super) enum Input {
    Voice(Vec<u8>, oneshot::Receiver<String>),
    Keyboard(String),
}

// The microphone delivers mono, signed 16-bit, 16 kHz PCM.
fn wav(pcm: &[u8]) -> String {
    let size = pcm.len() as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(size + 36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(&32000u32.to_le_bytes());
    bytes.extend_from_slice(b"\x02\0\x10\0data");
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(pcm);
    format!("data:audio/wav;base64,{}", STANDARD.encode(bytes))
}

fn set_context(body: &mut Value, context: &Value) {
    let mut settings = chat_settings(context);
    body["messages"][0]["content"] = settings["session"]["instructions"].take();
    body["tools"] = settings["session"]["tools"].take();
}

fn request(context: &Value, input: &Input) -> Value {
    let part = match input {
        Input::Voice(pcm, _) => {
            json!({"type":"input_audio","input_audio":{"format":"wav","data":wav(pcm)}})
        }
        Input::Keyboard(text) => json!({"type":"text","text":text}),
    };
    let mut body = json!({"model":MODEL,"modalities":["text"],"reasoning_effort":"minimal",
        "messages":[{"role":"system"},{"role":"user","content":[part]}]});
    set_context(&mut body, context);
    body
}

async fn complete(key: &VideoKey, body: &Value) -> Result<Value, String> {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    let response = HTTP
        .get_or_init(reqwest::Client::new)
        .post(ENDPOINT)
        .bearer_auth(key.secret.trim())
        .json(body)
        .send()
        .await
        .map_err(|e| format!("千问聊天请求失败：{e}"))?;
    let status = response.status();
    let result: Value = response
        .json()
        .await
        .map_err(|e| format!("千问聊天响应 {status}：{e}"))?;
    if !status.is_success() || !result["choices"][0]["message"].is_object() {
        return Err(format!(
            "千问聊天响应 {status}，{}",
            result["error"]["code"]
        ));
    }
    Ok(result)
}

// A stop can arrive after a newer utterance has already started.
async fn while_active(mut cancelled: watch::Receiver<u64>, seq: u64, chat: impl Future<Output = ()>) {
    tokio::select! {
        biased;
        _ = cancelled.wait_for(|&through| seq <= through) => {}
        _ = chat => {}
    }
}

fn output(message: &Value) -> Vec<Value> {
    let mut items = Vec::new();
    if let Some(text) = message["content"].as_str() {
        items.push(json!({"type":"message","content":[{"text":text}]}));
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let f = &call["function"];
        items.push(json!({"type":"function_call","name":f["name"],"arguments":f["arguments"],"call_id":call["id"]}));
    }
    items
}

// Chat Completions takes the image in a user part after the tool receipts.
fn append_observation(
    body: &mut Value,
    message: &Value,
    image: Result<String, String>,
) {
    let messages = body["messages"].as_array_mut().unwrap();
    let calls = &message["tool_calls"];
    messages.push(json!({"role":"assistant","content":"","tool_calls":calls}));
    for call in calls.as_array().unwrap() {
        if call["function"]["name"] == "observe" {
            let content = match &image {
                Ok(_) => "截图见下方。",
                Err(error) => error.as_str(),
            };
            messages.push(json!({"role":"tool","tool_call_id":call["id"],"content":content}));
        }
    }
    if let Ok(jpeg) = image {
        messages.push(json!({"role":"user","content":[
            {"type":"text","text":"当前画面"},
            {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{jpeg}")}}
        ]}));
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChatReply {
    forward: bool,
    reply: String,
}

enum Response {
    Observe(Value),
    Open(String),
    Reply(Option<String>),
}

fn apply(s: &mut Session, turn: Turn, text: &str, message: &mut Value) -> Response {
    let items = output(message);
    if items.iter().any(|item| item["name"] == "observe") {
        return Response::Observe(message.take());
    }
    let text_out = realtime::message_text(&Value::Array(items));
    let Some(answer) = super::super::parse::<ChatReply>(&text_out) else { return Response::Reply(None) };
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
    mut context: Value,
    target: Option<crate::computer::WindowTarget>,
    input: Input,
) {
    let started = Instant::now();
    // Flash requests run concurrently. Publish their decisions in speech
    // order, releasing the next one before waiting for any desktop action.
    let (published, done) = oneshot::channel();
    let (cancelled, previous) = {
        let service = app.state::<live::Service>();
        let mut host = service.0.lock().unwrap();
        let Some(s) = host.session.as_mut().filter(|s| s.id == session) else { return };
        if !turn.first {
            s.refresh_chat(&mut context);
        }
        (s.duo.cancelled_through.subscribe(), s.duo.previous_chat.replace(done))
    };
    let app = app.clone();
    let key = key.clone();
    let chat = async move {
        let log = Trace::session(session).request(turn.seq);
        let mut body = request(&context, &input);
        let source = match input {
            Input::Voice(..) => "voice",
            Input::Keyboard(_) => "keyboard",
        };
        let original = async move {
            match input {
                Input::Keyboard(text) => Some(text),
                Input::Voice(_, text) => text.await.ok(),
            }
        };
        let (mut result, text) = tokio::join!(complete(&key, &body), original);
        if let Some(previous) = previous { let _ = previous.await; }
        let Some(text) = text else {
            failed(&app, session, turn, "没有收到语音转写".into());
            return;
        };
        let mut frames = 0;
        loop {
            let mut outcome = Response::Reply(None);
            let elapsed = started.elapsed().as_millis();
            let _ = live::transact(&app, session, |s| {
                if turn.seq <= *s.duo.cancelled_through.borrow() {
                    return Ok(());
                }
                outcome = match &mut result {
                    Ok(response) => {
                        log.record("omni_response", json!({"model":MODEL,"source":source,"after_speech_ms":elapsed,
                            "frames_sent":frames,"usage":response["usage"],"status":response["choices"][0]["finish_reason"]}),
                            || json!({"output":output(&response["choices"][0]["message"])}));
                        apply(s, turn, &text, &mut response["choices"][0]["message"])
                    }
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
            let message = match outcome {
                Response::Observe(message) => message,
                Response::Open(note) => {
                    let _ = published.send(());
                    if let Err(error) = open_operator(&app, session, &key, turn, &context, target, &note, text, started).await {
                        failed(&app, session, turn, error);
                    }
                    return;
                }
                Response::Reply(notice) => {
                    live::voice_reply(&app, session, notice);
                    return;
                }
            };
            #[cfg(any(windows, target_os = "macos"))]
            let image = match live::vision(&app) {
                Some(v) => v.foreground_image().await,
                None => Err("画面采集未启动".into()),
            };
            #[cfg(not(any(windows, target_os = "macos")))]
            let image: Result<String, String> = Err("当前平台不支持截图".into());
            log.record(
                "duo_observe",
                json!({"ok":image.is_ok()}),
                || json!({"error":image.as_ref().err()}),
            );
            // An observation starts a new model call. Read the latest receipts now.
            {
                let service = app.state::<live::Service>();
                let host = service.0.lock().unwrap();
                let Some(s) = host.session.as_ref().filter(|s| s.id == session) else { return };
                s.refresh_chat(&mut context);
            }
            frames += usize::from(image.is_ok());
            append_observation(&mut body, &message, image);
            set_context(&mut body, &context);
            result = complete(&key, &body).await;
        }
    };
    tauri::async_runtime::spawn(while_active(cancelled, turn.seq, chat));
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut msg = json!({"content":r#"{"forward":false,"reply":"11 分。"}"#});
        assert!(matches!(apply(&mut s, turn, "几分？", &mut msg), Response::Reply(Some(text)) if text == "11 分。"));
        let prior = s.duo.conversation.clone();
        for text in ["{}", "正在尝试", "已经关了。", r#"{"reply":""}"#] {
            assert!(matches!(apply(&mut s, turn, "几分？", &mut json!({"content":text})), Response::Reply(None)));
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
        let mut request = json!({"content":r#"{"forward":true}"#});
        assert!(matches!(apply(&mut s, first, text, &mut request), Response::Open(_)));
        let calls = actions(&json!([{"type":"message","content":[{"text":"switch_app \"画图\""}]}]), "ignore").unwrap().unwrap();
        s.first_action(first, text.into(), None, calls, None);
        let run = s.poll().unwrap();
        for asking in [false, true] {
            let mut rx = asking.then(|| s.ask_user(&run.key, "用蓝色吗？").unwrap().unwrap());
            let before = s.duo.memory();
            let turn = s.begin_duo();
            let chat = "小王，晚上吃什么？";
            transcript(&mut s, turn, chat);
            assert!(matches!(apply(&mut s, turn, chat, &mut json!({"content":"{}"})), Response::Reply(None)));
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
                let mut reply = json!({"content":r#"{"forward":true,"reply":"模型改写","text":"改写"}"#});
                apply(&mut s, next, original, &mut reply);
                assert_eq!(answer.try_recv().unwrap(), original);
            }
        }
        s.finish(run, Ok(String::new()));
        assert!(s.poll().is_none());
    }

    #[test]
    fn voice_starts_with_audio_only_and_can_observe() {
        let audio = Input::Voice(vec![1, 2, 3, 4], oneshot::channel().1);
        let body = request(&json!({}), &audio);
        assert_eq!(body["modalities"], json!(["text"]));
        assert_eq!(body["reasoning_effort"], "minimal");
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert!(body["tools"].as_array().unwrap().iter().any(|v| v["function"]["name"] == "observe"));
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        let wav = parts[0]["input_audio"]["data"]
            .as_str()
            .unwrap()
            .strip_prefix("data:audio/wav;base64,")
            .unwrap();
        let bytes = STANDARD.decode(wav).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[24..28], &16000u32.to_le_bytes());
        assert_eq!(&bytes[40..44], &4u32.to_le_bytes());
        assert_eq!(&bytes[44..], &[1, 2, 3, 4]);
    }

    #[test]
    fn observation_stays_in_this_turn_and_matches_the_call() {
        let input = Input::Keyboard("画的是什么？".into());
        let mut body = request(&json!({}), &input);
        let original = body["messages"].clone();
        assert_eq!(
            original[1]["content"],
            json!([{"type":"text","text":"画的是什么？"}])
        );
        let message = json!({"reasoning_content":"推理","tool_calls":[
            {"id":"read","type":"function","function":{"name":"observe","arguments":"{}"}}]});
        assert_eq!(output(&message)[0]["name"], "observe");
        append_observation(&mut body, &message, Ok("jpeg".into()));
        let messages = &body["messages"];
        assert_eq!(messages[2]["tool_calls"], message["tool_calls"]);
        assert!(messages[2].get("reasoning_content").is_none());
        assert_eq!(messages[3]["tool_call_id"], "read");
        assert_eq!(
            messages[4]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,jpeg"
        );
        let exchanges = messages.as_array().unwrap()[1..].to_vec();
        set_context(&mut body, &json!({"phase":"done","receipt":{"app":"编辑器","result":"文件已保存"}}));
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("文件已保存"));
        assert_eq!(body["messages"].as_array().unwrap()[1..], exchanges);
        let mut fresh = request(&json!({}), &input);
        assert_eq!(fresh["messages"], original);
        append_observation(
            &mut fresh,
            &message,
            Err("没有可读取的前台窗口".into()),
        );
        assert_eq!(fresh["messages"].as_array().unwrap().len(), 4);
        assert_eq!(fresh["messages"][3]["content"], "没有可读取的前台窗口");
    }

    #[test]
    fn reasoning_and_tool_arguments_stay_out_of_the_chat_bubble() {
        let items = output(&json!({"content":"收到。","reasoning_content":"推理",
            "tool_calls":[{"id":"1","function":{"name":"observe","arguments":"{}"}}]}));
        assert_eq!(items[1]["name"], "observe");
        assert_eq!(realtime::message_text(&Value::Array(items)), "收到。");
    }
}
