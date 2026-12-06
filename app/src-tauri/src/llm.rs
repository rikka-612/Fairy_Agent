//! Streaming and JSON calls to OpenAI-compatible Chat Completions APIs.

use crate::config::{Config, ProviderAccount};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::ipc::Channel;

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StreamEvent {
    Reasoning { text: String },
    Delta { text: String },
    /// The request was handed to the agent (dsh) to work on in `workspace`.
    Delegate { task: String, workspace: String, task_id: String },
    /// The model is looking at the screenshot (it called `look_at_screen`).
    Look,
    /// A memory operation: a fact saved, or past conversations searched.
    Memory { op: crate::memory::MemoryOp },
    /// A tool call started or the agent narrated a step.
    Step { step: crate::session::Step },
    /// A tool call finished.
    StepDone { id: String, ok: bool, dur_ms: u64 },
    Done { content: String, ttft_ms: Option<u64>, total_ms: u64 },
    Error { message: String },
}

/// A tool call the model made, with its JSON arguments as streamed.
#[derive(Clone, Default)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: String,
    /// Provider-specific tool-call metadata (e.g. Google Gemini `thought_signature` in `extra_content`).
    pub extra_content: Option<Value>,
}

impl ToolCall {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.args).unwrap_or(Value::Null)
    }
}

/// How a quick-path request ended.
pub enum Outcome {
    Answer(String),
    /// The model called tools (`delegate_to_agent`, `look_at_screen`, `remember`,
    /// `recall`); `content` and `reasoning` are what it said before calling them.
    Tools { calls: Vec<ToolCall>, content: String, reasoning: String },
    Failed,
}

/// The assistant message that made `calls`, for continuing the conversation after
/// running them (thinking models need their reasoning back within the same turn).
pub fn tool_call_message(calls: &[ToolCall], content: &str, reasoning: &str) -> Value {
    let mut m = json!({
        "role": "assistant",
        "content": content,
        "tool_calls": calls.iter().map(|c| {
            let mut tc = json!({
                "id": c.id,
                "type": "function",
                "function": {"name": c.name, "arguments": c.args}
            });
            if let Some(extra) = &c.extra_content {
                tc["extra_content"] = extra.clone();
            }
            tc
        }).collect::<Vec<_>>(),
    });
    if !reasoning.is_empty() {
        m["reasoning_content"] = json!(reasoning);
    }
    m
}

/// Tools offered on the quick path: routing to the agent, looking at the screenshot,
/// and memory. Answering directly costs nothing extra.
pub fn quick_tools(delegate: bool, look: bool, memory: bool) -> Option<Value> {
    let mut tools = Vec::new();
    if memory {
        tools.extend(crate::memory::tools());
    }
    if delegate {
        tools.extend(delegate_tool().as_array().cloned().unwrap_or_default());
    }
    tools.push(json!({
        "type": "function",
        "function": {
            "name": "remind",
            "description": "只用于一次性提醒：用户要你在某个时间提醒他（“半小时后提醒我…”“明天十点叫我…”）。到点由主对话里的 Fairy 提醒。\
重复的（每天、每周…）、到点要做事的、取消或修改已有提醒，这里做不了：告诉用户按 ↓ 去主对话跟 Fairy 说。",
            "parameters": {
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "要提醒的内容"},
                    "at": {"type": "string", "description": "本地时间 YYYY-MM-DD HH:MM（按系统提示里的当前时间推算）"}
                },
                "required": ["text", "at"]
            }
        }
    }));
    if look {
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "look_at_screen",
                "description": "查看用户呼出助手时前台窗口的截图。用户问的东西在屏幕上（报错、界面、图表、图片、\
“这个”“这里”指代屏幕内容）而上下文文字不够回答时调用；纯文字问题不要调用。",
                "parameters": {"type": "object", "properties": {}}
            }
        }));
    }
    (!tools.is_empty()).then(|| Value::Array(tools))
}

/// The routing tool offered on the quick path. Answering directly costs nothing extra;
/// calling it hands the request to the agent.
pub fn delegate_tool() -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": "delegate_to_agent",
            "description": "把请求交给能实际操作电脑的 agent：读写本地文件、运行命令、搜索代码或网页、多步骤执行。\
只有回答必须真的去做这些操作时才调用。能直接回答的（解释、翻译、写作、知识问答、分析用户已经给出的文本）不要调用。",
            "parameters": {
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "交给 agent 的完整任务，写清楚目标和需要的上下文"}
                },
                "required": ["task"]
            }
        }
    }])
}

/// Set how much the model thinks, in the provider's own terms: DeepSeek takes
/// `reasoning_effort`; Zhipu's GLM takes `thinking` on/off (it ignores
/// `reasoning_effort`, and thinks by default). `effort` "none" turns thinking off.
pub fn set_effort(body: &mut Value, base_url: &str, effort: &str) {
    if base_url.contains("bigmodel.cn") {
        body["thinking"] = json!({"type": if effort == "none" { "disabled" } else { "enabled" }});
    } else if effort != "none" {
        body["reasoning_effort"] = json!(effort);
    } else {
        body["reasoning_effort"] = json!("low");
    }
}

#[derive(Clone)]
pub struct Llm {
    http_direct: reqwest::Client,
    http_proxy: reqwest::Client,
    /// Bumped by `cancel()`; a running stream stops when it no longer matches its own value.
    generation: Arc<AtomicU64>,
    /// Set when the last `stream()` failed due to missing/invalid/expired API key (401/402/403).
    last_auth_failed: Arc<std::sync::atomic::AtomicBool>,
}

impl Llm {
    pub fn new(_cfg: &Config) -> Self {
        let http1_only = std::env::var("RIKKA_HTTP1").is_ok();
        let builder = || {
            let b = reqwest::Client::builder()
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .tcp_keepalive(std::time::Duration::from_secs(30));
            if http1_only { b.http1_only() } else { b }
        };
        Self {
            http_direct: builder().no_proxy().build().expect("direct http client"),
            http_proxy: builder().build().expect("proxy http client"),
            generation: Arc::new(AtomicU64::new(0)),
            last_auth_failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn take_auth_failed(&self) -> bool {
        self.last_auth_failed.swap(false, Ordering::SeqCst)
    }

    fn http(&self, route: &ProviderAccount) -> &reqwest::Client {
        if route.use_proxy { &self.http_proxy } else { &self.http_direct }
    }

    /// Open (or refresh) a pooled TLS connection while the user is still typing.
    pub fn prewarm(&self, cfg: &Config, model: &str) {
        let route = cfg.route_for_model(model);
        let http = self.http(&route).clone();
        let url = format!("{}/models", route.base_url.trim_end_matches('/'));
        tauri::async_runtime::spawn(async move {
            let _ = http.get(url).bearer_auth(route.api_key).send().await;
        });
    }

    /// One non-streamed completion answered as a JSON object (background jobs such
    /// as memory cards). None on any failure.
    pub async fn complete_json(&self, cfg: &Config, model: &str, messages: Vec<Value>) -> Option<Value> {
        let route = cfg.route_for_model(model);
        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let body = Self::json_body(&route.base_url, model, messages);
        // Rate limits, overload, timeouts and dropped connections are retried with
        // backoff, each attempt with a deadline. The request runs as a task of its own
        // on the runtime, so it is read as soon as its connection has data, however
        // the caller's future is being polled.
        let (http, key) = (self.http(&route).clone(), route.api_key);
        let v: Value = tauri::async_runtime::spawn(async move {
            let mut attempt = 0u32;
            loop {
                let sent = http.post(&url).bearer_auth(&key).json(&body).timeout(std::time::Duration::from_secs(180)).send().await;
                let retry = match sent {
                    Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                        Ok(v) => return Some(v),
                        Err(e) => format!("reading the reply: {e}"),
                    },
                    Ok(resp) if resp.status().as_u16() == 429 || resp.status().is_server_error() => format!("API {}", resp.status()),
                    Ok(resp) => {
                        crate::log!("complete_json: API {}", resp.status());
                        return None;
                    }
                    Err(e) => format!("request: {e}"),
                };
                if attempt >= 5 {
                    crate::log!("complete_json: giving up: {retry}");
                    return None;
                }
                crate::log!("complete_json: attempt {attempt} failed ({retry}); retrying");
                tokio::time::sleep(std::time::Duration::from_secs(2u64 << attempt)).await;
                attempt += 1;
            }
        })
        .await
        .ok()
        .flatten()?;
        Self::json_completion(&v)
    }

    /// A single cancellable JSON request for an interactive recovery attempt.
    pub async fn complete_json_once(&self, cfg: &Config, model: &str, messages: Vec<Value>) -> Option<Value> {
        let route = cfg.route_for_model(model);
        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let response = self.http(&route).post(url).bearer_auth(&route.api_key)
            .json(&Self::json_body(&route.base_url, model, messages)).send().await.ok()?;
        let value = response.error_for_status().ok()?.json::<Value>().await.ok()?;
        Self::json_completion(&value)
    }

    fn json_body(base_url: &str, model: &str, messages: Vec<Value>) -> Value {
        let mut body = json!({
            "model": model,
            "messages": messages,
            "response_format": {"type": "json_object"},
        });
        // Background extraction: little thinking (none on providers that switch it).
        set_effort(&mut body, base_url, if base_url.contains("bigmodel.cn") { "none" } else { "low" });
        body
    }

    fn json_completion(v: &Value) -> Option<Value> {
        let text = v["choices"][0]["message"]["content"].as_str()?;
        serde_json::from_str(text.trim().trim_start_matches("```json").trim_end_matches("```")).ok()
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Stream one completion to `channel`; returns the full answer text on success.
    pub async fn stream(
        &self,
        cfg: &Config,
        model: &str,
        effort: &str,
        messages: Vec<Value>,
        tools: Option<Value>,
        channel: &Channel<StreamEvent>,
    ) -> Outcome {
        let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.last_auth_failed.store(false, Ordering::SeqCst);
        let started = std::time::Instant::now();
        let route = cfg.route_for_model(model);
        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let mut body = json!({
            "model": model,
            "stream": true,
            "messages": messages,
        });
        set_effort(&mut body, &route.base_url, effort);
        let has_tools = tools.is_some();
        if let Some(tools) = tools {
            body["tools"] = tools;
        }
        let fail = |message: String| {
            crate::log!("llm error: {message}");
            let _ = channel.send(StreamEvent::Error { message });
            Outcome::Failed
        };
        if route.api_key.trim().is_empty() {
            self.last_auth_failed.store(true, Ordering::SeqCst);
            return fail("没有配置 API Key：请在 config.json 里填写 api_key".into());
        }
        let resp = match self.http(&route).post(url).bearer_auth(&route.api_key).json(&body).send().await {
            Ok(r) => r,
            Err(e) => return fail(format!("请求失败：{e}")),
        };
        if !resp.status().is_success() {
            let status = resp.status();
            if matches!(status.as_u16(), 401 | 402 | 403) {
                self.last_auth_failed.store(true, Ordering::SeqCst);
            }
            let text = resp.text().await.unwrap_or_default();
            return fail(format!("API 返回 {status}：{}", text.chars().take(400).collect::<String>()));
        }

        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut content = String::new();
        let mut ttft: Option<u64> = None;
        // Streamed tool calls, by index: id, name and JSON arguments arrive in pieces.
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut reasoning = String::new();
        while let Some(chunk) = stream.next().await {
            if self.generation.load(Ordering::SeqCst) != my_gen {
                break; // cancelled or superseded
            }
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => return fail(format!("流中断：{e}")),
            };
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let Some(data) = line.trim().strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                let delta = &v["choices"][0]["delta"];
                if let Some(t) = delta["reasoning_content"].as_str().filter(|t| !t.is_empty()) {
                    ttft.get_or_insert(started.elapsed().as_millis() as u64);
                    reasoning.push_str(t);
                    let _ = channel.send(StreamEvent::Reasoning { text: t.to_string() });
                }
                if let Some(calls_delta) = delta["tool_calls"].as_array() {
                    if !has_tools && !calls_delta.is_empty() {
                        return fail("模型在无工具回合里返回了工具调用".into());
                    }
                    for (pos, c) in calls_delta.iter().enumerate() {
                        let i = c["index"].as_u64().map(|i| i as usize).unwrap_or(pos);
                        if calls.len() <= i {
                            calls.resize(i + 1, ToolCall::default());
                        }
                        let call = &mut calls[i];
                        if let Some(id) = c["id"].as_str() {
                            call.id.push_str(id);
                        }
                        if let Some(n) = c["function"]["name"].as_str() {
                            call.name.push_str(n);
                        }
                        if let Some(a) = c["function"]["arguments"].as_str() {
                            call.args.push_str(a);
                        }
                        if !c["extra_content"].is_null() {
                            call.extra_content = Some(c["extra_content"].clone());
                        }
                    }
                }
                if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                    ttft.get_or_insert(started.elapsed().as_millis() as u64);
                    content.push_str(t);
                    let _ = channel.send(StreamEvent::Delta { text: t.to_string() });
                }
            }
        }
        crate::log!("llm stream: ttft={ttft:?}ms total={}ms", started.elapsed().as_millis());
        calls.retain(|c| !c.name.is_empty());
        if self.generation.load(Ordering::SeqCst) == my_gen && !calls.is_empty() {
            for (i, c) in calls.iter_mut().enumerate() {
                if c.id.is_empty() {
                    c.id = format!("call_{i}");
                }
            }
            return Outcome::Tools { calls, content, reasoning };
        }
        let _ = channel.send(StreamEvent::Done {
            content: content.clone(),
            ttft_ms: ttft,
            total_ms: started.elapsed().as_millis() as u64,
        });
        Outcome::Answer(content)
    }
}
