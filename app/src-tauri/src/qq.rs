//! The user's own official QQ bot (QQ 机器人开放平台, https://q.qq.com) as a way to talk
//! to Fairy from QQ, like the personal WeChat connection.
//!
//! - The user creates a bot and gives Fairy its AppID and AppSecret (a form in the chat);
//!   the secret is kept in the OS keychain, never in config or the database.
//! - No public IP: events arrive over the bot WebSocket gateway (Hello → Identify or
//!   Resume → Dispatch, heartbeats at the interval Hello gives).
//! - Private chat (C2C) only, and only from one QQ user: the first to send the pairing
//!   code shown in the form. Everyone else is told the bot is private.
//! - Replies are passive while they can be (msg_id of the user's last message, up to 4
//!   per message within 60 minutes), active after that.

use crate::db::Db;
use crate::{fairy, App};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio_tungstenite::tungstenite::Message;

const API: &str = "https://api.bot.qq.com";
const KEYRING_SERVICE: &str = "com.rikka.agent.qq";
const STATE_DOC: &str = "qq_state";
/// GROUP_AND_C2C_EVENT: private chat and group @ messages, friend add/remove.
const INTENTS: u64 = 1 << 25;
const MAX_CHUNK_CHARS: usize = 1800;
const MAX_INBOUND_BYTES: usize = 25 * 1024 * 1024;
/// Passive replies: within 60 minutes of the user's message, at most 4 per message.
const PASSIVE_WINDOW: Duration = Duration::from_secs(58 * 60);
const PASSIVE_MAX: u32 = 4;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QqState {
    pub enabled: bool,
    pub app_id: String,
    /// The one QQ user Fairy answers (their openid for this bot); empty until paired.
    pub user_openid: String,
}

/// The user's latest message: what a passive reply points at.
struct ReplyTo {
    msg_id: String,
    at: Instant,
    seq: u32,
}

pub struct Qq {
    db: Arc<Db>,
    state: Mutex<QqState>,
    client: reqwest::Client,
    stop_tx: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    token: Mutex<Option<(String, Instant)>>,
    reply_to: Mutex<Option<ReplyTo>>,
    seen: Mutex<VecDeque<String>>,
    pair_code: Mutex<String>,
    online: AtomicBool,
}

impl Qq {
    pub fn new(db: Arc<Db>) -> Self {
        let saved: QqState = db.get_doc(STATE_DOC).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        // Tencent endpoints are domestic: a local proxy only gets in the way.
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            db,
            state: Mutex::new(saved),
            client,
            stop_tx: Mutex::new(None),
            token: Mutex::new(None),
            reply_to: Mutex::new(None),
            seen: Mutex::new(VecDeque::with_capacity(128)),
            pair_code: Mutex::new(String::new()),
            online: AtomicBool::new(false),
        }
    }

    fn snapshot(&self) -> QqState {
        self.state.lock().unwrap().clone()
    }

    fn save(&self, s: &QqState) {
        if let Ok(json) = serde_json::to_string(s) {
            self.db.put_doc(STATE_DOC, &json);
        }
    }

    fn mark_seen(&self, id: &str) -> bool {
        let mut seen = self.seen.lock().unwrap();
        if seen.iter().any(|x| x == id) {
            return false;
        }
        if seen.len() >= 128 {
            seen.pop_front();
        }
        seen.push_back(id.to_string());
        true
    }

    /// Fairy answers someone over QQ.
    pub fn is_ready(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.enabled && !s.user_openid.is_empty()
    }

    /// The access token, fetched again a minute before it expires.
    async fn access_token(&self) -> Result<String, String> {
        if let Some((token, until)) = self.token.lock().unwrap().clone() {
            if until > Instant::now() + Duration::from_secs(60) {
                return Ok(token);
            }
        }
        let app_id = self.snapshot().app_id;
        let secret = load_secret(&app_id).ok_or("找不到本地保存的 QQ 机器人 AppSecret，请重新填写。")?;
        let (token, ttl) = fetch_token(&self.client, &app_id, &secret).await?;
        *self.token.lock().unwrap() = Some((token.clone(), Instant::now() + ttl));
        Ok(token)
    }
}

fn save_secret(app_id: &str, secret: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, app_id).map_err(|e| format!("无法访问系统钥匙串：{e}"))?;
    entry.set_password(secret).map_err(|e| format!("保存 QQ 机器人凭据失败：{e}"))
}

fn load_secret(app_id: &str) -> Option<String> {
    if app_id.is_empty() {
        return None;
    }
    keyring::Entry::new(KEYRING_SERVICE, app_id).ok()?.get_password().ok().filter(|s| !s.is_empty())
}

fn delete_secret(app_id: &str) {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, app_id) {
        let _ = entry.delete_credential();
    }
}

async fn fetch_token(client: &reqwest::Client, app_id: &str, secret: &str) -> Result<(String, Duration), String> {
    let resp = client
        .post(format!("{API}/app/getAppAccessToken"))
        .json(&json!({"appId": app_id, "clientSecret": secret}))
        .send()
        .await
        .map_err(|e| format!("连接 QQ 开放平台失败：{e}"))?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| format!("QQ 开放平台返回了无法解析的内容（HTTP {status}）：{e}"))?;
    let Some(token) = v["access_token"].as_str().filter(|t| !t.is_empty()) else {
        let why = v["message"].as_str().or_else(|| v["msg"].as_str()).unwrap_or("未返回 access_token");
        return Err(format!("AppID 或 AppSecret 不对：{why}（HTTP {status}）"));
    };
    // expires_in comes as a string in the docs' example, a number elsewhere.
    let ttl = v["expires_in"].as_u64().or_else(|| v["expires_in"].as_str().and_then(|s| s.parse().ok())).unwrap_or(7200);
    Ok((token.to_string(), Duration::from_secs(ttl)))
}

fn inbox_dir(app: &AppHandle) -> PathBuf {
    let dir = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir()).join("qq-inbox");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn new_pair_code() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:06}", (n ^ (n >> 17) ^ u128::from(std::process::id())) % 1_000_000)
}

// ---- connection --------------------------------------------------------------

pub fn start(app: &AppHandle) {
    let st = app.state::<App>();
    let s = st.qq.snapshot();
    if s.enabled && load_secret(&s.app_id).is_some() {
        if s.user_openid.is_empty() {
            *st.qq.pair_code.lock().unwrap() = new_pair_code();
        }
        spawn(app);
    }
}

fn stop(q: &Qq) {
    if let Some(tx) = q.stop_tx.lock().unwrap().take() {
        let _ = tx.send(true);
    }
    q.online.store(false, Ordering::SeqCst);
}

fn spawn(app: &AppHandle) {
    let st = app.state::<App>();
    stop(&st.qq);
    let (tx, rx) = tokio::sync::watch::channel(false);
    *st.qq.stop_tx.lock().unwrap() = Some(tx);
    tauri::async_runtime::spawn(run(app.clone(), rx));
}

fn set_online(app: &AppHandle, online: bool) {
    let st = app.state::<App>();
    if st.qq.online.swap(online, Ordering::SeqCst) != online {
        let _ = app.emit("qq:status", status_json(app));
    }
}

/// A gateway session to pick up again after a dropped connection.
#[derive(Default)]
struct Session {
    id: String,
    seq: Option<u64>,
}

enum Exit {
    Stopped,
    Reconnect,
}

async fn run(app: AppHandle, mut stop_rx: tokio::sync::watch::Receiver<bool>) {
    crate::log!("qq: gateway client started");
    let mut session = Session::default();
    let mut backoff = Duration::from_secs(2);
    loop {
        if *stop_rx.borrow() {
            break;
        }
        match connect_once(&app, &mut stop_rx, &mut session).await {
            Ok(Exit::Stopped) => break,
            Ok(Exit::Reconnect) => {
                backoff = Duration::from_secs(2);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => {
                set_online(&app, false);
                crate::log!("qq: gateway: {e}; retrying in {}s", backoff.as_secs());
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = stop_rx.changed() => break,
                }
                backoff = (backoff * 2).min(Duration::from_secs(300));
            }
        }
    }
    set_online(&app, false);
    crate::log!("qq: gateway client stopped");
}

async fn connect_once(
    app: &AppHandle,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    session: &mut Session,
) -> Result<Exit, String> {
    let st = app.state::<App>();
    let token = st.qq.access_token().await?;
    let auth = format!("QQBot {token}");
    let gateway: Value = st.qq.client.get(format!("{API}/gateway")).header("Authorization", &auth)
        .send().await.map_err(|e| format!("获取网关地址失败：{e}"))?
        .json().await.map_err(|e| format!("网关地址解析失败：{e}"))?;
    let url = gateway["url"].as_str().ok_or_else(|| format!("没有拿到网关地址：{gateway}"))?.to_string();
    let (mut ws, _) = tokio_tungstenite::connect_async(url.as_str()).await.map_err(|e| format!("连接网关失败：{e}"))?;

    // Hello carries the heartbeat interval.
    let hello = next_payload(&mut ws).await?;
    if hello["op"].as_u64() != Some(10) {
        return Err(format!("网关没有先发 Hello：{hello}"));
    }
    let interval = Duration::from_millis(hello["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250).max(5_000));

    let login = match (&session.id, session.seq) {
        (id, Some(seq)) if !id.is_empty() => json!({"op": 6, "d": {"token": auth, "session_id": id, "seq": seq}}),
        _ => json!({"op": 2, "d": {"token": auth, "intents": INTENTS, "shard": [0, 1], "properties": {}}}),
    };
    ws.send(Message::Text(login.to_string())).await.map_err(|e| format!("登录网关失败：{e}"))?;

    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                let _ = ws.close(None).await;
                return Ok(Exit::Stopped);
            }
            _ = beat.tick() => {
                let d = session.seq.map_or(Value::Null, Value::from);
                ws.send(Message::Text(json!({"op": 1, "d": d}).to_string())).await.map_err(|e| format!("心跳发送失败：{e}"))?;
            }
            frame = ws.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(c))) => return Err(format!("网关关闭了连接：{c:?}")),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(format!("网关连接出错：{e}")),
                    None => return Err("网关连接断开".into()),
                };
                let Ok(p) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(s) = p["s"].as_u64() {
                    session.seq = Some(s);
                }
                match p["op"].as_u64() {
                    Some(0) => match p["t"].as_str().unwrap_or_default() {
                        "READY" => {
                            session.id = p["d"]["session_id"].as_str().unwrap_or_default().to_string();
                            let name = p["d"]["user"]["username"].as_str().unwrap_or_default();
                            crate::log!("qq: gateway ready as {name}");
                            set_online(app, true);
                        }
                        "RESUMED" => {
                            crate::log!("qq: gateway session resumed");
                            set_online(app, true);
                        }
                        "C2C_MESSAGE_CREATE" => {
                            let (handle, d) = (app.clone(), p["d"].clone());
                            tauri::async_runtime::spawn(async move { on_private_message(handle, d).await });
                        }
                        _ => {}
                    },
                    Some(7) => return Ok(Exit::Reconnect),
                    Some(9) => {
                        // The session cannot be resumed (or Identify was refused): start over.
                        crate::log!("qq: gateway invalid session: {text}");
                        *session = Session::default();
                        return Err("网关拒绝了会话，重新登录".into());
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn next_payload<S>(ws: &mut S) -> Result<Value, String>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(20), ws.next()).await {
            Err(_) => return Err("网关 20 秒没有回应".into()),
            Ok(Some(Ok(Message::Text(t)))) => return serde_json::from_str(&t).map_err(|e| format!("网关消息解析失败：{e}")),
            Ok(Some(Ok(Message::Close(c)))) => return Err(format!("网关关闭了连接：{c:?}")),
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(e))) => return Err(format!("网关连接出错：{e}")),
            Ok(None) => return Err("网关连接断开".into()),
        }
    }
}

// ---- inbound -----------------------------------------------------------------

async fn on_private_message(app: AppHandle, d: Value) {
    let st = app.state::<App>();
    let msg_id = d["id"].as_str().unwrap_or_default().to_string();
    let from = d["author"]["user_openid"].as_str().unwrap_or_default().to_string();
    if msg_id.is_empty() || from.is_empty() || !st.qq.mark_seen(&msg_id) {
        return;
    }
    let content = d["content"].as_str().unwrap_or_default().trim().to_string();
    let bound = st.qq.snapshot().user_openid;
    if bound.is_empty() {
        let code = st.qq.pair_code.lock().unwrap().clone();
        let answer = if !code.is_empty() && content.contains(&code) {
            {
                let mut s = st.qq.state.lock().unwrap();
                s.user_openid = from.clone();
                st.qq.save(&s);
            }
            st.qq.pair_code.lock().unwrap().clear();
            let _ = app.emit("qq:status", status_json(&app));
            crate::log!("qq: paired with a QQ user");
            "绑定好了。之后在这里给我发消息就行，任务做完和提醒也会发到这里。"
        } else {
            "这个机器人还没绑定。请在 Fairy 的 QQ 连接卡片里找到 6 位配对码，发给我完成绑定。"
        };
        let _ = send_text(&app, &from, answer, Some((&msg_id, 1))).await;
        return;
    }
    if from != bound {
        crate::log!("qq: ignored a message from someone other than the paired user");
        let _ = send_text(&app, &from, "这是别人的私人助理，不回复其他人的消息。", Some((&msg_id, 1))).await;
        return;
    }
    *st.qq.reply_to.lock().unwrap() = Some(ReplyTo { msg_id, at: Instant::now(), seq: 0 });

    let mut parts = Vec::new();
    if !content.is_empty() {
        parts.push(content);
    }
    let mut images = Vec::new();
    let dir = inbox_dir(&app);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    for (i, a) in d["attachments"].as_array().into_iter().flatten().enumerate() {
        let kind = a["content_type"].as_str().unwrap_or_default().to_lowercase();
        if let Some(said) = a["asr_refer_text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            parts.push(format!("[QQ 语音] {said}"));
            continue;
        }
        let name = crate::wechat::sanitize_filename(a["filename"].as_str().unwrap_or("attachment.bin"));
        let Some(url) = a["url"].as_str().filter(|u| !u.is_empty()) else { continue };
        let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
        match download(&st.qq.client, &url).await {
            Ok(bytes) => {
                let path = dir.join(format!("qq-{stamp}-{i}-{name}"));
                let saved = std::fs::write(&path, &bytes).is_ok();
                if kind.starts_with("image") {
                    if let Some(data_url) = crate::wechat::encode_image_for_llm(&bytes) {
                        images.push(data_url);
                    }
                    parts.push(format!("[用户发来一张 QQ 图片{}]", if saved { format!("，已保存到 {}", path.display()) } else { String::new() }));
                } else if kind.starts_with("voice") {
                    parts.push("[用户发来一条 QQ 语音，没有文字转写]".into());
                } else if saved {
                    parts.push(format!("[用户发来 QQ 文件「{name}」（{}），已保存到 {}]", crate::wechat::format_size(bytes.len()), path.display()));
                }
            }
            Err(e) => {
                crate::log!("qq: attachment download failed: {e}");
                parts.push(format!("[用户发来一个 QQ 附件「{name}」，但下载失败：{e}]"));
            }
        }
    }
    let text = parts.join("\n").trim().to_string();
    if text.is_empty() && images.is_empty() {
        return;
    }
    if images.is_empty() && crate::wechat::try_handle_remote_control(&app, &text) {
        return;
    }
    let prompt = if text.is_empty() { "请看看我发的这张 QQ 图片。".to_string() } else { text };
    crate::log!("qq: inbound message ({} chars, {} images)", prompt.chars().count(), images.len());
    if !images.is_empty() {
        *st.fairy.next_images.lock().unwrap() = images;
    }
    fairy::turn(app, fairy::Input::User(prompt), None).await;
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if resp.content_length().is_some_and(|n| n as usize > MAX_INBOUND_BYTES) {
        return Err("文件太大".into());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_INBOUND_BYTES {
        return Err("文件太大".into());
    }
    Ok(bytes.to_vec())
}

// ---- outbound ----------------------------------------------------------------

/// Send Fairy's words to the paired QQ user, if there is one.
pub fn push_reply(app: &AppHandle, text: &str) {
    let text = text.trim();
    let st = app.state::<App>();
    if text.is_empty() || !st.qq.is_ready() {
        return;
    }
    let (app, text) = (app.clone(), text.to_string());
    tauri::async_runtime::spawn(async move {
        let to = app.state::<App>().qq.snapshot().user_openid;
        if let Err(e) = send_text(&app, &to, &text, None).await {
            crate::log!("qq: send failed: {e}");
        }
    });
}

/// `passive`: reply to this message with this seq; otherwise the user's latest message
/// while that still allows a passive reply, else an active message.
async fn send_text(app: &AppHandle, to: &str, text: &str, passive: Option<(&str, u32)>) -> Result<(), String> {
    let st = app.state::<App>();
    let token = st.qq.access_token().await?;
    for chunk in crate::wechat::chunk_text(text, MAX_CHUNK_CHARS) {
        let mut body = json!({"content": chunk, "msg_type": 0});
        let reply = match passive {
            Some((id, seq)) => Some((id.to_string(), seq)),
            None => {
                let mut r = st.qq.reply_to.lock().unwrap();
                match r.as_mut() {
                    Some(r) if r.at.elapsed() < PASSIVE_WINDOW && r.seq < PASSIVE_MAX => {
                        r.seq += 1;
                        Some((r.msg_id.clone(), r.seq))
                    }
                    _ => None,
                }
            }
        };
        if let Some((id, seq)) = reply {
            body["msg_id"] = json!(id);
            body["msg_seq"] = json!(seq);
        }
        let resp = st.qq.client
            .post(format!("{API}/v2/users/{to}/messages"))
            .header("Authorization", format!("QQBot {token}"))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("发送 QQ 消息失败：{e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let why = resp.text().await.unwrap_or_default();
            return Err(format!("QQ 发送接口返回 HTTP {status}：{}", why.chars().take(300).collect::<String>()));
        }
    }
    Ok(())
}

// ---- setup -------------------------------------------------------------------

fn status_json(app: &AppHandle) -> Value {
    let st = app.state::<App>();
    let s = st.qq.snapshot();
    let connected = s.enabled && load_secret(&s.app_id).is_some();
    json!({
        "connected": connected,
        "online": connected && st.qq.online.load(Ordering::SeqCst),
        "appId": s.app_id,
        "paired": !s.user_openid.is_empty(),
        "pairCode": if s.user_openid.is_empty() { st.qq.pair_code.lock().unwrap().clone() } else { String::new() },
    })
}

#[tauri::command]
pub fn qq_status(app: AppHandle) -> Value {
    status_json(&app)
}

#[tauri::command]
pub async fn qq_connect(app: AppHandle, app_id: String, secret: String) -> Result<Value, String> {
    let (app_id, secret) = (app_id.trim().to_string(), secret.trim().to_string());
    if app_id.is_empty() || secret.is_empty() {
        return Err("AppID 和 AppSecret 都要填。".into());
    }
    let st = app.state::<App>();
    // Check the pair before keeping anything.
    let (token, ttl) = fetch_token(&st.qq.client, &app_id, &secret).await?;
    save_secret(&app_id, &secret)?;
    {
        let mut s = st.qq.state.lock().unwrap();
        let same_bot = s.app_id == app_id;
        if !same_bot && !s.app_id.is_empty() {
            delete_secret(&s.app_id);
        }
        *s = QqState { enabled: true, user_openid: if same_bot { s.user_openid.clone() } else { String::new() }, app_id };
        st.qq.save(&s);
        if s.user_openid.is_empty() {
            *st.qq.pair_code.lock().unwrap() = new_pair_code();
        }
    }
    *st.qq.token.lock().unwrap() = Some((token, Instant::now() + ttl));
    spawn(&app);
    let status = status_json(&app);
    let _ = app.emit("qq:status", &status);
    crate::log!("qq: connected");
    Ok(status)
}

fn disconnect(app: &AppHandle) {
    let st = app.state::<App>();
    stop(&st.qq);
    let old = {
        let mut s = st.qq.state.lock().unwrap();
        let id = s.app_id.clone();
        *s = QqState::default();
        st.qq.save(&s);
        id
    };
    if !old.is_empty() {
        delete_secret(&old);
    }
    *st.qq.token.lock().unwrap() = None;
    *st.qq.reply_to.lock().unwrap() = None;
    st.qq.pair_code.lock().unwrap().clear();
    let _ = app.emit("qq:status", status_json(app));
    crate::log!("qq: disconnected");
}

#[tauri::command]
pub fn qq_disconnect_cmd(app: AppHandle) {
    disconnect(&app);
}

/// Pair again: forget the paired QQ user and show a new code.
#[tauri::command]
pub fn qq_repair(app: AppHandle) -> Value {
    let st = app.state::<App>();
    {
        let mut s = st.qq.state.lock().unwrap();
        s.user_openid.clear();
        st.qq.save(&s);
    }
    *st.qq.reply_to.lock().unwrap() = None;
    *st.qq.pair_code.lock().unwrap() = new_pair_code();
    let status = status_json(&app);
    let _ = app.emit("qq:status", &status);
    status
}

pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "qq_setup",
            "description": "用户想用 QQ 和 Fairy 对话、派活时调用：在对话里弹出 QQ 机器人连接卡片。用户需要先在 QQ 机器人开放平台（q.qq.com）建一个自己的机器人，在卡片里填 AppID 和 AppSecret，再把卡片上的配对码用 QQ 私聊发给机器人。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "qq_disconnect",
            "description": "断开 QQ 机器人连接，并清除本地保存的 AppSecret。",
            "parameters": {"type": "object", "properties": {}}
        }}),
    ]
}

pub fn run_tool(app: &AppHandle, name: &str) -> String {
    match name {
        "qq_setup" => {
            let st = app.state::<App>();
            if st.qq.is_ready() {
                "QQ 已经连好了，卡片上显示着当前状态，可以在卡片里断开或重新配对。".into()
            } else {
                "已弹出 QQ 连接卡片。需要先在 q.qq.com 建一个机器人，把 AppID 和 AppSecret 填进卡片，再用 QQ 私聊把卡片上的配对码发给机器人。".into()
            }
        }
        "qq_disconnect" => {
            disconnect(app);
            "已断开 QQ 机器人，并清除了本地保存的 AppSecret。".into()
        }
        _ => "未知 QQ 工具。".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_codes_are_six_digits() {
        let code = new_pair_code();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }
}
