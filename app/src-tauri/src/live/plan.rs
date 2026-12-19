//! Declarative output of the Director. No utterance taxonomy. A response can
//! replace several briefs, change the schedule, and answer the user together.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Brief {
    pub id: String,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub objective: String,
    /// Stable object/location only. Updated criteria must never replace the
    /// scope, nor should a prior action or value be inherited as a target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub preserve: Vec<String>,
    #[serde(default)]
    pub acceptance: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<String>,
}

impl Brief {
    // Keep one canonical list for both planning and verification. Populate
    // the display title locally when the Director omitted redundant prose.
    pub fn caption(&self) -> String {
        let criteria = self.acceptance.join("、");
        match &self.target {
            Some(target) => format!("{target} · {criteria}"),
            None => criteria,
        }
    }
    pub fn render(&self) -> String {
        let mut text = if self.objective == self.caption() {
            String::new()
        } else {
            self.objective.clone()
        };
        if let Some(target) = &self.target {
            text.push_str(&format!("\n任务对象为「{target}」。"));
        }
        for (label, items) in [
            ("执行要求", &self.requirements),
            ("保持不变", &self.preserve),
            ("验收条件", &self.acceptance),
        ] {
            if !items.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&format!("{label}\n- {}", items.join("\n- ")));
            }
        }
        text
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Plan {
    pub confirm_args: serde_json::Value,
    pub tasks: Vec<Brief>,
    preserve: Vec<String>,
    requirements: Vec<String>,
    pub order: Option<Vec<String>>,
    pub retire: Vec<String>,
    pub handoff: String,
    pub reply: String,
    pub ask: String,
    pub inspect: String,
    pub draw: Vec<super::ink::Edit>,
}

/// All references resolved before the execution token or any job can change.
pub(super) struct Resolved {
    pub updates: Vec<(usize, Brief)>,
    pub draw: Vec<super::ink::Edit>,
    pub order: Option<Vec<usize>>,
    pub retire: Vec<usize>,
    pub handoff: String,
    pub reply: String,
}

impl Plan {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        let s = s
            .strip_prefix("```json")
            .or_else(|| s.strip_prefix("```"))
            .and_then(|s| s.strip_suffix("```"))
            .unwrap_or(s)
            .trim();
        let parse = || {
            let mut plan: serde_json::Value = serde_json::from_str(s)?;
            // Accept responses from an older planner without applying its capability labels.
            if let Some(tasks) = plan
                .get_mut("tasks")
                .and_then(serde_json::Value::as_array_mut)
            {
                for task in tasks
                    .iter_mut()
                    .filter_map(serde_json::Value::as_object_mut)
                {
                    for field in ["read_only", "file_request", "picker_request"] {
                        task.remove(field);
                    }
                }
            }
            // Some Director responses put shared constraints beside "tasks".
            // Keep them on every affected brief, including through revisions.
            let mut plan: Self = serde_json::from_value(plan)?;
            for task in &mut plan.tasks {
                task.preserve.extend_from_slice(&plan.preserve);
                task.requirements.extend_from_slice(&plan.requirements);
            }
            Ok::<_, serde_json::Error>(plan)
        };
        parse().map_err(|_| "没有得到完整的任务安排，请重新说一次。".into())
    }

    pub fn resolve(
        self,
        jobs: usize,
        existing: impl Iterator<Item = (usize, Brief)>,
    ) -> Result<Resolved, String> {
        let mut ids = HashMap::new();
        let mut bindings = HashMap::new();
        for (i, b) in existing {
            ids.insert(b.id, i);
            bindings.insert(i, (b.app, b.target));
        }
        let mut next = jobs;
        let mut written = HashSet::new();
        let mut updates = Vec::new();
        for mut task in self.tasks {
            if (!task.objective.is_empty() && task.objective.trim().is_empty())
                || task.target.as_deref().is_some_and(|t| t.trim().is_empty())
                || (task.acceptance.is_empty() && task.objective.is_empty())
                || task
                    .requirements
                    .iter()
                    .chain(&task.preserve)
                    .chain(&task.acceptance)
                    .any(|v| v.trim().is_empty())
            {
                return Err("工作目标或验收条件还不明确。".into());
            }
            let i = if task.id.starts_with('+') && task.id.len() > 1 {
                if task.app.trim().is_empty() || ids.contains_key(&task.id) {
                    return Err("新任务的目标应用或编号不明确。".into());
                }
                let i = next;
                next += 1;
                ids.insert(task.id, i);
                task.id = format!("work-{}", i + 1);
                i
            } else {
                let i = *ids.get(&task.id).ok_or("找不到要调整的工作。")?;
                let (app, target) = &bindings[&i];
                if task.target.is_none() {
                    task.target.clone_from(target);
                }
                // Keep the checkpoint bound to the original document. The executor
                // can visit a new application without rebinding that window.
                let destination = task.app.trim();
                if !destination.is_empty() && !destination.eq_ignore_ascii_case(app) {
                    task.requirements.push(format!(
                        "本次调整指定的应用为 {destination}，需要操作它时用 switch_app 切换。"
                    ));
                }
                task.app = app.clone();
                i
            };
            if task.objective.is_empty() {
                task.objective = task.caption();
            }
            if !written.insert(i) {
                return Err("对同一项工作收到了两个不同的版本。".into());
            }
            updates.push((i, task));
        }
        let lookup = |keys: Vec<String>| -> Result<Vec<usize>, String> {
            let mut used = HashSet::new();
            keys.iter()
                .map(|id| {
                    ids.get(id)
                        .copied()
                        .filter(|i| used.insert(*i))
                        .ok_or_else(|| "工作编号已失效或在顺序中重复。".into())
                })
                .collect()
        };
        let retire = lookup(self.retire)?;
        let order = self.order.map(lookup).transpose()?;
        let selected = order.as_deref().unwrap_or_default();
        if (jobs..next).any(|i| !selected.contains(&i))
            || retire
                .iter()
                .any(|i| written.contains(i) || selected.contains(i))
            || (!self.handoff.is_empty() && !selected.is_empty())
        {
            return Err("哪些工作要继续、哪些要停下，还需要确认。".into());
        }
        if updates.is_empty()
            && self.draw.is_empty()
            && retire.is_empty()
            && order.is_none()
            && self.reply.trim().is_empty()
            && self.handoff.is_empty()
        {
            return Err("没有收到有效的工作安排。".into());
        }
        Ok(Resolved {
            draw: self.draw,
            updates,
            order,
            retire,
            handoff: self.handoff,
            reply: self.reply,
        })
    }
}

#[test]
fn legacy_restrictions_do_not_change_the_task_given_to_the_agent() {
    let plan = Plan::parse(r#"{"tasks":[{"id":"+a","app":"Chrome","read_only":true,
        "file_request":"保存到桌面","picker_request":"打开 Note.txt","acceptance":["搜索 Rust 文档"]}],"order":["+a"]}"#).unwrap();
    let goal = plan.tasks[0].render();
    assert!(goal.contains("搜索 Rust 文档"));
    for restriction in ["只读", "不要保存", "打开 Note.txt"] {
        assert!(!goal.contains(restriction));
    }
}
