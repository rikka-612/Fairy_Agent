//! Quick path: direct streaming calls to the DeepSeek Chat Completions API.

use crate::config::Config;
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
    Delegate { task: String, workspace: String },
    /// The model is looking at the screenshot (it called `look_at_screen`).
    Look,
    /// One agent step started: a tool call summary or a line of narration.
    Step { step: crate::session::Step },
    /// A tool call finished.
    StepDone { id: String, ok: bool, dur_ms: u64 },
    Done { content: String, ttft_ms: Option<u64>, total_ms: u64 },
    Error { message: String },
}

/// How a quick-path request ended.
pub enum Outcome {
    Answer(String),
    /// The model called `delegate_to_agent`: the request needs tools.
    Delegate { task: String },
    /// The model called `look_at_screen`: ask again with the screenshot attached.
    LookAtScreen,
    Failed,
}

/// Tools offered on the quick path: routing to the agent and/or looking at the
/// screenshot. Answering directly costs nothing extra.
pub fn quick_tools(delegate: bool, look: bool) -> Option<Value> {
    let mut tools = Vec::new();
    if delegate {
        tools.extend(delegate_tool().as_array().cloned().unwrap_or_default());
    }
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

#[derive(Clone)]
pub struct Llm {
    http: reqwest::Client,
    /// Bumped by `cancel()`; a running stream stops when it no longer matches its own value.
    generation: Arc<AtomicU64>,
}

impl Llm {
    pub fn new(cfg: &Config) -> Self {
        let mut b = reqwest::Client::builder()
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .tcp_keepalive(std::time::Duration::from_secs(30));
        if !cfg.use_proxy {
            b = b.no_proxy();
        }
        Self { http: b.build().expect("http client"), generation: Arc::new(AtomicU64::new(0)) }
    }

    /// Open (or refresh) a pooled TLS connection while the user is still typing.
    pub fn prewarm(&self, cfg: &Config) {
        let http = self.http.clone();
        let url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
        let key = cfg.api_key.clone();
        tauri::async_runtime::spawn(async move {
            let _ = http.get(url).bearer_auth(key).send().await;
        });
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
        let started = std::time::Instant::now();
        let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
        let mut body = json!({
            "model": model,
            "stream": true,
            "reasoning_effort": effort,
            "messages": messages,
        });
        if let Some(tools) = tools {
            body["tools"] = tools;
        }
        let fail = |message: String| {
            crate::log!("llm error: {message}");
            let _ = channel.send(StreamEvent::Error { message });
            Outcome::Failed
        };
        if cfg.api_key.trim().is_empty() {
            return fail("没有配置 API Key：请在 config.json 里填写 api_key".into());
        }
        let resp = match self.http.post(url).bearer_auth(&cfg.api_key).json(&body).send().await {
            Ok(r) => r,
            Err(e) => return fail(format!("请求失败：{e}")),
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return fail(format!("API 返回 {status}：{}", text.chars().take(400).collect::<String>()));
        }

        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut content = String::new();
        let mut ttft: Option<u64> = None;
        // Streamed tool call (only `delegate_to_agent` is offered): name + JSON arguments.
        let mut tool_name = String::new();
        let mut tool_args = String::new();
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
                    let _ = channel.send(StreamEvent::Reasoning { text: t.to_string() });
                }
                if let Some(calls) = delta["tool_calls"].as_array() {
                    for c in calls {
                        if let Some(n) = c["function"]["name"].as_str() {
                            tool_name.push_str(n);
                        }
                        if let Some(a) = c["function"]["arguments"].as_str() {
                            tool_args.push_str(a);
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
        if self.generation.load(Ordering::SeqCst) == my_gen && tool_name == "look_at_screen" {
            return Outcome::LookAtScreen;
        }
        if self.generation.load(Ordering::SeqCst) == my_gen && tool_name == "delegate_to_agent" {
            let args: Value = serde_json::from_str(&tool_args).unwrap_or(Value::Null);
            let task = args["task"].as_str().unwrap_or_default().trim().to_string();
            return Outcome::Delegate { task };
        }
        let _ = channel.send(StreamEvent::Done {
            content: content.clone(),
            ttft_ms: ttft,
            total_ms: started.elapsed().as_millis() as u64,
        });
        Outcome::Answer(content)
    }
}
