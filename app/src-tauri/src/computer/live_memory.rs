//! Task references are data, never observations. They live outside the tool
//! transcript so switching windows, trimming and replay cannot duplicate them.
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;

pub(super) fn reference_schema() -> Value {
    json!({"type":"string","description":"参考图名称。名称保留在素材清单中，本任务跨窗口附带缩略图，同名替换。"})
}

#[derive(Default)]
pub(super) struct Views {
    next: u64,
    pub(super) task: usize,
    frames: VecDeque<(usize, String, String, Arc<str>)>,
}

impl Views {
    pub(super) fn remember(&mut self, app: &str, url: &str) {
        const LIMIT: usize = 16 * 1024 * 1024;
        if url.len() > LIMIT
            || self
                .frames
                .back()
                .is_some_and(|(task, _, a, data)| *task == self.task && a == app && data.as_ref() == url)
        {
            return;
        }
        self.next += 1;
        self.frames
            .push_back((self.task, format!("view{}", self.next), app.to_owned(), url.into()));
        while self.frames.len() > 12 || self.frames.iter().map(|v| v.3.len()).sum::<usize>() > LIMIT
        {
            self.frames.pop_front();
        }
    }

    pub(super) fn get(&self, id: &str) -> Result<Arc<str>, String> {
        self.frames
            .iter()
            .find(|v| v.1 == id)
            .map(|v| v.3.clone())
            .ok_or_else(|| format!("历史画面 {id} 已不可用。"))
    }

    pub(super) fn describe(&self) -> String {
        let frames = self.frames.iter().filter(|v| v.0 == self.task);
        if frames.clone().count() < 2 {
            return String::new();
        }
        let mut text = String::from(
            "\n历史画面（旧→新，仅在需要回看时用 image_asset(source=view编号)，不可沿用坐标）",
        );
        let mut previous = "";
        for (_, id, app, _) in frames {
            if previous != app {
                text.push_str(&format!(" {app}"));
                previous = app;
            }
            text.push_str(&format!(" {id}"));
        }
        text.push('。');
        text
    }
}

struct Reference {
    label: String,
    asset: String,
    url: String,
}

#[derive(Default)]
pub(super) struct Memory {
    references: Vec<Reference>,
    pub(super) notes: Arc<std::sync::Mutex<VecDeque<String>>>,
}

impl Memory {
    pub(super) fn record_memos(&mut self, calls: &[crate::llm::ToolCall]) {
        for call in calls {
            if let Some(text) = call.json()["memo"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                self.note(text, false);
            }
        }
    }

    pub(super) fn note(&mut self, text: &str, clear: bool) -> (bool, String) {
        if clear {
            self.references.clear();
        }
        if !text.is_empty() {
            let note = text.chars().take(800).collect::<String>();
            let mut notes = self.notes.lock().unwrap();
            notes.retain(|s| s != &note);
            notes.push_back(note.clone());
            if notes.len() > 6 {
                notes.pop_front();
            }
            (true, format!("已记下：{note}"))
        } else if clear {
            (true, "已解除参考图。".into())
        } else {
            (false, "note 是空的".into())
        }
    }

    pub(super) fn pin(&mut self, label: &str, asset: &str, url: String) {
        let label = label.chars().take(80).collect::<String>();
        self.references
            .retain(|r| r.label != label && r.asset != asset);
        self.references.push(Reference {
            label,
            asset: asset.to_owned(),
            url,
        });
    }

    pub(super) fn project(
        &self,
        input: &mut Vec<Value>,
        resources: &mut String,
        trace: crate::live::trace::Trace<'_>,
    ) {
        let notes = self.notes.lock().unwrap();
        if !notes.is_empty() {
            resources.push_str(&format!(
                "\n本任务的笔记和判断（仅供参考）：{}\n",
                json!(*notes)
            ));
        }
        if self.references.is_empty() {
            return;
        }
        let mut parts = vec![];
        for r in &self.references {
            parts.push(json!({"type":"text","text":format!("历史参考图 {}（仅作对照，不是当前画面，不可按图中坐标操作）：{}", r.asset, json!(r.label))}));
            parts.push(json!({"type":"image_url","image_url":{"url":r.url}}));
        }
        // Place immediately before the newest user image, after its complete
        // tool-call group. Do not split a call from its results.
        let i = input
            .iter()
            .rposition(|m| m["role"] == "user" && m["content"].is_array())
            .unwrap_or(input.len());
        input.insert(i, json!({"role":"user", "content":parts}));
        trace.event("visual_references", json!({"assets":self.references.iter().map(|r|&r.asset).collect::<Vec<_>>(),"notes":notes.len()}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_named_references_survive_projection() {
        let mut memory = Memory::default();
        for name in ["one", "two", "three", "four", "five"] {
            memory.pin(name, name, name.into());
        }
        let mut input = vec![];
        memory.project(&mut input, &mut String::new(), Default::default());
        let images: Vec<_> = input[0]["content"].as_array().unwrap().iter()
            .filter_map(|p| p["image_url"]["url"].as_str()).collect();
        assert_eq!(images, ["one", "two", "three", "four", "five"]);
    }

    #[test]
    fn reference_is_independent_of_old_window_and_respects_task_boundaries() {
        let mut cp = super::super::LiveCheckpoint::default();
        cp.memory.pin("shape", "img1", "first".into());
        cp.memory.pin("shape", "img2", "second".into());
        cp.memory.note("source", false);
        let current =
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"current"}}]});
        let mut input = vec![current.clone()];
        let mut resources = String::new();
        cp.memory
            .project(&mut input, &mut resources, Default::default());
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["content"][1]["image_url"]["url"], "second");
        assert_eq!(input[1], current);
        assert!(resources.contains("source"));
        cp.release_task();
        assert!(cp.memory.references.is_empty() && cp.memory.notes.lock().unwrap().is_empty());
    }
    #[test]
    fn bounded_view_history_never_reassigns_handles() {
        let mut views = Views::default();
        for i in 1..=13 {
            views.remember("app", &i.to_string());
            views.remember("app", &i.to_string());
        }
        assert!(views.get("view1").is_err());
        assert_eq!(views.get("view2").unwrap().as_ref(), "2");
        assert_eq!(views.get("view13").unwrap().as_ref(), "13");
    }
}
