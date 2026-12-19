//! The agent owns the plan. User instructions and successful handoffs are
//! retained separately so rewriting a checklist cannot erase either of them.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Pending,
    InProgress,
    Done,
}

#[derive(Deserialize, Serialize)]
struct Item {
    task: String,
    #[serde(default)]
    status: Status,
}

#[derive(Default, Serialize)]
pub(crate) struct Todo {
    requests: Vec<String>,
    goal: String,
    items: Vec<Item>,
    needs_revision: bool,
}

impl Todo {
    pub(super) fn receive(&mut self, lines: &[String]) {
        if self.requests.is_empty() {
            self.goal = lines.join("\n");
            self.items.push(Item {
                task: self.goal.clone(),
                status: Status::Pending,
            });
        } else {
            // A follow-up can reverse the previous instruction. Only the agent
            // can tell which of the earlier items still apply.
            self.needs_revision = true;
        }
        self.requests.extend_from_slice(lines);
    }

    pub(super) fn update(&mut self, args: &Value) -> Result<String, String> {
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
        if let Some(goal) = args["goal"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.goal = goal.to_owned();
        }
        self.items = items;
        self.needs_revision = false;
        Ok("已更新目标和进度清单。".into())
    }

    // A reminder on the outgoing copy only. It must never be folded into old
    // tool receipts or become the user's next instruction on resume.
    pub(super) fn remind(&self, input: &mut Vec<Value>, app: &str, resources: &str) {
        if self.requests.is_empty() {
            return;
        }
        let mut body = format!("【Live 任务状态，供对照】当前窗口 {app}。{resources}\n");
        if self.needs_revision {
            body.push_str(
                "以下是补充前的计划，可能已过时。先按最新原话修订冲突项，保留其他要求。\n",
            );
        }
        body.push_str(&format!("最终目标：{}\n", self.goal));
        for item in &self.items {
            let state = match item.status {
                Status::Pending => "待办",
                Status::InProgress => "进行中",
                Status::Done => "已完成",
            };
            body.push_str(&format!("[{state}] {}\n", item.task));
        }
        if self.requests.len() > 1 || self.requests[0] != self.goal {
            body.push_str("用户原话（按先后顺序，冲突以最新为准）：\n");
            body.push_str(&self.requests.join("\n"));
            body.push('\n');
        }
        body.push_str("清单是你的工作记录。根据已核对的回执更新进度，继续尚未交付的部分。证据充分即可与 finish 一起收尾，无需换工具重复验证。");
        input.push(json!({"role":"user","content":body}));
    }
}

pub(super) fn tool() -> Value {
    json!({"type":"function","function":{
        "name":"update_plan",
        "description":"维护本轮最终交付目标和完整待办，跨窗口和用户补充持续可见。可在 run_steps 内和实际动作一起调用。根据回执更新进度，改口时修订目标并移除被取消的项。",
        "parameters":{"type":"object","properties":{
            "goal":{"type":"string","description":"最终交付内容，保留位置、格式、用户限制等要求"},
            "items":{"type":"array","items":{"type":"object","properties":{
                "task":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","done"]}
            },"required":["task","status"]}}
        },"required":["goal","items"]}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_survives_new_windows_and_keeps_corrections_until_reconciled() {
        let mut todo = Todo::default();
        todo.receive(&["把官网标志放进演示稿，存为示例".into()]);
        todo.update(&json!({"goal":"保存带标志的演示稿","items":[
            {"task":"取图","status":"done"},{"task":"插入","status":"in_progress"},"保存"
        ]}))
        .unwrap();
        todo.receive(&["先不保存，只改最后一页".into()]);
        let mut model = vec![];
        todo.remind(&mut model, "Chrome", "已有网页图片。");
        let text = model[0]["content"].as_str().unwrap();
        assert!(
            text.contains("可能已过时")
                && text.contains("[已完成] 取图")
                && text.contains("只改最后一页")
        );
        todo.update(&json!({"goal":"只在末页加入标志，不保存","items":[
            {"task":"取图","status":"done"},{"task":"插入","status":"in_progress"}]}))
            .unwrap();
        let mut next = vec![];
        todo.remind(&mut next, "PowerPoint", "");
        let text = next[0]["content"].as_str().unwrap();
        assert!(text.contains("只在末页加入标志，不保存") && text.contains("[进行中] 插入"));
        assert!(!text.contains("可能已过时") && !text.contains("[待办] 保存"));
        assert_eq!(todo.requests.len(), 2);
    }

    #[test]
    fn bad_update_does_not_damage_the_previous_plan() {
        let mut todo = Todo::default();
        todo.receive(&["保留原稿".into()]);
        let before = json!(todo);
        assert!(
            todo.update(&json!({"goal":"bad","items":[{"task":"action","status":"unknown"}]}))
                .is_err()
        );
        assert!(todo.update(&json!({"items":[]})).is_err());
        assert_eq!(json!(todo), before);
    }
}
