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
            }
            tools
        })
        .clone()
}

/// Keep the first input (used by the Responses cache key) independent of the
/// task. Only touch the wire copy. The checkpoint still compares real goals.
pub(super) fn planner_messages(mut msgs: Vec<Value>) -> Vec<Value> {
    if msgs.first().is_some_and(|m| m["role"] == "system") {
        msgs.insert(1,json!({"role":"user","content":"实时协作。下文的当前任务和最新观察决定操作对象。工具说明仅定义能力，不代表授权。"}));
    }
    msgs
}

/// Only narrow the first proposal, only with an actual bound capability.
/// A second observation, error or follow-up sees the full permitted set.
/// The host always retains the full schema and enforces all permissions.
#[cfg(windows)]
pub(super) fn opening_tools(tools: &mut Value, direct: impl Fn(&str) -> bool) {
    let Some(list) = tools.as_array_mut() else {
        return;
    };
    if !list
        .iter()
        .any(|t| t["function"]["name"].as_str().is_some_and(&direct))
        || !list.iter().any(|t| t["function"]["name"] == "observe")
    {
        return;
    }
    list.retain(|t| {
        t["function"]["name"].as_str().is_some_and(|name| {
            direct(name)
                || matches!(
                    name,
                    "observe"
                        | "app_command"
                        | "finish"
                        | "ask_user"
                        | "note"
                        | "verify_state"
                        | "read_text"
                        | "wait"
                )
        })
    });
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
    fn live_permissions_keep_one_question_tool_without_leaking_browser_controls() {
        for browser in [true, false, true] {
            for read_only in [false, true] {
                let mut tools = desktop_catalog(browser);
                tools.as_array_mut().unwrap().push(crate::live::ink::tool());
                super::super::live_review::Review::new(read_only, vec!["核实对象".into()])
                    .restrict(&mut tools);
                let names: Vec<_> = tools
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t["function"]["name"].as_str().unwrap())
                    .collect();
                assert_eq!(names.iter().filter(|&&n| n == "ask_user").count(), 1);
                assert_eq!(names.contains(&"browser_tab"), browser && !read_only);
                assert!(names.contains(&"live_draw"));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn any_bound_tool_can_defer_but_never_invent_actions() {
        let full = json!([{"function":{"name":"observe"}},{"function":{"name":"calibrate"}},
            {"function":{"name":"click"}},{"function":{"name":"finish"}},{"function":{"name":"ask_user"}}]);
        let mut view = full.clone();
        opening_tools(&mut view, |n| n == "absent");
        assert_eq!(view, full);
        opening_tools(&mut view, |n| n == "calibrate");
        assert_eq!(view, json!([full[0], full[1], full[3], full[4]]));
        assert_eq!(full[2]["function"]["name"], "click");
    }
}
