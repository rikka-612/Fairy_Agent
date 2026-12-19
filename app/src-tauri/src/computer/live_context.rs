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

pub(super) const AGENT: &str = r#"你是用户的实时桌面助手。对照原话、补充要求、已有回执和当前画面，找出尚未交付的结果。保留已完成部分，用户改口时调整冲突部分。
多步、跨应用任务开始时用 update_plan 写清最终交付目标和待办。取得素材、完成阶段或用户补充后及时更新，已核对的步骤标 done。可在同一次 run_steps 中更新清单并执行下一步，减少单独规划的往返。简单操作直接做。切换窗口不改变交付目标，已有素材可直接带去目标应用。
先看当前窗口提供的工具和参数。能直接交付时优先用对应工具，通用工具也可用。已有观察和读回核对可以直接作为证据。只补足缺少的信息，避免无关探查、重复查验、额外下载或打开文件。处理遮挡时核实具体窗口，不影响无关窗口。
选好下一步时，顺便想一想后面哪些动作已能确定。连续工具优先合成一次 run_steps，直到需要你判断的分支。只差上一步的返回值也能合批，例如路径参数可写 {"$ref":"1.path"}。界面动作优先用可重定位的控件。跨应用时可将 switch_app 放在批末，切换后自动观察并提供目标窗口的编辑、插入、导出等可用工具。保留已有素材和操作结果。根据每步回执从未完成处继续，按需记录计划、求助或询问用户。交付证据足够时用 finish 简短汇报，未完成的部分写入 incomplete。"#;

#[cfg(windows)]
pub(super) fn handoff(
    edits: &super::SharedEdits,
    visited: &std::collections::HashMap<String, super::WindowTarget>,
) -> String {
    let mut note = String::new();
    if let Ok(edits) = edits.lock() {
        if let Some((_, description)) = &edits.web_image {
            note.push_str(
                "会话已暂存网页图片，Word 或 PowerPoint 可直接 insert_picture(source=web)。",
            );
            note.push_str(description);
        }
        if edits.chart.is_some() {
            note.push_str("已有 Excel 图表，可用 insert_picture(source=chart)。");
        }
    }
    let mut names: Vec<_> = visited.keys().map(String::as_str).collect();
    names.sort_unstable();
    if !names.is_empty() {
        note.push_str(&format!(
            "可用 switch_app 返回曾访问的应用（{}）。",
            names.join("、")
        ));
    }
    note
}

pub(super) fn agent_tools(tools: &mut Vec<Value>) {
    tools.push(super::live_todo::tool());
    #[cfg(windows)]
    tools.push(json!({"type":"function","function":{
        "name":"new_presentation",
        "description":"从任何窗口直接新建 PowerPoint 演示文稿（PPT），自动启动、核对一页空白幻灯片并切换到草稿。作为本批最后一步。下一轮可编辑、插图或用 document_output 保存为 PPTX。已有演示稿用 switch_app。",
        "parameters":{"type":"object","properties":{}}
    }}));
    tools.push(json!({"type":"function","function":{
        "name":"request_advice","description":"向另一个模型咨询替代路径，返回建议。不会替你操作。",
        "parameters":{"type":"object","properties":{"obstacle":{"type":"string"}},"required":["obstacle"]}
    }}));
    tools.push(json!({"type":"function","function":{
        "name":"live_marks","description":"管理当前窗口屏幕标注。按 id 删除、固定或替换，也可清空或撤销。用 live_draw 添加。",
        "parameters":{"type":"object","properties":{"op":{"type":"string","enum":["remove","pin","clear","undo","replace"]},"id":{"type":"string"},"shape":crate::live::ink::tool()["function"]["parameters"]},"required":["op"]}
    }}));
    for tool in tools {
        let f = &mut tool["function"];
        let hint = match f["name"].as_str() {
            Some("clipboard_write") => {
                r#"写入后会读回核对。若输入来自前一步，放在同一次 run_steps 中，例如 files=[{"$ref":"1.path"}]。"#
            }
            #[cfg(windows)]
            Some("web_image") => {
                "插入文稿优先 action=stage，回执含实测宽高和透明底对比提示，素材随会话保留，不需要下载。需要本地文件时 download 返回的 path 可在同一次 run_steps 内交给后续工具。"
            }
            #[cfg(not(windows))]
            Some("web_image") => "下载返回的 path 可在同一次 run_steps 内交给后续工具。",
            Some("inspect_files") => {
                "单文件的 path 可供同一次 run_steps 的后续步骤使用。已有回执包含所需信息时可直接采用。"
            }
            #[cfg(windows)]
            Some("app_dictionary" | "run_command") => {
                "优先使用应用工具，切换应用后会自动发现文档工具。新建演示稿已有 new_presentation，通常无需探测安装或编写 COM 脚本。"
            }
            #[cfg(windows)]
            Some("switch_app") => {
                "可直接指定 PowerPoint、Word、Excel 等应用。激活文稿后会加载文档操作（如演示稿的 slide_action、insert_picture、document_output），可放在 run_steps 最后一步，沿用已获取的素材。"
            }
            #[cfg(not(windows))]
            Some("app_dictionary" | "run_command") => "其他应用的专用工具在 switch_app 之后出现。",
            #[cfg(not(windows))]
            Some("switch_app") => "也可以作为 run_steps 最后一步，沿用已获取的素材。",
            _ => "",
        };
        if !hint.is_empty() {
            let description = f["description"].as_str().unwrap_or_default();
            f["description"] = json!(format!("{description}{hint}"));
        }
        match f["name"].as_str() {
            Some("finish") => {
                f["description"] = json!("报告本轮结果，未完成时写明原因。");
                f["parameters"]["properties"]["incomplete"] = json!({"type":"string"});
            }
            Some("open_url") => {
                f["description"] = json!(
                    "在当前已观察的浏览器窗口新建标签打开 HTTP(S) 地址，随后重新观察。在其他软件中请先 switch_app 到浏览器。"
                )
            }
            _ => {}
        }
    }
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
