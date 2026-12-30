//! One local MCP process per macOS desktop task. No input retry after a lost reply.
use super::super::{is_desktop_name, screen_rect_to_norm, until_stopped};
use super::*;
use crate::computer::live_stream::Cadence;
use crate::computer::{live_ocr, live_vision::{ClickControls, ClickFrame, ClickRead}};
use serde_json::json;
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

#[path = "live_click.rs"]
mod live_click;

const CUA_MAX_ELEMENTS: usize = 250;
pub(in crate::computer) enum ClickTarget {
    Window(Option<Value>),
    Taskbar(WindowTarget, UiElement),
    AlreadyApplied,
}

fn point_click(params: &mut serde_json::Map<String, Value>, x: f64, y: f64, count: Option<usize>) {
    params.remove("name");
    params.remove("role");
    params.insert("x".into(), json!(x * 1000.));
    params.insert("y".into(), json!(y * 1000.));
    if let Some(count) = count { params.insert("count".into(), json!(count)); }
}

fn text_click(obs: &Observation, params: &mut serde_json::Map<String, Value>, hit: &live_ocr::Hit<'_>, count: Option<usize>) -> Value {
    point_click(params, hit.x, hit.y, count);
    let mut receipt = json!({"window":obs.target.id,"pid":obs.target.pid,"role":"屏幕文字",
        "label":hit.label,"x":params["x"],"y":params["y"]});
    if hit.line != hit.label { receipt["ocr_line"] = json!(hit.line); }
    receipt
}

fn control_point(params: &mut serde_json::Map<String, Value>, element: &UiElement) -> Result<(), String> {
    let (x, y, w, h) = element.frame.ok_or("控件没有可点击的窗口位置")?;
    params.remove("element_token");
    params.remove("name");
    params.remove("role");
    params.insert("x".into(), json!(x as f64 + w as f64 / 2.));
    params.insert("y".into(), json!(y as f64 + h as f64 / 2.));
    Ok(())
}

#[cfg(windows)]
fn referenced_click(obs: &Observation, args: &Value) -> Result<Value, ActionResult> {
    let element = obs.elements.iter().find(|e| match args["element_token"].as_str() {
        Some(token) => e.identity.token() == token,
        None => Some(e.id as u64) == args["ref_id"].as_u64(),
    }).ok_or_else(|| invalid("请用最新 observe 的控件编号"))?;
    let mut params = args.clone();
    control_point(params.as_object_mut().unwrap(), element).map_err(invalid)?;
    Ok(params)
}

fn click_choices(
    elements: &[UiElement], hits: &[live_ocr::Hit<'_>], geometry: WindowGeometry, taskbar: Option<&[(WindowTarget, UiElement)]>,
) -> Vec<Value> {
    let controls = elements.iter().map(|e| {
        let mut label = format!("{} {}", e.role, e.label);
        if taskbar.is_some() && let Some((x, y, w, h)) = e.frame {
            label.push_str(&format!(" ({},{}) {}", x + w/2, y + h/2, e.actions.join(",")));
        }
        (e.id.to_string(), label)
    });
    let text = live_ocr::labels(hits, geometry).into_iter().map(|(id, label)| (format!("ocr{id}"), label));
    let buttons = taskbar.unwrap_or_default().iter().map(|(_, b)| (format!("t{}", b.id), format!("任务栏按钮「{}」", b.label)));
    let mut groups = Vec::new();
    append_choices(&mut groups, controls.chain(text).chain(buttons));
    groups
}

fn append_choices(groups: &mut Vec<Value>, targets: impl Iterator<Item=(String, String)>) {
    for (id, label) in targets {
        // SystemOne allows 255 choices per question, including "none".
        if groups.last().is_none_or(|g| g.as_object().unwrap().len() == 255) {
            groups.push(json!({"none":"没有匹配的目标"}));
        }
        groups.last_mut().unwrap()[id] = Value::String(label);
    }
}

#[cfg(any(windows, test))]
fn add_gallery(state: &mut Value, targets: &mut Vec<Value>, image: String, regions: &[[f64; 4]]) {
    append_choices(targets, regions.iter().enumerate().map(|(index, &[x, y, _, _])| {
        let i = index + 1;
        (format!("v{i}"), format!("({:.0},{:.0})", x * 1000., y * 1000.))
    }));
    *state = json!([{"type":"text","text":state.take()},{"type":"image","image_url":image}]);
}

fn selected_click(
    obs: &Observation, params: &mut serde_json::Map<String, Value>, elements: &[UiElement],
    hits: &[live_ocr::Hit<'_>], choice: &str, count: Option<usize>, local: bool,
) -> Result<Option<Value>, String> {
    if let Some(index) = choice.strip_prefix("ocr") {
        return Ok(index.parse::<usize>().ok().and_then(|i| hits.get(i))
            .map(|hit| text_click(obs, params, hit, count)));
    }
    let Some(control) = choice.parse::<usize>().ok().and_then(|id| elements.iter().find(|e| e.id == id))
        else { return Ok(None) };
    control_click(obs, params, control, count, local).map(Some)
}

fn control_click(
    obs: &Observation, params: &mut serde_json::Map<String, Value>, control: &UiElement, count: Option<usize>, local: bool,
) -> Result<Value, String> {
    if local {
        control_point(params, control)?;
    } else {
        params.remove("name");
        params.remove("role");
        params.insert("element_token".into(), json!(control.identity.token()));
    }
    if let Some(count) = count { params.insert("count".into(), json!(count)); }
    Ok(json!({"window":obs.target.id,"pid":obs.target.pid,"role":control.role,
        "label":control.label,"frame":control.frame}))
}

#[cfg(any(windows, test))]
fn gallery_click(
    obs: &Observation, params: &mut serde_json::Map<String, Value>, regions: &[[f64; 4]],
    choice: &str, count: usize,
) -> Option<(Value, usize)> {
    let id = choice.strip_prefix('v')?.parse::<usize>().ok()?;
    let index = id.checked_sub(1)?;
    let &[x, y, _, _] = regions.get(index)?;
    point_click(params, x, y, Some(count));
    Some((json!({"window":obs.target.id,"pid":obs.target.pid,"role":"图册区域",
        "label":format!("图册第{id}格"),"x":params["x"],"y":params["y"]}), index))
}

fn click_questions<'a>(
    ids: &'a [String], targets: Vec<Value>, state: &mut Value, source: Option<&str>,
) -> Vec<(&'a str, &'static str, Value)> {
    let question = if source == Some("gallery") {
        "第一张图是图册，各格上方是编号，下方是截图。每项列出该格在原图中的中心位置。本次点击目标对应哪一项？none 表示图册中没有该目标。"
    } else if source.is_some() {
        "本组哪个选项是本次指定的点击目标？none 表示本组没有该目标。"
    } else {
        "哪个控件或屏幕文字与本次点击目标匹配？"
    };
    let mut questions: Vec<_> = ids.iter().zip(targets)
        .map(|(id, choices)| (id.as_str(), question, choices)).collect();
    let context = if state.is_array() { &mut state[0]["text"] } else { state };
    if ids.len() > 1 {
        // Share the labels across questions so SystemOne can select both the
        // group and the target in one request, without repeating the labels.
        let mut groups = json!({"none":"没有匹配的目标"});
        for (group, _, choices) in &mut questions {
            groups[*group] = Value::Null;
            let labels = choices.take();
            for id in labels.as_object().unwrap().keys() { choices[id] = Value::Null; }
            context["候选组"][*group] = labels;
        }
        questions.push(("group", "本次点击目标在哪个候选组？", groups));
    }
    if source.is_some() && !context["本次点击目标"]["count"].is_u64() {
        questions.push(("count", "本次点击目标对应的操作是什么？", json!({"单击":null,"双击":null})));
    }
    questions
}

fn click_answer(answers: &Value) -> Result<&str, String> {
    let group = answers.get("group").map_or(Some("window0"), Value::as_str).ok_or("SystemOne 未返回候选组")?;
    if group == "none" { return Ok("none"); }
    answers[group].as_str().ok_or_else(|| "SystemOne 未返回选择".into())
}

async fn live_choice(
    st: &crate::App, route: &crate::config::ProviderAccount, trace: crate::live::trace::Trace<'_>,
    mut state: Value, targets: Vec<Value>, source: Option<&str>,
) -> Result<Value, String> {
    let ids: Vec<_> = (0..targets.len()).map(|i| format!("window{i}")).collect();
    let questions = click_questions(&ids, targets, &mut state, source);
    st.llm.system_choices(route, trace, &questions, state).await
}

fn same_control(previous: &Value, selected: &Value) -> bool {
    previous["control"] == *selected
}
#[cfg(target_os = "macos")]
const MOD_KEY: &str = "cmd";
#[cfg(windows)]
const MOD_KEY: &str = "ctrl";

pub(crate) struct BatchOutcome {
    pub(crate) ok: bool,
    pub(crate) text: String,
    rejected_before_execution: bool,
    pub(crate) expect_passed: bool,
    pub(crate) observation: Option<Observation>,
}

impl BatchOutcome {
    fn unsent(text: String, prior_input: bool) -> Self {
        Self { ok: false, text, rejected_before_execution: !prior_input, expect_passed: false, observation: None }
    }

    fn parse(obs: &Observation, geometry: WindowGeometry, mut reply: Value) -> Self {
        let mut text = content_text(&reply);
        let state = &reply["structuredContent"];
        if text.is_empty() {
            text = state.to_string();
        } else if let Some(steps) = state["steps"].as_array().filter(|steps| steps.len() > 1) {
            use std::fmt::Write;
            text.push_str("\n驱动返回的逐步明细");
            for (i, step) in steps.iter().enumerate() {
                let _ = write!(text, "\n第 {} 步：{step}", i + 1);
            }
        }
        let ok = reply["isError"] != true && state["ok"] == true && state["failed_step"].is_null();
        let rejected_before_execution = state["code"] == "invalid_batch" && state["executed"] == 0;
        // An earlier postcondition cannot attest to later actions.
        let expect_passed = ok && state["steps"].as_array().and_then(|steps| steps.last())
            .and_then(|step| step["expect"].as_array())
            .is_some_and(|checks| !checks.is_empty() && checks.iter().all(|c| c["ok"] == true));
        // A partially executed batch can still carry a useful same-window read.
        let observation = if state["observation"]["ok"] == true {
            let fresh = reply["structuredContent"]["observation"]["state"].take();
            reply["structuredContent"] = fresh;
            parse_observation(obs.target, geometry, reply, Some(obs), false).ok()
        } else {
            None
        };
        Self { ok, text, rejected_before_execution, expect_passed, observation }
    }

    pub(crate) fn apply(self, progress: &mut super::super::progress::Progress,
        last: &mut Option<Observation>, snapshot_id: &mut u64) -> (bool, String) {
        if self.rejected_before_execution {
            return (false, self.text);
        }
        progress.record_batch(self.ok, self.observation.is_some(), self.expect_passed);
        let mut text = self.text;
        *last = self.observation;
        if let Some(fresh) = last {
            *snapshot_id += 1;
            fresh.snapshot_id = *snapshot_id;
            text.push_str(&format!("\n最新 snapshot_id: {snapshot_id}"));
        }
        (self.ok, text)
    }
}

struct GuardedBatchReceipts {
    total: usize,
    reported: usize,
    text: String,
}

impl GuardedBatchReceipts {
    fn new(total: usize) -> Self {
        Self { total, reported: 0, text: String::new() }
    }

    fn record(&mut self, tool: &str, status: &str, detail: &str) {
        use std::fmt::Write;
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.reported += 1;
        if self.total == 1 {
            let _ = write!(self.text, "{tool} {status} ");
        } else {
            let _ = writeln!(self.text, "第 {}/{} 步（{tool}，{status}）", self.reported, self.total);
        }
        self.text.push_str(detail);
    }

    fn record_reply(&mut self, tool: &str, result: &BatchOutcome) {
        let status = if result.expect_passed {
            "驱动返回成功，状态核对通过"
        } else if result.ok {
            "驱动返回成功"
        } else if result.rejected_before_execution {
            "驱动拒绝，未执行"
        } else {
            "驱动返回失败"
        };
        self.record(tool, status, &result.text);
    }

    fn stop_message(&self, tool: &str, status: &str, detail: &str) -> String {
        let mut report = Self {
            total: self.total,
            reported: self.reported,
            text: self.text.clone(),
        };
        report.record(tool, status, detail);
        report.into_text()
    }

    fn into_text(mut self) -> String {
        if self.reported < self.total {
            use std::fmt::Write;
            let next = self.reported + 1;
            if next == self.total {
                let _ = write!(self.text, "\n第 {next} 步未发送。");
            } else {
                let _ = write!(self.text, "\n第 {next} 至 {} 步未发送。", self.total);
            }
        }
        self.text
    }

    fn finish(mut self, tool: &str, mut result: BatchOutcome) -> BatchOutcome {
        if self.total == 1 { return result; }
        let had_prior_input = self.reported > 0;
        self.record_reply(tool, &result);
        result.text = self.into_text();
        // Rejection of a later call does not undo the preceding inputs.
        result.rejected_before_execution &= !had_prior_input;
        result
    }
}

fn executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    #[cfg(target_os = "macos")]
    let (root, rel) = {
        let root = if dir.ends_with("Contents/MacOS") {
            dir.parent()?.join("Resources")
        } else if cfg!(debug_assertions) {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        } else {
            return None;
        };
        (root, "cua/fairy-cua-driver")
    };
    #[cfg(windows)]
    let (root, rel) = {
        let candidate = dir.join("cua/fairy-cua-driver.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
        let root = if cfg!(debug_assertions) {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        } else {
            dir.to_path_buf()
        };
        (root, "cua/fairy-cua-driver.exe")
    };
    let path = root.join(rel);
    path.is_file().then_some(path)
}

#[derive(Clone, Default)]
pub(crate) struct Driver {
    client: Arc<Mutex<Option<Client>>>,
}

struct Client {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    id: u64,
}

impl Client {
    async fn start(path: &Path) -> io::Result<Self> {
        let mut cmd = Command::new(path);
        cmd.env_clear();
        #[cfg(target_os = "macos")]
        let env_keys: &[&str] = &["HOME", "TMPDIR", "USER", "LANG", "__CF_USER_TEXT_ENCODING"];
        #[cfg(windows)]
        let env_keys: &[&str] = &[
            "SYSTEMROOT",
            "WINDIR",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "PATH",
            "COMSPEC",
            "ProgramData",
        ];
        for key in env_keys {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        let mut child = cmd
            .args(["mcp", "--direct", "--glide-ms", "160"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut client = Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            _child: child,
            id: 0,
        };
        client
            .rpc(
                "initialize",
                json!({
                    "protocolVersion":"2025-06-18", "capabilities":{},
                    "clientInfo":{"name":"Fairy","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        client
            .stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n")
            .await?;
        Ok(client)
    }

    async fn rpc(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.id += 1;
        let mut bytes = serde_json::to_vec(&json!({
            "jsonrpc":"2.0","id":self.id,"method":method,"params":params
        }))?;
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await?;
        loop {
            bytes.clear();
            (&mut self.stdout).take(32 * 1024 * 1024).read_until(b'\n', &mut bytes).await?;
            if bytes.last() != Some(&b'\n') {
                return Err(io::Error::other("驱动断开或回包过大"));
            }
            let mut msg: Value = serde_json::from_slice(&bytes)?;
            if msg.get("id").is_none() {
                continue;
            }
            if msg["id"] != self.id || !msg["result"].is_object() {
                return Err(io::Error::other("驱动协议异常"));
            }
            return Ok(msg["result"].take());
        }
    }

    async fn call(&mut self, name: &str, arguments: Value) -> io::Result<Value> {
        self.rpc("tools/call", json!({"name":name,"arguments":arguments})).await
    }
}

fn unsupported(message: &str) -> ActionResult {
    background_unsupported(format!("Cua Driver：{message}"))
}

#[derive(Clone, Default)]
pub(crate) struct Capture {
    pub(crate) received: Option<std::time::Instant>,
    pub(crate) original: Option<Arc<image::DynamicImage>>,
    pub(in crate::computer) click_frame: Option<Arc<ClickFrame>>,
    full_tree: bool,
    // A silent driver refresh replaces the capture ID, not the model's pixel space.
    pub(in crate::computer) bound_pixels: Option<(u32, u32)>,
    id: String,
    width: u64,
    height: u64,
    bounds: Option<(f64, f64, f64, f64)>,
}

impl Capture {
    pub(in crate::computer) fn window_pixels(&self) -> Option<(u32, u32)> {
        self.original.as_deref().map(crate::computer::live_vision::frame_size).or(self.bound_pixels)
    }

    pub(in crate::computer) fn pixel_size(&self) -> Option<(u64, u64)> {
        (self.width > 0 && self.height > 0 && !self.id.is_empty()).then_some((self.width, self.height))
    }
}

// A local preview spans the window. A driver screenshot can omit its borders.
fn pointer_geometry(obs: &Observation, mut current: WindowGeometry) -> WindowGeometry {
    if obs.capture.window_pixels().is_none() && let Some((x, y, w, h)) = obs.capture.bounds {
        current.rect = (x + current.rect.0 - obs.geometry.rect.0, y + current.rect.1 - obs.geometry.rect.1, w, h);
    }
    current
}

impl Observation {
    pub(in crate::computer) fn same_window(&self, other: &Self) -> bool {
        self.target == other.target && self.geometry == other.geometry
    }

    // Inverse of the pointer mapping, including a driver image cropped to its client area.
    fn screenshot_point(&self, (x, y): (f64, f64)) -> (i32, i32) {
        let (left, top, width, height) = pointer_geometry(self, self.geometry).rect;
        let (w, h) = self.live_size();
        (((x - left) * w as f64 / width).round() as i32, ((y - top) * h as f64 / height).round() as i32)
    }

    pub(in crate::computer) fn live_rect(&self, (x, y, w, h): (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        let point = |x, y| self.screenshot_point(norm_to_screen(self.geometry.rect, x as f64, y as f64));
        let (left, top) = point(x, y);
        let (right, bottom) = point(x + w, y + h);
        (left, top, right - left, bottom - top)
    }
}

fn image(reply: &Value) -> Result<String, String> {
    reply["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|part| {
            let mime = part["mimeType"].as_str()?;
            let data = part["data"].as_str()?;
            (!data.is_empty() && matches!(mime, "image/png" | "image/jpeg")).then(|| format!("data:{mime};base64,{data}"))
        })
        .ok_or_else(|| "Cua Driver 未返回截图，请检查 Fairy 的屏幕录制权限".into())
}

pub(crate) fn content_text(reply: &Value) -> String {
    reply["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn target_args(target: WindowTarget) -> Value {
    json!({"pid":target.pid,"window_id":target.id})
}

// Long form, shorthand, checks and the trailing read all inherit the same window.
fn bind_batch(value: &mut Value, obs: &Observation, foreground: &mut bool) -> Result<(), String> {
    let object = match value {
        Value::Array(items) => return items.iter_mut().try_for_each(|item| bind_batch(item, obs, foreground)),
        Value::Object(object) => object,
        _ => return Ok(()),
    };
    *foreground |= object.get("delivery_mode").is_some_and(|mode| mode == "foreground");
    if let Some(pid) = object.get("pid") {
        if pid != &json!(obs.target.pid) {
            return Err("不允许跨进程操作".into());
        }
    }
    if let Some(window_id) = object.get("window_id") {
        if window_id != &json!(obs.target.id) {
            return Err("不允许跨窗口操作".into());
        }
    }
    if let Some(app) = object.remove("app") {
        if !app.as_str().is_some_and(|name| !name.is_empty() && super::super::norm_app(name) == super::super::norm_app(&obs.app_name)) {
            return Err("不允许跨应用操作".into());
        }
    }
    if object.remove("window").is_some_and(|title| title != obs.window_title) {
        return Err("不允许跨窗口操作".into());
    }
    if object.remove("snapshot_id").is_some_and(|id| id != obs.snapshot_id) {
        return Err("快照已过期，请使用最新观察结果".into());
    }
    if let Some(ref_id) = object.get("ref_id").and_then(Value::as_u64) {
        let element = obs
            .elements
            .iter()
            .find(|e| e.id as u64 == ref_id)
            .ok_or_else(|| {
                "步骤中的 ref_id 不在最新快照里，请改用 role/name 或重新 observe".to_string()
            })?;
        object.remove("ref_id");
        object.insert("element_token".to_string(), json!(element.identity.token()));
    }
    object.values_mut().try_for_each(|item| bind_batch(item, obs, foreground))
}

fn bound_click(step: &Value) -> bool {
    step.as_object().and_then(step_tool) == Some("click")
        && step.get("click").or_else(|| step.get("args")).is_some_and(|p| p.get("capture_id").is_some())
}

fn local_coordinates(step: &Value, p: &Value, mode: &Value) -> bool {
    p.get("delivery_mode").unwrap_or(mode) == "foreground"
        && step.get("wait_for").is_none() && step.get("expect").is_none() && p.get("modifier").is_none()
}

// Only a point from the executor's own foreground preview has a tracking origin.
fn executor_click<'a, 's>(obs: &'a Observation, step: &'s Value, mode: &Value) -> Option<(&'a ClickFrame, &'s str)> {
    let frame = obs.capture.click_frame.as_deref()?;
    let tool = step_tool(step.as_object()?)?;
    if !matches!(tool, "click" | "double_click" | "right_click") { return None; }
    let key = if step.get(tool).is_some() { tool } else { "args" };
    let p = step.get(key)?;
    (local_coordinates(step, p, mode) && p.get("x").is_some() && p.get("y").is_some()
        && !["name", "ref_id", "element_token", "selector"].iter().any(|k| p.get(*k).is_some()))
        .then_some((frame, key))
}

fn local_pointer<'a>(step: &'a Value, mode: &Value) -> Option<(&'a str, &'a Value)> {
    let tool = step_tool(step.as_object()?)?;
    let p = step.get(tool).or_else(|| step.get("args"))?;
    if tool == "drag" && p.get("points").is_some_and(|v| v.as_array().is_none_or(|a| a.len() != 2)) {
        return Some((tool, p));
    }
    // Unresolved selectors, conditions and extended gestures need the driver.
    if !local_coordinates(step, p, mode) { return None; }
    match tool {
        "click" | "double_click" | "right_click" if cfg!(windows) && p.get("name").is_none()
            && (p.get("element_token").is_some() || p.get("x").is_some() && p.get("y").is_some()) => Some((tool, p)),
        "drag" if cfg!(windows) || (p.get("duration_ms").is_none() && p.get("steps").is_none()
            && p.get("button").is_none_or(|b| b == "left")) => Some((tool, p)),
        _ => None,
    }
}

fn sends_escape(step: &Value) -> bool {
    let Some(tool) = step.as_object().and_then(step_tool) else {
        return false;
    };
    if !matches!(tool, "press_key" | "hotkey" | "send_hotkey") {
        return false;
    }
    let args = step.get(tool).or_else(|| step.get("args")).unwrap_or(step);
    let is_escape = |v: &Value| {
        v.as_str()
            .is_some_and(|k| k.eq_ignore_ascii_case("escape") || k.eq_ignore_ascii_case("esc"))
    };
    is_escape(&args["key"])
        || args["keys"]
            .as_array()
            .is_some_and(|keys| keys.iter().any(is_escape))
}

fn normalize_step_tool(fields: &mut serde_json::Map<String, Value>) -> Result<(), String> {
    for (alias, tool) in [
        ("ax_set_value", "set_value"),
        ("ax_press", "click"),
        ("send_hotkey", "hotkey"),
    ] {
        if fields.get("tool").is_some_and(|name| name == alias) {
            fields.insert("tool".into(), json!(tool));
        }
        if let Some(params) = fields.remove(alias) {
            if fields.insert(tool.into(), params).is_some() {
                return Err("单步包含重复动作".into());
            }
        }
    }
    Ok(())
}

fn step_tool(fields: &serde_json::Map<String, Value>) -> Option<&str> {
    fields
        .get("tool")
        .and_then(Value::as_str)
        .or_else(|| {
            fields
                .iter()
                .find(|(key, value)| {
                    !matches!(key.as_str(), "tool" | "args" | "expect" | "wait_for")
                        && value.is_object()
                })
                .map(|(key, _)| key.as_str())
        })
}

pub(in crate::computer) fn step_tool_and_params(
    step: &mut Value,
) -> Result<Option<(String, &mut serde_json::Map<String, Value>)>, String> {
    let fields = step.as_object_mut().ok_or("批次单步必须是对象")?;
    normalize_step_tool(fields)?;
    let tool = step_tool(fields).map(str::to_owned);
    let Some(tool) = tool else {
        return Ok(None);
    };
    let param_key = if fields.get(&tool).is_some_and(Value::is_object) {
        tool.clone()
    } else if fields.get("args").is_some_and(Value::is_object) {
        "args".to_string()
    } else {
        return Ok(None);
    };
    let Some(Value::Object(params)) = fields.get_mut(&param_key) else {
        return Ok(None);
    };
    Ok(Some((tool, params)))
}

#[cfg(any(windows, test))]
fn step_key(step: &Value) -> Option<(String, Vec<String>, Duration)> {
    let fields = step.as_object()?;
    let tool = step_tool(fields)?;
    if !matches!(tool,"hotkey" | "press_key") {return None;}
    let p = fields.get(tool).or_else(|| fields.get("args"))?;
    let (key, mods) = if tool == "hotkey" {
        let (key, rest) = p["keys"].as_array()?.split_last()?;
        (key.as_str()?, rest)
    } else {
        (p["key"].as_str()?, p["modifiers"].as_array().map_or(&[][..], Vec::as_slice))
    };
    let mods = mods.iter().map(|v| v.as_str().map(str::to_lowercase)).collect::<Option<Vec<_>>>()?;
    Some((key_name(key).to_owned(), mods, hold_duration(p)))
}

// Window-manager key chords can change the destination asynchronously.
// Never let a following streamed key fall through into the previous app.
#[cfg(any(windows, test))]
fn system_chord(step: &Value) -> Option<(String, Vec<String>, Duration)> {
    step_key(step).filter(|(key, mods, _)| mods.iter().any(|m|
        matches!(m.as_str(), "cmd"|"command"|"meta"|"win"|"windows"|"super")
        || m=="alt" && key.eq_ignore_ascii_case("tab")))
}

// Selectors and conditions still need the driver.
#[cfg(any(windows, test))]
fn local_key(step: &Value, mode: &Value) -> Option<(String, Vec<String>, Duration)> {
    let fields = step.as_object()?;
    let tool = step_tool(fields)?;
    if fields.keys().any(|k| k != tool && k != "args" && k != "tool") { return None; }
    let p = fields.get(tool).or_else(|| fields.get("args"))?.as_object()?;
    if p.get("delivery_mode").unwrap_or(mode) != "foreground" { return None; }
    if p.keys().any(|k| !matches!(k.as_str(), "key" | "keys" | "modifiers" | "hold_ms" | "delivery_mode" | "scope")) {
        return None;
    }
    let press = step_key(step)?;
    #[cfg(windows)]
    platform::vk_code(&press.0)?;
    Some(press)
}

fn normalize_step_params(tool: &str, params: &mut serde_json::Map<String, Value>) {
    if let Some(mode) = params.remove("mode") {
        if !params.contains_key("delivery_mode") {
            params.insert("delivery_mode".into(), mode);
        }
    }
    match tool {
        "click" => {
            // Windows draws access keys like 新增节(A) outside the UIA name.
            if let Some(Value::String(name)) = params.get_mut("name")
                && let Some((label, key)) = [('(', ')'), ('（', '）')].into_iter()
                    .find_map(|(open, close)| name.trim_end().strip_suffix(close)?.rsplit_once(open))
                && matches!(key.as_bytes(), [k] if k.is_ascii_alphabetic())
                && !label.trim_end().is_empty()
            {
                name.truncate(label.trim_end().len());
            }
        }
        "hotkey" => {
            if !params.contains_key("keys") {
                if let Some(key) = params.remove("key").and_then(|v| v.as_str().map(str::to_string)) {
                    let mut keys: Vec<Value> = params
                        .remove("modifiers")
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|m| match m.as_str() {
                            Some("mod") => json!(MOD_KEY),
                            _ => m,
                        })
                        .collect();
                    keys.push(json!(key));
                    params.insert("keys".into(), Value::Array(keys));
                }
            } else {
                params.remove("key");
                params.remove("modifiers");
            }
        }
        "type_text" => {
            params.remove("replace");
            params.remove("press_enter");
        }
        _ => {}
    }
}

fn wheel(args: &Value) -> impl Iterator<Item = (&'static str, i32)> {
    let dx = scroll_delta(args, "delta_x", 0);
    let dy = scroll_delta(args, "delta_y", if dx == 0 { 400 } else { 0 });
    [(dx, "left", "right"), (dy, "up", "down")].into_iter()
        .filter(|(delta, ..)| *delta != 0)
        .map(|(delta, negative, positive)| {
            (if delta < 0 { negative } else { positive }, ((delta.abs() + 60) / 120).clamp(1, 50))
        })
}

// Standalone scroll uses deltas, the batch driver takes one axis per step.
// Conditions belong to the original gesture, not every generated axis.
fn scroll_steps(mut step: Value) -> Result<Vec<Value>, String> {
    let (_, p) = step_tool_and_params(&mut step)?.ok_or("缺少滚动参数")?;
    let delta = p.contains_key("delta_x") || p.contains_key("delta_y");
    if !delta {
        if let Some(n) = p.get("amount").and_then(Value::as_i64) {
            p.insert("amount".into(), json!(n.clamp(1, 50)));
        }
        return Ok(vec![step]);
    }
    let axes = wheel(&Value::Object(p.clone())).collect::<Vec<_>>();
    if axes.is_empty() { return Err("滚动距离为零".into()); }
    p.remove("delta_x");
    p.remove("delta_y");
    if !["ref_id","element_token","role","name","selector"].iter().any(|k| p.contains_key(*k)) {
        p.entry("x").or_insert(json!(500));
        p.entry("y").or_insert(json!(500));
    }
    let mut out = Vec::new();
    for (i, (direction, amount)) in axes.iter().enumerate() {
        let mut axis = step.clone();
        let (_, p) = step_tool_and_params(&mut axis)?.unwrap();
        p.insert("direction".into(), json!(direction));
        p.insert("amount".into(), json!(amount));
        if i > 0 { axis.as_object_mut().unwrap().remove("wait_for"); }
        if i + 1 < axes.len() { axis.as_object_mut().unwrap().remove("expect"); }
        out.push(axis);
    }
    Ok(out)
}

fn prepare_run_steps(
    obs: &Observation,
    args: &Value,
) -> Result<(Value, bool), String> {
    let desktop = obs.target.is_desktop();
    if !args["steps"].as_array().is_some_and(|steps| (1..=64).contains(&steps.len())) {
        return Err("steps 必须包含 1 到 64 个步骤".into());
    }
    let mut args = args.clone();
    let mut cursor_foreground = false;
    let mut expanded: Vec<Value> = Vec::new();
    for mut step in args["steps"].take().as_array().unwrap().iter().cloned() {
        if let Some((tool, params)) = step_tool_and_params(&mut step)? {
            let replace = params.get("replace").and_then(Value::as_bool).unwrap_or(false);
            let press_enter = params.get("press_enter").and_then(Value::as_bool).unwrap_or(false);
            normalize_step_params(&tool, params);
            let delivery_mode = params.get("delivery_mode").cloned();

            if tool == "scroll" {
                expanded.extend(scroll_steps(step)?);
            } else if tool == "move_cursor" {
                // This driver method takes no delivery_mode argument.
                params.remove("delivery_mode");
                if delivery_mode.as_ref().is_some_and(|v| v == "foreground") {
                    cursor_foreground = true;
                }
                expanded.push(step);
            } else if tool == "type_text" {
                if replace {
                    let mut hotkey = json!({"hotkey": {"keys": [MOD_KEY, "a"]}});
                    if let Some(mode) = &delivery_mode {
                        hotkey["hotkey"]["delivery_mode"] = mode.clone();
                    }
                    expanded.push(hotkey);
                }
                expanded.push(step);
                if press_enter {
                    let mut press = json!({"press_key": {"key": "return"}});
                    if let Some(mode) = &delivery_mode {
                        press["press_key"]["delivery_mode"] = mode.clone();
                    }
                    expanded.push(press);
                }
            } else {
                expanded.push(step);
            }
        } else {
            expanded.push(step);
        }
    }
    if expanded.len() > 64 {
        return Err("steps 展开后不能超过 64 步".into());
    }
    args["steps"] = Value::Array(expanded);

    let top_foreground = desktop || args["delivery_mode"] == "foreground" || args["mode"] == "foreground";
    if let Some(obj) = args.as_object_mut() {
        obj.remove("mode");
    }
    let foreground_fallback = args["foreground_fallback"] == true;
    let mut needs_foreground = top_foreground || foreground_fallback || cursor_foreground;
    bind_batch(&mut args, obs, &mut needs_foreground)?;

    let mut payload = if desktop { json!({}) } else { target_args(obs.target) };
    payload["steps"] = args["steps"].take();
    payload["delivery_mode"] = json!(if top_foreground { "foreground" } else { "background" });
    payload["foreground_fallback"] = json!(foreground_fallback);
    if let Some(delay) = args.get("delay_ms").and_then(Value::as_u64) {
        payload["delay_ms"] = json!(delay.min(2000));
    }
    let had_observe = match args.get("observe") {
        Some(Value::Bool(false)) | Some(Value::Null) => false,
        _ => true,
    };
    if had_observe && !desktop {
        let mut observe = args
            .get("observe")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        // Normalize readback terminology before submitting any action.
        // A rejected observation option would otherwise reject the input too.
        if let Some(fields) = observe.as_object_mut()
            && let Some(controls) = fields.remove("include_controls")
        {
            fields.entry("include_accessibility_tree").or_insert(controls);
        }
        if observe.get("include_screenshot").is_none() {
            observe["include_screenshot"] = json!(false);
        }
        if observe.get("tree_format").is_none() {
            observe["tree_format"] = json!("both");
        }
        payload["observe"] = observe;
    }
    Ok((payload, needs_foreground))
}

// For a cadence, time spent delivering the previous input already counts.
// Never compress the next interval to catch up after a slow action.
fn next_gap(interval: Option<Duration>, delay: Duration, elapsed: Duration) -> Duration {
    interval.map_or(delay, |period| period.saturating_sub(elapsed))
}

fn parse_verify_status(reply: &Value) -> String {
    if reply["isError"] == true {
        return "unknown".into();
    }
    match reply["structuredContent"]["status"].as_str() {
        Some("satisfied") => "satisfied".into(),
        Some("unsatisfied") => "unsatisfied".into(),
        _ => "unknown".into(),
    }
}

fn wrap_scoped_script(
    allowed_app: &str,
    observed_app: Option<&str>,
    allowed_pid: Option<i64>,
    allow_foreground: bool,
    script: &str,
) -> String {
    let allowed_pid = allowed_pid.filter(|&pid| pid > 0);
    let mut apps: Vec<String> = Vec::new();
    let primary = allowed_app.trim();
    if !primary.is_empty() {
        apps.push(primary.to_string());
    }
    if let Some(obs) = observed_app.map(str::trim).filter(|s| !s.is_empty()) {
        if !apps.iter().any(|a| a.eq_ignore_ascii_case(obs)) {
            apps.push(obs.to_string());
        }
    }
    let apps_json = serde_json::to_string(&apps).unwrap_or_else(|_| "[]".into());
    let pid = allowed_pid.map(|pid| pid.to_string()).unwrap_or_else(|| "null".into());
    let foreground_guard = if allow_foreground {
        ""
    } else {
        r#"    if (value.delivery_mode === "foreground") {
      __deny("foreground delivery is disabled");
    }
"#
    };
    format!(
        r#"return await (async (__rawCua) => {{
  const __allowedApps = {apps_json};
  const __allowedPid = {pid};
  const __norm = (value) => String(value == null ? "" : value)
    .trim()
    .toLowerCase()
    .replace(/\s+/g, "")
    .replace(/\.app$/, "")
    .replace(/\.exe$/, "");
  const __sameApp = (value) => {{
    if (typeof value !== "string") return false;
    const left = __norm(value);
    if (!left) return false;
    for (const allowed of __allowedApps) {{
      const right = __norm(allowed);
      if (!right) continue;
      if (left === right || (left.length >= 3 && right.length >= 3 && (left.includes(right) || right.includes(left)))) {{
        return true;
      }}
    }}
    return false;
  }};
  const __deny = (message) => {{
    throw new Error("cua scope: " + message);
  }};
  const __check = (value, depth) => {{
    if (!value || typeof value !== "object" || depth > 8) return;
    if (Object.prototype.hasOwnProperty.call(value, "pid") && value.pid != null && __allowedPid !== null && Number(value.pid) !== __allowedPid) {{
      __deny("cross-process access");
    }}
    if (typeof value.app === "string" && !__sameApp(value.app)) {{
      __deny("cross-app access");
    }}
    if (typeof value.app_name === "string" && !__sameApp(value.app_name)) {{
      __deny("cross-app access");
    }}
{foreground_guard}    for (const key of Object.keys(value)) {{
      if (key === "expect") continue;
      const child = value[key];
      if (child && typeof child === "object") __check(child, depth + 1);
    }}
  }};
  const __map = (value, fn) => value && typeof value.then === "function" ? value.then(fn) : fn(value);
  const __filterApps = (value) => {{
    if (!Array.isArray(value)) return value;
    return value.filter((item) => {{
      if (typeof item === "string") return __sameApp(item);
      if (!item || typeof item !== "object") return false;
      if (__allowedPid !== null && item.pid != null) return Number(item.pid) === __allowedPid;
      const appName = item.app_name ?? item.app ?? item.name ?? item.bundle_name;
      return typeof appName === "string" && __sameApp(appName);
    }});
  }};
  const __filterWindows = (value) => {{
    if (!Array.isArray(value)) return value;
    return value.filter((item) => {{
      if (!item || typeof item !== "object") return false;
      if (__allowedPid !== null && item.pid != null) return Number(item.pid) === __allowedPid;
      const appName = item.app_name ?? item.app;
      return typeof appName === "string" && __sameApp(appName);
    }});
  }};
  const __checkSelector = (args) => {{
    for (const arg of args) {{
      if (typeof arg === "string") {{
        if (!__sameApp(arg)) __deny("cross-app access");
      }} else if (arg && typeof arg === "object") {{
        if (__allowedPid !== null && arg.pid != null) {{
          if (Number(arg.pid) !== __allowedPid) __deny("cross-process access");
          continue;
        }}
        const appName = arg.app ?? arg.app_name ?? arg.name;
        if (typeof appName === "string" && !__sameApp(appName)) __deny("cross-app access");
      }}
    }}
    __check(args, 0);
  }};
  const __checkAppHandle = (app) => {{
    if (!app || typeof app !== "object") return app;
    if (__allowedPid !== null && app.pid != null) {{
      if (Number(app.pid) !== __allowedPid) __deny("cross-process access");
      return app;
    }}
    const appName = app.app_name ?? app.app ?? app.name;
    if (typeof appName === "string" && !__sameApp(appName)) __deny("cross-app access");
    return app;
  }};
  const __scoped = {{
    getApp(...args) {{
      __checkSelector(args);
      return __map(__rawCua.getApp(...args), __checkAppHandle);
    }},
    listApps(...args) {{
      __checkSelector(args);
      return __map(__rawCua.listApps(...args), __filterApps);
    }},
    listWindows(...args) {{
      __checkSelector(args);
      return __map(__rawCua.listWindows(...args), __filterWindows);
    }},
    call(...args) {{
      if (typeof args[0] === "string" && args[0].toLowerCase() === "launch") {{
        __deny("launch is disabled");
      }}
      __check(args, 0);
      return __rawCua.call(...args);
    }},
    launch() {{
      __deny("launch is disabled");
    }}
  }};
  const cua = new Proxy(__scoped, {{
    get(target, prop) {{
      if (prop === "getApp" || prop === "listApps" || prop === "listWindows" || prop === "call" || prop === "launch") {{
        return target[prop];
      }}
      const value = __rawCua[prop];
      return typeof value === "function" ? value.bind(__rawCua) : value;
    }},
    set(target, prop, value) {{
      if (prop === "launch") {{
        __deny("launch is disabled");
      }}
      return Reflect.set(__rawCua, prop, value, __rawCua);
    }}
  }});
  return await (async () => {{
{script}
  }})();
}})(typeof cua === "undefined" ? globalThis.cua : cua);"#
    )
}

fn row_text(row: &Value) -> impl Iterator<Item = &str> {
    let label = row["label"].as_str();
    [label, row["value"].as_str().filter(|value| Some(*value) != label)]
        .into_iter().flatten().filter(|s| !s.is_empty())
}

fn parse_observation(
    target: WindowTarget,
    geometry: WindowGeometry,
    reply: Value,
    prev: Option<&Observation>,
    include_screenshot: bool,
) -> Result<Observation, String> {
    let state = &reply["structuredContent"];
    if !target.is_desktop() && (state["pid"] != target.pid || state["window_id"] != target.id) {
        return Err("Cua Driver 无法确认窗口，请重新 observe".into());
    }
    // A failed screenshot can accompany a valid AX tree. Never keep an old
    // frame or use pixels that the driver cannot bind to this observation.
    let frame = (|| {
        if state["screenshot_frame_valid"] == false { return None; }
        let url = image(&reply).ok()?;
        let dimension = |key: &str| state[key].as_u64().filter(|&n| n > 0);
        let b = &state["window_bounds"];
        let capture = Capture {
            bounds: (|| Some((b["x"].as_f64()?, b["y"].as_f64()?,
                b["width"].as_f64()?, b["height"].as_f64()?)))(),
            received: Some(std::time::Instant::now()),
            id: state["capture_id"].as_str().filter(|id| !id.is_empty())?.into(),
            width: dimension("screenshot_width")?,
            height: dimension("screenshot_height")?,
            ..Default::default()
        };
        Some((capture, Some(url)))
    })();
    let (capture, image_data_url) = frame.unwrap_or_default();
    let diff_text = if state.get("since_status").is_some() || state.get("tree_diff").is_some() {
        state["tree_diff"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let text = content_text(&reply);
                (!text.is_empty()).then_some(text)
            })
    } else {
        None
    };
    let driver_snapshot_id = state["snapshot_id"].as_str().map(str::to_string);
    let string = |v: &Value| v.as_str().unwrap_or_default().chars().take(160).collect::<String>();
    let mut elements: Vec<UiElement> = state["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let f = &e["frame"];
            let frame = (|| {
                screen_rect_to_norm(
                    geometry.rect,
                    (f["x"].as_f64()?, f["y"].as_f64()?, f["w"].as_f64()?, f["h"].as_f64()?),
                )
            })();
            Some(UiElement {
                // Driver diffs print [element_index]. Keep ref_id identical in full snapshots.
                id: e["element_index"].as_u64()? as usize,
                role: string(&e["role"]),
                label: string(&e["label"]),
                value: string(&e["value"]),
                actions: e["actions"].as_array().into_iter().flatten().map(string).collect(),
                frame,
                #[cfg(windows)]
                path: Vec::new(),
                identity: platform::ElementIdentity::from_token(e["element_token"].as_str()?.into()),
            })
        })
        .take(CUA_MAX_ELEMENTS)
        .collect();
    // On incremental `since:"latest"` `no_change`, Cua Driver omits unchanged element rows
    // and instructs callers to reuse the previous indices with the new snapshot_id prefix.
    if elements.is_empty() && state["since_status"].as_str() == Some("no_change") {
        if let Some(prev_obs) = prev.filter(|p| p.target == target && !p.elements.is_empty()) {
            elements = prev_obs.elements.clone();
            if let Some(new_sid) = driver_snapshot_id.as_deref() {
                for el in &mut elements {
                    if let Some((_, suffix)) = el.identity.token().split_once(':') {
                        let next = format!("{new_sid}:{suffix}");
                        el.identity.set_token(next);
                    }
                }
            }
        }
    }
    let selected = state["elements"].as_array().into_iter().flatten()
        .filter(|e| e["selected"] == true).flat_map(row_text).collect::<Vec<_>>();
    let mut lines = state["observations"].as_array().into_iter().flatten()
        .flat_map(row_text).collect::<Vec<_>>();
    lines.dedup();
    let selection = format!("已选中：{}", selected.join("、"));
    if !selected.is_empty() { lines.push(&selection); }
    let visible_text = lines.join("\n").chars().take(2400).collect::<String>();
    if image_data_url.is_none() && (target.is_desktop() ||
        (elements.is_empty() && visible_text.is_empty() && diff_text.is_none())) {
        let reason = state["degraded_reason"].as_str().or_else(|| state["screenshot_error"].as_str())
            .unwrap_or(if include_screenshot { "没有有效截图或可读控件" } else { "未返回可读控件，请检查查询范围或请求截图" });
        return Err(format!("窗口观察不可用：{reason}"));
    }
    Ok(Observation {
        target,
        geometry,
        capture,
        elements,
        snapshot_id: 0,
        app_name: if target.is_desktop() { "桌面".into() } else { string(&state["app_name"]) },
        window_title: string(&state["window_title"]),
        image_data_url,
        driver_snapshot_id,
        diff_text,
        visible_text,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Tree { Skip, Controls, FullText }

impl Driver {
    // Start the transport while Live is opening. No observation, focus change
    // or user action is sent. An interrupted or failed launch can retry lazily.
    pub(crate) async fn warm(&self) {
        let Ok(mut slot) = self.client.try_lock() else { return };
        if slot.is_some() { return; }
        let Some(path) = executable() else { return };
        if let Ok(Ok(client)) = tokio::time::timeout(Duration::from_secs(3), Client::start(&path)).await {
            *slot = Some(client);
        }
    }

    // Local events share the driver's implicit MCP session and its screen-space
    // cursor. A drag tracks each sample directly after the glide to its start.
    pub(in crate::computer) async fn cursor(&self, at: (f64, f64), pressed: Option<bool>, pulse: bool, stop: &AtomicBool) -> Result<(), String> {
        let mut args = json!({"x":at.0, "y":at.1});
        if let Some(pressed) = pressed { args["pressed"] = json!(pressed); }
        if pulse { args["pulse"] = json!(true); }
        let reply = self.call("move_cursor", args, stop).await?;
        if reply["isError"] == true { return Err(content_text(&reply)); }
        Ok(())
    }

    async fn call(&self, name: &str, args: Value, stop: &AtomicBool) -> Result<Value, String> {
        self.call_with_timeout(name, args, Duration::from_secs(15), stop).await
    }

    async fn call_with_timeout(
        &self,
        name: &str,
        args: Value,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<Value, String> {
        let mut slot = self.client.lock().await;
        if stop.load(Ordering::SeqCst) {
            return Err("已停止".into());
        }
        if slot.is_none()
            && (args.get("pressed").is_some() || !matches!(
                name,
                "get_window_state"
                    | "get_desktop_state"
                    | "list_windows"
                    | "move_cursor"
                    | "run_steps"
                    | "run_script"
                    | "verify_state"
                    | "invoke_menu"
            ))
        {
            return Err("驱动会话已失效，请重新 observe".into());
        }
        let path = executable().ok_or(if cfg!(target_os = "macos") {
            "缺少 macOS Cua Driver，请运行 sh app/scripts/fetch-cua-macos.sh 或重新安装 Fairy"
        } else {
            "缺少 Windows Cua Driver，请运行 powershell -File app/scripts/fetch-cua-win.ps1 或重新安装 Fairy"
        })?;
        // A cancelled read can leave half a reply on stdout. Return the
        // connection to the shared slot only after consuming the whole RPC.
        let mut client = slot.take();
        let work = async {
            if client.is_none() {
                client = Some(Client::start(&path).await?);
            }
            client.as_mut().unwrap().call(name, args).await
        };
        let result = tokio::select! {
            result = tokio::time::timeout(timeout, work) => match result {
                Ok(r) => r.map_err(|e| format!("Cua Driver 通信失败：{e}")),
                Err(_) => Err("Cua Driver 超时".into()),
            },
            _ = until_stopped(stop) => Err("已停止".into()),
        };
        if result.is_ok() {
            *slot = client;
        }
        result
    }

    pub(crate) async fn observe(
        &self,
        name: String,
        query: Option<String>,
        stop: &AtomicBool,
    ) -> Result<Observation, String> {
        self.observe_with_opts(name, None, query, None, true, None, stop).await
    }

    pub(crate) async fn observe_named(
        &self,
        name: String,
        title: Option<String>,
        query: Option<String>,
        stop: &AtomicBool,
    ) -> Result<Observation, String> {
        self.observe_with_opts(name, title, query, None, true, None, stop).await
    }

    pub(crate) async fn observe_with_opts(
        &self,
        name: String,
        title: Option<String>,
        query: Option<String>,
        since: Option<String>,
        include_screenshot: bool,
        prev: Option<&Observation>,
        stop: &AtomicBool,
    ) -> Result<Observation, String> {
        let target = tokio::task::spawn_blocking(move || {
            if let Some(t) = title {
                platform::named_target(&name, &t)
            } else if is_desktop_name(&name) {
                Ok(WindowTarget::DESKTOP)
            } else {
                platform::app_target(&name)
            }
        })
        .await
        .map_err(|e| e.to_string())??;
        self.observe_target(target, query, since, include_screenshot, prev, stop).await
    }

    pub(crate) async fn list_windows_driver(
        &self,
        pid: Option<i64>,
        app: Option<&str>,
        stop: &AtomicBool,
    ) -> Result<Vec<(i64, i64, String, String)>, String> {
        let mut args = json!({"on_screen_only": false});
        if let Some(p) = pid {
            args["pid"] = json!(p);
        }
        if let Some(a) = app.filter(|s| !s.trim().is_empty()) {
            args["app"] = json!(a);
        }
        let reply = self.call("list_windows", args, stop).await?;
        let windows = reply["structuredContent"]["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| {
                Some((
                    w["pid"].as_i64()?,
                    w["window_id"].as_i64()?,
                    w["app_name"].as_str().unwrap_or_default().to_string(),
                    w["title"].as_str().unwrap_or_default().to_string(),
                ))
            })
            .collect();
        Ok(windows)
    }

    pub(crate) async fn observe_target(
        &self,
        target: WindowTarget,
        query: Option<String>,
        since: Option<String>,
        include_screenshot: bool,
        prev: Option<&Observation>,
        stop: &AtomicBool,
    ) -> Result<Observation, String> {
        self.capture_target(target, query, Tree::Controls, since, include_screenshot,
            prev.filter(|p| p.target == target), stop).await.map(|(obs, _)| obs)
    }

    pub(in crate::computer) async fn capture_frame(
        &self, target: WindowTarget, stop: &AtomicBool,
    ) -> Result<Observation, String> {
        self.capture_target(target, None, Tree::Skip, None, true, None, stop)
            .await.map(|(obs, _)| obs)
    }

    async fn capture_target(
        &self,
        target: WindowTarget,
        query: Option<String>,
        tree: Tree,
        since: Option<String>,
        include_screenshot: bool,
        prev: Option<&Observation>,
        stop: &AtomicBool,
    ) -> Result<(Observation, String), String> {
        let full = tree == Tree::FullText;
        let full_tree = tree == Tree::Controls && query.is_none() && since.is_none();
        let geometry = platform::window_geometry(target)?;
        let reply = if target.is_desktop() {
            self.call("get_desktop_state", json!({"max_image_dimension":1440}), stop).await?
        } else {
            let mut args = target_args(target);
            args["max_image_dimension"] = json!(1440);
            args["include_screenshot"] = json!(include_screenshot);
            if tree == Tree::Skip {
                args["include_accessibility_tree"] = json!(false);
            } else if let Some(since) = since {
                args["since"] = json!(since);
                args["tree_format"] = json!("both");
            } else {
                args["tree_format"] = json!("elements");
                args["max_elements"] = json!(if full { 2500 } else { CUA_MAX_ELEMENTS });
            }
            if let Some(q) = query {
                args["query"] = json!(q);
            }
            self.call("get_window_state", args, stop).await?
        };
        if platform::window_geometry(target)? != geometry {
            return Err("窗口在观察期间发生变化，请重新观察".into());
        }
        let state = &reply["structuredContent"];
        let text = if full {
            let text = state["elements"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(state["observations"].as_array().into_iter().flatten())
                .flat_map(row_text)
                .collect::<Vec<_>>()
                .join("\n");
            text.chars().take(20000).collect()
        } else {
            String::new()
        };
        let mut obs = parse_observation(target, geometry, reply, prev, include_screenshot)?;
        obs.capture.full_tree = full_tree && !obs.elements.is_empty();
        Ok((obs, text))
    }

    // Replace both the token tree and the image from the same response. Never
    // redirect an old reference to a different window or retry an input.
    pub(crate) async fn read_text(
        &self,
        obs: &Observation,
        stop: &AtomicBool,
    ) -> Result<(Observation, String), String> {
        self.capture_target(obs.target, None, Tree::FullText, None, true, Some(obs), stop).await
    }

    pub(in crate::computer) async fn click_controls(
        &self, target: WindowTarget, stop: &AtomicBool,
    ) -> Result<ClickControls, String> {
        let start = std::time::Instant::now();
        #[cfg(windows)]
        let taskbar = tokio::task::spawn_blocking(platform::taskbar_buttons);
        #[cfg(windows)]
        let window = if target.is_desktop() {
            self.observe_target(target, None, None, false, None, stop).await
        } else {
            tokio::task::spawn_blocking(move || platform::click_window(target, CUA_MAX_ELEMENTS))
                .await.map_err(|e| e.to_string())?
        };
        #[cfg(not(windows))]
        let window = self.observe_target(target, None, None, false, None, stop).await;
        Ok(ClickControls {
            window,
            window_ms: start.elapsed().as_millis(),
            #[cfg(windows)]
            taskbar: taskbar.await.map_err(|e| e.to_string())?,
            #[cfg(not(windows))]
            taskbar: Vec::new(),
        })
    }

    pub(in crate::computer) async fn resolve_omni_click(
        &self, app: &AppHandle, task: &str, obs: &Observation,
        params: &mut serde_json::Map<String, Value>, stop: &AtomicBool,
        goal: &str, read: Option<ClickRead>,
    ) -> Result<Option<ClickTarget>, String> {
        use tauri::Manager;
        let Some(name) = params.get("name").and_then(Value::as_str) else { return Ok(Some(ClickTarget::Window(None))) };
        if read.as_ref().is_some_and(|r| r.target != obs.target || r.geometry != obs.geometry) {
            return Err("前台窗口或布局已变化，操作未发送".into());
        }
        let st = app.state::<crate::App>();
        let route = st.turn_cfg.lock().unwrap().system_one().cloned();
        let Some(route) = route else { return Ok(Some(ClickTarget::Window(None))) };
        let trace = crate::live::trace::Trace::run(Some(task));
        let query = live_click::Query {
            app: &st, route: &route, trace, obs, goal, name, params,
            overview: None,
        };
        let selected = tokio::select! {
            _ = until_stopped(stop) => return Err("已停止".into()),
            result = query.resolve(self, stop, read) => result?,
        };
        let Some(selected) = selected else { return Ok(None) };
        *params = selected.params;
        if let ClickTarget::Taskbar(_, button) = &selected.target { control_point(params, button)?; }
        Ok(Some(selected.target))
    }

    async fn resolve_click(
        &self, app: &AppHandle, task: &str, obs: &Observation, cadence: &mut Cadence<'_>,
        step: &mut Value, mode: &Value, stop: &AtomicBool, previous: Option<Value>,
    ) -> Result<ClickTarget, String> {
        use crate::computer::extra;
        use tauri::Manager;
        let p = step.get("click").unwrap_or(&step["args"]);
        let Some(name) = p["name"].as_str().map(str::to_owned) else { return Ok(ClickTarget::Window(None)) };
        let st = app.state::<crate::App>();
        let route = st.turn_cfg.lock().unwrap().system_one().cloned();
        let Some(route) = route else { return Ok(ClickTarget::Window(None)) };
        let trace = crate::live::trace::Trace::run(Some(task));
        let start = std::time::Instant::now();
        let local = cfg!(windows) && local_coordinates(step, p, mode);
        let native = local && !obs.target.is_desktop();
        let reuse = cadence.sent.is_none();
        // As in observe, read native pixels and CUA independently. Background
        // clicks need pixels and a capture_id from the same driver response.
        let controls = async {
            if reuse && obs.capture.full_tree && (native ||
                obs.capture.window_pixels().is_none() && obs.capture.pixel_size().is_some()) {
                return Ok(None);
            }
            #[cfg(windows)]
            if native && reuse && let Some(read) = cadence.controls.take() {
                return read.finish(obs.target, trace).await.map(Some);
            }
            self.observe_target(obs.target, None, None, !native, None, stop).await.map(Some)
        };
        let ocr = async {
            #[cfg(windows)]
            if native { return Some(extra::click_text(obs, reuse).await); }
            None
        };
        let (fresh, text) = tokio::join!(controls, ocr);
        let view = fresh.as_ref().map(|window| window.as_ref().unwrap_or(obs));
        if view.is_ok_and(|v| !obs.same_window(v)) {
            return Err("窗口或布局已变化，操作未发送".into());
        }
        let text = match text {
            Some(result) => result,
            None => extra::recognize(view.map_err(Clone::clone)?).await,
        };
        let elements = view.map_or(&[][..], |v| v.elements.as_slice());
        let lines = text.as_deref().unwrap_or_default();
        let hits = live_ocr::candidates(lines, &name);
        trace.record("click_candidates", json!({"duration_ms":start.elapsed().as_millis(),
            "controls":elements.len(),"ocr":hits.len(),"native":native,"reuse":reuse}),
            || json!({"controls_error":fresh.as_ref().err(),"ocr_error":text.as_ref().err()}));
        let missing = || {
            let mut message = format!("没有匹配的控件或屏幕文字「{name}」");
            if let Err(e) = &fresh { message.push_str(&format!("，控件读取失败：{e}")); }
            if let Err(e) = &text { message.push_str(&format!("，OCR 失败：{e}")); }
            message
        };
        if elements.is_empty() && hits.is_empty() { return Err(missing()); }
        let targets = click_choices(elements, &hits, obs.geometry, None);
        let state = json!({"本次点击目标":{"name":name,"role":p.get("role")},"goal":cadence.goal});
        let choices = live_choice(&st, &route, trace, state, targets, None).await?;
        let choice = click_answer(&choices)?;
        let (_, params) = step_tool_and_params(step)?.ok_or("缺少点击参数")?;
        let control = selected_click(obs, params, elements, &hits, choice, None, local)?.ok_or_else(missing)?;
        if !local && choice.starts_with("ocr") {
            let view = view.map_err(Clone::clone)?;
            let (x, y) = pixels(view, &view.capture, params, "click", "").map_err(|e| e.message)?;
            params.insert("x".into(), json!(x));
            params.insert("y".into(), json!(y));
            params.insert("capture_id".into(), json!(view.capture.id));
        }
        // A previous label can bias the control match. Compare the actual
        // selected control first and only ask about intent on a collision.
        if let Some(mut prior) = previous.filter(|p| same_control(p, &control)) {
            prior["本次点击"] = json!(name);
            let cfg = st.turn_cfg.lock().unwrap().clone();
            if st.llm.system_one(&cfg, crate::live::trace::Trace::run(Some(task)),
                &[("covered","实时模型已点击 control。结合用户要求，本次点击是否重复了已完成的那次操作？")],
                "是", || Some(prior)).await.is_some() {
                return Ok(ClickTarget::AlreadyApplied);
            }
        }
        Ok(ClickTarget::Window(Some(control)))
    }

    // Keep local input relative to the observed image throughout the batch.
    async fn driver_steps(
        &self, obs: &Observation, args: &Value, stop: &AtomicBool, live: bool,
    ) -> Result<(Value, bool, Vec<usize>), String> {
        let (mut payload, foreground) = prepare_run_steps(obs, args)?;
        let mut fresh = None;
        let mode = payload["delivery_mode"].clone();
        let steps = payload["steps"].as_array_mut().unwrap();
        let mut repeats = vec![1; steps.len()];
        for (i, step) in steps.iter_mut().enumerate() {
            // A tracked point stays in window coordinates until its turn to dispatch.
            if local_pointer(step, &mode).is_some() || live && executor_click(obs, step, &mode).is_some() { continue; }
            let Some((tool, params)) = step_tool_and_params(step)? else { continue };
            if obs.target.is_desktop() {
                params.insert("scope".into(), json!("desktop"));
            }
            let prefixes: &[&str] = match tool.as_str() {
                "hotkey" | "press_key" => {
                    repeats[i] = params.remove("repeat").and_then(|n| n.as_u64()).unwrap_or(1).max(1) as usize;
                    continue;
                }
                "drag" => {
                    if let Some(hold) = params.remove("hold_ms") {
                        params.entry("duration_ms").or_insert(hold);
                    }
                    if let Some(points) = params.get("points") {
                        let Some([a, b]) = points.as_array().map(Vec::as_slice) else { continue };
                        let coords = [a[0].clone(), a[1].clone(), b[0].clone(), b[1].clone()];
                        params.remove("points");
                        for (key, v) in ["from_x", "from_y", "to_x", "to_y"].into_iter().zip(coords) {
                            params.insert(key.into(), v);
                        }
                    }
                    &["from_", "to_"]
                }
                "move_cursor" => &[""],
                "click" | "double_click" | "right_click" | "scroll"
                    if params.contains_key("x") || params.contains_key("y") => &[""],
                _ => continue,
            };
            // A text-only observation has no pixel space. A previous frame,
            // the window's screen bounds and its DPI are not substitutes.
            if obs.capture.pixel_size().is_none() && fresh.is_none() {
                let read = self.capture_frame(obs.target, stop).await?;
                if read.geometry != obs.geometry {
                    return Err("窗口或显示缩放已变化，请重新观察。".into());
                }
                fresh = Some(read.capture);
            }
            let frame = fresh.as_ref().unwrap_or(&obs.capture);
            for prefix in prefixes {
                let (x, y) = pixels(obs, frame, params, &tool, prefix).map_err(|e| e.message)?;
                params.insert(format!("{prefix}x"), json!(x));
                params.insert(format!("{prefix}y"), json!(y));
            }
            params.remove("from_zoom");
            if tool == "click" {
                params.insert("capture_id".into(), json!(frame.id));
            }
        }
        Ok((payload, foreground, repeats))
    }

    /// A single driver batch cannot see an owned dialog appear or disappear
    /// between two inputs. Revalidate even the steps expanded from a hotkey.
    pub(in crate::computer) async fn run_guarded_steps(
        &self, obs: &Observation, args: &Value, app: &AppHandle, stop: &AtomicBool,
        live: Option<(&str, WindowTarget)>,
        stream: Option<&mut Cadence<'_>>,
    ) -> Result<BatchOutcome, String> {
        if live.is_none() { return self.run_steps(obs, args, Some(app), stop).await; }
        let prepared = match self.driver_steps(obs, args, stop, true).await {
            Ok(p) => p,
            Err(e) if platform::window_geometry(obs.target).ok() == Some(obs.geometry) =>
                return Ok(BatchOutcome::unsent(format!("未发送。{e}"), stream.is_some_and(|c| c.sent.is_some()))),
            Err(e) => return Err(e),
        };
        self.checked_steps(obs, args, Some(app), stop, live, stream, prepared).await
    }

    async fn checked_steps(
        &self, obs: &Observation, args: &Value, app: Option<&AppHandle>, stop: &AtomicBool,
        live: Option<(&str, WindowTarget)>,
        stream: Option<&mut Cadence<'_>>, (mut payload, foreground, repeats): (Value, bool, Vec<usize>),
    ) -> Result<BatchOutcome, String> {
        let steps = payload["steps"].take();
        let steps = steps.as_array().ok_or("缺少步骤")?;
        let fields = payload.as_object_mut().unwrap();
        let mut observe = fields.remove("observe");
        if live.is_some() && let Some(options) = &mut observe {
            options["include_accessibility_tree"] = json!(super::super::live_batch::controls(&args["observe"]));
            options["include_screenshot"] = json!(args["observe"]["include_screenshot"] != false);
        }
        let delay = fields.remove("delay_ms").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut local = Cadence::default();
        let cadence = stream.unwrap_or(&mut local);
        // A previous streamed step may already have changed the frame.
        let sent_prefix = cadence.sent.is_some();
        let total = repeats.iter().copied().fold(0, usize::saturating_add);
        let deadline = *cadence.deadline.get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_secs(65));
        let interval = args["interval_ms"].as_u64().map(Duration::from_millis);
        if interval.is_some_and(|d| d.saturating_mul(u32::try_from(total - 1).unwrap_or(u32::MAX))
            >= Duration::from_secs(65)) {
            return Err("计划的间隔超出单批执行时限，请分批。尚未发送操作。".into());
        }
        let mut receipts = GuardedBatchReceipts::new(total);
        let mut lease = None;
        let mut original = None;
        // Repeat at dispatch, keeping one logical step and its original coordinate index.
        let inputs = steps.iter().enumerate().zip(repeats)
            .flat_map(|(step, n)| (1..=n).map(move |k| (step, k, n)));
        for ((i, step), k, n) in inputs {
            let tool = step.as_object().and_then(step_tool).unwrap_or("界面核对");
            let label;
            let tool = if n > 1 {
                label = format!("{tool}，第 {k}/{n} 次连按");
                label.as_str()
            } else { tool };
            let not_sent = |reason: &str| receipts.stop_message(tool, "未发送", reason);
            let rejected = |reason: &str| BatchOutcome::unsent(not_sent(reason), sent_prefix || receipts.reported > 0);
            if let Some(at) = cadence.sent {
                let gap = next_gap(interval, Duration::from_millis(delay), at.elapsed());
                if !gap.is_zero() {
                    tokio::select! {
                        _ = until_stopped(stop) => return Err(not_sent("任务已停止。")),
                        _ = tokio::time::sleep(gap.min(deadline.saturating_duration_since(tokio::time::Instant::now()))) => {}
                    }
                }
            }
            payload["steps"] = json!([step]);
            let pointer = local_pointer(step, &payload["delivery_mode"]);
            if cadence.sent.is_some() && pointer.is_none() && bound_click(step) {
                // Recompute from the original 0..1000 point, never rounded pixels.
                if original.is_none() {
                    original = Some(prepare_run_steps(obs, args).map_err(|e| not_sent(&e))?.0);
                }
                let src = &original.as_ref().unwrap()["steps"][i];
                let source = src.get("click").or_else(|| src.get("args")).and_then(Value::as_object)
                    .ok_or_else(|| not_sent("无效的坐标参数"))?;
                let fresh = self.capture_frame(obs.target, stop)
                    .await.map_err(|e| not_sent(&e))?;
                if fresh.geometry != obs.geometry { return Err(not_sent("窗口或缩放已变化。")); }
                let (x, y) = pixels(obs, &fresh.capture, source, "click", "").map_err(|e| not_sent(&e.message))?;
                let dest = &mut payload["steps"][0];
                let k = if dest.get("click").is_some() { "click" } else { "args" };
                dest[k]["x"] = json!(x);
                dest[k]["y"] = json!(y);
                dest[k]["capture_id"] = json!(fresh.capture.id);
            }
            let mut clicked = None;
            let mut tracked_point = None;
            if let (Some(app), Some((key, _))) = (app, live) {
                let previous = cadence.previous_click.take();
                if tool == "click" {
                    let mode = payload["delivery_mode"].clone();
                    let resolved = tokio::select! {
                        value = self.resolve_click(app, key, obs, cadence, &mut payload["steps"][0], &mode, stop, previous) => value,
                        _ = crate::live::until_plan_change(app, key) => {
                            cadence.interrupted = receipts.reported == 0;
                            return Ok(rejected("用户补充了要求"));
                        }
                    };
                    match resolved {
                        Err(e) => return Ok(rejected(&e)),
                        Ok(ClickTarget::AlreadyApplied) => {
                            crate::live::trace::Trace::run(Some(key)).event("omni_click_reused", json!({}));
                            receipts.record(tool,"实时模型","已执行，本步没有再次发送");
                            if receipts.reported == total {
                                return Ok(BatchOutcome {ok:true,text:receipts.into_text(),
                                    rejected_before_execution:false,expect_passed:false,observation:None});
                            }
                            continue;
                        }
                        Ok(ClickTarget::Window(target)) => clicked = target,
                        Ok(_) => {}
                    }
                }
                crate::live::wait_dispatch(app, key).await.map_err(|e| not_sent(&e))?;
                if let Some((frame, field)) = executor_click(obs, step, &payload["delivery_mode"]) {
                    let params = &mut payload["steps"][0][field];
                    let tracked = match frame.relocate(obs, params).await {
                        Ok(tracked) => tracked,
                        Err(e) => return Ok(rejected(&e)),
                    };
                    tracked_point = Some(point(tool, params, obs.geometry, "x", "y").map_err(|e| not_sent(&e))?);
                    crate::live::trace::Trace::run(Some(key)).record("executor_click_tracking", json!({
                        "tool":tool,"snapshot":obs.snapshot_id,"tracking":tracked["tracking"],
                        "duration_ms":tracked["duration_ms"],"preview_px":frame.preview_px,
                    }), || json!({
                        "from_1000":[step[field]["x"],step[field]["y"]],
                        "to_1000":[params["x"],params["y"]],"screen":tracked_point,
                    }));
                    // macOS sends the relocated point through the driver's cropped pixel space.
                    #[cfg(target_os = "macos")]
                    {
                        let fresh;
                        let capture = if cadence.sent.is_some() || obs.capture.pixel_size().is_none() {
                            fresh = self.capture_frame(obs.target, stop).await.map_err(|e| not_sent(&e))?;
                            if fresh.geometry != obs.geometry { return Err(not_sent("窗口或缩放已变化。")); }
                            &fresh.capture
                        } else { &obs.capture };
                        let (x, y) = pixels(obs, capture, params.as_object().unwrap(), tool, "").map_err(|e| not_sent(&e.message))?;
                        params["x"] = json!(x);
                        params["y"] = json!(y);
                        if tool == "click" { params["capture_id"] = json!(capture.id); }
                        if obs.target.is_desktop() { params["scope"] = json!("desktop"); }
                    }
                }
            }
            if stop.load(Ordering::SeqCst) {
                return Err(not_sent("任务已停止。"));
            }
            if let Some((_, root)) = live {
                if super::super::live_window::active(root) != obs.target {
                    return Err(not_sent("活动对话框已变化"));
                }
                super::super::live_window::check_target(obs.target).map_err(not_sent)?;
            }
            if platform::window_geometry(obs.target).map_err(|e| not_sent(&e))? != obs.geometry {
                return Err(not_sent("窗口位置、大小或缩放已变化"));
            }
            let last = receipts.reported + 1 == total;
            if last && let Some(request) = &observe { payload["observe"] = request.clone(); }
            // Hold the overlay across a burst, but release the Escape shortcut
            // only for the individual action that sends it.
            let escape = sends_escape(step);
            if escape { lease.take(); }
            if foreground && lease.is_none() {
                lease = Some(ForegroundLease::enter(app, None, escape).map_err(|e| not_sent(&e.message))?);
            }
            // Read the control after Fairy becomes click-through and before the click changes it.
            let hit = cadence.direct_click_hit.take();
            if let Some((x, y)) = tracked_point.or_else(|| {
                hit.as_ref()?;
                point("click", &args["steps"][0]["click"], obs.geometry, "x", "y").ok()
            }) {
                let started = std::time::Instant::now();
                let control = tokio::task::spawn_blocking(move || platform::control_at(x, y)).await.ok().flatten();
                if let Some((key, _)) = live {
                    let event = if tracked_point.is_some() { "executor_click_hit_test" } else { "omni_click_hit_test" };
                    crate::live::trace::Trace::run(Some(key)).event(event, json!({
                        "duration_us":started.elapsed().as_micros(),"found":control.is_some()
                    }));
                }
                if let Some(hit) = hit {
                    *hit = Some(crate::computer::live_vision::click_description(control));
                } else if let Some((role, label)) = control {
                    clicked = Some(json!({"role":role,"label":label}));
                }
            }
            if let (Some(app), Some((key, _))) = (app, live) && crate::live::plan_changed(app, key) {
                cadence.interrupted = receipts.reported == 0;
                return Ok(rejected("用户补充了要求"));
            }
            if let Some((key, _)) = live && cadence.hold_input(key, false).await {
                cadence.interrupted = receipts.reported == 0;
                return Ok(rejected("执行 Agent 已请求重新判断或接手"));
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() { return Err(not_sent("批处理超时。")); }
            cadence.sent = Some(tokio::time::Instant::now());
            #[cfg(windows)]
            if live.is_some() && let Some((key, mods, hold)) = system_chord(step) {
                if step.get("expect").is_some() || step.get("wait_for").is_some() {
                    return Err(not_sent("跨窗口组合键不能沿用旧窗口条件，请分批观察。"));
                }
                if lease.is_none() {
                    lease = Some(ForegroundLease::enter(app, None, escape).map_err(|e| not_sent(&e.message))?);
                }
                platform::send_hotkey_for(ForegroundInput {target:obs.target, stop}, &key, &mods, hold)
                    .map_err(|e| receipts.stop_message(tool, "发送未确认", &e))?;
                for _ in 0..32 {
                    if stop.load(Ordering::SeqCst) || !platform::is_foreground(obs.target) {break;}
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                drop(lease);
                receipts.record(tool, "系统组合键", "已发送");
                cadence.system_chord_sent = true;
                if !last {
                    return Err(format!("{}\n系统操作后的剩余步骤未发送，请核对新焦点再继续。",receipts.into_text()));
                }
                return Ok(BatchOutcome {ok:true,text:receipts.into_text(),
                    rejected_before_execution:false,expect_passed:false,observation:None});
            }
            let input = ForegroundInput { target: obs.target, stop };
            // A named click can become a foreground point during resolution.
            let local = match local_pointer(&payload["steps"][0], &payload["delivery_mode"]) {
                Some(("drag", params)) => {
                    if params.get("delivery_mode").unwrap_or(&payload["delivery_mode"]) != "foreground" {
                        return Ok(rejected("多点拖动需要 foreground。"));
                    }
                    Some(foreground_drag(self, input, obs, obs.geometry, params).await)
                }
                #[cfg(windows)]
                Some((name, params)) if params.get("element_token").is_some() => {
                    Some(match referenced_click(obs, params) {
                        Ok(point) => foreground_action(self, input, obs.geometry, name, &point, input.target, live.map(|v| v.0), cadence.after_release.take()).await,
                        Err(e) => Err(e),
                    })
                }
                #[cfg(windows)]
                Some((name, params)) => {
                    let geometry = if clicked.is_some() { obs.geometry } else { pointer_geometry(obs, obs.geometry) };
                    let composed = live.is_some() && obs.capture.window_pixels().is_some();
                    let recipient = if composed { WindowTarget::DESKTOP } else { input.target };
                    Some(foreground_action(self, input, geometry, name, params, recipient, live.map(|v| v.0), cadence.after_release.take()).await)
                }
                #[cfg(windows)]
                None if foreground => local_key(step, &payload["delivery_mode"])
                    .map(|(key, mods, hold)| platform::send_hotkey_for(input, &key, &mods, hold)
                        .map_err(ActionResult::uncertain).map(|()| "已发送".into())),
                _ => None,
            };
            if let Some(sent) = local {
                let detail = match sent {
                    Ok(detail) => detail,
                    Err(e) if matches!(e.delivery, Delivery::Refused) => return Ok(rejected(&e.message)),
                    Err(e) => return Err(receipts.stop_message(tool, "发送未确认", &e.message)),
                };
                if k < n {
                    receipts.reported += 1;
                    continue;
                }
                if let Some(target) = clicked {
                    receipts.record(tool, "前台", &format!("{detail} → {} {}", target["role"].as_str().unwrap_or_default(), target["label"]));
                } else {
                    receipts.record(tool, "前台", &detail);
                }
                if last {
                    let observation = if let Some(options) = &observe {
                        self.observe_target(obs.target, options["query"].as_str().map(str::to_owned), None,
                            options["include_screenshot"] == true, Some(obs), stop).await.ok()
                    } else { None };
                    return Ok(BatchOutcome { ok:true, text:receipts.into_text(),
                        rejected_before_execution:false, expect_passed:false, observation });
                }
                continue;
            }
            let reply = self.call_with_timeout("run_steps", payload.clone(), remaining, stop).await
                .map_err(|e| receipts.stop_message(tool, "结果未知，先核对再决定是否重试", &e))?;
            let geometry = platform::window_geometry(obs.target).unwrap_or(obs.geometry);
            let mut result = BatchOutcome::parse(obs, geometry, reply);
            result.rejected_before_execution &= !sent_prefix;
            if !result.ok || (last && live.is_none()) {
                return Ok(receipts.finish(tool, result));
            }
            if k < n {
                receipts.reported += 1;
            } else if live.is_some() {
                // The driver's prose numbers the same step again and uses desktop coordinates.
                let status = if result.expect_passed { "核对通过" } else { "已发送" };
                if let Some(target) = clicked {
                    receipts.record(tool, "CUA", &format!("{status} → {} {}", target["role"].as_str().unwrap_or_default(), target["label"]));
                } else {
                    receipts.record(tool, "CUA", status);
                }
            } else {
                receipts.record_reply(tool, &result);
            }
            if last {
                result.text = receipts.into_text();
                return Ok(result);
            }
            if escape { lease.take(); }
        }
        Err("缺少可执行步骤".into())
    }

    pub(crate) async fn run_steps(
        &self,
        obs: &Observation,
        args: &Value,
        app: Option<&AppHandle>,
        stop: &AtomicBool,
    ) -> Result<BatchOutcome, String> {
        if let Some(err) = cancellation(stop) {
            return Err(err.message);
        }
        let (payload, needs_foreground, repeats) = self.driver_steps(obs, args, stop, false).await?;
        if repeats.iter().any(|&n| n > 1) || payload["steps"].as_array().unwrap().iter().enumerate()
            .any(|(i, s)| {
                #[cfg(windows)]
                if local_key(s, &payload["delivery_mode"]).is_some() { return true; }
                local_pointer(s, &payload["delivery_mode"]).is_some() || i > 0 && bound_click(s)
            }) {
            return self.checked_steps(obs, args, app, stop, None, None, (payload, needs_foreground, repeats)).await;
        }
        let _lease = if needs_foreground {
            let escape=payload["steps"].as_array().is_some_and(|steps|steps.iter().any(sends_escape));
            let mut lease = ForegroundLease::enter(app, None, escape).map_err(|e| e.message)?;
            if obs.target.is_desktop() {
                lease.raise(obs.target, false).map_err(|e| e.message)?;
            }
            Some(lease)
        } else {
            None
        };
        let reply = self
            .call_with_timeout("run_steps", payload, Duration::from_secs(65), stop)
            .await?;
        let geometry = platform::window_geometry(obs.target).unwrap_or(obs.geometry);
        Ok(BatchOutcome::parse(obs, geometry, reply))
    }

    pub(crate) async fn verify_state(
        &self,
        obs: &Observation,
        args: &Value,
        stop: &AtomicBool,
    ) -> Result<(String, String), String> {
        if let Some(err) = cancellation(stop) {
            return Err(err.message);
        }
        if obs.target.is_desktop() {
            return Err("verify_state 仅支持具体应用窗口，请先 observe 目标应用".into());
        }
        if let Some(pid) = args.get("pid") {
            if pid.as_i64() != Some(obs.target.pid) {
                return Err("不允许跨进程操作".into());
            }
        }
        if let Some(window_id) = args.get("window_id") {
            if window_id.as_i64() != Some(obs.target.id) {
                return Err("不允许跨窗口操作".into());
            }
        }
        let expect = args
            .get("expect")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty() && items.len() <= 8)
            .ok_or_else(|| "expect 必须包含 1 到 8 条断言".to_string())?
            .clone();
        let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(3000).min(10000);
        let stable_samples = if timeout_ms == 0 {
            1
        } else {
            args["stable_samples"].as_u64().unwrap_or(2).clamp(1, 5)
        };
        let include_screenshot = args["include_screenshot"].as_bool().unwrap_or(false);
        let payload = json!({
            "pid": obs.target.pid,
            "window_id": obs.target.id,
            "expect": expect,
            "timeout_ms": timeout_ms,
            "stable_samples": stable_samples,
            "include_screenshot": include_screenshot,
        });
        let reply = self
            .call_with_timeout("verify_state", payload, Duration::from_secs(15), stop)
            .await?;
        let mut text = content_text(&reply);
        let state = &reply["structuredContent"];
        if let Some(checks) = state["predicates"].as_array() {
            for check in checks {
                let evidence = check["unknown_reason"].as_str().or_else(|| check["observed_json"].as_str());
                if let Some(detail) = evidence {
                    text.push_str(&format!("\n[{}] {} {}", check["index"], check["status"], detail.chars().take(300).collect::<String>()));
                }
            }
        }
        if text.is_empty() { text = state.to_string(); }
        Ok((parse_verify_status(&reply), text))
    }

    pub(crate) async fn run_script(
        &self,
        allowed_app: &str,
        observed_app: Option<&str>,
        allowed_pid: Option<i64>,
        args: &Value,
        app: Option<&AppHandle>,
        stop: &AtomicBool,
    ) -> Result<(bool, String), String> {
        if let Some(err) = cancellation(stop) {
            return Err(err.message);
        }
        let script = args
            .get("script")
            .and_then(Value::as_str)
            .filter(|script| !script.is_empty() && script.len() <= 32768)
            .ok_or_else(|| "script 必须为 1 到 32768 字节的字符串".to_string())?;
        let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(45000).clamp(1000, 90000);
        let max_calls = args["max_calls"].as_u64().unwrap_or(150).clamp(1, 200);
        let allow_foreground = args["allow_foreground"] == true
            || args["delivery_mode"] == "foreground"
            || args["mode"] == "foreground";
        let _lease = if allow_foreground {
            Some(ForegroundLease::enter(app, None, false).map_err(|e| e.message)?)
        } else {
            None
        };
        let wrapped = wrap_scoped_script(
            allowed_app,
            observed_app,
            allowed_pid,
            allow_foreground,
            script,
        );
        let payload = json!({
            "script": wrapped,
            "timeout_ms": timeout_ms,
            "max_calls": max_calls,
        });
        let reply = self
            .call_with_timeout("run_script", payload, Duration::from_millis(timeout_ms + 5000), stop)
            .await?;
        let state = &reply["structuredContent"];
        let ok = reply["isError"] != true
            && state["ok"].as_bool().unwrap_or(true)
            && !matches!(state["status"].as_str(), Some("failed" | "error" | "refused" | "timeout"));
        let mut text = content_text(&reply);
        if text.is_empty() {
            text = serde_json::to_string(state).unwrap_or_default();
        }
        Ok((ok, text))
    }

    pub(crate) async fn invoke_menu(
        &self,
        target: WindowTarget,
        path: &[String],
        stop: &AtomicBool,
    ) -> Result<String, String> {
        if let Some(err) = cancellation(stop) {
            return Err(err.message);
        }
        if target.is_desktop() {
            return Err("invoke_menu 仅支持具体应用窗口".into());
        }
        if path.is_empty() || path.len() > 16 || path.iter().any(|part| part.trim().is_empty()) {
            return Err("菜单路径无效（需包含 1 到 16 个非空菜单项）".into());
        }
        let mut payload = target_args(target);
        payload["path"] = serde_json::to_value(path).map_err(|e| e.to_string())?;
        payload["delivery_mode"] = json!("background");
        let reply = self
            .call_with_timeout("invoke_menu", payload, Duration::from_secs(15), stop)
            .await?;
        let state = &reply["structuredContent"];
        if reply["isError"] == true
            || state["status"].as_str() == Some("refused")
            || state["effect"].as_str() == Some("refused")
        {
            let text = content_text(&reply);
            if !text.is_empty() {
                return Err(text);
            }
            let code = state["code"]
                .as_str()
                .or_else(|| state["refusal"]["code"].as_str())
                .unwrap_or("refused");
            return Err(format!("Cua Driver 拒绝菜单操作（{code}）"));
        }
        let text = content_text(&reply);
        Ok(if text.is_empty() { format!("已触发菜单：{}", path.join(" → ")) } else { text })
    }
}

fn outcome(reply: &Value) -> ActionResult {
    let r = &reply["structuredContent"];
    if r["effect"] == "refused" || r["status"] == "refused" {
        let code = r["code"].as_str().or_else(|| r["refusal"]["code"].as_str()).unwrap_or("refused");
        let reason = match code {
            "background_unavailable" | "background_unsupported" | "facility_unavailable" => {
                Reason::BackgroundUnsupported
            }
            "permission_denied" | "permissions_pending" => Reason::PermissionDenied,
            "stale_revision" | "stale_capture" | "element_outside_target_window" | "stale_snapshot" => {
                Reason::StaleSnapshot
            }
            _ => Reason::ActionFailed,
        };
        return ActionResult::refused(reason, format!("Cua Driver 拒绝操作（{code}），请重新 observe"));
    }
    if reply["isError"] != true {
        match r["effect"].as_str() {
            Some("confirmed") => return ActionResult::delivered(Effect::Confirmed, "Cua Driver 已读回核实"),
            Some("unverifiable") => {
                return ActionResult::delivered(Effect::Unverifiable, "已投递，效果未确认");
            }
            Some("suspected_noop") => return ActionResult::delivered(Effect::SuspectedNoop, "未检测到预期变化"),
            _ => {}
        }
    }
    ActionResult::uncertain("Cua Driver 效果未知，请先 observe，勿重复操作")
}

async fn foreground_drag(session: &Driver, input: ForegroundInput<'_>, obs: &Observation, current: WindowGeometry, args: &Value) -> Result<String, ActionResult> {
    let geometry = pointer_geometry(obs, current);
    let path = if let Some(points) = args.get("points") {
        screen_path(points, geometry).map_err(invalid)?
    } else {
        vec![
            point("drag", args, geometry, "from_x", "from_y").map_err(invalid)?,
            point("drag", args, geometry, "to_x", "to_y").map_err(invalid)?,
        ]
    };
    #[cfg(windows)]
    let (duration, steps) = {
        let duration = args["duration_ms"].as_u64().or_else(|| args["hold_ms"].as_u64());
        let steps = args.get("steps").map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| invalid("拖动步数必须是整数"))).transpose()?;
        (duration, steps)
    };
    #[cfg(windows)]
    let (mut pointer, window) = {
        let window = platform::check_pointer(input, path[0].0, path[0].1, input.target).map_err(ActionResult::uncertain)?;
        (platform::Mouse::begin(None).await.map_err(ActionResult::uncertain)?, window)
    };
    session.cursor(path[0], None, false, input.stop).await.map_err(ActionResult::uncertain)?;
    #[cfg(windows)]
    pointer.press(input, window, path[0], args["button"].as_str().unwrap_or("left")).map_err(ActionResult::uncertain)?;
    #[cfg(target_os = "macos")]
    let mut pointer = platform::begin_drag(input, path[0].0, path[0].1).map_err(ActionResult::uncertain)?;
    #[cfg(target_os = "macos")]
    let (duration, steps) = (args["hold_ms"].as_u64(), None);
    let mut at = path[0];
    let movement = async {
        for (wait, point) in super::super::drag_schedule(&path, duration, steps) {
            #[cfg(windows)]
            if !wait.is_zero() { tokio::time::sleep(wait).await; }
            #[cfg(target_os = "macos")]
            std::thread::sleep(wait);
            let Some((x, y)) = point else { break };
            pointer.drag(input, x, y)?;
            at = (x, y);
            session.cursor(at, Some(true), false, input.stop).await?;
        }
        Ok::<_, String>(())
    };
    #[cfg(windows)]
    let movement = platform::Mouse::interruptible(input, movement).await;
    #[cfg(target_os = "macos")]
    let movement = movement.await;
    // Drop also releases a held button if movement is cancelled or fails.
    let release = movement.and_then(|()| pointer.up());
    drop(pointer);
    let visual = session.cursor(at, Some(false), false, &AtomicBool::new(false)).await;
    release.and(visual).map_err(ActionResult::uncertain)?;
    Ok(drag_receipt(obs, &path))
}

fn drag_receipt(obs: &Observation, path: &[(f64, f64)]) -> String {
    let (x, y) = obs.screenshot_point(path[0]);
    let (u, v) = obs.screenshot_point(path[path.len() - 1]);
    // Endpoints alone lose the entire extent of a closed stroke.
    let (mut left, mut top, mut right, mut bottom) = (x, y, x, y);
    for &point in &path[1..] {
        let (px, py) = obs.screenshot_point(point);
        left = left.min(px);
        top = top.min(py);
        right = right.max(px);
        bottom = bottom.max(py);
    }
    format!("已发送 {} 点轨迹，截图像素范围 ({left},{top})–({right},{bottom})，首尾位移 ({},{})", path.len(), u - x, v - y)
}

fn screen_path(points: &Value, geometry: WindowGeometry) -> Result<Vec<(f64, f64)>, &'static str> {
    use serde::Deserialize;
    let mut path = Vec::<(f64, f64)>::deserialize(points).map_err(|_| "points 应为 [[x,y],…]")?;
    if path.len() < 2 { return Err("拖动至少需要两个点"); }
    for p in &mut path {
        if !(0.0..=1000.0).contains(&p.0) || !(0.0..=1000.0).contains(&p.1) {
            return Err("坐标超出截图范围");
        }
        *p = screen_point(geometry, p.0, p.1);
    }
    Ok(path)
}

fn pixels(
    obs: &Observation, frame: &Capture, args: &serde_json::Map<String, Value>, name: &str, prefix: &str,
) -> Result<(u64, u64), ActionResult> {
    let (width, height) = frame.pixel_size()
        .ok_or_else(|| invalid("当前快照未包含有效截图，请 observe(include_screenshot:true) 或改用控件操作"))?;
    let coordinate = |axis, size: u64| {
        let key = format!("{prefix}{axis}");
        let n = match args.get(&key) {
            None if name == "scroll" => 500.,
            Some(v) => {
                v.as_f64().filter(|v| (0.0..=1000.).contains(v)).ok_or_else(|| invalid("坐标超出截图范围"))?
            }
            None => return Err(invalid(format!("缺少 {key}"))),
        };
        // The foreground image includes the window borders the driver may crop.
        let mut pixel = n * size as f64 / 1000.;
        if obs.capture.window_pixels().is_some() && let Some((x,y,w,h)) = frame.bounds {
            let (wx,wy,ww,wh) = obs.geometry.rect;
            let (start, span, origin, extent) = if axis == "x" { (wx, ww, x, w) } else { (wy, wh, y, h) };
            pixel = (start - origin + n * span / 1000.) * size as f64 / extent;
        }
        Ok((pixel.floor() as u64).min(size.saturating_sub(1)))
    };
    Ok((coordinate("x", width)?, coordinate("y", height)?))
}

type Step = (&'static str, Value);

fn plan(obs: &Observation, name: &str, args: &Value, foreground: bool) -> Result<Vec<Step>, ActionResult> {
    let desktop = obs.target.is_desktop();
    let mut p = if desktop { json!({"scope":"desktop"}) } else { target_args(obs.target) };
    let mode = if foreground { "foreground" } else { "background" };
    let mut steps = vec![];
    let key = |key: &str, mods: Value| {
        let mut request = p.clone();
        request["key"] = json!(key);
        request["modifiers"] = mods;
        request["delivery_mode"] = json!(mode);
        ("press_key", request)
    };
    match name {
        "ax_press" | "ax_set_value" => {
            let element = obs
                .elements
                .iter()
                .find(|e| Some(e.id as u64) == args["ref_id"].as_u64())
                .ok_or_else(|| invalid("请用最新 observe 的控件编号"))?;
            p["element_token"] = json!(element.identity.token());
            if name == "ax_press" {
                for key in ["button", "count"] {
                    if let Some(v) = args.get(key) { p[key] = v.clone(); }
                }
                p["delivery_mode"] = json!(mode);
                steps.push(("click", p));
            } else {
                p["value"] = json!(args["value"].as_str().ok_or_else(|| invalid("缺少文本"))?);
                steps.push(("set_value", p));
            }
        }
        "click" | "scroll" | "drag" => {
            let params = args.as_object().ok_or_else(|| invalid("缺少操作参数"))?;
            p["delivery_mode"] = json!(mode);
            if name == "drag" {
                if let Some(hold) = args.get("hold_ms") { p["duration_ms"] = hold.clone(); }
                for prefix in ["from_", "to_"] {
                    let (x, y) = pixels(obs, &obs.capture, params, name, prefix)?;
                    p[format!("{prefix}x")] = json!(x);
                    p[format!("{prefix}y")] = json!(y);
                }
                steps.push(("drag", p));
            } else {
                let (x, y) = pixels(obs, &obs.capture, params, name, "")?;
                p["x"] = json!(x);
                p["y"] = json!(y);
                if name == "click" {
                    p["capture_id"] = json!(obs.capture.id);
                    p["button"] = json!(args["button"].as_str().unwrap_or("left"));
                    p["count"] = json!(args["count"].as_u64().unwrap_or(1).clamp(1, 3));
                    steps.push(("click", p));
                } else {
                    for (direction, amount) in wheel(args) {
                        p["direction"] = json!(direction);
                        p["amount"] = json!(amount);
                        steps.push(("scroll", p.clone()));
                    }
                }
            }
        }
        "type_text" => {
            if args["replace"] == true {
                steps.push(key("a", json!([MOD_KEY])));
            }
            let mut text = p.clone();
            text["delivery_mode"] = json!(mode);
            text["text"] = json!(args["text"].as_str().ok_or_else(|| invalid("缺少文本"))?);
            text["literal"] = json!(true);
            steps.push(("type_text", text));
            if args["press_enter"] == true {
                steps.push(key("return", json!([])));
            }
        }
        "send_hotkey" => {
            let k = super::hotkey(args).map_err(invalid)?;
            let mut mods = Vec::new();
            for m in modifiers(args) {
                mods.push(match m.to_lowercase().as_str() {
                    "mod" => MOD_KEY,
                    "cmd" | "meta" | "command" | "win" => if cfg!(target_os = "macos") { "cmd" } else { "win" },
                    "ctrl" | "control" => "ctrl",
                    "alt" | "option" => if cfg!(target_os = "macos") { "option" } else { "alt" },
                    "shift" => "shift",
                    _ => return Err(invalid("未知修饰键")),
                });
            }
            steps.push(key(k, json!(mods)));
        }
        "window_control" if !desktop => steps.push(match args["action"].as_str() {
            Some("focus") => ("bring_to_front", p),
            Some("maximize") => if cfg!(target_os = "macos") { key("f", json!(["ctrl", "cmd"])) } else { key("up", json!(["win"])) },
            Some("minimize") => if cfg!(target_os = "macos") { key("m", json!(["cmd"])) } else { key("down", json!(["win"])) },
            Some("close_tab") => key("w", json!([MOD_KEY])),
            _ => return Err(invalid("未知窗口操作")),
        }),
        _ => return Err(invalid("不支持的操作")),
    }
    if steps.is_empty() {
        return Err(invalid("空操作"));
    }
    Ok(steps)
}

pub(crate) async fn run(
    session: &Driver,
    app: Option<AppHandle>,
    stop: &Arc<AtomicBool>,
    name: &str,
    args: &Value,
    obs: &Observation,
) -> (bool, String) {
    // UIA SetValue can reset EM_GETMODIFY. Verify the same edit changed
    // before restoring its dirty flag, even when no disk path was bound.
    #[cfg(windows)]
    let changed = (name == "ax_set_value").then(|| {
        let wanted = args["value"].as_str()?;
        let before = super::super::win_edit::visible(obs)?;
        (before.replace("\r\n", "\n") != wanted.replace("\r\n", "\n")).then_some(wanted)
    }).flatten();
    let result = match execute(session, app.as_ref(), stop, name, args, obs).await {
        Ok(r) | Err(r) => r.tool_output(),
    };
    #[cfg(windows)]
    if result.0 && !stop.load(Ordering::SeqCst) && let Some(value) = changed {
        super::super::win_edit::mark_changed(obs, value);
    }
    result
}

async fn execute(
    session: &Driver,
    app: Option<&AppHandle>,
    stop: &AtomicBool,
    name: &str,
    args: &Value,
    obs: &Observation,
) -> Result<ActionResult, ActionResult> {
    if let Some(err) = cancellation(stop) {
        return Err(err);
    }
    let target = obs.target;
    let geometry = current_geometry(target, obs.geometry)?;
    let foreground = match args["mode"].as_str() {
        None | Some("background") => target.is_desktop() || name == "window_control",
        Some("foreground") => true,
        _ => return Err(invalid("未知投递模式")),
    };
    let mut lease = if foreground {
        Some(ForegroundLease::enter(app, None, args["key"].as_str().is_some_and(|k| k.eq_ignore_ascii_case("esc") || k.eq_ignore_ascii_case("escape")))?)
    } else {
        None
    };
    if name == "hover" {
        let lease = lease.as_mut().ok_or_else(|| unsupported("悬停需要显式前台"))?;
        lease.raise(target, !target.is_desktop())?;
        let current = current_geometry(target, geometry)?;
        let (x, y) = point(name, args, pointer_geometry(obs, current), "x", "y").map_err(invalid)?;
        session.cursor((x, y), None, false, stop).await.map_err(ActionResult::uncertain)?;
        return Ok(action_result(
            platform::hover(ForegroundInput { target, stop }, x, y).map(|_| "已投递悬停事件".into()),
        ));
    }
    if name == "drag" && let Some(lease) = lease.as_mut() {
        lease.raise(target, !target.is_desktop())?;
        let detail = foreground_drag(session, ForegroundInput { target, stop }, obs, current_geometry(target, geometry)?, args).await?;
        return Ok(ActionResult::delivered(Effect::Unverifiable, detail));
    }
    #[cfg(windows)]
    if let Some(lease) = lease.as_mut() && (matches!(name, "click" | "ax_press")
        || name == "send_hotkey" && platform::vk_code(hotkey(args).map_err(invalid)?).is_some()) {
        lease.raise(target, !target.is_desktop())?;
        let current = current_geometry(target, geometry)?;
        let input = ForegroundInput { target, stop };
        let detail = if name == "ax_press" {
            foreground_action(session, input, current, "click", &referenced_click(obs, args)?, input.target, None, None).await?
        } else {
            foreground_action(session, input, pointer_geometry(obs, current), name, args, input.target, None, None).await?
        };
        return Ok(ActionResult::delivered(Effect::Unverifiable, detail));
    }
    let steps = plan(obs, name, args, foreground)?;
    if let Some(lease) = lease.as_mut() {
        // macOS may report a focused window even when its sibling covers the
        // requested point. Verify the actual recipient before a global gesture.
        if name != "window_control" {
            lease.raise(target, !target.is_desktop())?;
        }
        let current = current_geometry(target, geometry)?;
        let input = ForegroundInput { target, stop };
        if matches!(name, "click" | "scroll") {
            let (x, y) = point(name, args, current, "x", "y").map_err(invalid)?;
            platform::verify_hit(input, x, y).map_err(|e| ActionResult::refused(Reason::WindowUnavailable, e))?;
        }
    }
    let mut result = None;
    let repeat = if name == "send_hotkey" { super::super::key_repeat(args) as usize } else { 1 };
    for (tool, params) in steps.into_iter().flat_map(|step| std::iter::repeat_n(step, repeat)) {
        if let Some(err) = cancellation(stop) {
            return Err(if result.is_some() { err.after_partial_delivery() } else { err });
        }
        current_geometry(target, geometry)
            .map_err(|e| if result.is_some() { e.after_partial_delivery() } else { e })?;
        if foreground && name != "window_control" && !platform::is_foreground(target) {
            let e = ActionResult::refused(Reason::ForegroundUnavailable, "前台已切换，请重新 observe");
            return Err(if result.is_some() { e.after_partial_delivery() } else { e });
        }
        let reply = session
            .call(tool, params, stop)
            .await
            .map_err(|e| ActionResult::uncertain(format!("{e}，先 observe，勿重放")))?;
        let r = if tool == "bring_to_front" && platform::is_foreground(target) {
            ActionResult::delivered(Effect::Confirmed, "目标已在前台")
        } else {
            outcome(&reply)
        };
        if !matches!(r.delivery, Delivery::Delivered) || matches!(r.effect, Some(Effect::SuspectedNoop)) {
            return Err(if result.is_some() { r.after_partial_delivery() } else { r });
        }
        result = Some(r);
    }
    Ok(result.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires the bundled Cua driver and an interactive desktop"]
    async fn local_and_cua_moves_share_one_virtual_cursor() {
        let driver = Driver::default();
        let local = driver.clone();
        let stop = AtomicBool::new(false);
        local.cursor((124., 152.), None, false, &stop).await.unwrap();
        let state = driver.call("get_agent_cursor_state", json!({}), &stop).await.unwrap();
        let first = &state["structuredContent"];
        assert_eq!(first["enabled"], true);
        assert_eq!(first["position"], json!({"x":124., "y":152.}));
        let point = json!({"x":370., "y":210.});
        driver.call("move_cursor", point.clone(), &stop).await.unwrap();
        let state = local.call("get_agent_cursor_state", json!({}), &stop).await.unwrap();
        let second = &state["structuredContent"];
        assert_eq!(second["session"], first["session"]);
        assert_eq!(second["motion"], first["motion"]);
        assert_eq!(second["position"], point);
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires the bundled driver and an interactive desktop with the mouse stationary"]
    async fn virtual_drag_does_not_generate_physical_mouse_moves() {
        use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
        let driver = Driver::default();
        let stop = AtomicBool::new(false);
        // A private window under the stationary pointer receives Windows' synthetic
        // moves on z-order changes. No capture or clicks into the user's apps.
        let mut pos = POINT::default();
        unsafe { GetCursorPos(&mut pos) }.unwrap();
        let window = unsafe {
            CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, windows::core::w!("BUTTON"),
                windows::core::w!(""), WS_POPUP | WS_VISIBLE, pos.x - 16, pos.y - 16,
                32, 32, None, None, None, None)
        }.unwrap();
        let moved = || unsafe {
            PeekMessageW(&mut MSG::default(), Some(window), WM_MOUSEMOVE, WM_MOUSEMOVE, PM_REMOVE).as_bool()
        };
        driver.cursor((124., 152.), None, false, &stop).await.unwrap();
        assert_eq!(unsafe { WindowFromPoint(pos) }, window);
        while moved() {}
        let mut unexpected = 0;
        for i in 1..=20 {
            driver.cursor((124. + 8. * i as f64, 152.), Some(true), false, &stop).await.unwrap();
            tokio::time::sleep(Duration::from_millis(16)).await;
            unexpected += usize::from(moved());
        }
        driver.cursor((284., 152.), Some(false), false, &stop).await.unwrap();
        unsafe { DestroyWindow(window) }.unwrap();
        assert_eq!(unexpected, 0, "extra WM_MOUSEMOVE during the virtual stroke");
    }

    #[test]
    fn handoff_compares_the_actual_control_in_its_window() {
        let control = json!({"window":42,"pid":7,"role":"Button","label":"清除","frame":[1,2,3,4]});
        let prior = json!({"control":control});
        assert!(same_control(&prior, &control));
        for (key, value) in [("label",json!("四")),("window",json!(41)),("pid",json!(9)),
            ("role",json!("MenuItem")),("frame",json!([4,3,2,1]))] {
            let mut other = control.clone();
            other[key] = value;
            assert!(!same_control(&prior, &other));
        }
    }

    #[test]
    fn binds_actions_to_the_observed_window_and_capture() {
        let target = WindowTarget { pid: 7, id: 42 };
        let geometry = WindowGeometry { rect: (5., 6., 400., 200.), scale: 2. };
        let reply = json!({
            "content":[{"mimeType":"image/png","data":"AA=="}],
            "structuredContent":{"pid":7,"window_id":42,"capture_id":"frame",
                "screenshot_width":800,"screenshot_height":400,
                "observations":[{"label":"当前模式","value":"编辑"}],
                "elements":[{"element_index":0,"role":"Button","label":"保存","element_token":"token"},
                            {"element_index":8,"role":"MenuItem","element_token":"s1:8"}]}
        });
        assert!(parse_observation(WindowTarget { pid: 7, id: 41 }, geometry, reply.clone(), None, true).is_err());
        let obs = parse_observation(target, geometry, reply, None, true).unwrap();
        let state = crate::computer::window_state(&obs);
        assert!(state.contains("当前模式\n编辑"));
        assert!(!state.contains("保存"));
        assert!(crate::computer::format_observation(&obs).contains("#0 [Button] \"保存\""));
        let steps = plan(&obs, "ax_press", &json!({"ref_id":0,"window_id":13}), false).ok().unwrap();
        assert_eq!(steps[0].1, json!({"pid":7,"window_id":42,"delivery_mode":"background","element_token":"token"}));
        let press = plan(&obs, "ax_press", &json!({"ref_id":8,"button":"right","count":1}), true).ok().unwrap();
        assert_eq!(press[0].1["delivery_mode"], "foreground");
        assert_eq!(press[0].1["element_token"], "s1:8");
        assert_eq!(press[0].1["button"], "right");
        assert_eq!(press[0].1["count"], 1);
        let (batch, _) = prepare_run_steps(&obs, &json!({"steps":[{"ax_press":{"ref_id":8}}]})).unwrap();
        assert_eq!(batch["steps"][0]["click"]["element_token"], "s1:8");
        assert!(plan(&obs, "ax_press", &json!({"ref_id":2}), false).is_err());
        let steps = plan(&obs, "click", &json!({"x":1000,"y":500}), false).ok().unwrap();
        assert_eq!(steps[0].1["x"], 799);
        assert_eq!(steps[0].1["y"], 200);
        assert_eq!(steps[0].1["capture_id"], "frame");
        for foreground in [true, false] {
            let steps = plan(&obs, "type_text", &json!({"text":"abc","replace":true,"press_enter":true}), foreground).ok().unwrap();
            assert_eq!(steps[0].1["modifiers"], json!([MOD_KEY]));
            assert_eq!(steps[0].1["key"], "a");
            assert_eq!(steps[1].1["text"], "abc");
            assert_eq!(steps[2].1["key"], "return");
        }
    }

    #[test]
    fn zoom_uses_the_observed_image_without_changing_click_coordinates() {
        use crate::computer::image_asset;
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.capture = Capture { id: "driver".into(), width: 800, height: 400, ..Default::default() };
        let mut view = image::DynamicImage::new_rgb8(4, 2);
        view.as_mut_rgb8().unwrap().put_pixel(2, 1, image::Rgb([10, 20, 30]));
        obs.image_data_url = Some(image_asset::preview(&view, false).unwrap());
        let crop = tauri::async_runtime::block_on(image_asset::zoom(&obs,
            &json!({"x":500,"y":500,"w":500,"h":500}))).unwrap();
        assert_eq!(crop, image_asset::preview(&view.crop_imm(2, 1, 2, 1), false).unwrap());
        let mut original = image::DynamicImage::new_rgba8(8, 4);
        original.as_mut_rgba8().unwrap().put_pixel(4, 2, image::Rgba([10,20,30,255]));
        obs.capture.original = Some(Arc::new(original));
        let raw = tauri::async_runtime::block_on(obs.screenshot()).unwrap().to_rgba8();
        assert_eq!(raw.dimensions(), (8, 4));
        assert_eq!(raw.get_pixel(4, 2).0, if cfg!(windows) { [30,20,10,255] } else { [10,20,30,255] });
        let steps = plan(&obs, "click", &json!({"x":500,"y":500}), true).ok().unwrap();
        assert_eq!(steps[0].1["x"], 400);
        assert_eq!(steps[0].1["y"], 200);
        assert_eq!(steps[0].1["capture_id"], "driver");
    }

    #[test]
    fn script_invalidation_drops_both_pixels_and_element_handles() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.capture = Capture { id: "old".into(), width: 10, height: 10, ..Default::default() };
        obs.image_data_url = Some("data:image/png;base64,AQ==".into());
        obs.driver_snapshot_id = Some("before".into());
        obs.invalidate_snapshot();
        assert!(obs.image_data_url.is_none() && obs.elements.is_empty() && obs.driver_snapshot_id.is_none());
        assert!(plan(&obs, "click", &json!({"x":1,"y":1}), false).is_err());
        assert!(plan(&obs, "ax_press", &json!({"ref_id":1}), false).is_err());
        assert!(prepare_run_steps(&obs, &json!({"steps":[{"click":{"role":"button","name":"OK"}}]})).is_ok());
    }

    #[test]
    fn window_text_includes_selected_controls_without_listing_alternatives() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let reply = json!({"structuredContent":{"pid":7,"window_id":42,
            "observations":[{"label":"画布"}],
            "elements":[
                {"element_index":1,"element_token":"s1:1","label":"画笔","value":"画笔","selected":true},
                {"element_index":2,"element_token":"s1:2","label":"颜色 1: 橙色","selected":true},
                {"element_index":3,"element_token":"s1:3","label":"椭圆","selected":false}
            ]}});
        let read = parse_observation(obs.target, obs.geometry, reply, None, false).unwrap();
        assert_eq!(read.visible_text, "画布\n已选中：画笔、颜色 1: 橙色");
        assert_eq!(read.elements.len(), 3);
    }

    #[test]
    fn missing_capture_keeps_readable_rows_but_never_pixels() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let mut reply = json!({"content":[{"mimeType":"image/png","data":"AA=="}],
            "structuredContent":{"pid":7,"window_id":42,"screenshot_width":80,"screenshot_height":40,
            "observations":[{"label":"Ready","value":"Ready"}]}});
        let parse = |reply| parse_observation(obs.target, obs.geometry, reply, Some(&obs), true);
        let text = parse(reply.clone()).unwrap();
        assert_eq!(text.visible_text, "Ready");
        assert!(text.image_data_url.is_none());
        assert!(plan(&text, "click", &json!({"x":1,"y":1}), false).is_err());
        reply["structuredContent"]["observations"] = json!([]);
        reply["structuredContent"]["capture_id"] = json!("bad");
        reply["structuredContent"]["screenshot_frame_valid"] = json!(false);
        reply["structuredContent"]["degraded_reason"] = json!("surface unavailable");
        assert!(parse(reply).err().unwrap().contains("surface unavailable"));
    }

    #[test]
    fn parses_incremental_since_without_screenshot() {
        let target = WindowTarget { pid: 7, id: 42 };
        let geometry = WindowGeometry { rect: (5., 6., 400., 200.), scale: 2. };
        let mut prev_obs = sample_observation(target);
        prev_obs.image_data_url = Some("data:image/png;base64,AQID".into());
        prev_obs.capture = Capture {
            id: "prev-frame".into(),
            width: 320,
            height: 200,
            ..Default::default()
        };
        prev_obs.elements[0].identity = platform::ElementIdentity::from_token("s00000001:0".into());
        let reply = json!({
            "content":[{"type":"text","text":"no change"}],
            "structuredContent":{"pid":7,"window_id":42,"since_status":"no_change",
                "snapshot_id":"s00000002","tree_diff":"no change"}
        });
        let obs = parse_observation(target, geometry, reply, Some(&prev_obs), false).unwrap();
        assert_eq!(obs.capture.width, 0);
        assert!(obs.image_data_url.is_none());
        assert_eq!(obs.driver_snapshot_id.as_deref(), Some("s00000002"));
        assert_eq!(obs.diff_text.as_deref(), Some("no change"));
        assert_eq!(obs.elements.len(), 1);
        assert_eq!(obs.elements[0].identity.token(), "s00000002:0");
    }

    #[test]
    fn distinguishes_refusal_from_missing_confirmation() {
        let refused = outcome(&json!({"structuredContent":{"status":"refused","code":"stale_capture"}}));
        assert!(matches!(refused.delivery, Delivery::Refused));
        assert!(matches!(outcome(&json!({})).delivery, Delivery::Unknown));
        assert!(matches!(
            outcome(&json!({"isError":true,"structuredContent":{"effect":"confirmed"}})).delivery,
            Delivery::Unknown
        ));
    }

    #[test]
    fn taskbar_buttons_and_window_targets_have_distinct_ids_in_one_choice() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let taskbar = [(obs.target, obs.elements[0].clone())];
        let choices = &click_choices(&obs.elements, &[], obs.geometry, Some(&taskbar))[0];
        assert_eq!(choices["1"], "button OK");
        assert_eq!(choices["t1"], "任务栏按钮「OK」");
        assert!(choices["none"].is_string());
    }

    #[test]
    fn live_click_sources_do_not_share_a_choice_list() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let taskbar = [(obs.target, obs.elements[0].clone())];
        let lines = [crate::kit::ocr::Line { text:"目录".into(), x:0., y:0., w:0.5, h:0.1, spans:vec![] }];
        let hits = live_ocr::candidates(&lines, "目录");
        let controls = click_choices(&obs.elements, &[], obs.geometry, Some(&taskbar));
        let ocr = click_choices(&[], &hits, obs.geometry, None);
        let mut icons = Vec::new();
        let mut state = json!({"本次点击目标":{"name":"目录"}});
        add_gallery(&mut state, &mut icons, "sheet".into(), &[[0.1, 0.2, 0.1, 0.1]]);
        assert_eq!(icons[0]["v1"], "(100,200)");
        for (choices, keys) in [(controls, vec!["1","t1"]), (ocr, vec!["ocr0"]), (icons, vec!["v1"])] {
            assert_eq!(choices[0].as_object().unwrap().len(), keys.len() + 1);
            for key in keys { assert!(choices[0][key].is_string()); }
        }
        assert_eq!(state[1]["image_url"], "sheet");
        assert_eq!(state.as_array().unwrap().len(), 2);
    }

    #[test]
    fn live_choice_describes_only_its_own_source() {
        let mut state = json!({"本次点击目标":{"name":"目录"}});
        let ids = ["window0".to_owned()];
        let questions = click_questions(&ids, vec![json!({"1":"目录"})], &mut state, Some("control"));
        assert!(!questions[0].1.contains("图册"));
        assert_eq!(questions[1].0, "count");
        assert_eq!(questions[1].2, json!({"单击":null,"双击":null}));
        assert_eq!(state["本次点击目标"]["name"], "目录");
        state["本次点击目标"]["count"] = json!(2);
        let mut parts = json!([{"type":"text","text":state}]);
        let questions = click_questions(&ids, vec![json!({"1":"目录"})], &mut parts, Some("control"));
        assert_eq!(questions.len(), 1);
    }

    #[test]
    fn gallery_ids_survive_system_one_grouping() {
        let mut groups = Vec::new();
        let mut state = json!({"goal":"打开目录"});
        let mut regions = vec![[0.25, 0.5, 0.1, 0.1]; 254];
        regions.push([0.75, 0.5, 0.1, 0.1]);
        add_gallery(&mut state, &mut groups, "sheet".into(), &regions);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].as_object().unwrap().len(), 255);
        assert!(groups[0]["v254"].as_str().unwrap().contains("(250,500)"));
        assert!(groups[1]["v255"].as_str().unwrap().contains("(750,500)"));
        assert!(groups.iter().all(|g| g["none"].is_string()));
        let ids = ["window0".to_owned(), "window1".to_owned()];
        let questions = click_questions(&ids, groups, &mut state, Some("gallery"));
        assert_eq!(questions.iter().map(|q| q.0).collect::<Vec<_>>(), ["window0","window1","group","count"]);
        assert!(state[0]["text"]["候选组"]["window1"]["v255"].is_string());
        assert!(questions[1].2.get("v255").is_some());
        let mut answers = json!({"window0":"v1","window1":"v255","group":"window1"});
        assert_eq!(click_answer(&answers).unwrap(), "v255");
        answers["group"] = json!("none");
        assert_eq!(click_answer(&answers).unwrap(), "none");
    }

    #[test]
    fn gallery_click_uses_the_original_window_point_and_preserves_input_options() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let points = [[0.1, 0.5, 0.1, 0.1], [0.625, 0.25, 0.1, 0.1]];
        let mut p = json!({"name":"星形图标","role":"button","hold_ms":350,"button":"right"});
        for id in ["0","v0","v3","none","ocr1","t2"] {
            assert!(gallery_click(&obs, p.as_object_mut().unwrap(), &points, id, 1).is_none());
            assert_eq!(p["name"], "星形图标");
        }
        let (receipt, index) = gallery_click(&obs, p.as_object_mut().unwrap(), &points, "v2", 2).unwrap();
        assert_eq!(index, 1);
        assert_eq!(p, json!({"x":625.,"y":250.,"count":2,"hold_ms":350,"button":"right"}));
        assert_eq!(receipt["x"], p["x"]);
        assert_eq!(receipt["y"], p["y"]);
        assert_eq!(receipt["window"], 17);
        assert_eq!(receipt["label"], "图册第2格");
    }

    #[test]
    fn text_click_dispatches_window_coordinates_and_keeps_semantic_receipt() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let lines = [crate::kit::ocr::Line { text: "下一页 返回".into(), x: 0., y: 0.45,
            w: 0.5, h: 0.1, spans: vec![] }];
        let mut params = json!({"name":"下一页"});
        let hits = live_ocr::candidates(&lines, "下一页");
        let receipt = text_click(&obs, params.as_object_mut().unwrap(), &hits[0], Some(1));
        assert_eq!(params, json!({"x":150.0,"y":500.0,"count":1}));
        assert_eq!(receipt["x"], params["x"]);
        assert_eq!(receipt["y"], params["y"]);
        assert_eq!(receipt["label"],"下一页");
        assert_eq!(receipt["ocr_line"],"下一页 返回");
        assert_eq!(receipt["window"],17);
    }

    #[test]
    fn a_unique_substring_is_only_a_candidate_and_keeps_the_recognized_text() {
        let mut obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        obs.elements[0].label = "不保存".into();
        let lines = [crate::kit::ocr::Line { text: "是否保存".into(), x: 0., y: 0.2,
            w: 0.8, h: 0.1, spans: vec![] }];
        let hits = live_ocr::candidates(&lines, "否");
        let choices = &click_choices(&obs.elements, &hits, obs.geometry, None)[0];
        assert_eq!(choices["1"], "button 不保存");
        assert!(choices["ocr0"].as_str().unwrap().contains("是否保存"));
        let mut p = json!({"name":"否"});
        let mut select = |id: &str| selected_click(&obs, p.as_object_mut().unwrap(), &obs.elements, &hits, id, Some(1), false).unwrap();
        assert!(select("none").is_none());
        assert_eq!(select("1").unwrap()["label"], "不保存");
        assert_eq!(p, json!({"element_token":"token-1","count":1}));
        let mut p = json!({"name":"否"});
        let actual = selected_click(&obs, p.as_object_mut().unwrap(), &obs.elements, &hits, "ocr0", Some(1), true).unwrap().unwrap();
        assert_eq!(actual["label"], "是否保存");
        assert!((p["x"].as_f64().unwrap() - 300.).abs() < 1e-6);
    }

    #[test]
    fn foreground_control_uses_the_selected_window_frame_and_keeps_the_receipt() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let mut fresh = obs.elements.clone();
        fresh[0].frame = Some((100, 200, 101, 51));
        let mut p = json!({"name":"OK","role":"button","button":"right","hold_ms":120});
        let receipt = selected_click(&obs, p.as_object_mut().unwrap(), &fresh, &[], "1", Some(2), true).unwrap().unwrap();
        assert_eq!(p, json!({"x":150.5,"y":225.5,"count":2,"button":"right","hold_ms":120}));
        assert_eq!(receipt, json!({"window":17,"pid":2,"role":"button","label":"OK","frame":[100,200,101,51]}));
        assert!(control_point(p.as_object_mut().unwrap(), &obs.elements[0]).is_err());
    }

    #[test]
    fn live_right_click_reaches_the_driver_as_one_right_press() {
        use crate::computer::live_batch::{dispatch, driver_args, test_calls};
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let calls = test_calls(json!([
            {"right_click":{"ref_id":1, "delivery_mode":"foreground"}},
            {"right_click":{"name":"OK", "delivery_mode":"foreground"}}
        ]));
        let steps = dispatch(&calls, true);
        for step in &steps {
            assert!(step.ui());
            let args = driver_args(&step.call.name, step.args(&[]).unwrap());
            let (mut payload, foreground) = prepare_run_steps(&obs, &args).unwrap();
            assert!(foreground);
            let [action] = payload["steps"].as_array_mut().unwrap().as_mut_slice() else { panic!() };
            let (name, params) = step_tool_and_params(action).unwrap().unwrap();
            assert_eq!(name,"click");
            if params.contains_key("name") {
                selected_click(&obs, params, &obs.elements, &[], "1", None, false).unwrap().unwrap();
            }
            assert_eq!(params["element_token"], "token-1");
            assert_eq!(params["button"], "right");
            assert_eq!(click_presses(&name, &Value::Object(params.clone())), 1);
        }
    }

    #[cfg(windows)]
    #[test]
    fn foreground_references_and_named_clicks_share_the_window_point() {
        let mut obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        obs.elements[0].frame = Some((100, 200, 100, 50));
        obs.capture.bounds = Some((10., 20., 750., 500.));
        let (batch, _) = prepare_run_steps(&obs, &json!({"delivery_mode":"foreground","steps":[
            {"click":{"ref_id":1}}, {"click":{"element_token":"token-1"}}
        ]})).unwrap();
        for step in batch["steps"].as_array().unwrap() {
            let (_, params) = local_pointer(step, &batch["delivery_mode"]).unwrap();
            let p = referenced_click(&obs, params).ok().unwrap();
            assert_eq!(point("click", &p, obs.geometry, "x", "y").unwrap(), (120.,135.));
            assert_eq!(click_hold(&p), Duration::from_millis(35));
            assert!(local_pointer(step, &json!("background")).is_none());
        }
    }

    #[test]
    fn crowded_windows_keep_every_control_and_ocr_target_in_the_request() {
        let obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let elements: Vec<_> = (1..=250).map(|id| {
            let mut element = obs.elements[0].clone();
            element.id = id;
            element
        }).collect();
        let lines = [crate::kit::ocr::Line { text: "甲 乙 丙 丁 戊 己".into(), x: 0., y: 0.,
            w: 0.9, h: 0.1, spans: vec![] }];
        let hits = live_ocr::candidates(&lines, "末尾");
        let groups = click_choices(&elements, &hits, obs.geometry, None);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].as_object().unwrap().len(), 255);
        assert_eq!(groups[0]["250"], "button OK");
        assert!(groups[1]["ocr5"].as_str().unwrap().contains('己'));
        assert!(groups.iter().all(|g| g["none"].is_string()));
    }

    #[test]
    fn executor_click_keeps_both_sources_and_works_without_controls() {
        let mut obs = sample_observation(WindowTarget { id: 17, pid: 2 });
        let lines = [crate::kit::ocr::Line { text: "不保存".into(), x: 0.5, y: 0.75,
            w: 0.25, h: 0.125, spans: vec![] }];
        let hits = live_ocr::candidates(&lines, "不保存");
        let choices = &click_choices(&obs.elements, &hits, obs.geometry, None)[0];
        assert_eq!(choices["1"], "button OK");
        assert!(choices["ocr0"].as_str().unwrap().contains("不保存"));
        assert_eq!(click_choices(&obs.elements, &[], obs.geometry, None)[0]["1"], "button OK");
        obs.elements.clear();
        assert_eq!(click_choices(&obs.elements, &hits, obs.geometry, None)[0]["ocr0"], choices["ocr0"]);
        let mut step = json!({"click":{"name":"不保存","role":"button","button":"right","count":2,"hold_ms":350}});
        let mode = json!("foreground");
        assert!(local_pointer(&step, &mode).is_none());
        let receipt = text_click(&obs, step["click"].as_object_mut().unwrap(), &hits[0], None);
        assert_eq!(step["click"], json!({"x":625.,"y":812.5,"button":"right","count":2,"hold_ms":350}));
        assert_eq!(receipt["label"],"不保存");
        assert!(same_control(&json!({"control":receipt}), &receipt));
        #[cfg(windows)]
        assert!(local_pointer(&step, &mode).is_some());
        assert!(local_pointer(&step, &json!("background")).is_none());
    }

    pub(super) fn sample_observation(target: WindowTarget) -> Observation {
        Observation {
            target,
            geometry: WindowGeometry { rect: (0.0, 0.0, 800.0, 600.0), scale: 1.0 },
            capture: Capture::default(),
            elements: vec![UiElement {
                id: 1,
                role: "button".into(),
                label: "OK".into(),
                value: String::new(),
                actions: vec!["press".into()],
                frame: None,
                #[cfg(windows)]
                path: Vec::new(),
                identity: platform::ElementIdentity::from_token("token-1".into()),
            }],
            snapshot_id: 1,
            app_name: "Safari".into(),
            window_title: "Example".into(),
            image_data_url: None,
            driver_snapshot_id: None,
            diff_text: None,
            visible_text: String::new(),
        }
    }

    #[tokio::test]
    async fn controls_join_only_their_window_and_keep_the_live_frame() {
        let w = WindowTarget { pid: 7, id: 42 };
        let frame = || async {
            let mut obs = sample_observation(w);
            obs.elements.clear();
            obs.image_data_url = Some("live".into());
            Ok(obs)
        };
        let join = |tree| crate::computer::live_vision::observe_window(frame(), Some(std::future::ready(Ok(tree))));
        assert!(join(sample_observation(WindowTarget { id: 41, ..w })).await.0.is_err());
        let mut resized = sample_observation(w);
        resized.geometry.rect.2 += 1.;
        assert!(join(resized).await.0.is_err());
        let mut tree = sample_observation(w);
        tree.capture.full_tree = true;
        tree.driver_snapshot_id = Some("s2".into());
        let obs = join(tree).await.0.unwrap();
        assert!(obs.capture.full_tree);
        assert_eq!(obs.elements[0].label, "OK");
        assert_eq!(obs.driver_snapshot_id.as_deref(), Some("s2"));
        assert_eq!(obs.image_data_url.as_deref(), Some("live"));
    }

    #[test]
    fn batch_uses_returned_state_and_final_checks_only() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let mut reply = json!({"structuredContent":{
            "ok":true, "steps":[{"expect":[{"ok":true}]}, {"ok":true}],
            "observation":{"ok":true,"state":{"pid":7,"window_id":42,"snapshot_id":"s2","tree_diff":"changed"}}
        }});
        let parse = |reply| BatchOutcome::parse(&obs, obs.geometry, reply);
        let batch = parse(reply.clone());
        assert!(!batch.expect_passed);
        assert_eq!(batch.observation.unwrap().driver_snapshot_id.as_deref(), Some("s2"));
        reply["structuredContent"]["steps"][1]["expect"] = json!([{"ok":true}]);
        assert!(parse(reply.clone()).expect_passed);
        reply["structuredContent"]["failed_step"] = json!(0);
        let failed = parse(reply.clone());
        assert!(!failed.ok && !failed.expect_passed && failed.observation.is_some());
        reply["structuredContent"]["observation"]["state"]["window_id"] = json!(43);
        let mut last = Some(sample_observation(obs.target));
        let mut id = 1;
        parse(reply).apply(&mut Default::default(), &mut last, &mut id);
        assert!(last.is_none());
        assert_eq!(id, 1);
    }

    #[test]
    fn desktop_batch_preserves_structured_step_receipts_alongside_driver_summary() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let result = BatchOutcome::parse(&obs, obs.geometry, json!({
            "content":[{"type":"text","text":"summary of the last action"}],
            "structuredContent":{
                "ok":false,"failed_step":1,"steps":[
                    {"ok":true,"message":"first action delivered"},
                    {"ok":false,"message":"second action failed"}
                ]
            }
        }));
        assert!(!result.ok);
        assert!(result.text.contains("summary of the last action"));
        assert!(result.text.contains("第 1 步"));
        assert!(result.text.contains("第 2 步"));
        assert!(result.text.find("first action delivered").unwrap() < result.text.find("second action failed").unwrap());
    }

    #[test]
    fn rejected_batch_preserves_snapshot_and_ax_names_map_to_driver_tools() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let (payload, _) = prepare_run_steps(&obs, &json!({"steps":[
            {"tool":"ax_set_value","args":{"ref_id":1,"value":"a"}},
            {"ax_press":{"ref_id":1}}
        ]})).unwrap();
        assert_eq!(payload["steps"][0]["tool"], "set_value");
        assert_eq!(payload["steps"][1]["click"]["element_token"], "token-1");
        let batch = BatchOutcome::parse(&obs, obs.geometry, json!({"isError":true,
            "structuredContent":{"code":"invalid_batch","executed":0,"ok":false}}));
        let mut last = Some(obs);
        let mut id = 1;
        assert!(!batch.apply(&mut Default::default(), &mut last, &mut id).0);
        assert_eq!(last.unwrap().snapshot_id, id);
    }

    #[test]
    fn rejected_input_reuses_the_frame_only_before_the_first_send() {
        let frame = json!({"role":"user","_live_snapshot":1,"content":[
            {"type":"text","text":"窗口截图"},{"type":"image_url","image_url":{"url":"original"}}]});
        for prior in [false, true] {
            let mut last = Some(sample_observation(WindowTarget { pid: 7, id: 42 }));
            let mut id = 1;
            let batch = BatchOutcome::unsent("未发送".into(), prior);
            assert!(!batch.apply(&mut Default::default(), &mut last, &mut id).0);
            assert_eq!(id, 1);
            let shown = crate::computer::live_prompt::project(std::slice::from_ref(&frame), Default::default(),
                last.as_ref().map(|o| o.snapshot_id), false, None);
            if prior { assert!(shown.is_empty()); }
            else { assert_eq!(shown[0]["content"][1]["image_url"]["url"], "original"); }
        }
    }

    #[tokio::test]
    async fn out_of_frame_input_does_not_expose_internal_coordinates() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.capture.bound_pixels = Some((1600, 1000));
        let mut args = json!({"steps":[{"click":{"x":1654,"y":987}},
            {"drag":{"points":[[1200,805],[1700,1110]]}}]});
        crate::computer::live_batch::from_pixels("run_steps", &mut args, obs.live_size());
        let click = &args["steps"][0]["click"];
        let err = point("click", click, obs.geometry, "x", "y").unwrap_err();
        assert!(err.contains("截图范围") && !err.contains("0..1000"));
        assert_eq!(screen_path(&args["steps"][1]["drag"]["points"], obs.geometry).unwrap_err(), "坐标超出截图范围");
        #[cfg(windows)]
        {
            let input = ForegroundInput { target: obs.target, stop: &AtomicBool::new(true) };
            let err = foreground_action(&Driver::default(), input, obs.geometry, "click", click, input.target, None, None).await.unwrap_err();
            assert!(matches!(err.delivery, Delivery::Refused));
        }
    }

    #[test]
    fn guarded_batch_keeps_each_receipt_and_the_final_observation() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let first = BatchOutcome::parse(&obs, obs.geometry, json!({
            "content": [{"type":"text","text":"focused the address bar"}],
            "structuredContent": {"ok":true,"steps":[{"expect":[{"ok":true}]}]}
        }));
        let last = BatchOutcome::parse(&obs, obs.geometry, json!({
            "content": [{"type":"text","text":"sent the search text"}],
            "structuredContent": {"ok":true,"steps":[{"ok":true}],
                "observation":{"ok":true,"state":{"pid":7,"window_id":42,"snapshot_id":"s2","tree_diff":"changed"}}}
        }));
        let mut report = GuardedBatchReceipts::new(2);
        report.record_reply("hotkey", &first);
        let result = report.finish("type_text", last);
        assert!(result.ok);
        assert!(result.text.contains("第 1/2 步（hotkey"));
        assert!(result.text.contains("第 2/2 步（type_text"));
        assert!(result.text.find("focused the address bar").unwrap() < result.text.find("sent the search text").unwrap());
        assert!(!result.expect_passed);
        assert_eq!(result.observation.unwrap().driver_snapshot_id.as_deref(), Some("s2"));
    }

    #[test]
    fn guarded_batch_reports_rejection_and_unattempted_steps() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let first = BatchOutcome::parse(&obs, obs.geometry, json!({
            "content": [{"type":"text","text":"first action delivered"}],
            "structuredContent":{"ok":true}
        }));
        let rejection = || BatchOutcome::parse(&obs, obs.geometry, json!({
            "content": [{"type":"text","text":"invalid selector"}],
            "isError":true, "structuredContent":{"code":"invalid_batch","executed":0,"ok":false}
        }));
        assert!(GuardedBatchReceipts::new(3).finish("click", rejection()).rejected_before_execution);

        let mut report = GuardedBatchReceipts::new(3);
        report.record_reply("hotkey", &first);
        let stopped = report.stop_message("click", "未发送", "窗口已切换。");
        assert!(stopped.contains("first action delivered"));
        assert!(stopped.contains("第 2/3 步（click，未发送）"));
        assert!(stopped.contains("第 3 步未发送。"));
        let unknown = report.stop_message("click", "结果未知", "驱动断开。");
        assert!(unknown.contains("第 2/3 步（click，结果未知）"));
        assert!(unknown.contains("第 3 步未发送。"));

        let result = report.finish("click", rejection());
        assert!(!result.ok && !result.rejected_before_execution);
        assert!(result.text.contains("first action delivered"));
        assert!(result.text.contains("invalid selector"));
        assert!(result.text.contains("第 3 步未发送。"));
    }

    #[test]
    fn batch_readback_translates_control_option_before_input() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        for explicit in [None, Some(true)] {
            let mut args = json!({"steps":[{"press_key":{"key":"tab"}}],
                "observe":{"include_controls":false,"include_screenshot":true,"query":"name"}});
            if let Some(v) = explicit { args["observe"]["include_accessibility_tree"] = json!(v); }
            let (payload,_) = prepare_run_steps(&obs,&args).unwrap();
            let options = &payload["observe"];
            assert!(options.get("include_controls").is_none());
            assert_eq!(options["include_accessibility_tree"], explicit.unwrap_or(false));
            assert_eq!(options["query"], "name");
            assert_eq!(options["include_screenshot"], true);
        }
    }

    #[tokio::test]
    async fn desktop_batch_uses_the_foreground_without_a_window_id() {
        let obs = sample_observation(WindowTarget::DESKTOP);
        let args = json!({"steps":[{"type_text":{"text":"abc","replace":true}}]});
        let (payload, foreground, _) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert!(foreground && payload.get("pid").is_none() && payload.get("window_id").is_none());
        assert_eq!(payload["steps"][0]["hotkey"]["scope"], "desktop");
        assert_eq!(payload["steps"][1]["type_text"]["scope"], "desktop");
    }

    #[test]
    fn prepare_run_steps_enforces_scope_and_translates_ref_id() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        assert!(prepare_run_steps(&obs, &json!({"pid": 8, "steps": [{}]})).is_err());
        assert!(prepare_run_steps(&obs, &json!({"window_id": 43, "steps": [{}]})).is_err());
        assert!(prepare_run_steps(&obs, &json!({"app": "Finder", "steps": [{}]})).is_err());
        assert!(prepare_run_steps(&obs, &json!({"steps": [{"ref_id": 2}]})).is_err());

        for args in [
            json!({"steps":[{"expect":[{"app":"Safari Beta"}]}]}),
            json!({"steps":[{"click":{"ref_id":1,"snapshot_id":0}}]}),
            json!({"steps":[{"click":{"ref_id":1}}],"observe":{"window_id":43}}),
        ] {
            assert!(prepare_run_steps(&obs, &args).is_err());
        }

        let args = json!({
            "pid": 7,
            "window_id": 42,
            "app": "safari",
            "delivery_mode": "foreground",
            "observe": {},
            "steps": [{
                "tool": "click",
                "args": {"ref_id": 1},
                "expect": [{"role": "button"}]
            }]
        });
        let (payload, needs_foreground) = prepare_run_steps(&obs, &args).unwrap();
        assert!(needs_foreground);
        assert_eq!(payload["pid"], json!(7));
        assert_eq!(payload["window_id"], json!(42));
        assert_eq!(payload["delivery_mode"], json!("foreground"));
        assert_eq!(payload["observe"]["include_screenshot"], json!(false));
        assert_eq!(payload["observe"]["tree_format"], json!("both"));
        assert_eq!(payload["steps"][0]["args"]["element_token"], json!("token-1"));
        assert!(payload["steps"][0]["args"].get("ref_id").is_none());

        let (payload, _) = prepare_run_steps(
            &obs,
            &json!({"steps": [{"expect": {"role": "button"}}], "observe": false}),
        )
        .unwrap();
        assert!(payload.get("observe").is_none());
    }

    #[test]
    fn key_fast_path_preserves_driver_preconditions_and_background_delivery() {
        let fg = json!("foreground");
        let step = json!({"press_key":{"key":"ArrowRight"}});
        assert_eq!(local_key(&step, &fg), Some(("right".into(), vec![], MIN_HOLD)));
        assert!(local_key(&step, &json!("background")).is_none());
        assert!(local_key(&json!({"press_key":{"key":"a"},"wait_for":{}}), &fg).is_none());
        assert!(local_key(&json!({"hotkey":{"keys":["a"],"delivery_mode":"background"}}), &fg).is_none());
        assert!(local_key(&json!({"press_key":{"key":"a","element_token":"t"}}), &fg).is_none());
        assert_eq!(local_key(&json!({"hotkey":{"keys":["ctrl","a"],"hold_ms":320}}), &fg),
            Some(("a".into(), vec!["ctrl".into()], Duration::from_millis(320))));
        assert!(bound_click(&json!({"tool":"click","args":{"capture_id":"i"}})));
        assert!(!bound_click(&json!({"click":{"element_token":"t"}})));
    }

    #[test]
    fn normalizes_pointer_gestures_and_keeps_boundary_checks() {
        let obs = sample_observation(WindowTarget {pid:7,id:42});
        let (v, fg) = prepare_run_steps(&obs, &json!({"steps":[
            {"tool":"scroll","args":{"delta_x":-120,"delta_y":720,"mode":"background"},
                "wait_for":{"name":"open"},"expect":{"name":"done"}},
            {"move_cursor":{"x":15,"y":99,"mode":"foreground"}},
            {"scroll":{"direction":"down","amount":200}}
        ]})).unwrap();
        let s = &v["steps"];
        assert!(fg && s[2]["move_cursor"].get("delivery_mode").is_none());
        assert_eq!(s[0]["args"],json!({"direction":"left","amount":1,"x":500,"y":500,"delivery_mode":"background"}));
        assert_eq!(s[1]["args"]["amount"],6);
        assert!(s[0].get("expect").is_none() && s[1].get("wait_for").is_none());
        assert_eq!(s[0]["wait_for"]["name"],"open");
        assert_eq!(s[1]["expect"]["name"],"done");
        assert_eq!(s[3]["scroll"]["amount"],50);
    }

    #[test]
    fn omni_click_and_drag_match_live_pixels_on_an_offset_scaled_window() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry = WindowGeometry { rect: (-2400., 125., 3200., 2000.), scale: 2. };
        obs.capture.bound_pixels = Some((1600, 1000));
        let geometry = pointer_geometry(&obs, obs.geometry);
        let mut pixels = json!({"points":[[400,625],[1200,375]]});
        crate::computer::live_batch::from_pixels("drag", &mut pixels, obs.live_size());
        let path = screen_path(&pixels["points"], geometry).unwrap();
        let drag = json!({"from_x":250,"from_y":625,"to_x":750,"to_y":375});
        let click = json!({"x":250,"y":625});
        assert_eq!(path, [(-1600.,1375.), (0.,875.)]);
        assert_eq!(point("click",&click,geometry,"x","y").unwrap(), path[0]);
        assert_eq!(point("drag",&drag,geometry,"from_x","from_y").unwrap(), path[0]);
        assert_eq!(point("drag",&drag,geometry,"to_x","to_y").unwrap(), path[1]);
        assert_eq!(obs.screenshot_point(path[0]), (400,625));
        assert_eq!(obs.screenshot_point(path[1]), (1200,375));
    }

    #[tokio::test]
    async fn only_foreground_executor_points_stay_normalized_until_dispatch() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let mode = json!("foreground");
        let click = json!({"click":{"x":240,"y":310,"button":"right","count":2}});
        // A watcher image or an inherited size must not cause a second relocation.
        let image = Arc::new(image::DynamicImage::new_rgb8(800, 600));
        obs.capture.original = Some(image.clone());
        obs.capture.bound_pixels = Some((800, 600));
        assert!(executor_click(&obs, &click, &mode).is_none());
        let source = ClickFrame::executor(obs.target, obs.geometry, image);
        obs.set_live_frame("preview".into(), std::time::Instant::now(), Arc::new(source));
        let args = json!({"delivery_mode":mode,"steps":[click,
            {"tool":"double_click","args":{"x":22,"y":810}},{"right_click":{"x":60,"y":20}}
        ]});
        let (batch, _, _) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), true).await.unwrap();
        assert_eq!(batch["steps"], args["steps"]);
        for (step, key) in batch["steps"].as_array().unwrap().iter().zip(["click","args","right_click"]) {
            assert_eq!(executor_click(&obs, step, &mode).unwrap().1, key);
            assert!(executor_click(&obs, step, &json!("background")).is_none());
        }
        for step in [
            json!({"click":{"name":"Item","x":10,"y":30}}),
            json!({"click":{"element_token":"ref-1","x":10,"y":30}}),
            json!({"click":{"x":2,"y":4,"delivery_mode":"background"}}),
            json!({"click":{"x":3,"y":8},"wait_for":{"name":"Item"}}),
            json!({"drag":{"x":3,"y":8,"to_x":4,"to_y":5}}),
        ] {
            assert!(executor_click(&obs, &step, &mode).is_none());
        }
    }

    #[test]
    fn live_preview_maps_the_same_point_to_driver_and_screen() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry.rect = (-1500., 30., 2400., 1350.);
        obs.capture = Capture {
            id: "frame".into(), width: 1192, height: 671,
            bounds: Some((-1492., 30., 2384., 1342.)),
            ..Default::default()
        };
        obs.image_data_url = Some("driver".into());
        let source = ClickFrame::executor(obs.target, obs.geometry, Arc::new(image::DynamicImage::new_rgb8(2400, 1350)));
        obs.set_live_frame("preview".into(), std::time::Instant::now(), Arc::new(source));
        assert_eq!(obs.image_data_url.as_deref(), Some("preview"));
        assert_eq!(obs.live_size(), (1600, 900));
        let mut args = json!({"x":1200,"y":600});
        crate::computer::live_batch::from_pixels("click", &mut args, obs.live_size());
        let steps = plan(&obs, "click", &args, true).ok().unwrap();
        assert_eq!(steps[0].1["x"], 896);
        assert_eq!(steps[0].1["y"], 450);
        let size = obs.capture.window_pixels();
        obs.capture.original = None;
        obs.capture.click_frame = None;
        obs.capture.bound_pixels = size;
        assert_eq!(obs.live_size(), (1600, 900));
        let rebound = plan(&obs, "click", &args, true).ok().unwrap();
        assert_eq!(rebound[0].1, steps[0].1);
        let path = screen_path(&json!([[0,0],[args["x"],args["y"]]]), obs.geometry).unwrap();
        assert_eq!((path[1].0.round(), path[1].1.round()), (300., 930.));
    }

    #[test]
    fn pixels_rejects_empty_capture_without_panicking() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        assert!(plan(&obs, "click", &json!({"x": 500, "y": 500}), false).is_err());
        assert!(plan(&obs, "scroll", &json!({"delta_y": 400}), false).is_err());
    }

    #[tokio::test]
    async fn drag_keeps_one_path_in_window_coordinates() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry.rect = (-300., 30., 800., 500.);
        obs.capture = Capture::default();
        let points = json!([[0,0],[125,500],[1000,1000],[0,0]]);
        let args = json!({"steps":[{"tool":"drag","args":{"points":points,"hold_ms":500}}],"delivery_mode":"foreground"});
        let (batch, fg, counts) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert!(fg);
        assert_eq!(counts, [1]);
        let (_, params) = local_pointer(&batch["steps"][0], &batch["delivery_mode"]).unwrap();
        assert_eq!(params["hold_ms"], 500);
        assert_eq!(screen_path(&params["points"], obs.geometry).unwrap(), [
            (-300.,30.), (-200.,280.), (499.,529.), (-300.,30.)
        ]);
        for bad in [json!([]), json!([[1,2]]), json!([[0,0],[1],[2,2]]), json!([[0,0],[1,-2],[2,2]])] {
            assert!(screen_path(&bad, obs.geometry).is_err());
        }
    }

    #[test]
    fn live_index_and_drag_use_the_same_pixels_as_input() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry = WindowGeometry { rect: (475.,138.,2560.,1600.), scale: 2. };
        obs.capture.bound_pixels = Some((1600, 1000));
        obs.elements[0].frame = Some((300, 100, 25, 40));
        let caption = crate::computer::live_caption(&obs, true);
        assert!(caption.contains("#1 button OK x=500 y=120"));
        assert!(!crate::computer::live_caption(&obs, false).contains("#1 "));
        let mut args = json!({"points":[[806,327],[882,302]]});
        crate::computer::live_batch::from_pixels("drag", &mut args, obs.live_size());
        let path = screen_path(&args["points"], obs.geometry).unwrap();
        assert_eq!(drag_receipt(&obs, &path), "已发送 2 点轨迹，截图像素范围 (806,302)–(882,327)，首尾位移 (76,-25)");
        let mut report = GuardedBatchReceipts::new(1);
        report.record("drag", "前台", &drag_receipt(&obs, &path));
        assert_eq!(report.into_text(), "drag 前台 已发送 2 点轨迹，截图像素范围 (806,302)–(882,327)，首尾位移 (76,-25)");
    }

    #[test]
    fn closed_drag_reports_the_interior_vertices_in_frame_pixels() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry.rect = (-2000., 50., 1920., 1080.);
        obs.capture.bound_pixels = Some((1600, 900));
        let mut args = json!({"points":[[480,195],[345,500],[615,500],[480,195]]});
        crate::computer::live_batch::from_pixels("drag", &mut args, obs.live_size());
        let path = screen_path(&args["points"], obs.geometry).unwrap();
        assert_eq!(drag_receipt(&obs, &path), "已发送 4 点轨迹，截图像素范围 (345,195)–(615,500)，首尾位移 (0,0)");
    }

    #[test]
    fn pointer_uses_the_bounds_of_the_displayed_frame() {
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry.rect = (475., 138., 2560., 1600.);
        obs.capture = Capture { id: "crop".into(), width: 1568, height: 981,
            bounds: Some((486., 138., 2538., 1589.)), ..Default::default() };
        let mut args = json!({"steps":[{"click":{"x":765,"y":465}},
            {"drag":{"points":[[765,465],[835,535]]}}]});
        crate::computer::live_batch::from_pixels("run_steps", &mut args, obs.live_size());
        let geometry = pointer_geometry(&obs, obs.geometry);
        let start = point("click", &args["steps"][0]["click"], geometry, "x", "y").unwrap();
        assert_eq!((start.0.round(), start.1.round()), (1724., 891.));
        let path = screen_path(&args["steps"][1]["drag"]["points"], geometry).unwrap();
        assert_eq!(path[0], start);
        assert_eq!(obs.screenshot_point(start), (765, 465));
        assert_eq!(drag_receipt(&obs, &path), "已发送 2 点轨迹，截图像素范围 (765,465)–(835,535)，首尾位移 (70,70)");
        obs.capture.bound_pixels = Some((1600, 1000));
        assert_eq!(pointer_geometry(&obs, obs.geometry), obs.geometry);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn foreground_points_need_no_driver_frame_after_a_selector() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let args = json!({"delivery_mode":"foreground","steps":[
            {"click":{"name":"Shape"}}, {"click":{"x":500,"y":100,"button":"right"}},
            {"tool":"drag","args":{"points":[[10,20],[30,40]]}},
            {"drag":{"points":[[10,20],[30,40],[90,80]]}},
            {"drag":{"points":[[10,20],[30,40]],"button":"right","duration_ms":750,"steps":5}},
            {"drag":{"from_x":10,"from_y":20,"to_x":30,"to_y":40}},
            {"double_click":{"x":500,"y":200}}, {"right_click":{"x":500,"y":300}},
            {"click":{"x":500,"y":400,"modifiers":["ctrl","shift"]}}
        ]});
        let (batch, _, _) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert_eq!(batch["steps"], args["steps"]);
        for (i, step) in batch["steps"].as_array().unwrap().iter().enumerate() {
            assert_eq!(local_pointer(step, &batch["delivery_mode"]).is_some(), i != 0);
        }
        assert!(local_pointer(&batch["steps"][2], &json!("background")).is_none());
        assert!(local_pointer(&json!({"click":{"x":1,"y":2},"expect":{"text":"ok"}}),
            &batch["delivery_mode"]).is_none());
    }

    #[tokio::test]
    async fn batch_points_match_single_actions_across_capture_sizes() {
        let driver = Driver::default();
        let stop = AtomicBool::new(false);
        let mut obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        obs.geometry = WindowGeometry { rect: (-13., -13., 3226., 1930.), scale: 2. };
        let point = json!({"x":80,"y":192});
        let args = json!({"steps":[
            {"click":{"x":80,"y":192,"from_zoom":true,"capture_id":"old"}},
            {"tool":"click","args":point,"expect":{"text":"Ready"}},
            {"double_click":{"x":1000,"y":0}},
            {"right_click":{"x":0,"y":1000}},
            {"drag":{"from_x":80,"from_y":192,"to_x":1000,"to_y":1000,"hold_ms":600}},
            {"scroll":{"x":80,"y":192,"direction":"down","amount":2}},
            {"move_cursor":{"x":80,"y":192}},
            {"drag":{"points":[[80,192],[1000,1000]],"hold_ms":600}}
        ]});
        for (id, width, height) in [("first", 1440, 862), ("second", 1568, 938), ("small", 720, 431)] {
            obs.capture = Capture { id: id.into(), width, height, ..Default::default() };
            let (batch, _, _) = driver.driver_steps(&obs, &args, &stop, false).await.unwrap();
            let single = plan(&obs, "click", &point, true).ok().unwrap();
            let steps = &batch["steps"];
            for p in [&steps[0]["click"], &steps[1]["args"], &steps[5]["scroll"], &steps[6]["move_cursor"]] {
                assert_eq!(p["x"], single[0].1["x"]);
                assert_eq!(p["y"], single[0].1["y"]);
            }
            assert_eq!(steps[0]["click"], json!({"x":width*80/1000,"y":height*192/1000,"capture_id":id}));
            assert_eq!(steps[1]["args"], steps[0]["click"]);
            assert_eq!(steps[1]["expect"], args["steps"][1]["expect"]);
            assert_eq!(steps[2]["double_click"], json!({"x":width-1,"y":0}));
            assert_eq!(steps[3]["right_click"], json!({"x":0,"y":height-1}));
            assert_eq!(steps[4]["drag"], json!({"from_x":width*80/1000,"from_y":height*192/1000,"to_x":width-1,"to_y":height-1,"duration_ms":600}));
            assert_eq!(steps[7], steps[4]);
            let drag = plan(&obs, "drag", &args["steps"][4]["drag"], false).ok().unwrap();
            assert_eq!(drag[0].1["duration_ms"], 600);
            assert_eq!(steps[5]["scroll"]["amount"], 2);
        }
        for bad in [json!({"click":{"x":12}}), json!({"drag":{"from_x":0,"from_y":1,"to_x":1001,"to_y":0}})] {
            assert!(driver.driver_steps(&obs, &json!({"steps":[{"press_key":{"key":"a"}}, bad]}), &stop, false).await.is_err());
        }
    }

    #[tokio::test]
    async fn selectors_and_untargeted_scroll_need_no_frame() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let args = json!({"steps":[{"ax_press":{"ref_id":1}},{"click":{"role":"button","name":"Ready"}},
            {"scroll":{"direction":"down"}}]});
        let (batch, _, _) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert_eq!(batch["steps"][0], json!({"click":{"element_token":"token-1"}}));
        assert_eq!(batch["steps"][1], args["steps"][1]);
        assert_eq!(batch["steps"][2], args["steps"][2]);
    }

    #[test]
    fn parse_verify_status_handles_all_states() {
        assert_eq!(parse_verify_status(&json!({"structuredContent": {"status": "satisfied"}})), "satisfied");
        assert_eq!(parse_verify_status(&json!({"structuredContent": {"status": "unsatisfied"}})), "unsatisfied");
        assert_eq!(parse_verify_status(&json!({"structuredContent": {"status": "unknown"}})), "unknown");
        assert_eq!(parse_verify_status(&json!({"structuredContent": {"status": "other"}})), "unknown");
        assert_eq!(parse_verify_status(&json!({"isError": true, "structuredContent": {"status": "satisfied"}})), "unknown");
    }

    #[test]
    fn wrap_scoped_script_includes_scope_guard() {
        let wrapped = wrap_scoped_script("TextEdit", Some("文本编辑"), Some(42), false, "return 123;");
        assert!(wrapped.starts_with("return await (async"));
        assert!(wrapped.contains("__allowedApps"));
        assert!(wrapped.contains("__allowedPid"));
        assert!(wrapped.contains("\"TextEdit\""));
        assert!(wrapped.contains("\"文本编辑\""));
        assert!(wrapped.contains("42"));
        assert!(wrapped.contains("launch is disabled"));
        assert!(wrapped.contains("foreground delivery is disabled"));
        assert!(wrapped.contains("return 123;"));
        // Desktop pid 0 must never be treated as an allowed app pid.
        let desktop_pid = wrap_scoped_script("TextEdit", None, Some(0), false, "return 1;");
        assert!(desktop_pid.contains("const __allowedPid = null;"));

        let foreground = wrap_scoped_script("TextEdit", Some("文本编辑"), Some(42), true, "return 456;");
        assert!(foreground.contains("launch is disabled"));
        assert!(!foreground.contains("foreground delivery is disabled"));
        assert!(foreground.contains("cross-app access"));
        assert!(foreground.contains("cross-process access"));
        assert!(foreground.contains("return 456;"));
    }

    #[test]
    fn system_chords_distinguish_window_switching_from_ordinary_keys() {
        assert!(system_chord(&json!({"hotkey":{"keys":["Win","x"]}})).is_some());
        assert!(system_chord(&json!({"press_key":{"key":"Tab","modifiers":["alt"]}})).is_some());
        assert!(system_chord(&json!({"hotkey":{"keys":["ctrl","x"]}})).is_none());
        assert!(system_chord(&json!({"hotkey":{"keys":["alt","f"]}})).is_none());
    }

    #[test]
    fn cadence_counts_delivery_time_without_catching_up() {
        let ms = Duration::from_millis;
        assert_eq!(next_gap(None, ms(90), ms(120)), ms(90));
        assert_eq!(next_gap(Some(ms(800)), ms(0), ms(120)), ms(680));
        assert_eq!(next_gap(Some(ms(800)), ms(0), ms(890)), ms(0));
    }

    #[tokio::test]
    async fn key_repeats_do_not_consume_the_step_budget() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let repeated = json!({"tool":"send_hotkey","args":{"key":"right","repeat":83}});
        let args = json!({"steps":[
            repeated, {"hotkey":{"keys":["shift","tab"],"repeat":2}},
            {"press_key":{"key":"left","repeat":42}}, {"press_key":{"key":"enter"}}
        ]});
        let (batch, _, repeats) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert_eq!(batch["steps"].as_array().unwrap().len(), 4);
        assert_eq!(batch["steps"][0], json!({"tool":"hotkey","args":{"keys":["right"]}}));
        assert_eq!(batch["steps"][1], json!({"hotkey":{"keys":["shift","tab"]}}));
        assert_eq!(repeats, [83, 2, 42, 1]);
        assert!(!batch.to_string().contains("repeat"));
        assert!(prepare_run_steps(&obs, &json!({"steps":vec![repeated; 65]})).is_err());
    }

    #[tokio::test]
    async fn press_duration_survives_batch_normalization_and_repeat_expansion() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let args = json!({"delivery_mode":"foreground","steps":[
            {"tool":"send_hotkey","args":{"key":"d","repeat":3,"hold_ms":180}},
            {"press_key":{"key":"tab","modifiers":["alt"],"hold_ms":-2}},
            {"hotkey":{"key":"a","hold_ms":0}}
        ]});
        let (batch, _, repeats) = Driver::default().driver_steps(&obs, &args, &AtomicBool::new(false), false).await.unwrap();
        assert_eq!(repeats, [3, 1, 1]);
        let mode = &batch["delivery_mode"];
        assert_eq!(local_key(&batch["steps"][0], mode).unwrap().2, Duration::from_millis(180));
        assert_eq!(system_chord(&batch["steps"][1]).unwrap().2, MIN_HOLD);
        assert_eq!(local_key(&batch["steps"][2], mode).unwrap().2, MIN_HOLD);
    }

    #[test]
    fn named_click_strips_only_a_trailing_access_key() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let (batch, _) = prepare_run_steps(&obs, &json!({"steps":[
            {"click":{"name":"新增节(A)"}},
            {"tool":"click","args":{"name":"重命名 （R）","role":"Button"}},
            {"click":{"name":"方案(A)说明 (PDF)"}},
            {"click":{"name":"版本(2)"}},
            {"click":{"name":"(A)"}},
            {"set_value":{"name":"节名称","value":"计划(A)"}}
        ]})).unwrap();
        let steps = &batch["steps"];
        assert_eq!(steps[0]["click"]["name"], "新增节");
        assert_eq!(steps[1]["args"]["name"], "重命名");
        assert_eq!(steps[2]["click"]["name"], "方案(A)说明 (PDF)");
        assert_eq!(steps[3]["click"]["name"], "版本(2)");
        assert_eq!(steps[4]["click"]["name"], "(A)");
        assert_eq!(steps[5]["set_value"]["value"], "计划(A)");
    }

    #[test]
    fn prepare_run_steps_normalizes_send_hotkey_alias() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let (payload, needs_foreground) = prepare_run_steps(
            &obs,
            &json!({"steps": [{
                "send_hotkey": {"key": "s", "modifiers": ["mod", "shift"], "mode": "foreground"}
            }]}),
        )
        .unwrap();
        assert!(needs_foreground);
        assert_eq!(payload["steps"][0]["hotkey"]["keys"], json!([MOD_KEY, "shift", "s"]));
        assert_eq!(payload["steps"][0]["hotkey"]["delivery_mode"], json!("foreground"));
        assert!(payload["steps"][0]["hotkey"].get("key").is_none());
        assert!(payload["steps"][0]["hotkey"].get("modifiers").is_none());
        assert!(payload["steps"][0]["hotkey"].get("mode").is_none());
    }

    #[test]
    fn prepare_run_steps_expands_type_text() {
        let obs = sample_observation(WindowTarget { pid: 7, id: 42 });
        let (payload, _) = prepare_run_steps(
            &obs,
            &json!({"steps": [{
                "type_text": {"text": "hello", "replace": true, "press_enter": true, "mode": "background"}
            }]}),
        )
        .unwrap();
        let steps = payload["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["hotkey"]["keys"], json!([MOD_KEY, "a"]));
        assert_eq!(steps[0]["hotkey"]["delivery_mode"], json!("background"));
        assert_eq!(steps[1]["type_text"]["text"], json!("hello"));
        assert!(steps[1]["type_text"].get("replace").is_none());
        assert!(steps[1]["type_text"].get("press_enter").is_none());
        assert_eq!(steps[2]["press_key"]["key"], json!("return"));
        assert_eq!(steps[2]["press_key"]["delivery_mode"], json!("background"));
    }
}
