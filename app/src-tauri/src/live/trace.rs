//! Local JSON Lines diagnostics for Live. The default trace records control flow.
//! Content capture is opted into at startup and still excludes image payloads.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_FILE: u64 = 16 * 1024 * 1024;
const MAX_EVENT: usize = 256 * 1024;
const MAX_TEXT: usize = 24_000;
static LOG: OnceLock<Log> = OnceLock::new();

struct Log {
    dir: PathBuf,
    detailed: bool,
    writer: Mutex<Writer>,
}

#[derive(Default)]
struct Writer {
    sequence: u64,
    reported_error: bool,
}

pub(crate) fn init(dir: &Path) {
    if LOG
        .set(Log {
            dir: dir.to_owned(),
            detailed: std::env::var("FAIRY_LIVE_DEBUG").as_deref() == Ok("1"),
            writer: Mutex::default(),
        })
        .is_ok()
    {
        Trace::session(0).event(
            "trace_started",
            json!({
                "app_version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "detailed": LOG.get().is_some_and(|log| log.detailed),
            }),
        );
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Trace<'a> {
    session: Option<u64>,
    request: Option<u64>,
    run: Option<&'a str>,
    generation: Option<u64>,
    round: Option<usize>,
}

impl<'a> Trace<'a> {
    pub(crate) fn session(session: u64) -> Self {
        Self {
            session: Some(session),
            ..Self::default()
        }
    }

    pub(crate) fn request(self, request: u64) -> Self {
        Self {
            request: Some(request),
            ..self
        }
    }

    pub(crate) fn run(run: Option<&'a str>) -> Self {
        Self {
            session: run.and_then(|key| key.split(':').nth(1)?.parse().ok()),
            run,
            ..Self::default()
        }
    }

    pub(crate) fn round(self, generation: u64, round: usize) -> Self {
        Self {
            generation: Some(generation),
            round: Some(round),
            ..self
        }
    }

    pub(crate) fn event(self, event: &str, fields: Value) {
        self.record(event, fields, || Value::Null);
    }

    pub(crate) fn record(self, event: &str, fields: Value, details: impl FnOnce() -> Value) {
        let Some(log) = LOG
            .get()
            .filter(|_| self.session.is_some() || self.run.is_some())
        else {
            return;
        };
        let mut payload = json!({
            "schema": 1,
            "pid": std::process::id(),
            "time_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
            "event": event,
            "session": self.session,
            "request": self.request,
            "run": self.run,
            "generation": self.generation,
            "round": self.round,
            "fields": fields,
        });
        if log.detailed {
            let mut details = details();
            if !details.is_null() {
                sanitize(&mut details);
                payload["details"] = details;
            }
        }
        let Ok(mut writer) = log.writer.lock() else {
            return;
        };
        writer.sequence += 1;
        payload["sequence"] = json!(writer.sequence);
        if let Err(error) = append(&log.dir, payload)
            && !writer.reported_error
        {
            writer.reported_error = true;
            crate::log!("live trace: write failed: {error}");
        }
    }
}

pub(crate) fn window(target: Option<crate::computer::WindowTarget>) -> Value {
    target.map_or(Value::Null, |w| json!({"pid": w.pid, "id": w.id}))
}

fn omitted_attachment(value: &Value) -> Option<Value> {
    let kind = value.get("type")?.as_str()?;
    matches!(
        kind,
        "image_url" | "input_image" | "image" | "input_audio" | "audio"
    )
    .then(|| json!({"attachment_omitted": true, "type": kind}))
}

/// Project the actual model messages without copying screenshot data or transport-only
/// fields. Attachments keep their position so a missing screenshot is distinguishable.
pub(crate) fn model_messages(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            let content = match &message["content"] {
                Value::Array(blocks) => Value::Array(
                    blocks
                        .iter()
                        .map(|block| omitted_attachment(block).unwrap_or_else(|| block.clone()))
                        .collect(),
                ),
                other => other.clone(),
            };
            let mut projected = json!({"role": message["role"], "content": content});
            if let Some(id) = message.get("tool_call_id") {
                projected["tool_call_id"] = id.clone();
            }
            if let Some(calls) = message["tool_calls"].as_array() {
                projected["tool_calls"] = json!(calls.iter().map(|call| {
                let raw = call["function"]["arguments"].as_str().unwrap_or_default();
                let args = serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!(raw));
                json!({"id": call["id"], "tool": call["function"]["name"], "args": args})
            }).collect::<Vec<_>>());
            }
            projected
        })
        .collect()
}

fn sanitize(value: &mut Value) {
    if let Some(attachment) = omitted_attachment(value) {
        *value = attachment;
        return;
    }
    match value {
        Value::Object(map) => {
            map.retain(|key, _| {
                !matches!(
                    key.to_ascii_lowercase().as_str(),
                    "reasoning_content"
                        | "reasoning"
                        | "_response_items"
                        | "encrypted_content"
                        | "extra_content"
                        | "image_data_url"
                        | "base64"
                        | "image_url"
                        | "api_key"
                        | "authorization"
                        | "access_token"
                        | "refresh_token"
                        | "password"
                        | "cookie"
                )
            });
            for child in map.values_mut() {
                sanitize(child);
            }
        }
        Value::Array(array) => array.iter_mut().for_each(sanitize),
        Value::String(text) => {
            if text.contains("data:image/") || text.contains("data:audio/") {
                *text = "[attachment omitted]".into();
            } else if let Some((i, _)) = text.char_indices().nth(MAX_TEXT) {
                text.truncate(i);
                text.push_str("… [truncated]");
            }
        }
        _ => {}
    }
}

fn append(dir: &Path, mut payload: Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(&payload)?;
    if line.len() > MAX_EVENT {
        payload["details"] = json!({"omitted": "event_size_limit", "bytes": line.len()});
        line = serde_json::to_vec(&payload)?;
    }
    line.push(b'\n');
    let path = dir.join("fairy-live.jsonl");
    if let Ok(metadata) = fs::metadata(&path)
        && metadata.len() + line.len() as u64 > MAX_FILE
    {
        let previous = dir.join("fairy-live.prev.jsonl");
        #[cfg(windows)]
        match fs::remove_file(&previous) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::rename(&path, previous)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detailed_trace_strips_attachments_and_transport_fields() {
        let mut value = json!([
            {"role":"assistant", "content":"save the document", "reasoning_content":"hidden", "_response_items":[1]},
            {"role":"user", "content":[{"type":"text", "text":"current window"}, {"type":"image_url","image_url":{"url":"data:image/png;base64,secret"}}]},
            {"api_key":"secret", "text":"abc"},
        ]);
        let mut projected = json!(model_messages(value.as_array().unwrap()));
        sanitize(&mut projected);
        sanitize(&mut value);
        assert_eq!(projected[0], value[0]);
        assert_eq!(projected[1], value[1]);
        assert_eq!(
            value[0],
            json!({"role":"assistant","content":"save the document"})
        );
        assert_eq!(
            value[1]["content"][1],
            json!({"type":"image_url","attachment_omitted":true})
        );
        assert_eq!(value[2], json!({"text":"abc"}));
    }

    #[test]
    fn appends_parseable_rows_and_rotates_at_size_limit() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "fairy-live-trace-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&dir)?;
        let result = (|| -> io::Result<()> {
            let path = dir.join("fairy-live.jsonl");
            let first = json!({"event": "input_received", "details": {"text": "保存\n当前文件"}});
            append(&dir, first.clone())?;
            append(&dir, json!({"event": "planning_started"}))?;
            let log = fs::read_to_string(&path)?;
            assert_eq!(log.lines().count(), 2);
            assert_eq!(
                serde_json::from_str::<Value>(log.lines().next().unwrap())?,
                first
            );

            fs::OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(MAX_FILE)?;
            append(&dir, json!({"event": "window_bound"}))?;
            assert_eq!(
                fs::metadata(dir.join("fairy-live.prev.jsonl"))?.len(),
                MAX_FILE
            );
            assert_eq!(
                serde_json::from_str::<Value>(&fs::read_to_string(path)?)?,
                json!({"event": "window_bound"})
            );
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(dir);
        result.and(cleanup)
    }
}
