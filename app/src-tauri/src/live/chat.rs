//! One text-only Omni response per utterance. Transcription runs concurrently
//! and supplies the user's own words for any calls, never the assistant's prose.
use super::*;
use std::sync::OnceLock;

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

fn request(context: &Value, busy: bool, frames: Vec<(&str, Arc<String>)>, input: &Input) -> Value {
    let settings = chat_settings(context, busy);
    let mut content = Vec::new();
    for (label, url) in frames {
        content.push(json!({"type":"text","text":label}));
        content.push(json!({"type":"image_url","image_url":{"url":url.as_str()}}));
    }
    content.push(match input {
        Input::Voice(pcm, _) => {
            json!({"type":"input_audio","input_audio":{"format":"wav","data":wav(pcm)}})
        }
        Input::Keyboard(text) => json!({"type":"text","text":text}),
    });
    let mut body = json!({"model":MODEL,"modalities":["text"],"reasoning_effort":"low",
        "messages":[{"role":"system","content":settings["session"]["instructions"]},
                    {"role":"user","content":content}]});
    if busy {
        body["tools"] = settings["session"]["tools"].clone();
    }
    body
}

async fn complete(key: &VideoKey, body: Value) -> Result<Value, String> {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    let response = HTTP
        .get_or_init(reqwest::Client::new)
        .post(ENDPOINT)
        .bearer_auth(key.secret.trim())
        .json(&body)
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

pub(super) fn start(
    app: &AppHandle,
    session: u64,
    key: &VideoKey,
    turn: Turn,
    context: Value,
    input: Input,
    current: Option<&str>,
) {
    let started = Instant::now();
    #[cfg(any(windows, target_os = "macos"))]
    let frames = live::vision(app)
        .map(|v| v.chat_images(current))
        .unwrap_or_default();
    #[cfg(not(any(windows, target_os = "macos")))]
    let frames = Vec::new();
    let app = app.clone();
    let key = key.clone();
    tauri::async_runtime::spawn(async move {
        let log = Trace::session(session).request(turn.ticket);
        let count = frames.len();
        let body = request(&context, turn.working.is_some(), frames, &input);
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
        let (result, Some(text)) = tokio::join!(complete(&key, body), original) else {
            return;
        };
        let mut notice = None;
        let elapsed = started.elapsed().as_millis();
        let _ = live::transact(&app, session, |s| {
            if turn.ticket <= s.duo.cancelled_through {
                return Ok(());
            }
            match result {
                Ok(response) => {
                    let items = Value::Array(output(&response["choices"][0]["message"]));
                    log.record("omni_response", json!({"model":MODEL,"source":source,"after_speech_ms":elapsed,
                        "frames_sent":count,"usage":response["usage"],"status":response["choices"][0]["finish_reason"]}),
                        || json!({"output":items}));
                    notice = chat_result(s, turn, &text, &items).0;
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
        live::voice_reply(&app, session, notice);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utterance_contains_ordered_images_and_audio_but_no_idle_controls() {
        let frames = vec![
            ("最近一步前的画面", Arc::new("before".into())),
            ("当前画面", Arc::new("now".into())),
        ];
        let audio = Input::Voice(vec![1, 2, 3, 4], oneshot::channel().1);
        let body = request(&json!({}), false, frames, &audio);
        assert_eq!(body["modalities"], json!(["text"]));
        assert_eq!(body["reasoning_effort"], "low");
        assert!(body.get("tools").is_none());
        let parts = &body["messages"][1]["content"];
        assert_eq!(parts[1]["image_url"]["url"], "before");
        assert_eq!(parts[3]["image_url"]["url"], "now");
        let wav = parts[4]["input_audio"]["data"]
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
    fn reasoning_and_tool_arguments_stay_out_of_the_chat_bubble() {
        let items = output(&json!({"content":"收到。","reasoning_content":"推理",
            "tool_calls":[{"id":"1","function":{"name":"add_details","arguments":"{\"task_id\":1}"}}]}));
        assert_eq!(items[1]["name"], "add_details");
        assert_eq!(realtime::message_text(&Value::Array(items)), "收到。");
    }
}
