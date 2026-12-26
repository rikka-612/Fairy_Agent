//! The dialogue owns current requirements. The executor reads the session memo.
use crate::live::Phase;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status { Pending, Unmet, Withdraw }

#[derive(Serialize)]
struct Item {
    requirement_id: usize,
    text: String,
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
            if changes.withdraw.contains(&item.requirement_id) {
                item.status = Status::Withdraw;
            } else if let Some(u) = changes.unmet.iter().find(|u| u.id == item.requirement_id && !u.reason.trim().is_empty()) {
                item.status = Status::Unmet;
                item.reason = Some(u.reason.clone());
            }
        }
        let first = items.len() + 1;
        let added = changes.add.into_iter().filter(|s| !s.trim().is_empty()).enumerate()
            .map(|(n, text)| Item { requirement_id: first + n, text, status: Status::Pending, reason: None });
        items.extend(added);
    }

    pub(crate) fn pending(&self) -> String {
        self.0.lock().unwrap().iter().filter(|i| i.status == Status::Pending)
            .map(|i| i.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    pub(crate) fn phase(&self) -> Phase {
        if self.0.lock().unwrap().iter().any(|i| i.status == Status::Unmet) {
            Phase::Partial
        } else {
            Phase::Done
        }
    }

    pub(crate) fn summary(&self, result: Option<&str>) -> String {
        let items = self.0.lock().unwrap();
        let lines = result.map(str::to_owned).into_iter().chain(items.iter().filter_map(|i| match i.status {
            Status::Unmet => Some(format!("未完成：{}（{}）", i.text, i.reason.as_deref().unwrap_or_default())),
            _ => None,
        })).collect::<Vec<_>>();
        if lines.is_empty() { "当前要求已处理。".into() } else { lines.join("\n") }
    }
}

pub(crate) fn responsive_schema() -> Value {
    json!({"type":"boolean","description":"新任务默认轻量推理（true），需要深入推理时可切回常规档（false）。省略沿用当前档。"})
}

#[derive(Default, Serialize)]
pub(crate) struct Todo {
    pub(crate) responsive: bool,
    pub(crate) items: Plan,
    pub(crate) task: usize,
    pub(crate) other_tasks: Vec<String>,
    #[serde(skip)]
    pub(super) shared: String,
    #[serde(skip)]
    pub(super) omni_receipts: Vec<Value>,
}

impl Todo {
    pub(super) fn pace(&mut self, calls: &[crate::llm::ToolCall]) {
        if let Some(fast) = calls.iter().rev().filter(|c| c.name == "run_steps")
            .find_map(|c| c.json()["responsive"].as_bool()) {
            self.responsive = fast;
        }
    }

    pub(crate) fn remind(&self, input: &mut Vec<Value>, app: Option<&str>, resources: &str) {
        let window = match app {
            Some(app) => format!("已绑定 {app}。"),
            None => "启动请求已发出，前台只读，尚未绑定操作窗口。".into(),
        };
        let mut body = format!("【Live 任务 {}】{window}{resources}\n", self.task);
        let items = self.items.0.lock().unwrap();
        body.push_str(&self.shared);
        if !self.other_tasks.is_empty() {
            body.push_str(&format!("其他任务（仅摘要）：{}\n", self.other_tasks.join("；")));
        }
        for i in items.iter() {
            let label = match i.status {
                Status::Pending if items.len() == 1 && input.iter().any(|m|
                    m["role"] == "user" && m["content"] == i.text) => continue,
                Status::Pending => "任务原要求（进度见回执）",
                Status::Withdraw => "用户已撤销",
                Status::Unmet => "用户已同意不做",
            };
            body.push_str(&format!("{label} [要求 {}] {}", i.requirement_id, i.text));
            if let Some(reason) = &i.reason { body.push_str(&format!("（{reason}）")); }
            body.push('\n');
        }
        if self.responsive {
            body.push_str("当前为快速响应模式。\n");
        }
        if !self.omni_receipts.is_empty() {
            // prepare() already inserted the actual calls and receipts in order.
            // Repeating only Qwen's prefix here makes it look like the latest state.
            body.push_str("实时模型和你执行的操作及回执按时间顺序列在对话中。结合双方回执和当前画面接着做剩余部分，不要重复已完成的动作。\n");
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
    fn launch_preview_describes_the_request_without_binding_the_desktop() {
        let todo = Todo::default();
        todo.items.apply(Changes { add: vec!["打开应用并搜索".into()], ..Default::default() });
        let mut input = vec![];
        todo.remind(&mut input, None, "实际前台窗口");
        let text = input[0]["content"].as_str().unwrap();
        assert!(text.contains("启动请求已发出") && text.contains("实际前台窗口"));
        assert!(text.contains("打开应用并搜索") && text.contains("尚未绑定操作窗口"));
        assert_eq!(todo.items.pending(), "打开应用并搜索");
    }

    #[test]
    fn user_agreed_omissions_keep_their_reason_and_the_actual_result() {
        let t = Todo::default();
        t.items.apply(serde_json::from_value(json!({"add":["甲","乙","丙"]})).unwrap());
        t.items.apply(serde_json::from_value(json!({"withdraw":[2],"unmet":[{"id":3,"reason":"无权限"}]})).unwrap());
        assert_eq!(t.items.pending(), "甲");
        assert_eq!(t.items.phase(), Phase::Partial);
        assert_eq!(t.items.summary(Some("已保存甲")), "已保存甲\n未完成：丙（无权限）");
        let mut input = vec![json!({"role":"user","content":"甲"})];
        t.remind(&mut input, Some("编辑器"), "");
        let text = input[1]["content"].as_str().unwrap();
        assert!(text.contains("用户已撤销 [要求 2] 乙") && text.contains("丙（无权限）"));
    }
}
