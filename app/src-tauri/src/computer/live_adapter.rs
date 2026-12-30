//! The only execution bridge used by Live. No chat turn, task queue, or
//! background browser is created. A run borrows the same visible desktop and
//! single-writer lock as Computer Use and yields both on interruption.
use super::*;
use std::time::Duration;

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
pub(crate) struct LiveEdits {
    pub(super) images: image_asset::Images,
    #[cfg(windows)]
    pub(super) blank_slide: Option<(String, i32, i32)>,
    #[cfg(windows)]
    pub(super) undo: Vec<(String, Value)>,
}
#[cfg(any(windows, target_os = "macos"))]
pub(crate) type SharedEdits = std::sync::Arc<std::sync::Mutex<LiveEdits>>;

#[derive(Default)]
struct Turn {
    input: Option<String>,
    focus: Option<WindowTarget>,
}
#[derive(Default)]
pub(crate) struct LiveCheckpoint {
    turn: Turn,
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) warmup: Option<crate::computer::live_warmup::Warmup>,

    #[cfg(windows)]
    pub(super) preloaded: Option<super::live_preload::Catalog>,
    pub(super) loaded_tools: std::collections::HashSet<String>,
    pub(crate) context: super::live_input::LiveInput,
    pub(super) requested: bool,
    pub(super) receipt: std::sync::Arc<std::sync::Mutex<Value>>,
    pub(super) deliveries: super::live_input::Deliveries,
    pub question: Option<String>,
    pub(super) pending_batch: Option<super::live_batch::Continuation>,
    pub(super) paused_plan: Option<super::live_batch::PausedPlan>,
    pub(super) next_window: Option<(String, WindowTarget)>,
    pub(super) launch_preview: bool,
    switching_to: Option<String>,
    pub(crate) visited: std::collections::HashMap<String, WindowTarget>,
    pub(super) messages: Vec<Value>,
    pub(super) generation: u64,
    pub(super) steps: usize,
    pub(super) elapsed: Duration,
    pub(super) pid: Option<i64>,
    pub(super) window: Option<WindowTarget>,
    #[cfg(windows)]
    pub(super) document: Option<std::path::PathBuf>,
    #[cfg(windows)]
    pub(super) document_tools: std::collections::BTreeMap<String, String>,
    #[cfg(windows)]
    pub(super) published: window_ops::Published,
    #[cfg(windows)]
    pub(super) dialog_result: Option<window_ops::dialog::Submission>,
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) edits: SharedEdits,
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) memory: super::live_memory::Memory,
}

impl LiveCheckpoint {
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn use_resources(&mut self, turn: usize) {
        let mut edits = self.edits.lock().unwrap();
        edits.images.task = turn;
        edits.images.views.task = turn;
    }

    // The dialogue can read the last actual receipt while the writer is running.
    pub(crate) fn take_for_run(&mut self) -> Self {
        let run = std::mem::take(self);
        self.receipt = run.receipt.clone();
        run
    }

    pub(crate) fn receipt(&self) -> Value {
        self.receipt.lock().unwrap().clone()
    }

    pub(crate) fn receive(
        &mut self,
        input: impl Into<String>,
        target: Option<WindowTarget>,
    ) {
        // A queued suffix belongs only to the uninterrupted turn that planned it.
        self.pending_batch = None;
        self.paused_plan = None;
        #[cfg(windows)]
        {
            self.preloaded = None;
        }
        self.steps = 0;
        self.elapsed = Duration::ZERO;
        self.requested = false;
        self.context.omni_receipts.clear();
        let turn = &mut self.turn;
        turn.input = Some(input.into());
        turn.focus = target.filter(|w| w.pid != i64::from(std::process::id()));
        self.question = None;
    }

    pub(crate) fn record_reply(&mut self, text: &str) {
        self.close_open_calls();
        self.messages
            .push(json!({"role":"assistant","content": text}));
    }

    pub(super) fn prepare(&mut self, initial: Vec<Value>) {
        self.generation += 1;
        self.close_open_calls();
        if self.messages.is_empty() {
            self.messages.push(initial[0].clone());
        } else {
            self.messages[0] = initial[0].clone();
        }
        if let Some(line) = self.turn.input.take() {
            self.messages.push(json!({"role":"user","content":line}));
            for (i, receipt) in self.context.omni_receipts.iter().enumerate() {
                let call = llm::ToolCall {
                    id: format!("omni_{}_{i}", self.generation),
                    name: receipt["tool"].as_str().unwrap_or_default().into(),
                    args: receipt["args"].to_string(),
                    ..Default::default()
                };
                self.messages.push(llm::tool_call_message(std::slice::from_ref(&call), "", ""));
                self.messages.push(json!({"role":"tool","tool_call_id":call.id,"content":crate::live::realtime::result_text(receipt)}));
            }
        }
        self.drop_old_images();
        if let Some(name) = self.switching_to.take() {
            self.messages.push(json!({"role":"user","content":format!("（系统）已切换到 {name}。")}));
        }
    }

    fn drop_old_images(&mut self) {
        for message in &mut self.messages {
            if message["role"] == "user"
                && message["_live_asset"].is_null()
                && message["content"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p["type"] == "image_url"))
            {
                message["content"] = json!("（旧窗口画面已省略）");
            }
        }
    }

    fn clear_surface(&mut self) {
        #[cfg(windows)]
        {
            self.document = None;
            self.dialog_result = None;
        }
    }
    fn close_open_calls(&mut self) {
        let Some(i) = self.messages.iter().rposition(|m| m["role"] != "tool") else {
            return;
        };
        let Some(calls) = self.messages[i]["tool_calls"].as_array() else {
            return;
        };
        let missing: Vec<_> = calls
            .iter()
            .filter(|call| {
                !self.messages[i + 1..]
                    .iter()
                    .any(|m| m["tool_call_id"] == call["id"])
            })
            .map(|c| c["id"].clone())
            .collect();
        for id in missing {
            self.messages.push(json!({"role":"tool","tool_call_id":id,
                "content":"上个计划已结束。没有可确认的执行结果，请从新观察核对，不要重放。"}));
        }
    }

    pub(super) fn observe(generation: u64, target: &str) -> Outcome {
        Self::read_window(
            format!("call_live_observe_{generation}"),
            target,
            json!({"include_screenshot":true}),
        )
    }

    pub(super) fn read_window(id: String, target: &str, mut args: Value) -> Outcome {
        args["app_name"] = json!(target);
        Outcome::Tools {
            calls: vec![llm::ToolCall {
                id,
                name: "observe".into(),
                args: args.to_string(),
                ..Default::default()
            }],
            content: String::new(),
            reasoning: String::new(),
            response_items: vec![],
        }
    }
}

/// At input time Live remembers the actual window, including an owned save
/// dialog. The application is a starting observation, never a task constraint.
#[cfg(any(target_os = "macos", windows))]
pub(super) fn front_binding(target: Option<WindowTarget>) -> Option<(String, WindowTarget)> {
    let w = target?;
    if w.is_desktop() || w.pid == i64::from(std::process::id()) {
        return None;
    }
    platform::window_geometry(w).ok()?;
    #[cfg(windows)]
    let w = platform::live_owner(w);
    #[cfg(windows)]
    let name = platform::window_app(w)?;
    #[cfg(target_os = "macos")]
    let name = {
        let app = platform::list_apps().into_iter().find(|a| i64::from(a.pid) == w.pid)?;
        if app.english_name.is_empty() { app.name } else { app.english_name }
    };
    let name = match live_window::key(&name).as_str() {
        "powerpoint" => "PowerPoint".to_owned(),
        "word" => "Word".to_owned(),
        "excel" => "Excel".to_owned(),
        "chrome" => "Chrome".to_owned(),
        "edge" => "Edge".to_owned(),
        _ => name,
    };
    Some((name, w))
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) async fn run_live(
    app: &AppHandle,
    run: &mut crate::live::Run,
) -> Result<String, String> {
    use crate::live::trace::{Trace, window as trace_window};
    let st = app.state::<App>();
    let key = run.key.clone();
    let trace = Trace::run(Some(&key));
    let waiting = std::time::Instant::now();
    trace.event("desktop_lease_wait", json!({}));
    let _lease = tokio::select! {
        guard=st.computer.run_lock.lock()=>guard,
        _=until_stopped(&run.stop)=>return Err("已中断".into()),
    };
    if run.stop.load(Ordering::SeqCst) {
        return Err("已中断".into());
    }
    trace.event(
        "desktop_lease_acquired",
        json!({"wait_ms": waiting.elapsed().as_millis()}),
    );
    platform::check_permission()?;
    crate::live::wait_dispatch(app, &run.key).await?;
    run.checkpoint.visited.retain(|_, w| platform::window_geometry(*w).is_ok());
    let target = live_front();
    let binding = tokio::task::spawn_blocking(move || front_binding(target))
        .await
        .map_err(|e| e.to_string())?;
    let (mut current, mut window) = match binding.filter(|&(_, w)| live_window::visible(live_window::active(w))) {
        Some((name, w)) => (name, Some(w)),
        None => ("桌面".into(), None),
    };
    // Keep the speculative request local to this run. Dropping a stopped run
    // cancels the request even when a window switch is still in progress.
    let mut parallel = None;
    let result = loop {
        run.checkpoint.clear_surface();
        if !run.checkpoint.launch_preview { crate::live::observed(app, &key, &current); }
        trace.event("overlay_starting", json!({}));
        crate::cu_overlay::start(app, &run.key, &current, true);
        trace.event("overlay_scheduled", json!({}));
        let started = std::time::Instant::now();
        let preview = run.checkpoint.launch_preview;
        let summary = run_segment(app, run, window, &current, &mut parallel).await;
        run.checkpoint.elapsed += started.elapsed();
        crate::cu_overlay::end(app);
        if summary.is_err() {
            break summary;
        }
        if !preview && run.checkpoint.launch_preview {
            current = "桌面".into();
            window = None;
            continue;
        }
        let Some((name, target)) = run.checkpoint.next_window.take() else {
            break summary;
        };
        trace.event(
            "app_switch",
            json!({"from":current,"to":name,"window":trace_window(Some(target))}),
        );
        current = name;
        run.checkpoint.switching_to = Some(current.clone());
        window = (!target.is_desktop()).then_some(target);
    };
    run.checkpoint.next_window = None;
    run.checkpoint.launch_preview = false;
    run.checkpoint.pending_batch = None;
    run.checkpoint.switching_to = None;
    #[cfg(windows)]
    let _ = tokio::task::spawn_blocking(platform::release).await;
    result
}

// The realtime model acts on the visible window. The executor resumes from the application
// root, which can differ from the visible window when a dialog is open.
#[cfg(any(target_os = "macos", windows))]
pub(crate) struct OmniDesktop<'a> {
    #[cfg(windows)]
    pub(crate) post_click: Option<live_vision::PostClick>,
    pub(crate) parallel: Option<&'a mut live_stream::Parallel>,
    pub target: Option<WindowTarget>,
    pub(super) frame: Option<&'a Observation>,
    pub(super) visited: &'a mut std::collections::HashMap<String, WindowTarget>,
    pub(super) switched: &'a mut Option<(String, WindowTarget)>,
    pub(crate) launch_submitted: bool,
    pub receipt: &'a std::sync::Mutex<Value>,
    pub history: &'a mut Vec<Value>,
}

#[cfg(any(target_os = "macos", windows))]
impl OmniDesktop<'_> {
    pub(crate) async fn switch_app(
        &mut self,
        app: &AppHandle,
        key: &str,
        args: &Value,
        stop: &Arc<AtomicBool>,
    ) -> Result<String, String> {
        let outcome = live_window::request_switch(app, key, args, self.visited, stop).await?;
        let text = outcome.receipt();
        self.launch_submitted = matches!(outcome, live_window::Switch::Submitted { .. });
        if let live_window::Switch::Bound(name, root) = outcome {
            crate::live::observed(app, key, &name);
            self.bind(name, root, live_window::active(root));
        }
        Ok(text)
    }

    pub(crate) fn follow_foreground(&mut self, app: &AppHandle, key: &str) {
        use crate::live::trace::{Trace, window};
        let front = live_front();
        if self.target == front { return; }
        Trace::run(Some(key)).event("focus_transferred", json!({
            "from":window(self.target),"to":window(front),
            "reason":self.target.and_then(|w| live_window::check_target(w).err())
        }));
        if let Some(w) = front && let Some((name, root)) = front_binding(front) {
            crate::live::observed(app, key, &name);
            self.bind(name, root, w);
        } else {
            self.target = front;
            self.frame = None;
            *self.switched = None;
            if front == Some(WindowTarget::DESKTOP) { crate::live::observed(app, key, "桌面"); }
        }
    }

    fn bind(&mut self, name: String, root: WindowTarget, front: WindowTarget) {
        self.target = Some(front);
        self.frame = None;
        self.visited.insert(live_window::key(&name), root);
        *self.switched = Some((name, root));
    }
}

#[cfg(any(target_os = "macos", windows))]
async fn run_omni(
    app: &AppHandle,
    token: &crate::live::settings::VideoKey,
    run: &mut crate::live::Run,
    switched: &mut Option<(String, WindowTarget)>,
    parallel: Option<&mut live_stream::Parallel>,
) -> Result<Option<String>, String> {
    use crate::live::realtime;
    let mut stream = run.operator.as_mut().and_then(|op| op.stream.take());
    let connecting = stream.is_none().then(|| realtime::preconnect(token));
    let mut desktop = OmniDesktop {
        #[cfg(windows)]
        post_click: None,
        parallel,
        target: live_front(),
        frame: None,
        visited: &mut run.checkpoint.visited,
        switched,
        launch_submitted: false,
        receipt: &run.checkpoint.receipt,
        history: &mut run.checkpoint.context.omni_receipts,
    };
    let trace = crate::live::trace::Trace::run(Some(&run.key));
    let mut pending = realtime::DirectPlan {
        calls: std::mem::take(&mut run.direct).into(),
        observed: run.checkpoint.turn.focus,
    };
    if let Some(report) = pending.drive(app, &run.key, &run.stop, &run.goal, &mut desktop, 0,
        stream.as_mut(), None, std::future::pending()).await? {
        trace.record("omni_decision", json!({"handoff":true,"inputs":desktop.history.len()}),
            || json!({"goal":run.goal,"takeover_reason":report.takeover}));
        return Ok(None);
    }
    let connecting = connecting.unwrap_or_else(|| match stream.as_mut().and_then(|s| s.socket.take()) {
        Some(socket) => realtime::continuing(token, socket),
        None => realtime::preconnect(token),
    });
    drop(stream);
    trace.event("omni_after_direct", json!({
        "launch_submitted":desktop.launch_submitted,"next":"omni_frame",
        "target":crate::live::trace::window(desktop.target)}));
    let report = realtime::local(app, connecting, &run.key, &run.stop, &run.goal, None, pending, &mut desktop).await?;
    trace.record("omni_decision",
        json!({"handoff":report.takeover.is_some(),"question":report.question.is_some(),"inputs":desktop.history.len()}),
        || json!({"goal":run.goal,"result":report.result,"takeover_reason":report.takeover,"question":report.question}));
    if let Some(question) = report.question {
        run.checkpoint.question = Some(question.clone());
        return Ok(Some(question));
    }
    Ok(report.takeover.is_none().then_some(report.result))
}

#[cfg(any(target_os = "macos", windows))]
async fn run_segment(
    app: &AppHandle,
    run: &mut crate::live::Run,
    mut window: Option<WindowTarget>,
    mut current: &str,
    parallel: &mut Option<live_stream::Parallel>,
) -> Result<String, String> {
    use crate::live::trace::{Trace, window as trace_window};
    crate::live::wait_dispatch(app, &run.key).await?;
    if run.omni && let Ok(Some(token)) = crate::live::settings::session_key(app) {
        let mut switched = None;
        let front = live_front();
        let image = run.direct.first().and_then(|call| call.read.as_ref())
            .filter(|read| Some(read.target) == front)
            .map(|read| read.jpeg.clone())
            .or_else(|| crate::live::vision(app)?.speech_frame(front?, false).ok().map(|v| v.0));
        *parallel = Some(live_stream::Parallel::start(app, run, current, image.as_deref()));
        let outcome = run_omni(app, &token, run, &mut switched, parallel.as_mut()).await;
        if let Some(draft) = parallel {
            draft.for_review |= outcome.is_err() || run.checkpoint.context.omni_receipts.iter().any(|r| r["ok"] == false);
        }
        match outcome {
            Ok(Some(result)) => {
                *parallel = None;
                return Ok(result);
            }
            Err(error) if run.stop.load(Ordering::SeqCst) => return Err(error),
            Err(error) => {
                // prepare() includes action failures. Transport errors have no tool receipt.
                let context = &mut run.checkpoint.context;
                if !context.omni_receipts.last().is_some_and(|r| r["result"] == error) {
                    context.shared.push_str(&format!("\n本次实时模型操作失败：{error}\n"));
                }
                Trace::run(Some(&run.key)).record("omni_failed_handoff", json!({}), || json!({"error":error}));
            }
            Ok(None) => {}
        }
        run.checkpoint.warmup = None;
        if let Some(plan) = parallel {
            for question in &plan.questions {
                run.checkpoint.context.shared.push_str(&format!("实时模型曾请求协助：{question}\n"));
            }
        }
        run.handoff(app)?;
        crate::live::wait_dispatch(app, &run.key).await?;
        let front = live_front().filter(|w| !w.is_desktop());
        if switched.as_ref().map(|s| s.1).or(window).map(live_window::active) != front {
            if let Some(draft) = parallel { draft.for_review = true; }
            switched = front_binding(front);
            // The previous application can have closed or lost focus to the desktop.
            window = None;
            current = "桌面";
        }
        if switched.is_some() {
            run.checkpoint.next_window = switched;
            return Ok(String::new());
        }
    } else if run.omni {
        run.handoff(app)?;
    }
    run.checkpoint.window = window;
    run.checkpoint.pid = window.map(|w| w.pid);
    if let Some(window) = window {
        let trace = Trace::run(Some(&run.key));
        run.checkpoint.visited.insert(live_window::key(current), window);
        let active = live_window::active(window);
        trace.event("window_bound", json!({"root": trace_window(Some(window)), "active": trace_window(Some(active)), "dialog": active != window}));
        #[cfg(windows)]
        if active == window && live_window::browser_name(current).is_none() {
            // The starting window provides context. Input tools handle focus.
            // COM has no general cancellation support. The worker only reads identity.
            let expected_app = current.to_owned();
            let fresh = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::task::spawn_blocking(move || window_ops::live_object(window, &expected_app)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
            run.checkpoint.document = fresh;
            trace.record(
                "document_bound",
                json!({"identified": run.checkpoint.document.is_some()}),
                || json!({"path": run.checkpoint.document}),
            );
            crate::live::wait_dispatch(app, &run.key).await?;
        }
    }
    execute_loop(
        app,
        &run.key,
        current,
        &run.goal,
        &run.stop,
        Some(&mut run.checkpoint),
        parallel,
    )
    .await
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) async fn run_live(
    _app: &AppHandle,
    _run: &mut crate::live::Run,
) -> Result<String, String> {
    Err("实时协作暂时只支持 Windows 和 macOS。".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn desktop_observation_preserves_its_coordinates_without_binding_an_app() {
        let mut cp = LiveCheckpoint::default();
        cp.receive("查看桌面", Some(WindowTarget::DESKTOP));
        assert_eq!(cp.turn.focus, Some(WindowTarget::DESKTOP));
        assert!(front_binding(cp.turn.focus).is_none());
        assert!(cp.window.is_none() && cp.visited.is_empty());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn omni_follows_the_visible_window_and_hands_off_its_root() {
        let mut cp = LiveCheckpoint::default();
        let root = WindowTarget { pid: 12, id: 34 };
        let dialog = WindowTarget { pid: 12, id: 56 };
        let other = WindowTarget { pid: 78, id: 90 };
        let mut desktop = OmniDesktop {
            #[cfg(windows)]
            post_click: None,
            parallel: None,
            target: Some(other), frame: None, visited: &mut cp.visited, switched: &mut cp.next_window,
            launch_submitted: false, receipt: &cp.receipt, history: &mut cp.context.omni_receipts,
        };
        desktop.bind("Editor".into(), root, dialog);
        assert_eq!(desktop.target, Some(dialog));
        assert_eq!(*desktop.switched, Some(("Editor".into(), root)));
        desktop.bind("Editor".into(), root, root);
        assert_eq!(desktop.target, Some(root));
        desktop.bind("Viewer".into(), other, other);
        assert_eq!(desktop.target, Some(other));
        assert_eq!(*desktop.switched, Some(("Viewer".into(), other)));
        assert_eq!(desktop.visited[&live_window::key("Editor")], root);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn handoff_keeps_asset_without_replaying_old_screen() {
        use super::super::live_prompt;
        let mut cp = LiveCheckpoint::default();
        cp.messages = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","_live_snapshot":1,"content":[{"type":"image_url","image_url":{"url":"screen"}}]}),
            json!({"role":"user","_live_asset":"img1","content":[{"type":"image_url","image_url":{"url":"asset"}}]}),
        ];
        cp.drop_old_images();
        let mut input = live_prompt::project(&cp.messages, Default::default(), None, false, None);
        cp.memory.project(&mut input, Default::default());
        assert_eq!(input.len(), 2);
        assert_eq!(input[1]["content"][0]["image_url"]["url"], "asset");
        assert!(input[1].get("_live_asset").is_none());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn turns_share_image_handles_without_mixing_histories() {
        let mut a = LiveCheckpoint::default();
        a.use_resources(1);
        let id = a.edits.lock().unwrap().images.store("file", "第一份素材".into(), vec![1]);
        a.record_reply("第一份回执");
        let mut b = LiveCheckpoint { edits: a.edits.clone(), ..Default::default() };
        b.use_resources(2);
        assert!(live_context::handoff(&b.edits, &b.visited).0.is_empty());
        assert!(b.messages.is_empty());
        b.edits.lock().unwrap().images.store("file", "第二份素材".into(), vec![2]);
        a.use_resources(1);
        let resources = live_context::handoff(&a.edits, &a.visited).0;
        assert!(resources.contains(&id) && !resources.contains("第二份素材"));
        assert_eq!(a.messages[0]["content"], "第一份回执");
        let run = a.take_for_run();
        *run.receipt.lock().unwrap() = json!({"ok":false,"result":"保存失败"});
        assert_eq!(a.receipt()["result"], "保存失败");
        assert!(b.receipt().is_null());
    }

    #[test]
    fn returning_to_an_app_does_not_resume_the_old_task() {
        let mut cp = LiveCheckpoint::default();
        let w = WindowTarget { pid: 12, id: 34 };
        cp.visited.insert(live_window::key("chrome.exe"), w);
        cp.window = Some(w);
        cp.next_window = Some(("Chrome".into(), w));
        let cp = LiveCheckpoint { visited: cp.visited, ..Default::default() };
        assert_eq!(cp.visited.get(&live_window::key("Google Chrome")), Some(&w));
        assert!(cp.window.is_none() && cp.next_window.is_none());
    }

    #[test]
    fn handoff_keeps_success_and_failure_in_order_once_and_retires_the_old_frame() {
        let mut cp = LiveCheckpoint::default();
        let initial = vec![json!({"role":"system","content":"rules"})];
        cp.receive("打开应用再点下一页", None);
        cp.messages = vec![initial[0].clone(),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"old"}}]})];
        cp.context.omni_receipts = vec![
            json!({"tool":"switch_app","args":{"app_name":"浏览器"},"ok":true,"result":"已切换"}),
            json!({"tool":"click","args":{"name":"下一页"},"ok":false,"result":"未找到"}),
        ];
        cp.prepare(initial.clone());
        assert!(!cp.messages[1].to_string().contains("old"));
        for (i, receipt) in cp.context.omni_receipts.iter().enumerate() {
            let call = &cp.messages[3 + 2*i]["tool_calls"][0];
            let reply = &cp.messages[4 + 2*i];
            assert_eq!(call["function"]["name"], receipt["tool"]);
            assert_eq!(reply["tool_call_id"], call["id"]);
            assert_eq!(reply["content"], crate::live::realtime::result_text(receipt));
        }
        cp.prepare(initial.clone());
        assert_eq!(cp.messages.len(), 7);
        let mut input = cp.messages.clone();
        cp.context.remind(&mut input, Some("浏览器"), "");
        assert_eq!(json!(input).to_string().matches("未找到").count(), 1);
        cp.receive("继续", None);
        assert!(cp.context.omni_receipts.is_empty());
        cp.prepare(initial);
        assert_eq!(cp.messages.len(), 8);
    }

    #[test]
    fn followups_keep_the_earliest_receipt_until_task_release() {
        let mut cp = LiveCheckpoint::default();
        let initial = vec![json!({"role":"system","content":"rules"})];
        for i in 0..16 {
            cp.receive("继续", None);
            cp.prepare(initial.clone());
            cp.messages.push(json!({"role":"assistant","tool_calls":[{"id":i}]}));
            cp.messages.push(json!({"role":"tool","tool_call_id":i,"content":i.to_string()}));
        }
        assert_eq!(cp.messages[3]["content"], "0");
        cp = LiveCheckpoint::default();
        assert!(cp.messages.is_empty());
    }

    #[test]
    fn resumed_turn_closes_only_unanswered_calls_and_reads_fresh() {
        let mut cp = LiveCheckpoint::default();
        let initial = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"initial"}),
        ];
        cp.receive(crate::live::realtime::goal_line("initial"), None);
        cp.prepare(initial.clone());
        cp.messages
            .push(json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]}));
        cp.messages
            .push(json!({"role":"tool","tool_call_id":"a","content":"receipt"}));
        cp.receive("用户已挪动标题", None);
        cp.prepare(initial.clone());
        assert_eq!(cp.messages[0], initial[0]);
        assert_eq!(cp.messages[1], json!({"role":"user","content":"本轮目标（模型理解）　initial"}));
        assert_eq!(cp.messages[3]["content"], "receipt");
        assert_eq!(cp.messages[4]["tool_call_id"], "b");
        assert!(
            cp.messages[5]["content"]
                .as_str()
                .unwrap()
                .contains("已挪动标题")
        );
        let Outcome::Tools { calls, .. } = LiveCheckpoint::observe(cp.generation, "Editor") else {
            panic!()
        };
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "observe");
        assert_eq!(calls[0].json()["app_name"], "Editor");
        assert_eq!(calls[0].id, "call_live_observe_2");
    }
}
