//! Live keeps the model's tool calls and receipts one-to-one. Only desktop
//! input is translated to the shared driver's single-action payload.
use crate::llm::ToolCall;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) struct Step {
    pub index: usize,
    pub call: Arc<ToolCall>,
    pub parent: Option<Arc<ToolCall>>,
    pub number: usize,
    pub total: usize,
    error: Option<String>,
}

// A control request needs the driver even when the document can supply its own content.
pub(super) fn tree(options: &Value) -> Option<bool> {
    options["include_accessibility_tree"].as_bool()
        .or_else(|| options["include_controls"].as_bool())
}

pub(super) fn controls(options: &Value) -> bool {
    tree(options)
        .unwrap_or(options["query"].is_string() || options["since"].is_string() || options["include_screenshot"] == false)
}

// Live exposes screenshot pixels. The shared driver and overlay keep window-relative units.
pub(super) fn scale_points(points: &mut Value, scale: [f64; 2], integer: bool) {
    for point in points.as_array_mut().into_iter().flatten() {
        for (n, factor) in point.as_array_mut().into_iter().flatten().zip(scale) {
            if let Some(v) = n.as_f64() {
                let v = v * factor;
                *n = if integer { json!(v.round() as i64) } else { json!(v) };
            }
        }
    }
}

pub(super) fn from_pixels(tool: &str, args: &mut Value, (w, h): (u32, u32)) {
    scale_coordinates(tool, args, [1000. / w as f64, 1000. / h as f64]);
}

pub(super) fn scale_coordinates(tool: &str, args: &mut Value, scale: [f64; 2]) {
    let convert = |fields: &mut serde_json::Map<String, Value>| {
        for (keys, factor) in [(["x", "from_x", "to_x", "w"], scale[0]), (["y", "from_y", "to_y", "h"], scale[1])] {
            for key in keys {
                if let Some(n) = fields.get_mut(key) && let Some(v) = n.as_f64() {
                    *n = json!(v * factor);
                }
            }
        }
        if let Some(points) = fields.get_mut("points") { scale_points(points, scale, false); }
    };
    match tool {
        "run_steps" => for step in args["steps"].as_array_mut().into_iter().flatten() {
            if let Ok(Some((_, fields))) = super::actions::step_tool_and_params(step) { convert(fields); }
        },
        "live_marks" => if let Some(shape) = args.get_mut("shape") {
            scale_points(&mut shape["points"], scale, true);
        },
        "get_image_from_computer" if args["source"] == "window" => {
            if let Some(Value::Object(region)) = args.get_mut("region") { convert(region); }
        }
        "zoom" | "hover" | "click" | "drag" | "scroll" => {
            if let Some(fields) = args.as_object_mut() { convert(fields); }
        }
        _ => {}
    }
}

impl Step {
    // Compare a proposed action with the actual receipt. A resolved
    // control can differ from the description Qwen originally requested.
    pub(super) fn matches_receipt(&self, receipt: &Value) -> bool {
        let Ok(args) = self.args(&[]) else { return false };
        let Some(params) = args.as_object() else { return false };
        let Some(mut actual) = receipt["args"].as_object().cloned() else { return false };
        if let Some(control) = receipt.get("control") {
            // Coordinates supplied alongside a name describe the request, not the resolved control.
            actual.remove("x");
            actual.remove("y");
            actual.remove("coordinate_space");
            actual.insert("name".into(), control["label"].clone());
            if params.contains_key("role") {
                actual.insert("role".into(), control["role"].clone());
            }
        }
        self.call.name == receipt["tool"] && *params == actual
    }

    pub fn ui(&self) -> bool {
        self.number > 0 && ui_action(&self.call.name)
    }

    // A wait supplies no new image. The following input still uses this turn's pixels.
    pub fn more_ui(&self, rest: &[Self]) -> bool {
        rest.iter().find(|s| s.call.name != "wait").is_some_and(Step::ui)
    }

    // Read once after the last input or wait, on the resulting window.
    pub fn readback(&self, args: &mut Value) -> Option<Value> {
        if !self.ui() && self.call.name != "wait" { return None; }
        match args.as_object_mut()?.insert("observe".into(), json!(false)) {
            Some(Value::Bool(false) | Value::Null) => None,
            Some(options @ Value::Object(_)) => Some(options),
            _ => Some(json!({})),
        }
    }

    pub fn args(&self, outputs: &[Value]) -> Result<Value, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut args = if self.number == 0 { self.call.json() } else {
            serde_json::from_str(&self.call.args).map_err(|e| format!("{} 参数 JSON 无效：{e}", self.call.name))?
        };
        // Some providers fill every unused variant of an optional union.
        if let Some(fields) = args.as_object_mut() {
            fields.retain(|k, v| match (self.call.name.as_str(), k.as_str()) {
                ("switch_app", "window_id") => !v.is_null() && v != 0,
                ("get_image_from_web", "image_ref") => !v.is_null() && v != "",
                ("clipboard_write", "files") => !v.is_null() && !v.as_array().is_some_and(Vec::is_empty),
                ("clipboard_write", "html" | "rtf" | "image_path" | "text") => !v.is_null() && v != "",
                _ => true,
            });
            fields.remove("responsive");
        }
        if self.number != 0 {
            resolve(&mut args, outputs)?;
            if !args.is_object() {
                return Err(format!("{} 参数不是 JSON 对象。", self.call.name));
            }
        }
        if self.call.name == "get_image_from_computer" {
            super::image_asset::normalize(&mut args);
        }
        Ok(args)
    }

    pub fn skipped(&self, messages: &mut Vec<Value>, reason: &str) {
        self.reply(messages, format!("未执行。{reason}"));
    }

    pub fn reply(&self, messages: &mut Vec<Value>, content: impl AsRef<str>) {
        let text = content.as_ref();
        let Some(parent) = &self.parent else {
            messages.push(json!({"role":"user","content":format!("窗口状态（数据）\n{text}")}));
            return;
        };
        // Implicit window reads and resumed steps share an existing receipt.
        if parent.id != self.call.id
            && let Some(reply) = messages.iter_mut().rev().find(|m| m["tool_call_id"] == parent.id)
            && let Value::String(s) = &mut reply["content"]
        {
            s.push_str(&format!("\n{} — {text}", self.call.name));
            return;
        }
        // The window change and its frame can already be in the history.
        // Keep all tool results together before those user messages.
        let end = messages.iter().rposition(|m| m["role"] != "user").map_or(messages.len(), |i| i + 1);
        messages.insert(end, json!({"role":"tool","tool_call_id":parent.id,"content":text}));
    }
}

// Keep the unissued calls in their original units and numbering. A later
// $ref can address results from either side of the interruption.
pub(super) struct PausedPlan {
    pub steps: Vec<Step>,
    pub outputs: Vec<Value>,
}

impl PausedPlan {
    pub fn capture(steps: Vec<Step>, outputs: Vec<Value>, messages: &mut Vec<Value>) -> Option<Self> {
        if steps.is_empty() { return None; }
        for step in &steps {
            step.skipped(messages, "收到用户补充，原计划已打断。");
        }
        Some(Self { steps, outputs })
    }

    pub fn expose(&self, tools: &mut Value, input: &mut Vec<Value>) {
        tools.as_array_mut().unwrap().push(crate::live::resume_tool());
        input.push(json!({"role":"user","content":format!("被打断的计划，以下步骤尚未发送\n{}", self.describe())}));
    }

    pub fn describe(&self) -> String {
        self.steps.iter().map(|step| {
            format!("#{} {} {}", step.number, step.call.name, step.call.json())
        }).collect::<Vec<_>>().join("\n")
    }

    pub fn resume(mut self, request: &Step) -> (Vec<Step>, Vec<Value>) {
        for (i, step) in self.steps.iter_mut().enumerate() {
            step.index = request.index;
            step.parent = request.parent.clone();
            Arc::make_mut(&mut step.call).id = format!("{}-{}", request.call.id, i + 1);
        }
        (self.steps, self.outputs)
    }
}

// References are entire JSON values, scoped to this turn. Never interpolate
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

fn ui_action(name: &str) -> bool {
    matches!(name, "click" | "double_click" | "right_click" | "set_value" | "type_text"
        | "press_key" | "hotkey" | "scroll" | "drag" | "move_cursor")
}

pub(super) fn driver_args(name: &str, mut params: Value) -> Value {
    let mut args = json!({});
    let fields = params.as_object_mut().unwrap();
    for key in ["delivery_mode", "foreground_fallback", "interval_ms", "observe", "snapshot_id"] {
        if let Some(value) = fields.remove(key) {
            args[key] = value;
        }
    }
    // Named clicks, point tracking and control IDs all use the click resolver.
    let (tool, params) = if name == "click" {
        (name, params)
    } else {
        super::live_vision::input_step(name, params)
    };
    args["steps"] = json!([{(tool):params}]);
    args
}

// Names and keystrokes can be resolved on the destination. Points and IDs belong to the old view.
pub(super) fn uses_view(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(uses_view),
        Value::Object(fields) => fields.iter().any(|(k, v)| {
            matches!(k.as_str(), "snapshot_id" | "capture_id" | "ref_id" | "element_token"
                | "x" | "y" | "points" | "from_x" | "from_y" | "to_x" | "to_y") || uses_view(v)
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
    pub fn pause(mut self, messages: &mut Vec<Value>) -> Option<PausedPlan> {
        PausedPlan::capture(self.resume(), self.outputs, messages)
    }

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
        Some(Self { parent: step.parent.clone()?, outputs, tail })
    }

    pub fn resume(&mut self) -> Vec<Step> {
        for step in &mut self.tail {
            let call = &step.call;
            let args = call.json();
            let stale = args.get("snapshot_id").is_some()
                || (step.ui() || call.name == "hover") && uses_view(&args)
                || call.name == "get_image_from_web" && args.get("index").is_some();
            step.error = stale.then(|| "换窗后需要用目标窗口的新画面和编号重新定位。".to_owned());
        }
        std::mem::take(&mut self.tail)
    }
}

pub(super) fn dispatch(calls: &[ToolCall], live: bool) -> Vec<Step> {
    calls.iter().enumerate().map(|(index, call)| {
        let call = Arc::new(call.clone());
        Step {
            index,
            parent: Some(call.clone()),
            call,
            number: if live { index + 1 } else { 0 },
            total: calls.len(),
            error: None,
        }
    }).collect()
}

#[cfg(test)]
pub(super) fn test_calls(items: Value) -> Vec<ToolCall> {
    items.as_array().unwrap().iter().enumerate().map(|(i, item)| {
        let (name, args) = item.as_object().unwrap().iter().next().unwrap();
        ToolCall { id:format!("call_{i}"), name:name.clone(), args:args.to_string(), ..Default::default() }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_pointer_actions_use_full_screenshot_pixels() {
        let mut batch = json!({"steps":[
            {"click":{"x":1200,"y":180,"hold_ms":450}},
            {"scroll":{"x":800,"y":450,"delta_y":120}},
            {"drag":{"points":[[400,90],[800,450],[1520,810]]}},
            {"click":{"name":"主页"}}
        ]});
        from_pixels("run_steps", &mut batch, (1600, 900));
        let steps = &batch["steps"];
        assert_eq!(steps[0]["click"], json!({"x":750.0,"y":200.0,"hold_ms":450}));
        assert_eq!(steps[1]["scroll"], json!({"x":500.0,"y":500.0,"delta_y":120}));
        assert_eq!(steps[2]["drag"]["points"], json!([[250.0,100.0],[500.0,500.0],[950.0,900.0]]));
        assert_eq!(steps[3]["click"], json!({"name":"主页"}));
        let mut crop = json!({"x":400,"y":90,"w":1200,"h":810});
        from_pixels("zoom", &mut crop, (1600, 900));
        assert_eq!(crop, json!({"x":250.0,"y":100.0,"w":750.0,"h":900.0}));
    }

    #[test]
    fn separate_actions_reach_the_driver_without_leaking_options() {
        let points = json!([[602,386],[586,440],[572,517]]);
        let calls = test_calls(json!([
            {"drag":{"points":points,"interval_ms":70,"delivery_mode":"foreground","hold_ms":450,"responsive":true}},
            {"click":{"name":"确定"}},{"get_image_from_computer":{"source":{"$ref":"1.asset"}}},
            {"scroll":{"direction":"up","amount":2}},{"clipboard_write":{"text":"官网"}}
        ]));
        let batch = dispatch(&calls, true);
        let payload = |i: usize| driver_args(&batch[i].call.name, batch[i].args(&[]).unwrap());
        assert_eq!(payload(0), json!({"delivery_mode":"foreground","interval_ms":70,"steps":[{"drag":{"points":points,"hold_ms":450}}]}));
        assert_eq!(payload(1), json!({"steps":[{"click":{"name":"确定"}}]}));
        assert_eq!(batch[2].args(&[json!({"asset":"img2"})]).unwrap(), json!({"source":"img2"}));
        assert_eq!(payload(3)["steps"][0]["scroll"], json!({"direction":"up","amount":2}));
        assert_eq!(batch[4].args(&[]).unwrap(), json!({"text":"官网"}));
        assert!(!batch[2].ui() && !batch[4].ui());
        assert!(!dispatch(&calls, false)[0].ui());
    }

    #[test]
    fn right_and_double_click_keep_target_button_count_and_hold() {
        for target in [json!({"name":"图片"}), json!({"ref_id":5}), json!({"x":1200,"y":180})] {
            for (name, count, button) in [("right_click",1,"right"), ("double_click",2,"left")] {
                let mut params = target.clone();
                params["hold_ms"] = json!(250);
                params["modifiers"] = json!(["shift"]);
                let mut args = driver_args(name, params);
                from_pixels("run_steps", &mut args, (1600,900));
                let click = &args["steps"][0]["click"];
                assert_eq!(click["button"].as_str().unwrap_or("left"), button);
                assert_eq!(click["count"], count);
                assert_eq!(click["hold_ms"],250);
                assert_eq!(click["modifiers"],json!(["shift"]));
                assert_eq!(click["name"],target["name"]);
                assert_eq!(click["ref_id"],target["ref_id"]);
                if target["x"].is_number() {
                    assert_eq!(click["x"],750.0);
                    assert_eq!(click["y"],200.0);
                }
            }
        }
    }

    #[test]
    fn detailed_control_list_is_on_demand() {
        assert_eq!(tree(&json!({})), None);
        assert_eq!(tree(&json!({"include_controls":false})), Some(false));
        assert_eq!(tree(&json!({"include_accessibility_tree":true,"include_controls":false})), Some(true));
        assert!(!controls(&json!({})));
        assert!(!controls(&json!({"include_screenshot":true})));
        assert!(!controls(&json!({"include_accessibility_tree":false})));
        assert!(!controls(&json!({"include_accessibility_tree":false,"include_screenshot":false})));
        assert!(controls(&json!({"include_controls":true})));
        assert!(controls(&json!({"include_accessibility_tree":true})));
        assert!(controls(&json!({"query":"标题"})));
        assert!(controls(&json!({"since":"latest"})));
        assert!(controls(&json!({"include_screenshot":false})));
        assert!(!controls(&json!({"since":"latest","include_accessibility_tree":false})));
    }

    #[test]
    fn waits_keep_the_same_view_until_the_last_input() {
        let calls = test_calls(json!([
            {"drag":{"points":[[800,480],[820,500],[800,480]]}},
            {"wait":{"ms":1000}}, {"click":{"x":1161,"y":111}}, {"wait":{"ms":1000}}
        ]));
        let steps = dispatch(&calls, true);
        assert!(steps[0].more_ui(&steps[1..]));
        assert!(!steps[2].more_ui(&steps[3..]));
        assert!(!steps[3].more_ui(&[]));
        let mut click = driver_args("click", steps[2].args(&[]).unwrap());
        from_pixels("run_steps", &mut click, (1600,1000));
        assert_eq!(click["steps"][0]["click"]["x"], 725.625);
    }

    #[test]
    fn read_once_after_input_or_final_wait() {
        for observe in [json!({"query":"标题","include_screenshot":false}),
            json!({"include_accessibility_tree":true,"since":"latest"}), json!(false)] {
            for call in [json!({"click":{"name":"确定","observe":observe,"responsive":true}}),
                         json!({"wait":{"ms":700,"observe":observe,"responsive":false}})] {
                let last = dispatch(&test_calls(json!([call])), true).pop().unwrap();
                let mut args = last.args(&[]).unwrap();
                assert_eq!(last.readback(&mut args), observe.is_object().then_some(observe.clone()));
                assert_eq!(args["observe"], false);
                assert!(args.get("responsive").is_none());
            }
        }
    }

    #[test]
    fn malformed_action_keeps_the_parse_error() {
        let call = ToolCall { name:"click".into(), args:r#"{"x":395,135}"#.into(), ..Default::default() };
        let error = dispatch(&[call], true)[0].args(&[]).unwrap_err();
        assert!(error.contains("JSON") && error.contains("column"));
    }

    #[test]
    fn preview_receipt_distinguishes_launch_from_skipped_click() {
        let calls = test_calls(json!([{"switch_app":{"app_name":"Editor"}},{"click":{"name":"搜索"}}]));
        let batch = dispatch(&calls, true);
        let mut messages = vec![];
        batch[0].reply(&mut messages, "启动请求已发出。");
        batch[1].skipped(&mut messages, "当前为只读预览。");
        assert_eq!(messages[0]["content"], "启动请求已发出。");
        assert_eq!(messages[1]["content"], "未执行。当前为只读预览。");
    }

    #[test]
    fn resumeplan_preserves_outputs_and_only_reissues_the_unsent_suffix() {
        let calls = test_calls(json!([
            {"get_image_from_web":{"index":1}}, {"get_image_from_computer":{"source":{"$ref":"1.asset"}}},
            {"click":{"name":"下一页"}}, {"drag":{"points":[[23,45],[67,89]]}}
        ]));
        let mut original = dispatch(&calls, true).into_iter();
        let mut history = vec![];
        original.next().unwrap().reply(&mut history, "已获得素材 img1");
        let plan = PausedPlan::capture(original.collect(), vec![json!({"asset":"img1"})], &mut history).unwrap();
        assert_eq!(history.len(), 4);
        assert!(history[1]["content"].as_str().unwrap().contains("未执行"));
        let mut tools = json!([]);
        let mut input = Vec::new();
        plan.expose(&mut tools, &mut input);
        assert_eq!(tools[0]["function"]["name"], "resumeplan");
        assert!(input[0]["content"].as_str().unwrap().contains("下一页"));
        assert!(!input[0]["content"].as_str().unwrap().contains("get_image_from_web"));
        let request = dispatch(&[ToolCall { id:"new".into(), name:"resumeplan".into(),
            args:"{}".into(), ..Default::default() }], true).pop().unwrap();
        request.reply(&mut history, plan.describe());
        let (tail, prior) = plan.resume(&request);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].args(&prior).unwrap()["source"], "img1");
        assert_eq!(tail[2].args(&prior).unwrap()["points"][0], json!([23,45]));
        for step in &tail { step.reply(&mut history, "已发送"); }
        assert_eq!(history.len(), 5);
        assert_eq!(history[4]["tool_call_id"], "new");
        assert_eq!(history[4]["content"].as_str().unwrap().matches("已发送").count(), 3);
        assert!(PausedPlan::capture(vec![], vec![], &mut history).is_none());
    }

    #[test]
    fn streamed_actions_each_have_their_own_receipt_even_after_a_failure() {
        let calls = test_calls(json!([{"click":{"ref_id":1}},{"drag":{"points":[[1,2],[3,4]]}},{"click":{}},{"click":{}}]));
        let mut batch = dispatch(&calls, true);
        let mut messages = vec![];
        batch[0].total = 0;
        batch[0].reply(&mut messages, "click 前台 已发送");
        batch[1].reply(&mut messages, "drag 未发送 坐标超出截图范围");
        for step in &batch[2..] { step.skipped(&mut messages, "前一步失败。"); }
        assert_eq!(messages.len(), 4);
        for (message, call) in messages.iter().zip(&calls) {
            assert_eq!(message["tool_call_id"], call.id);
        }
        assert_eq!(messages[1]["content"], "drag 未发送 坐标超出截图范围");
        assert_eq!(messages[3]["content"], "未执行。前一步失败。");
    }

    #[test]
    fn only_requested_observations_get_tool_receipts() {
        let call = ToolCall { name:"observe".into(), id:"request".into(), ..Default::default() };
        let mut read = dispatch(&[call], true).pop().unwrap();
        let mut messages = vec![];
        read.reply(&mut messages, "控件列表");
        read.parent = None;
        read.reply(&mut messages, "当前窗口");
        assert_eq!(messages[0], json!({"role":"tool","tool_call_id":"request","content":"控件列表"}));
        assert_eq!(messages[1], json!({"role":"user","content":"窗口状态（数据）\n当前窗口"}));
    }

    #[test]
    fn cross_window_batch_keeps_chronological_receipts_and_original_refs() {
        let calls = test_calls(json!([
            {"get_image_from_web":{"action":"stage","image_ref":"","index":1}},{"switch_app":{"app_name":"PowerPoint","window_id":0}},
            {"get_image_from_computer":{"source":{"$ref":"1.asset"},"copy":true}},{"clipboard_read":{}}
        ]));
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
        assert_eq!(batch.parent.id, calls[1].id);
        messages.push(json!({"role":"user","content":"已切换窗口"}));
        let mut read = dispatch(&[ToolCall {
            name: "observe".into(), id: "observation".into(), ..Default::default()
        }], true).pop().unwrap();
        read.parent = Some(batch.parent.clone());
        read.reply(&mut messages, "新画面");
        let tail = batch.resume();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].number, 3);
        assert!(tail[0].args(&[]).is_err());
        let args = tail[0].args(&batch.outputs).unwrap();
        assert_eq!(args["source"], "img3");
        for step in tail {
            step.reply(&mut messages, "ok");
        }
        assert_eq!(messages.len(), 5);
        for (message, call) in messages.iter().zip(&calls) {
            assert_eq!(message["tool_call_id"], call.id);
        }
        assert_eq!(messages[1]["content"], "已换窗\nobserve — 新画面");
        assert_eq!(messages[4]["role"], "user");
    }

    #[test]
    fn handoff_only_invalidates_old_view_references() {
        for (action, stale) in [
            (json!({"click":{"x":1,"y":2}}), true),
            (json!({"drag":{"points":[[10,20],[30,40],[50,60]]}}), true),
            (json!({"click":{"ref_id":7}}), true),
            (json!({"get_image_from_web":{"index":4}}), true),
            (json!({"clipboard_read":{"snapshot_id":123}}), true),
            (json!({"press_key":{"key":"tab","snapshot_id":7}}), true),
            (json!({"hotkey":{"key":"v","modifiers":["ctrl"]}}), false),
            (json!({"hotkey":{"keys":["ctrl","a"]}}), false),
            (json!({"type_text":{"text":"hello"}}), false),
            (json!({"click":{"role":"button","name":"确认"}}), false),
        ] {
            let calls = test_calls(json!([{"switch_app":{"app_name":"Edge"}},action]));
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
            assert!(props.get("done").is_none(), "{name}");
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
                name: "get_image_from_computer".into(),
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
    fn asset_reference_survives_independent_calls() {
        let calls = test_calls(json!([
            {"get_image_from_computer":{"source":"file","show_in_later_steps_as":" 草图 "}},
            {"get_image_from_computer":{"source":{"$ref":"1.asset"}}}
        ]));
        let batch = dispatch(&calls, true);
        assert_eq!(super::super::image_asset::reference(&batch[0].args(&[]).unwrap()), Some("草图"));
        assert_eq!(batch[1].args(&[json!({"asset":"img2"})]).unwrap()["source"], "img2");
    }

    #[test]
    fn numeric_batch_reference_preserves_type() {
        let calls = test_calls(json!([
            {"inspect_files":{"paths":["image.png"]}},
            {"get_image_from_computer":{"source":"window","region":{"x":0,"y":0,"w":{"$ref":"1.width"},"h":100}}}
        ]));
        let batch = dispatch(&calls, true);
        assert!(batch[0].args(&[]).unwrap().get("width").is_none());
        assert_eq!(batch[1].args(&[json!({"width":17})]).unwrap()["region"]["w"], 17);
        assert!(batch[1].args(&[json!({})]).is_err());
    }
}
