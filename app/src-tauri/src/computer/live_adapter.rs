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
    starts: VecDeque<usize>,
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
    pub(crate) todo: super::live_todo::Todo,
    pub(super) feedback: super::live_todo::Feedback,
    pub(super) deliveries: super::live_todo::Deliveries,
    pub(crate) report: Option<crate::live::Phase>,
    pub question: Option<String>,
    pub(super) pending_batch: Option<super::live_batch::Continuation>,
    pub(super) next_window: Option<(String, WindowTarget)>,
    switching_to: Option<String>,
    pub(crate) visited: std::collections::HashMap<String, WindowTarget>,
    pub(super) messages: Vec<Value>,
    pub(super) completed_prefix: usize,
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
    pub(crate) fn release_task(&mut self) {
        *self = Self {
            visited: std::mem::take(&mut self.visited),
            deliveries: std::mem::take(&mut self.deliveries),
            todo: std::mem::take(&mut self.todo),
            ..Default::default()
        };
    }

    pub(crate) fn resources(&self) -> String {
        self.deliveries.describe()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn use_resources(&mut self, sources: &[usize], shared: &str) {
        let mut edits = self.edits.lock().unwrap();
        edits.images.task = self.todo.task;
        edits.images.sources = sources.to_vec();
        edits.images.views.task = self.todo.task;
        self.todo.shared = shared.to_owned();
    }

    // The dialogue reads live progress while the executor owns the desktop.
    pub(crate) fn take_for_run(&mut self) -> Self {
        let run = std::mem::take(self);
        self.todo.items = run.todo.items.clone();
        self.feedback.recent = run.feedback.recent.clone();
        self.memory.notes = run.memory.notes.clone();
        run
    }

    pub(crate) fn progress(&self) -> Value {
        json!({"memo":self.memory.notes.lock().unwrap().back(),
            "receipt":self.feedback.recent.lock().unwrap().back()})
    }

    pub(crate) fn receive(
        &mut self,
        goal: &str,
        target: Option<WindowTarget>,
    ) {
        // A queued suffix belongs only to the uninterrupted turn that planned it.
        self.pending_batch = None;
        #[cfg(windows)]
        {
            self.preloaded = None;
        }
        self.steps = 0;
        self.elapsed = Duration::ZERO;
        self.feedback.requests = 0;
        self.todo.goal = goal.to_owned();
        let turn = &mut self.turn;
        turn.input = Some(goal.to_owned());
        turn.focus = target.filter(|w| !w.is_desktop() && w.pid != i64::from(std::process::id()));
        self.report = None;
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
        let state = &mut self.turn;
        // Keep only complete turns, never split function calls from their results.
        if self.messages.is_empty() {
            self.messages.push(initial[0].clone());
        } else {
            self.messages[0] = initial[0].clone();
        }
        if let Some(line) = state.input.take() {
            state.starts.push_back(self.messages.len());
            while state.starts.len() > 12 || (state.starts.len() > 2 && self.messages.len() > 128) {
                state.starts.pop_front();
                let trim = state.starts[0] - 1;
                self.messages.drain(1..1 + trim);
                self.completed_prefix = self.completed_prefix.saturating_sub(trim);
                for start in &mut state.starts {
                    *start -= trim;
                }
            }
            self.messages.push(json!({"role":"user","content":line}));
        }
        self.drop_old_images();
        if let Some(name) = self.switching_to.take() {
            self.messages.push(json!({"role":"user","content":format!("（系统）已切换到 {name}。原窗口坐标和控件已失效。已获取的素材编号仍可直接使用。")}));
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
    let w = target.or_else(platform::foreground_window)?;
    if w.pid == i64::from(std::process::id()) {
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
    let target = run.checkpoint.turn.focus;
    let home = {
        let binding = tokio::task::spawn_blocking(move || front_binding(target))
            .await
            .map_err(|e| e.to_string())?;
        run.checkpoint.clear_surface();
        match binding.filter(|&(_, w)| live_window::visible(live_window::active(w))) {
            Some((name, w)) => {
                run.app = name;
                w
            }
            None => {
                // Start with the normal catalog. The agent can answer, inspect
                // applications or switch to one even when no window is focused.
                run.checkpoint.window = None;
                run.checkpoint.pid = None;
                let result = execute_loop(
                    app,
                    &run.key,
                    "桌面",
                    &run.goal,
                    &run.stop,
                    Some(&mut run.checkpoint),
                )
                .await;
                let Some((name, w)) = run.checkpoint.next_window.take() else {
                    return result;
                };
                trace.event(
                    "app_switch",
                    json!({"from":"桌面","to":name,"window":trace_window(Some(w))}),
                );
                run.app = name.clone();
                if matches!(run.checkpoint.report, Some(crate::live::Phase::Done | crate::live::Phase::Partial)) {
                    run.checkpoint.window = Some(w);
                    run.checkpoint.pid = Some(w.pid);
                    run.checkpoint.visited.insert(live_window::key(&name), w);
                    return result;
                }
                run.checkpoint.switching_to = Some(name);
                w
            }
        }
    };
    // Keep the desktop lease and cumulative budgets through every handoff.
    // Recreate all window-local adapters, snapshot IDs and tools on each hop.
    let mut window = home;
    let mut current = run.app.clone();
    let result = loop {
        let summary = run_segment(app, run, window, &current).await;
        if summary.is_err() {
            break summary;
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
        window = target;
        run.checkpoint.clear_surface();
        if matches!(run.checkpoint.report, Some(crate::live::Phase::Done | crate::live::Phase::Partial)) {
            run.checkpoint
                .visited
                .insert(live_window::key(&current), window);
            break summary;
        }
    };
    run.checkpoint.window = Some(window);
    run.checkpoint.pid = Some(window.pid);
    run.checkpoint.next_window = None;
    run.checkpoint.pending_batch = None;
    run.checkpoint.switching_to = None;
    if window != home {
        run.checkpoint.clear_surface();
    }
    #[cfg(windows)]
    let _ = tokio::task::spawn_blocking(platform::release).await;
    result
}

#[cfg(any(target_os = "macos", windows))]
async fn run_segment(
    app: &AppHandle,
    run: &mut crate::live::Run,
    window: WindowTarget,
    current: &str,
) -> Result<String, String> {
    use crate::live::trace::{Trace, window as trace_window};
    let trace = Trace::run(Some(&run.key));
    run.checkpoint
        .visited
        .insert(live_window::key(current), window);
    run.checkpoint.pid = Some(window.pid);
    run.checkpoint.window = Some(window);
    crate::live::wait_dispatch(app, &run.key).await?;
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
    trace.event("overlay_starting", json!({}));
    crate::cu_overlay::start(app, &run.key, current, true);
    trace.event("overlay_scheduled", json!({}));
    let started = std::time::Instant::now();
    let result = execute_loop(
        app,
        &run.key,
        current,
        &run.goal,
        &run.stop,
        Some(&mut run.checkpoint),
    )
    .await;
    run.checkpoint.elapsed += started.elapsed();
    crate::cu_overlay::end(app);
    result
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
    fn handoff_keeps_asset_and_model_note_without_replaying_old_screen() {
        use super::super::{live_batch, live_prompt};
        let mut cp = LiveCheckpoint::default();
        let calls = [crate::llm::ToolCall {
            name: "switch_app".into(),
            args: json!({"app_name":"Editor","memo":"img1 是未裁剪的原图"}).to_string(),
            ..Default::default()
        }];
        cp.memory.record_memos(&calls);
        let args = live_batch::dispatch(&calls, &json!([]), true)[0].args(&[]).unwrap();
        assert_eq!(args, json!({"app_name":"Editor"}));
        cp.messages = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","_live_snapshot":1,"content":[{"type":"image_url","image_url":{"url":"screen"}}]}),
            json!({"role":"user","_live_asset":"img1","content":[{"type":"image_url","image_url":{"url":"asset"}}]}),
        ];
        cp.drop_old_images();
        let mut input = live_prompt::project(&cp.messages, Default::default(), None, 0, false, None, None);
        let mut resources = String::new();
        cp.memory.project(&mut input, &mut resources, Default::default());
        assert_eq!(input.len(), 2);
        assert_eq!(input[1]["content"][0]["image_url"]["url"], "asset");
        assert!(input[1].get("_live_asset").is_none());
        assert!(resources.contains("img1 是未裁剪的原图"));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn task_references_share_image_data_without_mixing_histories() {
        let mut a = LiveCheckpoint::default();
        a.todo.task = 1;
        a.use_resources(&[], "");
        let id = a.edits.lock().unwrap().images.store("file", "第一份素材".into(), vec![1]);
        a.memory.note("第一份笔记", false);
        a.record_reply("第一份回执");
        let mut b = LiveCheckpoint { edits: a.edits.clone(), ..Default::default() };
        b.todo.task = 2;
        b.use_resources(&[], "");
        assert!(live_context::handoff(&b.edits, &b.visited).0.is_empty());
        assert!(b.messages.is_empty() && b.progress()["memo"].is_null());
        b.use_resources(&[1], "");
        assert!(live_context::handoff(&b.edits, &b.visited).0.contains(&id));
        b.edits.lock().unwrap().images.store("file", "第二份素材".into(), vec![2]);
        a.use_resources(&[], "");
        let resources = live_context::handoff(&a.edits, &a.visited).0;
        assert!(resources.contains(&id) && !resources.contains("第二份素材"));
        assert_eq!(a.progress()["memo"], "第一份笔记");
        assert_eq!(a.messages[0]["content"], "第一份回执");
    }

    #[test]
    fn returning_to_an_app_does_not_resume_the_old_task() {
        let mut cp = LiveCheckpoint::default();
        let w = WindowTarget { pid: 12, id: 34 };
        cp.visited.insert(live_window::key("chrome.exe"), w);
        cp.window = Some(w);
        cp.next_window = Some(("Chrome".into(), w));
        cp.release_task();
        assert_eq!(cp.visited.get(&live_window::key("Google Chrome")), Some(&w));
        assert!(cp.window.is_none() && cp.next_window.is_none());
    }

    #[test]
    fn resumed_turn_closes_only_unanswered_calls_and_reads_fresh() {
        let mut cp = LiveCheckpoint::default();
        let initial = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"initial"}),
        ];
        cp.receive("initial", None);
        cp.prepare(initial.clone());
        cp.messages
            .push(json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]}));
        cp.messages
            .push(json!({"role":"tool","tool_call_id":"a","content":"receipt"}));
        cp.receive("用户已挪动标题", None);
        cp.prepare(initial.clone());
        assert_eq!(cp.messages[..2], initial[..]);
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
