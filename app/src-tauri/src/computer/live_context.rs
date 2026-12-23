//! Live planning starts with stable, currently authorized capabilities. All
//! observations, arguments and user values remain per invocation.
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) const AGENT: &str = r#"按用户当前要求操作，私密内容不外传。
当前任务的清单列出各项要求和状态。done 对应实际完成的子项编号，unmet 是用户已同意不做的项。
画面可能变化。操作已投递不代表界面已改变。换窗后旧坐标、控件和图号失效，已取得的素材仍可引用。
只用界面和提供的结构化工具，禁止执行脚本或命令，也不要通过终端、地址栏等界面代为运行代码。
纯界面 run_steps 可边生成边执行，delivery_mode 和 interval_ms 写在 steps 前。"#;

pub(super) fn handoff(
    edits: &super::SharedEdits,
    visited: &std::collections::HashMap<String, super::WindowTarget>,
) -> (String, String) {
    // Screenshot IDs change on observation, independently of task progress.
    let (mut note, views) = edits.lock()
        .map(|e| (e.images.describe(), e.images.views.describe()))
        .unwrap_or_default();
    let mut names: Vec<_> = visited.keys().map(String::as_str).collect();
    names.sort_unstable();
    if !names.is_empty() {
        note.push_str(&format!(
            "本次用过的应用（{}），可按应用名或窗口标题切换。",
            names.join("、")
        ));
    }
    (note, views)
}

pub(super) fn script_tool(name: &str) -> bool {
    matches!(name, "run_command" | "run_script" | "app_dictionary")
        || crate::kit::usertools::is_user_tool(name)
}

fn preset(name: &str) -> bool {
    !crate::kit::SHARED.contains(&name)
        && !matches!(name, "live_marks" | "request_advice" | "report_missing_tool" | "verify_state")
}

// Keep the dispatcher complete: only the model's copy folds optional schemas.
pub(super) fn menu(tools: &mut Value, loaded: &HashSet<String>) -> Value {
    let Some(all) = tools.as_array_mut() else { return tools.clone() };
    let mut shown = Vec::new();
    let mut catalog = Vec::new();
    for tool in all.iter() {
        let f = &tool["function"];
        let name = f["name"].as_str().unwrap_or_default();
        if preset(name) || loaded.contains(name) {
            shown.push(tool.clone());
            continue;
        }
        let params = &f["parameters"];
        let args = params["properties"].as_object().into_iter().flat_map(|p| p.keys()).map(|key| {
            if params["required"].as_array().is_some_and(|r| r.iter().any(|k| k == key)) {
                key.clone()
            } else { format!("{key}?") }
        }).collect::<Vec<_>>();
        catalog.push(format!("{name}({})", args.join(",")));
    }
    if !catalog.is_empty() && let Some(batch) = shown.iter_mut().find(|t| t["function"]["name"] == "run_steps") {
        let desc = &mut batch["function"]["description"];
        *desc = json!(format!("{} 其他可用工具（? 表示可选参数）：{}。",
            desc.as_str().unwrap_or_default(), catalog.join("、")));
        let more = json!({"type":"function","function":{
            "name":crate::kit::MORE,
            "description":"按名称展开简表中的完整工具定义。",
            "parameters":{"type":"object","properties":{"names":{"type":"array","items":{"type":"string"}}},"required":["names"]}
        }});
        all.push(more.clone());
        shown.push(more);
    }
    Value::Array(shown)
}

pub(super) fn agent_tools(tools: &mut Vec<Value>) {
    tools.push(super::live_todo::tool());
    #[cfg(windows)]
    tools.push(json!({"type":"function","function":{
        "name":"new_presentation",
        "description":"从任何窗口直接新建 PowerPoint 演示文稿（PPT），自动启动、核对一页空白幻灯片并切换到草稿。",
        "parameters":{"type":"object","properties":{}}
    }}));
    #[cfg(windows)]
    tools.push(json!({"type":"function","function":{
        "name":"new_workbook",
        "description":"新建 Excel 工作簿，保留原窗口。",
        "parameters":{"type":"object","properties":{}}
    }}));
    tools.push(json!({"type":"function","function":{
        "name":"request_advice","description":"向另一个模型咨询替代路径，返回建议。不会替你操作。",
        "parameters":{"type":"object","properties":{"obstacle":{"type":"string"}},"required":["obstacle"]}
    }}));
    tools.push(crate::live::ink::tool());
    for tool in tools {
        let f = &mut tool["function"];
        match f["name"].as_str() {
            Some("run_steps") => {
                f["description"] = json!("按序执行并返回各步回执，失败即停。同文档沿用本轮 snapshot_id，换窗后旧快照失效。");
                f["parameters"]["properties"]["observe"]["description"] = json!("界面批次末步默认返回画面。include_accessibility_tree=true、query 或 since 可读取控件，include_screenshot=false 只读控件。");
                let steps = &mut f["parameters"]["properties"]["steps"];
                let ui = steps["description"].as_str().unwrap_or_default();
                steps["description"] = json!(format!(
                    r#"每步 {{"tool":"工具名","args":{{...}}}}。可用 {{"$ref":"1.path"}} 引用第一步返回的 path，跨窗口也可用。界面简写如下。{ui}"#
                ));
                f["parameters"]["properties"]["interval_ms"] = json!({"type":"integer","minimum":0,"description":"同窗界面动作间隔毫秒，含上步耗时，优先于 delay_ms。整批限时 65 秒。"});
                f["parameters"]["properties"]["responsive"] = json!({"type":"boolean","description":"true 为轻量推理，false 为常规推理，省略时沿用当前设置。"});
            }
            Some("web_image" | "image_asset") => {
                f["parameters"]["properties"]["reference"] = super::live_memory::reference_schema();
            }
            Some("note") => {
                f["description"] = json!("记录跨窗口保留的事实和来源。clear_references=true 解除对照图。");
                f["parameters"]["properties"]["clear_references"] = json!({"type":"boolean"});
                f["parameters"]["required"] = json!([]);
            }
            Some("read_text") => {
                f["parameters"]["required"] = json!([]);
                f["description"] = json!("读取当前窗口文字。已配对网页返回正文、标题、网址、链接和图片清单。");
            }
            Some("clipboard_write") => {
                f["description"] = json!("复制文字、图片或文件。选 text、image_path、files、html、rtf 之一，富文本可附纯文本。");
            }
            Some("verify_state") => f["description"] = json!("按条件检查窗口或控件，返回 satisfied、unsatisfied 或 unknown。"),
            Some("wait_for") => f["description"] = json!("等待文字出现、消失或窗口标题匹配，满足条件或超时即返回。"),
            Some("browser_tab") => f["description"] = json!("操作当前浏览器标签页和导航。select 选第 1 至 8 页，last 选末页。"),
            Some("file_dialog") => {
                f["description"] = json!("填写已弹出的文件选择、打开或保存对话框。path 传完整路径，保存时包含文件名。");
            }
            Some("ask_user") => f["description"] = json!("向用户提问，保留当前进度并等待答复。"),
            Some("report_missing_tool") => f["description"] = json!("记录缺少的能力。"),
            Some("finish") => {
                f["description"] = json!("汇报实际结果。done 可同时标记完成项，仍有 pending 时无法结束。");
                f["parameters"]["properties"]["done"] = super::live_todo::done_schema();
            }
            Some("open_url") => {
                f["parameters"]["properties"]["app_name"]["description"] =
                    json!("浏览器名称。在浏览器内可省略以使用当前浏览器，从其他应用打开时需指定。");
                f["description"] = json!(
                    "在 app_name 指定的浏览器新标签页打开 HTTP(S) 网址或搜索结果页。返回该浏览器上次使用的窗口或启动应用。"
                )
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn folded_tools_still_dispatch_and_expand_for_the_current_task() {
        use super::super::{DesktopMode, LiveCheckpoint, desktop_request, live_batch};
        use crate::llm::ToolCall;
        let tools = desktop_request("Chrome", "", DesktopMode::Live {shared:crate::kit::shared_builtins()}).1;
        let mut cp = LiveCheckpoint::default();
        let mut all = tools.clone();
        let menu = super::menu(&mut all, &cp.loaded_tools);
        let has = |list: &serde_json::Value, name: &str| list.as_array().unwrap().iter().any(|t| t["function"]["name"] == name);
        assert!(has(&menu, "click") && has(&menu, "web_image") && has(&menu, crate::kit::MORE));
        assert!(has(&menu, "update_plan"));
        assert!(!has(&menu, "qr_make"));
        let batch = menu.as_array().unwrap().iter().find(|t| t["function"]["name"] == "run_steps").unwrap();
        for name in crate::kit::SHARED {
            assert!(batch["function"]["description"].as_str().unwrap().contains(&format!("{name}(")));
        }
        let batch = ToolCall { name:"run_steps".into(), args:r#"{"steps":[{"qr_make":{"text":"abc"}}]}"#.into(), ..Default::default() };
        assert_eq!(live_batch::dispatch(&[batch], true)[0].call.name, "qr_make");
        assert!(has(&menu, "browser_tab"));
        cp.loaded_tools.insert("qr_make".into());
        assert!(has(&super::menu(&mut tools.clone(), &cp.loaded_tools), "qr_make"));
        cp.release_task();
        assert!(!has(&super::menu(&mut tools.clone(), &cp.loaded_tools), "qr_make"));
        assert!(cp.loaded_tools.is_empty());
    }

    #[test]
    fn live_agent_has_the_full_ui_toolbox() {
        for browser in [false, true] {
            let tools = super::super::desktop_request(if browser {"Chrome"} else {"Editor"}, "read",
                super::super::DesktopMode::Live {shared:crate::kit::shared_builtins()}).1;
            assert!(tools.as_array().unwrap().iter().any(|t| t["function"]["name"] == "update_plan"));
            for tool in tools.as_array().unwrap() {
                let params = &tool["function"]["parameters"];
                for key in params["required"].as_array().into_iter().flatten() {
                    assert!(params["properties"].get(key.as_str().unwrap()).is_some(), "{tool}");
                }
            }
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
                "live_marks",
            ] {
                assert!(names.contains(&name), "{name}");
            }
            assert_eq!(names.contains(&"browser_tab"), browser);
            let image = tools.as_array().unwrap().iter().find(|t| t["function"]["name"] == "web_image").unwrap();
            let props = &image["function"]["parameters"]["properties"];
            assert!(props["url"].is_object());
            assert_eq!(props["index"].is_object(), browser);
            assert!(props.get("image_ref").is_none());
        }
    }
}
