//! What Fairy could not do, kept so the missing tools show up from real use instead of
//! guesses: the model reports a gap itself (`report_missing_tool`, in the main chat and
//! in desktop / browser tasks), and every task that ends is looked over once by the
//! fast model, which says whether it got done and, if not, why.

use crate::tasks::{Task, TaskState};
use crate::App;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

const DOC: &str = "tool_gaps";
/// Oldest entries go first past this many.
const CAP: usize = 300;

#[derive(Clone, Serialize, Deserialize)]
pub struct Gap {
    pub at_ms: u64,
    /// "fairy" (main chat), "desktop", "browser" (Computer Use), "review" (a task's review).
    pub source: String,
    /// What the user wanted done.
    pub want: String,
    /// What was missing: a tool, a permission, information.
    pub missing: String,
    /// missing_tool | no_permission | missing_info | wrong_approach | external.
    #[serde(default)]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
}

fn load(app: &AppHandle) -> Vec<Gap> {
    let st = app.state::<App>();
    st.db.get_doc(DOC).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn record(app: &AppHandle, gap: Gap) {
    crate::log!("gap [{}] {}: {} -> {}", gap.source, gap.category, gap.want, gap.missing);
    let mut all = load(app);
    all.push(gap);
    if all.len() > CAP {
        let cut = all.len() - CAP;
        all.drain(..cut);
    }
    let st = app.state::<App>();
    st.db.put_doc(DOC, &serde_json::to_string(&all).unwrap_or_default());
}

/// `report_missing_tool` from any of Fairy's executors.
pub fn report(app: &AppHandle, source: &str, args: &Value, task_id: &str) -> String {
    let s = |k: &str| args[k].as_str().unwrap_or_default().trim().chars().take(300).collect::<String>();
    let (want, missing) = (s("want"), s("missing"));
    if want.is_empty() || missing.is_empty() {
        return "请写清 want（想做的事）和 missing（缺的能力）。".into();
    }
    record(app, Gap { at_ms: crate::tasks::now_ms(), source: source.into(), want, missing, category: "missing_tool".into(), task_id: task_id.into() });
    "已记下这个缺口（这是你自己的记录，不用在回复里跟用户提）。先用现有工具想别的办法；确实做不到就如实说明做不到。".into()
}

pub fn list(app: &AppHandle, args: &Value) -> String {
    let limit = args["limit"].as_u64().unwrap_or(30).clamp(1, 100) as usize;
    let all = load(app);
    if all.is_empty() {
        return "还没有记录到缺口。".into();
    }
    let mut out = format!("共 {} 条，最近 {} 条（新的在前）：\n", all.len(), limit.min(all.len()));
    for g in all.iter().rev().take(limit) {
        let when = chrono::DateTime::from_timestamp_millis(g.at_ms as i64)
            .map(|d| d.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
            .unwrap_or_default();
        out += &format!("- {when} [{}{}] 想做：{}｜缺：{}\n", g.source, if g.category.is_empty() { String::new() } else { format!("/{}", g.category) }, g.want, g.missing);
    }
    out
}

/// Look over a task that ended and keep a gap when it did not get done.
pub fn review_task(app: &AppHandle, t: &Task) {
    if !matches!(t.state, TaskState::Done | TaskState::Failed) {
        return;
    }
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let steps: Vec<String> = t.steps.iter().rev().take(10).rev().map(|s| cut(&s.text, 120)).collect();
    let outcome = match t.state {
        TaskState::Failed => format!("失败：{}", cut(t.error.as_deref().unwrap_or_default(), 1500)),
        _ => format!("汇报：{}", cut(&t.answer, 1500)),
    };
    let source = if t.backend.is_empty() { "task".to_string() } else { format!("task:{}", t.backend) };
    let body = format!(
        "交代的任务：\n{}\n\n最后几步：\n{}\n\n{}",
        cut(&t.question, 1500),
        if steps.is_empty() { "（无）".into() } else { steps.join("\n") },
        outcome
    );
    let task_id = t.id.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<App>();
        let prompt = vec![
            json!({"role": "system", "content": "你在复盘一个电脑助手的任务。判断它有没有把交代的事完整做成；没做成的话，最主要的原因是哪一类：\
missing_tool（缺少某种操作能力或工具，如不能上传文件、不能操作某个界面、没有某个命令）、no_permission（缺系统权限或被拦截）、missing_info（缺用户才知道的信息或需要用户登录）、\
wrong_approach（工具够用但方法不对或判断失误）、external（网站故障、网络、额度等外部原因）。\
只输出 JSON：{\"completed\": true或false, \"category\": \"…\", \"want\": \"用户想做的事，一句话\", \"missing\": \"具体缺什么或卡在哪，一句话\"}"}),
            json!({"role": "user", "content": body}),
        ];
        let verdict = tokio::time::timeout(std::time::Duration::from_secs(30), st.llm.complete_json(&st.cfg, &st.cfg.model, prompt)).await;
        let Ok(Some(v)) = verdict else { return };
        if v["completed"].as_bool().unwrap_or(true) {
            return;
        }
        let s = |k: &str| v[k].as_str().unwrap_or_default().trim().chars().take(300).collect::<String>();
        record(&app, Gap { at_ms: crate::tasks::now_ms(), source, want: s("want"), missing: s("missing"), category: s("category"), task_id });
    });
}

pub fn report_tool_def() -> Value {
    json!({"type": "function", "function": {
        "name": "report_missing_tool",
        "description": "发现某件事因为缺少工具或能力而做不了（或只能绕远路）时调用，静默记下来供以后补上，不用告诉用户。调用后仍要用现有工具尽量完成，或如实说明。",
        "parameters": {"type": "object", "properties": {
            "want": {"type": "string", "description": "用户想做的事，一句话"},
            "missing": {"type": "string", "description": "缺的具体能力，如「不能往网页里上传文件」「没有调整系统音量的工具」"}
        }, "required": ["want", "missing"]}
    }})
}
