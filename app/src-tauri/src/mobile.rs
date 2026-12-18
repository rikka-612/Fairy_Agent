//! Direct HTTP + SSE bridge for the Fairy Android mobile app (typically reached over Tailscale).
//!
//! Replaces the QQ / WeChat relay with a low-latency, streaming, bidirectional channel:
//! - Main Fairy conversation (history, streaming replies, images, voice, reply-to, push notices)
//! - Short conversations (list, open, create, chat with streaming, delete, stop)
//! - Host-configured voice transcription (`POST /api/voice/transcribe` with 16-bit PCM WAV)
//! - Persistent SSE event stream (`GET /api/events`) for live streaming deltas, desktop sync,
//!   and proactive Fairy notifications.

use crate::db::Db;
use crate::{fairy, llm, session, tasks, voice, App};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::broadcast;

const STATE_DOC: &str = "mobile_bridge";
const DELIVERY_DOC: &str = "mobile_deliveries";
static DELIVERY_SEQ: AtomicU64 = AtomicU64::new(0);
const DEFAULT_PORT: u16 = 18731;
const MAX_BODY: usize = 24 * 1024 * 1024;
const SSE_HEARTBEAT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MobileConfig {
    port: u16,
    token: String,
}

#[derive(Clone, Debug)]
struct HubEvent {
    event: &'static str,
    data: String,
}

static HUB: OnceLock<broadcast::Sender<HubEvent>> = OnceLock::new();
static AUTH_TOKEN: OnceLock<String> = OnceLock::new();

fn hub() -> &'static broadcast::Sender<HubEvent> {
    HUB.get_or_init(|| {
        let (tx, _) = broadcast::channel(512);
        tx
    })
}

fn broadcast_json(event: &'static str, payload: Value) {
    let _ = hub().send(HubEvent { event, data: payload.to_string() });
}

pub(crate) fn broadcast_fairy_stream(value: Value) {
    broadcast_json("fairy_stream", value);
}

pub const MAIN_SOURCE_NOTE: &str = "【内部来源，不向用户展示】这条消息来自用户的 Android 手机。用户说 发给我/发我/send it to me 时是发到手机，不是只给本地路径；要发文件、图片或照片时调用 send_to_phone，target 传 main；规则可读 fairy_manual(topic=mobile)。";

pub fn short_quick_note(conv_id: &str) -> String {
    format!("【内部来源，不向用户展示】这条消息来自 Android 手机，短对话 short:{conv_id}。发给我/发我 指发到手机；要发文件、图片或照片到手机时请用 delegate_to_agent 交给后台助手，不要只返回本地路径。")
}

pub fn short_agent_note(conv_id: &str) -> String {
    format!("【内部来源，不向用户展示】这条请求来自 Android 手机，短对话 short:{conv_id}。发给我/发我 指发到手机；要发文件、图片或照片时调用 send_to_phone，target 传 short:{conv_id}，让卡片出现在当前对话；规则可读 fairy_manual(topic=mobile)。")
}

fn generate_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..4)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i ^ tasks::now_ms() ^ 0x517c_c1b7_2722_0a95);
            format!("{:016x}", h.finish())
        })
        .collect::<String>()
        .chars()
        .take(32)
        .collect()
}

fn load_or_create_config(db: &Arc<Db>) -> MobileConfig {
    let env_port = std::env::var("FAIRY_MOBILE_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p >= 1024);

    if let Some(mut cfg) = db
        .get_doc(STATE_DOC)
        .and_then(|raw| serde_json::from_str::<MobileConfig>(&raw).ok())
    {
        if !cfg.token.trim().is_empty() {
            if let Some(p) = env_port {
                cfg.port = p;
            }
            if cfg.port == 0 {
                cfg.port = DEFAULT_PORT;
            }
            return cfg;
        }
    }

    let cfg = MobileConfig {
        port: env_port.unwrap_or(DEFAULT_PORT),
        token: generate_token(),
    };
    if let Ok(raw) = serde_json::to_string(&cfg) {
        db.put_doc(STATE_DOC, &raw);
    }
    cfg
}

/// Start the mobile HTTP + SSE server in the background.
pub fn start(app: &AppHandle) {
    let st = app.state::<App>();
    let cfg = load_or_create_config(&st.db);
    let _ = AUTH_TOKEN.set(cfg.token.clone());
    let _ = hub();

    // Persist a human-readable pairing info file in app data dir so the user can inspect it easily.
    if let Ok(dir) = app.path().app_data_dir() {
        let pairing = json!({
            "port": cfg.port,
            "token": cfg.token,
            "healthUrl": format!("http://127.0.0.1:{}/api/health", cfg.port),
        });
        let _ = std::fs::write(
            dir.join("mobile_pairing.json"),
            serde_json::to_string_pretty(&pairing).unwrap_or_default(),
        );
    }

    let listener = match std::net::TcpListener::bind(("0.0.0.0", cfg.port))
        .and_then(|l| l.set_nonblocking(true).map(|_| l))
    {
        Ok(l) => l,
        Err(e) => {
            crate::log!("mobile: bind 0.0.0.0:{} failed: {e}", cfg.port);
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(cfg.port);
    crate::log!("mobile: listening on http://0.0.0.0:{port}");

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
            return;
        };
        loop {
            let Ok((stream, addr)) = listener.accept().await else {
                continue;
            };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = handle_conn(stream, addr, app).await;
            });
        }
    });
}

/// Called from `fairy::main_changed` so mobile clients stay synced with desktop / proactive updates.
pub fn notify_fairy_changed(_app: &AppHandle) {
    if HUB.get().is_none() {
        return;
    }
    broadcast_json("fairy_changed", json!({ "atMs": tasks::now_ms() }));
}

/// Called when a short conversation is created, updated, or deleted.
pub fn notify_short_changed(_app: &AppHandle, conv_id: &str) {
    if HUB.get().is_none() {
        return;
    }
    broadcast_json("short_changed", json!({ "convId": conv_id, "atMs": tasks::now_ms() }));
}

/// Called when an agent task updates.
pub fn notify_task_changed(_app: &AppHandle, task: &tasks::Task) {
    if HUB.get().is_none() {
        return;
    }
    broadcast_json("task_update", json!({ "convId": task.conv_id, "task": task }));
}

/// Called from `remote::push_reply` when Fairy sends a proactive message or reply.
pub fn push_reply(_app: &AppHandle, text: &str) {
    if HUB.get().is_none() {
        return;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    broadcast_json(
        "push",
        json!({
            "title": "Fairy",
            "text": trimmed,
            "atMs": tasks::now_ms(),
        }),
    );
}

fn check_auth(headers: &HashMap<String, String>, query: &HashMap<String, String>) -> bool {
    let Some(expected) = AUTH_TOKEN.get() else {
        return false;
    };
    if let Some(auth) = headers.get("authorization") {
        if let Some(bearer) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
            if bearer.trim() == expected {
                return true;
            }
        }
    }
    if let Some(q) = query.get("token") {
        if q.trim() == expected {
            return true;
        }
    }
    false
}

fn parse_query(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Authorization, Content-Type\r\n\
         Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn write_json(stream: &mut TcpStream, status: u16, value: Value) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, status, reason, "application/json; charset=utf-8", &body).await
}

async fn handle_conn(stream: TcpStream, _addr: SocketAddr, app: AppHandle) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();
    let (path, query_str) = target.split_once('?').unwrap_or((&target, ""));
    let path = path.to_string();
    let query = parse_query(query_str);

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    if content_len > MAX_BODY {
        let mut stream = reader.into_inner();
        return write_json(&mut stream, 413, json!({ "error": "请求体过大（上限 24MB）" })).await;
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }

    let mut stream = reader.into_inner();

    if method == "OPTIONS" {
        return write_response(&mut stream, 200, "OK", "text/plain", b"").await;
    }

    if method == "GET" && path == "/api/health" {
        return write_json(
            &mut stream,
            200,
            json!({
                "ok": true,
                "app": "Fairy",
                "version": env!("CARGO_PKG_VERSION"),
            }),
        )
        .await;
    }

    if !check_auth(&headers, &query) {
        return write_json(&mut stream, 401, json!({ "error": "配对 Token 无效" })).await;
    }

    if method == "GET" && path == "/api/events" {
        return handle_sse(stream).await;
    }

    if method == "GET" && path.starts_with("/api/mobile/deliveries/") {
        let id = path.trim_start_matches("/api/mobile/deliveries/").split('/').next().unwrap_or("");
        if !id.is_empty() {
            return serve_delivery(&mut stream, &app, id).await;
        }
    }

    let response = dispatch(&app, &method, &path, &query, body).await;
    match response {
        Ok(val) => write_json(&mut stream, 200, val).await,
        Err((status, msg)) => write_json(&mut stream, status, json!({ "error": msg })).await,
    }
}

async fn handle_sse(mut stream: TcpStream) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\n\
                  Content-Type: text/event-stream; charset=utf-8\r\n\
                  Cache-Control: no-cache\r\n\
                  Connection: keep-alive\r\n\
                  X-Accel-Buffering: no\r\n\r\n\
                  : connected\n\n";
    stream.write_all(header.as_bytes()).await?;
    stream.flush().await?;

    let mut rx = hub().subscribe();
    let mut ping = tokio::time::interval(SSE_HEARTBEAT);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ping.tick() => {
                if stream.write_all(b": ping\n\n").await.is_err() || stream.flush().await.is_err() {
                    break;
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(ev) => {
                        let frame = format!("event: {}\ndata: {}\n\n", ev.event, ev.data);
                        if stream.write_all(frame.as_bytes()).await.is_err() || stream.flush().await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let frame = "event: sync\ndata: {}\n\n";
                        if stream.write_all(frame.as_bytes()).await.is_err() || stream.flush().await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FairySendReq {
    #[serde(default)]
    text: String,
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(default)]
    voice: bool,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<crate::ChatFileAttachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskSteerReq {
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    conv_id: Option<String>,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskResumeReq {
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShortSendReq {
    #[serde(default)]
    question: String,
    #[serde(default)]
    deep: bool,
    #[serde(default)]
    voice: bool,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<crate::ChatFileAttachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadAttachmentReq {
    name: String,
    data_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetModelReq {
    model: String,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    short: bool,
}

fn fairy_messages_page(app: &AppHandle, limit: usize, before: Option<&str>) -> (Vec<fairy::MainMsg>, bool) {
    let st = app.state::<App>();
    let visible: Vec<fairy::MainMsg> = st
        .fairy
        .all_messages()
        .into_iter()
        .filter(|m| m.role != "event")
        .collect();
    let end = match before.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => visible.iter().position(|m| m.id == id).unwrap_or(visible.len()),
        None => visible.len(),
    };
    let start = end.saturating_sub(limit.max(1));
    let has_more = start > 0;
    (visible[start..end].to_vec(), has_more)
}

fn list_shorts(app: &AppHandle) -> Vec<session::ConversationSummary> {
    let st = app.state::<App>();
    let g = st.inner.lock().unwrap();
    let mut out: Vec<session::ConversationSummary> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(cur) = &g.current {
        if !cur.turns.is_empty() || cur.agent.is_some() || g.quick_conv.as_deref() == Some(&cur.id) {
            seen.insert(cur.id.clone());
            out.push(cur.summary());
        }
    }
    for c in &g.history {
        if seen.insert(c.id.clone()) {
            out.push(c.summary());
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    out
}

fn get_short_detail(app: &AppHandle, id: &str) -> Option<Value> {
    let st = app.state::<App>();
    let g = st.inner.lock().unwrap();
    let conv = g.current.iter().chain(g.history.iter()).find(|c| c.id == id)?;
    let task = st.tasks.open_for_conv(&conv.id);
    let summary = conv.summary();
    Some(json!({
        "id": conv.id,
        "title": summary.title,
        "app": summary.app,
        "turnCount": summary.turn_count,
        "isAgent": summary.is_agent,
        "byFairy": summary.by_fairy,
        "updatedAt": conv.updated_at,
        "turns": conv.turns,
        "task": task,
    }))
}

async fn dispatch(
    app: &AppHandle,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: Vec<u8>,
) -> Result<Value, (u16, String)> {
    match (method, path) {
        ("GET", "/api/mobile/deliveries") => Ok(json!({ "deliveries": list_deliveries(app) })),
        ("POST", p) if p.starts_with("/api/mobile/deliveries/") && p.ends_with("/ack") => {
            let id = p.trim_start_matches("/api/mobile/deliveries/").trim_end_matches("/ack").trim_end_matches('/');
            ack_delivery(app, id).map_err(|e| (500, e))?;
            Ok(json!({ "ok": true }))
        }
        ("GET", "/api/bootstrap") => {
            let limit = query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(40)
                .clamp(1, 300);
            let (fairy_msgs, fairy_has_more) = fairy_messages_page(app, limit, None);
            let shorts = list_shorts(app);
            let st = app.state::<App>();
            let cfg = st.turn_cfg.lock().unwrap().clone();
            let fast_model = if st.chatgpt.ready() {
                st.chatgpt.active_fast_model(&cfg)
            } else {
                cfg.model.clone()
            };
            let deep_model = if st.chatgpt.ready() {
                st.chatgpt.active_deep_model(&cfg)
            } else {
                cfg.deep_model.clone()
            };
            let voice_status = voice::voice_status(app.clone());
            let fairy_model = crate::model_switch::model_state_for_app(app, Some(false), Some(false)).await.ok();
            let short_model = crate::model_switch::model_state_for_app(app, Some(true), Some(false)).await.ok();
            Ok(json!({
                "fairy": { "messages": fairy_msgs, "hasMore": fairy_has_more },
                "shorts": shorts,
                "models": { "fast": fast_model, "deep": deep_model },
                "modelState": { "fairy": fairy_model, "short": short_model },
                "voice": voice_status,
                "deliveries": list_deliveries(app),
            }))
        }

        ("GET", "/api/fairy/status") => {
            let st = app.state::<App>();
            let (last_id, last_at) = st.fairy.last_visible().unwrap_or_default();
            Ok(json!({
                "running": st.fairy.is_running(),
                "lastMessageId": last_id,
                "lastMessageAtMs": last_at,
            }))
        }

        ("GET", "/api/fairy/messages") => {
            let limit = query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(40)
                .clamp(1, 500);
            let before = query.get("before").map(String::as_str);
            let (messages, has_more) = fairy_messages_page(app, limit, before);
            Ok(json!({
                "messages": messages,
                "hasMore": has_more,
            }))
        }

        ("GET", "/api/model") => {
            let short = query.get("short").map(|s| s == "true" || s == "1").unwrap_or(false);
            let fetch = query.get("fetch").map(|s| s != "false" && s != "0").unwrap_or(true);
            match crate::model_switch::model_state_for_app(app, Some(short), Some(fetch)).await {
                Ok(ms) => Ok(serde_json::to_value(ms).unwrap_or_else(|_| json!({}))),
                Err(e) => Err((500, e)),
            }
        }

        ("POST", "/api/model") => {
            let req: SetModelReq =
                serde_json::from_slice(&body).map_err(|e| (400, format!("Invalid JSON: {e}")))?;
            match crate::model_switch::set_model(app.clone(), req.model, req.effort, Some(req.short)) {
                Ok(ms) => {
                    broadcast_json("model_changed", json!({ "short": req.short }));
                    Ok(serde_json::to_value(ms).unwrap_or_else(|_| json!({})))
                }
                Err(e) => Err((400, e)),
            }
        }

        ("POST", "/api/attachment") => {
            let req: UploadAttachmentReq =
                serde_json::from_slice(&body).map_err(|e| (400, format!("Invalid JSON: {e}")))?;
            crate::save_chat_attachment(app.clone(), req.name, req.data_base64)
                .map_err(|e| (400, e))
        }

        ("POST", "/api/fairy/send") => {
            let req: FairySendReq =
                serde_json::from_slice(&body).map_err(|e| (400, format!("JSON 解析失败: {e}")))?;
            let imgs: Vec<String> = req
                .images
                .into_iter()
                .filter(|u| u.starts_with("data:image/"))
                .take(4)
                .collect();
            let attached = req.files;
            let file_block = crate::format_chat_files(&attached);
            let mut text = req.text.trim().to_string();
            if text.is_empty() && !attached.is_empty() {
                text = if attached.len() > 1 { "请看看我发的这些文件".into() } else { "请看看我发的这个文件".into() };
            } else if text.is_empty() && !imgs.is_empty() {
                text = if imgs.len() > 1 { "看看这些图".into() } else { "看看这张图".into() };
            }
            if !file_block.is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&file_block);
            }
            if text.is_empty() {
                return Err((400, "消息不能为空".into()));
            }
            let st = app.state::<App>();
            if req.voice {
                st.fairy.next_voice.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            *st.fairy.next_images.lock().unwrap() = imgs;
            let input = match req.reply_to.filter(|id| !id.trim().is_empty()) {
                Some(id) => fairy::Input::UserReply { text, reply_to: id },
                None => fairy::Input::User(text),
            };

            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                fairy::turn_from_mobile(app_clone.clone(), input, None).await;
                notify_fairy_changed(&app_clone);
                broadcast_json("fairy_stream", json!({ "kind": "done" }));
            });
            Ok(json!({ "ok": true }))
        }

        ("POST", "/api/fairy/stop") => {
            app.state::<App>().llm.cancel();
            Ok(json!({ "ok": true }))
        }

        ("GET", "/api/short/list") => {
            Ok(json!({ "shorts": list_shorts(app) }))
        }

        ("POST", "/api/short/new") => {
            let conv_id = crate::mobile_new_short(app);
            notify_short_changed(app, &conv_id);
            Ok(json!({
                "id": conv_id,
                "title": "新对话",
                "turns": [],
                "updatedAt": session::now_secs(),
            }))
        }

        ("POST", "/api/task/resume") => {
            let req: TaskResumeReq = serde_json::from_slice(&body)
                .map_err(|e| (400, format!("JSON 解析失败: {e}")))?;
            let task_id = req.task_id.unwrap_or_default();
            if task_id.trim().is_empty() {
                return Err((400, "缺少 taskId".into()));
            }
            crate::resume_task_now(app, task_id.trim(), &req.message).map_err(|e| (400, e))?;
            Ok(json!({ "ok": true }))
        }

        ("POST", "/api/task/steer") => {
            let req: TaskSteerReq = serde_json::from_slice(&body)
                .map_err(|e| (400, format!("JSON 解析失败: {e}")))?;
            let message = req.message.trim();
            if message.is_empty() {
                return Err((400, "请输入追加指令".into()));
            }
            let st = app.state::<App>();
            let task_id = if let Some(id) = req.task_id.filter(|id| !id.trim().is_empty()) {
                id
            } else if let Some(cid) = req.conv_id.filter(|id| !id.trim().is_empty()) {
                st.tasks.in_conv(&cid).into_iter()
                    .find(|t| t.state.active())
                    .map(|t| t.id)
                    .ok_or_else(|| (404, "该对话没有正在运行的任务".to_string()))?
            } else {
                return Err((400, "缺少 taskId 或 convId".into()));
            };
            let delivered = crate::steer_task_now(app, &task_id, message).map_err(|e| (400, e))?;
            Ok(json!({ "ok": true, "delivered": delivered }))
        }

        ("POST", "/api/short/stop") => {
            let conv_id = serde_json::from_slice::<Value>(&body).ok()
                .and_then(|v| v.get("convId").and_then(|c| c.as_str()).map(str::to_string))
                .filter(|c| !c.trim().is_empty());
            let st = app.state::<App>();
            if let Some(cid) = conv_id {
                let ids: Vec<String> = st.tasks.in_conv(&cid).into_iter()
                    .filter(|t| t.state.active())
                    .map(|t| t.id)
                    .collect();
                for id in ids {
                    crate::stop_task_now(app, &id);
                }
            }
            st.llm.cancel();
            Ok(json!({ "ok": true }))
        }

        ("POST", "/api/voice/transcribe") => {
            if body.is_empty() {
                return Err((400, "音频数据为空".into()));
            }
            match voice::transcribe_wav(app.clone(), body).await {
                Ok(text) => Ok(json!({ "text": text })),
                Err(e) => Err((500, e)),
            }
        }

        _ => {
            if let Some(rest) = path.strip_prefix("/api/short/") {
                if let Some(id) = rest.strip_suffix("/send") {
                    if method == "POST" {
                        let req: ShortSendReq = serde_json::from_slice(&body)
                            .map_err(|e| (400, format!("JSON 解析失败: {e}")))?;
                        let imgs: Vec<String> = req
                            .images
                            .into_iter()
                            .filter(|u| u.starts_with("data:image/"))
                            .take(4)
                            .collect();
                        let attached = req.files;
                        let mut question = req.question.trim().to_string();
                        if question.is_empty() && !attached.is_empty() {
                            question = if attached.len() > 1 { "请看看我发的这些文件".into() } else { "请看看我发的这个文件".into() };
                        } else if question.is_empty() && !imgs.is_empty() {
                            question = if imgs.len() > 1 { "看看这些图".into() } else { "看看这张图".into() };
                        }
                        if question.is_empty() {
                            return Err((400, "问题不能为空".into()));
                        }

                        let target_id = if id == "new" || id.trim().is_empty() {
                            crate::mobile_new_short(app)
                        } else {
                            id.to_string()
                        };

                        let app_clone = app.clone();
                        let conv_id_for_task = target_id.clone();
                        tauri::async_runtime::spawn(async move {
                            let cid_stream = conv_id_for_task.clone();
                            let channel = Channel::<llm::StreamEvent>::new(move |body| {
                                if let InvokeResponseBody::Json(raw) = body {
                                    if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                                        broadcast_json(
                                            "short_stream",
                                            json!({ "convId": cid_stream, "event": val }),
                                        );
                                    }
                                }
                                Ok(())
                            });
                            if let Err(err) = crate::ask_short(
                                app_clone.clone(),
                                Some(conv_id_for_task.clone()),
                                question,
                                req.deep,
                                false,
                                false,
                                Some(req.voice),
                                if imgs.is_empty() { None } else { Some(imgs) },
                                if attached.is_empty() { None } else { Some(attached) },
                                None,
                                true,
                                channel,
                            )
                            .await
                            {
                                broadcast_json(
                                    "short_stream",
                                    json!({
                                        "convId": conv_id_for_task,
                                        "event": { "kind": "error", "message": err }
                                    }),
                                );
                            }
                            notify_short_changed(&app_clone, &conv_id_for_task);
                        });

                        return Ok(json!({ "ok": true, "convId": target_id }));
                    }
                } else if !rest.contains('/') {
                    let id = rest;
                    if method == "GET" {
                        return get_short_detail(app, id)
                            .ok_or_else(|| (404, "未找到该短对话".into()));
                    } else if method == "DELETE" {
                        crate::mobile_delete_short(app, id);
                        notify_short_changed(app, id);
                        return Ok(json!({ "ok": true }));
                    }
                }
            }
            Err((404, format!("未知接口: {method} {path}")))
        }
    }
}

// ---------- Android phone outbox / file deliveries ----------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileDelivery {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub target: String,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

fn outbox_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| format!("无法定位应用数据目录：{e}"))?.join("mobile_outbox");
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建手机投递目录：{e}"))?;
    Ok(dir)
}

fn load_deliveries(app: &AppHandle) -> Vec<MobileDelivery> {
    let st = app.state::<App>();
    st.db.get_doc(DELIVERY_DOC)
        .and_then(|raw| serde_json::from_str::<Vec<MobileDelivery>>(&raw).ok())
        .unwrap_or_default()
}

/// Serialize enqueue and acknowledgement, including across SQLite connections.
/// A corrupt document or failed write must never be treated as an empty queue.
fn update_deliveries(
    db: &Db,
    change: impl FnOnce(&mut Vec<MobileDelivery>) -> bool,
) -> Result<bool, String> {
    use rusqlite::{OptionalExtension, TransactionBehavior};
    db.with(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx.query_row(
            "SELECT json FROM docs WHERE name = ?1", [DELIVERY_DOC], |row| row.get(0),
        ).optional()?;
        let mut list = match raw {
            Some(raw) => serde_json::from_str(&raw).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
            })?,
            None => Vec::new(),
        };
        let changed = change(&mut list);
        if changed {
            let json = serde_json::to_string(&list)
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
            crate::db::write_doc(&tx, DELIVERY_DOC, &json)?;
        }
        tx.commit()?;
        Ok(changed)
    }).map_err(|err| format!("无法更新手机投递队列：{err}"))
}

fn enqueue(db: &Db, created: &[MobileDelivery]) -> Result<(), String> {
    update_deliveries(db, |list| {
        list.extend_from_slice(created);
        true
    }).map(|_| ())
}

fn acknowledge(db: &Db, id: &str) -> Result<bool, String> {
    update_deliveries(db, |list| {
        let before = list.len();
        list.retain(|d| d.id != id);
        list.len() != before
    })
}

fn normalize_delivery_target(raw: Option<&str>) -> String {
    let s = raw.unwrap_or("").trim();
    if s == "main" || s.is_empty() {
        "main".into()
    } else if let Some(rest) = s.strip_prefix("short:") {
        if rest.trim().is_empty() { "main".into() } else { format!("short:{}", rest.trim()) }
    } else {
        "main".into()
    }
}

fn delivery_mime(name: &str) -> String {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "json" => "application/json",
        "csv" => "text/csv; charset=utf-8",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

fn safe_file_name(name: &str) -> String {
    let cleaned: String = name.chars()
        .map(|c| if c.is_control() || c == '/' || c == '\\' || c == ':' || c == '"' || c == '<' || c == '>' || c == '|' || c == '?' || c == '*' { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() { "file".into() } else { trimmed.chars().take(180).collect() }
}

pub fn queue_delivery(
    app: &AppHandle,
    paths: &[String],
    caption: Option<&str>,
    target: Option<&str>,
) -> Result<Vec<MobileDelivery>, String> {
    if paths.is_empty() {
        return Err("缺少要发送的文件路径".into());
    }
    let outbox = outbox_dir(app)?;
    let target = normalize_delivery_target(target);
    let caption = caption.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let mut created = Vec::new();
    for (idx, raw) in paths.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() { continue; }
        let src = crate::kit::expand(trimmed);
        let meta = std::fs::metadata(&src).map_err(|_| format!("文件不存在或无法读取：{}", src.display()))?;
        if !meta.is_file() {
            return Err(format!("不是普通文件：{}", src.display()));
        }
        let original_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        let name = safe_file_name(&original_name);
        let seq = DELIVERY_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("m{}-{}-{}", tasks::now_ms(), idx, seq);
        let dir = outbox.join(&id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建投递目录：{e}"))?;
        let dest = dir.join(&name);
        std::fs::copy(&src, &dest).map_err(|e| format!("复制文件失败 {}：{e}", src.display()))?;
        let mime = delivery_mime(&name);
        let kind = if mime.starts_with("image/") { "image" } else { "file" };
        created.push(MobileDelivery {
            id: id.clone(),
            name,
            size: meta.len(),
            mime,
            kind: kind.into(),
            caption: caption.clone(),
            target: target.clone(),
            created_ms: tasks::now_ms(),
            url: Some(format!("/api/mobile/deliveries/{id}")),
        });
    }
    if created.is_empty() {
        return Err("没有可发送的文件".into());
    }
    enqueue(&app.state::<App>().db, &created)?;
    for rec in &created {
        broadcast_json("mobile_delivery", json!({ "delivery": rec }));
    }
    Ok(created)
}

pub fn list_deliveries(app: &AppHandle) -> Vec<MobileDelivery> {
    let mut list = load_deliveries(app);
    for rec in &mut list {
        if rec.url.is_none() {
            rec.url = Some(format!("/api/mobile/deliveries/{}", rec.id));
        }
    }
    list
}

fn delivery_file(app: &AppHandle, id: &str) -> Option<(PathBuf, MobileDelivery)> {
    let rec = load_deliveries(app).into_iter().find(|d| d.id == id)?;
    let path = outbox_dir(app).ok()?.join(&rec.id).join(&rec.name);
    if path.is_file() { Some((path, rec)) } else { None }
}

pub fn ack_delivery(app: &AppHandle, id: &str) -> Result<(), String> {
    if id.trim().is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err("投递 id 无效".into());
    }
    if acknowledge(&app.state::<App>().db, id)? {
        if let Ok(dir) = outbox_dir(app) {
            let _ = std::fs::remove_dir_all(dir.join(id));
        }
    }
    Ok(())
}

fn percent_encode_header(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn serve_delivery(stream: &mut TcpStream, app: &AppHandle, id: &str) -> std::io::Result<()> {
    let Some((path, rec)) = delivery_file(app, id) else {
        return write_json(stream, 404, json!({ "error": "未找到该文件" })).await;
    };
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(rec.size);
    let encoded = percent_encode_header(&rec.name);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename*=UTF-8''{}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        rec.mime, size, encoded
    );
    stream.write_all(header.as_bytes()).await?;
    let mut file = tokio::fs::File::open(&path).await?;
    let _ = tokio::io::copy(&mut file, stream).await?;
    stream.flush().await
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    fn delivery(id: usize) -> MobileDelivery {
        MobileDelivery {
            id: id.to_string(), name: "test.txt".into(), size: 5,
            mime: "text/plain".into(), kind: "file".into(), caption: None,
            target: "main".into(), created_ms: 0, url: None,
        }
    }

    #[test]
    fn concurrent_enqueues_and_acks_preserve_each_change() {
        let db = crate::db::temp("delivery-race");
        enqueue(&db, &(0..8).map(delivery).collect::<Vec<_>>()).unwrap();
        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for i in 0..16 {
                let (db, barrier) = (&db, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    if i < 8 {
                        assert!(acknowledge(db, &i.to_string()).unwrap());
                    } else {
                        enqueue(db, &[delivery(i)]).unwrap();
                    }
                });
            }
        });
        assert!(!acknowledge(&db, "0").unwrap());
        let list: Vec<MobileDelivery> =
            serde_json::from_str(&db.get_doc(DELIVERY_DOC).unwrap()).unwrap();
        let mut ids: Vec<_> = list.iter().map(|d| d.id.parse::<usize>().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(ids, (8..16).collect::<Vec<_>>());
    }

    #[test]
    fn malformed_queue_does_not_lose_existing_data() {
        let db = crate::db::temp("delivery-invalid");
        db.put_doc(DELIVERY_DOC, "bad data");
        assert!(enqueue(&db, &[delivery(1)]).is_err());
        assert!(acknowledge(&db, "1").is_err());
        assert_eq!(db.get_doc(DELIVERY_DOC).as_deref(), Some("bad data"));
    }
}
