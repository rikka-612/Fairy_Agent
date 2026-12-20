//! Expand a Live run_steps tool sequence into the normal dispatcher. The
//! provider still sees its original call and a single, ordered tool reply.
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

// Some models put the final report inside plan and close that object
// without closing the envelope. Only recover completed reporting fields.
// Never repair an executable call or infer success from a checklist.
fn report(call: &ToolCall) -> Value {
    let mut value = call.json();
    if call.name == "finish" {
        if value.is_null() && call.args.trim_end().ends_with('}') {
            value = serde_json::from_str(&format!("{}}}", call.args)).unwrap_or(Value::Null);
        }
        for key in ["summary", "incomplete", "status"] {
            if value.get(key).is_none() && value["plan"][key].is_string() {
                value[key] = value["plan"][key].clone();
            }
        }
    }
    value
}

impl Step {
    // Waiting changes when the batch result should be sampled. Keep the
    // driver's intermediate control refresh; defer the screen until the end.
    pub fn after_wait(&self, image: bool) -> Option<Value> {
        if self.call.name != "wait" { return None; }
        let parent = self.parent.json();
        if matches!(parent.get("observe"), Some(Value::Bool(false) | Value::Null)) {
            return None;
        }
        let mut read = json!({"include_screenshot":image});
        for field in ["include_screenshot", "query"] {
            if let Some(v) = parent["observe"].get(field) { read[field] = v.clone(); }
        }
        Some(read)
    }

    /// Inline bookkeeping belongs to the parent. It does not shift $ref
    /// indices, split a UI batch, or run twice for expanded tool sequences.
    pub fn plan(&self) -> Option<Value> {
        if self.number > 1 || !matches!(self.parent.name.as_str(), "run_steps" | "finish") {
            return None;
        }
        report(&self.parent)
            .get("plan")
            .filter(|v| !v.is_null())
            .cloned()
    }

    pub fn success(&self) -> Option<Value> {
        (self.number == 0 || self.number == self.total)
            .then(|| self.parent.json().get("on_success").cloned())
            .flatten()
    }

    #[cfg(test)]
    pub fn args(&self, outputs: &[Value]) -> Result<Value, String> {
        self.arguments(outputs, true)
    }
    pub fn arguments(&self, outputs: &[Value], image: bool) -> Result<Value, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut args = report(&self.call);
        // Some providers fill every unused variant of an optional union.
        // Empty placeholders are not additional clipboard payloads.
        if self.call.name == "clipboard_write" && let Some(fields) = args.as_object_mut() {
            fields.retain(|k,v| match k.as_str() {
                "files" => !v.is_null() && !v.as_array().is_some_and(Vec::is_empty),
                "html" | "rtf" | "image_path" | "text" => !v.is_null() && v != "",
                _ => true,
            });
        }
        if matches!(self.call.name.as_str(), "run_steps" | "finish")
            && let Some(params) = args.as_object_mut()
        {
            params.remove("plan");
            params.remove("responsive");
        }
        if let Some(params) = args.as_object_mut() {
            params.remove("on_success");
            if matches!(self.call.name.as_str(), "run_steps" | "observe") {
                params.remove("attention");
            }
        }
        if self.number != 0 {
            resolve(&mut args, outputs)?;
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
            // A window handoff inserts its own observe call and receipt.
            // Append to the original batch, never manufacture a second reply ID.
            && let Some(last) = messages.iter_mut().rev().find(|m|
                m["role"] == "tool" && m["tool_call_id"].as_str() == Some(id))
        {
            if let Value::String(s) = &mut last["content"] {
                s.push('\n');
                s.push_str(&line);
                return;
            }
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
    call.name == "run_steps" && call.json()["steps"].as_array().is_some_and(|steps|
        !steps.is_empty() && steps.iter().all(|s| {
            if let Some(name) = s["tool"].as_str() {
                return ui_action(name) && s["args"].is_object();
            }
            s.as_object().is_some_and(|m| m.iter().any(|(k,v)| ui_action(k) && v.is_object()))
        }))
}

pub(super) fn stream_prefix(mut call: ToolCall, tools: &Value, has_next: bool) -> Option<ToolCall> {
    if ui_prefix(&call) {
        let mut args = call.json();
        let steps = args["steps"].as_array_mut()?;
        if !has_next { steps.pop(); }
        if !(1..64).contains(&steps.len()) {return None;}
        call.args = args.to_string();
        return Some(call);
    }
    matches!(parts(&call,tools,false), Ok(Some(steps)) if !steps.is_empty() && steps.iter().all(|s|
        !matches!(s.name.as_str(),"run_steps"|"finish"|"ask_user"))).then_some(call)
}

fn parts(call: &ToolCall, tools: &Value, split_ui: bool) -> Result<Option<Vec<ToolCall>>, String> {
    if call.name != "run_steps" {
        return Ok(None);
    }
    let args = call.json();
    let Some(steps) = args["steps"].as_array() else {
        return Ok(None);
    };
    // The UI driver also advertises {name:{...}}. Models generalize this
    // notation to application tools. Normalize against the live catalog
    // before choosing a dispatcher so the UI driver never rejects them.
    let mut after_handoff = false;
    let canonical = steps
        .iter()
        .map(|step| {
            let deferred = after_handoff;
            after_handoff |= step["tool"].as_str().is_some_and(handoff)
                || step
                    .as_object()
                    .is_some_and(|m| m.len() == 1 && m.keys().any(|k| handoff(k)));
            let Some(fields) = step.as_object().filter(|m| m.len() == 1) else {
                return Cow::Borrowed(step);
            };
            let (name, params) = fields.iter().next().unwrap();
            if name != "tool"
                && !ui_action(name)
                && (deferred
                    || tools
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|t| t["function"]["name"].as_str() == Some(name.as_str())))
            {
                Cow::Owned(json!({"tool": name, "args": params}))
            } else {
                Cow::Borrowed(step)
            }
        })
        .collect::<Vec<_>>();
    let steps = &canonical;
    let name = |s: &Value| s["tool"].as_str().map(str::to_owned);
    if !split_ui && !steps
        .iter()
        .any(|s| name(s).is_some_and(|n| !ui_action(&n)))
    {
        return Ok(None);
    }
    if steps.len() > 64 {
        return Err("单批最多 64 步。".into());
    }
    let mut calls = Vec::with_capacity(steps.len());
    let ends_waiting = steps.last().is_some_and(|step| step["tool"] == "wait");
    let mut deferred = false;
    for (i, step) in steps.iter().enumerate() {
        let (tool, params) = match name(step) {
            Some(n) if !ui_action(&n) => {
                if !deferred
                    && !tools
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|t| t["function"]["name"] == n)
                {
                    return Err(format!(
                        "第 {} 步工具 {n} 当前不可用，整批尚未执行。",
                        i + 1
                    ));
                }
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
                if ends_waiting && ui["observe"].is_object() {
                    ui["observe"]["include_screenshot"] = json!(false);
                }
                ("run_steps".into(), ui)
            }
        };
        deferred |= handoff(&tool);
        calls.push(ToolCall {
            id: format!("{}-{}", call.id, i + 1),
            name: tool,
            args: params.to_string(),
            ..Default::default()
        });
    }
    Ok(Some(calls))
}

pub(super) fn handoff(tool: &str) -> bool {
    matches!(
        tool,
        "switch_app" | "open_app" | "focus_window" | "open_url" | "new_presentation" | "new_workbook"
    )
}

/// Only an explicit handoff can carry a suffix. The normal segment startup
/// binds, focuses and observes the destination before looking at this queue.
pub(super) struct Continuation {
    pub parent: ToolCall,
    pub outputs: Vec<Value>,
    pub proof: Proof,
    tail: Vec<ToolCall>,
}

impl Continuation {
    pub fn after(
        step: &Step,
        tail: impl Iterator<Item = Step>,
        outputs: Vec<Value>,
        proof: Proof,
    ) -> Option<Self> {
        if !handoff(&step.call.name) || step.number == 0 || step.number >= step.total {
            return None;
        }
        let tail = tail.map(|s| *s.call).collect::<Vec<_>>();
        (tail.len() + outputs.len() == step.total).then(|| Self {
            parent: (*step.parent).clone(),
            outputs,
            proof,
            tail,
        })
    }

    pub fn resume(&mut self, parent: &ToolCall) -> Vec<Step> {
        let parent = Arc::new(parent.clone());
        let done = self.outputs.len();
        let total = done + self.tail.len();
        std::mem::take(&mut self.tail)
            .into_iter()
            .enumerate()
            .map(|(i, call)| {
                // The previous view's selectors and ordinals cannot name controls
                // or images on an unseen page. Semantic document arguments (e.g.
                // slide number) are validated against the new bound document.
                let args = call.json();
                let stale = ui_action(&call.name)
                    || call.name == "run_steps"
                    || args.get("snapshot_id").is_some()
                    || call.name == "web_image" && args.get("index").is_some();
                Step {
                    index: 0,
                    parent: parent.clone(),
                    number: done + i + 1,
                    total,
                    request_frame: false,
                    call: Box::new(call),
                    error: stale.then(|| "换窗后需要用目标窗口的新画面和编号重新定位。".to_owned()),
                }
            })
            .collect()
    }
}

/// A verified effect at the end is necessary, but cannot turn earlier
/// unverified UI input, an opaque script or a failed edit into evidence.
#[derive(Default)]
pub(super) struct Proof {
    uncertain: bool,
    delivered: bool,
    clipboard: Option<u64>,
}
impl Proof {
    pub fn invalidate(&mut self) {
        self.uncertain = true;
    }
    pub fn record(&mut self, tool: &str, args: &Value, fields: &Value, native: bool) {
        // A focus-only handoff preserves prior evidence, but cannot create it.
        // The dispatcher rechecks the destination before accepting a report.
        if matches!(tool, "switch_app" | "focus_window") { return; }
        // A later clipboard inspection does not supersede a verified write
        // while the OS still reports that same clipboard generation.
        if tool == "clipboard_read" && self.clipboard.is_some() && self.delivered {
            self.uncertain |= fields["clipboard_generation"].as_u64() != self.clipboard;
            return;
        }
        if tool != "clipboard_read"
            && let Some(id) = fields["clipboard_generation"].as_u64()
        {
            self.clipboard = Some(id);
        }
        self.delivered = match tool {
            "image_asset" | "web_image" => {
                let copied = fields["clipboard_rgba_match"] == true;
                let saved = fields["file_bytes_match"] == true;
                (saved || copied)
                    && (args["copy"] != true || copied)
                    && (args.get("save_as").is_none() || saved)
            }
            "clipboard_write" => args.get("rtf").is_none() && args.get("html").is_none(),
            "document_output" => native && fields["output_verified"] == true,
            "office_save" | "document_save" => {
                native && fields["saved"] == true && fields["path"].is_string()
            }
            _ => native && fields["edit_verified"] == true,
        };
        let intermediate = handoff(tool)
            || matches!(
                tool,
                "observe" | "read_text" | "inspect_files" | "clipboard_read" | "update_plan"
            )
            || (matches!(tool, "web_image" | "image_asset")
                && fields["asset"].is_string()
                && args["copy"] != true
                && args.get("save_as").is_none()
                && (tool == "image_asset" || args["action"] == "stage"))
            || (native && !matches!(tool, "document_output" | "office_save" | "document_save"));
        self.uncertain |= !self.delivered && !intermediate;
    }

    pub fn verified(&self) -> bool {
        self.delivered && !self.uncertain
    }

    pub fn clipboard(&self) -> Option<u64> {
        self.clipboard
    }
}

pub(super) fn dispatch(calls: &[ToolCall], tools: &Value, direct: bool) -> Vec<Step> {
    dispatch_inner(calls, tools, direct, false)
}

pub(super) fn streamed(calls: &[ToolCall], tools: &Value) -> Vec<Step> {
    dispatch_inner(calls, tools, true, true)
}

fn dispatch_inner(calls: &[ToolCall], tools: &Value, direct: bool, streaming: bool) -> Vec<Step> {
    let mut out = Vec::with_capacity(calls.len());
    for (index, parent) in calls.iter().enumerate() {
        let batch = if direct {
            parts(parent, tools, streaming && index == 0)
        } else {
            Ok(None)
        };
        match batch {
            Ok(Some(children)) => {
                let parent = Arc::new(parent.clone());
                let total = children.len();
                let last_ui = children.iter().rposition(|c| c.name == "run_steps")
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

/// Surface tools supplied by the observed window first. Stable order within
/// each group keeps the catalog deterministic without inferring task intent.
pub(super) fn prioritize(tools: &mut Value, base: usize, browser: bool, handoff: bool) {
    let Some(list) = tools.as_array_mut() else {
        return;
    };
    for entry in list.iter_mut() {
        let f = &mut entry["function"];
        if matches!(
            f["name"].as_str(),
            Some(
                "run_steps"
                    | "web_image"
                    | "image_asset"
                    | "clipboard_write"
                    | "document_output"
                    | "office_save"
                    | "document_save"
            )
        ) {
            f["parameters"]["properties"]["on_success"] = json!({
                "type":"object","description":"预计成功后只差汇报时填写。回读成功自动结束，失败继续处理。合批只在最外层填写。",
                "properties":{"summary":{"type":"string","description":"简短说明已知结果，不预填未知事实"},
                    "all_done":{"type":"boolean","description":"本批成功即可完成整个清单，含同批 plan 中的所有要求"}},
                "required":["summary","all_done"]
            });
        }
    }
    let mut contextual = list
        .iter()
        .skip(base)
        .filter_map(|t| t["function"]["name"].as_str())
        .filter(|n| *n != "live_draw")
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if browser {
        contextual.extend(["web_image", "read_text", "browser_tab", "open_url"].map(String::from));
    }
    list.sort_by_key(|t| {
        let name = t["function"]["name"].as_str().unwrap_or_default();
        if name == "run_steps"
            || (handoff && matches!(name, "switch_app" | "insert_picture" | "image_asset"))
        {
            0
        } else if contextual.iter().any(|n| n == name) {
            1
        } else if matches!(
            name,
            "update_plan"
                | "new_presentation"
                | "new_workbook"
                | "observe"
                | "switch_app"
                | "clipboard_read"
                | "clipboard_write"
                | "inspect_files"
                | "finish"
        ) {
            2
        } else {
            3
        }
    });
    let Some(batch) = list
        .iter_mut()
        .find(|t| t["function"]["name"] == "run_steps")
    else {
        return;
    };
    let f = &mut batch["function"];
    let index = if contextual.is_empty() {
        String::new()
    } else {
        format!("当前窗口还提供 {}。", contextual.join("、"))
    };
    f["description"] = json!(format!(
        "连续调用多个工具或界面动作的首选。按顺序执行，一次返回所有回执。{index}可用 plan 同步更新待办，不占步骤序号。同一 Office 文档的编辑和保存步骤自动沿用本轮 snapshot_id，逐步核对，可合批提交。后续参数可引用本批已成功步骤的字段。换窗后可在同批继续调用目标工具，省略 snapshot_id。交付批次先写 steps 再附 on_success，单步也适用。失败或打断时保留已执行结果。"
    ));
    f["parameters"]["properties"]["observe"]["description"] = json!(
        "界面操作默认在末步带回窗口画面和控件变化。只需文本可传 include_screenshot=false。原生编辑自动回读，合批保存后直接看结果。"
    );
    let steps = &mut f["parameters"]["properties"]["steps"];
    let ui = steps["description"].as_str().unwrap_or_default();
    steps["description"] = json!(format!(
        r#"交付批次结构为 {{"steps":[{{"tool":"实际工具名","args":{{...}}}}],"on_success":{{"summary":"给用户的简短结果","all_done":true}}}}。跨工具示例：[{{"tool":"inspect_files","args":{{"paths":["~/Documents/notes.txt"]}}}},{{"tool":"clipboard_write","args":{{"files":[{{"$ref":"1.path"}}]}}}}]。1.path 表示第一步实际返回的路径。同批也可跨窗口引用实际返回的字段。纯界面步骤还可用以下简写。{ui}"#
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherits_only_a_missing_id_inside_the_original_batch() {
        let tools = json!([{"function":{"name":"sheet_format"}}]);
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
        let batch = dispatch(&calls, &tools, true);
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
        let batch = dispatch(&calls, &json!([]), true);
        assert_eq!(batch[0].args(&[]).unwrap(), args);
    }

    #[test]
    fn final_wait_moves_the_requested_view_and_preserves_explicit_opt_out() {
        let tools = json!([{"function":{"name":"wait"}}]);
        for observe in [json!({"query":"标题","include_screenshot":true}), json!(false)] {
            let call = ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[{"click":{}},{"wait":{"ms":700}}],
                    "observe":observe,"responsive":true}).to_string(),
                ..Default::default()
            };
            let steps = dispatch(&[call], &tools, true);
            let args = steps[0].args(&[]).unwrap();
            assert_ne!(args["observe"]["include_screenshot"], true);
            assert!(args.get("responsive").is_none());
            for default_image in [false, true] {
                assert_eq!(steps[1].after_wait(default_image), observe.is_object().then_some(observe.clone()));
            }
        }
    }

    #[test]
    fn frame_defaults_to_end_of_live_batch_and_respects_explicit_choice() {
        let tools = json!([{"function":{"name":"inspect_files"}}]);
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
        let steps = dispatch(&calls, &tools, true);
        let args = |n: usize| steps[n].args(&[]).unwrap();
        assert!(args(0).get("observe").is_none());
        assert_eq!(args(2)["observe"]["include_screenshot"], true);
        assert_eq!(args(3)["observe"]["include_screenshot"], false);
        assert_eq!(args(4)["observe"], false);
        assert_eq!(args(5)["observe"]["include_screenshot"], true);
        assert_eq!(steps[5].arguments(&[], false).unwrap()["observe"]["include_screenshot"], false);
        let requested = call(json!({"steps":[{"click":{}}],"observe":{"include_screenshot":true}}));
        let explicit = dispatch(&[requested], &tools, true);
        assert_eq!(explicit[0].arguments(&[], false).unwrap()["observe"]["include_screenshot"], true);
        let standard = dispatch(&calls[3..], &tools, false);
        assert!(standard[0].args(&[]).unwrap().get("observe").is_none());
    }

    #[test]
    fn cross_window_batch_keeps_one_reply_and_original_refs() {
        let tools = json!([{"function":{"name":"switch_app"}},{"function":{"name":"web_image"}}]);
        let calls = [ToolCall {
            id: "real".into(),
            name: "run_steps".into(),
            args: json!({
              "plan":{"items":["插图"]},"on_success":{"summary":"完成"},
              "steps":[{"web_image":{"action":"stage"}},{"switch_app":{"app_name":"PowerPoint"}},
              {"insert_picture":{"source":{"$ref":"1.asset"},"index":1}},{"tool":"office_save"}]
            })
            .to_string(),
            ..Default::default()
        }];
        let mut steps = dispatch(&calls, &tools, true).into_iter();
        let mut messages = vec![];
        let first = steps.next().unwrap();
        first.reply(&mut messages, "img3");
        let switch = steps.next().unwrap();
        switch.reply(&mut messages, "已换窗");
        let mut batch = Continuation::after(
            &switch,
            steps,
            vec![json!({"asset":"img3"}), json!({})],
            Proof::default(),
        )
        .unwrap();
        messages.push(json!({"role":"tool","tool_call_id":"observation","content":"新画面"}));
        let tail = batch.resume(&calls[0]);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].number, 3);
        assert!(tail[0].plan().is_none() && tail[0].success().is_none());
        assert!(tail[0].args(&[]).is_err());
        let mut args = tail[0].args(&batch.outputs).unwrap();
        assert_eq!(args["source"], "img3");
        assert!(tail[0].inherit_snapshot(&mut args, Some(2000001)));
        assert_eq!(tail[1].success().unwrap()["summary"], "完成");
        for step in tail {
            step.reply(&mut messages, "ok");
        }
        assert_eq!(messages.len(), 2);
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("4/4 office_save")
        );
        assert_eq!(messages[1]["content"], "新画面");
    }

    #[test]
    fn old_coordinates_snapshots_and_image_ordinals_cannot_move_to_new_window() {
        let tools = json!([{"function":{"name":"switch_app"}}]);
        for stale in [
            json!({"click":{"x":1,"y":2}}),
            json!({"web_image":{"index":4}}),
            json!({"office_save":{"snapshot_id":123}}),
        ] {
            let calls = [ToolCall {
                name: "run_steps".into(),
                args: json!({"steps":[
                {"switch_app":{"app_name":"Edge"}},stale]})
                .to_string(),
                ..Default::default()
            }];
            let mut steps = dispatch(&calls, &tools, true).into_iter();
            let switch = steps.next().unwrap();
            let mut batch =
                Continuation::after(&switch, steps, vec![json!({})], Proof::default()).unwrap();
            assert!(batch.resume(&calls[0])[0].args(&batch.outputs).is_err());
        }
    }

    #[test]
    fn clipboard_read_preserves_only_the_generation_actually_verified() {
        let mut proof = Proof::default();
        proof.record(
            "image_asset",
            &json!({"copy":true}),
            &json!({"clipboard_rgba_match":true,"clipboard_generation":73}),
            false,
        );
        proof.record(
            "clipboard_read",
            &json!({}),
            &json!({"clipboard_generation":73}),
            false,
        );
        assert!(proof.verified());
        proof.record(
            "clipboard_read",
            &json!({}),
            &json!({"clipboard_generation":74}),
            false,
        );
        assert!(!proof.verified());
    }

    #[test]
    fn clipboard_placeholders_are_not_alternative_payloads() {
        let mut call=ToolCall { name:"clipboard_write".into(), ..Default::default() };
        for text in ["", "a b", " "] {
            call.args=json!({"html":"","rtf":null,"files":[],"image_path":"","text":text}).to_string();
            let steps=dispatch(&[call.clone()], &json!([]),true);
            let args=steps[0].args(&[]).unwrap();
            assert_eq!(args.get("text").and_then(Value::as_str), (!text.is_empty()).then_some(text));
            assert!(args.get("files").is_none() && args.get("rtf").is_none());
        }
    }

    #[test]
    fn changing_focus_preserves_a_delivery_but_does_not_prove_it() {
        let mut p = Proof::default();
        p.record("switch_app",&json!({}),&json!({}),false);
        assert!(!p.verified());
        p.record("clipboard_write",&json!({"text":"content"}),&json!({"clipboard_generation":2}),false);
        p.record("switch_app",&json!({}),&json!({}),false);
        assert!(p.verified());
        assert_eq!(p.clipboard(), Some(2));
        p.record("open_url",&json!({}),&json!({}),false);
        assert!(!p.verified());
    }

    #[test]
    fn only_native_readback_certifies_an_edit_and_never_a_save() {
        let mut proof = Proof::default();
        let fields = json!({"edit_verified":true});
        proof.record("word_update", &json!({}), &fields, false);
        assert!(!proof.verified());
        let mut proof = Proof::default();
        proof.record("word_update", &json!({}), &fields, true);
        assert!(proof.verified());
        proof.record("office_save", &json!({}), &fields, true);
        assert!(!proof.verified());
    }

    #[test]
    fn conditional_completion_requires_a_verified_delivery() {
        let args = json!({"action":"copy","on_success":{"summary":"已复制"}});
        let calls = [ToolCall {
            name: "web_image".into(),
            args: args.to_string(),
            ..Default::default()
        }];
        let steps = dispatch(&calls, &json!([]), true);
        assert_eq!(steps[0].args(&[]).unwrap(), json!({"action":"copy"}));
        assert_eq!(steps[0].success().unwrap()["summary"], "已复制");
        let mut proof = Proof::default();
        proof.record("switch_app", &json!({}), &json!({}), false);
        proof.record(
            "web_image",
            &args,
            &json!({"clipboard_rgba_match":true}),
            false,
        );
        assert!(proof.verified());
        proof.record("run_command", &json!({}), &json!({}), false);
        proof.record(
            "office_save",
            &json!({}),
            &json!({"saved":true,"path":"x"}),
            true,
        );
        assert!(!proof.verified());
        for (name, fields) in [
            ("document_output", json!({"output_verified":false})),
            ("office_save", json!({"saved":true})),
            ("web_image", json!({"asset":"img1"})),
        ] {
            let mut proof = Proof::default();
            proof.record(name, &args, &fields, true);
            assert!(!proof.verified());
        }
    }

    #[test]
    fn handoff_surfaces_the_destination_and_preserves_general_tools() {
        let mut catalog = json!(
            [
                "run_command",
                "web_image",
                "switch_app",
                "run_steps",
                "insert_picture"
            ]
            .map(|name| json!({"function":{"name":name}}))
        );
        prioritize(&mut catalog, 4, true, true);
        let names: Vec<_> = catalog
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(&names[..3], &["switch_app", "run_steps", "insert_picture"]);
        assert!(names.contains(&"run_command") && names.contains(&"web_image"));
    }

    #[test]
    fn live_finish_recovers_nested_report_without_repairing_operations() {
        let mut call = ToolCall {
            name: "finish".into(),
            args: r#"{"plan":{"items":[],"summary":"已保存","incomplete":"尚未导出"}"#.into(),
            ..Default::default()
        };
        let result = report(&call);
        assert_eq!(result["summary"], "已保存");
        assert_eq!(result["incomplete"], "尚未导出");
        call.name = "run_steps".into();
        assert_eq!(report(&call), Value::Null);
        call.name = "finish".into();
        call.args = r#"{"plan":{"items":[],"summary":"已保"#.into();
        assert_eq!(report(&call), Value::Null);
    }

    #[test]
    fn inline_plan_does_not_take_a_step_or_change_references() {
        let tools =
            json!([{"function":{"name":"image_asset"}},{"function":{"name":"insert_picture"}}]);
        let calls=[ToolCall{id:"p".into(),name:"run_steps".into(),args:json!({"plan":{"goal":"g","items":["i"]},"steps":[
            {"tool":"image_asset","args":{"source":"file"}},{"tool":"insert_picture","args":{"source":{"$ref":"1.asset"}}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, &tools, true);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].plan().unwrap()["goal"], "g");
        assert!(batch[1].plan().is_none());
        assert_eq!(
            batch[1].args(&[json!({"asset":"img2"})]).unwrap()["source"],
            "img2"
        );
    }

    #[test]
    fn appended_slide_number_is_a_numeric_batch_reference() {
        let tools = json!([{"function":{"name":"slide_action"}},{"function":{"name":"slide_draw"}}]);
        let call = ToolCall {
            name: "run_steps".into(),
            args: json!({"steps":[
                {"slide_action":{"action":"blank"}},
                {"slide_draw":{"slide":{"$ref":"1.slide"},"objects":[]}}
            ]}).to_string(),
            ..Default::default()
        };
        let batch = dispatch(&[call], &tools, true);
        assert!(batch[0].args(&[]).unwrap().get("slide").is_none());
        assert_eq!(batch[1].args(&[json!({"slide":17})]).unwrap()["slide"], 17);
        assert!(batch[1].args(&[json!({})]).is_err());
    }

    #[test]
    fn live_desktop_shorthand_reaches_native_tools_with_original_arguments() {
        let tools = json!([{"function":{"name":"web_image"}},{"function":{"name":"slide_action"}},
            {"function":{"name":"insert_picture"}},{"function":{"name":"office_save"}}]);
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
        let result = dispatch(&calls, &tools, true);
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
        assert_eq!(dispatch(&calls, &tools, false).len(), 2);
    }

    #[test]
    fn plan_can_share_a_batch_with_work_and_a_switch() {
        let tools = json!([{"function":{"name":"update_plan"}},{"function":{"name":"web_image"}},
            {"function":{"name":"switch_app"}}]);
        let calls = [ToolCall {id:"plan".into(),name:"run_steps".into(),args:json!({"steps":[
            {"tool":"update_plan","args":{"goal":"交付文稿","items":[{"task":"取图","status":"in_progress"}]}},
            {"tool":"web_image","args":{"action":"stage","index":1}},
            {"tool":"switch_app","args":{"app_name":"PowerPoint"}}
        ]}).to_string(),..Default::default()}];
        let batch = dispatch(&calls, &tools, true);
        let names: Vec<_> = batch.iter().map(|s| s.call.name.as_str()).collect();
        assert_eq!(names, ["update_plan", "web_image", "switch_app"]);
        assert_eq!(batch[2].args(&[]).unwrap()["app_name"], "PowerPoint");
    }
}
