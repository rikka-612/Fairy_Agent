//! Doubao Realtime ASR. The fixed WebSocket endpoint, saved credentials
//! and microphone audio are handled natively.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    path::Path,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};

const ENDPOINT: &str = "wss://openspeech.bytedance.com/api/v3/speech-to-text/realtime";
const KEY_FILE: &str = "doubao-voice.local.key";
const BAD_KEY: &str = "豆包语音密钥不可用，请检查语音 API Key 和实时识别权限。";
const NETWORK: &str = "豆包语音连接中断，请检查网络后重试。";
const TIMEOUT: &str = "豆包语音响应超时，请重试。";
const SERVICE: &str = "豆包语音未能完成识别，请检查服务状态与可用额度。";
pub const PACKET_SAMPLES: usize = 1280; // 80 ms at 16 kHz
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
pub(super) struct Key(HeaderValue);
impl Key {
    pub(super) fn parse(value: String) -> Result<Self, String> {
        let value = value.trim().trim_start_matches('\u{feff}').trim();
        if value.is_empty() || value.len() > 512 || value.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(BAD_KEY.into());
        }
        let mut header = HeaderValue::from_str(value).map_err(|_| BAD_KEY)?;
        header.set_sensitive(true);
        Ok(Self(header))
    }
    pub(super) fn file(dir: &Path) -> Option<Result<Self, String>> {
        match std::fs::read_to_string(dir.join(KEY_FILE)) {
            Ok(s) => Some(Self::parse(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Err("无法读取本机豆包语音配置。".into())),
        }
    }
    pub(super) fn secret(&self) -> &str {
        self.0.to_str().expect("validated ASCII speech credential")
    }
}

pub(super) fn pcm16(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|v| ((*v * 32768.).round() as i16).to_le_bytes())
        .collect()
}

fn create() -> Value {
    json!({"type":"session.create","session":{"type":"transcription","audio":{"input":{
        "format":{"type":"pcm","rate":16000},
        "transcription":{"model":"seed-asr-realtime-2.0","delay":"low"},
        "turn_detection":{"type":"server_vad","silence_duration_ms":500}
    }}}})
}

async fn write(socket: &mut Socket, msg: Message) -> Result<(), String> {
    timeout(Duration::from_secs(5), socket.send(msg))
        .await
        .map_err(|_| TIMEOUT)?
        .map_err(|_| NETWORK.to_owned())
}
async fn read(socket: &mut Socket) -> Result<Value, String> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(s))) => {
                return serde_json::from_str(&s).map_err(|_| SERVICE.into());
            }
            Some(Ok(Message::Ping(_))) => socket.flush().await.map_err(|_| NETWORK)?,
            Some(Ok(Message::Pong(_))) => return Ok(json!({"type":"pong"})),
            _ => return Err(NETWORK.into()),
        }
    }
}

fn handshake_error(e: Error) -> String {
    match e {
        Error::Http(r) => match r.status().as_u16() {
            401 | 403 => BAD_KEY,
            429 => "豆包语音并发或额度已达上限，请稍后重试。",
            _ => SERVICE,
        },
        _ => NETWORK,
    }
    .into()
}
async fn open(key: Key) -> Result<Socket, String> {
    let mut req = ENDPOINT.into_client_request().map_err(|_| NETWORK)?;
    req.headers_mut().insert("X-Api-Key", key.0);
    let (mut socket, _) = connect_async(req).await.map_err(handshake_error)?;
    write(&mut socket, Message::Text(create().to_string())).await?;
    match read(&mut socket).await?["type"].as_str() {
        Some("session.created") => Ok(socket),
        Some("error") => Err("豆包语音会话创建失败，请检查密钥、实时识别权限和额度。".into()),
        _ => Err(SERVICE.into()),
    }
}

/// Validate the actual realtime model permission without starting a mic or sending audio.
pub(super) async fn verify(key: Key) -> Result<(), String> {
    let mut socket = timeout(Duration::from_secs(10), open(key))
        .await
        .map_err(|_| TIMEOUT)??;
    let _ = timeout(Duration::from_secs(1), async {
        let _ = socket
            .send(Message::Text(json!({"type":"session.close"}).to_string()))
            .await;
        let _ = socket.close(None).await;
    })
    .await;
    Ok(())
}

#[derive(Debug, PartialEq)]
pub(super) enum Update {
    Speaking,
    Partial(String),
    Final { text: String, more: bool },
}

#[derive(Default)]
struct Transcript {
    pending: VecDeque<(String, Option<String>)>,
    seen: HashSet<String>,
    text: String,
}

impl Transcript {
    fn event(
        &mut self,
        v: &Value,
        notify: &mut impl FnMut(Update) -> Result<(), String>,
    ) -> Result<(), String> {
        let kind = v["type"].as_str().unwrap_or_default();
        if matches!(
            kind,
            "error" | "conversation.item.input_audio_transcription.failed"
        ) {
            return Err(SERVICE.into());
        }
        if !matches!(
            kind,
            "input_audio_buffer.speech_started"
                | "input_audio_buffer.committed"
                | "conversation.item.input_audio_transcription.partial"
                | "conversation.item.input_audio_transcription.completed"
        ) {
            return Ok(());
        }
        let id = v["item_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(SERVICE)?;
        if self.seen.insert(id.to_owned()) {
            self.pending.push_back((id.to_owned(), None));
            if self.pending.len() == 1 {
                notify(Update::Speaking)?
            }
        }
        let Some((_, slot)) = self.pending.iter_mut().find(|e| e.0 == id) else {
            return Ok(());
        };
        if kind.ends_with(".partial")
            && let Some(text) = v["partial_transcript"].as_str()
        {
            notify(Update::Partial(text.to_owned()))?;
        }
        if kind.ends_with(".completed") {
            *slot = Some(v["transcript"].as_str().ok_or(SERVICE)?.trim().to_owned());
            while self.pending.front().is_some_and(|p| p.1.is_some()) {
                let (_, Some(text)) = self.pending.pop_front().unwrap() else {
                    break;
                };
                if !text.is_empty() {
                    if !self.text.is_empty() {
                        self.text.push(' ')
                    }
                    self.text.push_str(&text);
                }
                notify(Update::Final {
                    text,
                    more: !self.pending.is_empty(),
                })?;
            }
        }
        Ok(())
    }
}

/// Send as the microphone produces samples while receiving recognition results.
/// The final write only ends input. Keep reading until the server confirms close.
pub(super) async fn recognize(
    key: Key,
    mut chunks: mpsc::Receiver<Vec<u8>>,
    mut notify: impl FnMut(Update) -> Result<(), String>,
) -> Result<String, String> {
    let mut socket = timeout(Duration::from_secs(10), open(key))
        .await
        .map_err(|_| TIMEOUT)??;
    let mut transcript = Transcript::default();
    let mut closing = false;
    let mut last = Instant::now();
    let mut deadline = last + Duration::from_secs(8);
    let mut ping = tokio::time::interval(Duration::from_secs(12));
    ping.tick().await;
    loop {
        tokio::select! {
            msg=read(&mut socket)=>{
                let event=msg?;
                last=Instant::now();
                if event["type"]=="session.closed"{
                    if !closing || !transcript.pending.is_empty(){return Err(SERVICE.into());}
                    let _=timeout(Duration::from_millis(300),socket.close(None)).await;
                    return Ok(transcript.text);
                }
                transcript.event(&event,&mut notify)?;
            }
            chunk=chunks.recv(),if !closing=>{
                let msg=if let Some(pcm)=chunk{
                    json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(pcm)})
                }else{
                    closing=true;
                    deadline=Instant::now()+Duration::from_secs(8);
                    json!({"type":"session.close"})
                };
                write(&mut socket,Message::Text(msg.to_string())).await?;
            }
            _=tokio::time::sleep_until(deadline),if closing=>return Err(TIMEOUT.into()),
            _=ping.tick(),if !closing=>{
                if last.elapsed()>Duration::from_secs(35){return Err(TIMEOUT.into())}
                write(&mut socket,Message::Ping(Vec::new())).await?;
            }
        }
    }
}

pub(super) async fn from_samples(key: Key, pcm: Vec<f32>) -> Result<String, String> {
    let (tx, rx) = mpsc::channel(16);
    let send = async move {
        for block in pcm.chunks(PACKET_SAMPLES) {
            if tx.send(pcm16(block)).await.is_err() {
                break;
            }
        }
    };
    let (_, result) = tokio::join!(send, recognize(key, rx, |_| Ok(())));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_is_runtime_only_and_sensitive() {
        let key = Key::parse("  example-voice-token\n".to_owned())
            .ok()
            .unwrap();
        assert!(key.0.is_sensitive());
        assert!(!format!("{:?}", key.0).contains("example-voice-token"));
        assert!(Key::parse("first\nsecond".to_owned()).is_err());
        assert!(Key::parse("   ".to_owned()).is_err());
        assert!(!create().to_string().contains("token"));
        assert_eq!(
            create()["session"]["audio"]["input"]["format"]["rate"],
            16000
        );
    }

    #[test]
    fn packet_has_clamped_little_endian_signed_samples() {
        assert_eq!(
            pcm16(&[-2., -0.5, 0., 0.5, 2.]),
            [0, 128, 0, 192, 0, 0, 0, 64, 255, 127]
        );
        assert_eq!(pcm16(&[0.; PACKET_SAMPLES]).len(), 2560);
    }

    #[test]
    fn final_is_authoritative_and_deduplicated_in_spoken_order() {
        let mut state = Transcript::default();
        let mut events = Vec::new();
        let mut send = |e| {
            events.push(e);
            Ok(())
        };
        for s in ["first", "second"] {
            state
                .event(
                    &json!({"type":"input_audio_buffer.speech_started","item_id":s}),
                    &mut send,
                )
                .unwrap();
        }
        state.event(&json!({"type":"conversation.item.input_audio_transcription.partial","item_id":"first","partial_transcript":"修改"}),&mut send).unwrap();
        let event = |id, transcript| json!({"type":"conversation.item.input_audio_transcription.completed","item_id":id,"transcript":transcript});
        state.event(&event("second", "等等"), &mut send).unwrap();
        assert!(state.text.is_empty());
        state.event(&event("first", "改字号"), &mut send).unwrap();
        state.event(&event("first", "重复"), &mut send).unwrap();
        assert_eq!(state.text, "改字号 等等");
        assert_eq!(
            events,
            vec![
                Update::Speaking,
                Update::Partial("修改".into()),
                Update::Final {
                    text: "改字号".into(),
                    more: true
                },
                Update::Final {
                    text: "等等".into(),
                    more: false
                }
            ]
        );
    }

    #[test]
    fn error_does_not_echo_any_server_data() {
        let raw = json!({"type":"error","error":{"message":"do not echo private header"}});
        assert_eq!(
            Transcript::default().event(&raw, &mut |_| Ok(())),
            Err(SERVICE.to_owned())
        );
    }

    #[tokio::test]
    #[ignore = "requires a local speech key and a synthetic 16 kHz mono PCM16 file"]
    async fn real_stream() {
        let data = std::env::var_os("FAIRY_ASR_TEST_CONFIG")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).to_owned());
        let key = super::super::settings::Settings::load(&data)
            .key
            .expect("configure a speech key")
            .unwrap();
        let bytes = std::fs::read(std::env::var("FAIRY_ASR_TEST_PCM").unwrap()).unwrap();
        assert!(bytes.len() > 32000 && bytes.len() < 320000);
        if std::env::var_os("FAIRY_ASR_TEST_WAV").is_some() {
            let samples = bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.)
                .collect();
            let result = from_samples(key.clone(), samples).await.unwrap();
            assert!(result.contains("标题") && result.contains("红色"));
            println!("buffered audio passed");
        }
        let (tx, rx) = mpsc::channel(64);
        let start = Instant::now();
        let sender = async move {
            for block in bytes.chunks(PACKET_SAMPLES * 2) {
                if tx.send(block.to_vec()).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        };
        let mut finals = Vec::new();
        let mut first = None;
        let mut speaking = false;
        let stream = recognize(key, rx, |event| {
            match event {
                Update::Speaking => speaking = true,
                Update::Partial(t) if !t.is_empty() && first.is_none() => {
                    first = Some(start.elapsed())
                }
                Update::Final { text, .. } => finals.push(text),
                _ => {}
            }
            Ok(())
        });
        let (_, transcript) = tokio::join!(sender, stream);
        let transcript = transcript.unwrap();
        println!(
            "saw_speech={} first={:?} elapsed={:?} finals={} text={}",
            speaking,
            first,
            start.elapsed(),
            finals.len(),
            transcript
        );
        assert!(speaking && first.is_some());
        assert_eq!(finals.len(), 1);
        assert_eq!(transcript, finals[0]);
        assert!(transcript.contains("标题") && transcript.contains("红色"));
    }
}
