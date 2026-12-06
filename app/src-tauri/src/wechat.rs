//! Built-in personal WeChat connection via Tencent's WeChat iLink Bot API
//! (`https://ilinkai.weixin.qq.com`).
//!
//! Zero server, zero public IP, zero VPN:
//! - Users scan a QR code right inside Fairy (`wechat_setup`) using personal WeChat.
//! - The `bot_token` is stored exclusively in the OS keychain (never in config/DB).
//! - A background tokio task long-polls `/ilink/bot/getupdates` (~35s), accepting
//!   messages ONLY from the bound `ilink_user_id`, and forwards them to Fairy's main
//!   conversation.
//! - Fairy's replies, task completion reports, reminders, and approval prompts are
//!   pushed back to WeChat via `/ilink/bot/sendmessage` using the latest `context_token`.

use crate::db::Db;
use crate::{fairy, App};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
const KEYRING_SERVICE: &str = "com.rikka.agent.wechat";
const STATE_DOC: &str = "wechat_state";
const CHANNEL_VERSION: &str = "1.0.0";
const MAX_CHUNK_CHARS: usize = 1800;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WechatState {
    pub connected: bool,
    pub bot_id: String,
    pub user_id: String,
    pub base_url: String,
    pub updates_buf: String,
    pub context_token: String,
}

pub struct Wechat {
    db: Arc<Db>,
    state: Mutex<WechatState>,
    client: reqwest::Client,
    stop_tx: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    seen_ids: Mutex<VecDeque<String>>,
}

impl Wechat {
    pub fn new(db: Arc<Db>) -> Self {
        let saved: WechatState = db
            .get_doc(STATE_DOC)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Bypass system HTTP proxy for weixin.qq.com (local Clash/Shadowrocket proxies
        // frequently return 502 on direct domestic Tencent endpoints).
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(48))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            db,
            state: Mutex::new(saved),
            client,
            stop_tx: Mutex::new(None),
            seen_ids: Mutex::new(VecDeque::with_capacity(128)),
        }
    }

    pub fn snapshot(&self) -> WechatState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_connected(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.connected && !s.bot_id.is_empty() && !s.user_id.is_empty()
    }

    fn save_state(&self, s: &WechatState) {
        if let Ok(json) = serde_json::to_string(s) {
            self.db.put_doc(STATE_DOC, &json);
        }
    }

    fn mark_seen(&self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        let mut seen = self.seen_ids.lock().unwrap();
        if seen.iter().any(|x| x == id) {
            return false;
        }
        if seen.len() >= 128 {
            seen.pop_front();
        }
        seen.push_back(id.to_string());
        true
    }
}

fn save_token(bot_id: &str, token: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, bot_id).map_err(|e| format!("无法访问系统钥匙串：{e}"))?;
    entry.set_password(token).map_err(|e| format!("保存微信凭据失败：{e}"))
}

fn load_token(bot_id: &str) -> Option<String> {
    if bot_id.is_empty() {
        return None;
    }
    keyring::Entry::new(KEYRING_SERVICE, bot_id).ok()?.get_password().ok().filter(|s| !s.is_empty())
}

fn delete_token(bot_id: &str) {
    if !bot_id.is_empty() {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, bot_id) {
            let _ = entry.delete_credential();
        }
    }
}

fn random_wechat_uin() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() ^ (d.as_secs() as u32))
        .unwrap_or(0x1357_9bdf);
    B64.encode(nanos.to_string().as_bytes())
}

fn base_url_or_default(s: &str) -> String {
    let trimmed = s.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        DEFAULT_BASE_URL.to_string()
    }
}

/// Start background WeChat poller on app startup if already connected.
pub fn start(app: &AppHandle) {
    let st = app.state::<App>();
    let snap = st.wechat.snapshot();
    if snap.connected && load_token(&snap.bot_id).is_some() {
        spawn_poller(app);
    }
}

fn stop_poller(w: &Wechat) {
    if let Some(tx) = w.stop_tx.lock().unwrap().take() {
        let _ = tx.send(true);
    }
}

fn spawn_poller(app: &AppHandle) {
    let st = app.state::<App>();
    stop_poller(&st.wechat);
    let (tx, rx) = tokio::sync::watch::channel(false);
    *st.wechat.stop_tx.lock().unwrap() = Some(tx);
    let handle = app.clone();
    tauri::async_runtime::spawn(poll_loop(handle, rx));
}

async fn poll_loop(app: AppHandle, mut stop_rx: tokio::sync::watch::Receiver<bool>) {
    log!("wechat: background poller started");
    let mut backoff = Duration::from_secs(2);
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let st = app.state::<App>();
        let snap = st.wechat.snapshot();
        if !snap.connected || snap.bot_id.is_empty() {
            break;
        }
        let Some(token) = load_token(&snap.bot_id) else {
            log!("wechat: missing keychain token for {}, stopping poller", snap.bot_id);
            break;
        };
        let url = format!("{}/ilink/bot/getupdates", base_url_or_default(&snap.base_url));
        let body = json!({
            "get_updates_buf": snap.updates_buf,
            "base_info": { "channel_version": CHANNEL_VERSION }
        });
        let req = st
            .wechat
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", random_wechat_uin())
            .json(&body)
            .send();

        let resp = match futures_util::future::select(Box::pin(req), Box::pin(stop_rx.changed())).await {
            futures_util::future::Either::Left((r, _)) => r,
            futures_util::future::Either::Right(_) => break,
        };

        match resp {
            Ok(r) if r.status().is_success() => {
                backoff = Duration::from_secs(2);
                match r.json::<Value>().await {
                    Ok(v) => handle_updates(&app, &v),
                    Err(e) => crate::log!("wechat: getupdates parse error: {e}"),
                }
            }
            Ok(r) => {
                let status = r.status();
                crate::log!("wechat: getupdates HTTP {status}, retrying in {}s", backoff.as_secs());
                if matches!(
                    futures_util::future::select(Box::pin(tokio::time::sleep(backoff)), Box::pin(stop_rx.changed())).await,
                    futures_util::future::Either::Right(_)
                ) {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
            Err(e) => {
                // Normal long-poll timeout: immediately re-poll.
                if !e.is_timeout() {
                    crate::log!("wechat: getupdates network error: {e}");
                    if matches!(
                        futures_util::future::select(Box::pin(tokio::time::sleep(backoff)), Box::pin(stop_rx.changed())).await,
                        futures_util::future::Either::Right(_)
                    ) {
                        break;
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
        }
    }
    log!("wechat: background poller stopped");
}

fn handle_updates(app: &AppHandle, v: &Value) {
    let st = app.state::<App>();
    // Persist sync cursor if returned.
    if let Some(buf) = v["get_updates_buf"].as_str().filter(|s| !s.is_empty()) {
        let mut s = st.wechat.state.lock().unwrap();
        if s.updates_buf != buf {
            s.updates_buf = buf.to_string();
            st.wechat.save_state(&s);
        }
    }
    let Some(msgs) = v["msgs"].as_array() else { return };
    let bound_user = st.wechat.snapshot().user_id;
    for msg in msgs {
        // Only accept inbound messages from the bound personal WeChat user (message_type 2 = bot outbound).
        if msg["message_type"].as_i64() == Some(2) {
            continue;
        }
        let from = msg["from_user_id"].as_str().unwrap_or_default();
        if from.is_empty() || (!bound_user.is_empty() && from != bound_user) {
            continue;
        }
        let dedup_id = msg["message_id"]
            .as_str()
            .or_else(|| msg["client_id"].as_str())
            .map(str::to_owned)
            .or_else(|| msg["message_id"].as_i64().map(|n| n.to_string()))
            .unwrap_or_default();
        if !st.wechat.mark_seen(&dedup_id) {
            continue;
        }
        if let Some(ctx) = msg["context_token"].as_str().filter(|s| !s.is_empty()) {
            let mut s = st.wechat.state.lock().unwrap();
            s.context_token = ctx.to_string();
            if s.user_id.is_empty() {
                s.user_id = from.to_string();
            }
            st.wechat.save_state(&s);
        }
        let text = extract_text(msg);
        if text.is_empty() {
            continue;
        }
        log!("wechat: inbound message ({} chars)", text.chars().count());
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            fairy::turn(handle, fairy::Input::User(text), None).await;
        });
    }
}

fn extract_text(msg: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(items) = msg["item_list"].as_array() {
        for item in items {
            if let Some(t) = item["text_item"]["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(t.to_string());
            }
        }
    }
    if parts.is_empty() {
        if let Some(t) = msg["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(t.to_string());
        }
    }
    parts.join("\n")
}

/// Push a Fairy reply / notification back to the bound WeChat user (best-effort, non-blocking).
pub fn push_reply(app: &AppHandle, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let st = app.state::<App>();
    let snap = st.wechat.snapshot();
    if !snap.connected || snap.bot_id.is_empty() || snap.user_id.is_empty() || snap.context_token.is_empty() {
        return;
    }
    let Some(token) = load_token(&snap.bot_id) else { return };
    let client = st.wechat.client.clone();
    let payload_text = trimmed.to_string();
    tauri::async_runtime::spawn(async move {
        let url = format!("{}/ilink/bot/sendmessage", base_url_or_default(&snap.base_url));
        for chunk in chunk_text(&payload_text, MAX_CHUNK_CHARS) {
            let client_id = format!(
                "fairy-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let body = json!({
                "base_info": { "channel_version": CHANNEL_VERSION },
                "msg": {
                    "from_user_id": "",
                    "to_user_id": snap.user_id,
                    "client_id": client_id,
                    "message_type": 2,
                    "message_state": 2,
                    "context_token": snap.context_token,
                    "item_list": [{
                        "type": 1,
                        "text_item": { "text": chunk }
                    }]
                }
            });
            match client
                .post(&url)
                .header("Authorization", format!("Bearer {token}"))
                .header("AuthorizationType", "ilink_bot_token")
                .header("X-WECHAT-UIN", random_wechat_uin())
                .json(&body)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => log!("wechat: sendmessage HTTP {}", r.status()),
                Err(e) => log!("wechat: sendmessage failed: {e}"),
            }
        }
    });
}

fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + max_chars).min(chars.len());
        out.push(chars[start..end].iter().collect());
        start = end;
    }
    out
}

/// Tools exposed to Fairy for setting up / disconnecting WeChat.
pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "wechat_setup",
            "description": "当用户想连接个人微信、在手机微信上和 Fairy 对话或派活时调用：会在对话里弹出微信扫码绑定卡片，用户用手机微信扫一扫确认即可完成绑定。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "wechat_disconnect",
            "description": "断开已连接的个人微信并清除本地保存的微信凭据。",
            "parameters": {"type": "object", "properties": {}}
        }}),
    ]
}

pub fn run_tool(app: &AppHandle, name: &str) -> String {
    let st = app.state::<App>();
    match name {
        "wechat_setup" => {
            if st.wechat.is_connected() {
                "微信已经连好了，卡片也会显示当前状态，你可以在卡片里断开或重新扫码绑定。".into()
            } else {
                "已弹出微信扫码绑定卡片，用手机个人微信扫一扫并点确认就能连上，之后可以直接在微信里给我发消息派活。".into()
            }
        }
        "wechat_disconnect" => {
            disconnect_inner(app);
            "已断开个人微信连接并清除了本地凭据。".into()
        }
        _ => "未知微信工具。".into(),
    }
}

fn disconnect_inner(app: &AppHandle) {
    let st = app.state::<App>();
    stop_poller(&st.wechat);
    let old_bot = {
        let mut s = st.wechat.state.lock().unwrap();
        let id = s.bot_id.clone();
        *s = WechatState::default();
        st.wechat.save_state(&s);
        id
    };
    delete_token(&old_bot);
    log!("wechat: disconnected");
}

// ---- Tauri commands for the QR setup card ----

#[tauri::command]
pub fn wechat_status(app: AppHandle) -> Value {
    let s = app.state::<App>().wechat.snapshot();
    json!({
        "connected": s.connected && load_token(&s.bot_id).is_some(),
        "botId": s.bot_id,
        "userId": s.user_id,
    })
}

#[tauri::command]
pub async fn wechat_qr_start(app: AppHandle) -> Result<Value, String> {
    let client = app.state::<App>().wechat.client.clone();
    let url = format!("{DEFAULT_BASE_URL}/ilink/bot/get_bot_qrcode?bot_type=3");
    let resp = client
        .get(&url)
        .header("iLink-App-ClientVersion", "1")
        .send()
        .await
        .map_err(|e| format!("获取微信登录二维码失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("微信接口返回异常状态：{}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("解析二维码响应失败：{e}"))?;
    let qrcode = v["qrcode"].as_str().ok_or("未返回二维码编号")?.to_string();
    let content = v["qrcode_img_content"].as_str().ok_or("未返回二维码内容")?.to_string();
    Ok(json!({ "qrcode": qrcode, "qrContent": content }))
}

#[tauri::command]
pub async fn wechat_qr_poll(app: AppHandle, qrcode: String) -> Result<Value, String> {
    let client = app.state::<App>().wechat.client.clone();
    let url = format!("{DEFAULT_BASE_URL}/ilink/bot/get_qrcode_status?qrcode={qrcode}");
    let resp = client
        .get(&url)
        .header("iLink-App-ClientVersion", "1")
        .send()
        .await
        .map_err(|e| format!("查询扫码状态失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("查询扫码状态异常：{}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("解析扫码状态失败：{e}"))?;
    let status = v["status"].as_str().unwrap_or("wait").to_string();
    if status == "confirmed" {
        let token = v["bot_token"]
            .as_str()
            .or_else(|| v["ilink_bot_token"].as_str())
            .ok_or("微信确认成功但未返回 bot_token")?;
        let bot_id = v["ilink_bot_id"].as_str().unwrap_or("default-bot").to_string();
        let user_id = v["ilink_user_id"].as_str().unwrap_or_default().to_string();
        let base_url = base_url_or_default(v["baseurl"].as_str().unwrap_or(DEFAULT_BASE_URL));

        save_token(&bot_id, token)?;
        {
            let st = app.state::<App>();
            let mut s = st.wechat.state.lock().unwrap();
            *s = WechatState {
                connected: true,
                bot_id: bot_id.clone(),
                user_id: user_id.clone(),
                base_url,
                updates_buf: String::new(),
                context_token: String::new(),
            };
            st.wechat.save_state(&s);
        }
        spawn_poller(&app);
        log!("wechat: connected bot_id={bot_id} user_id={user_id}");
        return Ok(json!({ "status": "confirmed", "botId": bot_id, "userId": user_id }));
    }
    Ok(json!({ "status": status }))
}

#[tauri::command]
pub fn wechat_disconnect_cmd(app: AppHandle) {
    disconnect_inner(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_text_reads_item_list_and_ignores_empty() {
        let msg = json!({
            "item_list": [
                { "type": 1, "text_item": { "text": "  帮我查下今天的邮件  " } },
                { "type": 2 },
                { "type": 1, "text_item": { "text": "谢谢" } }
            ]
        });
        assert_eq!(extract_text(&msg), "帮我查下今天的邮件\n谢谢");
    }

    #[test]
    fn chunk_text_splits_long_unicode_safely() {
        let s = "你好世界".repeat(600); // 2400 chars
        let chunks = chunk_text(&s, 1800);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chars().count(), 1800);
        assert_eq!(chunks[1].chars().count(), 600);
        assert_eq!(chunks.concat(), s);
    }
}
