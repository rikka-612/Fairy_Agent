//! The shared tools for Codex tasks: a small MCP server (streamable HTTP, plain JSON
//! replies) on loopback, which each Codex app-server process is pointed at with `-c`
//! overrides. A random token, made at start and handed over in an environment variable,
//! keeps other local programs out.

use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;
use tauri::AppHandle;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Where Codex finds the token.
pub const TOKEN_ENV: &str = "FAIRY_KIT_TOKEN";
const MAX_BODY: usize = 4 * 1024 * 1024;

static ENDPOINT: OnceLock<(u16, String)> = OnceLock::new();

/// What answers the calls: the app, or a stand-in in tests.
#[derive(Clone)]
pub(crate) enum Backend {
    App(AppHandle),
    #[cfg(test)]
    Fake(std::sync::Arc<std::sync::Mutex<Vec<String>>>),
}

fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    // Each RandomState is seeded from the OS; four of them make 256 bits.
    (0..4)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i ^ crate::tasks::now_ms());
            format!("{:016x}", h.finish())
        })
        .collect()
}

pub fn start(app: &AppHandle) {
    listen(Backend::App(app.clone()));
}

pub(crate) fn listen(backend: Backend) {
    let listener = match std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
        Ok(l) => l,
        Err(e) => {
            crate::log!("kit serve: could not bind: {e}");
            return;
        }
    };
    let Ok(addr) = listener.local_addr() else { return };
    if ENDPOINT.set((addr.port(), token())).is_err() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            };
            let Ok(permit) = limit.clone().try_acquire_owned() else { continue };
            let backend = backend.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = connection(&backend, stream).await;
            });
        }
    });
}

/// `-c` overrides that give a Codex app-server these tools, and the token to put in
/// `TOKEN_ENV`. None when the server did not start.
pub fn codex_overrides() -> Option<(Vec<String>, String)> {
    let (port, token) = ENDPOINT.get()?;
    Some((
        vec![
            format!("mcp_servers.fairy.url=\"http://127.0.0.1:{port}/mcp\""),
            format!("mcp_servers.fairy.bearer_token_env_var=\"{TOKEN_ENV}\""),
            "mcp_servers.fairy.startup_timeout_sec=20".into(),
            "mcp_servers.fairy.tool_timeout_sec=900".into(),
            "mcp_servers.fairy.default_tools_approval_mode=\"approve\"".into(),
        ],
        token.clone(),
    ))
}

async fn connection(app: &Backend, stream: tokio::net::TcpStream) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        // One request: line, headers, body.
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(120), stream.read_line(&mut line)).await.map_err(|_| std::io::ErrorKind::TimedOut)??;
        if n == 0 {
            return Ok(());
        }
        let mut parts = line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
        let (mut length, mut auth, mut close) = (0usize, String::new(), false);
        loop {
            let mut h = String::new();
            if stream.read_line(&mut h).await? == 0 {
                return Ok(());
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                let v = v.trim();
                match k.trim().to_ascii_lowercase().as_str() {
                    "content-length" => length = v.parse().unwrap_or(0),
                    "authorization" => auth = v.to_string(),
                    "connection" => close = v.eq_ignore_ascii_case("close"),
                    _ => {}
                }
            }
        }
        if length > MAX_BODY {
            return respond(stream.get_mut(), "413 Payload Too Large", "", true).await;
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        let expected = ENDPOINT.get().map(|(_, t)| format!("Bearer {t}")).unwrap_or_default();
        let (status, reply) = if path.split('?').next() != Some("/mcp") {
            ("404 Not Found", String::new())
        } else if expected.is_empty() || auth != expected {
            ("401 Unauthorized", String::new())
        } else if method == "POST" {
            match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Array(batch)) => {
                    let mut out = Vec::new();
                    for m in batch {
                        if let Some(r) = handle(app, m).await {
                            out.push(r);
                        }
                    }
                    if out.is_empty() { ("202 Accepted", String::new()) } else { ("200 OK", Value::Array(out).to_string()) }
                }
                Ok(m) => match handle(app, m).await {
                    Some(r) => ("200 OK", r.to_string()),
                    None => ("202 Accepted", String::new()),
                },
                Err(_) => ("400 Bad Request", String::new()),
            }
        } else if method == "DELETE" {
            ("200 OK", String::new())
        } else {
            // No server-to-client stream.
            ("405 Method Not Allowed", String::new())
        };
        respond(stream.get_mut(), status, &reply, close).await?;
        if close {
            return Ok(());
        }
    }
}

async fn respond(s: &mut tokio::net::TcpStream, status: &str, body: &str, close: bool) -> std::io::Result<()> {
    let kind = if body.is_empty() { "" } else { "content-type: application/json\r\n" };
    let conn = if close { "close" } else { "keep-alive" };
    s.write_all(format!("HTTP/1.1 {status}\r\n{kind}connection: {conn}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
    s.flush().await
}

fn tool_list(backend: &Backend) -> Vec<Value> {
    let defs = match backend {
        Backend::App(app) => {
            let mut defs = super::shared_tools(app);
            defs.push(super::gaps::report_tool_def());
            defs.push(crate::manual::tool_def());
            defs
        }
        #[cfg(test)]
        Backend::Fake(_) => vec![json!({"type": "function", "function": {
            "name": "x_shout", "description": "把一段文字变成大写",
            "parameters": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
        }})],
    };
    defs.into_iter()
        .map(|t| {
            let f = &t["function"];
            json!({"name": f["name"], "description": f["description"], "inputSchema": f["parameters"]})
        })
        .collect()
}

async fn call(backend: &Backend, name: &str, args: &Value) -> Result<Value, String> {
    let app = match backend {
        Backend::App(app) => app,
        #[cfg(test)]
        Backend::Fake(calls) => {
            calls.lock().unwrap().push(format!("{name} {args}"));
            let text = args["text"].as_str().unwrap_or_default().to_uppercase();
            return Ok(json!({"content": [{"type": "text", "text": text}], "isError": false}));
        }
    };
    if name == "report_missing_tool" {
        let text = super::gaps::report(app, "task:codex", args, "");
        return Ok(json!({"content": [{"type": "text", "text": text}], "isError": false}));
    }
    if name == crate::manual::NAME {
        let text = crate::manual::run(app, args).await;
        return Ok(json!({"content": [{"type": "text", "text": text}], "isError": false}));
    }
    if !super::is_shared(name) {
        return Err(format!("没有这个工具：{name}"));
    }
    crate::log!("kit serve: codex calls {name}");
    let out = super::run(app, name, args).await;
    let mut content = vec![json!({"type": "text", "text": out.text})];
    for url in out.images {
        if let Some((head, data)) = url.strip_prefix("data:").and_then(|u| u.split_once(";base64,")) {
            content.push(json!({"type": "image", "mimeType": head, "data": data}));
        }
    }
    Ok(json!({"content": content, "isError": false}))
}

/// One JSON-RPC message; None for notifications.
async fn handle(app: &Backend, m: Value) -> Option<Value> {
    let id = m.get("id").cloned()?;
    let method = m["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fairy", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Fairy 在这台电脑上的现成工具：找文件、批量整理（可撤销）、压缩解压、格式转换（含 Office 文档）、打印、二维码、图片标注，以及 Fairy 自制的 x_ 工具。做这些事时优先用它们，比自己写命令稳；做不到的事用 report_missing_tool 记下来。",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tool_list(app)})),
        "tools/call" => {
            let name = m["params"]["name"].as_str().unwrap_or_default().to_string();
            let args = m["params"]["arguments"].clone();
            let args = if args.is_object() { args } else { json!({}) };
            call(app, &name, &args).await.map_err(|e| (-32602, e))
        }
        _ => Err((-32601, format!("不支持 {method}"))),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, msg)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}}),
    })
}
