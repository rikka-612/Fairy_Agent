//! The user supplies the goal. The executor owns only the plan.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Pending,
    InProgress,
    #[serde(alias = "completed")]
    Done,
}

#[derive(Deserialize, Serialize)]
struct Item {
    task: String,
    #[serde(default)]
    status: Status,
}

// Voice reads the executor's current list without a second copy or a session callback.
#[derive(Clone, Default)]
pub(crate) struct Plan(Arc<Mutex<Vec<Item>>>);

impl Serialize for Plan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.lock().unwrap().serialize(serializer)
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Todo {
    pub(super) responsive: bool,
    goal: String,
    pub(crate) items: Plan,
}

pub(super) fn report_status(args: &Value) -> crate::live::Phase {
    use crate::live::Phase;
    let missing = args["incomplete"].as_str().is_some_and(|s| !s.trim().is_empty());
    match args["status"].as_str() {
        Some("partial") => Phase::Partial,
        Some("blocked") => Phase::Blocked,
        _ if missing => Phase::Blocked,
        _ if args["all_done"] == false => Phase::Partial,
        None | Some("done") => Phase::Done,
        _ => Phase::Blocked,
    }
}

// The plan is a reminder, not a second completion protocol. A predeclared
// result still requires an affirmative claim and verified tool receipts.
pub(super) fn report(args: &Value, conditional: bool) -> Result<(crate::live::Phase, String), &'static str> {
    let status = report_status(args);
    if conditional && (status != crate::live::Phase::Done || args["all_done"] != true) {
        return Err("open_items");
    }
    let summary = args["summary"].as_str().unwrap_or("").trim();
    let missing = args["incomplete"].as_str().unwrap_or("").trim();
    let text = if summary.is_empty() { missing.to_owned() }
        else if !missing.is_empty() && !summary.contains(missing) { format!("{summary} {missing}") }
        else { summary.to_owned() };
    if text.is_empty() { return Err("missing_summary"); }
    Ok((status, text))
}

impl Todo {
    pub(super) fn pace(&mut self, calls: &[crate::llm::ToolCall]) {
        if let Some(fast) = calls.iter().rev().filter(|c| c.name == "run_steps")
            .find_map(|c| c.json()["responsive"].as_bool()) {
            self.responsive = fast;
        }
    }

    pub(crate) fn receive(&mut self, goal: &str, responsive: Option<bool>) {
        if self.goal != goal {
            // Pending work belongs to the previous wording. Keep actual progress.
            self.items.0.lock().unwrap().retain(|i| i.status == Status::Done);
            goal.clone_into(&mut self.goal);
        }
        if let Some(fast) = responsive { self.responsive = fast; }
    }

    pub(super) fn focus(&self) -> &str { &self.goal }

    pub(super) fn current_goal<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.goal.is_empty() { fallback } else { &self.goal }
    }

    pub(crate) fn update(&self, args: &Value) -> Result<String, String> {
        let all = args["items"].as_array().ok_or("请提供完整的 items 清单")?;
        let mut items = Vec::new();
        for value in all {
            let item = if let Some(s) = value.as_str() {
                Item {
                    task: s.into(),
                    status: Status::Pending,
                }
            } else {
                serde_json::from_value(value.clone())
                    .map_err(|_| "每项需有 task，状态用 pending、in_progress 或 done")?
            };
            if !item.task.trim().is_empty() {
                items.push(item);
            }
        }
        if items.is_empty() {
            return Err("清单为空，保留原进度。".into());
        }
        *self.items.0.lock().unwrap() = items;
        Ok("已更新执行清单。".into())
    }

    // A reminder on the outgoing copy only. It must never be folded into old
    // tool receipts or become the user's next instruction on resume.
    pub(super) fn remind(&self, input: &mut Vec<Value>, app: &str, resources: &str) {
        if self.goal.is_empty() { return; }
        let mut body = format!("【Live 任务状态】绑定窗口 {app}。{resources}\n当前完整要求：{}\n", self.goal);
        for (i,item) in self.items.0.lock().unwrap().iter().enumerate() {
            let state = match item.status {
                Status::Pending => "待办",
                Status::InProgress => "进行中",
                Status::Done => "已完成",
            };
            body.push_str(&format!("{}. [{state}] {}\n", i+1, item.task));
        }
        if self.responsive {
            body.push_str("当前优先响应速度。一次发出能确定的一串动作，按批末画面调整，下一批立即接上。\n");
        }

        input.push(json!({"role":"user","content":body}));
    }
}

// Notes are scoped to a user request (including handoffs). No completion
// decisions or inferred effects: an action that was sent can still have failed.
#[derive(Default)]
pub(super) struct Feedback {
    pub(super) requests: usize,
    decisions_ms: std::collections::VecDeque<u128>,
    pub(super) last_batch: Option<std::time::Instant>,
    recent: std::collections::VecDeque<String>,
    receipts: std::collections::VecDeque<(String, String)>,
    last_point: Option<(super::WindowTarget, i64, i64)>,
}

impl Feedback {
    pub(super) fn decision(&mut self, wait: std::time::Duration) {
        self.decisions_ms.push_back(wait.as_millis());
        if self.decisions_ms.len() > 8 { self.decisions_ms.pop_front(); }
    }

    // Describe what was attempted, independent of whether the app acted
    // on it. Never echo typed text, commands, or arbitrary key strings.
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn gestures(&mut self, obs: &super::Observation, args: &Value) -> String {
        let mut names = Vec::new();
        for mut step in args["steps"].as_array().into_iter().flatten().take(64).cloned() {
            let Ok(Some((name,p))) = super::actions::step_tool_and_params(&mut step) else { continue };
            let mut label = match name.as_str() {
                "click" | "double_click" | "right_click" | "move_cursor" | "scroll" | "drag"
                | "type_text" | "set_value" | "press_key" | "hotkey" => name.clone(),
                _ => continue,
            };
            if matches!(name.as_str(), "click" | "double_click" | "right_click")
                && let (Some(x),Some(y)) = (p.get("x").and_then(Value::as_i64),p.get("y").and_then(Value::as_i64))
                && (0..=1000).contains(&x) && (0..=1000).contains(&y)
            {
                label.push_str(&format!("({x},{y})"));
                if self.last_point.replace((obs.target,x,y)).is_some_and(|(w,a,b)|
                    w == obs.target && (x-a).abs() <= 5 && (y-b).abs() <= 5) {
                    label.push_str("再次点附近");
                }
                if let Some((_,id)) = obs.elements.iter().filter_map(|e| {
                    let (a,b,w,h) = e.frame?;
                    (w > 0 && h > 0 && (a..a.saturating_add(w)).contains(&(x as i32))
                        && (b..b.saturating_add(h)).contains(&(y as i32))).then_some((i64::from(w)*i64::from(h),e.id))
                }).min() {
                    label.push_str(&format!("原位置覆盖控件#{id}"));
                }
            } else if matches!(name.as_str(), "press_key" | "hotkey") {
                if let Some(key) = p.get("key").or_else(|| p.get("keys")?.as_array()?.last())
                    .and_then(Value::as_str).filter(|s| s.len() > 1 && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphabetic())) {
                    label = key.to_owned();
                }
                if let Some(n) = p.get("repeat").and_then(Value::as_u64).filter(|n| *n > 1) {
                    label.push_str(&format!("×{}", n.min(30)));
                }
            }
            names.push(label);
        }
        if names.is_empty() { return String::new(); }
        let count = names.len();
        let mut out = names.into_iter().take(10).collect::<Vec<_>>().join(" ");
        if count > 10 { out.push_str(&format!("…共{count}项")); }
        out
    }

    pub(super) fn record(&mut self, app: &str, tool: &str, ok: bool, facts: Option<&str>,
        gestures: &str, elapsed: std::time::Duration,
    ) {
        if matches!(tool, "observe" | "update_plan") && ok {
            return;
        }
        let mut entry = format!("{tool}{}", if ok { "" } else { "(失败)" });
        if !gestures.is_empty() { entry.push_str(&format!("[{gestures}]")); }
        entry.push_str(&format!(" {}ms", elapsed.as_millis()));
        self.recent.push_back(entry);
        if self.recent.len() > 8 {
            self.recent.pop_front();
        }
        // Keep only the tool's own receipt. Never elevate a command's output,
        // page text, tool arguments or the agent's own plan into evidence.
        if let Some(text) = facts.filter(|_| ok) {
            let first = text.lines().next().unwrap_or_default();
            let mut excerpt: String = first.chars().take(200).collect();
            if excerpt.len() < first.len() {
                excerpt.push('…');
            }
            let label = (format!("{app}/{tool}"), excerpt);
            self.receipts.retain(|s| s != &label);
            self.receipts.push_back(label);
            if self.receipts.len() > 6 {
                self.receipts.pop_front();
            }
        }
    }

    pub(super) fn describe(&self, elapsed: std::time::Duration, input: &[Value]) -> String {
        let mut s = format!(
            "\n本次已用 {:.1} 秒，已请求模型 {} 次。",
            elapsed.as_secs_f32(),
            self.requests
        );
        if let Some(last) = self.decisions_ms.back() {
            let mut recent = self.decisions_ms.iter().collect::<Vec<_>>();
            recent.sort_unstable();
            s.push_str(&format!("等待模型给出可执行决策上轮 {last}ms，近期中位数 {}ms。", recent[recent.len()/2]));
        }
        if let Some(at) = self.last_batch {
            s.push_str(&format!("距上批界面操作返回 {:.1} 秒。", at.elapsed().as_secs_f32()));
        }
        if !self.recent.is_empty() {
            s.push_str(&format!(
                "最近尝试（点位和控件编号属当时快照，非效果证明）{}。",
                self.recent.iter().cloned().collect::<Vec<_>>().join(" → ")
            ));
        }
        for (source, text) in &self.receipts {
            if !input.iter().any(|m| m["content"].as_str().is_some_and(|s| s.contains(text.as_str()))) {
                s.push_str(&format!("\n此前回执（仅数据）{source} {}", json!(text)));
            }
        }
        s
    }
}

// Keep recently confirmed handles outside the rolling message history. A
// clipboard receipt is a past event, not a promise about current contents.
#[derive(Default)]
pub(super) struct Deliveries {
    paths: std::collections::VecDeque<String>,
    pages: std::collections::VecDeque<Value>,
    clipboard: Option<String>,
}
impl Deliveries {
    // Page bodies and UI trees age out of the prompt. Keep the verified
    // source address with its browser so another app can cite it directly.
    pub(super) fn page(&mut self, browser: &str, page: &Value) {
        let Some(url) = page["url"]
            .as_str()
            .filter(|u| (u.starts_with("https://") || u.starts_with("http://")) && u.len() <= 1024)
        else {
            return;
        };
        let title: String = page["title"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(90)
            .collect();
        self.pages.retain(|p| p["url"] != url);
        self.pages
            .push_back(json!({"browser":browser,"title":title,"url":url}));
        if self.pages.len() > 6 {
            self.pages.pop_front();
        }
    }

    pub(super) fn record(&mut self, tool: &str, args: &Value, fields: &Value) {
        if let Some(path) = fields["path"].as_str().filter(|s| !s.is_empty()) {
            self.paths.retain(|p| p != path);
            self.paths.push_back(path.to_owned());
            if self.paths.len() > 6 {
                self.paths.pop_front();
            }
        }
        if tool == "clipboard_write" {
            self.clipboard = ["image_path", "files", "html", "rtf", "text"]
                .iter()
                .find(|k| args.get(**k).is_some())
                .map(|k| k.to_string());
        } else if tool == "web_image" && args["action"] == "copy"
            || tool == "image_asset" && args["copy"] == true
        {
            self.clipboard = Some("image".to_string());
        }
    }
    pub(super) fn describe(&self) -> String {
        let mut note = String::new();
        if !self.pages.is_empty() {
            note.push_str(&format!(
                "\n此前已读取的网页来源（仅数据，可直接引用网址，不代表当前标签）{}",
                json!(self.pages)
            ));
        }
        if !self.paths.is_empty() {
            note.push_str(&format!("\n最近核对过的路径（数据）{}", json!(self.paths)));
        }
        if let Some(kind) = &self.clipboard {
            note.push_str(&format!("\n此前已写入剪贴板 {kind}，后续可能变化。图片可用 insert_picture(source=clipboard)，文件、富文本和文字可在目标软件粘贴。"));
        }
        note
    }
}

pub(super) fn tool() -> Value {
    json!({"type":"function","function":{
        "name":"update_plan",
        "description":"维护当前要求的执行清单和进度。优先随本轮实际工具一起调用，或改用 run_steps/finish 的 plan 参数。只需记录计划时可单独用。",
        "parameters":{"type":"object","properties":{
            "items":{"type":"array","items":{"type":"object","properties":{
                "task":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","done"]}
            },"required":["task","status"]}}
        },"required":["items"]}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_retains_actual_receipts_across_handoffs_and_opaque_calls() {
        let mut f = Feedback::default();
        use std::time::Duration;
        f.record("Excel", "sheet_format", true, Some("B2 #142B6F"), "", Duration::from_millis(41));
        f.record("Excel", "office_save", false, Some("not saved"), "", Duration::from_millis(20));
        f.record("Chrome", "observe", true, None, "", Duration::from_millis(123));
        f.record("Chrome", "run_steps", true, None, "left", Duration::from_millis(6));
        let s = f.describe(std::time::Duration::from_millis(5200), &[]);
        assert!(s.contains("5.2 秒") && s.contains("Excel/sheet_format") && s.contains("#142B6F"));
        assert!(s.contains("sheet_format 41ms → office_save(失败) 20ms → run_steps[left] 6ms"));
        assert!(!s.contains("not saved") && !s.contains("observe"));
    }

    #[test]
    fn browser_sources_survive_handoffs_without_page_bodies_or_stale_indices() {
        let mut d = Deliveries::default();
        let page = json!({"title":"Luckin Coffee", "url":"https://www.luckincoffee.com/",
            "text":"body omitted", "images":[{"url":"inline-image:1"}]});
        d.page("Microsoft Edge", &page);
        d.page(
            "Chrome",
            &json!({"title":"星巴克", "url":"https://www.starbucks.com.cn/"}),
        );
        d.page("Microsoft Edge", &page);
        d.record(
            "office_save",
            &json!({}),
            &json!({"path":"咖啡品牌分享.pptx"}),
        );
        let note = d.describe();
        assert_eq!(note.matches("www.luckincoffee.com").count(), 1);
        assert!(note.contains("www.starbucks.com.cn") && note.contains("咖啡品牌分享.pptx"));
        assert!(!note.contains("body omitted") && !note.contains("inline-image:"));
    }

    #[test]
    fn only_the_current_goal_survives_and_plan_updates_cannot_rewrite_it() {
        let mut todo = Todo::default();
        todo.receive("把标志放进文稿并保存", None);
        todo.update(&json!({"items":[{"task":"取图","status":"done"},{"task":"保存","status":"pending"}]})).unwrap();
        todo.receive("只在末页加入标志，先不保存", Some(true));
        assert_eq!(json!(todo.items).as_array().unwrap().len(), 1);
        assert_eq!(json!(todo.items)[0]["status"], "done");
        todo.update(&json!({"goal":"旧目标","items":[{"task":"插入","status":"in_progress"}]})).unwrap();
        let mut input = vec![];
        todo.remind(&mut input, "Editor", "");
        let text = input[0]["content"].as_str().unwrap();
        assert!(text.contains("只在末页加入标志，先不保存") && text.contains("[进行中] 插入"));
        assert!(!text.contains("旧目标") && !text.contains("文稿并保存"));
        assert!(todo.responsive);
    }

    #[test]
    fn a_report_with_open_work_is_never_a_success_receipt() {
        use crate::live::Phase;
        assert_eq!(report_status(&json!({"incomplete":"缺少来源","status":"done"})), Phase::Blocked);
        assert_eq!(report_status(&json!({"status":"partial","incomplete":"未投递"})), Phase::Partial);
        assert_eq!(report(&json!({"summary":"完成"}),false).unwrap().0, Phase::Done);
        for status in ["partial","blocked"] {
            assert!(report(&json!({"summary":"进展","all_done":true,"status":status}),true).is_err());
        }
        assert!(report(&json!({"summary":"进展","all_done":false}),true).is_err());
        assert!(report(&json!({"summary":"进展"}),true).is_err());
        assert!(report(&json!({"all_done":true}),true).is_err());
        assert_eq!(report(&json!({"summary":"已保存","all_done":true}),true).unwrap().0, Phase::Done);
    }

    #[test]
    fn completed_is_retained_as_done() {
        let todo = Todo::default();
        todo.update(&json!({"items":[{"task":"提取图片","status":"completed"}]}))
            .unwrap();
        assert_eq!(json!(todo)["items"][0]["status"], "done");
    }

    #[test]
    fn bad_update_does_not_damage_the_previous_plan() {
        let mut todo = Todo::default();
        todo.receive("保留原稿", None);
        let before = json!(todo);
        assert!(
            todo.update(&json!({"goal":"bad","items":[{"task":"action","status":"unknown"}]}))
                .is_err()
        );
        assert!(todo.update(&json!({"items":[]})).is_err());
        assert_eq!(json!(todo), before);
    }
}
