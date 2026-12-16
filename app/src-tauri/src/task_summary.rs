//! Live one-sentence progress summaries for running agent tasks.
//!
//! The agent's structured steps are the source of truth. A lightweight model on the
//! existing FAST slot rolls them up into a stable English sentence at most once every
//! eight seconds. No new model configuration is required: API mode uses `cfg.model`,
//! ChatGPT-plan mode uses `active_fast_model`. Calls are coalesced by a change
//! signature and a single in-flight request per task; failures keep the previous
//! summary untouched.

use crate::tasks::{self, Task};
use crate::App;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const MIN_INTERVAL: Duration = Duration::from_secs(8);
const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_STEPS: usize = 16;
const MAX_SUMMARY_CHARS: usize = 120;
const MAX_SUMMARY_WORDS: usize = 30;
const MAX_STEP_CHARS: usize = 120;

#[derive(Default)]
struct Runtime {
    dirty: bool,
    scheduled: bool,
    in_flight: bool,
    last_call: Option<Instant>,
    done_signature: Option<String>,
}

fn runtimes() -> &'static Mutex<HashMap<String, Runtime>> {
    static RUNTIMES: OnceLock<Mutex<HashMap<String, Runtime>>> = OnceLock::new();
    RUNTIMES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Called whenever a task's steps change. Schedules the lightweight summary at most
/// once every eight seconds; a burst of steps is collapsed into one model call.
pub fn notify_task_changed(app: &AppHandle, task: &Task) {
    if !task.state.active() {
        let mut map = runtimes().lock().unwrap();
        if map.get(&task.id).is_some_and(|rt| !rt.in_flight) {
            map.remove(&task.id);
        }
        return;
    }
    let signature = progress_signature(&task.steps);
    if signature.is_empty() {
        return;
    }
    let delay = {
        let mut map = runtimes().lock().unwrap();
        let rt = map.entry(task.id.clone()).or_default();
        if rt.done_signature.as_deref() == Some(signature.as_str()) {
            rt.dirty = false;
            return;
        }
        rt.dirty = true;
        if rt.scheduled || rt.in_flight {
            return;
        }
        rt.scheduled = true;
        rt.last_call
            .map(|at| MIN_INTERVAL.saturating_sub(at.elapsed()))
            .unwrap_or(MIN_INTERVAL)
    };
    let app = app.clone();
    let task_id = task.id.clone();
    tauri::async_runtime::spawn(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        run_summary(app, task_id).await;
    });
}
async fn run_summary(app: AppHandle, task_id: String) {
    loop {
        match run_summary_once(&app, &task_id).await {
            Some(delay) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            }
            None => break,
        }
    }
}

async fn run_summary_once(app: &AppHandle, task_id: &str) -> Option<Duration> {
    let st = app.state::<App>();
    let Some(task) = st.tasks.get(task_id).filter(|t| t.state.active()) else {
        cleanup(task_id);
        return None;
    };
    let cfg = st.turn_cfg.lock().unwrap().clone();

    let (question, previous, prompt_steps, prompt_updates, call_sig) = {
        let mut map = runtimes().lock().unwrap();
        let rt = map.get_mut(task_id)?;
        rt.scheduled = false;
        if rt.in_flight {
            return None;
        }
        let sig = progress_signature(&task.steps);
        if sig.is_empty() || rt.done_signature.as_deref() == Some(sig.as_str()) {
            rt.dirty = false;
            return None;
        }
        rt.in_flight = true;
        rt.dirty = false;
        rt.last_call = Some(Instant::now());
        (
            task.question.clone(),
            task.summary.clone().unwrap_or_default(),
            prompt_steps(&task),
            prompt_updates(&task),
            sig,
        )
    };

    let model = if st.chatgpt.ready() {
        st.chatgpt.active_fast_model(&cfg)
    } else {
        cfg.model.clone()
    };
    let messages = summary_messages(&question, &previous, &prompt_steps, &prompt_updates);
    let response = tokio::time::timeout(CALL_TIMEOUT, st.llm.complete_json(&cfg, &model, messages))
        .await
        .ok()
        .flatten();
    let parsed = response.as_ref().and_then(parse_summary_response);

    if let Some((true, summary)) = parsed {
        if let Some(task) = st.tasks.get(task_id).filter(|t| t.state.active()) {
            if task.summary.as_deref() != Some(summary.as_str()) {
                if let Some(updated) = st.tasks.update_active(task_id, |t| t.summary = Some(summary)) {
                    let _ = app.emit("task:update", &updated);
                    crate::mobile::notify_task_changed(app, &updated);
                    crate::presence::refresh(app);
                }
            }
        }
    }

    let active = app.state::<App>().tasks.get(task_id).is_some_and(|t| t.state.active());
    let (reschedule, remove) = {
        let mut map = runtimes().lock().unwrap();
        let mut reschedule = None;
        let mut remove = false;
        if let Some(rt) = map.get_mut(task_id) {
            rt.in_flight = false;
            rt.done_signature = Some(call_sig);
            if !active {
                remove = true;
            } else if rt.dirty {
                rt.scheduled = true;
                reschedule = Some(
                    rt.last_call
                        .map(|at| MIN_INTERVAL.saturating_sub(at.elapsed()))
                        .unwrap_or(MIN_INTERVAL),
                );
            }
        }
        (reschedule, remove)
    };
    if remove {
        runtimes().lock().unwrap().remove(task_id);
    }
    reschedule
}
fn cleanup(task_id: &str) {
    let mut map = runtimes().lock().unwrap();
    if map.get(task_id).is_some_and(|rt| !rt.in_flight) {
        map.remove(task_id);
    }
}

fn progress_signature(steps: &[tasks::Step]) -> String {
    steps
        .iter()
        .filter(|s| s.step_type.as_deref() != Some("think"))
        .map(|s| {
            format!(
                "{}|{}|{}|{}",
                s.id,
                s.step_type.as_deref().unwrap_or(""),
                s.text,
                if s.ok == Some(false) { "failed" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn prompt_steps(task: &Task) -> Vec<Value> {
    let mut visible: Vec<&tasks::Step> = task
        .steps
        .iter()
        .filter(|s| s.step_type.as_deref() != Some("think"))
        .collect();
    if visible.len() > MAX_STEPS {
        visible = visible.split_off(visible.len() - MAX_STEPS);
    }
    visible
        .into_iter()
        .map(|step| {
            let status = if step.ok == Some(false) {
                "failed"
            } else if step.ok.is_none() {
                "running"
            } else {
                "done"
            };
            json!({ "status": status, "action": clip(&step.text, MAX_STEP_CHARS) })
        })
        .collect()
}
fn prompt_updates(task: &Task) -> Vec<Value> {
    let mut updates: Vec<&tasks::TimelineMessage> = task.messages.iter().collect();
    if updates.len() > 8 {
        updates = updates.split_off(updates.len() - 8);
    }
    updates
        .into_iter()
        .map(|message| {
            let kind = if message.role == "user" { "user" } else { "progress" };
            json!({ "kind": kind, "text": clip(&message.text, MAX_STEP_CHARS) })
        })
        .collect()
}

fn summary_messages(question: &str, previous: &str, steps: &[Value], updates: &[Value]) -> Vec<Value> {
    let system = concat!(
        "You maintain a short live progress summary for a running AI agent task. ",
        "Return only JSON in this shape: {\"update\": true|false, \"summary\": \"...\"}.\n",
        "Rules:\n",
        "- Write one natural sentence describing the current work at a high level. The output language is up to you; use whatever language fits the task and user. Keep it concise: ideally fewer than 15 words when writing English, with no minimum length.\n",
        "- Focus on the overall goal or current stage. Summarize across steps instead of listing individual commands, files, URLs, or tool calls unless essential.\n",
        "- Use only facts present in the task and steps. Do not invent details.\n",
        "- Never mention counts of tools or commands.\n",
        "- If previousSummary is not empty and the new steps do not materially change what the agent is doing, return {\"update\": false, \"summary\": \"\"}.\n",
        "- Only replace the summary when the work has meaningfully moved to a new stage.\n",
        "- No Markdown, code fences, or surrounding quotes.",
    );
    let payload = json!({
        "task": clip(question, 200),
        "previousSummary": clip(previous, 160),
        "progressUpdates": updates,
        "steps": steps,
    });
    vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": payload.to_string() }),
    ]
}

fn parse_summary_response(value: &Value) -> Option<(bool, String)> {
    let obj = value.as_object()?;
    let update = obj.get("update").and_then(Value::as_bool).unwrap_or(true);
    let summary = clean_summary(obj.get("summary").and_then(Value::as_str).unwrap_or(""));
    if summary.is_empty() && update {
        return None;
    }
    Some((update, summary))
}

fn clean_summary(raw: &str) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_matches(|c| c == '"' || c == '\u{201c}' || c == '\u{201d}' || c == '\'').trim();
    let line = cap_words(line, MAX_SUMMARY_WORDS);
    if line.chars().count() > MAX_SUMMARY_CHARS {
        let mut out: String = line.chars().take(MAX_SUMMARY_CHARS).collect();
        out.push('\u{2026}');
        out
    } else {
        line
    }
}

/// Keep non-CJK words (English/numbers) under a small cap, so a summary cannot turn
/// into a paragraph. CJK characters are bounded separately by `MAX_SUMMARY_CHARS`.
fn cap_words(text: &str, max_words: usize) -> String {
    let mut seen = 0usize;
    let mut pos = 0usize;
    for part in text.split_whitespace() {
        let Some(at) = text[pos..].find(part) else { continue };
        let start = pos + at;
        pos = start + part.len();
        if part.chars().any(|c| c.is_ascii_alphabetic()) {
            seen += 1;
            if seen > max_words {
                return format!("{}\u{2026}", text[..start].trim_end());
            }
        }
    }
    text.to_string()
}

fn clip(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() > max {
        line.chars().take(max).collect::<String>() + "\u{2026}"
    } else {
        line.to_string()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_update_and_keeps_previous_when_asked() {
        let changed = json!({"update": true, "summary": " Researching concert options. "});
        assert_eq!(parse_summary_response(&changed), Some((true, "Researching concert options.".into())));
        let keep = json!({"update": false, "summary": ""});
        assert_eq!(parse_summary_response(&keep), Some((false, String::new())));
        assert_eq!(parse_summary_response(&json!({"summary": ""})), None);
        assert_eq!(parse_summary_response(&json!("not an object")), None);
    }

    #[test]
    fn strips_quotes_and_caps_length() {
        let v = json!({"update": true, "summary": "\"A very long summary line that is intentionally verbose so the parser has to clean up whitespace, remove surrounding quotes, and enforce a sane safety limit when the model ignores the requested brevity.\""});
        let (_, s) = parse_summary_response(&v).unwrap();
        assert!(!s.contains('\n'));
        assert!(!s.starts_with('"'));
        assert!(s.chars().count() <= MAX_SUMMARY_CHARS + 1);
    }

    #[test]
    fn allows_a_short_summary_with_no_minimum() {
        let v = json!({"update": true, "summary": "Checking files."});
        assert_eq!(parse_summary_response(&v), Some((true, "Checking files.".into())));
    }

    #[test]
    fn safety_cap_still_bounds_runaway_output() {
        let raw = (0..60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
        let s = clean_summary(&raw);
        let words = s.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_alphabetic())).count();
        assert!(words <= MAX_SUMMARY_WORDS, "{s}");
    }

    #[test]
    fn signature_changes_with_new_steps_but_not_durations() {
        let step = |id: &str, text: &str, ok: Option<bool>, dur: Option<u64>| tasks::Step {
            id: id.into(),
            kind: "tool".into(),
            text: text.into(),
            step_type: Some("tool".into()),
            detail: None,
            ok,
            at_ms: 0,
            dur_ms: dur,
        };
        let a = vec![step("1", "Searching web: A", Some(true), Some(100))];
        let b = vec![step("1", "Searching web: A", Some(true), Some(999))];
        assert_eq!(progress_signature(&a), progress_signature(&b));
        let c = vec![step("1", "Searching web: A", Some(true), None), step("2", "Opening page: b.example", None, None)];
        assert_ne!(progress_signature(&a), progress_signature(&c));
    }

    #[test]
    fn prompt_keeps_previous_summary_and_omits_raw_details() {
        let steps = vec![json!({"status": "running", "action": "Searching web: x"})];
        let updates = vec![json!({"kind": "progress", "text": "Checking sources."})];
        let msgs = summary_messages("Find information", "Searching web: x", &steps, &updates);
        let user = msgs[1]["content"].as_str().unwrap();
        assert!(user.contains("previousSummary"));
        assert!(user.contains("Searching web"));
        assert!(user.contains("progressUpdates"));
        assert!(!user.contains("detail"));
        let system = msgs[0]["content"].as_str().unwrap();
        assert!(system.contains("output language is up to you"));
        assert!(system.contains("fewer than 15 words"));
        assert!(system.contains("no minimum"));
    }
}
