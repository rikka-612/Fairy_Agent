//! Live planning starts with stable, currently authorized capabilities. All
//! observations, arguments and user values remain per invocation.
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) const AGENT: &str = "私密内容不外传。投递成功不代表界面已改变。换窗后旧快照失效，素材编号仍有效。run_steps 的 click 支持名称、控件编号和截图像素坐标。按名称或坐标点击无需预读控件列表。";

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
        note.push_str(&format!("用过的应用：{}。", names.join("、")));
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
        if super::live_batch::ui_action(name) || matches!(name, "hover" | "wait") {
            continue;
        }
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
    if !catalog.is_empty() {
        let more = json!({"type":"function","function":{
            "name":crate::kit::MORE,
            "description":format!("按名称展开工具定义（? 为可选参数）：{}。", catalog.join("、")),
            "parameters":{"type":"object","properties":{"names":{"type":"array","items":{"type":"string"}}},"required":["names"]}
        }});
        all.push(more.clone());
        shown.push(more);
    }
    Value::Array(shown)
}

pub(super) fn agent_tools(tools: &mut Vec<Value>) {
    tools.retain(|tool| !matches!(
        tool["function"]["name"].as_str(),
        Some("note" | "paper_search" | "recent_files" | "send_to_phone" | "annotate_image" | "file_ops")
    ));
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
                f["description"] = json!("按序执行 1–64 个界面动作或工具，失败即停。可跨窗口和对话框。");
                let p = &mut f["parameters"]["properties"];
                p.as_object_mut().unwrap().remove("delay_ms");
                #[cfg(windows)]
                { p["delivery_mode"]["description"] = json!("默认 foreground，background 不抢焦点。"); }
                p["steps"]["description"] = json!("每步的参数与 tool 同级。流式执行使用 steps 前的参数。");
                let scroll = &crate::live::realtime::scroll()["function"]["parameters"]["properties"];
                p["steps"]["items"]["properties"] = json!({
                    "direction":scroll["direction"], "amount":scroll["amount"],
                    "tool":{"type":"string","description":concat!(
                        "click(name 或 ref_id 或 x,y, button?, count?)、set_value(name 或 ref_id, value)、",
                        "type_text(text, replace?, press_enter?)、hotkey(key, modifiers? 数组, repeat?)、",
                        "hover(x,y)、scroll(delta_y, delta_x?, x?, y?) 或 scroll(direction, amount?)、drag(points)、wait(ms) 或当前工具名。",
                        "click(name) 匹配控件或截图中的 OCR 文字，可带 role。click(ref_id) 使用当前快照的控件编号。click(x,y) 直接使用完整截图的像素坐标，无需匹配名称。",
                        "drag 的 points 为 [[x,y],…]，首点按下，末点松开，多点需前台。画笔沿轨迹绘制。按外接框绘制的形状以首尾两点为对角，重合时大小为零。拖选框或手柄可移动或缩放已有对象。",
                        "button 取 left/right/middle，mod 对应 Ctrl/Cmd，delta_y 正数向下，wait 为 100–5000 毫秒。",
                        r#"{"$ref":"1.path"} 引用第一步返回的 path。"#
                    )}
                });
                p["steps"]["items"]["properties"]["hold_ms"] = super::hold_ms_schema();
                #[cfg(windows)]
                { p["steps"]["items"]["properties"]["modifiers"] = crate::live::realtime::click_modifiers_schema(); }
                p["observe"]["description"] = json!("批次结束后的窗口观察，参数同 observe。");
                p["interval_ms"] = json!({"type":"integer","minimum":0,"description":"同窗动作间隔毫秒，含动作耗时。整批限时 65 秒。"});
                p["responsive"] = super::live_input::responsive_schema();
            }
            Some("find_text") => f["description"] = json!("识别当前截图中的文字，返回每行文字、中心和边界框，单位为截图像素。"),
            Some("zoom") => {
                f["description"] = json!("按完整截图像素放大矩形区域 (x,y,w,h)。");
                for axis in ["w", "h"] {
                    f["parameters"]["properties"][axis] = json!({"type":"number"});
                }
            }
            Some("get_image_from_web" | "get_image_from_computer") => {
                if f["name"] == "get_image_from_computer" {
                    f["parameters"]["properties"]["region"]["description"] =
                        json!("裁剪区域。window 用完整截图像素，其他来源按原图 0..1000 归一化。");
                }
                f["description"] = json!(format!("{} 填写 show_in_later_steps_as 可在切换窗口后继续看到这张图。", f["description"].as_str().unwrap()));
                f["parameters"]["properties"]["show_in_later_steps_as"] = super::live_memory::reference_schema();
            }
            Some("read_text") => {
                f["parameters"]["required"] = json!([]);
                f["description"] = json!("读取当前窗口文字。已配对网页返回正文、标题、网址、链接和图片清单。");
            }
            Some("clipboard_write") => {
                f["description"] = json!("复制文字、图片或文件。选 text、image_path、files、html、rtf 之一，富文本可附纯文本。");
            }
            Some("verify_state") => f["description"] = json!("按条件检查窗口或控件，返回 satisfied、unsatisfied 或 unknown。"),
            Some("wait_for") => f["description"] = json!("等待文字 text 或窗口标题 window_title 出现或消失。"),
            Some("browser_tab") => f["description"] = json!("操作当前浏览器标签页和导航。select 选第 1 至 8 页，last 选末页。"),
            Some("file_undo") => f["description"] = json!("撤销 Fairy 记录的最近一批文件操作，包括压缩或解压。"),
            Some("file_dialog") => {
                f["description"] = json!("填写已弹出的文件选择、打开或保存对话框。path 传完整路径，保存时包含文件名。");
            }
            Some("ask_user") => f["description"] = json!("向用户提问，保留当前进度并等待答复。"),
            Some("report_missing_tool") => f["description"] = json!("记录缺少的能力。"),
            Some("finish") => f["description"] = json!("结束当前任务，汇报实际结果。"),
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
        let (messages, tools) = desktop_request("Chrome", "", DesktopMode::Live {shared:crate::kit::shared_builtins()});
        let prompt = messages[0]["content"].as_str().unwrap();
        assert!(prompt.contains("截图像素坐标") && prompt.contains("无需预读控件列表"));
        let mut cp = LiveCheckpoint::default();
        let mut all = tools.clone();
        let menu = super::menu(&mut all, &cp.loaded_tools);
        let has = |list: &serde_json::Value, name: &str| list.as_array().unwrap().iter().any(|t| t["function"]["name"] == name);
        assert!(has(&menu, "observe") && has(&menu, "get_image_from_web") && has(&menu, crate::kit::MORE));
        assert!(!has(&all, "update_plan"));
        assert!(!has(&menu, "qr_make"));
        let tool = |name: &str| menu.as_array().unwrap().iter().find(|t| t["function"]["name"] == name).unwrap();
        for name in ["get_image_from_web", "get_image_from_computer"] {
            let schema = &tool(name)["function"];
            let props = &schema["parameters"]["properties"];
            assert_eq!(props["show_in_later_steps_as"]["type"], "string");
            assert!(props.get("reference").is_none());
            assert!(schema["description"].as_str().unwrap().contains("show_in_later_steps_as"));
        }
        assert!(tool("find_text")["function"]["description"].as_str().unwrap().contains("截图像素"));
        let batch = &tool("run_steps")["function"];
        let props = &batch["parameters"]["properties"];
        assert!(props.get("delay_ms").is_none() && props.get("interval_ms").is_some());
        assert!(!batch.to_string().contains("wait_for"));
        for name in ["click", "ax_press", "ax_set_value", "send_hotkey", "type_text", "hover", "scroll", "drag", "wait"] {
            assert!(has(&all, name) && !has(&menu, name), "{name}");
        }
        let actions = props["steps"]["items"]["properties"]["tool"]["description"].as_str().unwrap();
        assert!(props["steps"]["items"]["properties"].get("args").is_none());
        assert_eq!(props["steps"]["items"]["properties"]["amount"]["type"], "integer");
        assert!(actions.contains("scroll(direction, amount?)"));
        assert!(actions.contains("drag(points)"));
        for term in ["click(name)", "OCR", "click(ref_id)", "click(x,y)", "完整截图的像素坐标"] {
            assert!(actions.contains(term), "{term}");
        }
        for name in ["click", "set_value", "hotkey", "type_text", "hover", "scroll", "drag", "wait"] {
            assert!(!has(&menu, name) && actions.contains(&format!("{name}(")), "{name}");
        }
        let catalog = tool(crate::kit::MORE)["function"]["description"].as_str().unwrap();
        for name in crate::kit::SHARED {
            assert_eq!(catalog.contains(&format!("{name}(")), has(&all, name), "{name}");
        }
        let batch = ToolCall { name:"run_steps".into(), args:r#"{"steps":[{"qr_make":{"text":"abc"}}]}"#.into(), ..Default::default() };
        assert_eq!(live_batch::dispatch(&[batch], true)[0].call.name, "qr_make");
        assert!(has(&menu, "browser_tab"));
        cp.loaded_tools.insert("qr_make".into());
        assert!(has(&super::menu(&mut tools.clone(), &cp.loaded_tools), "qr_make"));
        cp = LiveCheckpoint::default();
        assert!(!has(&super::menu(&mut tools.clone(), &cp.loaded_tools), "qr_make"));
        assert!(cp.loaded_tools.is_empty());
    }

    #[test]
    fn live_agent_has_the_full_ui_toolbox() {
        for browser in [false, true] {
            let tools = super::super::desktop_request(if browser {"Chrome"} else {"Editor"}, "read",
                super::super::DesktopMode::Live {shared:crate::kit::shared_builtins()}).1;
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
            let image = tools.as_array().unwrap().iter().find(|t| t["function"]["name"] == "get_image_from_web").unwrap();
            let props = &image["function"]["parameters"]["properties"];
            assert!(props["url"].is_object());
            assert_eq!(props["index"].is_object(), browser);
            assert!(props.get("image_ref").is_none());
        }
    }
}
