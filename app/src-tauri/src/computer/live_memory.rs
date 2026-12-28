//! Task references are data, never observations. They live outside the tool
//! transcript so switching windows, trimming and replay cannot duplicate them.
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;

pub(super) fn reference_schema() -> Value {
    json!({"type":"string","description":"给这张图取个名字。本次任务的后续步骤都会附上它的缩略图，切换窗口后也能看到。名字会保存在素材清单里，重用同一个名字会替换旧图。"})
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
        let mut text = String::from("\n历史画面（旧→新，get_image_from_computer(source=view编号)）");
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
}

impl Memory {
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
        trace: crate::live::trace::Trace<'_>,
    ) {
        if self.references.is_empty() {
            return;
        }
        let mut parts = vec![];
        for r in &self.references {
            parts.push(json!({"type":"text","text":format!("历史参考图 {}（仅作对照）：{}", r.asset, json!(r.label))}));
            parts.push(json!({"type":"image_url","image_url":{"url":r.url}}));
        }
        // Place immediately before the newest user image, after its complete
        // tool-call group. Do not split a call from its results.
        let i = input
            .iter()
            .rposition(|m| m["role"] == "user" && m["content"].is_array())
            .unwrap_or(input.len());
        input.insert(i, json!({"role":"user", "content":parts}));
        trace.event("visual_references", json!({"assets":self.references.iter().map(|r|&r.asset).collect::<Vec<_>>()}));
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
        memory.project(&mut input, Default::default());
        let images: Vec<_> = input[0]["content"].as_array().unwrap().iter()
            .filter_map(|p| p["image_url"]["url"].as_str()).collect();
        assert_eq!(images, ["one", "two", "three", "four", "five"]);
    }

    #[test]
    fn reference_is_independent_of_old_window_and_respects_task_boundaries() {
        let mut cp = super::super::LiveCheckpoint::default();
        cp.memory.pin("shape", "img1", "first".into());
        cp.memory.pin("shape", "img2", "second".into());
        let current =
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"current"}}]});
        let mut input = vec![current.clone()];
        cp.memory
            .project(&mut input, Default::default());
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["content"][1]["image_url"]["url"], "second");
        assert_eq!(input[1], current);
        cp = super::super::LiveCheckpoint::default();
        assert!(cp.memory.references.is_empty());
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
