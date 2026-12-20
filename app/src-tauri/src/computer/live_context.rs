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
先决定有哪些可以立即做的动作。用 run_steps 一次提交已确定的连续操作，直到有真正需要判断的结果。换窗后的文档工具可预先写入步骤，即使它还未在当前窗口展开。参数引用如 {"$ref":"1.path"}。换窗、新建文稿后自动观察并加载目标工具。已知目标和参数就把换窗前后的工具写在同一批，用原步骤编号跨窗引用素材。若已在目标文稿并有配对网页的 image_ref，可在当前窗口直接用 web_image，接原生文稿工具完成插入和保存。新窗口省略 snapshot_id，不沿用旧坐标、控件和图片清单序号。需要看新页面才能选择时才分批。
把核对放进动作本身。原生工具回读的值、文件落盘核对、剪贴板像素比对可直接采信。可见的布局、遮挡和弹窗看随批次返回的最新窗口图。截图不能证明文件已保存、剪贴板内容或精确尺寸。驱动仅报告已发送时看实际效果。只有仍缺事实或证据矛盾时再针对性读取，避免另外写脚本、切窗、重开或点击来证明同一件事。
多步任务将目标和待办随 run_steps 的 plan 参数提交，或在同轮并列调用 update_plan 和动作。改口时修订冲突项，保留其他要求，已核对的成果才标 done。预计本批能完成整个任务，优先在 run_steps 顶层附 on_success={"summary":"简短结果","all_done":true}。这表示本批成功就能满足全部要求，包括同批写入的计划。复制、提取或保存单步也可附带。系统只在成功回读后采用。结果必须看过才知道时再用 finish。避免只更新清单而让用户等下一轮、反复观察或额外写脚本核对已知结果。
优先选能直接交付的应用工具。网页取图交给其他应用时，已知图片、文稿和位置就把取图、换窗、插图和保存合成一批。复制图片时 web_image(action=copy) 与 image_asset(copy=true) 都会回读全部像素，通常无需再读剪贴板。用 image_asset 直接读取本地图片或按页提取文档内嵌原图，可一次完成复制或另存并回读，无需打开来源文档。其他应用按需要传剪贴板图片、富文本、文件列表或保存路径。优先使用原始素材，截取画面时说明是截图。处理弹窗时核对具体窗口，保留无关窗口。"#;

pub(super) fn handoff(
    edits: &super::SharedEdits,
    visited: &std::collections::HashMap<String, super::WindowTarget>,
) -> String {
    let mut note = String::new();
    if let Ok(edits) = edits.lock() {
        note.push_str(&edits.images.describe());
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
    let todo = super::live_todo::tool();
    let plan = todo["function"]["parameters"].clone();
    tools.push(todo);
    #[cfg(windows)]
    tools.push(json!({"type":"function","function":{
        "name":"new_presentation",
        "description":"从任何窗口直接新建 PowerPoint 演示文稿（PPT），自动启动、核对一页空白幻灯片并切换到草稿。可在同批接 document_output(mode=save_as,stem=不含后缀的名称,location=desktop) 首存 PPTX，省略 snapshot_id。已有演示稿用 switch_app。",
        "parameters":{"type":"object","properties":{}}
    }}));
    #[cfg(windows)]
    tools.push(json!({"type":"function","function":{
        "name":"new_workbook",
        "description":"新建 Excel 工作簿，保留原窗口。同批可续用 sheet_update(values 为 A1 地址到值的映射)、sheet_format(range,action,size,color,unit)，action 支持 row_height 磅、column_width 可传 unit=cm、fill 使用 color。首存 XLSX 用 document_output(mode=save_as,stem=无后缀文件名,location=desktop 等)，保存后保持打开并展示。",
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
        if matches!(f["name"].as_str(), Some("run_steps" | "finish")) {
            f["parameters"]["properties"]["plan"] = plan.clone();
            f["parameters"]["properties"]["plan"]["description"] =
                json!("可选。根据已有回执更新清单，不计入步骤编号。");
        }
        let hint = match f["name"].as_str() {
            Some("read_text") => {
                "返回的正文可用本批的 $ref 引用 text，已配对网页还提供 title 和 url，复制时可连用 clipboard_write。"
            }
            Some("clipboard_write") => {
                r#"写入后会读回核对。若输入来自前一步，放在同一次 run_steps 中，例如 files=[{"$ref":"1.path"}]。"#
            }
            #[cfg(windows)]
            Some("web_image") => {
                f["parameters"]["properties"]["image_ref"]=json!({"type":"string","description":"扩展预读清单中的稳定引用，与 index 和 url 三选一。"});
                "插入文稿优先 action=stage，回执含实测宽高和透明底对比提示，素材随会话保留，不需要下载。需要本地文件时 download 返回的 path 可在同一次 run_steps 内交给后续工具。"
            }
            #[cfg(not(windows))]
            Some("web_image") => "下载返回的 path 可在同一次 run_steps 内交给后续工具。",
            Some("inspect_files") => {
                "单文件的 path 可供同一次 run_steps 的后续步骤使用。已有回执包含所需信息时可直接采用。"
            }
            #[cfg(windows)]
            Some("app_dictionary" | "run_command") => {
                "新建文稿用 new_presentation 或 new_workbook，展示已有文件可直接 open_file 指定 app_name。应用工具已绑定目标窗口，脚本的全局活动文档可能指向其他实例，优先采用目标窗口回执。保留用户其他窗口、进程及未保存内容。"
            }
            #[cfg(windows)]
            Some("switch_app") => {
                "可直接指定 PowerPoint、Word、Excel 等应用。同一浏览器有多个窗口时，已知站点或文档标题片段可直接传 title，按标题选择。激活文稿后会加载文档操作（如演示稿的 slide_action、insert_picture、document_output），已知参数可在同批接目标工具。"
            }
            #[cfg(not(windows))]
            Some("app_dictionary" | "run_command") => "其他应用的专用工具在 switch_app 之后出现。",
            #[cfg(not(windows))]
            Some("switch_app") => "可在 run_steps 同批继续调用目标工具。",
            _ => "",
        };
        if !hint.is_empty() {
            let description = f["description"].as_str().unwrap_or_default();
            f["description"] = json!(format!("{description}{hint}"));
        }
        match f["name"].as_str() {
            Some("finish") => {
                f["description"] =
                    json!("报告本轮结果，未完成时写明原因，最终进度可在 plan 中一起更新。");
                f["parameters"]["properties"]["incomplete"] = json!({"type":"string"});
            }
            Some("open_url") => {
                f["description"] = json!(
                    "在当前已观察的浏览器窗口新建标签打开 HTTP(S) 地址，返回的页面信息足够时可直接使用。其他软件中请先 switch_app 到浏览器。"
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
