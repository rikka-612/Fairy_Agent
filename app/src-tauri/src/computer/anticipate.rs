//! One disposable Planner branch, scoped to a single action batch.
//! Only the executor can issue tools. Speculation never edits the real transcript.
#[cfg(test)]
#[path = "anticipate_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) fn test_draft() -> Draft {
    tests::ready()
}
use super::{
    App, Llm, Outcome, UiElement, Value, json,
    llm::{self, ToolCall},
};
use std::{future::Future, time::Duration};
use tokio::{task::JoinHandle, time::Instant};

const LIMIT: u32 = 12;
const GUIDE: &str = "这是隔离的提前规划分支。假设刚才的动作成功，根据已有事实预测下一轮最合适的实际计划。只预测一轮，不补造界面数据。若应结束、需要未知数据或需用户决定，返回空文本。不要为预测额外添加观察。已有明确目标的字段可用上次控件编号表达意图，执行器会重新定位。旧坐标、提交、发送、保存等操作不会自动获准。仅真实执行器的回执代表进展。";

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Window(i64, i64, String, String),
    Page(String, String),
}
#[derive(Clone)]
struct Field {
    id: usize,
    role: String,
    label: String,
    value: String,
}
#[derive(Clone)]
struct View {
    target: Target,
    sid: u64,
    fields: Vec<Field>,
}
impl View {
    fn new(target: Target, sid: u64, elements: &[UiElement]) -> Self {
        let fields = elements
            .iter()
            .filter(|e| {
                !e.label.trim().is_empty()
                    && e.label.len() <= 128
                    && e.value.len() < 120
                    && !super::observer::sensitive(&format!("{} {} {}", e.role, e.label, e.value))
            })
            .map(|e| Field {
                id: e.id,
                role: e.role.clone(),
                label: e.label.clone(),
                value: e.value.clone(),
            })
            .collect();
        Self {
            target,
            sid,
            fields,
        }
    }
    fn unique(&self, f: &Field) -> Option<&Field> {
        let mut matches = self
            .fields
            .iter()
            .filter(|e| e.role == f.role && e.label == f.label);
        let el = matches.next()?;
        matches.next().is_none().then_some(el)
    }
}
fn allowed(tools: &Value, name: &str) -> bool {
    tools
        .as_array()
        .is_some_and(|a| a.iter().any(|t| t["function"]["name"] == name))
}
fn mutation(n: &str) -> bool {
    matches!(
        n,
        "ax_set_value"
            | "ax_press"
            | "run_steps"
            | "send_hotkey"
            | "menu_select"
            | "type_text"
            | "click"
            | "scroll"
            | "drag"
            | "browser_click"
            | "browser_set_value"
    )
}
fn read(n: &str) -> bool {
    matches!(
        n,
        "observe" | "read_text" | "browser_observe" | "browser_read_text" | "verify_state"
    )
}
pub(super) struct Request {
    pub messages: Vec<Value>,
    pub tools: Value,
}
struct Ticket {
    start: Instant,
    id: u32,
    before: View,
    expected: Option<(usize, String)>,
    remaining: std::collections::VecDeque<String>,
    fresh: bool,
    task: JoinHandle<Outcome>,
    reason: &'static str,
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.task.abort();
        let m =
            json!({"id":self.id,"end":self.reason,"elapsed_ms":self.start.elapsed().as_millis()});
        #[cfg(test)]
        println!("PREFETCH {m}");
        #[cfg(not(test))]
        crate::log!("computer lookahead: {m}");
    }
}

#[derive(Default)]
pub(super) struct Lane {
    enabled: bool,
    issued: u32,
    view: Option<View>,
    ticket: Option<Ticket>,
    client: Option<Llm>,
}
impl Lane {
    pub(super) fn configured(active: bool) -> Self {
        Self {
            enabled: active && std::env::var("FAIRY_COMPUTER_LOOKAHEAD").as_deref() == Ok("1"),
            ..Self::default()
        }
    }
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
    pub(super) fn discard(&mut self, reason: &'static str) {
        if let Some(mut t) = self.ticket.take() {
            t.reason = reason;
        }
    }
    fn update(&mut self, view: View) {
        if let Some(t) = self.ticket.as_mut() {
            if t.before.target != view.target {
                self.discard("target_changed");
            } else {
                t.fresh = view.sid > t.before.sid;
            }
        }
        self.view = Some(view);
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn window(&mut self, o: &super::Observation) {
        if !self.enabled {
            return;
        }
        if o.target.is_desktop() {
            self.discard("desktop");
            self.view = None;
            return;
        }
        self.update(View::new(
            Target::Window(
                o.target.pid,
                o.target.id,
                o.app_name.clone(),
                o.window_title.clone(),
            ),
            o.snapshot_id,
            &o.elements,
        ));
    }
    pub(super) fn page(&mut self, o: &super::cdp::CdpObservation) {
        if self.enabled {
            self.update(View::new(
                Target::Page(o.url.clone(), o.title.clone()),
                o.snapshot_id,
                &o.elements,
            ));
        }
    }
    pub(super) fn record(&mut self, name: &str, ok: bool) {
        if !self.enabled {
            return;
        }
        if !ok || !mutation(name) && !read(name) {
            self.discard(if ok { "boundary" } else { "execution_failed" });
            self.view = None;
        } else if let Some(t) = self.ticket.as_mut() {
            if t.remaining.pop_front().as_deref() != Some(name) {
                self.discard("sequence");
            } else if t.remaining.iter().any(|n| mutation(n)) {
                t.fresh = false;
            }
        }
    }
    pub(super) fn begin<F>(
        &mut self,
        calls: &[ToolCall],
        messages: &[Value],
        tools: &Value,
        launch: impl FnOnce(Request) -> F,
    ) where
        F: Future<Output = Outcome> + Send + 'static,
    {
        self.discard("superseded");
        if !self.enabled
            || self.issued >= LIMIT
            || calls.is_empty()
            || calls.len() > 16
            || !mutation(&calls[0].name)
            || calls.iter().any(|c| {
                !allowed(tools, &c.name)
                    || !(mutation(&c.name) || read(&c.name))
                    || super::observer::sensitive(&c.args)
            })
        {
            return;
        }
        let Some(before) = self.view.clone() else {
            return;
        };
        let split = allowed(tools, "browser_observe");
        if split
            && calls.iter().any(|c| {
                c.name.starts_with("browser_") != matches!(before.target, Target::Page(..))
            })
        {
            return;
        }
        let edits = calls
            .iter()
            .filter(|c| mutation(&c.name))
            .collect::<Vec<_>>();
        let expected = match edits.as_slice() {
            [c] if matches!(c.name.as_str(), "ax_set_value" | "browser_set_value") => {
                let a = c.json();
                a["ref_id"]
                    .as_u64()
                    .zip(a["value"].as_str().filter(|v| v.len() < 120))
                    .map(|(i, v)| (i as usize, v.to_owned()))
            }
            _ => None,
        };
        // Fork after the real assistant output. The common cache prefix is unchanged.
        let mut branch = messages.to_vec();
        for c in calls {
            branch.push(json!({"role":"tool","tool_call_id":c.id,"content":"[预测分支，尚无真实回执] 假设本步成功，读回内容未知。"}));
        }
        branch.push(json!({"role":"user","content":GUIDE}));
        self.issued += 1;
        let start = Instant::now();
        let future = launch(Request {
            messages: branch,
            tools: tools.clone(),
        });
        self.ticket = Some(Ticket {
            start,
            id: self.issued,
            before,
            expected,
            fresh: false,
            remaining: calls.iter().map(|c| c.name.clone()).collect(),
            task: tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(12), future)
                    .await
                    .unwrap_or(Outcome::Failed)
            }),
            reason: "cancelled",
        });
    }
    pub(super) fn start(
        &mut self,
        st: &App,
        calls: &[ToolCall],
        messages: &[Value],
        tools: &Value,
    ) {
        if !self.enabled {
            return;
        }
        let mut cfg = st.turn_cfg.lock().unwrap().clone();
        let plan = Llm::chatgpt_ready();
        cfg.agent_fallback_key = false;
        if plan {
            cfg.api_key.clear();
            cfg.providers.clear();
        }
        let client = self.client.get_or_insert_with(|| Llm::new(&cfg)).clone();
        self.begin(calls, messages, tools, move |request| async move {
            let sink = tauri::ipc::Channel::new(|_| Ok(()));
            let effort = if plan || cfg.agent_effort.trim().is_empty() {
                &cfg.computer_effort
            } else {
                &cfg.agent_effort
            };
            client
                .stream_slot(
                    &cfg,
                    llm::Slot::Agent,
                    effort,
                    request.messages,
                    Some(request.tools),
                    &sink,
                )
                .await
        });
    }
    pub(super) fn take(&mut self, tools: &Value, goal: &str) -> Option<Draft> {
        let mut t = self.ticket.take()?;
        if !t.fresh || !t.remaining.is_empty() || t.start.elapsed() >= Duration::from_secs(12) {
            t.reason = "no_fresh_receipt";
            return None;
        }
        t.reason = "main_first";
        Some(Draft {
            ticket: t,
            after: self.view.clone()?,
            tools: tools.clone(),
            goal: goal.to_owned(),
        })
    }
}

pub(super) struct Draft {
    ticket: Ticket,
    after: View,
    tools: Value,
    goal: String,
}
impl Draft {
    // Never promote a summary, a write batch, a coordinate or an old tool handle.
    // A read may be the independent first step of a longer plan. Its tail is discarded.
    fn bind(&self, calls: &[ToolCall]) -> Option<ToolCall> {
        let c = calls.first()?;
        if !allowed(&self.tools, &c.name) {
            return None;
        }
        let mut args = c.json();
        let keys = args.as_object()?;
        let ok_keys = |names: &[&str]| keys.keys().all(|s| names.contains(&s.as_str()));
        let old = &self.ticket.before;
        if old.target != self.after.target || self.after.sid <= old.sid {
            return None;
        }
        let page = matches!(old.target, Target::Page(..));
        if allowed(&self.tools, "browser_observe") && page != c.name.starts_with("browser_") {
            return None;
        }
        match c.name.as_str() {
            "browser_read_text" if page && keys.is_empty() => {}
            "read_text" if keys.is_empty() => {}
            "browser_observe" | "observe" if page && ok_keys(&["query"]) => {}
            "observe"
                if !page
                    && ok_keys(&["app_name", "title", "query", "include_screenshot", "since"]) =>
            {
                let Target::Window(_, _, app, title) = &old.target else {
                    return None;
                };
                let alias = app
                    .strip_suffix(".exe")
                    .or_else(|| app.strip_suffix(".EXE"))
                    .unwrap_or(app);
                if alias.trim().is_empty()
                    || title.trim().is_empty()
                    || super::is_desktop_name(app)
                    || args.get("app_name").is_some_and(|v| {
                        !v.as_str().is_some_and(|n| {
                            n.eq_ignore_ascii_case(app) || n.eq_ignore_ascii_case(alias)
                        })
                    })
                    || args.get("title").is_some_and(|v| v != title)
                {
                    return None;
                }
                args["app_name"] = json!(alias);
                args["title"] = json!(title);
            }
            "verify_state" if !page && ok_keys(&["expect", "timeout_ms", "stable_samples"]) => {
                if !args["expect"]
                    .as_array()
                    .is_some_and(|a| (1..=8).contains(&a.len()))
                {
                    return None;
                }
            }
            "ax_set_value" | "browser_set_value"
                if calls.len() == 1 && ok_keys(&["snapshot_id", "ref_id", "value"]) =>
            {
                let (prior_id, written) = self.ticket.expected.as_ref()?;
                let prior = old.fields.iter().find(|e| e.id == *prior_id)?;
                let next = old
                    .fields
                    .iter()
                    .find(|e| Some(e.id as u64) == args["ref_id"].as_u64())?;
                let value = args["value"].as_str()?;
                if next.id == prior.id
                    || !next.value.is_empty()
                    || !self.after.unique(next)?.value.is_empty()
                    || !matches!(
                        next.role.to_ascii_lowercase().as_str(),
                        "textbox" | "textfield" | "edit" | "input:text" | "textarea"
                    )
                    || old.unique(next)?.id != next.id
                    || old.unique(prior)?.id != prior.id
                    || prior.value == *written
                    || self.after.unique(prior)?.value != *written
                    || value.trim().is_empty()
                    || value.len() >= 120
                    || !self.goal.contains(value)
                    || !self.goal.contains(&next.label)
                    || super::observer::sensitive(value)
                    || args.get("snapshot_id").is_some_and(|sid| sid != old.sid)
                {
                    return None;
                }
                args["ref_id"] = json!(self.after.unique(next)?.id);
                if c.name == "ax_set_value" {
                    args["snapshot_id"] = json!(self.after.sid);
                }
            }
            _ => return None,
        }
        Some(ToolCall {
            id: format!("call_draft_{}", self.ticket.id),
            name: c.name.clone(),
            args: args.to_string(),
            extra_content: None,
        })
    }
    pub(super) fn reject(&mut self, why: &'static str) {
        self.ticket.reason = why;
    }
    pub(super) async fn resolve(&mut self) -> Option<Outcome> {
        let Ok(Outcome::Tools { calls, .. }) = (&mut self.ticket.task).await else {
            self.reject("no_plan");
            return None;
        };
        self.reject("not_applicable");
        if self.ticket.start.elapsed() >= Duration::from_secs(12) {
            return None;
        }
        let call = self.bind(&calls)?;
        self.reject("accepted");
        Some(Outcome::Tools {
            calls: vec![call],
            content: String::new(),
            reasoning: String::new(),
            response_items: vec![],
        })
    }
}
