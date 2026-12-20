//! Two independent, opt-in Live presentation experiments. The complete, current
//! catalog remains the dispatcher's source of truth, including inside batches.
use super::live_recommend;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Presentation {
    demand: bool,
    compact: bool,
    visual: bool,
    expanded: BTreeSet<String>,
}

fn name(t: &Value) -> &str {
    t["function"]["name"].as_str().unwrap_or_default()
}

fn core(t: &Value) -> bool {
    matches!(
        name(t),
        "run_steps"
            | "observe"
            | "read_text"
            | "switch_app"
            | "clipboard_read"
            | "clipboard_write"
            | "inspect_files"
            | "ask_user"
            | "finish"
            | "discover"
    )
}

impl Presentation {
    pub fn configured() -> Self {
        Self {
            demand: std::env::var("FAIRY_LIVE_VISION").as_deref() == Ok("on-demand"),
            compact: std::env::var("FAIRY_LIVE_TOOLS").as_deref() == Ok("compact"),
            ..Self::default()
        }
    }

    pub fn automatic_image(&self) -> bool {
        !self.demand || self.visual
    }

    pub fn choose(&mut self, args: &Value) {
        if self.demand {
            match args["attention"]["view"].as_str() {
                Some("visual") => self.visual = true,
                Some("auto" | "full") => self.visual = false,
                _ => {}
            }
        }
    }

    pub fn add(&self, tools: &mut Vec<Value>) {
        if self.compact {
            tools.push(json!({"type":"function","function":{
                "name":"discover","description":"按需要查找并展开本轮任务可用的专业工具（含应用、浏览器、文件、命令和脚本）。query 可用自然语言或工具名，留空展开全部。切到目标窗口后可发现该窗口专有工具。",
                "parameters":{"type":"object","properties":{"query":{"type":"string"}}}
            }}));
        }
    }

    pub fn discover(&mut self, tools: &Value, query: &str) -> (bool, String) {
        let mut candidates = Value::Array(
            tools
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| !core(t))
                .cloned()
                .collect(),
        );
        let query = query.trim();
        let (hits, _) = live_recommend::suggest(&mut candidates, query, "", &Default::default());
        let names: Vec<_> = candidates
            .as_array()
            .unwrap()
            .iter()
            .map(name)
            .filter(|n| query.is_empty() || query.contains(n) || hits.iter().any(|h| h == n))
            .collect();
        if names.is_empty() {
            return (
                true,
                "当前窗口没有匹配项。可用空查询展开全部，或换到需要的窗口再查。".into(),
            );
        }
        self.expanded.extend(names.iter().map(|s| s.to_string()));
        (
            true,
            format!("已展开 {}，参数见工具列表。", names.join("、")),
        )
    }

    // Apply before ranking so hints, descriptions and token accounting refer
    // to the same catalog. Expanded names never resurrect stale definitions.
    pub fn project(&self, tools: &mut Value, input: &mut [Value]) {
        if !self.demand && !self.compact {
            return;
        }
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        if self.compact {
            list.retain(|t| core(t) || self.expanded.contains(name(t)));
        }
        for t in list {
            let f = &mut t["function"];
            if f["name"] == "run_steps" {
                if self.compact {
                    f["description"] = json!(r#"合批执行已知的界面动作或工具，按序返回回执。步骤可写为 {"tool":"工具名","args":{...}}，参数可用 $ref 引用先前结果。"#);
                }
                if self.demand {
                    f["parameters"]["properties"]["observe"]["description"] =
                        json!("默认仅返回控件变化。需要批末截图时设 include_screenshot=true。");
                }
            }
        }
        if let Some(system) = input.first_mut().filter(|m| m["role"] == "system") {
            let mut guide = system["content"].as_str().unwrap_or_default().to_owned();
            if self.compact {
                guide.push_str("\n当前展示常用工具。需要其他能力用 discover，已有工具可直接操作。");
            }
            if self.demand {
                guide.push_str("\n自动观察默认仅文字。需要画面时可直接 observe(include_screenshot=true)，或在 run_steps.observe 请求。attention.view=visual 持续带图，auto 恢复按需。");
            }
            system["content"] = json!(guide);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_projects_only_current_definitions() {
        let mut p = Presentation {
            compact: true,
            ..Default::default()
        };
        let original = json!([{"function":{"name":"run_steps"}},{"function":{"name":"plot_series"}},{"function":{"name":"trim_audio"}}]);
        let mut projected = original.clone();
        p.project(&mut projected, &mut []);
        assert_eq!(projected.as_array().unwrap().len(), 1);
        p.discover(&original, "plot_series");
        let mut current = original.clone();
        p.project(&mut current, &mut []);
        assert_eq!(current.as_array().unwrap().len(), 2);
        let mut other = json!([original[2]]);
        p.project(&mut other, &mut []);
        assert_eq!(other, json!([]));
        p.discover(&original, "");
        let mut all = original.clone();
        p.project(&mut all, &mut []);
        assert_eq!(all.as_array().unwrap().len(), 3);
        assert!(p.automatic_image());
    }
    #[test]
    fn visual_feedback_is_a_reversible_choice() {
        let mut p = Presentation {
            demand: true,
            ..Default::default()
        };
        assert!(!p.automatic_image());
        p.choose(&json!({"attention":{"view":"visual"}}));
        p.choose(&json!({}));
        assert!(p.automatic_image());
        p.choose(&json!({"attention":{"view":"auto"}}));
        assert!(!p.automatic_image());
    }
}
