//! Streaming and JSON calls to OpenAI-compatible Chat Completions and Responses APIs
//! (including Sign in with ChatGPT plan-backed `POST /v1/responses`).

mod main_turn;
pub(crate) mod live_steps;

use crate::config::{Config, ProviderAccount};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::ipc::Channel;

tokio::task_local! {
    pub(crate) static COMPUTER_MODEL_RETRIES: ();
    pub(crate) static LIVE_RESPONSIVE: bool;
}

fn request_retry_delay(attempt: u8) -> std::time::Duration {
    let interactive = COMPUTER_MODEL_RETRIES.try_with(|_| ()).is_ok();
    std::time::Duration::from_millis(match (interactive, attempt) {
        (true, 0) => 100,
        (true, _) => 200,
        (false, 0) => 300,
        (false, _) => 500,
    })
}

#[derive(Clone, Serialize, Deserialize)]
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
    Step { step: crate::tasks::Step },
    /// The agent's initial one-sentence statement of what it is about to do.
    Summary { text: String },
    /// A normal agent or user message shown outside tool steps in the task timeline.
    Message { id: String, role: String, text: String },
    /// A tool call finished.
    StepDone {
        id: String,
        ok: bool,
        dur_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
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
    /// `recall`, Fairy tools, etc.); `content` and `reasoning` are what it said before
    /// calling them, and `response_items` holds verbatim Responses API output items
    /// (including encrypted reasoning for `store: false` replay).
    Tools {
        calls: Vec<ToolCall>,
        content: String,
        reasoning: String,
        response_items: Vec<Value>,
    },
    Failed,
}

/// The assistant message that made `calls`, for continuing the conversation after
/// running them (thinking models need their reasoning back within the same turn).
pub fn tool_call_message(calls: &[ToolCall], content: &str, reasoning: &str) -> Value {
    tool_call_message_with_items(calls, content, reasoning, &[])
}

/// Same as `tool_call_message`, plus verbatim Responses API output items (`reasoning`
/// with `encrypted_content`, `message`, `function_call`) for lossless `store: false`
/// multi-round replay. Stripped automatically before sending to `/chat/completions`.
pub fn tool_call_message_with_items(
    calls: &[ToolCall],
    content: &str,
    reasoning: &str,
    response_items: &[Value],
) -> Value {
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
    if !response_items.is_empty() {
        m["_response_items"] = Value::Array(response_items.to_vec());
    }
    m
}

/// Which configured model a call is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Main chat.
    Deep,
    /// Background jobs.
    Fast,
    /// Agent work: Codex tasks and short chats.
    Agent,
}

/// Whether a background (JSON) call asked for the deep model. When the light and deep
/// slots name the same model (the default config), it is the light one: on the ChatGPT
/// plan, background jobs must not run on the plan's deep model.
fn background_is_deep(cfg: &Config, model: &str) -> bool {
    model == cfg.deep_model() && model != cfg.model
}

/// Tool-call markup that follows `<` and a few bars: DeepSeek (`<｜DSML｜function_calls>`,
/// bars full- or half-width, sometimes doubled; older `<｜tool▁calls▁begin｜>`) and Kimi
/// (`<|tool_calls_section_begin|>`).
const MARKUP_AFTER_BARS: [&str; 3] = ["DSML", "tool▁call", "tool_call"];
/// Tool-call tags written as is: GLM and Qwen (`<tool_call>`), MiniMax (`<minimax:tool_call>`).
const MARKUP_TAGS: [&str; 2] = ["<tool_call>", "<minimax:tool_call>"];

/// Whether `at` sits inside Markdown code (a fenced block, or backticks on its line),
/// where a tag is being shown, not leaked.
fn in_code(text: &str, at: usize) -> bool {
    let before = &text[..at];
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    before.matches("```").count() % 2 == 1 || line.matches('`').count() % 2 == 1
}

/// Where raw tool-call markup starts in a model's text, if it leaked there: when a
/// request carries no tools, or the server fails to parse a call, the model's own call
/// syntax comes back as plain text.
fn tool_markup_at(text: &str) -> Option<usize> {
    let after_bars = MARKUP_AFTER_BARS.iter()
        .flat_map(|tag| text.match_indices(tag).map(|(i, _)| i))
        .filter_map(|i| {
            let open = text[..i].rfind('<')?;
            let between = &text[open + 1..i];
            let bars = between.chars().filter(|c| matches!(c, '|' | '｜')).count();
            (bars > 0 && between.chars().count() <= 4
                && between.chars().all(|c| matches!(c, '|' | '｜' | '/') || c.is_whitespace()))
                .then_some(open)
        });
    let tags = MARKUP_TAGS.iter().flat_map(|tag| text.match_indices(tag).map(|(i, _)| i));
    after_bars.chain(tags).filter(|&i| !in_code(text, i)).min()
}

fn find_outside_code(text: &str, pat: &str) -> Option<usize> {
    text.match_indices(pat).map(|(i, _)| i).find(|&i| !in_code(text, i))
}

/// A model's reply as the user should see it: thinking some providers write into the
/// text (`<think>…</think>`, or only the closing tag when the template opened it) taken
/// out, and leaked tool-call markup cut off with whatever follows it.
pub(crate) fn strip_leading_time_prefix(text: &str) -> String {
    let mut t = text.trim_start();
    loop {
        if !t.starts_with('[') { break; }
        let Some(end) = t.find(']') else { break; };
        let inside = &t[1..end];
        let b = inside.as_bytes();
        let looks_date = b.len() >= 10
            && b[..4].iter().all(|x| x.is_ascii_digit())
            && b.get(4) == Some(&b'-')
            && inside.contains(':');
        if !looks_date { break; }
        t = t[end + 1..].trim_start();
    }
    t.to_string()
}

pub(crate) fn clean_reply(text: &str) -> String {
    let mut s = text.to_string();
    while let Some(i) = find_outside_code(&s, "<think>") {
        match s[i..].find("</think>") {
            Some(j) => s.replace_range(i..i + j + "</think>".len(), ""),
            None => s.truncate(i),
        }
    }
    if let Some(j) = find_outside_code(&s, "</think>") {
        s.replace_range(..j + "</think>".len(), "");
    }
    if let Some(at) = tool_markup_at(&s) {
        s.truncate(at);
    }
    let s = strip_leading_time_prefix(s.trim());
    s
}

/// A reply streamed so far, shown only as far as it is clean: a trailing `<…` that may
/// still turn into markup waits for the next delta.
fn visible_so_far(content: &str) -> String {
    let mut s = clean_reply(content);
    if let Some(lt) = s.rfind('<') {
        let tail = &s[lt..];
        if tail.chars().count() <= 24 && !tail.contains('>') && !tail.contains('\n') {
            s.truncate(lt);
            s.truncate(s.trim_end().len());
        }
    }
    s
}

/// Turns a streamed reply into the deltas the user sees. If cleaning ever changes text
/// already shown (a closing `</think>` arriving late), it stops; the final answer is
/// still the clean one.
#[derive(Default)]
struct LiveText {
    shown: String,
    stopped: bool,
}

impl LiveText {
    fn advance(&mut self, visible: String) -> Option<String> {
        if self.stopped {
            return None;
        }
        if !visible.starts_with(&self.shown) {
            self.stopped = true;
            return None;
        }
        let delta = visible[self.shown.len()..].to_string();
        self.shown = visible;
        (!delta.is_empty()).then_some(delta)
    }

    /// The next delta for the reply streamed so far.
    fn next(&mut self, content: &str) -> Option<String> {
        self.advance(visible_so_far(content))
    }

    /// What is left to show of the finished, cleaned reply.
    fn finish(&mut self, clean: &str) -> Option<String> {
        self.advance(clean.to_string())
    }
}

/// The finished reply cleaned; None when it held nothing but thinking or markup.
fn final_reply(raw: &str) -> Option<String> {
    let clean = clean_reply(raw);
    (clean.is_empty() == raw.trim().is_empty()).then_some(clean)
}

// Only Live collects these counts. Never include image bytes or headers.
fn trace_model_request(api: &str, model: &str, attempt: u8, messages: &Value) {
    crate::live::trace::transport("model_request_sent", || {
        let images = messages.as_array().into_iter().flatten()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|p| matches!(p["type"].as_str(), Some("image_url" | "input_image"))).count();
        json!({"api":api,"model":model,"attempt":attempt,"images":images})
    });
}

fn trace_model_headers(response: &reqwest::Response, started: std::time::Instant) {
    crate::live::trace::transport("model_response_headers", || {
        json!({"status":response.status().as_u16(),"elapsed_ms":started.elapsed().as_millis()})
    });
}

/// A `prompt_cache_key` for OpenAI. With `first` (the conversation's first input
/// item) each conversation or task gets its own; without it, requests with the same
/// instructions (one kind of background job) share one.
fn cache_key(instructions: &str, model: &str, first: Option<&Value>) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    instructions.hash(&mut h);
    model.hash(&mut h);
    if let Some(f) = first {
        f.to_string().hash(&mut h);
    }
    format!("fairy-{:016x}", h.finish())
}

/// On the ChatGPT plan the key alone rarely reaches a cached prefix: in a test on
/// 2026-12-09 a growing 4–7k-token conversation hit the cache on 1 call of 10 with
/// the key alone, and on 10 of 15 when the key was also sent as the session headers.
fn with_cache_session(req: reqwest::RequestBuilder, provider: &str, key: &str) -> reqwest::RequestBuilder {
    if provider == "chatgpt-plan" {
        req.header("session_id", key).header("conversation_id", key)
    } else {
        req
    }
}

/// Thinking effort for background (JSON) jobs on the Responses API: the one chosen
/// for background work, "low" when unset; "none" is sent as "minimal".
fn background_effort(cfg: &Config) -> String {
    let chosen = CHATGPT.get().map(|cg| cg.active_fast_effort(cfg)).unwrap_or_else(|| cfg.effort.clone());
    match chosen.trim() {
        "none" | "minimal" => "minimal".into(),
        e @ ("low" | "medium" | "high") => e.into(),
        _ => "low".into(),
    }
}

/// Strip internal Fairy metadata fields (like `_response_items`) before posting to `/chat/completions`.
fn strip_internal_fields(mut messages: Vec<Value>) -> Vec<Value> {
    for msg in &mut messages {
        if let Some(obj) = msg.as_object_mut() {
            obj.remove("_response_items");
        }
    }
    messages
}

/// Prepare messages for `/chat/completions`: strip internal metadata and, when routing to
/// DeepSeek (e.g. mid-turn fallback from ChatGPT Plan), ensure every assistant message with
/// `tool_calls` carries `reasoning_content` (empty string if absent) so DeepSeek's thinking
/// mode does not reject the request with 400 Bad Request.
fn prepare_chat_messages(messages: Vec<Value>, base_url: &str, model: &str) -> Vec<Value> {
    let mut messages = strip_internal_fields(messages);
    normalize_tool_ids(&mut messages);
    let is_deepseek = base_url.to_ascii_lowercase().contains("deepseek.com")
        || model.to_ascii_lowercase().contains("deepseek");
    if is_deepseek {
        for msg in &mut messages {
            let Some(obj) = msg.as_object_mut() else { continue };
            let is_asst = obj.get("role").and_then(Value::as_str) == Some("assistant");
            let has_calls = obj.get("tool_calls").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
            if is_asst && has_calls && !obj.contains_key("reasoning_content") {
                obj.insert("reasoning_content".into(), json!(""));
            }
        }
    }
    messages
}

// Some gateways restart IDs at call_0 each round. Repair only the outbound
// copy, in prefix order, so retries and appended turns keep the same cache key.
fn normalize_tool_ids(items: &mut [Value]) {
    use std::collections::{HashMap, HashSet, VecDeque};
    let mut seen = HashSet::new();
    let mut response_ids = HashSet::new();
    let mut pending = HashMap::<String, VecDeque<String>>::new();
    let mut sequence = 0;
    let mut register = |call: &mut Value, key: &str, pending: &mut HashMap<String, VecDeque<String>>| {
        let original = call[key].as_str().unwrap_or_default().to_owned();
        let mut id = original.clone();
        while id.trim().is_empty() || !seen.insert(id.clone()) {
            sequence += 1;
            id = format!("call_fairy_{sequence}");
        }
        if original != id {
            call[key] = json!(id);
        }
        pending.entry(original).or_default().push_back(id);
    };
    for item in items {
        let key = if item["role"] == "assistant" {
            // Mutable indexing inserts null for a missing key. Responses
            // rejects even a null Chat Completions tool_calls on messages.
            if let Some(calls) = item.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for call in calls {
                    register(call, "id", &mut pending);
                }
            }
            continue;
        } else if item["type"] == "function_call" {
            if let Some(id) = item["id"].as_str() {
                if !response_ids.insert(id.to_owned()) {
                    item.as_object_mut().unwrap().remove("id");
                }
            }
            register(item, "call_id", &mut pending);
            continue;
        } else if item["type"] == "function_call_output" {
            "call_id"
        } else if item["role"] == "tool" {
            "tool_call_id"
        } else {
            continue;
        };
        let original = item[key].as_str().unwrap_or_default();
        if let Some(id) = pending.get_mut(original).and_then(VecDeque::pop_front) {
            item[key] = json!(id);
        }
    }
}

fn unique_tools(mut tools: Value) -> Value {
    let mut seen = std::collections::HashSet::new();
    if let Some(list) = tools.as_array_mut() {
        list.retain(|tool| {
            let Some(name) = tool["function"]["name"].as_str().or_else(|| {
                (tool["type"] == "function").then(|| tool["name"].as_str()).flatten()
            }) else { return true };
            if seen.insert(name.to_owned()) {
                return true;
            }
            crate::log!("llm: omitted duplicate tool schema {name}");
            false
        });
    }
    tools
}

/// Convert Chat Completions-shaped messages into Responses API `(instructions, input)`.
pub(crate) fn messages_to_responses_input(messages: &[Value]) -> (String, Vec<Value>) {
    let mut instructions: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or_default();
        match role {
            "system" | "developer" => {
                if let Some(text) = extract_text_content(&msg["content"]) {
                    if !text.is_empty() {
                        instructions.push(text);
                    }
                }
            }
            "user" => {
                let parts = match &msg["content"] {
                    Value::String(s) => vec![json!({"type": "input_text", "text": s})],
                    Value::Array(arr) => arr
                        .iter()
                        .filter_map(|p| match p["type"].as_str().unwrap_or_default() {
                            "text" | "input_text" => p["text"].as_str().map(|t| json!({"type": "input_text", "text": t})),
                            "image_url" => {
                                let url = p["image_url"]["url"].as_str().or_else(|| p["image_url"].as_str())?;
                                Some(json!({"type": "input_image", "image_url": url}))
                            }
                            "input_image" => Some(p.clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                if !parts.is_empty() {
                    input.push(json!({"type": "message", "role": "user", "content": parts}));
                }
            }
            "assistant" => {
                if let Some(items) = msg["_response_items"].as_array().filter(|a| !a.is_empty()) {
                    let mut calls = msg["tool_calls"].as_array().into_iter().flatten();
                    for mut item in items.iter().cloned() {
                        if item["type"] == "function_call" {
                            let call = calls.next();
                            if item["call_id"].as_str().is_none_or(str::is_empty)
                                && let Some(id) = call.and_then(|c| c["id"].as_str())
                            {
                                item["call_id"] = json!(id);
                            }
                        }
                        input.push(item);
                    }
                    continue;
                }
                if let Some(text) = extract_text_content(&msg["content"]) {
                    if !text.is_empty() {
                        input.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": text}],
                        }));
                    }
                }
                if let Some(tool_calls) = msg["tool_calls"].as_array() {
                    for tc in tool_calls {
                        let call_id = tc["id"].as_str().unwrap_or_default();
                        let name = tc["function"]["name"].as_str().or_else(|| tc["name"].as_str()).unwrap_or_default();
                        let args = tc["function"]["arguments"]
                            .as_str()
                            .or_else(|| tc["arguments"].as_str())
                            .unwrap_or("{}");
                        if !name.is_empty() {
                            input.push(json!({
                                "type": "function_call",
                                "call_id": call_id,
                                "name": name,
                                "arguments": args,
                            }));
                        }
                    }
                }
            }
            "tool" => {
                let call_id = msg["tool_call_id"].as_str().unwrap_or_default();
                let output = extract_text_content(&msg["content"]).unwrap_or_default();
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output,
                }));
            }
            _ => {}
        }
    }
    normalize_tool_ids(&mut input);
    (instructions.join("\n\n"), input)
}

fn extract_text_content(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => {
            let joined = arr
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// Flatten Chat Completions function tools (`{type:"function", function:{...}}`) into
/// Responses API tools (`{type:"function", name, description, parameters}`).
pub(crate) fn tools_to_responses(tools: &Value) -> Value {
    let Some(arr) = tools.as_array() else { return tools.clone() };
    Value::Array(
        arr.iter()
            .map(|t| {
                if t["type"] != "function" {
                    return t.clone();
                }
                let mut tool = t.get("function").unwrap_or(t).clone();
                tool["type"] = json!("function");
                tool["strict"] = json!(false);
                tool
            })
            .collect(),
    )
}

/// Select one foreground action. Reply to all other call IDs without running
/// them on a stale view or delegating the same action a second time.
pub(crate) fn quick_desktop_index(calls: &[ToolCall]) -> Option<usize> {
    calls.iter().position(|c| c.name == crate::kit::COMPUTER_USE)
}

/// The short chat can run desktop operations with or without a Codex session.
pub fn quick_tools(delegate: bool, look: bool, memory: bool) -> Option<Value> {
    let mut tools = vec![crate::kit::desktop_tool()];
    if memory {
        tools.extend(crate::memory::tools());
        tools.push(crate::kit::reader::tool_def());
        tools.push(crate::web::tools()[1].clone());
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
    } else if base_url.to_ascii_lowercase().contains("deepseek.com") && effort == "none" {
        body["thinking"] = json!({"type": "disabled"});
    } else if effort != "none" {
        body["reasoning_effort"] = json!(effort);
    } else {
        body["reasoning_effort"] = json!("low");
    }
}

// This choice belongs only to an active Live request. Do not change the
// user's saved model, other sessions, the speech router or background jobs.
fn live_effort(configured: &str, responsive: bool) -> &str {
    if responsive && !matches!(configured, "none" | "minimal") { "low" } else { configured }
}

fn chat_effort(body: &mut Value, base_url: &str, model: &str, configured: &str, responsive: bool) {
    if responsive && (base_url.contains("bigmodel.cn")
        || base_url.to_ascii_lowercase().contains("deepseek.com")
        || model.to_ascii_lowercase().starts_with("deepseek-")) {
        body["thinking"] = json!({"type":"disabled"});
    } else {
        set_effort(body, base_url, live_effort(configured, responsive));
    }
}

/// Fairy's own, honest client name on model requests (some gateways, such as Kimi
/// Code's, want a real client identity).
pub const USER_AGENT: &str = concat!("Fairy/", env!("CARGO_PKG_VERSION"));

static USAGE_DB: OnceLock<Arc<crate::db::Db>> = OnceLock::new();
static CHATGPT: OnceLock<Arc<crate::chatgpt::ChatGpt>> = OnceLock::new();

pub fn init_usage_db(db: Arc<crate::db::Db>) {
    let _ = USAGE_DB.set(db);
}

pub fn init_chatgpt(chatgpt: Arc<crate::chatgpt::ChatGpt>) {
    let _ = CHATGPT.set(chatgpt);
}

/// Stateful accumulator for OpenAI Responses API SSE events (`POST /v1/responses`).
#[derive(Default)]
struct ResponsesStreamAcc {
    content: String,
    reasoning: String,
    calls: Vec<ToolCall>,
    call_by_item_id: HashMap<String, usize>,
    call_by_output_index: HashMap<usize, usize>,
    response_items: Vec<Value>,
    usage: Option<Value>,
    ttft: Option<u64>,
    first_tool_ms: Option<u64>,
    emitted_visible: bool,
    /// What of `content` the user has been shown (see `LiveText`).
    live: LiveText,
    plan_exhausted: bool,
    auth_failed: bool,
    failed_message: Option<String>,
}

impl ResponsesStreamAcc {
    fn ensure_call(&mut self, item_id: Option<&str>, output_index: Option<usize>) -> usize {
        if let Some(id) = item_id.filter(|s| !s.is_empty()) {
            if let Some(&idx) = self.call_by_item_id.get(id) {
                return idx;
            }
        }
        if let Some(oi) = output_index {
            if let Some(&idx) = self.call_by_output_index.get(&oi) {
                if let Some(id) = item_id.filter(|s| !s.is_empty()) {
                    self.call_by_item_id.insert(id.to_string(), idx);
                }
                return idx;
            }
        }
        let idx = self.calls.len();
        self.calls.push(ToolCall::default());
        if let Some(id) = item_id.filter(|s| !s.is_empty()) {
            self.call_by_item_id.insert(id.to_string(), idx);
        }
        if let Some(oi) = output_index {
            self.call_by_output_index.insert(oi, idx);
        }
        idx
    }

    fn feed_event(
        &mut self,
        event_name: Option<&str>,
        v: &Value,
        elapsed_ms: u64,
        has_tools: bool,
        mut emit: impl FnMut(StreamEvent),
    ) -> Result<(), String> {
        let kind = v["type"].as_str().or(event_name).unwrap_or_default();
        let function_event = matches!(kind, "response.function_call_arguments.delta" | "response.function_call_arguments.done")
            || (matches!(kind, "response.output_item.added" | "response.output_item.done")
                && v["item"]["type"]=="function_call");
        if function_event {
            self.first_tool_ms.get_or_insert(elapsed_ms);
        }
        match kind {
            "response.output_item.added" => {
                let item = &v["item"];
                if item["type"] == "function_call" {
                    if !has_tools {
                        return Err("模型在无工具回合里返回了工具调用".into());
                    }
                    let item_id = item["id"].as_str();
                    let oi = v["output_index"].as_u64().map(|n| n as usize);
                    let idx = self.ensure_call(item_id, oi);
                    let call = &mut self.calls[idx];
                    if let Some(cid) = item["call_id"].as_str().or(item_id).filter(|s| !s.is_empty()) {
                        call.id = cid.to_string();
                    }
                    if let Some(name) = item["name"].as_str().filter(|s| !s.is_empty()) {
                        call.name = name.to_string();
                    }
                    if let Some(args) = item["arguments"].as_str().filter(|s| !s.is_empty()) {
                        if call.args.is_empty() {
                            call.args.push_str(args);
                        }
                    }
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(t) = v["delta"].as_str().filter(|t| !t.is_empty()) {
                    self.ttft.get_or_insert(elapsed_ms);
                    self.emitted_visible = true;
                    self.reasoning.push_str(t);
                    emit(StreamEvent::Reasoning { text: t.to_string() });
                }
            }
            "response.output_text.delta" => {
                if let Some(t) = v["delta"].as_str().filter(|t| !t.is_empty()) {
                    self.ttft.get_or_insert(elapsed_ms);
                    self.emitted_visible = true;
                    self.content.push_str(t);
                    if let Some(d) = self.live.next(&self.content) {
                        emit(StreamEvent::Delta { text: d });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if !has_tools {
                    return Err("模型在无工具回合里返回了工具调用".into());
                }
                if let Some(d) = v["delta"].as_str().filter(|s| !s.is_empty()) {
                    let item_id = v["item_id"].as_str();
                    let oi = v["output_index"].as_u64().map(|n| n as usize);
                    let idx = self.ensure_call(item_id, oi);
                    self.calls[idx].args.push_str(d);
                }
            }
            "response.function_call_arguments.done" => {
                if !has_tools {
                    return Err("模型在无工具回合里返回了工具调用".into());
                }
                if let Some(args) = v["arguments"].as_str() {
                    let item_id = v["item_id"].as_str();
                    let oi = v["output_index"].as_u64().map(|n| n as usize);
                    let idx = self.ensure_call(item_id, oi);
                    if self.calls[idx].args.is_empty() || !args.is_empty() {
                        self.calls[idx].args = args.to_string();
                    }
                }
            }
            "response.output_item.done" => {
                let item = &v["item"];
                let item_type = item["type"].as_str().unwrap_or_default();
                if matches!(item_type, "reasoning" | "function_call" | "message") {
                    self.response_items.push(item.clone());
                }
                if item_type == "function_call" {
                    if !has_tools {
                        return Err("模型在无工具回合里返回了工具调用".into());
                    }
                    let item_id = item["id"].as_str();
                    let oi = v["output_index"].as_u64().map(|n| n as usize);
                    let idx = self.ensure_call(item_id, oi);
                    let call = &mut self.calls[idx];
                    if let Some(cid) = item["call_id"].as_str().or(item_id).filter(|s| !s.is_empty()) {
                        call.id = cid.to_string();
                    }
                    if let Some(name) = item["name"].as_str().filter(|s| !s.is_empty()) {
                        call.name = name.to_string();
                    }
                    if let Some(args) = item["arguments"].as_str().filter(|s| !s.is_empty()) {
                        call.args = args.to_string();
                    }
                } else if item_type == "message" && self.content.is_empty() {
                    if let Some(parts) = item["content"].as_array() {
                        for p in parts {
                            if p["type"] == "output_text" {
                                if let Some(t) = p["text"].as_str().filter(|s| !s.is_empty()) {
                                    self.ttft.get_or_insert(elapsed_ms);
                                    self.emitted_visible = true;
                                    self.content.push_str(t);
                                    if let Some(d) = self.live.next(&self.content) {
                                        emit(StreamEvent::Delta { text: d });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "response.completed" => {
                let resp = &v["response"];
                if !resp["usage"].is_null() {
                    self.usage = Some(resp["usage"].clone());
                }
                if self.content.is_empty() && self.calls.is_empty() {
                    if let Some(output) = resp["output"].as_array() {
                        for item in output {
                            if item["type"] == "message" {
                                if let Some(parts) = item["content"].as_array() {
                                    for p in parts {
                                        if p["type"] == "output_text" {
                                            if let Some(t) = p["text"].as_str().filter(|s| !s.is_empty()) {
                                                self.ttft.get_or_insert(elapsed_ms);
                                                self.emitted_visible = true;
                                                self.content.push_str(t);
                                                if let Some(d) = self.live.next(&self.content) {
                                                    emit(StreamEvent::Delta { text: d });
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "response.failed" | "error" => {
                let err = if !v["response"]["error"].is_null() {
                    &v["response"]["error"]
                } else if !v["error"].is_null() {
                    &v["error"]
                } else {
                    v
                };
                let code = err["code"].as_str().unwrap_or_default();
                let msg = err["message"].as_str().unwrap_or("Responses API 请求失败");
                let combined = if code.is_empty() { msg.to_string() } else { format!("{code}: {msg}") };
                if code == "subscription_sharing_usage_limit_exceeded"
                    || combined.contains("subscription_sharing_usage_limit_exceeded")
                {
                    self.plan_exhausted = true;
                }
                if matches!(
                    code,
                    "invalid_api_key" | "authentication_error" | "invalid_token" | "subscription_sharing_invalid_user"
                        | "subscription_sharing_user_not_eligible" | "chatpass_v2_scope_not_authorized"
                ) {
                    self.auth_failed = true;
                }
                self.failed_message = Some(combined);
            }
            _ => {}
        }
        if function_event {
            live_steps::accept(&self.calls);
        }
        Ok(())
    }
}

enum ResponsesAttempt {
    Ok(Outcome),
    PreOutputErr { message: String, auth_failed: bool, plan_exhausted: bool },
    MidStreamFailed,
}

#[derive(Clone)]
pub struct Llm {
    plan_transport: Arc<crate::chatgpt::PlanTransport>,
    http_direct: reqwest::Client,
    http_proxy: reqwest::Client,
    /// Bumped by `cancel()`; a running stream stops when it no longer matches its own value.
    generation: Arc<AtomicU64>,
    /// Set when the last `stream()` failed due to missing/invalid/expired credentials (401/402/403).
    last_auth_failed: Arc<AtomicBool>,
    /// Set when the last `stream()` failed because ChatGPT plan usage ran out.
    last_plan_exhausted: Arc<AtomicBool>,
}

impl Llm {
    pub fn new(_cfg: &Config) -> Self {
        let http1_only = std::env::var("RIKKA_HTTP1").is_ok();
        let builder = || {
            let b = reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .tcp_keepalive(std::time::Duration::from_secs(30));
            if http1_only { b.http1_only() } else { b }
        };
        Self {
            plan_transport: Arc::default(),
            http_direct: builder().no_proxy().build().expect("direct http client"),
            http_proxy: builder().build().expect("proxy http client"),
            generation: Arc::new(AtomicU64::new(0)),
            last_auth_failed: Arc::new(AtomicBool::new(false)),
            last_plan_exhausted: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Share warm connections without letting one request cancel another.
    pub(crate) fn independent_stream(&self) -> Self {
        Self {
            generation: Arc::default(),
            last_auth_failed: Arc::default(),
            last_plan_exhausted: Arc::default(),
            ..self.clone()
        }
    }

    fn chatgpt_target(cfg: &Config, is_deep: bool) -> Option<(Arc<crate::chatgpt::ChatGpt>, String)> {
        Self::chatgpt_target_for(cfg, if is_deep { Slot::Deep } else { Slot::Fast })
    }

    /// The plan's model for a slot. Agent work (short chats; Codex tasks run apart)
    /// uses the Codex task model, or the main model while that is Codex's default.
    fn chatgpt_target_for(cfg: &Config, slot: Slot) -> Option<(Arc<crate::chatgpt::ChatGpt>, String)> {
        let cg = CHATGPT.get()?.clone();
        if !cg.ready() {
            return None;
        }
        let model = match slot {
            Slot::Deep => cg.active_deep_model(cfg),
            Slot::Fast => cg.active_fast_model(cfg),
            Slot::Agent => cg.active_codex_model(cfg).unwrap_or_else(|| cg.active_deep_model(cfg)),
        };
        Some((cg, model))
    }

    fn record_usage(&self, cfg: &Config, provider: &str, model: &str, usage: &Value, is_bg_fast: bool) {
        if usage.is_null() {
            return;
        }
        let prompt = usage["prompt_tokens"].as_u64()
            .or_else(|| usage["input_tokens"].as_u64())
            .unwrap_or(0);
        let cached = usage["prompt_cache_hit_tokens"].as_u64()
            .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| usage["input_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| usage["cache_read_input_tokens"].as_u64())
            .unwrap_or(0)
            .min(prompt);
        let completion = usage["completion_tokens"].as_u64()
            .or_else(|| usage["output_tokens"].as_u64())
            .unwrap_or(0);
        let total = usage["total_tokens"].as_u64().unwrap_or(prompt + completion);
        if total == 0 {
            return;
        }
        let Some(db) = USAGE_DB.get() else { return };
        let slot = if is_bg_fast {
            "fast"
        } else if model == cfg.deep_model() || provider == "chatgpt-plan" && model == cfg.chatgpt_model() {
            "deep"
        } else {
            "fast"
        };
        let ts = chrono::Utc::now().timestamp();
        let _ = db.with(|c| {
            c.execute(
                "INSERT INTO usage_logs (ts, slot, provider, model, prompt_tokens, cached_tokens, completion_tokens, total_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![ts, slot, provider, model, prompt as i64, cached as i64, completion as i64, total as i64],
            )
        });
    }

    pub fn take_auth_failed(&self) -> bool {
        self.last_auth_failed.swap(false, Ordering::SeqCst)
    }

    pub fn take_plan_exhausted(&self) -> bool {
        self.last_plan_exhausted.swap(false, Ordering::SeqCst)
    }

    fn http(&self, route: &ProviderAccount) -> &reqwest::Client {
        if route.use_proxy { &self.http_proxy } else { &self.http_direct }
    }

    /// Open the same connection pool as the upcoming decision, without inference or credentials.
    pub(crate) fn warm_transport(&self, route: &ProviderAccount, path: &str) {
        let request = self.http(route).head(format!("{}/{path}", route.base_url.trim_end_matches('/')));
        tauri::async_runtime::spawn(async move { let _ = request.send().await; });
    }

    /// Race one proposed Live response against normal generation. The model
    /// chooses directly, without a client-side probability threshold.
    pub(crate) async fn system_one(
        &self, cfg: &Config, trace: crate::live::trace::Trace<'_>,
        questions: &[(&str, &str)], expected: &str, state: impl FnOnce() -> Option<Value>,
    ) -> Option<()> {
        let route = cfg.system_one()?;
        let prompts: Vec<_> = questions.iter().map(|&(name, text)| (name, text, json!({"是":null,"否":null}))).collect();
        let answers = self.system_choices(route, trace, &prompts, state()?).await.ok()?;
        questions.iter().all(|&(name, _)| answers[name] == expected).then_some(())
    }

    pub(crate) async fn system_choices(
        &self, route: &ProviderAccount, trace: crate::live::trace::Trace<'_>,
        questions: &[(&str, &str, Value)], state: Value,
    ) -> Result<Value, String> {
        let started = std::time::Instant::now();
        let mut prompts = json!({});
        for &(name, instructions, ref criteria) in questions {
            prompts[name] = json!({"type":"choice","instructions":instructions,"criteria":criteria});
        }
        let result = async {
            self.http(route).post(format!("{}/systemone", route.base_url.trim_end_matches('/')))
                .bearer_auth(&route.api_key).header("ark-beta-systemone-api", "true")
                .json(&json!({
                    "model":"doubao-seed-2-1-lite-260915", "state":state, "questions":prompts
                })).send().await?.error_for_status()?.json::<Value>().await
        }.await;
        let mut choices = json!({});
        if let Ok(response) = &result {
            for &(name, _, _) in questions {
                choices[name] = response["answers"][name]["choice"].clone();
            }
        }
        trace.event("system_one", json!({"duration_ms":started.elapsed().as_millis(),
            "input_tokens":result.as_ref().ok().and_then(|r| r["usage"]["input_tokens"].as_u64()),
            "choice":choices.get("proposal").unwrap_or(&choices), "error":result.as_ref().err().map(ToString::to_string)}));
        result.map(|_| choices).map_err(|e| e.to_string())
    }

    /// Open (or refresh) a pooled TLS connection while the user is still typing.
    pub fn prewarm(&self, cfg: &Config, model: &str) {
        if CHATGPT.get().is_some_and(|cg| cg.ready()) {
            let http = crate::chatgpt::http_stream(cfg);
            tauri::async_runtime::spawn(async move {
                let _ = http.head(format!("{}/models", crate::chatgpt::API_BASE)).send().await;
            });
            return;
        }
        let route = cfg.route_for_model(model);
        if route.api_key.trim().is_empty() {
            return;
        }
        let http = self.http(&route).clone();
        let url = format!("{}/models", route.base_url.trim_end_matches('/'));
        tauri::async_runtime::spawn(async move {
            let _ = http.get(url).bearer_auth(route.api_key).send().await;
        });
    }

    /// One non-streamed completion answered as a JSON object (background jobs such
    /// as memory cards). None on any failure.
    pub async fn complete_json(&self, cfg: &Config, model: &str, messages: Vec<Value>) -> Option<Value> {
        let is_deep = background_is_deep(cfg, model);
        let route = cfg.route_for_model(model);
        if let Some((cg, cg_model)) = Self::chatgpt_target(cfg, is_deep) {
            if let Ok(token) = cg.access_token(&crate::chatgpt::http(cfg)).await {
                if let Some(v) = self
                    .complete_json_responses(cfg, &crate::chatgpt::http_stream(cfg), crate::chatgpt::API_BASE, &token, "chatgpt-plan", &cg_model, &messages, !is_deep, false, &background_effort(cfg))
                    .await
                {
                    return Some(v);
                }
            }
            if !cfg.agent_fallback_key || route.api_key.trim().is_empty() {
                return None;
            }
            crate::log!("complete_json: ChatGPT plan failed; falling back to API key");
        }
        if route.api_key.trim().is_empty() {
            return None;
        }
        if route.wire_api.eq_ignore_ascii_case("responses") {
            return self
                .complete_json_responses(cfg, self.http(&route), &route.base_url, &route.api_key, &route.provider, model, &messages, !is_deep, false, &background_effort(cfg))
                .await;
        }
        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let body = Self::json_body(&route.base_url, model, prepare_chat_messages(messages, &route.base_url, model));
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
        self.record_usage(cfg, &route.provider, model, &v["usage"], true);
        Self::json_completion(&v)
    }

    /// A single cancellable JSON request for an interactive recovery attempt.
    /// One JSON answer from the ChatGPT plan's light model with OpenAI's hosted web
    /// search on; None when not signed in or the call fails.
    pub async fn chatgpt_search_json(&self, cfg: &Config, messages: Vec<Value>) -> Option<Value> {
        let (cg, model) = Self::chatgpt_target(cfg, false)?;
        let token = cg.access_token(&crate::chatgpt::http(cfg)).await.ok()?;
        self.complete_json_responses(cfg, &crate::chatgpt::http_stream(cfg), crate::chatgpt::API_BASE, &token, "chatgpt-plan", &model, &messages, true, true, &background_effort(cfg))
            .await
    }

    /// Whether the ChatGPT plan can be used now (signed in, plan usage allowed).
    pub fn chatgpt_ready() -> bool {
        CHATGPT.get().is_some_and(|cg| cg.ready())
    }

    /// Open the same proxy/TLS route used by the first desktop turn. No account
    /// headers, user input or inference. A failed warmup never delays a turn.
    pub(crate) fn warm_desktop_transport(&self, cfg: &Config) {
        if !Self::chatgpt_ready() { return; }
        let transport = self.plan_transport.clone();
        let cfg = cfg.clone();
        tauri::async_runtime::spawn(async move {
            let Ok(proxy) = tokio::task::spawn_blocking(move || crate::dsh::resolve_codex_proxy(&cfg)).await else { return };
            let clients = transport.for_route(proxy);
            let started = std::time::Instant::now();
            let response = clients.stream.head(format!("{}/models", crate::chatgpt::API_BASE))
                .timeout(std::time::Duration::from_secs(5)).send().await;
            crate::log!("desktop plan transport: headers={} elapsed_ms={}", response.is_ok(), started.elapsed().as_millis());
        });
    }

    pub async fn complete_json_once(&self, cfg: &Config, model: &str, messages: Vec<Value>) -> Option<Value> {
        let is_deep = background_is_deep(cfg, model);
        let route = cfg.route_for_model(model);
        if let Some((cg, cg_model)) = Self::chatgpt_target(cfg, is_deep) {
            if let Ok(token) = cg.access_token(&crate::chatgpt::http(cfg)).await {
                if let Some(v) = self
                    .complete_json_responses(cfg, &crate::chatgpt::http_stream(cfg), crate::chatgpt::API_BASE, &token, "chatgpt-plan", &cg_model, &messages, !is_deep, false, &background_effort(cfg))
                    .await
                {
                    return Some(v);
                }
            }
            if !cfg.agent_fallback_key || route.api_key.trim().is_empty() {
                return None;
            }
        }
        if route.api_key.trim().is_empty() {
            return None;
        }
        if route.wire_api.eq_ignore_ascii_case("responses") {
            return self
                .complete_json_responses(cfg, self.http(&route), &route.base_url, &route.api_key, &route.provider, model, &messages, !is_deep, false, &background_effort(cfg))
                .await;
        }
        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let response = self.http(&route).post(url).bearer_auth(&route.api_key)
            .json(&Self::json_body(&route.base_url, model, prepare_chat_messages(messages, &route.base_url, model))).send().await.ok()?;
        let value = response.error_for_status().ok()?.json::<Value>().await.ok()?;
        self.record_usage(cfg, &route.provider, model, &value["usage"], true);
        Self::json_completion(&value)
    }

    // Live memory has its own model and effort. A background summary must
    // never advance the generation counter of a foreground model stream.
    pub(crate) async fn live_summary(
        &self, cfg: &Config, model: &str, effort: &str, messages: &[Value],
    ) -> Option<Value> {
        let cg = CHATGPT.get().filter(|cg| cg.signed_in_with_plan())?;
        let clients = self.plan_transport.for_route(crate::dsh::resolve_codex_proxy(cfg));
        let token = cg.access_token(&clients.auth).await.ok()?;
        self.complete_json_responses(
            cfg, &clients.stream, crate::chatgpt::API_BASE, &token, "chatgpt-plan", model, messages, true, false, effort,
        ).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_json_responses(
        &self,
        cfg: &Config,
        http: &reqwest::Client,
        base_url: &str,
        token: &str,
        provider: &str,
        model: &str,
        messages: &[Value],
        is_bg_fast: bool,
        web_search: bool,
        effort: &str,
    ) -> Option<Value> {
        let (instructions, input) = json_responses_input(messages);
        let mut body = json!({
            "model": model,
            "stream": true,
            "store": false,
            "input": input,
            "text": {"format": {"type": "json_object"}},
            "reasoning": {"effort": effort},
        });
        if web_search {
            // OpenAI's hosted search; the JSON comes from the instructions, as JSON
            // mode and the search tool do not go together.
            body["tools"] = json!([{"type": "web_search"}]);
            // Hosted search does not run with minimal reasoning.
            if body["reasoning"]["effort"] == "minimal" {
                body["reasoning"]["effort"] = json!("low");
            }
            if let Some(o) = body.as_object_mut() {
                o.remove("text");
            }
        }
        if !instructions.is_empty() {
            body["instructions"] = json!(instructions);
        }
        let key = cache_key(&instructions, model, None);
        if provider == "chatgpt-plan" || base_url.contains("api.openai.com") {
            body["prompt_cache_key"] = json!(key);
        }
        let url = format!("{}/responses", base_url.trim_end_matches('/'));
        let resp = with_cache_session(http.post(&url), provider, &key)
            .bearer_auth(token)
            .json(&body)
            .timeout(std::time::Duration::from_secs(if web_search { 240 } else { 120 }))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            crate::log!("complete_json_responses: HTTP {status} {}", text.chars().take(200).collect::<String>());
            return None;
        }
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut current_event: Option<String> = None;
        let mut acc = ResponsesStreamAcc::default();
        while let Some(chunk) = stream.next().await {
            let Ok(c) = chunk else { return None };
            buf.extend_from_slice(&c);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    current_event = None;
                    continue;
                }
                if let Some(ev) = trimmed.strip_prefix("event:") {
                    current_event = Some(ev.trim().to_string());
                    continue;
                }
                let Some(data) = trimmed.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                let _ = acc.feed_event(current_event.as_deref(), &v, 0, false, |_| {});
            }
        }
        if let Some(err) = acc.failed_message {
            crate::log!("complete_json_responses: failed: {err}");
            return None;
        }
        if let Some(usage) = &acc.usage {
            self.record_usage(cfg, provider, model, usage, is_bg_fast);
        }
        let cleaned = clean_reply(&acc.content);
        let raw = cleaned.trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
        serde_json::from_str(raw).ok()
    }

    fn json_body(base_url: &str, model: &str, mut messages: Vec<Value>) -> Value {
        // JSON mode on some providers (DeepSeek) rejects a request whose prompt never
        // says "json", and the call then silently yields nothing.
        if !messages.iter().any(|m| m.to_string().to_lowercase().contains("json")) {
            messages.insert(0, json!({"role": "system", "content": "Reply with a single JSON object."}));
        }
        let mut body = json!({
            "model": model,
            "messages": messages,
            "response_format": {"type": "json_object"},
        });
        // Background extraction: disable thinking on providers that support switching it off.
        let no_think = base_url.contains("bigmodel.cn") || base_url.to_ascii_lowercase().contains("deepseek.com");
        set_effort(&mut body, base_url, if no_think { "none" } else { "low" });
        body
    }

    #[cfg(test)]
    pub(crate) fn json_body_for_test(messages: Vec<Value>) -> Value {
        Self::json_body("https://api.deepseek.com", "deepseek-chat", messages)
    }

    fn json_completion(v: &Value) -> Option<Value> {
        let text = v["choices"][0]["message"]["content"].as_str()?;
        serde_json::from_str(clean_reply(text).trim_start_matches("```json").trim_end_matches("```")).ok()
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
        let slot = if model == cfg.deep_model() { Slot::Deep } else { Slot::Fast };
        self.stream_inner(cfg, slot, model, cfg.route_for_model(model), effort, messages, tools, channel, None).await
    }

    /// `stream` for a slot named outright (model and provider from that slot), where
    /// two slots may share a model name.
    pub async fn stream_slot(
        &self,
        cfg: &Config,
        slot: Slot,
        effort: &str,
        messages: Vec<Value>,
        tools: Option<Value>,
        channel: &Channel<StreamEvent>,
    ) -> Outcome {
        let (model, name) = match slot {
            Slot::Deep => (cfg.deep_model().to_string(), "deep"),
            Slot::Fast => (cfg.model.clone(), "fast"),
            Slot::Agent => (cfg.agent_model.clone(), "agent"),
        };
        self.stream_inner(cfg, slot, &model, cfg.route_for_slot(name), effort, messages, tools, channel, None).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_inner(
        &self,
        cfg: &Config,
        slot: Slot,
        model: &str,
        route: ProviderAccount,
        effort: &str,
        messages: Vec<Value>,
        tools: Option<Value>,
        channel: &Channel<StreamEvent>,
        main_attempt: Option<(u64, u8)>,
    ) -> Outcome {
        let tools = tools.map(unique_tools);
        let responsive = slot == Slot::Agent && LIVE_RESPONSIVE.try_with(|v| *v).unwrap_or(false);
        let my_gen = main_attempt.map(|a| a.0).unwrap_or_else(|| self.generation.fetch_add(1, Ordering::SeqCst) + 1);
        let main = main_attempt.is_some();
        self.last_auth_failed.store(false, Ordering::SeqCst);
        self.last_plan_exhausted.store(false, Ordering::SeqCst);
        let started = std::time::Instant::now();
        let is_deep = slot != Slot::Fast;
        let fail = |message: String| {
            crate::log!("llm error: {message}");
            let _ = channel.send(StreamEvent::Error { message });
            Outcome::Failed
        };

        // Priority 1: ChatGPT plan via SIWC Responses API (`POST /v1/responses`),
        // with automatic fallback to the slot's API key on quota/auth/pre-output errors.
        if let Some((cg, cg_model)) = Self::chatgpt_target_for(cfg, slot) {
            let can_fallback = cfg.agent_fallback_key && !route.api_key.trim().is_empty();
            // Short chats on the plan share the Codex tasks' effort. (The main chat's
            // effort is passed in by its caller: the deep slot also runs browser and
            // Computer Use steps, which keep their own effort.)
            let plan_effort = (slot == Slot::Agent).then(|| cg.active_codex_effort(cfg)).flatten();
            let effort = live_effort(plan_effort.as_deref().unwrap_or(effort), responsive);
            let clients = self.plan_transport.for_route(crate::dsh::resolve_codex_proxy(cfg));
            let attempt = match cg.access_token(&clients.auth).await {
                Ok(token) => {
                    self.stream_responses_raw(
                        cfg,
                        &clients.stream,
                        crate::chatgpt::API_BASE,
                        &token,
                        "chatgpt-plan",
                        &cg_model,
                        effort,
                        &messages,
                        tools.as_ref(),
                        my_gen,
                        started,
                        channel,
                        !is_deep,
                        main,
                    )
                    .await
                }
                Err(e) => ResponsesAttempt::PreOutputErr {
                    message: format!("ChatGPT 登录不可用：{e}"),
                    auth_failed: true,
                    plan_exhausted: false,
                },
            };
            match attempt {
                ResponsesAttempt::Ok(outcome) => return outcome,
                ResponsesAttempt::MidStreamFailed => return Outcome::Failed,
                ResponsesAttempt::PreOutputErr { message, auth_failed, plan_exhausted } => {
                    if can_fallback && !live_steps::published() {
                        crate::log!("llm: ChatGPT plan unavailable ({message}); falling back to API key");
                    } else {
                        if auth_failed {
                            self.last_auth_failed.store(true, Ordering::SeqCst);
                        }
                        if plan_exhausted {
                            self.last_plan_exhausted.store(true, Ordering::SeqCst);
                        }
                        return fail(message);
                    }
                }
            }
        }

        if route.api_key.trim().is_empty() {
            self.last_auth_failed.store(true, Ordering::SeqCst);
            return fail("没有配置 API Key：请先用 ChatGPT 账号登录，或在左上角设置中配置 API Key".into());
        }

        if route.wire_api.eq_ignore_ascii_case("responses") {
            return match self
                .stream_responses_raw(
                    cfg,
                    self.http(&route),
                    &route.base_url,
                    &route.api_key,
                    &route.provider,
                    model,
                    live_effort(effort, responsive),
                    &messages,
                    tools.as_ref(),
                    my_gen,
                    started,
                    channel,
                    !is_deep,
                    main,
                )
                .await
            {
                ResponsesAttempt::Ok(outcome) => outcome,
                ResponsesAttempt::MidStreamFailed => Outcome::Failed,
                ResponsesAttempt::PreOutputErr { message, auth_failed, plan_exhausted } => {
                    if auth_failed {
                        self.last_auth_failed.store(true, Ordering::SeqCst);
                    }
                    if plan_exhausted {
                        self.last_plan_exhausted.store(true, Ordering::SeqCst);
                    }
                    fail(message)
                }
            };
        }

        let url = format!("{}/chat/completions", route.base_url.trim_end_matches('/'));
        let mut body = json!({
            "model": model,
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": prepare_chat_messages(messages, &route.base_url, model),
        });
        chat_effort(&mut body, &route.base_url, model, effort, responsive);
        crate::live::trace::transport("model_effort", || json!({"responsive":responsive,
            "effort":body["reasoning_effort"],"thinking":body["thinking"]["type"]}));
        let has_tools = tools.is_some();
        if let Some(mut tools) = tools {
            for tool in tools.as_array_mut().into_iter().flatten() {
                if let Some(function) = tool.get_mut("function") {
                    function["strict"] = json!(false);
                }
            }
            body["tools"] = tools;
        }
        let primary = self.http(&route);
        let alternate = if route.use_proxy { &self.http_direct } else { &self.http_proxy };
        let mut last_err = None;
        let mut resp_opt = None;
        for (attempt, client) in [(0u8, primary), (1u8, primary), (2u8, alternate)] {
            // Main chat owns a single retry budget across send, stream and validation.
            if live_steps::active() && attempt > 0 {break;}
            if main_attempt.is_some_and(|(_, n)| n != attempt) { continue; }
            if self.generation.load(Ordering::SeqCst) != my_gen {
                return Outcome::Failed;
            }
            trace_model_request("chat", model, attempt, &body["messages"]);
            match client.post(&url).bearer_auth(&route.api_key).json(&body).send().await {
                Ok(r) => {
                    trace_model_headers(&r, started);
                    resp_opt = Some(r);
                    break;
                }
                Err(e) => {
                    crate::log!("llm: send attempt {attempt} failed for {url}: {e:?}");
                    crate::live::trace::transport("model_send_failed", || json!({
                        "api":"chat","model":model,"attempt":attempt,"elapsed_ms":started.elapsed().as_millis(),
                        "timeout":e.is_timeout(),"connect":e.is_connect(),"retry":!main && !live_steps::active() && attempt < 2,
                    }));
                    last_err = Some(e);
                    if !main && !live_steps::active() && attempt < 2 {
                        tokio::time::sleep(request_retry_delay(attempt)).await;
                    }
                }
            }
        }
        let resp = match resp_opt {
            Some(r) => r,
            None => {
                let e = last_err.unwrap();
                return fail(format!("请求失败：{e}"));
            }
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
        let mut live = LiveText::default();
        let mut ttft: Option<u64> = None;
        let mut first_tool_ms = None;
        // Streamed tool calls, by index: id, name and JSON arguments arrive in pieces.
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut reasoning = String::new();
        let mut last_usage: Option<Value> = None;
        let mut ended = false;
        'chat: while let Some(chunk) = stream.next().await {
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
                    ended = true;
                    if main {
                        break 'chat;
                    }
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    if main || live_steps::active() { return fail("流中断：模型事件不完整".into()); }
                    continue;
                };
                live_steps::received(started);
                if main || live_steps::active() {
                    if !v["error"].is_null() {
                        return fail(format!("模型流错误：{}", v["error"]["code"].as_str().unwrap_or("unknown")));
                    }
                    if let Some(reason) = v["choices"][0]["finish_reason"].as_str() {
                        if matches!(reason, "length" | "content_filter" | "insufficient_system_resource") {
                            return fail(format!("模型未完成输出：{reason}"));
                        }
                        ended = true;
                    }
                }
                if !v["usage"].is_null() {
                    last_usage = Some(v["usage"].clone());
                }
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
                    if !calls_delta.is_empty() {
                        first_tool_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                    }
                    for (pos, c) in calls_delta.iter().enumerate() {
                        let raw_idx = c["index"].as_u64().map(|i| i as usize).unwrap_or(pos);
                        let new_id = c["id"].as_str().filter(|s| !s.is_empty());
                        let target_idx = if let Some(id) = new_id {
                            if calls.get(raw_idx).is_some_and(|tc| tc.id == id) {
                                raw_idx
                            } else if let Some(existing) = calls.iter().position(|tc| tc.id == id)
                                .filter(|_| c["index"].is_null() || raw_idx < calls.len() && !calls[raw_idx].id.is_empty())
                            {
                                existing
                            } else if raw_idx < calls.len() && calls[raw_idx].id.is_empty() && calls[raw_idx].name.is_empty() {
                                raw_idx
                            } else if raw_idx < calls.len() {
                                // Gemini sends parallel tool_calls with colliding index 0 and distinct ids.
                                calls.push(ToolCall::default());
                                calls.len() - 1
                            } else {
                                calls.resize(raw_idx + 1, ToolCall::default());
                                raw_idx
                            }
                        } else {
                            let idx = if raw_idx == 0 && calls.len() > 1 && c["index"].is_null() {
                                calls.len() - 1
                            } else {
                                raw_idx
                            };
                            if calls.len() <= idx {
                                calls.resize(idx + 1, ToolCall::default());
                            }
                            idx
                        };
                        let call = &mut calls[target_idx];
                        if let Some(id) = new_id {
                            if call.id.is_empty() {
                                call.id = id.to_string();
                            }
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
                    live_steps::accept(&calls);
                }
                if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                    ttft.get_or_insert(started.elapsed().as_millis() as u64);
                    content.push_str(t);
                    if let Some(d) = live.next(&content) {
                        let _ = channel.send(StreamEvent::Delta { text: d });
                    }
                }
            }
        }
        if (main || live_steps::published()) && !ended {
            return fail("流中断：缺少结束标记".into());
        }
        if let Some(usage) = &last_usage {
            self.record_usage(cfg, &route.provider, model, usage, false);
        }
        crate::log!("llm stream: ttft={ttft:?}ms total={}ms", started.elapsed().as_millis());
        crate::live::trace::transport("model_stream_finished", || json!({
            "api":"chat","model":model,"ttft_ms":ttft,"duration_ms":started.elapsed().as_millis(),
            "prompt_tokens":last_usage.as_ref().and_then(|v|v["prompt_tokens"].as_u64()),
            "cached_tokens":last_usage.as_ref().and_then(|v|v["prompt_cache_hit_tokens"].as_u64().or_else(||v["prompt_tokens_details"]["cached_tokens"].as_u64())),
            "reasoning_tokens":last_usage.as_ref().and_then(|v|v["completion_tokens_details"]["reasoning_tokens"].as_u64()),
            "first_tool_ms":first_tool_ms,"tool_argument_bytes":calls.iter().map(|c|c.args.len()).sum::<usize>(),
            "finish_only":calls.len()==1 && calls[0].name=="finish",
        }));
        calls.retain(|c| !c.name.is_empty());
        if self.generation.load(Ordering::SeqCst) == my_gen && !calls.is_empty() {
            for (i, c) in calls.iter_mut().enumerate() {
                if c.id.is_empty() {
                    c.id = format!("call_{i}");
                }
            }
            return Outcome::Tools { calls, content: clean_reply(&content), reasoning, response_items: Vec::new() };
        }
        if main && tool_markup_at(&content).is_some() {
            return fail("回复含有未解析的工具标记".into());
        }
        let Some(content) = final_reply(&content) else { return Outcome::Failed };
        if let Some(d) = live.finish(&content) {
            let _ = channel.send(StreamEvent::Delta { text: d });
        }
        let _ = channel.send(StreamEvent::Done {
            content: content.clone(),
            ttft_ms: ttft,
            total_ms: started.elapsed().as_millis() as u64,
        });
        Outcome::Answer(content)
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_responses_raw(
        &self,
        cfg: &Config,
        http: &reqwest::Client,
        base_url: &str,
        token: &str,
        provider: &str,
        model: &str,
        effort: &str,
        messages: &[Value],
        tools: Option<&Value>,
        my_gen: u64,
        started: std::time::Instant,
        channel: &Channel<StreamEvent>,
        is_bg_fast: bool,
        main: bool,
    ) -> ResponsesAttempt {
        let (instructions, input) = messages_to_responses_input(messages);
        let key = cache_key(&instructions, model, input.first());
        let mut body = json!({
            "model": model,
            "stream": true,
            "store": false,
            "input": input,
        });
        if !instructions.is_empty() {
            body["instructions"] = json!(instructions);
        }
        if provider == "chatgpt-plan" || base_url.contains("api.openai.com") {
            body["prompt_cache_key"] = json!(key);
        }
        let has_tools = tools.is_some();
        if let Some(t) = tools {
            body["tools"] = tools_to_responses(t);
        }
        if effort == "none" && provider == "chatgpt-plan" {
            // Omission selects the service default (potentially medium).
            body["reasoning"] = json!({"effort": "none"});
        } else if effort != "none" {
            body["reasoning"] = json!({"effort": effort, "summary": "auto"});
            if provider == "chatgpt-plan" || base_url.contains("api.openai.com") {
                body["include"] = json!(["reasoning.encrypted_content"]);
            }
        }
        let url = format!("{}/responses", base_url.trim_end_matches('/'));
        let mut resp_opt = None;
        let mut last_err = None;
        for attempt in 0..(if main || live_steps::active() { 1u8 } else { 2u8 }) {
            if self.generation.load(Ordering::SeqCst) != my_gen {
                return ResponsesAttempt::Ok(Outcome::Failed);
            }
            trace_model_request("responses", model, attempt, &body["input"]);
            match with_cache_session(http.post(&url), provider, &key).bearer_auth(token).json(&body).send().await {
                Ok(r) => {
                    trace_model_headers(&r, started);
                    resp_opt = Some(r);
                    break;
                }
                Err(e) => {
                    crate::log!("llm responses: send attempt {attempt} failed for {url}: {e:?}");
                    crate::live::trace::transport("model_send_failed", || json!({
                        "api":"responses","model":model,"attempt":attempt,"elapsed_ms":started.elapsed().as_millis(),
                        "timeout":e.is_timeout(),"connect":e.is_connect(),"retry":!main && !live_steps::active() && attempt == 0,
                    }));
                    last_err = Some(e);
                    if !main && !live_steps::active() && attempt == 0 {
                        tokio::time::sleep(request_retry_delay(attempt)).await;
                    }
                }
            }
        }
        let resp = match resp_opt {
            Some(r) => r,
            None => {
                let e = last_err.unwrap();
                return ResponsesAttempt::PreOutputErr {
                    message: format!("请求失败：{}", e.without_url()),
                    auth_failed: false,
                    plan_exhausted: false,
                };
            }
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let plan_exhausted = status.as_u16() == 429 && text.contains("subscription_sharing_usage_limit_exceeded");
            let auth_failed = matches!(status.as_u16(), 401 | 402 | 403);
            let message = if plan_exhausted {
                "ChatGPT 套餐额度已用完，可在 ChatGPT 用量页查看或改用 API Key".into()
            } else {
                format!("API 返回 {status}：{}", text.chars().take(400).collect::<String>())
            };
            return ResponsesAttempt::PreOutputErr { message, auth_failed, plan_exhausted };
        }

        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut current_event: Option<String> = None;
        let mut acc = ResponsesStreamAcc::default();
        let mut ended = false;
        while let Some(chunk) = stream.next().await {
            if self.generation.load(Ordering::SeqCst) != my_gen {
                break;
            }
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("流中断：{e}");
                    if !acc.emitted_visible {
                        return ResponsesAttempt::PreOutputErr { message: msg, auth_failed: false, plan_exhausted: false };
                    }
                    crate::log!("llm responses error: {msg}");
                    let _ = channel.send(StreamEvent::Error { message: msg });
                    return ResponsesAttempt::MidStreamFailed;
                }
            };
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    current_event = None;
                    continue;
                }
                if let Some(ev) = trimmed.strip_prefix("event:") {
                    current_event = Some(ev.trim().to_string());
                    continue;
                }
                let Some(data) = trimmed.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    if main || live_steps::active() {
                        acc.failed_message = Some("流中断：模型事件不完整".into());
                        break;
                    }
                    continue;
                };
                live_steps::received(started);
                if v["type"].as_str().or(current_event.as_deref()) == Some("response.completed") {
                    ended = true;
                }
                let elapsed = started.elapsed().as_millis() as u64;
                if let Err(msg) = acc.feed_event(current_event.as_deref(), &v, elapsed, has_tools, |ev| {
                    let _ = channel.send(ev);
                }) {
                    if !acc.emitted_visible {
                        return ResponsesAttempt::PreOutputErr { message: msg, auth_failed: false, plan_exhausted: false };
                    }
                    crate::log!("llm responses error: {msg}");
                    let _ = channel.send(StreamEvent::Error { message: msg });
                    return ResponsesAttempt::MidStreamFailed;
                }
            }
        }
        if (main || live_steps::published()) && !ended && acc.failed_message.is_none() {
            acc.failed_message = Some("流中断：未收到完整响应".into());
        }
        if let Some(err) = acc.failed_message {
            let message = if acc.plan_exhausted {
                "ChatGPT 套餐额度已用完，可在 ChatGPT 用量页查看或改用 API Key".into()
            } else {
                err
            };
            if !acc.emitted_visible {
                return ResponsesAttempt::PreOutputErr {
                    message,
                    auth_failed: acc.auth_failed,
                    plan_exhausted: acc.plan_exhausted,
                };
            }
            if acc.auth_failed {
                self.last_auth_failed.store(true, Ordering::SeqCst);
            }
            if acc.plan_exhausted {
                self.last_plan_exhausted.store(true, Ordering::SeqCst);
            }
            crate::log!("llm responses error: {message}");
            let _ = channel.send(StreamEvent::Error { message });
            return ResponsesAttempt::MidStreamFailed;
        }
        if let Some(usage) = &acc.usage {
            self.record_usage(cfg, provider, model, usage, is_bg_fast);
        }
        crate::log!("llm responses stream ({provider}/{model}): ttft={:?}ms total={}ms", acc.ttft, started.elapsed().as_millis());
        crate::live::trace::transport("model_stream_finished", || json!({
            "api":"responses","model":model,"effort":body["reasoning"]["effort"],"ttft_ms":acc.ttft,"duration_ms":started.elapsed().as_millis(),
            "prompt_tokens":acc.usage.as_ref().and_then(|v|v["input_tokens"].as_u64()),
            "cached_tokens":acc.usage.as_ref().and_then(|v|v["input_tokens_details"]["cached_tokens"].as_u64()),
            "reasoning_tokens":acc.usage.as_ref().and_then(|v|v["output_tokens_details"]["reasoning_tokens"].as_u64()),
            "first_tool_ms":acc.first_tool_ms,"tool_argument_bytes":acc.calls.iter().map(|c|c.args.len()).sum::<usize>(),
            "finish_only":acc.calls.len()==1 && acc.calls[0].name=="finish",
        }));
        acc.calls.retain(|c| !c.name.is_empty());
        if self.generation.load(Ordering::SeqCst) == my_gen && !acc.calls.is_empty() {
            for (i, c) in acc.calls.iter_mut().enumerate() {
                if c.id.is_empty() {
                    c.id = format!("call_{i}");
                }
            }
            return ResponsesAttempt::Ok(Outcome::Tools {
                calls: acc.calls,
                content: clean_reply(&acc.content),
                reasoning: acc.reasoning,
                response_items: acc.response_items,
            });
        }
        if main && tool_markup_at(&acc.content).is_some() {
            let _ = channel.send(StreamEvent::Error { message: "回复含有未解析的工具标记".into() });
            return ResponsesAttempt::MidStreamFailed;
        }
        let Some(content) = final_reply(&acc.content) else { return ResponsesAttempt::Ok(Outcome::Failed) };
        if let Some(d) = acc.live.finish(&content) {
            let _ = channel.send(StreamEvent::Delta { text: d });
        }
        let _ = channel.send(StreamEvent::Done {
            content: content.clone(),
            ttft_ms: acc.ttft,
            total_ms: started.elapsed().as_millis() as u64,
        });
        ResponsesAttempt::Ok(Outcome::Answer(content))
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    pub calls: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    pub provider: String,
    pub calls: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotUsage {
    pub slot: String,
    pub calls: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyUsage {
    pub day: String,
    pub calls: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub today: UsageBucket,
    pub week: UsageBucket,
    pub all: UsageBucket,
    pub by_model: Vec<ModelUsage>,
    pub by_slot: Vec<SlotUsage>,
    pub daily: Vec<DailyUsage>,
}

pub fn usage_summary(db: &crate::db::Db) -> UsageSummary {
    use chrono::{Duration, Local, TimeZone};
    let now_local = Local::now();
    let today_start = Local
        .from_local_datetime(&now_local.date_naive().and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|d| d.timestamp())
        .unwrap_or_else(|| now_local.timestamp() - 86_400);
    let week_start = today_start - 6 * 86_400;

    let mut summary = UsageSummary::default();
    let _ = db.with(|c| {
        let query_bucket = |since: i64| -> rusqlite::Result<UsageBucket> {
            c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(cached_tokens), 0), COALESCE(SUM(completion_tokens), 0), COALESCE(SUM(total_tokens), 0)
                 FROM usage_logs WHERE ts >= ?1",
                [since],
                |r| Ok(UsageBucket {
                    calls: r.get::<_, i64>(0)? as u64,
                    prompt_tokens: r.get::<_, i64>(1)? as u64,
                    cached_tokens: r.get::<_, i64>(2)? as u64,
                    completion_tokens: r.get::<_, i64>(3)? as u64,
                    total_tokens: r.get::<_, i64>(4)? as u64,
                }),
            )
        };
        summary.today = query_bucket(today_start)?;
        summary.week = query_bucket(week_start)?;
        summary.all = query_bucket(0)?;

        let mut st_model = c.prepare(
            "SELECT model, provider, COUNT(*), SUM(prompt_tokens), SUM(cached_tokens), SUM(completion_tokens), SUM(total_tokens)
             FROM usage_logs GROUP BY model, provider ORDER BY SUM(total_tokens) DESC LIMIT 12",
        )?;
        summary.by_model = st_model
            .query_map([], |r| {
                Ok(ModelUsage {
                    model: r.get(0)?,
                    provider: r.get(1)?,
                    calls: r.get::<_, i64>(2)? as u64,
                    prompt_tokens: r.get::<_, i64>(3)? as u64,
                    cached_tokens: r.get::<_, i64>(4)? as u64,
                    completion_tokens: r.get::<_, i64>(5)? as u64,
                    total_tokens: r.get::<_, i64>(6)? as u64,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        let mut st_slot = c.prepare(
            "SELECT slot, COUNT(*), SUM(total_tokens)
             FROM usage_logs GROUP BY slot ORDER BY SUM(total_tokens) DESC",
        )?;
        summary.by_slot = st_slot
            .query_map([], |r| {
                Ok(SlotUsage {
                    slot: r.get(0)?,
                    calls: r.get::<_, i64>(1)? as u64,
                    total_tokens: r.get::<_, i64>(2)? as u64,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        let mut daily = Vec::with_capacity(7);
        for offset in (0..7).rev() {
            let day_date = now_local.date_naive() - Duration::days(offset);
            let start = Local
                .from_local_datetime(&day_date.and_hms_opt(0, 0, 0).unwrap())
                .single()
                .map(|d| d.timestamp())
                .unwrap_or(today_start - offset * 86_400);
            let end = start + 86_400;
            let (calls, total) = c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(total_tokens), 0) FROM usage_logs WHERE ts >= ?1 AND ts < ?2",
                rusqlite::params![start, end],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
            )?;
            daily.push(DailyUsage {
                day: day_date.format("%m-%d").to_string(),
                calls,
                total_tokens: total,
            });
        }
        summary.daily = daily;
        Ok(())
    });
    summary
}

// JSON mode requires an explicit instruction in message text. Searching serialized
// input also matches arbitrary base64 image bytes, tool arguments and metadata.
fn json_responses_input(messages: &[Value]) -> (String, Vec<Value>) {
    let (instructions, mut input) = messages_to_responses_input(messages);
    input.push(json!({"role": "user", "content": [{"type": "input_text", "text": "Reply with a single JSON object."}]}));
    (instructions, input)
}

#[cfg(test)]
mod json_mode_tests {
    use super::*;

    #[test]
    fn parallel_streams_share_transport_but_cancel_independently() {
        let client = Llm::new(&Config::default());
        let draft = client.independent_stream();
        let executor = client.independent_stream();
        assert!(Arc::ptr_eq(&draft.plan_transport, &executor.plan_transport));
        executor.cancel();
        assert_eq!(draft.generation.load(Ordering::SeqCst), 0);
        assert_eq!(executor.generation.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn live_responsive_effort_is_per_request() {
        let mut body = json!({});
        chat_effort(&mut body, "", "deepseek-flash", "medium", true);
        assert_eq!(body, json!({"thinking":{"type":"disabled"}}));
        let mut normal = json!({});
        chat_effort(&mut normal, "", "deepseek-flash", "medium", false);
        assert_eq!(normal, json!({"reasoning_effort":"medium"}));
        assert_eq!(live_effort("high", true), "low");
        assert_eq!(live_effort("none", true), "none");
        assert_eq!(live_effort("high", false), "high");
    }

    #[tokio::test]
    async fn computer_request_retry_delay_is_scoped_to_computer_use() {
        let (live, standard) = tokio::join!(
            COMPUTER_MODEL_RETRIES.scope((), async {
                tokio::task::yield_now().await;
                [request_retry_delay(0).as_millis(), request_retry_delay(1).as_millis()]
            }),
            async { [request_retry_delay(0).as_millis(), request_retry_delay(1).as_millis()] },
        );
        assert_eq!(live, [100, 200]);
        assert_eq!(standard, [300, 500]);
        assert_eq!(request_retry_delay(0).as_millis(), 300);
    }

    #[test]
    fn desktop_is_selected_once_even_with_parallel_delegation() {
        let calls = ["delegate_to_agent", "computer_use", "computer_use", "look_at_screen"]
            .map(|name| ToolCall { name:name.into(), ..Default::default() });
        assert_eq!(quick_desktop_index(&calls), Some(1));
        assert_eq!(quick_desktop_index(&calls[..1]), None);
    }

    #[test]
    fn short_chat_can_operate_the_desktop_without_an_agent() {
        for delegate in [false, true] {
            for memory in [false, true] {
                let menu = super::quick_tools(delegate, true, memory).unwrap();
                let list = menu.as_array().unwrap();
                assert_eq!(list.iter().filter(|t| t["function"]["name"] == "computer_use").count(), 1);
                let mut names = std::collections::HashSet::new();
                assert!(list.iter().all(|t| names.insert(t["function"]["name"].as_str().unwrap())));
            }
        }
    }

    #[test]
    fn tool_menu_keeps_first_schema_and_non_function_entries() {
        let t = json!([{"type":"function","function":{"name":"ask_user","description":"first"}},
            {"type":"web_search"},{"type":"function","name":"ask_user"},
            {"type":"function","function":{"name":"observe"}}]);
        assert_eq!(unique_tools(t.clone()), json!([t[0],t[1],t[3]]));
    }

    #[test]
    fn responses_followup_keeps_prose_and_never_inserts_chat_only_fields() {
        let turns = [
            json!({"role":"user","content":"查一下日期"}),
            json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"observe","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"未列出"}),
            json!({"role":"assistant","content":"这里没写日期。"}),
            json!({"role":"user","content":"可以去网上查"}),
        ];
        let (_, input) = messages_to_responses_input(&turns);
        assert_eq!(input[1]["call_id"],input[2]["call_id"]);
        assert_eq!(input[3], json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"这里没写日期。"}]}));
        assert!(input.iter().all(|item|item.get("tool_calls").is_none()));
    }

    #[test]
    fn response_without_call_id_replays_the_executed_id() {
        let messages = vec![
            json!({"role":"assistant","tool_calls":[{"id":"call_0"}],
                "_response_items":[{"type":"reasoning","encrypted_content":"opaque"},
                    {"type":"function_call","name":"observe","arguments":"{}"}]}),
            json!({"role":"tool","tool_call_id":"call_0","content":"ok"}),
        ];
        let (_, input) = messages_to_responses_input(&messages);
        assert_eq!(input[0]["encrypted_content"],"opaque");
        assert_eq!(input[1]["call_id"],"call_0");
        assert_eq!(input[2]["call_id"],"call_0");
    }

    #[test]
    fn missing_ids_reordered_results_and_duplicate_response_items() {
        let mut items = json!([
            {"type":"function_call","id":"fc_a","call_id":""},
            {"type":"function_call","id":"fc_a","call_id":"call_fairy_1"},
            {"type":"function_call_output","call_id":"call_fairy_1","output":"second"},
            {"type":"function_call_output","call_id":"","output":"first"}
        ]);
        normalize_tool_ids(items.as_array_mut().unwrap());
        assert_ne!(items[0]["call_id"], items[1]["call_id"]);
        assert_eq!(items[0]["call_id"],items[3]["call_id"]);
        assert_eq!(items[1]["call_id"],items[2]["call_id"]);
        assert!(items[1].get("id").is_none());
    }

    #[test]
    fn unique_call_ids_in_multi_round_chat_and_responses() {
        let mut messages = Vec::new();
        for i in 0..3 {
            let original = if i == 2 { "parallel" } else { "call_0" };
            let calls = [original, "parallel"].map(|id| ToolCall {
                id: id.into(), name: "observe".into(), args: "{}".into(), ..Default::default()
            });
            let items = calls.iter().enumerate().map(|(n,c)| json!({
                "type":"function_call","id":format!("fc_{i}_{n}"),"call_id":c.id,
                "name":c.name,"arguments":c.args
            })).collect::<Vec<_>>();
            messages.push(tool_call_message_with_items(&calls, "", "reason", &items));
            for (n, c) in calls.iter().enumerate() {
                messages.push(json!({"role":"tool","tool_call_id":c.id,"content":format!("{i}-{n}")}));
            }
        }
        let chat = prepare_chat_messages(messages.clone(), "https://example.org", "test");
        let (_, responses) = messages_to_responses_input(&messages);
        let mut ids = std::collections::HashSet::new();
        for i in 0..3 {
            for n in 0..2 {
                let id = chat[3*i]["tool_calls"][n]["id"].as_str().unwrap();
                assert!(ids.insert(id), "tool_use ids must be unique: {id}");
                assert_eq!(chat[3*i+1+n]["tool_call_id"], id);
                assert_eq!(responses[4*i+n]["call_id"], id);
                assert_eq!(responses[4*i+n+2]["call_id"], id);
                assert_eq!(responses[4*i+n+2]["output"], format!("{i}-{n}"));
            }
        }
        assert_eq!(chat[0]["tool_calls"][0]["id"], "call_0");
        let prefix = prepare_chat_messages(messages[..6].to_vec(), "https://example.org", "test");
        assert_eq!(prefix, chat[..6]);
        assert_eq!(prepare_chat_messages(chat.clone(), "", ""), chat);
    }

    #[test]
    fn json_mode_requires_visible_instruction_even_when_image_contains_json() {
        let image = "data:image/jpeg;base64,/9j/JsOn";
        let msgs = [
            json!({"role":"system","content":"Output JSON"}),
            json!({"role":"user","content":[
                {"type":"text","text":"概括当前活动"},
                {"type":"image_url","image_url":{"url":image}}
            ]}),
        ];
        let (instructions, input) = json_responses_input(&msgs);
        assert_eq!(instructions, "Output JSON");
        assert_eq!(input[0]["content"][1]["image_url"], image);
        assert_eq!(input[1]["content"][0]["type"], "input_text");
        assert!(input[1]["content"][0]["text"].as_str().unwrap().contains("JSON"));
        assert_eq!(messages_to_responses_input(&msgs).1.len(), 1);
    }

    #[test]
    fn leaked_markup_and_thinking_are_taken_out() {
        let only = "<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name=\"workflow_list\">\n\n</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>";
        assert_eq!(clean_reply(only), "");
        assert_eq!(final_reply(only), None);
        let said = "好，我看看。\n<｜DSML｜function_calls><｜DSML｜invoke name=\"recall\"></｜DSML｜invoke></｜DSML｜function_calls>";
        assert_eq!(clean_reply(said), "好，我看看。");
        assert_eq!(clean_reply("x <|DSML|calls>"), "x");
        assert_eq!(clean_reply("<｜tool▁calls▁begin｜>…"), "");
        assert_eq!(clean_reply("行。<|tool_calls_section_begin|><|tool_call_begin|>functions.recall:0"), "行。");
        assert_eq!(clean_reply("查一下\n<tool_call>\n{\"name\": \"recall\"}\n</tool_call>"), "查一下");
        assert_eq!(clean_reply("<minimax:tool_call>\n<invoke name=\"x\">"), "");
        assert_eq!(clean_reply("<think>先想想</think>\n\n答案是 4。"), "答案是 4。");
        assert_eq!(clean_reply("模板替我开了标签\n</think>答案是 4。"), "答案是 4。");
        assert_eq!(final_reply("<think>还没想完"), None);
        assert_eq!(final_reply("  "), Some(String::new()));
        for fine in [
            "DSML 是 DeepSeek 的标记语言", "a < b | c DSML", "<b>tool▁call</b>",
            "Qwen 用 `<tool_call>` 包工具调用", "```\n<think>x</think>\n<tool_call>\n```",
        ] {
            assert_eq!(clean_reply(fine), fine);
        }
    }

    #[test]
    fn streaming_never_shows_markup() {
        let full = "好，我看看。<｜DSML｜function_calls><｜DSML｜invoke name=\"recall\">";
        let mut live = LiveText::default();
        let mut shown = String::new();
        let mut so_far = String::new();
        for ch in full.chars() {
            so_far.push(ch);
            if let Some(d) = live.next(&so_far) {
                shown.push_str(&d);
            }
        }
        assert_eq!(shown, "好，我看看。");
        let mut live = LiveText::default();
        let mut shown = String::new();
        let mut so_far = String::new();
        for piece in ["<thi", "nk>嗯", "……</think>", "1 < 2", "，对。"] {
            so_far.push_str(piece);
            if let Some(d) = live.next(&so_far) {
                shown.push_str(&d);
            }
        }
        if let Some(d) = live.finish(&clean_reply(&so_far)) {
            shown.push_str(&d);
        }
        assert_eq!(shown, "1 < 2，对。");
    }

    #[test]
    fn json_mode_requests_always_mention_json() {
        let body = Llm::json_body_for_test(vec![json!({"role": "user", "content": "Return {index: n}"})]);
        assert_eq!(body["thinking"]["type"], json!("disabled"));
        assert!(body["messages"].to_string().to_lowercase().contains("json"));
        let body = Llm::json_body_for_test(vec![json!({"role": "user", "content": "Return a JSON object"})]);
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn messages_convert_to_responses_input_with_images_and_encrypted_reasoning() {
        let encrypted = json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "enc_blob", "summary": []});
        let fc = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "recall", "arguments": "{\"q\":\"hi\"}"});
        let assistant_turn = tool_call_message_with_items(
            &[ToolCall { id: "call_1".into(), name: "recall".into(), args: "{\"q\":\"hi\"}".into(), extra_content: None }],
            "",
            "thinking",
            &[encrypted.clone(), fc.clone()],
        );
        let msgs = vec![
            json!({"role": "system", "content": "You are Fairy."}),
            json!({"role": "user", "content": [
                {"type": "text", "text": "Look at this"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AA=="}}
            ]}),
            assistant_turn.clone(),
            json!({"role": "tool", "tool_call_id": "call_1", "content": "found"}),
        ];
        let (instructions, input) = messages_to_responses_input(&msgs);
        assert_eq!(instructions, "You are Fairy.");
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        assert_eq!(input[0]["content"][1], json!({"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="}));
        assert_eq!(input[1], encrypted);
        assert_eq!(input[2], fc);
        assert_eq!(input[3], json!({"type": "function_call_output", "call_id": "call_1", "output": "found"}));

        let stripped = strip_internal_fields(vec![assistant_turn.clone()]);
        assert!(stripped[0].get("_response_items").is_none());

        // Existing reasoning_content is preserved for DeepSeek.
        let preserved = prepare_chat_messages(vec![assistant_turn], "https://api.deepseek.com", "deepseek-flash");
        assert!(preserved[0].get("_response_items").is_none());
        assert_eq!(preserved[0]["reasoning_content"], json!("thinking"));

        // ChatGPT-originated tool-call turn (empty reasoning, only _response_items) gets
        // reasoning_content="" when falling back to DeepSeek, but not for other providers.
        let chatgpt_turn = tool_call_message_with_items(
            &[ToolCall { id: "call_1".into(), name: "search".into(), args: "{\"q\":\"hi\"}".into(), extra_content: None }],
            "",
            "",
            &[encrypted, fc],
        );
        assert!(chatgpt_turn.get("reasoning_content").is_none());
        let for_ds = prepare_chat_messages(vec![chatgpt_turn.clone()], "https://api.deepseek.com", "deepseek-flash");
        assert!(for_ds[0].get("_response_items").is_none());
        assert_eq!(for_ds[0]["reasoning_content"], json!(""));

        let for_other = prepare_chat_messages(vec![chatgpt_turn], "https://api.openai.com/v1", "gpt-5");
        assert!(for_other[0].get("reasoning_content").is_none());
    }

    #[test]
    fn background_calls_stay_light_when_slots_share_a_model() {
        let mut cfg = Config::default();
        cfg.model = "deepseek-flash".into();
        cfg.deep_model = "deepseek-flash".into();
        assert!(!background_is_deep(&cfg, "deepseek-flash"));
        cfg.deep_model = "deepseek-v4-pro".into();
        assert!(background_is_deep(&cfg, "deepseek-v4-pro"));
        assert!(!background_is_deep(&cfg, "deepseek-flash"));
    }

    #[test]
    fn tools_flatten_for_responses_api() {
        let nested = json!([
            {"type": "function", "function": {"name": "foo", "description": "bar", "parameters": {"type": "object"}}},
            {"type": "function", "name": "already_flat", "description": "ok", "parameters": {"type": "object"}},
            {"type":"web_search"}
        ]);
        let flat = tools_to_responses(&nested);
        assert_eq!(flat[0]["name"], "foo");
        assert!(flat[0].get("function").is_none());
        assert_eq!(flat[1]["name"], "already_flat");
        assert_eq!(flat[0]["strict"], false);
        assert_eq!(flat[1]["strict"], false);
        assert_eq!(flat[2], nested[2]);
    }

    #[tokio::test]
    async fn responses_live_calls_publish_complete_deltas_and_done_only_arguments_once() {
        let (feed, mut rx) = live_steps::channel();
        live_steps::FEED.scope(feed, async {
            let mut acc = ResponsesStreamAcc::default();
            let mut push = |v: Value| acc.feed_event(None, &v, 42, true, |_| {}).unwrap();
            for (i, name) in [(1,"right_click"),(2,"clipboard_read")] {
                push(json!({"type":"response.output_item.added","output_index":i,"item":{
                    "type":"function_call","id":format!("fc_{i}"),"call_id":format!("call_{i}"),"name":name,"arguments":""}}));
            }
            push(json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"name\":"}));
            assert!(rx.borrow().is_empty());
            push(json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"图片\"}"}));
            assert_eq!(rx.borrow_and_update()[0].id,"call_1");
            push(json!({"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"name\":\"图片\"}"}));
            assert!(!rx.has_changed().unwrap());
            push(json!({"type":"response.function_call_arguments.done","item_id":"fc_2","arguments":"{}"}));
            assert_eq!(rx.borrow_and_update()[1].name,"clipboard_read");
            push(json!({"type":"response.output_item.done","output_index":3,"item":{
                "type":"function_call","id":"fc_3","call_id":"call_3","name":"observe","arguments":"{}"}}));
            assert_eq!(rx.borrow()[2].name,"observe");
        }).await;
    }

    #[test]
    fn responses_sse_accumulator_parses_reasoning_tools_usage_and_limits() {
        let mut acc = ResponsesStreamAcc::default();
        let mut events = Vec::new();
        let mut push = |v: Value| {
            acc.feed_event(None, &v, 42, true, |e| events.push(e)).unwrap();
        };
        push(json!({"type": "response.reasoning_summary_text.delta", "delta": "step 1"}));
        push(json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "encrypted_content": "xyz"}}));
        push(json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_abc", "name": "start_task", "arguments": ""}}));
        push(json!({"type": "response.function_call_arguments.delta", "output_index": 1, "item_id": "fc_1", "delta": "{\"title\":"}));
        push(json!({"type": "response.function_call_arguments.delta", "output_index": 1, "item_id": "fc_1", "delta": "\"hi\"}"}));
        push(json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_abc", "name": "start_task", "arguments": "{\"title\":\"hi\"}"}}));
        push(json!({"type": "response.completed", "response": {"usage": {"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60}, "output_tokens": 20, "total_tokens": 120}}}));
        assert_eq!(acc.reasoning, "step 1");
        assert_eq!(acc.first_tool_ms, Some(42));
        assert_eq!(acc.calls.len(), 1);
        assert_eq!(acc.calls[0].id, "call_abc");
        assert_eq!(acc.calls[0].name, "start_task");
        assert_eq!(acc.calls[0].args, "{\"title\":\"hi\"}");
        assert_eq!(acc.response_items.len(), 2);
        assert_eq!(acc.response_items[0]["encrypted_content"], "xyz");
        assert_eq!(acc.usage.as_ref().unwrap()["input_tokens_details"]["cached_tokens"], 60);

        let mut acc2 = ResponsesStreamAcc::default();
        acc2.feed_event(None, &json!({"type": "response.failed", "response": {"error": {"code": "subscription_sharing_usage_limit_exceeded", "message": "cap reached"}}}), 10, false, |_| {}).unwrap();
        assert!(acc2.plan_exhausted);
        assert!(acc2.failed_message.unwrap().contains("subscription_sharing_usage_limit_exceeded"));
    }
}
