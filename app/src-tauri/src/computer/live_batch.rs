//! Expand a Live run_steps tool sequence into the normal dispatcher.
//! Each window segment has a single reply in execution order.
use crate::llm::ToolCall;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) struct Step {
    pub index: usize,
    pub call: Box<ToolCall>,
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
    // Compare a single expanded action with the actual receipt. A resolved
    // control can differ from the description Qwen originally requested.
    pub(super) fn matches_receipt(&self, receipt: &Value) -> bool {
        let Ok(mut args) = self.args(&[]) else { return false };
        let mut action = if self.call.name == "run_steps" {
            let Some([step]) = args["steps"].as_array_mut().map(Vec::as_mut_slice) else { return false };
            step.take()
        } else {
            json!({(self.call.name.as_str()):args})
        };
        let Ok(Some((tool, params))) = super::actions::step_tool_and_params(&mut action) else { return false };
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
        tool == receipt["tool"] && *params == actual
    }

    // A wait supplies no new image. The following input still uses this batch's pixels.
    pub fn more_ui(&self, rest: &[Self]) -> bool {
        rest.iter().find(|s| s.call.name != "wait")
            .is_some_and(|s| s.index == self.index && s.call.name == "run_steps")
    }

    // Read once, after the last input or wait, on the resulting window.
    pub fn readback(&self, args: &mut Value) -> Option<Value> {
        let requested = match self.call.name.as_str() {
            "wait" => self.parent.as_ref()?.json().get("observe").cloned(),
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
                ("get_image_from_web", "image_ref") => !v.is_null() && v != "",
                ("clipboard_write", "files") => !v.is_null() && !v.as_array().is_some_and(Vec::is_empty),
                ("clipboard_write", "html" | "rtf" | "image_path" | "text") => !v.is_null() && v != "",
                _ => true,
            });
            fields.remove("responsive");
        }
        if self.number != 0 {
            resolve(&mut args, outputs)?;
        }
        if self.call.name == "get_image_from_computer" {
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

    pub fn skipped(&self, messages: &mut Vec<Value>, reported: &mut Option<usize>, reason: &str) {
        if self.number == 0 || reported.replace(self.index) != Some(self.index) {
            let scope = if self.number == 0 {
                String::new()
            } else if self.number != self.total {
                "本步及后续步骤".into()
            } else {
                action(&self.call.json()["steps"][0]).map(|name| format!("{name} ")).unwrap_or_default()
            };
            self.reply(messages, format!("{scope}未执行。{reason}"));
        }
    }

    pub fn reply(&self, messages: &mut Vec<Value>, content: impl AsRef<str>) {
        let text = content.as_ref();
        let Some(parent) = &self.parent else {
            messages.push(json!({"role":"user","content":format!("窗口状态（数据）\n{text}")}));
            return;
        };
        let id = &parent.id;
        let line = match (self.number, self.total) {
            _ if self.call.id == *id || ((self.number, self.total) == (1, 1) && parent.name != "resumeplan") => {
                messages.push(json!({"role":"tool","tool_call_id":id,"content":text}));
                return;
            }
            (0, _) => format!("{} — {text}", self.call.name),
            (n, _) if self.call.name == "run_steps" => format!("#{n} {text}"),
            (n, 0) => format!("#{n} {} — {text}", self.call.name),
            (n, total) => format!("{n}/{total} {} — {text}", self.call.name),
        };
        if (self.number != 1 || parent.name == "resumeplan")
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

// Keep the unissued calls in their original units and numbering. A later
// $ref can address results from either side of the interruption.
pub(super) struct PausedPlan {
    pub steps: Vec<Step>,
    pub outputs: Vec<Value>,
}

impl PausedPlan {
    pub fn capture(steps: Vec<Step>, outputs: Vec<Value>, messages: &mut Vec<Value>) -> Option<Self> {
        if steps.is_empty() { return None; }
        let mut reported = None;
        for step in &steps {
            step.skipped(messages, &mut reported, "收到用户补充，原计划已打断。");
        }
        Some(Self { steps, outputs })
    }

    pub fn expose(&self, tools: &mut Value, input: &mut Vec<Value>) {
        tools.as_array_mut().unwrap().push(crate::live::resume_tool());
        input.push(json!({"role":"user","content":format!("被打断的计划，以下步骤尚未发送\n{}", self.describe())}));
    }

    pub fn describe(&self) -> String {
        self.steps.iter().map(|step| {
            let args = step.call.json();
            if step.number > 0 && step.call.name == "run_steps" {
                format!("#{} {}", step.number, args["steps"][0])
            } else {
                format!("{} {args}", step.call.name)
            }
        }).collect::<Vec<_>>().join("\n")
    }

    pub fn resume(mut self, request: &Step) -> (Vec<Step>, Vec<Value>) {
        for (i, step) in self.steps.iter_mut().enumerate() {
            step.index = request.index;
            step.parent = request.parent.clone();
            step.call.id = format!("{}-{}", request.call.id, i + 1);
        }
        (self.steps, self.outputs)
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
pub(super) fn ui_action(name: &str) -> bool {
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
                        return ui_action(name) && s.get("args").is_none_or(Value::is_object);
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

fn action(step: &Value) -> Option<&str> {
    step["tool"].as_str().or_else(|| {
        let fields = step.as_object()?;
        let (name, params) = fields.iter().next()?;
        (fields.len() == 1 && name != "tool" && params.is_object()).then_some(name.as_str())
    })
}

fn parts(call: &ToolCall) -> Result<Option<Vec<ToolCall>>, String> {
    if call.name != "run_steps" {
        return Ok(None);
    }
    let mut args: Value = serde_json::from_str(&call.args).map_err(|e| format!("run_steps 参数 JSON 无效：{e}"))?;
    let Some(Value::Array(mut steps)) = args.as_object_mut().and_then(|m| m.remove("steps")) else {
        return Err("run_steps 缺少 steps 数组".into());
    };
    if steps.is_empty() {
        return Err("steps 不能为空".into());
    }
    if steps.len() > 64 {
        return Err("单批最多 64 步。".into());
    }
    let mut calls = Vec::with_capacity(steps.len());
    for i in 0..steps.len() {
        let mut step = steps[i].take();
        // A switch may defer application tool lookup, never script execution.
        if action(&step).is_some_and(super::live_context::script_tool)
            || step.as_object().is_some_and(|m| m.keys().any(|k| super::live_context::script_tool(k)))
        {
            return Err("Live 没有脚本或命令执行工具。".into());
        }
        // Flat Live steps use the same shorthand as the driver and native tools.
        if let Some(fields) = step.as_object_mut()
            && !fields.contains_key("args")
            && let Some(Value::String(name)) = fields.remove("tool")
        {
            let params = std::mem::take(fields);
            fields.insert(name, Value::Object(params));
        }
        let (tool, params) = if let Some(n) = action(&step).filter(|n| !ui_action(n)) {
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
    pub fn pause(mut self) -> PausedPlan {
        PausedPlan { steps: self.resume(), outputs: self.outputs }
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
            step.index = 0;
            let call = &step.call;
            let args = call.json();
            let stale = args.get("snapshot_id").is_some()
                || call.name == "run_steps" && uses_view(&args)
                || call.name == "get_image_from_web" && args.get("index").is_some();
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
                        parent: Some(parent.clone()),
                        call: Box::new(child),
                        number: i + 1,
                        total,
                        error: None,
                    });
                }
            }
            other => {
                out.push(Step {
                    index,
                    parent: Some(Arc::new(parent.clone())),
                    call: Box::new(parent.clone()),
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
    fn flat_steps_share_driver_and_native_dispatch() {
        let points = json!([[602,386],[586,440],[572,517]]);
        let call = ToolCall {
            name: "run_steps".into(),
            args: json!({"steps":[
                {"tool":"drag","points":points},
                {"tool":"click","name":"确定"},
                {"tool":"insert_picture","source":{"$ref":"1.asset"}},
                {"tool":"scroll","direction":"up","amount":2},
                {"tool":"scroll","direction":"down","amount":6}
            ]}).to_string(),
            ..Default::default()
        };
        let batch = dispatch(&[call], true);
        assert_eq!(batch[0].args(&[]).unwrap(), json!({"steps":[{"drag":{"points":points}}]}));
        assert_eq!(batch[1].args(&[]).unwrap(), json!({"steps":[{"click":{"name":"确定"}}]}));
        assert_eq!(batch[2].call.name, "insert_picture");
        assert_eq!(batch[2].args(&[json!({"asset":"img2"})]).unwrap(), json!({"source":"img2"}));
        assert_eq!(batch[3].args(&[]).unwrap()["steps"][0]["scroll"], json!({"direction":"up","amount":2}));
        assert_eq!(batch[4].args(&[]).unwrap()["steps"][0]["scroll"], json!({"direction":"down","amount":6}));
    }

    #[test]
    fn native_shorthand_never_inherits_driver_options() {
        let drag = json!({"drag":{"points":[[10,20],[15,35],[20,10]]}});
        let update = json!({"values":{"C1":"官网"}});
        let args = json!({"snapshot_id":7,"steps":[drag,{"sheet_update":update}]});
        let calls = [ToolCall {
            name: "run_steps".into(),
            args: args.to_string(),
            ..Default::default()
        }];
        let batch = dispatch(&calls, true);
        assert_eq!(batch[0].args(&[]).unwrap(), json!({"snapshot_id":7,"steps":[drag]}));
        assert_eq!(batch[1].call.name, "sheet_update");
        assert_eq!(batch[1].args(&[]).unwrap(), update);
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
        let call = ToolCall {
            name: "run_steps".into(),
            args: json!({"steps":[
                {"drag":{"points":[[800,480],[820,500],[800,480]]}},
                {"wait":{"ms":1000}}, {"click":{"x":1161,"y":111}}, {"wait":{"ms":1000}}
            ]}).to_string(),
            ..Default::default()
        };
        let steps = dispatch(&[call.clone(),call], true);
        assert!(steps[0].more_ui(&steps[1..]));
        assert!(!steps[2].more_ui(&steps[3..]));
        let mut click = steps[2].args(&[]).unwrap();
        from_pixels("run_steps", &mut click, (1600,1000));
        assert_eq!(click["steps"][0]["click"]["x"], 725.625);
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
                json!([{"tool":"click","name":"确定"},{"tool":"wait","ms":700}]),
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
    fn one_step_uses_the_batch_selector_and_original_receipt() {
        let target = json!({"name":"确定","role":"button"});
        let args = json!({"steps":[{"tool":"click","args":target}]});
        let batch = ToolCall { name:"run_steps".into(), id:"request".into(), args:args.to_string(), ..Default::default() };
        let step = dispatch(&[batch], true).pop().unwrap();
        let mut input = step.args(&[]).unwrap();
        assert_eq!(input, args);
        assert_eq!(step.readback(&mut input), Some(json!({})));
        assert_eq!(input["observe"], false);
        let mut messages = vec![];
        step.reply(&mut messages, "ok");
        assert_eq!(messages[0]["tool_call_id"], "request");
    }

    #[test]
    fn malformed_action_keeps_the_parse_error() {
        let call = ToolCall { name:"run_steps".into(), args:r#"{"steps":[{"tool":"click","x":395,135}]}"#.into(), ..Default::default() };
        let error = dispatch(&[call], true)[0].args(&[]).unwrap_err();
        assert!(error.contains("JSON") && error.contains("column"));
    }

    #[test]
    fn preview_receipt_distinguishes_launch_from_skipped_click() {
        let call = ToolCall { name:"run_steps".into(), id:"open".into(),
            args:json!({"steps":[{"tool":"switch_app","app_name":"Editor"},{"tool":"click","name":"搜索"}]}).to_string(),
            ..Default::default() };
        let batch = dispatch(&[call], true);
        let mut messages = vec![];
        batch[0].reply(&mut messages, "启动请求已发出。");
        batch[1].skipped(&mut messages, &mut None, "当前为只读预览。");
        assert_eq!(messages[0]["content"], "1/2 switch_app — 启动请求已发出。\n#2 click 未执行。当前为只读预览。");
    }

    #[test]
    fn resumeplan_preserves_outputs_and_only_reissues_the_unsent_suffix() {
        let call = ToolCall { id:"old".into(), name:"run_steps".into(), args:json!({"steps":[
            {"get_image_from_web":{"index":1}}, {"insert_picture":{"source":{"$ref":"1.asset"}}},
            {"click":{"name":"下一页"}}, {"drag":{"points":[[23,45],[67,89]]}}
        ]}).to_string(), ..Default::default() };
        let mut original = dispatch(&[call], true).into_iter();
        let mut history = vec![];
        original.next().unwrap().reply(&mut history, "已获得素材 img1");
        let plan = PausedPlan::capture(original.collect(), vec![json!({"asset":"img1"})], &mut history).unwrap();
        assert_eq!(history.len(), 1);
        assert!(history[0]["content"].as_str().unwrap().contains("未执行"));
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
        assert_eq!(tail[2].args(&prior).unwrap()["steps"][0]["drag"]["points"][0], json!([23,45]));
        for step in &tail { step.reply(&mut history, "已发送"); }
        assert_eq!(history.len(), 2);
        assert_eq!(history[1]["tool_call_id"], "new");
        assert_eq!(history[1]["content"].as_str().unwrap().matches("已发送").count(), 3);
        assert!(PausedPlan::capture(vec![], vec![], &mut history).is_none());
    }

    #[test]
    fn streamed_ui_receipts_keep_one_number_and_the_failure() {
        let call = ToolCall { name:"run_steps".into(), id:"request".into(),
            args:json!({"steps":[{"click":{"ref_id":1}},{"drag":{"points":[[1,2],[3,4]]}},{"click":{}},{"click":{}}]}).to_string(),
            ..Default::default() };
        let mut batch = dispatch(&[call], true);
        let mut messages = vec![];
        batch[0].total = 0;
        batch[0].reply(&mut messages, "click 前台 已发送");
        batch[1].reply(&mut messages, "drag 未发送 坐标超出截图范围");
        let mut reported = None;
        for step in &batch[2..] { step.skipped(&mut messages, &mut reported, "前一步失败。"); }
        assert_eq!(messages, [json!({"role":"tool","tool_call_id":"request",
            "content":"#1 click 前台 已发送\n#2 drag 未发送 坐标超出截图范围\n#3 本步及后续步骤未执行。前一步失败。"})]);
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
        let calls = [ToolCall {
            id: "real".into(),
            name: "run_steps".into(),
            args: json!({
              "steps":[{"get_image_from_web":{"action":"stage","image_ref":"","index":1}},{"switch_app":{"app_name":"PowerPoint","window_id":0}},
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
        read.parent = Some(batch.parent.clone());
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
            (json!({"tool":"drag","args":{"points":[[10,20],[30,40],[50,60]]}}), true),
            (json!({"tool":"click","args":{"ref_id":7}}), true),
            (json!({"get_image_from_web":{"index":4}}), true),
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
    fn asset_reference_survives_batch_expansion() {
        let calls=[ToolCall{id:"p".into(),name:"run_steps".into(),args:json!({"steps":[
            {"tool":"get_image_from_computer","args":{"source":"file","show_in_later_steps_as":" 草图 "}},{"tool":"insert_picture","args":{"source":{"$ref":"1.asset"}}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, true);
        assert_eq!(batch.len(), 2);
        assert_eq!(super::super::image_asset::reference(&batch[0].args(&[]).unwrap()), Some("草图"));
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
                args: json!({"steps":[{"get_image_from_web":{"index":1,"action":"stage","preview":true}}]})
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
            ["get_image_from_web", "slide_action", "insert_picture", "office_save"]
        );
        assert_eq!(result[0].args(&[]).unwrap()["index"], 1);
        assert_eq!(result[1].args(&[]).unwrap()["color"], "#163C83");
        assert_eq!(result[3].number, 3);
        assert_eq!(dispatch(&calls, false).len(), 2);
    }

    #[test]
    fn work_and_a_switch_can_share_a_batch() {
        let calls = [ToolCall {id:"plan".into(),name:"run_steps".into(),args:json!({"steps":[
            {"tool":"get_image_from_web","args":{"action":"stage","index":1}},
            {"tool":"switch_app","args":{"app_name":"PowerPoint"}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, true);
        let names: Vec<_> = batch.iter().map(|s| s.call.name.as_str()).collect();
        assert_eq!(names, ["get_image_from_web", "switch_app"]);
        assert_eq!(batch[1].args(&[]).unwrap()["app_name"], "PowerPoint");
    }
}
