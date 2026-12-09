//! Built-in personal WeChat connection via Tencent's WeChat iLink Bot API
//! (`https://ilinkai.weixin.qq.com`).
//!
//! Zero server, zero public IP, zero VPN:
//! - Users scan a QR code right inside Fairy (`wechat_setup`) using personal WeChat.
//! - The `bot_token` is stored exclusively in the OS keychain (never in config/DB).
//! - A background tokio task long-polls `/ilink/bot/getupdates` (~35s), accepting
//!   messages ONLY from the bound `ilink_user_id`.
//! - Supports full-modality inbound messages (text, voice transcription, images,
//!   files, videos, quoted replies) downloaded & AES-128-ECB decrypted from Tencent CDN.
//! - Supports remote approval/handoff fast-path directly from WeChat replies
//!   (task sandbox approvals, Computer Use consent, ActionApproval refusal, CDP `wait_for_user` resume).
//! - Supports outbound text + image/file sending (`wechat_send_file`) via `/ilink/bot/getuploadurl`
//!   + CDN upload + `/ilink/bot/sendmessage`.

use crate::db::Db;
use crate::{computer, fairy, App};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
const DEFAULT_CDN_BASE: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
const KEYRING_SERVICE: &str = "com.rikka.agent.wechat";
const STATE_DOC: &str = "wechat_state";
const CHANNEL_VERSION: &str = "1.0.0";
const MAX_CHUNK_CHARS: usize = 1800;
const MAX_INBOUND_MEDIA_BYTES: usize = 25 * 1024 * 1024;
const MAX_OUTBOUND_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_OUTBOUND_FILE_BYTES: usize = 20 * 1024 * 1024;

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

    fn outbound_session(&self) -> Result<(WechatState, String), String> {
        let snap = self.snapshot();
        if !snap.connected || snap.bot_id.is_empty() || snap.user_id.is_empty() {
            return Err("个人微信尚未连接，请先扫码绑定。".into());
        }
        if snap.context_token.is_empty() {
            return Err("请先在微信里给 Fairy 发一句消息，再从 Fairy 发送内容。".into());
        }
        let token = load_token(&snap.bot_id).ok_or("找不到本地微信凭据，请重新绑定微信。")?;
        Ok((snap, token))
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

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn random_wechat_uin() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() ^ (d.as_secs() as u32))
        .unwrap_or(0x1357_9bdf);
    B64.encode(nanos.to_string().as_bytes())
}

fn pseudo_random_16_bytes() -> [u8; 16] {
    use sha2::{Digest, Sha256};
    static CTR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let c = CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut h = Sha256::new();
    h.update(now_nanos().to_le_bytes());
    h.update(c.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    let digest = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let hex_val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_val(pair[0])?;
        let lo = hex_val(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn url_encode_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn base_url_or_default(s: &str) -> String {
    let trimmed = s.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        DEFAULT_BASE_URL.to_string()
    }
}

pub(crate) fn inbox_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("wechat-inbox");
    let _ = std::fs::create_dir_all(&dir);
    dir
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
        let handle = app.clone();
        let owned_msg = msg.clone();
        tauri::async_runtime::spawn(async move {
            handle_inbound_message(handle, owned_msg).await;
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RemoteControl {
    Allow,
    AllowRest,
    Refuse,
    Resume,
}

fn parse_remote_control(text: &str) -> Option<RemoteControl> {
    let norm = text
        .trim()
        .trim_end_matches(['。', '！', '!', '.', '，', ','])
        .to_lowercase();
    match norm.as_str() {
        "允许" | "同意" | "批准" | "通过" | "好" | "好的" | "可以" | "行" | "y" | "yes" | "ok" | "approve" => {
            Some(RemoteControl::Allow)
        }
        "都同意" | "全部允许" | "以后都允许" | "后面不用问了" | "全部同意" | "allow all" | "yes all" => {
            Some(RemoteControl::AllowRest)
        }
        "拒绝" | "不同意" | "取消" | "算了" | "不许" | "不行" | "n" | "no" | "deny" | "cancel" => {
            Some(RemoteControl::Refuse)
        }
        "继续" | "完成了" | "好了" | "已登录" | "continue" | "resume" | "done" => Some(RemoteControl::Resume),
        _ => None,
    }
}

/// Fast-path remote approval/handoff handling so WeChat replies like "允许"/"拒绝"/"继续"
/// immediately unblock waiting desktop tasks without waiting for an extra LLM round-trip.
pub(crate) fn try_handle_remote_control(app: &AppHandle, text: &str) -> bool {
    let Some(cmd) = parse_remote_control(text) else {
        return false;
    };
    let st = app.state::<App>();
    if !matches!(cmd, RemoteControl::Resume) && st.workflows.checkpoint_code().is_some() {
        if st.tasks.pending_approval().is_some() {
            crate::remote::push_reply(app, "有多个操作在等待确认，请在 Fairy 里选择要处理的卡片。");
            return true;
        }
        let allow = matches!(cmd, RemoteControl::Allow | RemoteControl::AllowRest);
        if st.workflows.answer_pending_checkpoint(app, allow) {
            crate::remote::push_reply(app, if allow { "已批准工作流继续执行。" } else { "已取消工作流。" });
            return true;
        }
    }
    match cmd {
        RemoteControl::Resume => {
            if computer::resume_cdp_handoff_if_waiting(app) {
                log!("wechat: remotely resumed CDP handoff");
                crate::remote::push_reply(app, "收到，后台浏览器已继续执行。");
                return true;
            }
            false
        }
        RemoteControl::Allow | RemoteControl::AllowRest => {
            if let Some((task_id, title)) = st.tasks.pending_approval() {
                let rest = matches!(cmd, RemoteControl::AllowRest);
                if let Some(t) = st.tasks.answer_scoped(&task_id, true, rest) {
                    log!("wechat: remotely approved task {task_id} (rest={rest})");
                    let _ = app.emit("task:changed", &t);
                    if t.origin == "fairy" {
                        let _ = app.emit("main:changed", ());
                    }
                    let msg = if rest {
                        format!("已批准「{title}」继续执行，后续同类操作将自动放行。")
                    } else {
                        format!("已批准「{title}」继续执行。")
                    };
                    crate::remote::push_reply(app, &msg);
                    return true;
                }
            }
            // Note: ActionApproval confirmation ("确认 XXXX" / "同意") is handled natively inside fairy::turn.
            false
        }
        RemoteControl::Refuse => {
            if let Some((task_id, title)) = st.tasks.pending_approval() {
                if let Some(t) = st.tasks.answer_scoped(&task_id, false, false) {
                    log!("wechat: remotely refused task {task_id}");
                    let _ = app.emit("task:changed", &t);
                    if t.origin == "fairy" {
                        let _ = app.emit("main:changed", ());
                    }
                    crate::remote::push_reply(app, &format!("已拒绝「{title}」的该项操作。"));
                    return true;
                }
            }
            if fairy::try_refuse_pending_action_approval(app) {
                log!("wechat: remotely refused pending ActionApproval");
                crate::remote::push_reply(app, "已取消这项待确认的操作。");
                return true;
            }
            false
        }
    }
}

async fn handle_inbound_message(app: AppHandle, msg: Value) {
    let mut text_parts = Vec::new();
    let mut image_data_urls = Vec::new();
    let client = app.state::<App>().wechat.client.clone();
    let dir = inbox_dir(&app);
    let ts = now_nanos() / 1_000_000;

    if let Some(items) = msg["item_list"].as_array() {
        for (idx, item) in items.iter().enumerate() {
            // Quoted message context if present.
            if let Some(quote) = extract_ref_quote(item) {
                text_parts.push(format!("[引用消息：{quote}]"));
            }
            let item_type = item["type"].as_i64().unwrap_or(0);
            match item_type {
                1 => {
                    if let Some(t) = item["text_item"]["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        text_parts.push(t.to_string());
                    }
                }
                2 => {
                    let img = &item["image_item"];
                    let media = &img["media"];
                    let key_hint = img["aeskey"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| media["aes_key"].as_str());
                    match download_and_decrypt_media(&client, media, key_hint, MAX_INBOUND_MEDIA_BYTES).await {
                        Ok(bytes) => {
                            let ext = sniff_image_ext(&bytes);
                            let path = dir.join(format!("wx-{ts}-{idx}.{ext}"));
                            let _ = std::fs::write(&path, &bytes);
                            if let Some(data_url) = encode_image_for_llm(&bytes) {
                                image_data_urls.push(data_url);
                            }
                            text_parts.push(format!("[用户发来一张微信图片，已保存到 {}]", path.display()));
                        }
                        Err(e) => {
                            log!("wechat: inbound image download failed: {e}");
                            text_parts.push(format!("[用户发来一张微信图片，但下载失败：{e}]"));
                        }
                    }
                }
                3 => {
                    let voice = &item["voice_item"];
                    if let Some(t) = voice["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        text_parts.push(format!("[微信语音] {t}"));
                    } else {
                        text_parts.push("[用户发来一条微信语音，但未附带文字转写]".into());
                    }
                }
                4 => {
                    let file = &item["file_item"];
                    let raw_name = file["file_name"].as_str().unwrap_or("attachment.bin");
                    let safe_name = sanitize_filename(raw_name);
                    let media = &file["media"];
                    match download_and_decrypt_media(&client, media, media["aes_key"].as_str(), MAX_INBOUND_MEDIA_BYTES).await {
                        Ok(bytes) => {
                            let path = dir.join(format!("wx-{ts}-{idx}-{safe_name}"));
                            if let Err(e) = std::fs::write(&path, &bytes) {
                                log!("wechat: failed to save inbound file: {e}");
                                text_parts.push(format!("[用户发来微信文件「{safe_name}」，但保存失败：{e}]"));
                            } else {
                                text_parts.push(format!(
                                    "[用户发来微信文件「{safe_name}」（{}），已保存到 {}]",
                                    format_size(bytes.len()),
                                    path.display()
                                ));
                            }
                        }
                        Err(e) => {
                            log!("wechat: inbound file download failed: {e}");
                            text_parts.push(format!("[用户发来微信文件「{safe_name}」，但下载失败：{e}]"));
                        }
                    }
                }
                5 => {
                    let video = &item["video_item"];
                    let media = &video["media"];
                    match download_and_decrypt_media(&client, media, media["aes_key"].as_str(), MAX_INBOUND_MEDIA_BYTES).await {
                        Ok(bytes) => {
                            let path = dir.join(format!("wx-{ts}-{idx}.mp4"));
                            let _ = std::fs::write(&path, &bytes);
                            text_parts.push(format!(
                                "[用户发来微信视频（{}），已保存到 {}]",
                                format_size(bytes.len()),
                                path.display()
                            ));
                        }
                        Err(e) => {
                            log!("wechat: inbound video download failed: {e}");
                            text_parts.push(format!("[用户发来微信视频，但下载失败：{e}]"));
                        }
                    }
                }
                _ => {
                    if let Some(t) = item["text_item"]["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        text_parts.push(t.to_string());
                    }
                }
            }
        }
    }

    if text_parts.is_empty() {
        if let Some(t) = msg["text"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            text_parts.push(t.to_string());
        }
    }

    let combined = text_parts.join("\n").trim().to_string();
    if combined.is_empty() && image_data_urls.is_empty() {
        return;
    }

    // Pure short text command: check remote approval / CDP handoff fast-path first.
    if image_data_urls.is_empty() && try_handle_remote_control(&app, &combined) {
        return;
    }

    let prompt = if combined.is_empty() {
        "请看看我发的这张微信图片。".to_string()
    } else {
        combined
    };

    log!(
        "wechat: inbound message ({} chars, {} images)",
        prompt.chars().count(),
        image_data_urls.len()
    );

    if !image_data_urls.is_empty() {
        let st = app.state::<App>();
        *st.fairy.next_images.lock().unwrap() = image_data_urls;
    }
    fairy::turn(app, fairy::Input::User(prompt), None).await;
}

fn extract_ref_quote(item: &Value) -> Option<String> {
    let rf = item.get("ref_msg")?;
    let title = rf["title"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let inner = rf["message_item"]["text_item"]["text"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let picked = title.or(inner)?;
    let short: String = picked.chars().take(160).collect();
    Some(short)
}

async fn download_and_decrypt_media(
    client: &reqwest::Client,
    media: &Value,
    aes_key_hint: Option<&str>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let url = if let Some(full) = media["full_url"].as_str().map(str::trim).filter(|s| s.starts_with("http")) {
        full.to_string()
    } else if let Some(param) = media["encrypt_query_param"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        format!("{DEFAULT_CDN_BASE}/download?encrypted_query_param={}", url_encode_component(param))
    } else {
        return Err("缺少媒体下载参数".into());
    };

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("CDN 下载失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("CDN 返回 HTTP {}", resp.status()));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > max_bytes {
            return Err(format!("文件过大（{}）", format_size(len as usize)));
        }
    }
    let raw = resp.bytes().await.map_err(|e| format!("读取媒体数据失败：{e}"))?.to_vec();
    if raw.len() > max_bytes {
        return Err(format!("文件过大（{}）", format_size(raw.len())));
    }

    if let Some(key_str) = aes_key_hint.filter(|s| !s.trim().is_empty()) {
        if let Some(key) = parse_aes_key(key_str) {
            return aes128_ecb_decrypt_pkcs7(&key, &raw);
        }
    }
    Ok(raw)
}

/// Resize large inbound images (max 1600px) and encode as JPEG data URL for multimodal LLMs.
pub(crate) fn encode_image_for_llm(bytes: &[u8]) -> Option<String> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    let resized = if w.max(h) > 1600 {
        img.resize(1600, 1600, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut buf = Cursor::new(Vec::new());
    resized.to_rgb8().write_to(&mut buf, ImageFormat::Jpeg).ok()?;
    Some(format!("data:image/jpeg;base64,{}", B64.encode(buf.into_inner())))
}

fn sniff_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

pub(crate) fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .take(120)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".into()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn is_image_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

/// Push a Fairy reply / notification back to the bound WeChat user (best-effort, non-blocking).
pub fn push_reply(app: &AppHandle, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let st = app.state::<App>();
    let Ok((snap, token)) = st.wechat.outbound_session() else { return };
    let client = st.wechat.client.clone();
    let payload_text = trimmed.to_string();
    tauri::async_runtime::spawn(async move {
        let _ = send_text_now(&client, &snap, &token, &payload_text).await;
    });
}

#[tauri::command]
pub async fn wechat_send_text_cmd(app: AppHandle, text: String) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("消息为空，无法发送。".into());
    }
    let st = app.state::<App>();
    let (snap, token) = st.wechat.outbound_session()?;
    let client = st.wechat.client.clone();
    send_text_now(&client, &snap, &token, &text).await
}

async fn send_text_now(client: &reqwest::Client, snap: &WechatState, token: &str, text: &str) -> Result<(), String> {
    let url = format!("{}/ilink/bot/sendmessage", base_url_or_default(&snap.base_url));
    for chunk in chunk_text(text, MAX_CHUNK_CHARS) {
        let client_id = format!("fairy-{}", now_nanos());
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
        let resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", random_wechat_uin())
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("发送微信消息失败：{e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            log!("wechat: sendmessage HTTP {status}");
            return Err(format!("微信 sendmessage 返回 HTTP {status}"));
        }
    }
    Ok(())
}

struct UploadedMedia {
    download_param: String,
    aeskey_hex: String,
    raw_size: usize,
    cipher_size: usize,
}

async fn upload_media(
    client: &reqwest::Client,
    snap: &WechatState,
    token: &str,
    media_type: u8,
    plaintext: &[u8],
) -> Result<UploadedMedia, String> {
    let aes_key = pseudo_random_16_bytes();
    let aeskey_hex = to_hex(&aes_key);
    let filekey = to_hex(&pseudo_random_16_bytes());
    let rawfilemd5 = md5_hex(plaintext);
    let ciphertext = aes128_ecb_encrypt_pkcs7(&aes_key, plaintext);

    let url = format!("{}/ilink/bot/getuploadurl", base_url_or_default(&snap.base_url));
    let req_body = json!({
        "filekey": filekey,
        "media_type": media_type,
        "to_user_id": snap.user_id,
        "rawsize": plaintext.len(),
        "filesize": ciphertext.len(),
        "rawfilemd5": rawfilemd5,
        "no_need_thumb": true,
        "aeskey": aeskey_hex,
        "base_info": { "channel_version": CHANNEL_VERSION }
    });
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", random_wechat_uin())
        .json(&req_body)
        .send()
        .await
        .map_err(|e| format!("获取微信上传地址失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("getuploadurl 返回 HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("解析上传地址失败：{e}"))?;
    let upload_url = if let Some(full) = v["upload_full_url"].as_str().map(str::trim).filter(|s| s.starts_with("http")) {
        full.to_string()
    } else if let Some(param) = v["upload_param"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        format!(
            "{DEFAULT_CDN_BASE}/upload?encrypted_query_param={}&filekey={filekey}",
            url_encode_component(param)
        )
    } else {
        return Err(format!("微信未返回上传地址：{v}"));
    };

    let up_resp = client
        .post(&upload_url)
        .header("Content-Type", "application/octet-stream")
        .body(ciphertext.clone())
        .send()
        .await
        .map_err(|e| format!("上传微信 CDN 失败：{e}"))?;
    if !up_resp.status().is_success() {
        return Err(format!("微信 CDN 上传返回 HTTP {}", up_resp.status()));
    }
    let download_param = up_resp
        .headers()
        .get("x-encrypted-param")
        .and_then(|h| h.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("微信 CDN 上传成功但未返回 x-encrypted-param")?
        .to_string();

    Ok(UploadedMedia {
        download_param,
        aeskey_hex,
        raw_size: plaintext.len(),
        cipher_size: ciphertext.len(),
    })
}

/// Upload a local file or image and send it to the bound WeChat user.
pub async fn send_file_or_image(app: &AppHandle, path: &Path, caption: Option<&str>) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("文件不存在：{}", path.display()));
    }
    let st = app.state::<App>();
    let (snap, token) = st.wechat.outbound_session()?;
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
    if bytes.is_empty() {
        return Err("文件为空，无法发送。".into());
    }

    let as_image = is_image_path(path);
    let max_bytes = if as_image { MAX_OUTBOUND_IMAGE_BYTES } else { MAX_OUTBOUND_FILE_BYTES };
    if bytes.len() > max_bytes {
        return Err(format!(
            "文件过大（{}），微信{}发送上限为 {}。",
            format_size(bytes.len()),
            if as_image { "图片" } else { "文件" },
            format_size(max_bytes)
        ));
    }

    let client = st.wechat.client.clone();
    let media_type = if as_image { 1 } else { 3 };
    let uploaded = upload_media(&client, &snap, &token, media_type, &bytes).await?;

    let aes_key_b64 = B64.encode(uploaded.aeskey_hex.as_bytes());
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment")
        .to_string();

    let item = if as_image {
        json!({
            "type": 2,
            "image_item": {
                "media": {
                    "encrypt_query_param": uploaded.download_param,
                    "aes_key": aes_key_b64,
                    "encrypt_type": 1
                },
                "mid_size": uploaded.cipher_size
            }
        })
    } else {
        json!({
            "type": 4,
            "file_item": {
                "media": {
                    "encrypt_query_param": uploaded.download_param,
                    "aes_key": aes_key_b64,
                    "encrypt_type": 1
                },
                "file_name": file_name,
                "len": uploaded.raw_size.to_string()
            }
        })
    };

    let url = format!("{}/ilink/bot/sendmessage", base_url_or_default(&snap.base_url));
    let body = json!({
        "base_info": { "channel_version": CHANNEL_VERSION },
        "msg": {
            "from_user_id": "",
            "to_user_id": snap.user_id,
            "client_id": format!("fairy-media-{}", now_nanos()),
            "message_type": 2,
            "message_state": 2,
            "context_token": snap.context_token,
            "item_list": [item]
        }
    });
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", random_wechat_uin())
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("发送微信媒体消息失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("微信发送媒体返回 HTTP {}", resp.status()));
    }

    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = send_text_now(&client, &snap, &token, cap).await;
    }

    let kind = if as_image { "图片" } else { "文件" };
    log!("wechat: sent {kind} '{}' ({})", file_name, format_size(bytes.len()));
    Ok(format!("已将{kind}「{file_name}」（{}）发送到你的微信。", format_size(bytes.len())))
}

/// Async tool entrypoint called by Fairy for `wechat_send_file`.
pub async fn send_file_tool(app: &AppHandle, args: &Value) -> String {
    let raw_path = args["path"].as_str().map(str::trim).unwrap_or_default();
    if raw_path.is_empty() {
        return "缺少 path 参数（需要本地文件绝对路径）。".into();
    }
    let caption = args["caption"].as_str();
    match send_file_or_image(app, Path::new(raw_path), caption).await {
        Ok(msg) => msg,
        Err(e) => format!("发送到微信失败：{e}"),
    }
}

pub(crate) fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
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

/// Tools exposed to Fairy for setting up / disconnecting WeChat and sending files/images.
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
        json!({"type": "function", "function": {
            "name": "wechat_send_file",
            "description": "把本机上的文件、报表、PDF、截图或图片直接发送到已绑定的个人微信（图片自动按图片消息发送，其他按文件附件发送）。",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "本机文件的绝对路径" },
                    "caption": { "type": "string", "description": "可选：附带的一句简短说明" }
                },
                "required": ["path"]
            }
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
                "已弹出微信扫码绑定卡片，用手机个人微信扫一扫并点确认就能连上，之后可以直接在微信里给我发消息、发图片/文件/语音、远程批复任务，也可以让我把电脑上的文件发回微信。".into()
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
    let _ = app.emit("wechat:connection", false);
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
        let _ = app.emit("wechat:connection", true);
        log!("wechat: connected bot_id={bot_id} user_id={user_id}");
        return Ok(json!({ "status": "confirmed", "botId": bot_id, "userId": user_id }));
    }
    Ok(json!({ "status": status }))
}

#[tauri::command]
pub fn wechat_disconnect_cmd(app: AppHandle) {
    disconnect_inner(&app);
}

// ============================================================================
// Minimal zero-dependency crypto for WeChat iLink CDN media:
//   - parse_aes_key (hex / base64-raw / base64-hex)
//   - AES-128-ECB + PKCS#7 (FIPS-197)
//   - MD5 (RFC 1321)
// ============================================================================

fn parse_aes_key(input: &str) -> Option<[u8; 16]> {
    let s = input.trim();
    if s.len() == 32 {
        if let Some(bytes) = from_hex(s) {
            if bytes.len() == 16 {
                let mut out = [0u8; 16];
                out.copy_from_slice(&bytes);
                return Some(out);
            }
        }
    }
    let decoded = B64.decode(s).ok()?;
    if decoded.len() == 16 {
        let mut out = [0u8; 16];
        out.copy_from_slice(&decoded);
        return Some(out);
    }
    if decoded.len() == 32 {
        let as_str = std::str::from_utf8(&decoded).ok()?;
        let bytes = from_hex(as_str)?;
        if bytes.len() == 16 {
            let mut out = [0u8; 16];
            out.copy_from_slice(&bytes);
            return Some(out);
        }
    }
    None
}

const SBOX: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

const INV_SBOX: [u8; 256] = [
    0x52,0x09,0x6a,0xd5,0x30,0x36,0xa5,0x38,0xbf,0x40,0xa3,0x9e,0x81,0xf3,0xd7,0xfb,
    0x7c,0xe3,0x39,0x82,0x9b,0x2f,0xff,0x87,0x34,0x8e,0x43,0x44,0xc4,0xde,0xe9,0xcb,
    0x54,0x7b,0x94,0x32,0xa6,0xc2,0x23,0x3d,0xee,0x4c,0x95,0x0b,0x42,0xfa,0xc3,0x4e,
    0x08,0x2e,0xa1,0x66,0x28,0xd9,0x24,0xb2,0x76,0x5b,0xa2,0x49,0x6d,0x8b,0xd1,0x25,
    0x72,0xf8,0xf6,0x64,0x86,0x68,0x98,0x16,0xd4,0xa4,0x5c,0xcc,0x5d,0x65,0xb6,0x92,
    0x6c,0x70,0x48,0x50,0xfd,0xed,0xb9,0xda,0x5e,0x15,0x46,0x57,0xa7,0x8d,0x9d,0x84,
    0x90,0xd8,0xab,0x00,0x8c,0xbc,0xd3,0x0a,0xf7,0xe4,0x58,0x05,0xb8,0xb3,0x45,0x06,
    0xd0,0x2c,0x1e,0x8f,0xca,0x3f,0x0f,0x02,0xc1,0xaf,0xbd,0x03,0x01,0x13,0x8a,0x6b,
    0x3a,0x91,0x11,0x41,0x4f,0x67,0xdc,0xea,0x97,0xf2,0xcf,0xce,0xf0,0xb4,0xe6,0x73,
    0x96,0xac,0x74,0x22,0xe7,0xad,0x35,0x85,0xe2,0xf9,0x37,0xe8,0x1c,0x75,0xdf,0x6e,
    0x47,0xf1,0x1a,0x71,0x1d,0x29,0xc5,0x89,0x6f,0xb7,0x62,0x0e,0xaa,0x18,0xbe,0x1b,
    0xfc,0x56,0x3e,0x4b,0xc6,0xd2,0x79,0x20,0x9a,0xdb,0xc0,0xfe,0x78,0xcd,0x5a,0xf4,
    0x1f,0xdd,0xa8,0x33,0x88,0x07,0xc7,0x31,0xb1,0x12,0x10,0x59,0x27,0x80,0xec,0x5f,
    0x60,0x51,0x7f,0xa9,0x19,0xb5,0x4a,0x0d,0x2d,0xe5,0x7a,0x9f,0x93,0xc9,0x9c,0xef,
    0xa0,0xe0,0x3b,0x4d,0xae,0x2a,0xf5,0xb0,0xc8,0xeb,0xbb,0x3c,0x83,0x53,0x99,0x61,
    0x17,0x2b,0x04,0x7e,0xba,0x77,0xd6,0x26,0xe1,0x69,0x14,0x63,0x55,0x21,0x0c,0x7d,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut cur = [0u8; 16];
        cur[0] = prev[0] ^ SBOX[prev[13] as usize] ^ RCON[r - 1];
        cur[1] = prev[1] ^ SBOX[prev[14] as usize];
        cur[2] = prev[2] ^ SBOX[prev[15] as usize];
        cur[3] = prev[3] ^ SBOX[prev[12] as usize];
        for i in 4..16 {
            cur[i] = prev[i] ^ cur[i - 4];
        }
        rk[r] = cur;
    }
    rk
}

fn aes128_encrypt_block(rk: &[[u8; 16]; 11], block: &[u8; 16]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for r in 1..=10 {
        // SubBytes
        for b in &mut s {
            *b = SBOX[*b as usize];
        }
        // ShiftRows (column-major)
        let t = s;
        s[1] = t[5]; s[5] = t[9]; s[9] = t[13]; s[13] = t[1];
        s[2] = t[10]; s[6] = t[14]; s[10] = t[2]; s[14] = t[6];
        s[3] = t[15]; s[7] = t[3]; s[11] = t[7]; s[15] = t[11];
        // MixColumns
        if r < 10 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                s[i] = gf_mul(a0, 2) ^ gf_mul(a1, 3) ^ a2 ^ a3;
                s[i + 1] = a0 ^ gf_mul(a1, 2) ^ gf_mul(a2, 3) ^ a3;
                s[i + 2] = a0 ^ a1 ^ gf_mul(a2, 2) ^ gf_mul(a3, 3);
                s[i + 3] = gf_mul(a0, 3) ^ a1 ^ a2 ^ gf_mul(a3, 2);
            }
        }
        // AddRoundKey
        for i in 0..16 {
            s[i] ^= rk[r][i];
        }
    }
    s
}

fn aes128_decrypt_block(rk: &[[u8; 16]; 11], block: &[u8; 16]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rk[10][i];
    }
    for r in (0..10).rev() {
        // InvShiftRows
        let t = s;
        s[1] = t[13]; s[5] = t[1]; s[9] = t[5]; s[13] = t[9];
        s[2] = t[10]; s[6] = t[14]; s[10] = t[2]; s[14] = t[6];
        s[3] = t[7]; s[7] = t[11]; s[11] = t[15]; s[15] = t[3];
        // InvSubBytes
        for b in &mut s {
            *b = INV_SBOX[*b as usize];
        }
        // AddRoundKey
        for i in 0..16 {
            s[i] ^= rk[r][i];
        }
        // InvMixColumns
        if r > 0 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                s[i] = gf_mul(a0, 14) ^ gf_mul(a1, 11) ^ gf_mul(a2, 13) ^ gf_mul(a3, 9);
                s[i + 1] = gf_mul(a0, 9) ^ gf_mul(a1, 14) ^ gf_mul(a2, 11) ^ gf_mul(a3, 13);
                s[i + 2] = gf_mul(a0, 13) ^ gf_mul(a1, 9) ^ gf_mul(a2, 14) ^ gf_mul(a3, 11);
                s[i + 3] = gf_mul(a0, 11) ^ gf_mul(a1, 13) ^ gf_mul(a2, 9) ^ gf_mul(a3, 14);
            }
        }
    }
    s
}

fn aes128_ecb_encrypt_pkcs7(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let rk = aes128_expand_key(key);
    let pad = 16 - (data.len() % 16);
    let mut padded = Vec::with_capacity(data.len() + pad);
    padded.extend_from_slice(data);
    padded.resize(data.len() + pad, pad as u8);
    let mut out = Vec::with_capacity(padded.len());
    for chunk in padded.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        out.extend_from_slice(&aes128_encrypt_block(&rk, &block));
    }
    out
}

fn aes128_ecb_decrypt_pkcs7(key: &[u8; 16], data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err("密文长度不是 16 的倍数".into());
    }
    let rk = aes128_expand_key(key);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        out.extend_from_slice(&aes128_decrypt_block(&rk, &block));
    }
    let pad = *out.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return Err("PKCS#7 填充校验失败".into());
    }
    if out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
        return Err("PKCS#7 填充字节不一致".into());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,
        5, 9,14,20,5, 9,14,20,5, 9,14,20,5, 9,14,20,
        4,11,16,23,4,11,16,23,4,11,16,23,4,11,16,23,
        6,10,15,21,6,10,15,21,6,10,15,21,6,10,15,21,
    ];
    const K: [u32; 64] = [
        0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
        0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
        0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
        0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
        0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
        0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
        0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
        0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0): (u32, u32, u32, u32) =
        (0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476);

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    to_hex(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes128_matches_fips197_test_vector_and_roundtrips() {
        let key: [u8; 16] = [
            0x2b,0x7e,0x15,0x16,0x28,0xae,0xd2,0xa6,0xab,0xf7,0x15,0x88,0x09,0xcf,0x4f,0x3c,
        ];
        let pt: [u8; 16] = [
            0x32,0x43,0xf6,0xa8,0x88,0x5a,0x30,0x8d,0x31,0x31,0x98,0xa2,0xe0,0x37,0x07,0x34,
        ];
        let expected: [u8; 16] = [
            0x39,0x25,0x84,0x1d,0x02,0xdc,0x09,0xfb,0xdc,0x11,0x85,0x97,0x19,0x6a,0x0b,0x32,
        ];
        let rk = aes128_expand_key(&key);
        let ct = aes128_encrypt_block(&rk, &pt);
        assert_eq!(ct, expected);
        assert_eq!(aes128_decrypt_block(&rk, &ct), pt);

        for msg in [b"".as_slice(), b"hello", b"0123456789abcdef", "你好微信文件传输测试".as_bytes()] {
            let enc = aes128_ecb_encrypt_pkcs7(&key, msg);
            let dec = aes128_ecb_decrypt_pkcs7(&key, &enc).unwrap();
            assert_eq!(dec, msg);
        }
    }

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    #[test]
    fn parse_aes_key_handles_hex_b64_raw_and_b64_hex() {
        let raw = [0x01u8, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10];
        let hex_str = to_hex(&raw);
        assert_eq!(parse_aes_key(&hex_str), Some(raw));
        assert_eq!(parse_aes_key(&B64.encode(raw)), Some(raw));
        assert_eq!(parse_aes_key(&B64.encode(hex_str.as_bytes())), Some(raw));
        assert_eq!(parse_aes_key("invalid"), None);
    }

    #[test]
    fn parse_remote_control_recognizes_commands_and_ignores_normal_chat() {
        assert_eq!(parse_remote_control("允许"), Some(RemoteControl::Allow));
        assert_eq!(parse_remote_control("OK!"), Some(RemoteControl::Allow));
        assert_eq!(parse_remote_control("都同意。"), Some(RemoteControl::AllowRest));
        assert_eq!(parse_remote_control("拒绝"), Some(RemoteControl::Refuse));
        assert_eq!(parse_remote_control("继续"), Some(RemoteControl::Resume));
        assert_eq!(parse_remote_control("帮我查一下今天的邮件"), None);
    }

    #[test]
    fn sanitize_filename_strips_traversal_and_bad_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("2026:Q4*报表?.xlsx"), "2026_Q4_报表_.xlsx");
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
