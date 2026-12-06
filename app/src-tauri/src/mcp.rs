//! Fairy's native MCP client. Configuration and live connections are local to the app.
use futures_util::{StreamExt, stream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tokio::time::timeout;

pub const USER_ONLY: &[&str] = &["mcp_add", "mcp_remove", "mcp_toggle"];
pub const DIRECT_LIMIT: usize = 20;
pub const SEARCH: &str = "mcp_search_tools";
pub const CALENDAR_TOOLS: &[&str] = &["calendar_list_events", "calendar_check_conflicts"];

const KEYCHAIN: &str = "com.rikka.agent.mcp";
const PLACEHOLDER: &str = "$keychain:";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const PROTOCOL: &str = "2025-11-25";

type Result<T> = std::result::Result<T, String>;
type Strings = BTreeMap<String, String>;

#[derive(Default, Deserialize, Serialize)]
struct Config {
    #[serde(default, rename = "mcpServers")]
    servers: BTreeMap<String, ServerConfig>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
struct ServerConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    transport: Option<Transport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: Strings,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    headers: Strings,
    enabled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Stdio,
    Http,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            transport: None,
            command: None,
            args: Vec::new(),
            env: Strings::new(),
            url: None,
            headers: Strings::new(),
            enabled: true,
        }
    }
}

impl ServerConfig {
    fn transport(&self) -> Transport {
        self.transport.unwrap_or(if self.url.is_some() {
            Transport::Http
        } else {
            Transport::Stdio
        })
    }

    fn validate(&self) -> Result<()> {
        match self.transport() {
            Transport::Stdio if self.command.as_deref().is_none_or(|s| s.trim().is_empty()) => {
                return Err("stdio MCP 服务器需要 command。".into());
            }
            Transport::Http => {
                let url = parse_url(self.url.as_deref())?;
                if url_has_credentials(&url) {
                    return Err("请用 Keychain 请求头提供 MCP 凭据。".into());
                }
            }
            _ => {}
        }
        self.validate_credentials()
    }

    fn validate_credentials(&self) -> Result<()> {
        for (key, value) in self.env.iter().chain(&self.headers) {
            if credential_key(key) && !value.contains(PLACEHOLDER) {
                return Err("请在 mcp_servers.json 中使用 $keychain:<name> 引用凭据。".into());
            }
            substitute(value, |_| Ok(String::new()))?;
        }
        Ok(())
    }

    fn credentials(&self) -> Result<Credentials> {
        let mut secrets = Strings::new();
        let mut resolve = |values: &Strings| {
            values.iter().map(|(key, value)| {
                let value = substitute(value, |name| {
                    if let Some(secret) = secrets.get(name) {
                        return Ok(secret.clone());
                    }
                    let secret = key_entry(name)?.get_password()
                        .map_err(|_| format!("无法读取 MCP Keychain 凭据「{name}」。"))?;
                    secrets.insert(name.into(), secret.clone());
                    Ok(secret)
                })?;
                Ok((key.clone(), value))
            }).collect::<Result<Strings>>()
        };
        let values = match self.transport() {
            Transport::Stdio => resolve(&self.env)?,
            Transport::Http => resolve(&self.headers)?,
        };
        Ok(Credentials { values, secrets: secrets.into_values().collect() })
    }

    fn uses_secret(&self, name: &str) -> bool {
        self.env.values().chain(self.headers.values()).any(|value| {
            let mut used = false;
            let _ = substitute(value, |key| {
                used |= key == name;
                Ok(String::new())
            });
            used
        })
    }
}

struct Credentials {
    values: Strings,
    secrets: Vec<String>,
}

fn secret_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')
}

fn substitute(value: &str, mut lookup: impl FnMut(&str) -> Result<String>) -> Result<String> {
    let mut rest = value;
    let mut resolved = String::new();
    while let Some((prefix, suffix)) = rest.split_once(PLACEHOLDER) {
        let end = suffix.find(|ch| !secret_char(ch)).unwrap_or(suffix.len());
        if end == 0 {
            return Err("MCP Keychain 占位符缺少名称。".into());
        }
        resolved.push_str(prefix);
        resolved.push_str(&lookup(&suffix[..end])?);
        rest = &suffix[end..];
    }
    resolved.push_str(rest);
    Ok(resolved)
}

fn key_entry(name: &str) -> Result<keyring::Entry> {
    if name.is_empty() || !name.chars().all(secret_char) {
        return Err("MCP Keychain 名称只能使用字母、数字、点、下划线和连字符。".into());
    }
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return Err("此平台未启用 MCP 系统钥匙串。".into());
    }
    keyring::Entry::new(KEYCHAIN, name).map_err(|_| "无法打开 MCP 系统钥匙串。".into())
}

fn redact_text(text: &str, secrets: &[String]) -> String {
    let mut secrets: Vec<_> = secrets.iter().filter(|secret| !secret.is_empty()).collect();
    secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
    secrets.into_iter().fold(text.to_owned(), |text, secret| text.replace(secret, "[redacted]"))
}

fn redact(value: Value, secrets: &[String]) -> Value {
    match value {
        Value::String(s) => Value::String(redact_text(&s, secrets)),
        Value::Array(values) => Value::Array(values.into_iter().map(|v| redact(v, secrets)).collect()),
        Value::Object(values) => Value::Object(values.into_iter().map(|(k, v)| {
            (redact_text(&k, secrets), redact(v, secrets))
        }).collect()),
        other => other,
    }
}

fn parse_url(url: Option<&str>) -> Result<reqwest::Url> {
    url.and_then(|url| reqwest::Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| "HTTP MCP 服务器需要有效的 HTTP(S) URL。".into())
}

fn url_has_credentials(url: &reqwest::Url) -> bool {
    !url.username().is_empty() || url.password().is_some() || url.query_pairs().any(|(key, _)| credential_key(&key))
}

fn load(path: &Path) -> Result<Config> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|err| format!("mcp_servers.json 格式错误（第 {} 行）。", err.line())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(_) => Err("无法读取 mcp_servers.json。".into()),
    }
}

fn save(path: &Path, config: &Config) -> Result<()> {
    for server in config.servers.values() {
        server.validate_credentials()?;
    }
    let parent = path.parent().ok_or("MCP 配置目录无效。")?;
    std::fs::create_dir_all(parent).map_err(|_| "无法创建 MCP 配置目录。")?;
    let bytes = serde_json::to_vec_pretty(config).map_err(|_| "MCP 配置无法编码。")?;
    let tmp = parent.join(format!(".mcp_servers.{}.tmp", std::process::id()));
    let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|_| "无法保存 mcp_servers.json。".into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolDescription {
    name: String,
    #[serde(default)]
    description: Option<String>,
    input_schema: Value,
    #[serde(default)]
    annotations: Annotations,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Annotations {
    read_only_hint: Option<bool>,
    destructive_hint: Option<bool>,
}

fn read_only(name: &str, annotations: &Annotations) -> bool {
    if annotations.destructive_hint == Some(true) || annotations.read_only_hint == Some(false) {
        return false;
    }
    let name = name.to_ascii_lowercase();
    annotations.read_only_hint == Some(true)
        || ["get_", "list_", "search_", "read_", "query_", "find_", "fetch_", "describe_"]
            .iter().any(|prefix| name.starts_with(prefix))
}

fn namespaced(server: &str, tool: &str) -> String {
    let sanitize = |s: &str| {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect::<String>()
    };
    let name = format!("mcp__{}__{}", sanitize(server), sanitize(tool));
    if name.len() <= 64 {
        return name;
    }
    // Function names have a 64-character provider limit.
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(serde_json::to_vec(&(server, tool)).unwrap());
    format!("{}_{:016x}", &name[..47], u64::from_be_bytes(digest[..8].try_into().unwrap()))
}

#[derive(PartialEq)]
pub struct Tool {
    server: String,
    remote_name: String,
    pub name: String,
    description: String,
    schema: Value,
    pub read_only: bool,
    explicitly_read_only: bool,
}

impl Tool {
    pub fn definition(&self) -> Value {
        json!({"type": "function", "function": {
            "name": self.name, "description": self.description, "parameters": self.schema
        }})
    }
}

fn tracker_tool(tools: &[Arc<Tool>], name: &str) -> Result<Arc<Tool>> {
    let mut matches = tools.iter().filter(|tool| tool.remote_name == name || tool.name == name);
    let Some(tool) = matches.next().filter(|_| matches.next().is_none()) else {
        return Err("找不到唯一的 MCP 工具。".into());
    };
    if !(tool.read_only && tool.explicitly_read_only) {
        return Err("持续跟踪只允许明确标记为只读的 MCP 工具。".into());
    }
    Ok(tool.clone())
}

#[cfg(test)]
pub(crate) fn tracker_tool_allowed(read_only: Option<bool>, destructive: Option<bool>) -> bool {
    let annotations = Annotations { read_only_hint: read_only, destructive_hint: destructive };
    tracker_tool(&[Arc::new(Tool {
        server: "test".into(),
        remote_name: "list_items".into(),
        name: namespaced("test", "list_items"),
        description: String::new(),
        schema: json!({}),
        read_only: self::read_only("list_items", &annotations),
        explicitly_read_only: read_only == Some(true),
    })], "list_items").is_ok()
}

struct Server {
    config: ServerConfig,
    connection: Option<Connection>,
    tools: Vec<Arc<Tool>>,
    attempted: bool,
    error: Option<String>,
}

impl Server {
    fn new(config: ServerConfig) -> Self {
        Self { config, connection: None, tools: Vec::new(), attempted: false, error: None }
    }

    async fn connection(&mut self, client: &reqwest::Client) -> Result<(&mut Connection, bool)> {
        let config = self.config.clone();
        let credentials = tokio::task::spawn_blocking(move || config.credentials()).await
            .map_err(|_| "MCP 凭据读取中断。")??;
        let reconnected = self.connection.as_mut().is_none_or(|conn| !conn.reusable(&credentials));
        if reconnected {
            self.connection = None;
            self.connection = Some(Connection::open(&self.config, client, credentials).await?);
        }
        Ok((self.connection.as_mut().unwrap(), reconnected))
    }

    async fn discover(&mut self, name: &str, client: &reqwest::Client) {
        self.attempted = true;
        self.error = None;
        match timeout(REQUEST_TIMEOUT, self.discover_tools(name, client)).await {
            Ok(Ok(tools)) => {
                // Unchanged definitions can still be used by calls waiting for the manager lock.
                if self.tools != tools {
                    self.tools = tools;
                }
            }
            outcome => {
                self.tools.clear();
                self.connection = None;
                self.error = Some(match outcome {
                    Ok(Err(error)) => error,
                    _ => "MCP 工具发现超时。".into(),
                });
            }
        }
    }

    async fn discover_tools(&mut self, name: &str, client: &reqwest::Client) -> Result<Vec<Arc<Tool>>> {
        self.config.validate()?;
        let (connection, _) = self.connection(client).await?;
        connection.discover_tools(name).await
    }
}

enum Wire {
    Stdio { child: Child, stdin: ChildStdin, stdout: BufReader<ChildStdout> },
    Http { client: reqwest::Client, url: reqwest::Url, headers: HeaderMap, session: Option<HeaderValue> },
}

struct Connection {
    wire: Wire,
    credentials: Credentials,
    protocol: Option<String>,
    next_id: u64,
}

impl Connection {
    async fn discover_tools(&mut self, name: &str) -> Result<Vec<Arc<Tool>>> {
        let mut tools = Vec::new();
        let mut params = json!({});
        let mut cursors = BTreeSet::new();
        loop {
            let page = self.request("tools/list", params).await?;
            let page_tools = page["tools"].as_array().ok_or("MCP tools/list 缺少工具数组。")?;
            for raw_tool in page_tools {
                let tool: ToolDescription = serde_json::from_value(raw_tool.clone())
                    .map_err(|_| "MCP 服务器返回了无效的工具定义。")?;
                if tool.name.is_empty() || redact_text(&tool.name, &self.credentials.secrets) != tool.name {
                    continue;
                }
                tools.push(Arc::new(Tool {
                    server: name.into(),
                    name: namespaced(name, &tool.name),
                    description: redact_text(tool.description.as_deref().unwrap_or_default(), &self.credentials.secrets),
                    schema: redact(tool.input_schema, &self.credentials.secrets),
                    read_only: read_only(&tool.name, &tool.annotations),
                    explicitly_read_only: tool.annotations.read_only_hint == Some(true),
                    remote_name: tool.name,
                }));
            }
            let Some(cursor) = page["nextCursor"].as_str().filter(|cursor| !cursor.is_empty()) else {
                return Ok(tools);
            };
            if cursors.len() >= 100 || !cursors.insert(cursor.to_owned()) {
                return Err("MCP tools/list 分页异常。".into());
            }
            params = json!({"cursor": cursor});
        }
    }
    async fn open(config: &ServerConfig, client: &reqwest::Client, credentials: Credentials) -> Result<Self> {
        let wire = match config.transport() {
            Transport::Stdio => {
                let mut command = Command::new(config.command.as_deref().ok_or("MCP 缺少 command。")?);
                command.args(&config.args).envs(&credentials.values)
                    .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
                #[cfg(target_os = "macos")]
                if !credentials.values.contains_key("PATH") {
                    // Finder-launched apps may not inherit the user's Homebrew PATH.
                    let inherited = std::env::var_os("PATH").unwrap_or_default();
                    let paths = std::env::split_paths(&inherited)
                        .chain([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
                    if let Ok(path) = std::env::join_paths(paths) {
                        command.env("PATH", path);
                    }
                }
                let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn()
                    .map_err(|_| "无法启动 MCP stdio 服务器。")?;
                let stdin = child.stdin.take().ok_or("MCP 缺少 stdin。")?;
                let stdout = BufReader::new(child.stdout.take().ok_or("MCP 缺少 stdout。")?);
                Wire::Stdio { child, stdin, stdout }
            }
            Transport::Http => {
                let mut headers = HeaderMap::new();
                for (name, value) in &credentials.values {
                    let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| "MCP HTTP 请求头名称无效。")?;
                    let mut value = HeaderValue::from_str(value).map_err(|_| "MCP HTTP 请求头值无效。")?;
                    value.set_sensitive(true);
                    headers.insert(name, value);
                }
                Wire::Http { client: client.clone(), url: parse_url(config.url.as_deref())?, headers, session: None }
            }
        };
        let mut connection = Self { wire, credentials, protocol: None, next_id: 1 };
        let init = connection.request("initialize", json!({
            "protocolVersion": PROTOCOL, "capabilities": {},
            "clientInfo": {"name": "Fairy", "version": env!("CARGO_PKG_VERSION")}
        })).await?;
        let protocol = init["protocolVersion"].as_str()
            .filter(|version| matches!(*version, PROTOCOL | "2025-06-18" | "2025-03-26" | "2024-11-05"))
            .ok_or("MCP 服务器选择了不支持的协议版本。")?;
        connection.protocol = Some(protocol.to_owned());
        connection.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}), None).await?;
        Ok(connection)
    }

    fn reusable(&mut self, credentials: &Credentials) -> bool {
        let alive = match &mut self.wire {
            Wire::Stdio { child, .. } => matches!(child.try_wait(), Ok(None)),
            Wire::Http { .. } => true,
        };
        alive && self.credentials.values == credentials.values && self.credentials.secrets == credentials.secrets
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}), Some(id))
            .await?.ok_or("MCP 服务器没有返回请求结果。")?;
        if let Some(result) = response.get("result") {
            return Ok(result.clone());
        }
        let message = response["error"]["message"].as_str().unwrap_or("MCP JSON-RPC 请求失败。");
        Err(redact_text(message, &self.credentials.secrets).chars().take(500).collect())
    }

    async fn send(&mut self, message: Value, id: Option<u64>) -> Result<Option<Value>> {
        match &mut self.wire {
            Wire::Stdio { child, stdin, stdout } => {
                if !matches!(child.try_wait(), Ok(None)) {
                    return Err("MCP stdio 服务器已退出。".into());
                }
                let mut line = serde_json::to_vec(&message).map_err(|_| "MCP 请求无法编码。")?;
                line.push(b'\n');
                stdin.write_all(&line).await.map_err(|_| "无法写入 MCP stdin。")?;
                stdin.flush().await.map_err(|_| "无法刷新 MCP stdin。")?;
                let Some(id) = id else { return Ok(None) };
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let size = stdout.take(MAX_MESSAGE as u64 + 1).read_until(b'\n', &mut line)
                        .await.map_err(|_| "无法读取 MCP stdout。")?;
                    if size == 0 || size > MAX_MESSAGE {
                        return Err("MCP stdio 输出已关闭或超过大小限制。".into());
                    }
                    let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
                    if is_response(&value, id) {
                        return Ok(Some(value));
                    }
                    if let (Some(method), Some(request_id)) = (value["method"].as_str(), value.get("id")) {
                        let reply = if method == "ping" {
                            json!({"jsonrpc":"2.0", "id":request_id, "result":{}})
                        } else {
                            json!({"jsonrpc":"2.0", "id":request_id, "error":{"code":-32601, "message":"Method not found"}})
                        };
                        stdin.write_all(format!("{reply}\n").as_bytes()).await.map_err(|_| "无法写入 MCP stdin。")?;
                    }
                }
            }
            Wire::Http { client, url, headers, session } => {
                let mut headers = headers.clone();
                headers.remove("mcp-session-id");
                headers.remove("mcp-protocol-version");
                if let Some(version) = &self.protocol {
                    headers.insert("mcp-protocol-version", HeaderValue::from_str(version).unwrap());
                }
                if let Some(session) = session.as_ref() {
                    headers.insert("mcp-session-id", session.clone());
                }
                headers.insert("content-type", HeaderValue::from_static("application/json"));
                headers.insert("accept", HeaderValue::from_static("application/json, text/event-stream"));
                let response = client.post(url.clone()).headers(headers).json(&message).send().await
                    .map_err(|_| "MCP HTTP 请求失败。")?;
                if !response.status().is_success() {
                    return Err(format!("MCP HTTP 状态 {}。", response.status().as_u16()));
                }
                if let Some(mut returned) = response.headers().get("mcp-session-id").cloned() {
                    returned.set_sensitive(true);
                    *session = Some(returned);
                }
                let Some(id) = id else { return Ok(None) };
                read_http(response, id).await.map(Some)
            }
        }
    }
}

fn is_response(message: &Value, id: u64) -> bool {
    message["jsonrpc"] == "2.0" && message["id"].as_u64() == Some(id) && message.get("method").is_none()
        && (message.get("result").is_some() || message.get("error").is_some())
}

#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl Sse {
    fn push(&mut self, chunk: &[u8], id: u64) -> Result<Option<Value>> {
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            self.line.extend_from_slice(part);
            if self.line.len() + self.data.len() > MAX_MESSAGE {
                return Err("MCP SSE 事件超过大小限制。".into());
            }
            if !part.ends_with(b"\n") {
                continue;
            }
            self.line.pop();
            if self.line.ends_with(b"\r") {
                self.line.pop();
            }
            if self.line.is_empty() {
                if let Some(response) = self.event(id) {
                    return Ok(Some(response));
                }
            } else if let Some(data) = self.line.strip_prefix(b"data:") {
                self.data.extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.data.push(b'\n');
            }
            self.line.clear();
        }
        Ok(None)
    }

    fn event(&mut self, id: u64) -> Option<Value> {
        let data = std::mem::take(&mut self.data);
        serde_json::from_slice(&data).ok().filter(|value| is_response(value, id))
    }
}

async fn read_http(mut response: reqwest::Response, id: u64) -> Result<Value> {
    let sse = response.headers().get("content-type").and_then(|header| header.to_str().ok())
        .is_some_and(|header| header.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("text/event-stream"));
    let mut events = Sse::default();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "无法读取 MCP HTTP 响应。")? {
        if sse {
            if let Some(value) = events.push(&chunk, id)? {
                return Ok(value);
            }
        } else {
            if body.len() + chunk.len() > MAX_MESSAGE {
                return Err("MCP HTTP 响应超过大小限制。".into());
            }
            body.extend_from_slice(&chunk);
        }
    }
    let value = if sse {
        events.push(b"\n\n", id)?
    } else {
        serde_json::from_slice(&body).ok().filter(|value| is_response(value, id))
    };
    value.ok_or_else(|| "MCP HTTP 响应缺少匹配的 JSON-RPC 结果。".into())
}

struct State {
    servers: BTreeMap<String, Server>,
    config_error: Option<String>,
}

impl State {
    fn load(&mut self, path: &Path) -> Result<Config> {
        let config = load(path).inspect_err(|error| self.config_error = Some(error.clone()))?;
        self.config_error = None;
        self.apply(&config);
        Ok(config)
    }

    fn apply(&mut self, config: &Config) {
        self.servers.retain(|name, _| config.servers.contains_key(name));
        for (name, config) in &config.servers {
            if self.servers.get(name).is_none_or(|server| server.config != *config) {
                self.servers.insert(name.clone(), Server::new(config.clone()));
            }
        }
    }

    fn list(&self) -> Value {
        let servers: Vec<_> = self.servers.iter().map(|(name, server)| json!({
            "name": name, "transport": server.config.transport(), "enabled": server.config.enabled,
            "tool_count": server.tools.len(), "error": server.error
        })).collect();
        json!({"servers": servers, "apple_calendar_native": cfg!(target_os = "macos"), "config_error": self.config_error})
    }
}

pub struct McpManager {
    path: PathBuf,
    client: std::result::Result<reqwest::Client, reqwest::Error>,
    state: Mutex<State>,
}

impl McpManager {
    pub fn new(config_dir: &Path) -> Self {
        let path = config_dir.join("mcp_servers.json");
        let mut state = State { servers: BTreeMap::new(), config_error: None };
        let _ = state.load(&path);
        Self {
            path,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(REQUEST_TIMEOUT)
                .build(),
            state: Mutex::new(state),
        }
    }

    fn client(&self) -> Result<&reqwest::Client> {
        self.client.as_ref().map_err(|_| "无法初始化 MCP HTTP 客户端。".into())
    }

    /// Open enabled configured servers lazily on Fairy's first clean user turn.
    pub async fn discover_pending(&self) {
        let Ok(client) = self.client() else { return };
        let mut state = self.state.lock().await;
        stream::iter(state.servers.iter_mut().filter(|(_, server)| server.config.enabled && !server.attempted))
            .for_each_concurrent(4, |(name, server)| server.discover(name, client)).await;
    }

    pub async fn tools(&self) -> Vec<Arc<Tool>> {
        let state = self.state.lock().await;
        let mut unique = BTreeMap::new();
        for tool in state.servers.values().filter(|server| server.config.enabled).flat_map(|server| &server.tools) {
            unique.entry(&tool.name).and_modify(|tool| *tool = None).or_insert_with(|| Some(tool.clone()));
        }
        unique.into_values().flatten().collect()
    }

    pub(crate) async fn tracker_tool(&self, server_name: &str, tool_name: &str) -> Result<Arc<Tool>> {
        let client = self.client()?;
        let mut state = self.state.lock().await;
        let server = state.servers.get_mut(server_name).filter(|server| server.config.enabled)
            .ok_or("找不到已启用的 MCP 服务器。")?;
        // Recheck annotations before each unattended call, even on an open session.
        server.discover(server_name, client).await;
        if server.error.is_some() {
            return Err("无法读取 MCP 工具列表。".into());
        }
        tracker_tool(&server.tools, tool_name)
    }

    pub async fn call(&self, tool: &Arc<Tool>, args: Value) -> Result<Value> {
        if !args.is_object() {
            return Err("MCP 工具参数必须是对象。".into());
        }
        let client = self.client()?;
        let mut state = self.state.lock().await;
        let server = state.servers.get_mut(&tool.server)
            .filter(|server| server.config.enabled && server.tools.iter().any(|cached| Arc::ptr_eq(cached, tool)))
            .ok_or("MCP 工具已更新或停用，请重新选择工具。")?;
        let result = timeout(REQUEST_TIMEOUT, async {
            let (connection, reconnected) = server.connection(client).await?;
            if reconnected {
                let discovered = connection.discover_tools(&tool.server).await?;
                // A restart can change a tool's schema or safety annotations.
                let mut matching = discovered.iter().filter(|new| new.name == tool.name);
                if matching.next() != Some(tool) || matching.next().is_some() {
                    server.tools = discovered;
                    return Err("MCP 工具定义已变化，请重新选择工具。".into());
                }
            }
            let result = connection.request("tools/call", json!({"name": tool.remote_name, "arguments": args})).await?;
            Ok(redact(result, &connection.credentials.secrets))
        }).await.unwrap_or_else(|_| Err("MCP 工具调用超时。".into()));
        if result.is_err() {
            // Never replay a call after a disconnect or an expired HTTP session.
            server.connection = None;
        }
        result
    }

    async fn refresh(&self, name: Option<&str>) -> Result<Value> {
        let mut state = self.state.lock().await;
        state.load(&self.path)?;
        if let Some(name) = name {
            if !state.servers.get(name).is_some_and(|server| server.config.enabled) {
                return Err("找不到已启用的 MCP 服务器。".into());
            }
        }
        let client = self.client()?;
        stream::iter(state.servers.iter_mut().filter(|(key, server)| server.config.enabled && name.is_none_or(|name| key.as_str() == name)))
            .for_each_concurrent(4, |(name, server)| async move {
                server.connection = None;
                server.discover(name, client).await;
            }).await;
        Ok(state.list())
    }

    /// Credentials come from the local password form. The model receives only the account name.
    pub async fn save_secret(&self, name: &str, value: String) -> Result<()> {
        if value.trim().is_empty() {
            return Err("请输入凭据。".into());
        }
        let mut state = self.state.lock().await;
        if !state.servers.values().any(|server| server.config.uses_secret(name)) {
            return Err("当前 MCP 配置没有引用这个凭据。".into());
        }
        let name = name.to_owned();
        let account = name.clone();
        tokio::task::spawn_blocking(move || {
            key_entry(&account)?.set_password(&value).map_err(|_| "无法保存 MCP Keychain 凭据。".to_string())
        }).await.map_err(|_| "MCP 凭据保存中断。")??;
        for server in state.servers.values_mut().filter(|server| server.config.uses_secret(&name)) {
            server.connection = None;
            server.tools.clear();
            server.attempted = false;
            server.error = None;
        }
        Ok(())
    }

    pub async fn manage(&self, tool: &str, args: &Value) -> Result<ManagementResult> {
        let name = args["name"].as_str().filter(|name| !name.trim().is_empty());
        let mut result = ManagementResult { value: Value::Null, secret: None };
        match tool {
            "mcp_list" => result.value = self.state.lock().await.list(),
            "mcp_presets" => result.value = presets(),
            "mcp_refresh" => result.value = self.refresh(name).await?,
            "mcp_add" | "mcp_remove" | "mcp_toggle" => {
                let mut state = self.state.lock().await;
                let mut config = state.load(&self.path)?;
                let secret = args["secret_name"].as_str();
                let removed_secret = match tool {
                    "mcp_add" => {
                        if args["preset"] == "apple-calendar" {
                            result.value = json!({"apple_calendar_native": cfg!(target_os = "macos"), "message": calendar_availability()});
                            return Ok(result);
                        }
                        let (name, server) = add_config(args)?;
                        if let Some(secret) = secret {
                            if !server.uses_secret(secret) {
                                return Err("服务器的请求头或环境变量必须引用这个 Keychain 名称。".into());
                            }
                            key_entry(secret)?;
                            result.secret = Some(secret.to_owned());
                        }
                        config.servers.insert(name.clone(), server);
                        result.value = json!({"name": name, "saved": true});
                        None
                    }
                    "mcp_remove" => {
                        let name = name.ok_or("缺少 MCP 服务器名称。")?;
                        let removed = config.servers.remove(name).ok_or("找不到 MCP 服务器。")?;
                        if let Some(secret) = secret {
                            if !removed.uses_secret(secret) || config.servers.values().any(|server| server.uses_secret(secret)) {
                                return Err("只能删除此服务器独用的 Keychain 凭据。".into());
                            }
                            key_entry(secret)?;
                        }
                        result.value = json!({"name": name, "removed": true});
                        secret
                    }
                    _ => {
                        let name = name.ok_or("缺少 MCP 服务器名称。")?;
                        let enabled = args["enabled"].as_bool().ok_or("请提供 enabled。")?;
                        config.servers.get_mut(name).ok_or("找不到 MCP 服务器。")?.enabled = enabled;
                        result.value = json!({"name": name, "enabled": enabled});
                        None
                    }
                };
                save(&self.path, &config)?;
                state.apply(&config);
                if let Some(secret) = removed_secret {
                    let secret = secret.to_owned();
                    let deleted = tokio::task::spawn_blocking(move || {
                        matches!(key_entry(&secret).map(|entry| entry.delete_credential()), Ok(Ok(()) | Err(keyring::Error::NoEntry)))
                    }).await.unwrap_or(false);
                    result.value["keychain_deleted"] = json!(deleted);
                }
            }
            _ => return Err("未知的 MCP 管理工具。".into()),
        }
        Ok(result)
    }
}

pub struct ManagementResult {
    pub value: Value,
    pub secret: Option<String>,
}

fn add_config(args: &Value) -> Result<(String, ServerConfig)> {
    let preset = args["preset"].as_str();
    let name = args["name"].as_str().or(preset).map(str::trim).filter(|name| !name.is_empty())
        .ok_or("缺少 MCP 服务器名称。")?;
    let from_args: ServerConfig = serde_json::from_value(args.clone())
        .map_err(|_| "MCP 服务器配置无效。")?;
    let server = match preset {
        None => from_args,
        Some("github" | "notion") => {
            let url = if preset == Some("github") { "https://api.githubcopilot.com/mcp/" } else { "https://mcp.notion.com/mcp" };
            let secret = args["secret_name"].as_str().unwrap_or(preset.unwrap());
            ServerConfig {
                url: Some(url.into()),
                headers: Strings::from([("Authorization".into(), format!("Bearer {PLACEHOLDER}{secret}"))]),
                enabled: from_args.enabled,
                ..Default::default()
            }
        }
        Some("filesystem" | "obsidian") => {
            let path = args["path"].as_str().filter(|path| Path::new(path).is_absolute())
                .ok_or("请提供可访问目录或 Obsidian 库的绝对路径。")?;
            let args = vec!["-y".into(), "@modelcontextprotocol/server-filesystem".into(), path.into()];
            let command = if cfg!(windows) { "npx.cmd" } else { "npx" };
            ServerConfig { command: Some(command.into()), args, enabled: from_args.enabled, ..Default::default() }
        }
        Some(_) => return Err("未知的 MCP 预设，请先查看 mcp_presets。".into()),
    };
    server.validate()?;
    Ok((name.into(), server))
}

fn credential_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace('-', "_");
    ["authorization", "cookie", "token", "password", "secret", "api_key", "apikey"]
        .iter().any(|part| key.contains(part))
}

/// Remove credential-shaped literal fields before an invalid model call can be
/// echoed into the conversation or included in an approval.
pub fn scrub_add_arguments(args: &mut Value) -> bool {
    let Some(args) = args.as_object_mut() else { return false };
    let mut scrubbed = args.remove("secret_value").is_some();
    if parse_url(args.get("url").and_then(Value::as_str)).is_ok_and(|url| url_has_credentials(&url)) {
        args.remove("url");
        scrubbed = true;
    }
    for field in ["headers", "env"] {
        if let Some(values) = args.get_mut(field).and_then(Value::as_object_mut) {
            values.retain(|key, value| {
                let sensitive = credential_key(key) && !value.as_str().is_some_and(|value| value.contains(PLACEHOLDER));
                scrubbed |= sensitive;
                !sensitive
            });
        }
    }
    scrubbed
}

fn function(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type": "function", "function": {
        "name": name, "description": description,
        "parameters": {"type":"object", "properties":properties, "required":required}
    }})
}

pub fn management_tools() -> Vec<Value> {
    let name = json!({"name":{"type":"string"}});
    vec![
        function("mcp_list", "查看 MCP 服务器、启用状态、工具数量和 Apple 日历可用性。", json!({}), &[]),
        function("mcp_presets", "列出可使用的 MCP 预设和设置要求。", json!({}), &[]),
        function("mcp_add", "添加或更新 MCP 服务器，需要用户确认。凭据请用 $keychain:<name>；提供 secret_name 会显示桌面密码表单。", json!({
            "name":{"type":"string"}, "preset":{"type":"string"}, "path":{"type":"string"},
            "transport":{"enum":["stdio","http"],"type":"string"}, "command":{"type":"string"},
            "args":{"type":"array","items":{"type":"string"}}, "url":{"type":"string"},
            "headers":{"type":"object","additionalProperties":{"type":"string"}},
            "env":{"type":"object","additionalProperties":{"type":"string"}},
            "enabled":{"type":"boolean"}, "secret_name":{"type":"string"}
        }), &[]),
        function("mcp_remove", "移除 MCP 服务器。可提供 secret_name 一并删除此服务器独用的凭据。", json!({
            "name":{"type":"string"}, "secret_name":{"type":"string"}
        }), &["name"]),
        function("mcp_toggle", "启用或停用 MCP 服务器。", json!({"name":{"type":"string"}, "enabled":{"type":"boolean"}}), &["name","enabled"]),
        function("mcp_refresh", "重新读取配置并刷新指定或全部启用服务器的 MCP 工具。", name, &[]),
    ]
}

pub fn search_tool() -> Value {
    function(SEARCH, "按功能、名字或服务器搜索已缓存的 MCP 工具，匹配工具会在下一轮提供。", json!({
        "query":{"type":"string","description":"关键词，如 list issues 或 github"}
    }), &["query"])
}

pub fn search(tools: &[Arc<Tool>], query: &str) -> Vec<String> {
    let query = query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    if terms.is_empty() {
        return Vec::new();
    }
    tools.iter().filter(|tool| {
        let text = format!("{} {} {} {}", tool.name, tool.server, tool.remote_name, tool.description).to_lowercase();
        terms.iter().all(|term| text.contains(term))
    }).take(DIRECT_LIMIT).map(|tool| tool.name.clone()).collect()
}

fn presets() -> Value {
    json!([
        {"name":"apple-calendar", "setup":calendar_availability()},
        {"name":"obsidian", "setup":"填写 Obsidian 库的绝对路径（path）。使用 filesystem MCP，需要 npx。"},
        {"name":"notion", "setup":"使用 Notion MCP 的 OAuth Bearer 凭据，填入本地密码表单。"},
        {"name":"github", "setup":"使用 GitHub MCP 的个人访问令牌，填入本地密码表单。"},
        {"name":"filesystem", "setup":"填写允许访问的绝对目录路径（path）。需要 npx。"}
    ])
}

fn calendar_availability() -> &'static str {
    if cfg!(target_os = "macos") {
        "Apple 日历已内置。首次读取时请在 macOS 提示中允许日历完整访问。"
    } else {
        "Apple 日历仅支持 macOS。可以添加 CalDAV 或 Google Calendar MCP 服务器。"
    }
}

pub fn calendar_tools() -> Vec<Value> {
    vec![
        function(CALENDAR_TOOLS[0], "读取 macOS Apple 日历事件。默认查询从现在起的 7 天。", json!({
            "days_ahead":{"type":"number","minimum":0,"maximum":366},
            "days_back":{"type":"number","minimum":0,"maximum":366}
        }), &[]),
        function(CALENDAR_TOOLS[1], "查看指定时间段与 macOS Apple 日历中哪些事件重叠。", json!({
            "start":{"type":"string","description":"RFC 3339 日期时间，含时区偏移"},
            "end":{"type":"string","description":"RFC 3339 日期时间，含时区偏移"}
        }), &["start","end"]),
    ]
}

pub async fn calendar_call(name: &str, args: &Value) -> Result<Value> {
    if !cfg!(target_os = "macos") {
        return Err(calendar_availability().into());
    }
    use chrono::{DateTime, Utc};
    let conflicts = name == CALENDAR_TOOLS[1];
    let (start, end) = if conflicts {
        let timestamp = |key: &str| {
            args[key].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis()).ok_or("请提供含时区的 RFC 3339 开始和结束时间。")
        };
        (timestamp("start")?, timestamp("end")?)
    } else {
        let days = |key: &str, default: f64| match args.get(key) {
            None => Ok(default),
            Some(value) => value.as_f64().filter(|days| (0.0..=366.0).contains(days))
                .ok_or("请填写 0 到 366 之间的天数。"),
        };
        let now = Utc::now().timestamp_millis();
        (now - (days("days_back", 0.0)? * 86_400_000.0) as i64,
         now + (days("days_ahead", 7.0)? * 86_400_000.0) as i64)
    };
    if start >= end || end - start > 732 * 86_400_000 {
        return Err("请提供非空的日历查询时间段，最多 732 天。".into());
    }
    let mut command = tokio::process::Command::new("/usr/bin/osascript");
    command.kill_on_drop(true).args(["-l", "JavaScript", "-e", CALENDAR_SCRIPT, "--"])
        .arg(start.to_string()).arg(end.to_string());
    let output = timeout(Duration::from_secs(8), command.output()).await
        .map_err(|_| "读取 Apple 日历超时。如果 macOS 显示了访问提示，请允许后重试。")?
        .map_err(|_| "无法启动系统日历读取程序。")?;
    if !output.status.success() {
        return Err("Apple 日历读取失败。请在系统设置 → 隐私与安全性 → 日历中检查 Fairy 的访问权限。".into());
    }
    let result: Value = serde_json::from_slice(&output.stdout).map_err(|_| "Apple 日历返回了无效数据。")?;
    let events = result["events"].as_array()
        .ok_or("请在系统设置 → 隐私与安全性 → 日历中为 Fairy 允许完整访问后重试。")?;
    Ok(if conflicts {
        json!({"has_conflict": !events.is_empty(), "events": events})
    } else {
        json!(events)
    })
}

// EventKit supplies individual recurring occurrences and honors calendar time zones.
const CALENDAR_SCRIPT: &str = r#"
function run(argv) {
    ObjC.import('EventKit');
    const eventsEntity = 0;
    const fullAccess = 3;
    const status = () => Number($.EKEventStore.authorizationStatusForEntityType(eventsEntity));
    const store = $.EKEventStore.alloc.init;
    if (status() === 0) {
        let answered = false;
        const completion = () => { answered = true; };
        if (store.respondsToSelector('requestFullAccessToEventsWithCompletion:')) {
            store.requestFullAccessToEventsWithCompletion(completion);
        } else {
            store.requestAccessToEntityTypeCompletion(eventsEntity, completion);
        }
        for (let i = 0; i < 28 && !answered && status() === 0; i++) delay(0.25);
    }
    if (status() !== fullAccess) return JSON.stringify({access: status()});

    const start = new Date(Number(argv[0]));
    const end = new Date(Number(argv[1]));
    const predicate = store.predicateForEventsWithStartDateEndDateCalendars(start, end, $());
    const found = ObjC.unwrap(store.eventsMatchingPredicate(predicate)) || [];
    const events = [];
    const text = value => value == null || value.isNil() ? '' : ObjC.unwrap(value);
    for (const event of found) {
        if (Number(event.status) === 3) continue; // EKEventStatusCanceled
        const from = ObjC.unwrap(event.startDate);
        const until = ObjC.unwrap(event.endDate);
        if (from < end && until > start) {
            events.push({
                calendar: text(event.calendar.title), title: text(event.title),
                start: from.toISOString(), end: until.toISOString(),
                location: text(event.location), notes: text(event.notes)
            });
        }
    }
    events.sort((a, b) => a.start.localeCompare(b.start));
    return JSON.stringify({events});
}
"#;

pub fn display(value: &Value) -> String {
    let text = value.to_string();
    if text.len() <= 32_000 {
        return text;
    }
    format!("{}\n[结果已截断]", &text[..text.floor_char_boundary(32_000)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_desktop_config_and_infers_transports() {
        let config: Config = serde_json::from_value(json!({"mcpServers": {
            "local": {"command":"npx", "args":["-y","example"], "env":{"TOKEN":"$keychain:example"}},
            "remote": {"url":"https://example.com/mcp", "headers":{"Authorization":"Bearer $keychain:remote"}},
            "disabled": {"transport":"http","url":"https://example.com/mcp","enabled":false}
        }})).unwrap();
        assert_eq!(config.servers["local"].transport(), Transport::Stdio);
        assert_eq!(config.servers["remote"].transport(), Transport::Http);
        assert_eq!(config.servers["disabled"].transport(), Transport::Http);
        assert!(config.servers["local"].enabled);
        assert!(!config.servers["disabled"].enabled);
        assert_eq!(config.servers["local"].args, ["-y", "example"]);
        assert!(config.servers.values().all(|server| server.validate().is_ok()));
        let encoded = serde_json::to_value(config).unwrap();
        assert!(encoded["mcpServers"]["local"].get("url").is_none());
        assert_eq!(encoded["mcpServers"]["remote"]["headers"]["Authorization"], "Bearer $keychain:remote");
    }

    #[test]
    fn substitutes_all_keychain_references_and_redacts_echoed_credentials() {
        let raw = "Bearer $keychain:api.token / $keychain:other-key_1";
        let mut names = Vec::new();
        let resolved = substitute(raw, |name| {
            names.push(name.to_owned());
            Ok(format!("sensitive-{name}"))
        }).unwrap();
        assert_eq!(names, ["api.token", "other-key_1"]);
        assert_eq!(resolved, "Bearer sensitive-api.token / sensitive-other-key_1");
        assert_eq!(substitute("literal", |_| panic!()).unwrap(), "literal");
        assert!(substitute("Bearer $keychain: ", |_| panic!()).is_err());
        assert!(substitute(raw, |_| Err("unavailable".into())).is_err());
        assert_eq!(redact(json!({"key-sensitive-api.token":[resolved]}), &[
            "sensitive".into(), "sensitive-api.token".into(), "sensitive-other-key_1".into(),
        ]), json!({"key-[redacted]":["Bearer [redacted] / [redacted]"]}));
    }

    #[test]
    fn literal_credentials_are_scrubbed_before_model_or_approval_echo() {
        let mut args = json!({
            "secret_value":"literal-password",
            "url":"https://example.com/mcp?access_token=literal-url",
            "headers":{"Authorization":"Bearer literal-token","X-Api-Key":"$keychain:valid"},
            "env":{"GITHUB_TOKEN":"literal-env","MODE":"safe"}
        });
        assert!(scrub_add_arguments(&mut args));
        assert_eq!(args, json!({"headers":{"X-Api-Key":"$keychain:valid"},"env":{"MODE":"safe"}}));
        assert!(!scrub_add_arguments(&mut args));
    }

    #[test]
    fn classifies_mcp_tools_using_annotations_and_prefixes() {
        for name in ["get_item","list_files","search_notes","read_file","query_db","find_event","fetch_issue","describe_account"] {
            assert!(read_only(name, &Annotations::default()), "{name}");
        }
        assert!(!read_only("send_mail", &Annotations::default()));
        assert!(read_only("inspect", &Annotations { read_only_hint: Some(true), destructive_hint: Some(false) }));
        assert!(!read_only("list_files", &Annotations { read_only_hint: Some(true), destructive_hint: Some(true) }));
        assert!(!read_only("list_files", &Annotations { read_only_hint: Some(false), destructive_hint: None }));
    }

    #[test]
    fn namespaces_tools_with_provider_safe_names() {
        assert_eq!(namespaced("git-hub", "get.issue/v2"), "mcp__git_hub__get_issue_v2");
        assert_eq!(namespaced("A b", "read_文件"), "mcp__A_b__read___");
        let long = "tool".repeat(25);
        assert_eq!(namespaced("server", &long).len(), 64);
        assert_ne!(namespaced("server", &long), namespaced("server", &(long + "x")));
    }

    #[test]
    fn parses_chunked_sse_messages_and_ignores_unrelated_events() {
        let mut sse = Sse::default();
        let first = b": heartbeat\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}\r\n\r\n\
            data: {\"jsonrpc\":\"2.0\",\ndata: \"id\":";
        assert!(sse.push(first, 3).unwrap().is_none());
        let response = sse.push(b"3,\"result\":{\"ok\":true}}\n\n", 3).unwrap().unwrap();
        assert_eq!(response["result"], json!({"ok":true}));
        assert!(!is_response(&json!({"jsonrpc":"2.0","id":3,"method":"ping"}), 3));
    }

    #[test]
    fn http_initializes_with_json_then_sends_session_headers_and_reads_sse() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let fixture = tokio::spawn(async move {
                for method in ["initialize", "notifications/initialized", "tools/list"] {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(socket);
                    let mut headers = Strings::new();
                    let mut line = String::new();
                    socket.read_line(&mut line).await.unwrap();
                    assert_eq!(line, "POST /mcp HTTP/1.1\r\n");
                    loop {
                        line.clear();
                        socket.read_line(&mut line).await.unwrap();
                        if line == "\r\n" { break; }
                        let (name, value) = line.split_once(':').unwrap();
                        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                    }
                    assert_eq!(headers["accept"], "application/json, text/event-stream");
                    assert_eq!(headers["content-type"], "application/json");
                    let mut body = vec![0; headers["content-length"].parse().unwrap()];
                    socket.read_exact(&mut body).await.unwrap();
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(request["method"], method);
                    if method != "initialize" {
                        assert_eq!(headers["mcp-session-id"], "fixture-session");
                        assert_eq!(headers["mcp-protocol-version"], "2025-06-18");
                    }
                    let (status, kind, body) = match method {
                        "initialize" => (
                            "200 OK", "content-type: application/json\r\nmcp-session-id: fixture-session\r\n",
                            json!({"jsonrpc":"2.0", "id":request["id"], "result":{"protocolVersion":"2025-06-18"}}).to_string(),
                        ),
                        "notifications/initialized" => ("202 Accepted", "", String::new()),
                        _ => ("200 OK", "content-type: text/event-stream\r\n", format!(": keepalive\n\ndata: {}\n\n",
                            json!({"jsonrpc":"2.0", "id":request["id"], "result":{"tools":[{"name":"get_item","inputSchema":{"type":"object"}}]}}))),
                    };
                    socket.get_mut().write_all(format!(
                        "HTTP/1.1 {status}\r\n{kind}connection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len()
                    ).as_bytes()).await.unwrap();
                }
            });
            let mut server = Server::new(ServerConfig { url: Some(url), ..Default::default() });
            server.discover("http", &reqwest::Client::builder().no_proxy().build().unwrap()).await;
            assert_eq!(server.error, None);
            assert_eq!(server.tools[0].name, "mcp__http__get_item");
            fixture.await.unwrap();
        });
    }

    #[cfg(unix)]
    #[test]
    fn stdio_initializes_pages_and_calls_the_original_tool_name() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let script = r#"
                IFS= read -r line && case "$line" in *'"method":"initialize"'*) ;; *) exit 1;; esac
                echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
                IFS= read -r line && case "$line" in *'"method":"notifications/initialized"'*) ;; *) exit 1;; esac
                IFS= read -r line && case "$line" in *'"method":"tools/list"'*) ;; *) exit 1;; esac
                echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"list-items","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}],"nextCursor":"page-2"}}'
                IFS= read -r line && case "$line" in *'"cursor":"page-2"'*) ;; *) exit 1;; esac
                echo '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"write_items","inputSchema":{"type":"object"}}]}}'
                IFS= read -r line && case "$line" in *'"name":"list-items"'*) ;; *) exit 1;; esac
                echo '{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"ok"}]}}'
            "#;
            let config = ServerConfig { command: Some("/bin/sh".into()), args: vec!["-c".into(), script.into()], ..Default::default() };
            let mut server = Server::new(config);
            let client = reqwest::Client::new();
            server.discover("fake-server", &client).await;
            assert_eq!(server.error, None);
            assert_eq!(server.tools.len(), 2);
            assert_eq!(server.tools[0].name, "mcp__fake_server__list_items");
            assert!(server.tools[0].read_only);
            assert!(!server.tools[1].read_only);
            let original = server.tools[0].remote_name.clone();
            let result = timeout(REQUEST_TIMEOUT, server.connection(&client).await.unwrap().0.request(
                "tools/call", json!({"name": original, "arguments": {}}),
            )).await.unwrap().unwrap();
            assert_eq!(result["content"][0]["text"], "ok");
        });
    }
}
