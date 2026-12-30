//! Live planning starts with stable, currently authorized capabilities. All
//! observations, arguments and user values remain per invocation.
use serde_json::{Value, json};

pub(super) const AGENT: &str = "私密内容不外传。投递成功不代表界面已改变。换窗后旧快照失效，素材编号仍有效。点击支持名称、控件编号和完整截图像素坐标。按名称或坐标点击无需预读控件列表。\
对于已经确定的后续步骤，可以在同一轮连续生成多个工具调用，不用逐个等待执行结果。框架会在你生成后续调用的同时执行前面的调用。\
完整调用按输出顺序执行，失败后停止，回执在下一轮可见。参数中的 {\"$ref\":\"1.path\"} 引用同轮第一个调用返回的 path。";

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

// The executor sees screenshot pixels and window-bound actions. The shared
// desktop driver still accepts a steps array in its own coordinate space.
fn input_tools() -> Vec<Value> {
    let point = json!({"x":{"type":"number"},"y":{"type":"number"}});
    let mut target = json!({
        "name":{"type":"string","description":"控件名称或截图中的 OCR 文字"},
        "role":{"type":"string","description":"控件角色"},
        "ref_id":{"type":"integer","description":"当前快照的控件编号"}
    });
    let mut tools = Vec::new();
    let mut action = |name: &str, description: &str, mut props: Value, required: &[&str]| {
        props["delivery_mode"] = json!({"type":"string","enum":["foreground","background"],
            "description":if cfg!(windows) { "默认 foreground。" } else { "默认 background。" }});
        props["foreground_fallback"] = json!({"type":"boolean","description":"后台不支持时可回退前台。"});
        props["interval_ms"] = json!({"type":"integer","minimum":0,"description":"与上一次同窗输入的间隔毫秒，含动作耗时。同窗连续输入限时 65 秒。"});
        props["observe"] = json!({"type":"object","description":"本轮最后一个动作后的窗口观察，参数同 observe。","properties":{
            "include_screenshot":{"type":"boolean"},"include_accessibility_tree":{"type":"boolean"},
            "query":{"type":"string"},"since":{"type":"string"}
        }});
        props["responsive"] = super::live_input::responsive_schema();
        tools.push(json!({"type":"function","function":{"name":name,"description":description,
            "parameters":{"type":"object","properties":props,"required":required}}}));
    };

    let mut click = target.clone();
    click["x"] = point["x"].clone();
    click["y"] = point["y"].clone();
    click["hold_ms"] = super::hold_ms_schema();
    if cfg!(windows) {
        click["modifiers"] = crate::live::realtime::click_modifiers_schema();
    }
    for (name, label) in [("click","点击"), ("double_click","左键双击"), ("right_click","右键单击")] {
        let mut params = click.clone();
        if name == "click" {
            params["button"] = json!({"type":"string","enum":["left","right","middle"],"description":"默认 left"});
            params["count"] = json!({"type":"integer","description":"点击次数，默认 1"});
        }
        action(name, &format!("{label}。按 name、ref_id 或完整截图像素坐标 x、y 定位。"), params, &[]);
    }
    target["name"] = json!({"type":"string","description":"控件名称"});
    target["value"] = json!({"type":"string"});
    action("set_value", "按 name 或 ref_id 设置控件的值。", target, &["value"]);
    action("type_text", "向当前焦点输入文本。", json!({
        "text":{"type":"string"},"replace":{"type":"boolean","description":"输入前全选"},
        "press_enter":{"type":"boolean","description":"输入后按回车"}
    }), &["text"]);
    let key = json!({
        "key":{"type":"string"},"modifiers":{"type":"array","items":{"type":"string"},"description":"mod 对应 Ctrl/Cmd。"},
        "hold_ms":super::hold_ms_schema()
    });
    action("press_key", "按下并松开按键。", key.clone(), &["key"]);
    let mut hotkey = key;
    hotkey["repeat"] = json!({"type":"integer","minimum":1,"description":"连按次数"});
    action("hotkey", "发送快捷键或连续按键。", hotkey, &["key"]);
    let mut scroll = crate::live::realtime::scroll()["function"]["parameters"]["properties"].take();
    scroll["delta_y"] = json!({"type":"integer","description":"正数向下，负数向上。"});
    scroll["delta_x"] = json!({"type":"integer"});
    scroll["x"] = point["x"].clone();
    scroll["y"] = point["y"].clone();
    action("scroll", "按 direction 和 amount 或 delta_y、delta_x 滚动。x、y 是完整截图像素坐标。", scroll, &[]);
    action("drag", "沿完整截图像素坐标轨迹拖拽。首点按下，末点松开，多点需要前台。", json!({
        "points":{"type":"array","items":{"type":"array","items":{"type":"number"}},"description":"按顺序排列的 [x,y] 坐标对。"},
        "hold_ms":super::hold_ms_schema()
    }), &["points"]);
    action("move_cursor", "将光标移动到完整截图像素坐标 x、y。", point, &["x","y"]);
    tools
}

pub(super) fn agent_tools(tools: &mut Vec<Value>) {
    tools.retain(|tool| !matches!(
        tool["function"]["name"].as_str(),
        Some("run_steps" | "click" | "ax_press" | "ax_set_value" | "send_hotkey" | "type_text" | "scroll" | "drag"
            | "note" | "paper_search" | "recent_files" | "send_to_phone" | "annotate_image" | "file_ops"
            | "list_apps" | "browser_tab" | "quit_app" | "report_missing_tool" | "verify_state")
    ));
    tools.extend(input_tools());
    tools.push(crate::live::ink::tool());
    for tool in tools {
        let f = &mut tool["function"];
        match f["name"].as_str() {
            Some("hover") => {
                f["description"] = json!("在完整截图像素坐标 x、y 悬停，使用前台输入。");
                f["parameters"]["required"] = json!(["x", "y"]);
            }
            Some("wait") => {
                f["parameters"]["properties"]["responsive"] = super::live_input::responsive_schema();
                f["parameters"]["properties"]["observe"] = json!({"type":"object","description":"本轮最后一次等待后的窗口观察，参数同 observe。"});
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
            Some("wait_for") => f["description"] = json!("等待文字 text 或窗口标题 window_title 出现或消失。"),
            Some("file_undo") => f["description"] = json!("撤销 Fairy 记录的最近一批文件操作，包括压缩或解压。"),
            Some("file_dialog") => {
                f["description"] = json!("填写已弹出的文件选择、打开或保存对话框。path 传完整路径，保存时包含文件名。");
            }
            Some("ask_user") => f["description"] = json!("向用户提问，保留当前进度并等待答复。"),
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
    fn live_actions_and_shared_tools_are_available_by_name() {
        use super::super::{DesktopMode, desktop_request};
        let (messages, tools) = desktop_request("Chrome", "", DesktopMode::Live {shared:crate::kit::shared_builtins()});
        let prompt = messages[0]["content"].as_str().unwrap();
        assert!(prompt.contains("截图像素坐标") && prompt.contains("无需预读控件列表"));
        assert!(!prompt.contains("run_steps"));
        let menu = tools.as_array().unwrap();
        let tool = |name: &str| &menu.iter().find(|t| t["function"]["name"] == name).unwrap()["function"];
        for name in ["get_image_from_web", "get_image_from_computer"] {
            let schema = tool(name);
            let props = &schema["parameters"]["properties"];
            assert_eq!(props["show_in_later_steps_as"]["type"], "string");
            assert!(props.get("reference").is_none());
            assert!(schema["description"].as_str().unwrap().contains("show_in_later_steps_as"));
        }
        assert!(tool("find_text")["description"].as_str().unwrap().contains("截图像素"));
        for name in ["click", "right_click", "double_click"] {
            let f = tool(name);
            let props = &f["parameters"]["properties"];
            assert_eq!(f["parameters"]["required"], serde_json::json!([]));
            for key in ["x","y","name","role","ref_id","hold_ms","delivery_mode","interval_ms","responsive","observe"] {
                assert!(props[key].is_object(), "{name} {key}");
            }
            assert!(f["description"].as_str().unwrap().contains("像素"));
        }
        assert!(tool("right_click")["description"].as_str().unwrap().contains("右键"));
        assert_eq!(tool("scroll")["parameters"]["properties"]["amount"]["type"], "integer");
        assert_eq!(tool("drag")["parameters"]["properties"]["points"]["items"]["type"], "array");
        assert!(tool("qr_make")["parameters"].is_object() && tool("read_file")["parameters"].is_object());
    }

    #[test]
    fn live_agent_keeps_ui_actions_and_omits_removed_tools() {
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
                "double_click", "right_click", "type_text", "hotkey", "press_key", "set_value",
                "scroll", "drag", "hover", "move_cursor", "wait",
                "ask_user",
                "switch_app",
                "list_windows",
                "finish",
                "live_marks",
            ] {
                assert!(names.contains(&name), "{name}");
            }
            for name in [
                "run_steps", crate::kit::MORE, "ax_press", "ax_set_value", "send_hotkey", "run_script", "run_command",
                "list_apps", "browser_tab", "app_command", "quit_app", "new_presentation",
                "new_workbook", "dialog_button", "report_missing_tool", "request_advice", "verify_state",
            ] {
                assert!(!names.contains(&name), "{name}");
            }
            assert_eq!(names.len(), names.iter().collect::<std::collections::HashSet<_>>().len());
            let menu = tools.to_string();
            for name in ["insert_picture", "slide_draw", "office_save", "canvas_update", "sheet_update",
                         "word_patch", "folder_organize", "form_fill", "editor_patch", "request_advice",
                         "report_missing_tool", "verify_state", "browser_tab", "run_steps", "more_tools"] {
                assert!(!menu.contains(name), "{name}");
            }
            let image = tools.as_array().unwrap().iter().find(|t| t["function"]["name"] == "get_image_from_web").unwrap();
            let props = &image["function"]["parameters"]["properties"];
            assert!(props["url"].is_object());
            assert_eq!(props["index"].is_object(), browser);
            assert!(props.get("image_ref").is_none());
        }
    }
}
