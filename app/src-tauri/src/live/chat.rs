//! Flash starts without images. Only its observe call reads the foreground.
//! Concurrent transcription supplies the user's own words for task controls.
use super::*;
use std::sync::OnceLock;
use tauri::Manager;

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

fn request(context: &Value, busy: bool, input: &Input) -> Value {
    let settings = chat_settings(context, busy);
    let part = match input {
        Input::Voice(pcm, _) => {
            json!({"type":"input_audio","input_audio":{"format":"wav","data":wav(pcm)}})
        }
        Input::Keyboard(text) => json!({"type":"text","text":text}),
    };
    json!({"model":MODEL,"modalities":["text"],"reasoning_effort":"low",
        "messages":[{"role":"system","content":settings["session"]["instructions"]},
                    {"role":"user","content":[part]}],
        "tools":settings["session"]["tools"]})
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

// While waiting for the image, apply task controls but defer the chat bubble.
fn split_observation(mut items: Vec<Value>) -> (bool, Value) {
    let observe = items.iter().any(|item| item["name"] == "observe");
    if observe {
        items.retain(|item| item["type"] == "function_call" && item["name"] != "observe");
    }
    (observe, Value::Array(items))
}

// Chat Completions takes the image in a user part after the tool receipts.
fn append_observation(
    body: &mut Value,
    message: &Value,
    controls: Vec<Value>,
    image: Result<String, String>,
) {
    let messages = body["messages"].as_array_mut().unwrap();
    let calls = &message["tool_calls"];
    messages.push(json!({"role":"assistant","content":message["content"].as_str().unwrap_or(""),"tool_calls":calls}));
    messages.extend(controls);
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

pub(super) fn start(
    app: &AppHandle,
    session: u64,
    key: &VideoKey,
    turn: Turn,
    context: Value,
    input: Input,
) {
    let started = Instant::now();
    let app = app.clone();
    let key = key.clone();
    tauri::async_runtime::spawn(async move {
        let log = Trace::session(session).request(turn.ticket);
        let mut body = request(&context, turn.working.is_some(), &input);
        let source = match input {
            Input::Voice(..) => "voice",
            Input::Keyboard(_) => "keyboard",
        };
        let original = async move {
            match input {
                Input::Voice(_, text) => text.await.ok(),
                Input::Keyboard(text) => Some(text),
            }
        };
        let (mut result, Some(text)) = tokio::join!(complete(&key, &body), original) else {
            return;
        };
        let mut frames = 0;
        loop {
            let mut notice = None;
            let mut follow_up = None;
            let elapsed = started.elapsed().as_millis();
            let _ = live::transact(&app, session, |s| {
                if turn.ticket <= s.duo.cancelled_through {
                    return Ok(());
                }
                match result {
                    Ok(mut response) => {
                        let items = output(&response["choices"][0]["message"]);
                        log.record("omni_response", json!({"model":MODEL,"source":source,"after_speech_ms":elapsed,
                            "frames_sent":frames,"usage":response["usage"],"status":response["choices"][0]["finish_reason"]}),
                            || json!({"output":items}));
                        let (observe, items) = split_observation(items);
                        let (reply, controls) = chat_result(s, turn, &text, &items);
                        notice = reply;
                        if observe && turn.ticket > s.duo.cancelled_through {
                            follow_up = Some((response["choices"][0]["message"].take(), controls));
                        }
                    }
                    Err(e) => {
                        log.record(
                            "duo_chat_failed",
                            json!({"duration_ms":elapsed}),
                            || json!({"error":e}),
                        );
                        notice = Some(e);
                    }
                }
                Ok(())
            });
            let Some((message, controls)) = follow_up else {
                live::voice_reply(&app, session, notice);
                return;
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
            // Capture can outlive the turn. Discard its result if the user stopped.
            let service = app.state::<live::Service>();
            if !service
                .0
                .lock()
                .unwrap()
                .session
                .as_ref()
                .is_some_and(|s| s.id == session && turn.ticket > s.duo.cancelled_through)
            {
                return;
            }
            frames += usize::from(image.is_ok());
            append_observation(&mut body, &message, controls, image);
            result = complete(&key, &body).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_starts_with_audio_only_and_can_observe() {
        let audio = Input::Voice(vec![1, 2, 3, 4], oneshot::channel().1);
        let body = request(&json!({}), false, &audio);
        assert_eq!(body["modalities"], json!(["text"]));
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["tools"][0]["function"]["name"], "observe");
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        let busy = request(&json!({"task_id":1}), true, &audio);
        assert_eq!(busy["messages"][1], body["messages"][1]);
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
    fn observation_and_task_control_both_return_receipts() {
        let mut session = Session::new(1, "桌面".into());
        let first = session.begin_duo();
        let turn = session.begin_duo();
        let text = "画上星星，现在树是什么颜色？";
        let mut body = request(&session.chat_context(), true, &Input::Keyboard(text.into()));
        let message = json!({"content":"我看看。","tool_calls":[
            {"id":"edit","type":"function","function":{"name":"add_details","arguments":json!({"task_id":first.ticket}).to_string()}},
            {"id":"read","type":"function","function":{"name":"observe","arguments":"{}"}}]});
        let (observe, items) = split_observation(output(&message));
        let (reply, controls) = chat_result(&mut session, turn, text, &items);
        assert!(observe && reply.is_none());
        append_observation(&mut body, &message, controls, Ok("jpeg".into()));
        assert!(session.duo.pending.as_ref().unwrap().details.contains(text));
        assert_eq!(body["messages"][3]["tool_call_id"], "edit");
        assert_eq!(body["messages"][4]["tool_call_id"], "read");
    }

    #[test]
    fn observation_stays_in_this_turn_and_matches_the_call() {
        let input = Input::Keyboard("画的是什么？".into());
        let mut body = request(&json!({"task_id":1}), true, &input);
        let original = body["messages"].clone();
        assert_eq!(
            original[1]["content"],
            json!([{"type":"text","text":"画的是什么？"}])
        );
        let message = json!({"reasoning_content":"推理","tool_calls":[
            {"id":"read","type":"function","function":{"name":"observe","arguments":"{}"}}]});
        append_observation(&mut body, &message, vec![], Ok("jpeg".into()));
        let messages = &body["messages"];
        assert_eq!(messages[2]["tool_calls"], message["tool_calls"]);
        assert!(messages[2].get("reasoning_content").is_none());
        assert_eq!(messages[3]["tool_call_id"], "read");
        assert_eq!(
            messages[4]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,jpeg"
        );
        let mut fresh = request(&json!({"task_id":1}), true, &input);
        assert_eq!(fresh["messages"], original);
        append_observation(
            &mut fresh,
            &message,
            vec![],
            Err("没有可读取的前台窗口".into()),
        );
        assert_eq!(fresh["messages"].as_array().unwrap().len(), 4);
        assert_eq!(fresh["messages"][3]["content"], "没有可读取的前台窗口");
    }

    #[test]
    fn reasoning_and_tool_arguments_stay_out_of_the_chat_bubble() {
        let items = output(&json!({"content":"收到。","reasoning_content":"推理",
            "tool_calls":[{"id":"1","function":{"name":"add_details","arguments":"{\"task_id\":1}"}}]}));
        assert_eq!(items[1]["name"], "add_details");
        assert_eq!(realtime::message_text(&Value::Array(items)), "收到。");
    }
}
