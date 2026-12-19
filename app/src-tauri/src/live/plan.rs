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
    /// A capability restriction enforced by the executor, not an intent label.
    #[serde(default)]
    pub read_only: bool,
    /// Verbatim request from this turn. Never inferred from the file type,
    /// the current UI or an earlier job on the same document.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_request: String,
    /// A choice of local input is not permission to save or overwrite.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub picker_request: String,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub preserve: Vec<String>,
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
    pub(super) fn ground_file_request(&mut self, lines: &[String]) {
        let picker = self.picker_request.trim();
        if self.read_only || picker.is_empty() || !lines.iter().any(|l| l.contains(picker)) {
            self.picker_request.clear();
        }
        let quote = self.file_request.trim();
        if self.read_only || quote.is_empty() || !lines.iter().any(|l| l.contains(quote)) {
            self.file_request.clear();
        }
    }
    pub fn render(&self) -> String {
        let mut text = if self.objective == self.caption() {
            String::new()
        } else {
            self.objective.clone()
        };
        if !self.read_only {
            text.insert_str(0, "实际落实以下全部验收条件，保留无关内容。");
            if !self.picker_request.is_empty() {
                text.push_str(&format!(
                    "\n打开文件或选择文件夹仅按用户原话「{}」执行。",
                    self.picker_request
                ));
            }
            if self.file_request.is_empty() {
                text.push_str("\n文档编辑后留在当前窗口展示。不要保存、导出、另存副本或关闭。");
            } else {
                text.push_str(&format!(
                    "\n文件操作仅按用户原话「{}」执行。",
                    self.file_request
                ));
            }
        }
        if let Some(target) = &self.target {
            text.push_str(&format!(
                "\n操作范围仅限「{target}」。不得扩大范围。无法定位时先核对或提问。"
            ));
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
        if self.read_only {
            text.push_str("\n只读委托。只回答用户所问。来源没有注明的附加信息可以说明缺失，不能猜测。用户明确要求的内容缺失时照常报告未完成。");
        }
        text
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Plan {
    pub confirm_args: serde_json::Value,
    pub tasks: Vec<Brief>,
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
        serde_json::from_str(s).map_err(|_| "没有得到完整的任务安排，请重新说一次。".into())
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
                || task.acceptance.is_empty()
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
                if !task.app.is_empty() && !task.app.eq_ignore_ascii_case(app) {
                    return Err("目标应用和原工作不一致，请确认要切到哪项工作。".into());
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
fn file_operations_need_a_current_user_quote() {
    let mut brief: Brief = serde_json::from_value(serde_json::json!({
        "id":"+1","app":"test","file_request":"保存到桌面","acceptance":["画图"]
    }))
    .unwrap();
    brief.ground_file_request(&["画好后保存到桌面".into()]);
    assert_eq!(brief.file_request, "保存到桌面");
    brief.ground_file_request(&["再加个图形".into()]);
    assert!(brief.file_request.is_empty());
    assert!(brief.render().contains("不要保存"));
}

#[test]
fn choosing_an_input_does_not_grant_file_output() {
    let mut brief: Brief = serde_json::from_value(serde_json::json!({
        "id":"+1","app":"Word","picker_request":"打开 Note.txt","acceptance":["选择 Note.txt"]
    }))
    .unwrap();
    brief.ground_file_request(&["打开 Note.txt".into()]);
    assert!(!brief.picker_request.is_empty());
    assert!(brief.file_request.is_empty());
    brief.ground_file_request(&["查看内容".into()]);
    assert!(brief.picker_request.is_empty());
}
