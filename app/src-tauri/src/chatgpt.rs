//! Sign in with ChatGPT (SIWC): Fairy's own authorization to use the user's ChatGPT
//! plan, independent of any Codex CLI login on the machine. Today it powers agent
//! tasks run by the official Codex app-server (dsh.rs `codex_app_turn`).
//!
//! The open-source flow from developers.openai.com/siwc: dynamic client registration
//! (`dynamic_agent_client` the first time, then the issued `client_id`), PKCE (S256)
//! with a loopback redirect on 127.0.0.1, scopes for identity and plan usage, and the
//! resource `https://api.openai.com/v1`. Access tokens last an hour and are refreshed
//! (serialized: refresh tokens rotate) when a turn needs one; refresh tokens last 30
//! days and are replaced on every refresh. Everything lives in `<app data>/chatgpt.json`
//! (owner-only), written atomically, never logged.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const DISCOVERY_URL: &str = "https://auth.openai.com/.well-known/openid-configuration";
const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The scope without which a sign-in does not allow plan usage.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const FIRST_CLIENT: &str = "dynamic_agent_client";
/// Shown to the user on OpenAI's consent page; also Codex app-server's `clientInfo.name`.
pub const APP_NAME: &str = "Fairy";
/// The documented loopback port; another one when it is taken (only the port may vary).
const PREFERRED_PORT: u16 = 1455;
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
/// Refresh this long before the access token expires.
const REFRESH_MARGIN_SECS: u64 = 300;
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
pub const API_BASE: &str = "https://api.openai.com/v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptModel {
    pub slug: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptModelsResult {
    pub models: Vec<ChatGptModel>,
    pub default_deep: String,
    pub default_fast: String,
    pub current_deep: String,
    pub current_fast: String,
    /// Codex tasks: the chosen model, empty for Codex's own default.
    pub current_codex: String,
    /// Codex tasks: the chosen thinking effort, empty for Codex's own default.
    pub current_codex_effort: String,
    /// Thinking effort of the main chat and of background jobs.
    pub current_deep_effort: String,
    pub current_fast_effort: String,
}

/// What is kept on disk.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    /// This install's host id (`urn:uuid:…`), made once and kept across sign-outs.
    host_id: String,
    /// The client id OpenAI issued at the first registration (`oaiapp_…`).
    client_id: String,
    access_token: String,
    refresh_token: String,
    id_token: String,
    /// Unix secs.
    expires_at: u64,
    scope: String,
    email: String,
    sub: String,
}

impl Stored {
    fn signed_in(&self) -> bool {
        !self.refresh_token.is_empty()
    }

    fn plan_usage(&self) -> bool {
        self.scope.split_whitespace().any(|s| s == PLAN_SCOPE)
    }

    /// Forget the tokens, keep who this install and its registration are.
    fn clear_tokens(&mut self) {
        *self = Stored { host_id: std::mem::take(&mut self.host_id), client_id: std::mem::take(&mut self.client_id), ..Default::default() };
    }
}

/// What the card and settings show.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub signed_in: bool,
    pub email: String,
    /// The user allowed using their ChatGPT plan.
    pub plan_usage: bool,
    pub signing_in: bool,
    pub usage_url: &'static str,
    /// When true, prefer the configured API key over the ChatGPT plan.
    pub prefer_api_key: bool,
    /// Whether an API key is configured in config.json.
    pub has_api_key: bool,
}

pub struct ChatGpt {
    path: PathBuf,
    state: std::sync::Mutex<Stored>,
    /// Held while refreshing (refresh tokens rotate: two refreshes must not race).
    refreshing: tokio::sync::Mutex<()>,
    signing_in: std::sync::atomic::AtomicBool,
    prefer_api_key: std::sync::atomic::AtomicBool,
    /// Live model overrides set from the UI (deep, fast) so changes apply immediately.
    model_overrides: std::sync::Mutex<(Option<String>, Option<String>)>,
    /// The same for Codex tasks; `Some("")` means Codex's own default.
    codex_override: std::sync::Mutex<Option<String>>,
    /// And their thinking effort; `Some("")` means Codex's own default.
    codex_effort_override: std::sync::Mutex<Option<String>>,
    /// Main chat and background thinking effort set from the UI, applied at once.
    effort_overrides: std::sync::Mutex<(Option<String>, Option<String>)>,
}

impl ChatGpt {
    pub fn load(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join("chatgpt.json");
        let stored: Stored = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self {
            path,
            state: std::sync::Mutex::new(stored),
            refreshing: tokio::sync::Mutex::new(()),
            signing_in: Default::default(),
            prefer_api_key: Default::default(),
            model_overrides: std::sync::Mutex::new((None, None)),
            codex_override: std::sync::Mutex::new(None),
            codex_effort_override: std::sync::Mutex::new(None),
            effort_overrides: std::sync::Mutex::new((None, None)),
        }
    }

    pub fn active_deep_model(&self, cfg: &crate::config::Config) -> String {
        self.model_overrides
            .lock()
            .unwrap()
            .0
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.chatgpt_model().to_string())
    }

    pub fn active_fast_model(&self, cfg: &crate::config::Config) -> String {
        self.model_overrides
            .lock()
            .unwrap()
            .1
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.chatgpt_fast_model().to_string())
    }

    /// The model Codex tasks run on with the plan; None: Codex's own default.
    pub fn active_codex_model(&self, cfg: &crate::config::Config) -> Option<String> {
        let chosen = self.codex_override.lock().unwrap().clone().unwrap_or_else(|| cfg.chatgpt_codex_model.clone());
        Some(chosen.trim().to_string()).filter(|m| !m.is_empty())
    }

    pub fn set_codex_override(&self, model: &str) {
        *self.codex_override.lock().unwrap() = Some(model.trim().to_string());
    }

    /// The thinking effort Codex tasks run with on the plan; None: Codex's own default.
    pub fn active_codex_effort(&self, cfg: &crate::config::Config) -> Option<String> {
        let chosen = self.codex_effort_override.lock().unwrap().clone().unwrap_or_else(|| cfg.chatgpt_codex_effort.clone());
        Some(chosen.trim().to_string()).filter(|e| !e.is_empty())
    }

    /// Main chat thinking effort (as saved in `main_effort`).
    pub fn active_deep_effort(&self, cfg: &crate::config::Config) -> String {
        self.effort_overrides.lock().unwrap().0.clone().unwrap_or_else(|| cfg.main_effort.clone())
    }

    /// Background thinking effort (as saved in `effort`); "low" when unset.
    pub fn active_fast_effort(&self, cfg: &crate::config::Config) -> String {
        let e = self.effort_overrides.lock().unwrap().1.clone().unwrap_or_else(|| cfg.effort.clone());
        if e.trim().is_empty() { "low".into() } else { e }
    }

    pub fn set_effort_overrides(&self, deep: Option<String>, fast: Option<String>) {
        let mut g = self.effort_overrides.lock().unwrap();
        if deep.is_some() {
            g.0 = deep;
        }
        if fast.is_some() {
            g.1 = fast;
        }
    }

    pub fn set_codex_effort_override(&self, effort: &str) {
        *self.codex_effort_override.lock().unwrap() = Some(effort.trim().to_string());
    }

    pub fn set_model_overrides(&self, deep: Option<String>, fast: Option<String>) {
        let mut g = self.model_overrides.lock().unwrap();
        if let Some(d) = deep.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            g.0 = Some(d);
        }
        if let Some(f) = fast.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            g.1 = Some(f);
        }
    }

    /// Fetch available models for the signed-in ChatGPT plan via `GET /v1/models`.
    pub async fn list_models(&self, cfg: &crate::config::Config) -> Result<Vec<ChatGptModel>, String> {
        let client = http(cfg);
        let token = self.access_token(&client).await?;
        let resp = client
            .get(format!("{API_BASE}/models"))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("拉取 ChatGPT 模型列表失败：{}", e.without_url()))?;
        let code = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !code.is_success() {
            let msg = body["error"]["message"]
                .as_str()
                .or_else(|| body["error"].as_str())
                .unwrap_or_default();
            return Err(format!("拉取 ChatGPT 模型列表失败：HTTP {code} {msg}").trim().to_string());
        }
        Ok(parse_models_response(&body))
    }

    fn save(&self, s: &Stored) {
        if let Err(e) = write_private(&self.path, &serde_json::to_string_pretty(s).unwrap_or_default()) {
            crate::log!("chatgpt: saving credentials failed: {e}");
        }
    }

    pub fn status(&self) -> Status {
        self.status_with_key(false)
    }

    pub fn status_with_key(&self, has_api_key: bool) -> Status {
        let s = self.state.lock().unwrap();
        Status {
            signed_in: s.signed_in(),
            email: s.email.clone(),
            plan_usage: s.plan_usage(),
            signing_in: self.signing_in.load(std::sync::atomic::Ordering::SeqCst),
            usage_url: USAGE_URL,
            prefer_api_key: self.prefer_api_key.load(std::sync::atomic::Ordering::SeqCst),
            has_api_key,
        }
    }

    pub fn set_prefer_api_key(&self, prefer: bool) {
        self.prefer_api_key.store(prefer, std::sync::atomic::Ordering::SeqCst);
    }

    /// Signed in with plan usage allowed (ignoring user priority preference).
    pub fn signed_in_with_plan(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.signed_in() && s.plan_usage()
    }

    /// Signed in with plan usage allowed AND ChatGPT plan is preferred over API key.
    pub fn ready(&self) -> bool {
        if self.prefer_api_key.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        self.signed_in_with_plan()
    }

    fn host_id(&self) -> String {
        let mut s = self.state.lock().unwrap();
        if s.host_id.is_empty() {
            s.host_id = format!("urn:uuid:{}", uuid_v4());
            let copy = s.clone();
            drop(s);
            self.save(&copy);
            return copy.host_id;
        }
        s.host_id.clone()
    }

    /// A usable access token, refreshed first when it is about to expire.
    pub async fn access_token(&self, http: &reqwest::Client) -> Result<String, String> {
        {
            let s = self.state.lock().unwrap();
            if !s.signed_in() {
                return Err("还没有用 ChatGPT 账号登录".into());
            }
            if !s.plan_usage() {
                return Err("ChatGPT 登录时没有允许使用套餐额度，请重新登录并勾选".into());
            }
            if s.expires_at > now() + REFRESH_MARGIN_SECS {
                return Ok(s.access_token.clone());
            }
        }
        let _one = self.refreshing.lock().await;
        // Another caller may have refreshed while this one waited.
        let (client_id, refresh_token) = {
            let s = self.state.lock().unwrap();
            if s.expires_at > now() + REFRESH_MARGIN_SECS {
                return Ok(s.access_token.clone());
            }
            (s.client_id.clone(), s.refresh_token.clone())
        };
        let form = [("grant_type", "refresh_token"), ("client_id", client_id.as_str()), ("refresh_token", refresh_token.as_str()), ("resource", RESOURCE)];
        let resp = http.post(TOKEN_URL).form(&form).send().await.map_err(|e| format!("刷新 ChatGPT 登录失败（网络）：{}", e.without_url()))?;
        let code = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !code.is_success() {
            let err = body["error"].as_str().unwrap_or_default().to_string();
            if refresh_is_dead(&err) {
                let mut s = self.state.lock().unwrap();
                s.clear_tokens();
                let copy = s.clone();
                drop(s);
                self.save(&copy);
                crate::log!("chatgpt: refresh token no longer usable ({err}); signed out");
                return Err("ChatGPT 登录已失效，请重新登录".into());
            }
            return Err(format!("刷新 ChatGPT 登录失败：HTTP {code} {err}"));
        }
        let mut s = self.state.lock().unwrap();
        apply_tokens(&mut s, &body);
        let token = s.access_token.clone();
        let copy = s.clone();
        drop(s);
        self.save(&copy);
        crate::log!("chatgpt: access token refreshed");
        Ok(token)
    }

    /// Revoke the refresh token and forget the tokens (the registration stays).
    pub async fn sign_out(&self, http: &reqwest::Client) {
        let (client_id, refresh_token) = {
            let s = self.state.lock().unwrap();
            (s.client_id.clone(), s.refresh_token.clone())
        };
        if !refresh_token.is_empty() {
            let endpoint = match http.get(DISCOVERY_URL).send().await {
                Ok(r) => r.json::<Value>().await.ok().and_then(|v| v["revocation_endpoint"].as_str().map(str::to_string)),
                Err(_) => None,
            };
            if let Some(endpoint) = endpoint {
                let form = [("token", refresh_token.as_str()), ("token_type_hint", "refresh_token"), ("client_id", client_id.as_str())];
                match http.post(&endpoint).form(&form).send().await {
                    Ok(r) if r.status().is_success() => crate::log!("chatgpt: refresh token revoked"),
                    Ok(r) => crate::log!("chatgpt: revoking failed: HTTP {}", r.status()),
                    Err(e) => crate::log!("chatgpt: revoking failed: {}", e.without_url()),
                }
            }
        }
        let mut s = self.state.lock().unwrap();
        s.clear_tokens();
        let copy = s.clone();
        drop(s);
        self.save(&copy);
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Refresh errors after which only a new sign-in helps.
fn refresh_is_dead(err: &str) -> bool {
    matches!(err, "invalid_grant" | "invalid_refresh_token" | "token_expired" | "refresh_token_expired" | "refresh_token_invalidated" | "refresh_token_reused")
}

/// Take a token response (from the code exchange or a refresh) into the stored state.
fn apply_tokens(s: &mut Stored, body: &Value) {
    let str_of = |k: &str| body[k].as_str().unwrap_or_default().to_string();
    s.access_token = str_of("access_token");
    if let Some(r) = body["refresh_token"].as_str().filter(|r| !r.is_empty()) {
        s.refresh_token = r.to_string();
    }
    if let Some(id) = body["id_token"].as_str().filter(|r| !r.is_empty()) {
        s.id_token = id.to_string();
    }
    if let Some(scope) = body["scope"].as_str().filter(|r| !r.is_empty()) {
        s.scope = scope.to_string();
    }
    s.expires_at = now() + body["expires_in"].as_u64().unwrap_or(3600);
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_b64(n: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; n];
    crate::workflows::os_random(&mut bytes).map_err(|e| e.to_string())?;
    Ok(b64url(&bytes))
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    let _ = crate::workflows::os_random(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn pkce_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn dec(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The query of a callback request line ("GET /auth/callback?a=b HTTP/1.1").
fn callback_query(request_line: &str) -> Option<std::collections::HashMap<String, String>> {
    let target = request_line.split_whitespace().nth(1)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/auth/callback" {
        return None;
    }
    Some(query.split('&').filter(|p| !p.is_empty()).map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (dec(k), dec(v))
    }).collect())
}

/// The claims of a JWT, unverified (see `check_id_token`).
fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Check the ID token of a fresh code exchange: issuer, audience (the issued client
/// id), expiry and nonce. The token came straight from OpenAI's token endpoint over
/// TLS, which OpenID Connect accepts in place of checking the signature.
fn check_id_token(token: &str, client_id: &str, nonce: &str) -> Result<Value, String> {
    let c = jwt_claims(token).ok_or("ID token 无法解析")?;
    if c["iss"].as_str() != Some(ISSUER) {
        return Err("ID token 的签发方不对".into());
    }
    let aud_ok = match &c["aud"] {
        Value::String(a) => a == client_id,
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err("ID token 的 audience 不对".into());
    }
    if c["exp"].as_u64().is_some_and(|e| e + 60 < now()) {
        return Err("ID token 已过期".into());
    }
    if c["nonce"].as_str() != Some(nonce) {
        return Err("ID token 的 nonce 不对".into());
    }
    Ok(c)
}

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// HTTP for auth.openai.com and api.openai.com: through the user's proxy when there is
/// one (Codex's own detection: setting, environment, system proxy).
pub fn http(cfg: &crate::config::Config) -> reqwest::Client {
    auth_client(crate::dsh::resolve_codex_proxy(cfg).as_deref())
}

fn auth_client(proxy: Option<&str>) -> reqwest::Client {
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(30));
    if let Some(p) = proxy.and_then(|p| reqwest::Proxy::all(p).ok()) {
        b = b.no_proxy().proxy(p);
    }
    b.build().unwrap_or_default()
}

fn stream_client(proxy: Option<&str>) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(90));
    if let Some(p) = proxy.and_then(|p| reqwest::Proxy::all(p).ok()) {
        b = b.no_proxy().proxy(p);
    }
    b.build().unwrap_or_default()
}

/// Shared connection pools. Resolve the route once per turn. Tokens, headers
/// and account selection still belong to the individual request.
#[derive(Default)]
pub(crate) struct PlanTransport(std::sync::Mutex<Option<std::sync::Arc<Clients>>>);

pub(crate) struct Clients {
    proxy: Option<String>,
    pub auth: reqwest::Client,
    pub stream: reqwest::Client,
}

impl PlanTransport {
    pub(crate) fn for_route(&self, proxy: Option<String>) -> std::sync::Arc<Clients> {
        let mut last = self.0.lock().unwrap();
        if let Some(clients) = last.as_ref().filter(|v| v.proxy == proxy) {
            return clients.clone();
        }
        let clients = std::sync::Arc::new(Clients {
            auth: auth_client(proxy.as_deref()),
            stream: stream_client(proxy.as_deref()),
            proxy,
        });
        *last = Some(clients.clone());
        clients
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_proxy_change_mints_a_fresh_pool() {
        let pool = PlanTransport::default();
        let one = pool.for_route(None);
        let changed = pool.for_route(Some("http://127.0.0.1:3000".into()));
        assert!(!Arc::ptr_eq(&one, &changed));
        assert!(Arc::ptr_eq(&changed, &pool.for_route(changed.proxy.clone())));
        assert!(!Arc::ptr_eq(&one, &pool.for_route(None)));
    }

    #[tokio::test]
    async fn warmup_and_consecutive_responses_use_one_http_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let serve = async {
            // Accept exactly once. Opening another connection cannot pass.
            let (mut connection, _) = listener.accept().await.unwrap();
            for method in ["HEAD", "POST", "POST"] {
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    assert!(header.len() < 8192);
                    header.push(connection.read_u8().await.unwrap());
                }
                assert!(header.starts_with(method.as_bytes()));
                let body = if method == "HEAD" { "" } else { "ok" };
                connection.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{body}").as_bytes()).await.unwrap();
            }
        };
        let ask = async {
            let pool = PlanTransport::default();
            let clients = pool.for_route(Some(address.clone()));
            clients.stream.head(format!("{address}/models")).send().await.unwrap();
            for _ in 0..2 {
                let clients = pool.for_route(Some(address.clone()));
                let response = clients.stream.post(format!("{address}/responses")).send().await.unwrap();
                assert_eq!(response.text().await.unwrap(), "ok");
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(serve, ask); }).await.unwrap();
    }
}

/// Parse `GET https://api.openai.com/v1/models` from SIWC (`.models[]` with `visibility == "list"`)
/// or standard OpenAI (`.data[].id`) into a deduplicated model list.
pub fn parse_models_response(body: &Value) -> Vec<ChatGptModel> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(models) = body["models"].as_array() {
        for m in models {
            if let Some(vis) = m["visibility"].as_str() {
                if vis != "list" {
                    continue;
                }
            }
            let Some(slug) = m["slug"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            if !seen.insert(slug.to_string()) {
                continue;
            }
            let display_name = m["display_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug)
                .to_string();
            let efforts = m["supported_reasoning_efforts"].as_array().into_iter().flatten()
                .filter_map(|item| item.as_str().or_else(|| item["effort"].as_str()))
                .filter(|effort| matches!(*effort, "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"))
                .map(str::to_string)
                .collect();
            out.push(ChatGptModel { slug: slug.to_string(), display_name, efforts });
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Some(data) = body["data"].as_array() {
        for m in data {
            let Some(id) = m["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            let lower = id.to_ascii_lowercase();
            if ["embedding", "whisper", "tts", "dall-e", "moderation", "audio", "realtime", "sora", "transcribe", "image"]
                .iter()
                .any(|skip| lower.contains(skip))
            {
                continue;
            }
            if !seen.insert(id.to_string()) {
                continue;
            }
            out.push(ChatGptModel { slug: id.to_string(), display_name: id.to_string(), efforts: Vec::new() });
        }
    }
    out
}

/// Pick sensible default (deep, fast) models from the live SIWC catalog.
/// What a new sign-in starts with: the smartest model thinking hard for the main
/// chat, the same model at medium effort for Codex tasks and short chats, and a
/// mid-size one at medium effort for background work.
pub const DEFAULT_DEEP_MODEL: &str = "gpt-6.2-sol";
pub const DEFAULT_DEEP_EFFORT: &str = "high";
pub const DEFAULT_CODEX_MODEL: &str = "gpt-6.2-sol";
pub const DEFAULT_CODEX_EFFORT: &str = "medium";
pub const DEFAULT_FAST_MODEL: &str = "gpt-6.1-terra";
pub const DEFAULT_FAST_EFFORT: &str = "medium";

/// The default main and background models, when the plan's catalog has them; else a
/// guess from the catalog (no "mini/nano/luna" for the main chat).
pub fn pick_default_models(models: &[ChatGptModel]) -> (String, String) {
    let listed = |slug: &str| models.iter().any(|m| m.slug == slug);
    if listed(DEFAULT_DEEP_MODEL) && listed(DEFAULT_FAST_MODEL) {
        return (DEFAULT_DEEP_MODEL.into(), DEFAULT_FAST_MODEL.into());
    }
    let is_fast = |slug: &str| {
        let s = slug.to_ascii_lowercase();
        s.contains("mini") || s.contains("nano") || s.contains("luna")
    };
    let fast = models
        .iter()
        .find(|m| is_fast(&m.slug))
        .or_else(|| models.last())
        .map(|m| m.slug.clone())
        .unwrap_or_else(|| DEFAULT_FAST_MODEL.into());
    let deep = models
        .iter()
        .find(|m| !is_fast(&m.slug) && !m.slug.to_ascii_lowercase().ends_with("-codex"))
        .or_else(|| models.iter().find(|m| !is_fast(&m.slug)))
        .or_else(|| models.first())
        .map(|m| m.slug.clone())
        .unwrap_or_else(|| DEFAULT_DEEP_MODEL.into());
    (deep, fast)
}

fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(windows)]
    let r = {
        use std::os::windows::process::CommandExt;
        // rundll32 takes the URL as one argument (cmd's `start` would split it at `&`).
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x08000000).spawn()
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.map(|_| ())
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Fairy</title><body style=\"font-family:-apple-system,system-ui,sans-serif;text-align:center;padding-top:15vh\"><h2>已连接 ChatGPT</h2><p>可以关掉这个页面，回到 Fairy 了。</p></body>";
const FAIL_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Fairy</title><body style=\"font-family:-apple-system,system-ui,sans-serif;text-align:center;padding-top:15vh\"><h2>没有连上 ChatGPT</h2><p>回到 Fairy 可以再试一次。</p></body>";

/// Wait for the browser to come back to the loopback listener; answer it with a page.
fn wait_callback(listener: std::net::TcpListener, deadline: std::time::Instant) -> Result<std::collections::HashMap<String, String>, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        if std::time::Instant::now() > deadline {
            return Err("等待浏览器登录超时".into());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let line = req.lines().next().unwrap_or_default();
                let Some(q) = callback_query(line) else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                let page = if q.contains_key("code") { DONE_PAGE } else { FAIL_PAGE };
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes());
                return Ok(q);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(150)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn bind_loopback() -> Result<std::net::TcpListener, String> {
    std::net::TcpListener::bind(("127.0.0.1", PREFERRED_PORT))
        .or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|e| format!("无法打开本地登录回调端口：{e}"))
}

/// The whole sign-in: open the browser, wait for the callback, exchange the code.
pub async fn sign_in(app: &AppHandle) -> Result<Status, String> {
    let st = app.state::<crate::App>();
    let g = &st.chatgpt;
    if g.signing_in.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("已经在登录中了，请在浏览器里完成".into());
    }
    let _ = app.emit("chatgpt:changed", ());
    let result = sign_in_inner(app).await;
    g.signing_in.store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = app.emit("chatgpt:changed", ());
    if result.as_ref().is_ok_and(|s| s.plan_usage) {
        // Right away, not only when a card asks: the main chat may use the plan next.
        if let Err(e) = models_checked(app).await {
            crate::log!("chatgpt: checking the model catalog failed: {e}");
        }
    }
    match &result {
        Ok(s) => crate::log!("chatgpt: signed in (plan usage {})", s.plan_usage),
        Err(e) => crate::log!("chatgpt: sign-in failed: {e}"),
    }
    result
}

async fn sign_in_inner(app: &AppHandle) -> Result<Status, String> {
    let st = app.state::<crate::App>();
    let g = &st.chatgpt;
    let host_id = g.host_id();
    let (known_client, id_hint, email_hint) = {
        let s = g.state.lock().unwrap();
        (s.client_id.clone(), s.id_token.clone(), s.email.clone())
    };
    let verifier = random_b64(48)?;
    let state = random_b64(24)?;
    let nonce = random_b64(24)?;
    let listener = bind_loopback()?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/auth/callback");
    let mut params: Vec<(&str, String)> = vec![
        ("response_type", "code".into()),
        ("client_id", if known_client.is_empty() { FIRST_CLIENT.into() } else { known_client.clone() }),
        ("redirect_uri", redirect.clone()),
        ("scope", SCOPE.into()),
        ("resource", RESOURCE.into()),
        ("state", state.clone()),
        ("nonce", nonce.clone()),
        ("code_challenge_method", "S256".into()),
        ("code_challenge", pkce_challenge(&verifier)),
        ("ext_agent_host_id", host_id),
    ];
    if known_client.is_empty() {
        params.push(("agent_name_hint", APP_NAME.into()));
    } else {
        if !id_hint.is_empty() {
            params.push(("id_token_hint", id_hint));
        }
        if !email_hint.is_empty() {
            params.push(("login_hint", email_hint));
        }
    }
    let url = format!("{AUTHORIZE_URL}?{}", params.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&"));
    open_in_browser(&url).map_err(|e| format!("无法打开浏览器：{e}"))?;
    let deadline = std::time::Instant::now() + SIGN_IN_TIMEOUT;
    let q = tauri::async_runtime::spawn_blocking(move || wait_callback(listener, deadline)).await.map_err(|e| e.to_string())??;
    if let Some(err) = q.get("error") {
        return Err(if err == "access_denied" { "你在浏览器里取消了授权".into() } else { format!("授权失败：{err}") });
    }
    if q.get("state").map(String::as_str) != Some(state.as_str()) {
        return Err("登录回调的 state 对不上，已忽略".into());
    }
    let code = q.get("code").cloned().ok_or("登录回调里没有授权码")?;
    let client_id = q.get("client_id").cloned().filter(|c| !c.is_empty()).unwrap_or(known_client);
    if client_id.is_empty() || client_id == FIRST_CLIENT {
        return Err("OpenAI 没有返回注册的 client_id".into());
    }
    let http = http(&st.cfg);
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("resource", RESOURCE),
    ];
    let resp = http.post(TOKEN_URL).form(&form).send().await.map_err(|e| format!("换取令牌失败（网络）：{}", e.without_url()))?;
    let code_status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !code_status.is_success() {
        return Err(format!("换取令牌失败：HTTP {code_status} {}", body["error"].as_str().unwrap_or_default()));
    }
    let claims = check_id_token(body["id_token"].as_str().unwrap_or_default(), &client_id, &nonce)?;
    let mut s = g.state.lock().unwrap();
    // Keep the registration even if the tokens are unusable below.
    s.client_id = client_id;
    apply_tokens(&mut s, &body);
    s.email = claims["email"].as_str().unwrap_or_default().to_string();
    s.sub = claims["sub"].as_str().unwrap_or_default().to_string();
    let copy = s.clone();
    drop(s);
    g.save(&copy);
    Ok(g.status())
}

fn has_any_api_key(cfg: &crate::config::Config) -> bool {
    !cfg.api_key.trim().is_empty()
        || cfg.providers.iter().any(|(id, p)| id != "systemone" && !p.api_key.trim().is_empty())
}

#[tauri::command]
pub fn chatgpt_status(app: AppHandle) -> Status {
    let st = app.state::<crate::App>();
    let has_key = has_any_api_key(&st.turn_cfg.lock().unwrap());
    st.chatgpt.status_with_key(has_key)
}

#[tauri::command]
pub fn chatgpt_set_priority(app: AppHandle, prefer_api_key: bool) -> Result<Status, String> {
    let st = app.state::<crate::App>();
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let _guard = crate::onboard::CONFIG_UPDATE.lock().unwrap();
    let mut runtime = st.turn_cfg.lock().unwrap();
    let has_key = has_any_api_key(&runtime);
    if prefer_api_key && !has_key {
        return Err("请先配置一个 API Key，再切换到 API Key 优先".into());
    }
    let path = crate::config::Config::path(&dir);
    let mut saved: crate::config::Config = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| runtime.clone());
    saved.prefer_api_key = prefer_api_key;
    saved.save(&dir).map_err(|e| e.to_string())?;
    runtime.prefer_api_key = prefer_api_key;
    st.chatgpt.set_prefer_api_key(prefer_api_key);
    drop(runtime);
    crate::log!("chatgpt: priority set to {}", if prefer_api_key { "api_key" } else { "chatgpt" });
    let _ = app.emit("chatgpt:changed", ());
    let _ = app.emit("model:changed", ());
    Ok(st.chatgpt.status_with_key(has_key))
}

#[tauri::command]
pub async fn chatgpt_sign_in(app: AppHandle) -> Result<Status, String> {
    sign_in(&app).await
}

#[tauri::command]
pub async fn chatgpt_sign_out(app: AppHandle) -> Status {
    let st = app.state::<crate::App>();
    st.chatgpt.sign_out(&http(&st.cfg)).await;
    let _ = app.emit("chatgpt:changed", ());
    st.chatgpt.status()
}

/// The account's catalog, with the configured plan models kept usable: a configured
/// model the account does not list (the built-in default, a model since withdrawn) is
/// replaced by the catalog's pick, and saved.
async fn models_checked(app: &AppHandle) -> Result<ChatGptModelsResult, String> {
    let st = app.state::<crate::App>();
    let models = st.chatgpt.list_models(&st.cfg).await?;
    let (default_deep, default_fast) = pick_default_models(&models);
    let mut current_deep = st.chatgpt.active_deep_model(&st.cfg);
    let mut current_fast = st.chatgpt.active_fast_model(&st.cfg);
    let listed = |slug: &str| models.iter().any(|m| m.slug == slug);
    if !models.is_empty() && (!listed(&current_deep) || !listed(&current_fast)) {
        let deep = (!listed(&current_deep)).then(|| default_deep.clone());
        let fast = (!listed(&current_fast)).then(|| default_fast.clone());
        crate::log!("chatgpt: configured models not in the catalog; using {deep:?} / {fast:?}");
        save_models(app, deep.clone(), fast.clone())?;
        current_deep = deep.unwrap_or(current_deep);
        current_fast = fast.unwrap_or(current_fast);
    }
    let mut current_codex = st.chatgpt.active_codex_model(&st.cfg).unwrap_or_default();
    if !current_codex.is_empty() && !models.is_empty() && !listed(&current_codex) {
        crate::log!("chatgpt: Codex model {current_codex:?} not in the catalog; back to Codex's default");
        save_codex_model(app, "")?;
        current_codex.clear();
    }
    let current_codex_effort = st.chatgpt.active_codex_effort(&st.cfg).unwrap_or_default();
    let current_deep_effort = st.chatgpt.active_deep_effort(&st.cfg);
    let current_fast_effort = st.chatgpt.active_fast_effort(&st.cfg);
    Ok(ChatGptModelsResult {
        models, default_deep, default_fast, current_deep, current_fast, current_codex, current_codex_effort, current_deep_effort, current_fast_effort,
    })
}

fn save_codex_model(app: &AppHandle, model: &str) -> Result<(), String> {
    let st = app.state::<crate::App>();
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    {
        let _one = crate::onboard::CONFIG_UPDATE.lock().unwrap();
        let mut cfg = crate::config::Config::load(&dir);
        cfg.chatgpt_codex_model = model.trim().to_string();
        cfg.save(&dir).map_err(|e| e.to_string())?;
    }
    st.chatgpt.set_codex_override(model);
    let _ = app.emit("chatgpt:changed", ());
    Ok(())
}

fn save_codex_effort(app: &AppHandle, effort: &str) -> Result<(), String> {
    let effort = match effort.trim() {
        e @ ("low" | "medium" | "high" | "xhigh") => e,
        _ => "",
    };
    let st = app.state::<crate::App>();
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    {
        let _one = crate::onboard::CONFIG_UPDATE.lock().unwrap();
        let mut cfg = crate::config::Config::load(&dir);
        cfg.chatgpt_codex_effort = effort.to_string();
        cfg.save(&dir).map_err(|e| e.to_string())?;
    }
    st.chatgpt.set_codex_effort_override(effort);
    let _ = app.emit("chatgpt:changed", ());
    Ok(())
}

/// Main chat and background thinking effort; unknown values are ignored.
fn save_efforts(app: &AppHandle, deep: Option<String>, fast: Option<String>) -> Result<(), String> {
    let valid = |e: Option<String>, allowed: &[&str]| e.map(|e| e.trim().to_string()).filter(|e| allowed.contains(&e.as_str()));
    let deep = valid(deep, &["low", "medium", "high", "xhigh"]);
    let fast = valid(fast, &["none", "low", "medium"]);
    if deep.is_none() && fast.is_none() {
        return Ok(());
    }
    let st = app.state::<crate::App>();
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    {
        let _one = crate::onboard::CONFIG_UPDATE.lock().unwrap();
        let mut cfg = crate::config::Config::load(&dir);
        if let Some(d) = &deep {
            cfg.main_effort = d.clone();
            cfg.deep_effort = d.clone();
        }
        if let Some(f) = &fast {
            cfg.effort = f.clone();
        }
        cfg.save(&dir).map_err(|e| e.to_string())?;
    }
    st.chatgpt.set_effort_overrides(deep, fast);
    Ok(())
}

fn save_models(app: &AppHandle, deep_model: Option<String>, fast_model: Option<String>) -> Result<(), String> {
    let st = app.state::<crate::App>();
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    {
        let _one = crate::onboard::CONFIG_UPDATE.lock().unwrap();
        let mut cfg = crate::config::Config::load(&dir);
        if let Some(d) = deep_model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cfg.chatgpt_model = d.to_string();
        }
        if let Some(f) = fast_model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cfg.chatgpt_fast_model = f.to_string();
        }
        cfg.save(&dir).map_err(|e| e.to_string())?;
    }
    st.chatgpt.set_model_overrides(deep_model, fast_model);
    let _ = app.emit("chatgpt:changed", ());
    Ok(())
}

#[tauri::command]
pub async fn chatgpt_models(app: AppHandle) -> Result<ChatGptModelsResult, String> {
    models_checked(&app).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn chatgpt_set_models(
    app: AppHandle, deep_model: Option<String>, fast_model: Option<String>, codex_model: Option<String>, codex_effort: Option<String>,
    deep_effort: Option<String>, fast_effort: Option<String>,
) -> Result<(), String> {
    save_efforts(&app, deep_effort, fast_effort)?;
    if let Some(m) = codex_model {
        save_codex_model(&app, &m)?;
    }
    if let Some(e) = codex_effort {
        save_codex_effort(&app, &e)?;
    }
    save_models(&app, deep_model, fast_model)
}

pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "chatgpt_setup",
            "description": "让用户用 ChatGPT 账号（Plus / Pro）登录 Fairy，之后主对话、快捷/轻量后台任务（Responses API）以及官方 Codex 后台任务都会优先用他的 ChatGPT 套餐额度，额度用完时自动回退到已配置的 API Key。调用后会在你这条回复下面显示一张「Continue with ChatGPT」卡片，用户点了才会打开浏览器授权；别说成已经连好。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "chatgpt_disconnect",
            "description": "断开 ChatGPT 账号（用户明确要求时）：撤销 Fairy 的授权并删除本地令牌。",
            "parameters": {"type": "object", "properties": {}}
        }}),
    ]
}

pub fn run_tool(app: &AppHandle, name: &str) -> String {
    let st = app.state::<crate::App>();
    match name {
        "chatgpt_setup" => {
            let s = st.chatgpt.status();
            if s.signed_in && s.plan_usage {
                format!("已经用 ChatGPT 账号 {} 登录了，卡片里可以查看用量或断开。", s.email)
            } else {
                "已在回复下面放了「Continue with ChatGPT」卡片：用户点一下会在浏览器里打开 OpenAI 的授权页，登录并允许使用套餐额度就好。".into()
            }
        }
        "chatgpt_disconnect" => {
            let http = http(&st.cfg);
            tauri::async_runtime::block_on(st.chatgpt.sign_out(&http));
            let _ = app.emit("chatgpt:changed", ());
            "已断开 ChatGPT 账号，撤销了授权并删除了本地令牌。".into()
        }
        _ => format!("工具 {name} 不可用。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636 appendix B.
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn callback_query_is_read() {
        let q = callback_query("GET /auth/callback?code=abc&scope=chatgpt.tokens.use.direct+email&state=s%2F1&client_id=oaiapp_9 HTTP/1.1").unwrap();
        assert_eq!(q["code"], "abc");
        assert_eq!(q["state"], "s/1");
        assert_eq!(q["scope"], "chatgpt.tokens.use.direct email");
        assert_eq!(q["client_id"], "oaiapp_9");
        assert!(callback_query("GET /favicon.ico HTTP/1.1").is_none());
        assert_eq!(enc("openid profile"), "openid%20profile");
        assert_eq!(enc("http://127.0.0.1:1455/auth/callback"), "http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback");
    }

    fn jwt(claims: Value) -> String {
        format!("e30.{}.sig", b64url(claims.to_string().as_bytes()))
    }

    #[test]
    fn id_token_checks() {
        let good = jwt(json!({"iss": ISSUER, "aud": "oaiapp_1", "exp": now() + 600, "nonce": "n1", "email": "a@b.c", "sub": "u"}));
        assert_eq!(check_id_token(&good, "oaiapp_1", "n1").unwrap()["email"], "a@b.c");
        assert!(check_id_token(&good, "oaiapp_2", "n1").is_err());
        assert!(check_id_token(&good, "oaiapp_1", "n2").is_err());
        let other = jwt(json!({"iss": "https://evil.example", "aud": "oaiapp_1", "exp": now() + 600, "nonce": "n1"}));
        assert!(check_id_token(&other, "oaiapp_1", "n1").is_err());
        let old = jwt(json!({"iss": ISSUER, "aud": ["oaiapp_1"], "exp": 1000, "nonce": "n1"}));
        assert!(check_id_token(&old, "oaiapp_1", "n1").is_err());
    }

    #[test]
    fn tokens_are_taken_and_cleared() {
        let mut s = Stored { host_id: "urn:uuid:x".into(), client_id: "oaiapp_1".into(), ..Default::default() };
        apply_tokens(&mut s, &json!({"access_token": "a", "refresh_token": "r", "id_token": "i", "expires_in": 3600, "scope": "openid chatgpt.tokens.use.direct"}));
        assert!(s.signed_in() && s.plan_usage() && s.expires_at > now() + 3500);
        // A refresh without a new id token keeps the old one; the refresh token rotates.
        apply_tokens(&mut s, &json!({"access_token": "a2", "refresh_token": "r2", "expires_in": 3600}));
        assert_eq!((s.access_token.as_str(), s.refresh_token.as_str(), s.id_token.as_str()), ("a2", "r2", "i"));
        s.clear_tokens();
        assert!(!s.signed_in());
        assert_eq!((s.host_id.as_str(), s.client_id.as_str()), ("urn:uuid:x", "oaiapp_1"));
        assert!(refresh_is_dead("refresh_token_reused") && !refresh_is_dead("temporarily_unavailable"));
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    fn parses_siwc_models_and_picks_defaults() {
        let siwc = json!({
            "models": [
                {"slug": "internal-hidden", "display_name": "Hidden", "visibility": "hide"},
                {"slug": "gpt-5.4-codex", "display_name": "GPT-5.4 Codex", "visibility": "list"},
                {"slug": "gpt-5.4", "display_name": "GPT-5.4", "visibility": "list"},
                {"slug": "gpt-5.4-mini", "display_name": "GPT-5.4 Mini", "visibility": "list"},
                {"slug": "gpt-5.4", "display_name": "Dup", "visibility": "list"}
            ]
        });
        let models = parse_models_response(&siwc);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].slug, "gpt-5.4-codex");
        assert_eq!(models[1].slug, "gpt-5.4");
        assert_eq!(models[2].slug, "gpt-5.4-mini");
        assert_eq!(pick_default_models(&models), ("gpt-5.4".into(), "gpt-5.4-mini".into()));

        let fallback = json!({
            "data": [
                {"id": "text-embedding-3-large"},
                {"id": "gpt-6.2-astra"},
                {"id": "gpt-6-luna"}
            ]
        });
        let models2 = parse_models_response(&fallback);
        assert_eq!(models2.len(), 2);
        assert_eq!(pick_default_models(&models2), ("gpt-6.2-astra".into(), "gpt-6-luna".into()));

        // The plan's catalog has the chosen defaults: they win over the guess.
        let catalog = parse_models_response(&json!({"data": [
            {"id": "gpt-6.2-astra"}, {"id": "gpt-6.2-sol"}, {"id": "gpt-6.1-terra"}, {"id": "gpt-6-luna"}
        ]}));
        assert_eq!(pick_default_models(&catalog), (DEFAULT_DEEP_MODEL.into(), DEFAULT_FAST_MODEL.into()));
    }
}
