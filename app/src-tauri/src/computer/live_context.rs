//! Live planning starts with stable, currently authorized capabilities. All
//! observations, arguments and user values remain per invocation.
use serde_json::{Value, json};
use std::sync::OnceLock;

pub(super) fn desktop_catalog(browser: bool) -> Value {
    static APP: OnceLock<Value> = OnceLock::new();
    static BROWSER: OnceLock<Value> = OnceLock::new();
    let catalog = if browser { &BROWSER } else { &APP };
    catalog
        .get_or_init(|| {
            let mut tools = super::desktop_tool_list(browser, Vec::new());
            if let Some(list) = tools.as_array_mut() {
                super::live_window::tools(list);
                if let Some(tool) = list
                    .iter_mut()
                    .find(|tool| tool["function"]["name"] == "finish")
                {
                    tool["function"]["description"] = json!("结束本轮并汇报实际结果。");
                    tool["function"]["parameters"]["properties"]["incomplete"] =
                        json!({"type":"string","description":"未完成时说明未完成的部分。"});
                }
            }
            tools
        })
        .clone()
}

/// Keep the first input (used by the Responses cache key) independent of the
/// task. Only touch the wire copy. The checkpoint still compares real goals.
pub(super) fn planner_messages(mut msgs: Vec<Value>) -> Vec<Value> {
    if msgs.first().is_some_and(|m| m["role"] == "system") {
        msgs.insert(
            1,
            json!({"role":"user","content":"实时协作。依据当前任务和最新观察执行。"}),
        );
    }
    msgs
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_prefix_does_not_replace_or_reorder_dynamic_state() {
        let input = |goal: &str| {
            vec![
                json!({"role":"system","content":"fixed"}),
                json!({"role":"user","content":goal}),
                json!({"role":"tool","content":"fresh"}),
            ]
        };
        let one = planner_messages(input("原任务"));
        let two = planner_messages(input("新任务"));
        assert_eq!(one[..2], two[..2]);
        assert_eq!(two[2..], input("新任务")[1..]);
        assert!(!two[1].to_string().contains("原任务"));
    }
    #[test]
    fn cached_catalog_is_copied_before_scope_mutation() {
        let mut a = desktop_catalog(false);
        assert!(
            a.as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "observe")
        );
        a.as_array_mut().unwrap().clear();
        assert!(!desktop_catalog(false).as_array().unwrap().is_empty());
    }
    #[test]
    fn live_agent_has_the_full_ui_toolbox() {
        for browser in [false, true] {
            let tools = desktop_catalog(browser);
            let names: Vec<_> = tools
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str())
                .collect();
            for name in [
                "observe",
                "click",
                "ax_press",
                "type_text",
                "send_hotkey",
                "run_steps",
                "ask_user",
                "switch_app",
                "list_windows",
                "list_apps",
            ] {
                assert!(names.contains(&name), "{name}");
            }
            assert_eq!(names.contains(&"browser_tab"), browser);
            assert_eq!(names.contains(&"web_image"), browser);
        }
    }
}
