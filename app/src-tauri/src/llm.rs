//! Quick path: direct streaming calls to the DeepSeek Chat Completions API.

use crate::config::Config;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::ipc::Channel;

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StreamEvent {
    Reasoning { text: String },
    Delta { text: String },
    Done { content: String, ttft_ms: Option<u64>, total_ms: u64 },
    Error { message: String },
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
        channel: &Channel<StreamEvent>,
    ) -> Option<String> {
        let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let started = std::time::Instant::now();
        let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
        let body = json!({
            "model": model,
            "stream": true,
            "reasoning_effort": effort,
            "messages": messages,
        });
        let fail = |message: String| {
            crate::log!("llm error: {message}");
            let _ = channel.send(StreamEvent::Error { message });
            None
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
                if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                    ttft.get_or_insert(started.elapsed().as_millis() as u64);
                    content.push_str(t);
                    let _ = channel.send(StreamEvent::Delta { text: t.to_string() });
                }
            }
        }
        crate::log!("llm stream: ttft={ttft:?}ms total={}ms", started.elapsed().as_millis());
        let _ = channel.send(StreamEvent::Done {
            content: content.clone(),
            ttft_ms: ttft,
            total_ms: started.elapsed().as_millis() as u64,
        });
        Some(content)
    }
}
