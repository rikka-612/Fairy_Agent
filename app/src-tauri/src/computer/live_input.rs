//! Live desktop input, tool receipts and resource handles for the current interaction.
use serde_json::{Value, json};

pub(crate) fn responsive_schema() -> Value {
    json!({"type":"boolean","description":"新任务默认轻量推理（true），需要深入推理时可切回常规档（false）。省略沿用当前档。"})
}

#[derive(Default)]
pub(crate) struct LiveInput {
    pub(crate) responsive: bool,
    pub(crate) shared: String,
    pub(super) omni_receipts: Vec<Value>,
}

impl LiveInput {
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
        let mut body = format!("{window}{resources}\n{}\n", self.shared);
        if self.responsive {
            body.push_str("当前为快速响应模式。\n");
        }
        if !self.omni_receipts.is_empty() {
            // prepare() already inserted the actual calls and receipts in order.
            // Repeating only Qwen's prefix here makes it look like the latest state.
            body.push_str("双方的操作和回执按时间排列。实时模型可能误操作，即使任务看似完成，也可能留下意外改动。\
                结合用户原话、回执和当前画面，判断本轮哪些结果应保留、哪些偏差仍需纠正，并完成剩余工作。\n");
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
        } else if tool == "get_image_from_web" && args["action"] == "copy"
            || tool == "get_image_from_computer" && args["copy"] == true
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
            "inspect_files",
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
        let mut input = vec![];
        LiveInput::default().remind(&mut input, None, "实际前台窗口");
        let text = input[0]["content"].as_str().unwrap();
        assert!(text.contains("实际前台窗口") && text.contains("尚未绑定"));
    }
}
