//! The dialogue owns requirements. The executor reports completed IDs.
use crate::live::Phase;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status { Pending, Done, Unmet, Withdraw }

#[derive(Serialize)]
struct Item {
    id: usize,
    task: String,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Unmet {
    id: usize,
    reason: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Changes {
    pub(crate) create: Vec<String>,
    pub(crate) task: Option<usize>,
    pub(crate) order: Vec<usize>,
    pub(crate) references: Vec<usize>,
    pub(crate) add: Vec<String>,
    pub(crate) withdraw: Vec<usize>,
    pub(crate) unmet: Vec<Unmet>,
}

impl Changes {
    pub(crate) fn is_empty(&self) -> bool {
        self.create.is_empty() && self.order.is_empty() && self.references.is_empty()
            && self.add.is_empty() && self.withdraw.is_empty() && self.unmet.is_empty()
    }
}

#[derive(Default, Clone)]
pub(crate) struct Plan(std::sync::Arc<std::sync::Mutex<Vec<Item>>>);

impl Serialize for Plan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.lock().unwrap().serialize(serializer)
    }
}

impl Plan {
    pub(crate) fn apply(&self, changes: Changes) {
        let mut items = self.0.lock().unwrap();
        for item in items.iter_mut().filter(|i| i.status == Status::Pending) {
            if changes.withdraw.contains(&item.id) {
                item.status = Status::Withdraw;
            } else if let Some(u) = changes.unmet.iter().find(|u| u.id == item.id && !u.reason.trim().is_empty()) {
                item.status = Status::Unmet;
                item.reason = Some(u.reason.clone());
            }
        }
        let first = items.len() + 1;
        let added = changes.add.into_iter().filter(|s| !s.trim().is_empty()).enumerate()
            .map(|(n, task)| Item { id: first + n, task, status: Status::Pending, reason: None });
        items.extend(added);
    }

    pub(crate) fn pending(&self) -> String {
        self.0.lock().unwrap().iter().filter(|i| i.status == Status::Pending)
            .map(|i| i.task.as_str()).collect::<Vec<_>>().join("\n")
    }

    pub(crate) fn report(&self, summary: &str) -> Result<(Phase, String), &'static str> {
        let items = self.0.lock().unwrap();
        if items.is_empty() || items.iter().any(|i| i.status == Status::Pending) {
            return Err(OPEN);
        }
        if items.iter().any(|i| i.status == Status::Unmet) {
            return Ok((Phase::Partial, items.iter().filter_map(|i| match i.status {
                Status::Done => Some(format!("已完成：{}", i.task)),
                Status::Unmet => Some(format!("未完成：{}（{}）", i.task, i.reason.as_deref().unwrap_or_default())),
                _ => None,
            }).collect::<Vec<_>>().join("\n")));
        }
        Ok((Phase::Done, summary.to_owned()))
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Todo {
    pub(crate) responsive: bool,
    pub(crate) items: Plan,
    pub(crate) task: usize,
    pub(crate) other_tasks: Vec<String>,
    #[serde(skip)]
    pub(super) shared: String,
}

const OPEN: &str = "清单仍有 pending 要求。";

impl Todo {
    pub(super) fn finish(&self, args: &Value) -> Result<(Phase, String), String> {
        let summary = args["summary"].as_str().map(str::trim).filter(|s| !s.is_empty())
            .ok_or("请填写实际完成的结果。")?;
        if !args["done"].is_null() {
            self.update(args)?;
        }
        self.items.report(summary).map_err(String::from)
    }

    pub(super) fn pace(&mut self, calls: &[crate::llm::ToolCall]) {
        if let Some(fast) = calls.iter().rev().filter(|c| c.name == "run_steps")
            .find_map(|c| c.json()["responsive"].as_bool()) {
            self.responsive = fast;
        }
    }

    pub(crate) fn update(&self, args: &Value) -> Result<String, String> {
        let ids = args["done"].as_array().filter(|a| !a.is_empty()).ok_or("done 填已完成的要求 ID 数组")?;
        let mut items = self.items.0.lock().unwrap();
        for id in ids {
            if !items.iter().any(|i| id.as_u64() == Some(i.id as u64) && matches!(i.status, Status::Pending | Status::Done)) {
                return Err(format!("要求 {id} 不存在或已撤销、豁免"));
            }
        }
        for item in items.iter_mut().filter(|i| ids.iter().any(|id| id.as_u64() == Some(i.id as u64))) {
            item.status = Status::Done;
        }
        Ok("已记录完成项。".into())
    }

    pub(crate) fn remind(&self, input: &mut Vec<Value>, app: &str, resources: &str) {
        let mut body = format!("【Live 任务状态】绑定窗口 {app}。{resources}\n");
        let items = self.items.0.lock().unwrap();
        body.push_str(&self.shared);
        if !self.other_tasks.is_empty() {
            body.push_str(&format!("其他任务（仅摘要）：{}\n", self.other_tasks.join("；")));
        }
        body.push_str(&format!("当前任务 {}\n", self.task));
        for i in items.iter() {
            let label = match i.status {
                Status::Pending => "pending",
                Status::Done => "已完成",
                Status::Withdraw => "用户已撤销",
                Status::Unmet => "用户已同意不做",
            };
            body.push_str(&format!("{label} [{}] {}", i.id, i.task));
            if let Some(reason) = &i.reason { body.push_str(&format!("（{reason}）")); }
            body.push('\n');
        }
        if self.responsive {
            body.push_str("当前为快速响应模式。\n");
        }
        input.push(json!({"role":"user","content":body}));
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
            note.push_str(&format!("\n此前已写入剪贴板 {kind}，后续可能变化。"));
        }
        note
    }
}

pub(super) fn done_schema() -> Value {
    json!({"type":"array","items":{"type":"integer","minimum":1},"description":"当前任务中已完成的子项编号。"})
}

pub(super) fn tool() -> Value {
    json!({"type":"function","function":{
        "name":"update_plan",
        "description":"按实际结果更新清单。",
        "parameters":{"type":"object","properties":{
            "done":done_schema()
        },"required":["done"]}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn added_requirements_keep_existing_ids_and_progress() {
        let t = Todo::default();
        t.items.apply(serde_json::from_value(json!({"add":["校对正文","校对附录"]})).unwrap());
        t.update(&json!({"done":[1]})).unwrap();
        t.items.apply(serde_json::from_value(json!({"add":["先撰写摘要"]})).unwrap());
        let input = || {
            let mut messages = vec![];
            t.remind(&mut messages, "Editor", "");
            messages[0]["content"].as_str().unwrap().to_owned()
        };
        assert!(input().contains("pending [3] 先撰写摘要"));
        assert!(input().contains("pending [2] 校对附录"));
        t.update(&json!({"done":[3]})).unwrap();
        assert!(input().contains("已完成 [3] 先撰写摘要"));
        assert_eq!(t.items.pending(), "校对附录");
        assert!(t.items.report("写完了").is_err());
    }

    #[test]
    fn partial_delivery_is_reported_even_if_summary_claims_success() {
        let t = Todo::default();
        assert!(t.items.report("完成").is_err());
        t.items.apply(serde_json::from_value(json!({"add":["甲","乙","丙"]})).unwrap());
        t.items.apply(serde_json::from_value(json!({"withdraw":[2],"unmet":[{"id":3,"reason":"无权限"}]})).unwrap());
        assert!(t.update(&json!({"done":[2,3]})).is_err());
        assert!(t.update(&json!({"items":[{"task":"改写","status":"done"}]})).is_err());
        assert!(t.update(&json!({"unmet":[1]})).is_err());
        assert!(t.items.report("完成").is_err());
        assert!(t.finish(&json!({"summary":"完成"})).is_err());
        assert_eq!(t.finish(&json!({"done":[1],"summary":"全部完成"})).unwrap(), (Phase::Partial, "已完成：甲\n未完成：丙（无权限）".into()));
    }
}
