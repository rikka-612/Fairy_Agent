//! Expand a Live run_steps tool sequence into the normal dispatcher.
//! Each window segment has a single reply in execution order.
use crate::llm::ToolCall;
use serde_json::{Value, json};
use std::{borrow::Cow, sync::Arc};

pub(super) struct Step {
    pub index: usize,
    pub call: Box<ToolCall>,
    parent: Arc<ToolCall>,
    request_frame: bool,
    pub number: usize,
    pub total: usize,
    error: Option<String>,
}

// None keeps the compact list of numbered controls in a screenshot read.
pub(super) fn control_details(options: &Value) -> Option<bool> {
    options["include_accessibility_tree"].as_bool()
        .or_else(|| options["include_controls"].as_bool())
        .or_else(|| {
            (options["query"].is_string() || options["since"].is_string() || options["include_screenshot"] == false).then_some(true)
        })
}

impl Step {
    // Sample the requested view once, after the wait.
    pub fn after_wait(&self, image: bool) -> Option<Value> {
        if self.call.name != "wait" {
            return None;
        }
        let parent = self.parent.json();
        if matches!(
            parent.get("observe"),
            Some(Value::Bool(false) | Value::Null)
        ) {
            return None;
        }
        let mut read = json!({"include_screenshot":image});
        for field in ["include_screenshot", "include_accessibility_tree", "query", "since"] {
            if let Some(v) = parent["observe"].get(field) {
                read[field] = v.clone();
            }
        }
        Some(read)
    }

    #[cfg(test)]
    pub fn args(&self, outputs: &[Value]) -> Result<Value, String> {
        self.arguments(outputs, true)
    }
    pub fn arguments(&self, outputs: &[Value], image: bool) -> Result<Value, String> {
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
        // The driver observes only once after the last UI action. A mixed
        // batch can contain several single-action fragments. Only its tail
        // needs an automatic frame. Respect explicit observation settings.
        if self.request_frame && args.is_object() {
            // The native one-step shorthand uses a document snapshot and
            // supplies its own readback. Driver options do not belong there.
            #[cfg(windows)]
            if super::window_ops::Channel::intended(&args) {
                return Ok(args);
            }
            if args.get("observe").is_none() || args["observe"] == true {
                args["observe"] = json!({});
            }
            if let Some(obs) = args.get_mut("observe").and_then(Value::as_object_mut) {
                obs.entry("include_screenshot").or_insert(json!(image));
            }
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
        if self.number == 0 {
            messages.push(json!({"role":"tool","tool_call_id":id,"content":text}));
            return;
        }
        let line = if self.total == 0 {
            format!("#{} {} — {}", self.number, self.call.name, text)
        } else {
            format!(
                "{}/{} {} — {}",
                self.number, self.total, self.call.name, text
            )
        };
        if self.number > 1
            && let Some(last) = messages.last_mut()
            && last["role"] == "tool" && last["tool_call_id"].as_str() == Some(id)
            && let Value::String(s) = &mut last["content"]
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

// Keep the tail in the driver until the model closes the envelope. Only that
// action needs a post-input capture, even if observe follows the steps array.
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

fn parts(call: &ToolCall) -> Result<Option<Vec<ToolCall>>, String> {
    if call.name != "run_steps" {
        return Ok(None);
    }
    let args = call.json();
    let Some(steps) = args["steps"].as_array() else {
        return Ok(None);
    };
    // A switch may defer application tool lookup, never script execution.
    for step in steps {
        if step["tool"].as_str().is_some_and(super::live_context::script_tool)
            || step.as_object().is_some_and(|m| m.keys().any(|k| super::live_context::script_tool(k)))
        {
            return Err("Live 没有脚本或命令执行工具。".into());
        }
    }
    // The UI driver also advertises {name:{...}}. Models generalize this
    // notation to application tools. Normalize these forms
    // before choosing a dispatcher so the UI driver never rejects them.
    let canonical = steps.iter().map(|step| {
        if let Some(m) = step.as_object().filter(|m| m.len() == 1)
            && let Some((name, params)) = m.iter().next()
            && name != "tool" && params.is_object() && !ui_action(name)
        {
            return Cow::Owned(json!({"tool": name, "args": params}));
        }
        Cow::Borrowed(step)
    }).collect::<Vec<_>>();
    let steps = &canonical;
    let name = |s: &Value| s["tool"].as_str().map(str::to_owned);
    if steps.is_empty() {
        return Err("steps 不能为空".into());
    }
    if steps.len() > 64 {
        return Err("单批最多 64 步。".into());
    }
    let mut calls = Vec::with_capacity(steps.len());
    let ends_waiting = steps.last().is_some_and(|step| step["tool"] == "wait");
    for (i, step) in steps.iter().enumerate() {
        let (tool, params) = match name(step) {
            Some(n) if !ui_action(&n) => {
                let params = step.get("args").cloned().unwrap_or_else(|| json!({}));
                if !params.is_object()
                    || step
                        .as_object()
                        .is_some_and(|s| s.keys().any(|k| k != "tool" && k != "args"))
                {
                    return Err(format!(
                        "第 {} 步请把 {n} 参数放入 args，整批尚未执行。",
                        i + 1
                    ));
                }
                (n, params)
            }
            _ => {
                let mut ui = args.clone();
                ui["steps"] = json!([step]);
                if ends_waiting {
                    ui["observe"] = json!(false);
                }
                ("run_steps".into(), ui)
            }
        };
        calls.push(ToolCall {
            id: format!("{}-{}", call.id, i + 1),
            name: tool,
            args: params.to_string(),
            ..Default::default()
        });
    }
    Ok(Some(calls))
}

// A keyboard action can follow a window handoff without referring to the old view.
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
    pub parent: ToolCall,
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
        // The destination is observed between segments. Give the suffix its
        // own receipt after that observation, keeping original step numbers.
        let mut args = step.parent.json();
        let steps = args["steps"].as_array_mut()?;
        steps.drain(..steps.len() - tail.len());
        let parent = ToolCall {
            id: step.call.id.clone(),
            name: step.parent.name.clone(),
            args: args.to_string(),
            ..Default::default()
        };
        Some(Self { parent, outputs, tail })
    }

    pub fn resume(&mut self) -> Vec<Step> {
        let parent = Arc::new(self.parent.clone());
        for step in &mut self.tail {
            step.index = 0;
            step.parent = parent.clone();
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
                let last_ui = children
                    .iter()
                    .rposition(|c| c.name == "run_steps")
                    .filter(|_| !children.last().is_some_and(|c| c.name == "wait"));
                for (i, child) in children.into_iter().enumerate() {
                    out.push(Step {
                        index,
                        parent: parent.clone(),
                        request_frame: last_ui == Some(i),
                        call: Box::new(child),
                        number: i + 1,
                        total,
                        error: None,
                    });
                }
            }
            other => out.push(Step {
                index,
                parent: Arc::new(parent.clone()),
                request_frame: direct && parent.name == "run_steps",
                call: Box::new(parent.clone()),
                number: 0,
                total: 1,
                error: other.err(),
            }),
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
    fn screenshots_keep_references_and_details_are_on_demand() {
        assert_eq!(control_details(&json!({})), None);
        assert_eq!(control_details(&json!({"include_screenshot":true})), None);
        assert_eq!(control_details(&json!({"include_accessibility_tree":true})), Some(true));
        assert_eq!(control_details(&json!({"query":"标题"})), Some(true));
        assert_eq!(control_details(&json!({"since":"latest"})), Some(true));
        assert_eq!(control_details(&json!({"include_screenshot":false})), Some(true));
        assert_eq!(control_details(&json!({"include_controls":false})), Some(false));
        assert_eq!(control_details(&json!({"since":"latest","include_accessibility_tree":false})), Some(false));
    }

    #[test]
    fn final_wait_moves_the_requested_view_and_preserves_explicit_opt_out() {
        for observe in [
            json!({"query":"标题","include_screenshot":true}),
            json!({"include_accessibility_tree":true,"include_screenshot":true,"since":"latest"}),
            json!(false),
        ] {
            let call = ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[{"click":{}},{"wait":{"ms":700}}],
                    "observe":observe,"responsive":true})
                .to_string(),
                ..Default::default()
            };
            let steps = dispatch(&[call], true);
            let args = steps[0].args(&[]).unwrap();
            assert_eq!(args["observe"], false);
            assert!(args.get("responsive").is_none());
            for default_image in [false, true] {
                assert_eq!(
                    steps[1].after_wait(default_image),
                    observe.is_object().then_some(observe.clone())
                );
            }
        }
    }

    #[test]
    fn frame_defaults_to_end_of_live_batch_and_respects_explicit_choice() {
        let call = |args: Value| ToolCall {
            name: "run_steps".into(),
            args: args.to_string(),
            ..Default::default()
        };
        let calls = [
            call(json!({"steps":[{"click":{}},{"tool":"inspect_files","args":{}},{"click":{}}]})),
            call(json!({"steps":[{"click":{}}],"observe":{"include_screenshot":false}})),
            call(json!({"steps":[{"click":{}}],"observe":false})),
            call(json!({"steps":[{"click":{}}]})),
        ];
        let steps = dispatch(&calls, true);
        let args = |n: usize| steps[n].args(&[]).unwrap();
        assert!(args(0).get("observe").is_none());
        assert_eq!(args(2)["observe"]["include_screenshot"], true);
        assert_eq!(args(3)["observe"]["include_screenshot"], false);
        assert_eq!(args(4)["observe"], false);
        assert_eq!(args(5)["observe"]["include_screenshot"], true);
        assert_eq!(
            steps[5].arguments(&[], false).unwrap()["observe"]["include_screenshot"],
            false
        );
        let requested = call(json!({"steps":[{"click":{}}],"observe":{"include_screenshot":true}}));
        let explicit = dispatch(&[requested], true);
        assert_eq!(
            explicit[0].arguments(&[], false).unwrap()["observe"]["include_screenshot"],
            true
        );
        let standard = dispatch(&calls[3..], false);
        assert!(standard[0].args(&[]).unwrap().get("observe").is_none());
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
        messages.push(json!({"role":"tool","tool_call_id":"observation","content":"新画面"}));
        assert_ne!(batch.parent.id, calls[0].id);
        assert_eq!(batch.parent.json()["steps"].as_array().unwrap().len(), 2);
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
        assert_eq!(messages.len(), 3);
        assert!(messages[0]["content"].as_str().unwrap().ends_with("已换窗"));
        assert_eq!(messages[1]["content"], "新画面");
        assert_eq!(messages[2]["tool_call_id"], batch.parent.id);
        assert!(messages[2]["content"].as_str().unwrap().contains("4/4 office_save"));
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
                assert_eq!(args.unwrap()["observe"]["include_screenshot"], true);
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
