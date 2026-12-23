//! Expand a Live run_steps tool sequence into the normal dispatcher.
//! Each window segment has a single reply in execution order.
use crate::llm::ToolCall;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) struct Step {
    pub index: usize,
    pub call: Box<ToolCall>,
    pub parent: Arc<ToolCall>,
    pub number: usize,
    pub total: usize,
    error: Option<String>,
}

pub(super) fn controls(options: &Value) -> bool {
    options["include_accessibility_tree"].as_bool()
        .or_else(|| options["include_controls"].as_bool())
        .unwrap_or(options["query"].is_string() || options["since"].is_string() || options["include_screenshot"] == false)
}

impl Step {
    // Read once, after the last input or wait, on the resulting window.
    pub fn readback(&self, args: &mut Value) -> Option<Value> {
        let requested = match self.call.name.as_str() {
            "wait" => self.parent.json().get("observe").cloned(),
            "run_steps" if self.number > 0 => args.as_object_mut()?.insert("observe".into(), json!(false)),
            _ => return None,
        };
        match requested {
            Some(Value::Bool(false) | Value::Null) => None,
            Some(options @ Value::Object(_)) => Some(options),
            _ => Some(json!({})),
        }
    }

    pub fn args(&self, outputs: &[Value]) -> Result<Value, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut args = self.call.json();
        // Some providers fill every unused variant of an optional union.
        if let Some(fields) = args.as_object_mut() {
            fields.retain(|k, v| match (self.call.name.as_str(), k.as_str()) {
                ("switch_app", "window_id") => !v.is_null() && v != 0,
                ("web_image", "image_ref") => !v.is_null() && v != "",
                ("clipboard_write", "files") => !v.is_null() && !v.as_array().is_some_and(Vec::is_empty),
                ("clipboard_write", "html" | "rtf" | "image_path" | "text") => !v.is_null() && v != "",
                _ => true,
            });
            fields.remove("responsive");
        }
        if self.number != 0 {
            resolve(&mut args, outputs)?;
        }
        if self.call.name == "image_asset" {
            super::image_asset::normalize(&mut args);
        }
        Ok(args)
    }

    // Optional shorthand for a document step inside run_steps only. Keep
    // explicit IDs, including stale ones, for the normal document checks.
    #[cfg(any(windows, test))]
    pub fn inherit_snapshot(&self, args: &mut Value, original: Option<u64>) -> bool {
        if self.number != 0
            && let Some(id) = original.filter(|&id| id != 0)
            && args.is_object()
            && args.get("snapshot_id").is_none()
        {
            args["snapshot_id"] = json!(id);
            return true;
        }
        false
    }

    pub fn reply(&self, messages: &mut Vec<Value>, content: impl AsRef<str>) {
        let id = &self.parent.id;
        let text = content.as_ref();
        let line = match (self.number, self.total) {
            _ if self.call.id == *id || (self.number, self.total) == (1, 1) => {
                messages.push(json!({"role":"tool","tool_call_id":id,"content":text}));
                return;
            }
            (0, _) => format!("{} — {text}", self.call.name),
            (n, 0) => format!("#{n} {} — {text}", self.call.name),
            (n, total) => format!("{n}/{total} {} — {text}", self.call.name),
        };
        if self.number != 1
            && let Some(reply) = messages.iter_mut().rev().find(|m| m["tool_call_id"].as_str() == Some(id))
            && let Value::String(s) = &mut reply["content"]
        {
            s.push('\n');
            s.push_str(&line);
            return;
        }
        messages.push(json!({"role":"tool","tool_call_id":id,"content":line}));
    }
}

// References are entire JSON values, scoped to this call. Never interpolate
// output into code or use free-form model/tool prose as a field source.
fn resolve(v: &mut Value, outputs: &[Value]) -> Result<(), String> {
    match v {
        Value::Object(m) if m.len() == 1 && m.contains_key("$ref") => {
            let key = m["$ref"].as_str().ok_or("引用格式如 1.path")?;
            let (step, field) = key.split_once('.').ok_or("引用格式如 1.path")?;
            let result = step
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| outputs.get(i))
                .and_then(|output| output.get(field))
                .filter(|v| !v.is_null())
                .ok_or_else(|| format!("前一步未返回 {key}，已保留之前的结果。"))?;
            *v = result.clone();
        }
        Value::Object(m) => {
            for child in m.values_mut() {
                resolve(child, outputs)?;
            }
        }
        Value::Array(a) => {
            for child in a {
                resolve(child, outputs)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// UI-only batches keep the driver's selectors, waits, assertions and diff.
// Explicit tool calls can also use the same ordered list as ordinary actions.
fn ui_action(name: &str) -> bool {
    matches!(
        name,
        "click"
            | "double_click"
            | "right_click"
            | "set_value"
            | "type_text"
            | "press_key"
            | "hotkey"
            | "scroll"
            | "drag"
            | "move_cursor"
            | "ax_press"
            | "ax_set_value"
            | "send_hotkey"
    )
}

// Hold the last input until the stream supplies its observation options.
pub(super) fn ui_prefix(call: &ToolCall) -> bool {
    call.name == "run_steps"
        && call.json()["steps"].as_array().is_some_and(|steps| {
            !steps.is_empty()
                && steps.iter().all(|s| {
                    if let Some(name) = s["tool"].as_str() {
                        return ui_action(name) && s["args"].is_object();
                    }
                    s.as_object()
                        .is_some_and(|m| m.iter().any(|(k, v)| ui_action(k) && v.is_object()))
                })
        })
}

pub(super) fn stream_prefix(mut call: ToolCall, has_next: bool) -> Option<ToolCall> {
    if ui_prefix(&call) {
        let mut args = call.json();
        let steps = args["steps"].as_array_mut()?;
        if !has_next {
            steps.pop();
        }
        if !(1..64).contains(&steps.len()) {
            return None;
        }
        call.args = args.to_string();
        return Some(call);
    }
    matches!(parts(&call), Ok(Some(steps)) if !steps.is_empty() && steps.iter().all(|s|
        !matches!(s.name.as_str(),"run_steps"|"finish"|"ask_user")))
    .then_some(call)
}

// Read an action directly without rebuilding the batch in tool/args form.
fn action(step: &Value) -> Option<&str> {
    step["tool"].as_str().or_else(|| {
        let fields = step.as_object()?;
        let (name, params) = fields.iter().next()?;
        (fields.len() == 1 && name != "tool" && params.is_object()).then_some(name.as_str())
    })
}

fn parts(call: &ToolCall) -> Result<Option<Vec<ToolCall>>, String> {
    if !matches!(call.name.as_str(), "run_steps" | "click" | "set_value") {
        return Ok(None);
    }
    let mut args = call.json();
    if call.name != "run_steps" {
        if !args["name"].is_string() { return Ok(None); }
        args = json!({"steps":[{(call.name.as_str()):args}]});
    }
    let Some(Value::Array(steps)) = args.as_object_mut().and_then(|m| m.remove("steps")) else {
        return Ok(None);
    };
    if steps.is_empty() {
        return Err("steps 不能为空".into());
    }
    if steps.len() > 64 {
        return Err("单批最多 64 步。".into());
    }
    let mut calls = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        // A switch may defer application tool lookup, never script execution.
        let name = action(step);
        if name.is_some_and(super::live_context::script_tool)
            || step.as_object().is_some_and(|m| m.keys().any(|k| super::live_context::script_tool(k)))
        {
            return Err("Live 没有脚本或命令执行工具。".into());
        }
        let (tool, params) = if let Some(n) = name.filter(|n| !ui_action(n)) {
            let params = if step["tool"].is_string() {
                let args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                if !args.is_object() || step.as_object().unwrap().keys().any(|k| k != "tool" && k != "args") {
                    return Err(format!("第 {} 步 {n} 参数格式错误，整批尚未执行。", i + 1));
                }
                args
            } else {
                step[n].clone()
            };
            (n, params)
        } else {
            let mut ui = args.clone();
            ui["steps"] = json!([step]);
            if steps.get(i + 1).and_then(action) == Some("wait") {
                ui["observe"] = json!(false);
            }
            ("run_steps", ui)
        };
        calls.push(ToolCall {
            id: format!("{}-{}", call.id, i + 1),
            name: tool.into(),
            args: params.to_string(),
            ..Default::default()
        });
    }
    Ok(Some(calls))
}

// Names and keystrokes can be resolved on the destination. Points and IDs belong to the old view.
fn uses_view(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(uses_view),
        Value::Object(fields) => fields.iter().any(|(k, v)| {
            matches!(k.as_str(), "snapshot_id" | "capture_id" | "ref_id" | "element_token"
                | "x" | "y" | "from_x" | "from_y" | "to_x" | "to_y") || uses_view(v)
        }),
        _ => false,
    }
}

// The executor queues a suffix only after an actual window handoff.
pub(super) struct Continuation {
    pub parent: Arc<ToolCall>,
    pub outputs: Vec<Value>,
    tail: Vec<Step>,
}

impl Continuation {
    pub fn after(
        step: &Step,
        tail: impl Iterator<Item = Step>,
        outputs: Vec<Value>,
    ) -> Option<Self> {
        if step.number == 0 || step.number >= step.total {
            return None;
        }
        let tail: Vec<_> = tail.collect();
        if tail.len() + outputs.len() != step.total {
            return None;
        }
        Some(Self { parent: step.parent.clone(), outputs, tail })
    }

    pub fn resume(&mut self) -> Vec<Step> {
        for step in &mut self.tail {
            step.index = 0;
            let call = &step.call;
            let args = call.json();
            let stale = args.get("snapshot_id").is_some()
                || call.name == "run_steps" && uses_view(&args)
                || call.name == "web_image" && args.get("index").is_some();
            step.error = stale.then(|| "换窗后需要用目标窗口的新画面和编号重新定位。".to_owned());
        }
        std::mem::take(&mut self.tail)
    }
}

pub(super) fn dispatch(calls: &[ToolCall], direct: bool) -> Vec<Step> {
    let mut out = Vec::with_capacity(calls.len());
    for (index, parent) in calls.iter().enumerate() {
        let batch = if direct {
            parts(parent)
        } else {
            Ok(None)
        };
        match batch {
            Ok(Some(children)) => {
                let parent = Arc::new(parent.clone());
                let total = children.len();
                for (i, child) in children.into_iter().enumerate() {
                    out.push(Step {
                        index,
                        parent: parent.clone(),
                        call: Box::new(child),
                        number: i + 1,
                        total,
                        error: None,
                    });
                }
            }
            other => {
                let mut call = parent.clone();
                if direct {
                    match parent.name.as_str() {
                        "click" if parent.json()["ref_id"].is_u64() => call.name = "ax_press".into(),
                        "set_value" => call.name = "ax_set_value".into(),
                        "hotkey" => call.name = "send_hotkey".into(),
                        _ => {}
                    }
                }
                out.push(Step {
                    index,
                    parent: Arc::new(parent.clone()),
                    call: Box::new(call),
                    number: 0,
                    total: 1,
                    error: other.err(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherits_only_a_missing_id_inside_the_original_batch() {
        let calls = [
            ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[{"tool":"sheet_format","args":{"range":"B2"}}]}).to_string(),
                ..Default::default()
            },
            ToolCall {
                name: "sheet_format".into(),
                ..Default::default()
            },
        ];
        let batch = dispatch(&calls, true);
        let mut args = batch[0].args(&[]).unwrap();
        assert!(!batch[1].inherit_snapshot(&mut args, Some(9)));
        assert!(!batch[0].inherit_snapshot(&mut args, None));
        assert!(batch[0].inherit_snapshot(&mut args, Some(9)));
        assert!(!batch[0].inherit_snapshot(&mut args, Some(10)));
        assert_eq!(args, json!({"range":"B2","snapshot_id":9}));
    }

    #[test]
    #[cfg(windows)]
    fn native_shorthand_never_inherits_driver_options() {
        let args = json!({"snapshot_id":7,"steps":[{"sheet_update":{"values":{"C1":"官网"}}}]});
        let calls = [ToolCall {
            name: "run_steps".into(),
            args: args.to_string(),
            ..Default::default()
        }];
        let batch = dispatch(&calls, true);
        assert_eq!(batch[0].args(&[]).unwrap(), args);
    }

    #[test]
    fn controls_are_on_demand() {
        assert!(!controls(&json!({})));
        assert!(!controls(&json!({"include_screenshot":true})));
        assert!(controls(&json!({"include_accessibility_tree":true})));
        assert!(controls(&json!({"query":"标题"})));
        assert!(controls(&json!({"since":"latest"})));
        assert!(controls(&json!({"include_screenshot":false})));
        assert!(!controls(&json!({"since":"latest","include_accessibility_tree":false})));
    }

    #[test]
    fn read_once_after_input_or_final_wait() {
        for observe in [
            json!({"query":"标题","include_screenshot":false}),
            json!({"include_accessibility_tree":true,"since":"latest"}),
            json!(false),
        ] {
            for steps in [
                json!([{"click":{}}]),
                json!([{"click":{}},{"wait":{"ms":700}}]),
                json!([{"tool":"click","args":{}},{"tool":"wait","args":{"ms":700}}]),
                json!([{"click":{}},{"wait":{"ms":700}},{"click":{"name":"确定"}}]),
            ] {
                let call = ToolCall {
                    name: "run_steps".into(),
                    args: json!({"steps":steps,"observe":observe,"responsive":true}).to_string(),
                    ..Default::default()
                };
                let batch = dispatch(&[call], true);
                if batch.len() > 1 {
                    assert_eq!(batch[1].call.name, "wait");
                    assert_eq!(batch[1].args(&[]).unwrap(), json!({"ms":700}));
                }
                let last = batch.last().unwrap();
                let mut args = last.args(&[]).unwrap();
                assert_eq!(last.readback(&mut args), observe.is_object().then_some(observe.clone()));
                let input = if batch.len() == 1 { args } else { batch[0].args(&[]).unwrap() };
                assert_eq!(input["observe"], false);
                assert!(input.get("responsive").is_none());
            }
        }
    }

    #[test]
    fn named_click_uses_the_batch_selector_and_pixel_click_stays_direct() {
        let click = |args: Value| ToolCall { name: "click".into(), args: args.to_string(), ..Default::default() };
        let target = json!({"name":"确定","role":"button","snapshot_id":7});
        let calls = [click(target.clone()), click(json!({"x":100,"y":300}))];
        let steps = dispatch(&calls, true);
        assert_eq!(steps[0].call.name, "run_steps");
        let mut args = steps[0].args(&[]).unwrap();
        assert_eq!(args["steps"][0]["click"], target);
        assert_eq!(steps[0].readback(&mut args), Some(json!({})));
        assert_eq!(args["observe"], false);
        assert_eq!(steps[1].call.name, "click");
        assert_eq!(dispatch(&calls, false)[0].call.name, "click");
    }

    #[test]
    fn single_actions_share_selectors_with_steps_and_preserve_the_reply_id() {
        let action = |name: &str, args: Value| ToolCall { name:name.into(), id:"request".into(), args:args.to_string(), ..Default::default() };
        let target = json!({"name":"标题","value":"正文"});
        let batch = action("run_steps", json!({"steps":[{"set_value":target}]}));
        let single = action("set_value", target);
        assert_eq!(dispatch(&[single], true)[0].call.json(), dispatch(&[batch], true)[0].call.json());
        for (name, args, op) in [
            ("click", json!({"ref_id":0}), "ax_press"),
            ("set_value", json!({"ref_id":1,"value":"内容"}), "ax_set_value"),
            ("hotkey", json!({"key":"a","modifiers":["ctrl"]}), "send_hotkey"),
        ] {
            let step = dispatch(&[action(name,args.clone())], true).pop().unwrap();
            assert_eq!(step.call.name, op);
            assert_eq!(step.call.json(), args);
            let mut messages=vec![];
            step.reply(&mut messages, "ok");
            assert_eq!(messages[0]["tool_call_id"], "request");
        }
    }

    #[test]
    fn cross_window_batch_keeps_chronological_receipts_and_original_refs() {
        let calls = [ToolCall {
            id: "real".into(),
            name: "run_steps".into(),
            args: json!({
              "steps":[{"web_image":{"action":"stage","image_ref":"","index":1}},{"switch_app":{"app_name":"PowerPoint","window_id":0}},
              {"insert_picture":{"source":{"$ref":"1.asset"},"index":1}},{"tool":"office_save"}]
            })
            .to_string(),
            ..Default::default()
        }];
        let mut steps = dispatch(&calls, true).into_iter();
        let mut messages = vec![];
        let first = steps.next().unwrap();
        assert_eq!(first.args(&[]).unwrap(), json!({"action":"stage","index":1}));
        first.reply(&mut messages, "img3");
        let switch = steps.next().unwrap();
        assert_eq!(switch.args(&[]).unwrap(), json!({"app_name":"PowerPoint"}));
        switch.reply(&mut messages, "已换窗");
        let mut batch = Continuation::after(
            &switch,
            steps,
            vec![json!({"asset":"img3"}), json!({})],
        )
        .unwrap();
        assert_eq!(batch.parent.id, calls[0].id);
        let mut read = dispatch(&[ToolCall {
            name: "observe".into(), id: "observation".into(), ..Default::default()
        }], true).pop().unwrap();
        read.parent = batch.parent.clone();
        read.reply(&mut messages, "新画面");
        let tail = batch.resume();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].number, 3);
        assert!(tail[0].args(&[]).is_err());
        let mut args = tail[0].args(&batch.outputs).unwrap();
        assert_eq!(args["source"], "img3");
        assert!(tail[0].inherit_snapshot(&mut args, Some(2000001)));
        for step in tail {
            step.reply(&mut messages, "ok");
        }
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["tool_call_id"], calls[0].id);
        let receipt = messages[0]["content"].as_str().unwrap();
        assert!(receipt.contains("已换窗\nobserve — 新画面\n3/4 insert_picture"));
        assert!(receipt.ends_with("4/4 office_save — ok"));
    }

    #[test]
    fn handoff_only_invalidates_old_view_references() {
        for (action, stale) in [
            (json!({"click":{"x":1,"y":2}}), true),
            (json!({"tool":"click","args":{"ref_id":7}}), true),
            (json!({"web_image":{"index":4}}), true),
            (json!({"office_save":{"snapshot_id":123}}), true),
            (json!({"press_key":{"key":"tab","snapshot_id":7}}), true),
            (json!({"tool":"send_hotkey","args":{"key":"v","modifiers":["ctrl"]}}), false),
            (json!({"hotkey":{"keys":["ctrl","a"]}}), false),
            (json!({"type_text":{"text":"hello"}}), false),
            (json!({"click":{"role":"button","name":"确认"}}), false),
        ] {
            let calls = [ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[
                {"switch_app":{"app_name":"Edge"}},action]})
                .to_string(),
                ..Default::default()
            }];
            let mut steps = dispatch(&calls, true).into_iter();
            let switch = steps.next().unwrap();
            let mut batch =
                Continuation::after(&switch, steps, vec![json!({})]).unwrap();
            let tail = batch.resume();
            let args = tail[0].args(&batch.outputs);
            assert_eq!(args.is_err(), stale);
            if !stale {
                assert_eq!(tail[0].readback(&mut args.unwrap()), Some(json!({})));
            }
        }
    }

    #[test]
    fn progress_and_result_fields_belong_to_their_own_tools() {
        use super::super::{desktop_request, DesktopMode};
        let tools = desktop_request("Edge", "", DesktopMode::Live { shared: vec![] }).1;
        for tool in tools.as_array().unwrap() {
            let f = &tool["function"];
            let name = f["name"].as_str().unwrap();
            let props = &f["parameters"]["properties"];
            assert!(props.get("memo").is_none(), "{name}");
            assert_eq!(props.get("done").is_some(), name == "update_plan", "{name}");
            assert_eq!(props.get("summary").is_some(), name == "finish", "{name}");
        }
    }

    #[test]
    fn clipboard_placeholders_are_not_alternative_payloads() {
        let mut call = ToolCall {
            name: "clipboard_write".into(),
            ..Default::default()
        };
        for text in ["", "a b", " "] {
            call.args =
                json!({"html":"","rtf":null,"files":[],"image_path":"","text":text}).to_string();
            let steps = dispatch(&[call.clone()], true);
            let args = steps[0].args(&[]).unwrap();
            assert_eq!(
                args.get("text").and_then(Value::as_str),
                (!text.is_empty()).then_some(text)
            );
            assert!(args.get("files").is_none() && args.get("rtf").is_none());
        }
    }

    #[test]
    fn asset_preview_ignores_unused_options_without_losing_real_edits() {
        let preview = |region: Value, save: &str| {
            let call = ToolCall {
                name: "image_asset".into(),
                args: json!({"source":"img2","preview":true,"save_as":save,
                    "path":"","part":"","region":region}).to_string(),
                ..Default::default()
            };
            dispatch(&[call], true)[0].args(&[]).unwrap()
        };
        for region in [Value::Null, json!({}), json!({"x":0,"y":0,"w":0,"h":0}),
                       json!({"x":0,"y":0,"w":1000,"h":1000})] {
            let args = preview(region, " ");
            assert_eq!(args, json!({"source":"img2","preview":true}));
        }
        let crop = json!({"x":0,"y":10,"w":500,"h":400});
        let args = preview(crop.clone(), "picture.png");
        assert_eq!(args["region"], crop);
        assert_eq!(args["save_as"], "picture.png");
        let invalid = json!({"x":0,"y":0,"w":0,"h":500});
        assert_eq!(preview(invalid.clone(), "")["region"], invalid);
    }

    #[test]
    fn scripts_are_unavailable_even_after_a_handoff() {
        for step in [json!({"tool":"run_command","args":{}}), json!({"run_script":{}}), json!({"x_custom":{}})] {
            let call = ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[{"switch_app":{"app_name":"Editor"}},step]}).to_string(),
                ..Default::default()
            };
            assert!(super::parts(&call).is_err());
        }
    }

    #[test]
    fn finish_and_update_plan_have_independent_arguments() {
        for (name, args) in [("finish", json!({"summary":"完成"})), ("update_plan", json!({"done":[1]}))] {
            let call = ToolCall { name:name.into(), args:args.to_string(), ..Default::default() };
            let steps = dispatch(&[call], true);
            assert_eq!(steps[0].args(&[]).unwrap(), args);
        }
    }

    #[test]
    fn asset_reference_survives_batch_expansion() {
        let calls=[ToolCall{id:"p".into(),name:"run_steps".into(),args:json!({"steps":[
            {"tool":"image_asset","args":{"source":"file"}},{"tool":"insert_picture","args":{"source":{"$ref":"1.asset"}}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, true);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[1].args(&[json!({"asset":"img2"})]).unwrap()["source"], "img2");
    }

    #[test]
    fn appended_slide_number_is_a_numeric_batch_reference() {
        let call = ToolCall {
            name: "run_steps".into(),
            args: json!({"steps":[
                {"slide_action":{"action":"blank"}},
                {"slide_draw":{"slide":{"$ref":"1.slide"},"objects":[]}}
            ]})
            .to_string(),
            ..Default::default()
        };
        let batch = dispatch(&[call], true);
        assert!(batch[0].args(&[]).unwrap().get("slide").is_none());
        assert_eq!(batch[1].args(&[json!({"slide":17})]).unwrap()["slide"], 17);
        assert!(batch[1].args(&[json!({})]).is_err());
    }

    #[test]
    fn live_desktop_shorthand_reaches_native_tools_with_original_arguments() {
        let calls = [
            ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[{"web_image":{"index":1,"action":"stage","preview":true}}]})
                    .to_string(),
                ..Default::default()
            },
            ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[
                {"slide_action":{"slide":1,"action":"background","color":"#163C83"}},
                {"insert_picture":{"source":"img1","width":480}},
                {"office_save":{}}]})
                .to_string(),
                ..Default::default()
            },
        ];
        let result = dispatch(&calls, true);
        assert_eq!(
            result
                .iter()
                .map(|s| s.call.name.as_str())
                .collect::<Vec<_>>(),
            ["web_image", "slide_action", "insert_picture", "office_save"]
        );
        assert_eq!(result[0].args(&[]).unwrap()["index"], 1);
        assert_eq!(result[1].args(&[]).unwrap()["color"], "#163C83");
        assert_eq!(result[3].number, 3);
        assert_eq!(dispatch(&calls, false).len(), 2);
    }

    #[test]
    fn plan_can_share_a_batch_with_work_and_a_switch() {
        let calls = [ToolCall {id:"plan".into(),name:"run_steps".into(),args:json!({"steps":[
            {"tool":"update_plan","args":{"done":[1]}},
            {"tool":"web_image","args":{"action":"stage","index":1}},
            {"tool":"switch_app","args":{"app_name":"PowerPoint"}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, true);
        let names: Vec<_> = batch.iter().map(|s| s.call.name.as_str()).collect();
        assert_eq!(names, ["update_plan", "web_image", "switch_app"]);
        assert_eq!(batch[2].args(&[]).unwrap()["app_name"], "PowerPoint");
    }
}
