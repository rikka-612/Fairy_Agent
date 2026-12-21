//! Local Live diagnostics. Record the conversation, actions and receipts by
//! default. FAIRY_LIVE_DEBUG=0 keeps only the event metadata.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

// Rotate whole events. Losing one oversized prompt used to make an entire
// multi-turn trace impossible to reconstruct.
const MAX_FILE: u64 = 64 * 1024 * 1024;
static LOG: OnceLock<Log> = OnceLock::new();

tokio::task_local! {
    static MODEL_ROUND: (String, u64, usize);
    static SPEECH_TURN: (u64, u64);
}

// Use the same request scopes even when detailed logging is off.
pub(crate) fn cache_scope() -> Option<(&'static str, u64)> {
    SPEECH_TURN.try_with(|(id, _)| ("speech", *id)).ok().or_else(|| {
        MODEL_ROUND.try_with(|(run, _, _)| Trace::run(Some(run)).session)
            .ok().flatten().map(|id| ("executor", id))
    })
}

/// Attach provider retries and time-to-first-token to this exact model round.
/// Other chats can use the same provider concurrently.
pub(crate) fn transport(event: &str, data: impl FnOnce() -> Value) {
    if let Ok((session, ticket)) = SPEECH_TURN.try_with(|turn| *turn) {
        let mut fields = data();
        fields["ticket"] = json!(ticket);
        Trace::session(session).event(&format!("voice_{event}"), fields);
        return;
    }
    let _ = MODEL_ROUND.try_with(|(run, generation, round)| {
        Trace::run(Some(run))
            .round(*generation, *round)
            .event(event, data());
    });
}

pub(super) async fn speech<F: std::future::Future>(session: u64, ticket: u64, future: F) -> F::Output {
    SPEECH_TURN.scope((session, ticket), future).await
}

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
            detailed: std::env::var("FAIRY_LIVE_DEBUG").as_deref() != Ok("0"),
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

    pub(crate) async fn model<F: std::future::Future>(self, future: F) -> F::Output {
        if let (Some(run), Some(generation), Some(round)) = (self.run, self.generation, self.round)
        {
            MODEL_ROUND
                .scope((run.to_owned(), generation, round), future)
                .await
        } else {
            future.await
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
            "schema": 2,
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

/// Keep the exact decision text (including malformed output) unless it
/// contains structured fields that the ordinary log sanitizer removes.
pub(super) fn raw_decision(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let body = text.trim().trim_start_matches("```json").trim_matches('`').trim();
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        let mut safe = parsed.clone();
        sanitize(&mut safe);
        if safe != parsed { return Some(safe.to_string()); }
    }
    Some(text.to_owned())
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
                        | "apikey"
                        | "api-key"
                        | "x-api-key"
                        | "proxy-authorization"
                        | "authorization"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "password"
                        | "cookie"
                        | "set-cookie"
                )
            });
            for child in map.values_mut() {
                sanitize(child);
            }
        }
        Value::Array(array) => array.iter_mut().for_each(sanitize),
        Value::String(text) => redact_inline(text),
        _ => {}
    }
}

// Keep surrounding page text and error messages even when a single selector
// includes a large data URL. Never copy common provider keys from shell output.
fn redact_inline(text: &mut String) {
    for (prefix, replacement) in [
        ("data:image/", "[attachment omitted]"),
        ("data:audio/", "[attachment omitted]"),
        ("Bearer ", "[credential omitted]"),
        ("sk-", "[credential omitted]"),
    ] {
        let mut start = 0;
        while let Some(i) = text[start..].find(prefix) {
            let i = start + i;
            let body = i + prefix.len();
            let end = body
                + text[body..]
                    .bytes()
                    .take_while(|b| {
                        b.is_ascii_alphanumeric()
                            || b"+/_-=.".contains(b)
                            || (prefix.starts_with("data:") && b";,%:".contains(b))
                    })
                    .count();
            if prefix == "sk-" && end - body < 16 {
                start = body;
                continue;
            }
            text.replace_range(i..end, replacement);
            start = i + replacement.len();
        }
    }
}

fn append(dir: &Path, payload: Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(&payload)?;
    line.push(b'\n');
    let path = dir.join("fairy-live.jsonl");
    if let Ok(metadata) = fs::metadata(&path)
        && metadata.len() > 0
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
    fn raw_voice_decisions_keep_diagnostic_data_but_strip_provider_secrets() {
        for text in [r#" {"recipient":"other","action":"ignore"} "#, "{invalid"] {
            assert_eq!(raw_decision(Some(text)).as_deref(), Some(text));
        }
        let raw = raw_decision(Some(r#"{"quote":"hello","token":"private"}"#)).unwrap();
        assert_eq!(raw,r#"{"quote":"hello"}"#);
        assert!(raw_decision(None).is_none());
    }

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
    fn inline_redaction_preserves_the_receipt_and_tool_arguments() {
        let mut value = json!({"steps":[{"tool":"read","args":{
            "url":"data:image/png;base64,AA==", "authorization":"secret",
            "text":"开始 data:audio/wav;base64,QQ== 结束\nBearer secret\nsk-1234567890123456 继续"
        }}]});
        sanitize(&mut value);
        assert_eq!(
            value["steps"][0]["args"],
            json!({
                "url":"[attachment omitted]",
                "text":"开始 [attachment omitted] 结束\n[credential omitted]\n[credential omitted] 继续"
            })
        );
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
            let mut large = json!({"details":{"messages":[{"content":"控件".repeat(50000)}],
                "calls":[{"tool":"run_steps","args":{"steps":[{"tool":"switch_app","args":{"app_name":"PowerPoint"}}]}}]}});
            let original = large.clone();
            sanitize(&mut large);
            append(&dir, large)?;
            let log = fs::read_to_string(&path)?;
            assert_eq!(
                serde_json::from_str::<Value>(log.lines().last().unwrap())?,
                original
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
