//! Local visual timeline for an open Live session. A preview is never a
//! driver capture, a snapshot ID, or evidence that an edit succeeded.
use super::{Observation, WindowGeometry, WindowTarget, actions, live_window, platform};
use crate::{kit::ocr, live::trace::Trace};
#[cfg(windows)]
use crate::kit::ocr::recognize_bgra as screen_text;
#[cfg(target_os = "macos")]
use crate::kit::ocr::recognize as screen_text;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, GenericImage};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const HISTORY: Duration = Duration::from_secs(5);
const FRESH: Duration = Duration::from_millis(300);
const FRAME_EDGE: u32 = 1600;
const CHAT_EDGE: u32 = 1280;
const OPERATOR_EDGE: u32 = 1280;
const HISTORY_EDGE: u32 = 1440;
// Keep the working 1024×40 aspect ratio. Omni rejects 1600×40 but accepts 1600×63.
const OMNI_MIN_EDGE: u32 = 40;
// The 256 KiB limit applies to the Base64 payload.
const OMNI_JPEG_BYTES: usize = 256 * 1024 / 4 * 3;

pub(crate) struct ClickControls {
    pub(super) window: Result<super::Observation, String>,
    pub(super) window_ms: u128,
    pub(super) taskbar: Vec<(WindowTarget, super::UiElement)>,
}

#[cfg(windows)]
type TrackingControls = futures_util::future::Shared<
    futures_util::future::BoxFuture<'static, Arc<Vec<platform::TrackedControl>>>
>;

#[cfg(windows)]
fn tracking_controls(target: WindowTarget) -> Option<TrackingControls> {
    use futures_util::FutureExt;
    (!target.is_desktop()).then(|| {
        tokio::task::spawn_blocking(move || platform::tracked_controls(target))
            .map(|result| Arc::new(result.unwrap_or_default())).boxed().shared()
    })
}

pub(crate) struct ClickFrame {
    pub(super) preview_px: (u32, u32),
    #[cfg(windows)]
    controls: Option<TrackingControls>,
    target: WindowTarget,
    geometry: WindowGeometry,
    image: Arc<DynamicImage>,
    compression: Option<Value>,
}

// Scoped to one operator run. Button-up can start the same observation the
// operator would otherwise request after the pointer has been restored.
#[cfg(windows)]
pub(crate) struct PostClick {
    started: Instant,
    frame: tokio::task::JoinHandle<Result<(String, ClickFrame), String>>,
}

#[cfg(windows)]
impl PostClick {
    pub(crate) async fn ready(self, target: WindowTarget) -> Option<(String, ClickFrame)> {
        let (jpeg, frame) = self.frame.await.ok()?.ok()?;
        (frame.target == target && self.started.elapsed() <= FRESH
            && platform::window_geometry(target).ok() == Some(frame.geometry)
            && live_window::check_target(target).is_ok()).then_some((jpeg, frame))
    }
}

impl ClickFrame {
    pub(super) fn executor(target: WindowTarget, geometry: WindowGeometry, image: Arc<DynamicImage>) -> Self {
        Self {
            preview_px: frame_size(&image), target, geometry, image, compression: None,
            #[cfg(windows)]
            controls: None,
        }
    }

    pub(crate) fn dimensions(&self) -> Value {
        let (w, h) = (self.image.width(), self.image.height());
        let mut fields = json!({"source_px":[w,h],"preview_px":self.preview_px});
        if let Some(info) = &self.compression { fields["compression"] = info.clone(); }
        fields
    }

    // A reply can contain multiple clicks. Resumed steps already own their original frame.
    pub(crate) fn bind(self: &Arc<Self>, calls: &mut [crate::live::realtime::DirectCall]) {
        for call in calls {
            if call.has_coordinates() && call.source.is_none() {
                call.source = Some(self.clone());
            }
        }
    }

    pub(super) async fn relocate(&self, obs: &Observation, args: &mut Value) -> Result<Value, String> {
        self.relocate_with(obs, args, capture).await
    }

    async fn relocate_with(&self, obs: &Observation, args: &mut Value,
        read: impl FnOnce(WindowTarget, WindowGeometry) -> Result<DynamicImage, String> + Send + 'static,
    ) -> Result<Value, String> {
        if self.target != obs.target || self.geometry != obs.geometry {
            return Err("截图对应的窗口或布局已变化，操作未发送".into());
        }
        let start = Instant::now();
        let point = actions::point("click", args, self.geometry, "x", "y")?;
        let (target, geometry, image) = (self.target, self.geometry, self.image.clone());
        #[cfg(windows)]
        let controls = match &self.controls {
            Some(task) => Some(task.clone().await),
            None => None,
        };
        let (tracking, x, y) = tokio::task::spawn_blocking(move || {
            let (left, top, width, height) = geometry.rect;
            #[cfg(windows)]
            if let Some(controls) = controls
                && let Some((x, y)) = platform::track_control(&controls, point, || platform::tracked_controls(target))
            {
                return Ok(("control", (x - left) / width, (y - top) / height));
            }
            let (w, h) = (image.width(), image.height());
            let px = (((point.0 - left) / width * w as f64).round() as u32).min(w - 1);
            let py = (((point.1 - top) / height * h as f64).round() as u32).min(h - 1);
            // The Windows foreground capture and pointer both use physical pixels.
            #[cfg(windows)]
            let (sx, sy, cw, ch) = icon_pixels::tracking_region((w, h), (px, py));
            #[cfg(windows)]
            let geometry = WindowGeometry {
                rect: (left + f64::from(sx), top + f64::from(sy), f64::from(cw), f64::from(ch)), ..geometry
            };
            #[cfg(windows)]
            let image = image.crop_imm(sx, sy, cw, ch);
            #[cfg(target_os = "macos")]
            let (sx, sy) = (0, 0);
            let current = read(target, geometry)?;
            if (current.width(), current.height()) != (image.width(), image.height()) {
                return Err("截图尺寸已变化，点击未发送".to_string());
            }
            let (x, y) = icon_pixels::track_point(&image, &current, (px - sx, py - sy));
            Ok(("template", f64::from(x + sx) / f64::from(w), f64::from(y + sy) / f64::from(h)))
        }).await.map_err(|e| e.to_string())??;
        args["x"] = json!(x * 1000.);
        args["y"] = json!(y * 1000.);
        Ok(json!({"tracking":tracking,"x":args["x"],"y":args["y"],"duration_ms":start.elapsed().as_millis()}))
    }

}

pub(crate) fn window_info(window: WindowTarget) -> serde_json::Value {
    platform::window_info(window)
}

#[cfg(windows)]
pub(crate) fn tab_summary(window: WindowTarget) -> Option<String> {
    platform::tab_summary(window)
}

pub(crate) fn previous_window_status(window: WindowTarget) -> Option<&'static str> {
    live_window::check_target(window).err()
}

pub(crate) struct ClickRead {
    pub(crate) image: Arc<DynamicImage>,
    #[cfg(windows)]
    pub(crate) gallery: Option<tokio::task::JoinHandle<Result<Option<super::live_icons::Gallery>, String>>>,
    pub(crate) jpeg: String,
    pub(crate) controls: Option<tokio::task::JoinHandle<Result<ClickControls, String>>>,
    pub(crate) text: tokio::task::JoinHandle<Result<(Vec<ocr::Line>, u128), String>>,
    pub(crate) target: WindowTarget,
    pub(crate) geometry: WindowGeometry,
}

// One control tree belongs to one window observation. An obsolete read
// must not keep the shared driver busy ahead of an unrelated request.
#[cfg(any(windows, test))]
pub(super) struct ControlRead {
    pub snapshot: u64,
    task: tokio::task::JoinHandle<Result<super::Observation, String>>,
}

#[cfg(any(windows, test))]
impl Drop for ControlRead {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(any(windows, test))]
impl ControlRead {
    #[cfg(windows)]
    pub fn start(driver: &actions::Session, w: WindowTarget, snapshot: u64, stop: &Arc<AtomicBool>) -> Self {
        let driver = driver.clone();
        let stop = stop.clone();
        let task = tokio::spawn(async move {
            driver.observe_target(w, None, None, false, None, &stop).await
        });
        Self { snapshot, task }
    }

    pub async fn with_frame(
        pending: &mut Option<Self>, frame: Result<Observation, String>, w: WindowTarget, trace: Trace<'_>,
    ) -> (Result<Observation, String>, Option<String>) {
        // Keep an unfinished tree available for the action using these pixels.
        let tree = pending.take_if(|r| frame.is_err() || r.task.is_finished());
        if let Some(job) = pending {
            trace.event("window_controls_pending", json!({"snapshot":job.snapshot}));
        }
        observe_window(std::future::ready(frame), tree.map(|job| job.finish(w, trace))).await
    }

    pub async fn finish(mut self, w: WindowTarget, trace: Trace<'_>) -> Result<super::Observation, String> {
        let start = Instant::now();
        let ready = self.task.is_finished();
        let result = (&mut self.task).await.map_err(|e| e.to_string())?.and_then(|o| {
            if o.target == w && platform::window_geometry(w)? == o.geometry {
                Ok(o)
            } else {
                Err("窗口或布局已变化，控件快照已失效".into())
            }
        });
        trace.event("window_controls", json!({"snapshot":self.snapshot,"ready":ready,
            "wait_ms":start.elapsed().as_millis(),"ok":result.is_ok(),
            "controls":result.as_ref().ok().map(|o|o.elements.len())}));
        result
    }
}

fn scaled_size(w: u32, h: u32, edge: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= edge { return (w, h); }
    let scale = |n: u32| ((n * edge + longest / 2) / longest).max(1);
    (scale(w), scale(h))
}

fn omni_canvas(w: u32, h: u32) -> (u32, u32) {
    let min = OMNI_MIN_EDGE.max((w.max(h) * OMNI_MIN_EDGE).div_ceil(1024));
    (w.max(min), h.max(min))
}

// Normalized coordinates already match the driver. Only padding changes their span.
fn unpad_omni(tool: &str, args: &mut Value, w: u32, h: u32) {
    let (cw, ch) = omni_canvas(w, h);
    if (cw, ch) != (w, h) {
        super::live_batch::scale_coordinates(tool, args, [cw as f64 / w as f64, ch as f64 / h as f64]);
    }
}

fn named_click(step: &mut Value) -> Option<&mut serde_json::Map<String, Value>> {
    step.get_mut("click")?.as_object_mut().filter(|p| p.contains_key("name"))
}

// Keep each gesture as one driver step, with one tracked target.
fn input_step(name: &'static str, mut params: Value) -> (&'static str, Value) {
    let tool = match name {
        "press_key" if params["modifiers"].is_array() => "hotkey",
        "click" | "double_click" | "right_click" => {
            params["count"] = json!(if name == "double_click" { 2 } else { 1 });
            if name == "right_click" { params["button"] = json!("right"); }
            "click"
        }
        _ => name,
    };
    (tool, params)
}

pub(super) fn click_description(hit: Option<(String, String)>) -> String {
    let (role, name) = hit.unwrap_or_default();
    if name.trim().is_empty() {
        format!("{role}（未读到控件名称）")
    } else {
        format!("{role}「{name}」")
    }
}

pub(super) fn frame_size(image: &DynamicImage) -> (u32, u32) {
    scaled_size(image.width(), image.height(), FRAME_EDGE)
}

impl Observation {
    pub(super) fn window(target: WindowTarget) -> Result<Self, String> {
        Ok(Self::at(target, platform::window_geometry(target)?))
    }

    fn at(target: WindowTarget, geometry: WindowGeometry) -> Self {
        Self {
            target, geometry, capture: actions::Capture::default(),
            snapshot_id: 0, app_name: String::new(), window_title: String::new(), elements: vec![],
            image_data_url: None, driver_snapshot_id: None, diff_text: None, visible_text: String::new(),
        }
    }

    pub(super) fn set_live_frame(&mut self, url: String, at: Instant, frame: Arc<ClickFrame>) {
        self.image_data_url = Some(url);
        self.capture.received = Some(at);
        self.capture.original = Some(frame.image.clone());
        self.capture.click_frame = Some(frame);
    }

    // The foreground preview can differ from both the driver capture and the OS window.
    pub(super) fn live_size(&self) -> (u32, u32) {
        if let Some(size) = self.capture.window_pixels() { return size; }
        if let Some((w, h)) = self.capture.pixel_size() { return (w as u32, h as u32); }
        let (_, _, w, h) = self.geometry.rect;
        scaled_size(w as u32, h as u32, FRAME_EDGE)
    }
}

// A foreground image has its own window binding. A failed driver read cannot
// supply controls, tokens or a capture ID for it.
#[cfg(any(windows, test))]
pub(super) async fn observe_window(
    frame: impl Future<Output = Result<Observation, String>>,
    controls: Option<impl Future<Output = Result<Observation, String>>>,
) -> (Result<Observation, String>, Option<String>) {
    let Some(controls) = controls else { return (frame.await, None) };
    let (frame, controls) = tokio::join!(frame, controls);
    match (frame, controls) {
        (Ok(frame), Ok(mut obs)) => {
            if !obs.same_window(&frame) {
                return (Err("窗口或布局已变化，截图与控件不属于同一窗口快照".into()), None);
            }
            obs.image_data_url = frame.image_data_url;
            obs.capture.original = frame.capture.original;
            obs.capture.click_frame = frame.capture.click_frame;
            obs.capture.received = frame.capture.received;
            (Ok(obs), None)
        }
        (Ok(frame), Err(error)) => (Ok(frame), Some(format!("控件读取失败：{error}"))),
        (Err(error), Ok(obs)) => (Ok(obs), Some(format!("前台截图失败：{error}"))),
        (Err(image), Err(tree)) => (Err(format!("前台截图失败：{image}\n控件读取失败：{tree}")), None),
    }
}

#[derive(Clone)]
struct Key {
    window: WindowTarget,
    at: Instant,
    preview: Arc<String>,
}

#[derive(Default)]
struct Timeline {
    current: Option<(WindowTarget, WindowGeometry, Instant, Arc<DynamicImage>)>,
    sampled: Arc<tokio::sync::Notify>,
    #[cfg(windows)]
    operator_window: Option<WindowTarget>,
    window_changed: Option<tokio::sync::watch::Receiver<Instant>>,
    desktop: Option<(WindowTarget, Vec<String>, Vec<String>)>,
    #[cfg(windows)]
    changed: Arc<tokio::sync::Notify>,
    keys: VecDeque<Key>,
    input: Vec<Key>,
    anchor: Option<Instant>,
    active_until: Option<Instant>,
    samples: usize,
    preview_ms: Option<u128>,
    preview_skips: usize,
    errors: usize,
    sample_error: Option<String>,
}

impl Timeline {
    // Omni takes its context at voice onset, so notify the idle microphone on changes.
    #[cfg(windows)]
    fn set_desktop(&mut self, names: Option<(WindowTarget, Vec<String>, Vec<String>)>) {
        if self.desktop != names {
            self.desktop = names;
            self.changed.notify_waiters();
        }
    }

    fn latest(&self, w: WindowTarget, g: WindowGeometry, now: Instant) -> Option<(Instant, Arc<DynamicImage>)> {
        let (target, geometry, at, image) = self.current.as_ref()?;
        if *target != w || *geometry != g || now.saturating_duration_since(*at) > FRESH {
            return None;
        }
        Some((*at, image.clone()))
    }

    fn trim(&mut self, now: Instant) {
        while self
            .keys
            .front()
            .is_some_and(|k| now.duration_since(k.at) > HISTORY)
            || self.keys.len() > 24
            || self.keys.iter().map(|k| k.preview.len()).sum::<usize>() > 20 * 1024 * 1024
        {
            self.keys.pop_front();
        }
        if self
            .current
            .as_ref()
            .is_some_and(|(_, _, at, _)| now.duration_since(*at) > FRESH)
        {
            self.current = None;
        }
    }

    fn history(&self, window: WindowTarget, ms: u64) -> Option<(Key, u128)> {
        // Prefer the frame actually visible at the requested instant. No
        // substitution from another window or from after the user spoke.
        let anchor = self.anchor?;
        let key = self.input.iter().rev().find(|k| {
            k.window == window && anchor.duration_since(k.at) >= Duration::from_millis(ms)
        })?;
        Some((key.clone(), anchor.duration_since(key.at).as_millis()))
    }
}

pub(crate) struct Vision {
    data: Arc<Mutex<Timeline>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::Thread>,
    pub(super) driver: actions::Session,
}

impl Drop for Vision {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Vision {
    pub(crate) fn start(session: u64, #[cfg(windows)] changed: Arc<tokio::sync::Notify>) -> Self {
        let data = Arc::new(Mutex::new(Timeline {
            #[cfg(windows)]
            changed,
            ..Default::default()
        }));
        let stop = Arc::<AtomicBool>::default();
        let driver = actions::Session::default();
        let warm = driver.clone();
        tauri::async_runtime::spawn(async move {
            warm.warm().await;
        });
        let worker = {
            let data = data.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("live-vision".into())
                .spawn(move || {
                    // No queue: an encoder still working on a previous preview
                    // cannot block capture or build up full-size window images.
                    std::thread::scope(|scope| {
                        let (tx, rx) = std::sync::mpsc::sync_channel::<Preview>(0);
                        let timeline = &data;
                        let stopping = &stop;
                        let _encoder = std::thread::Builder::new()
                            .name("live-preview".into())
                            .spawn_scoped(scope, move || {
                                while let Ok(frame) = rx.recv() {
                                    if stopping.load(Ordering::Acquire) { break; }
                                    frame.publish(timeline);
                                }
                            });
                        // Shell labels are available even when the desktop cannot be captured.
                        #[cfg(windows)]
                        let (names, windows) = std::sync::mpsc::sync_channel(1);
                        #[cfg(windows)]
                        scope.spawn(move || {
                            for window in windows {
                                let names = platform::desktop_names(window);
                                if live_window::front() == Some(window) {
                                    timeline.lock().unwrap().set_desktop(names);
                                }
                            }
                        });
                        sample(session, &data, &stop, tx, #[cfg(windows)] names);
                    });
                })
                .ok()
                .map(|j| j.thread().clone())
        };
        Self {
            data,
            stop,
            worker,
            driver,
        }
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = &self.worker {
            worker.unpark();
        }
    }

    pub(crate) fn pulse(&self, anchor: bool) {
        let mut data = self.data.lock().unwrap();
        let now = Instant::now();
        data.active_until = Some(now + Duration::from_secs(2));
        if anchor {
            data.trim(now);
            data.anchor = Some(now);
            data.input = data.keys.iter().cloned().collect();
        }
        if let Some(worker) = &self.worker {
            worker.unpark();
        }
    }

    pub(crate) fn add_desktop_names(&self, target: Option<WindowTarget>, context: &mut Value) {
        let data = self.data.lock().unwrap();
        if let Some((window, items, buttons)) = &data.desktop && Some(*window) == target {
            context["桌面项目"] = json!(items);
            context["任务栏应用按钮"] = json!(buttons);
        }
    }

    pub(crate) fn speech_frame(&self, window: WindowTarget, chat: bool) -> Result<(String, ClickFrame), String> {
        let edge = if chat { CHAT_EDGE } else { FRAME_EDGE };
        let data = self.data.lock().unwrap();
        let (target, geometry, at, image) = data.current.clone().ok_or("没有当前采样画面")?;
        if target != window { return Err(format!("采样窗口与前台不同，采样窗口 {target:?}")); }
        // The history encoder already made the first JPEG if both paths
        // use the exact same sample, without resizing or padding.
        let (w, h) = (image.width(), image.height());
        let cached = data.keys.back().filter(|k| k.window == target && k.at == at
            && w.max(h) <= HISTORY_EDGE.min(edge) && omni_canvas(w, h) == (w, h))
            .map(|k| k.preview.clone());
        drop(data);
        let jpeg = cached.and_then(|url| STANDARD.decode(url.strip_prefix("data:image/jpeg;base64,")?).ok());
        Self::preview(target, geometry, image, jpeg, edge)
    }

    // A direct action may have opened or dismissed a dialog.
    pub(crate) async fn foreground_image(&self) -> Result<String, String> {
        let target = live_window::front()
            .ok_or("没有可读取的前台窗口")?;
        self.next_frame(target, Instant::now(), false).await.map(|(image, _)| image)
    }

    pub(crate) async fn chat_image(&self, target: WindowTarget) -> Result<String, String> {
        self.read_frame(target, None, move |_, image, _, geometry| {
            Self::preview(target, geometry, image, None, CHAT_EDGE).map(|(jpeg, _)| jpeg)
        }).await
    }

    pub(crate) fn prepare_click(&self, app: &tauri::AppHandle, frame: ClickFrame, jpeg: String) -> ClickRead {
        self.read_pixels(app, frame)(jpeg)
    }

    // OCR and icon detection use the captured pixels. Start the live control
    // tree query separately so it doesn't compete with the tab tree walk.
    pub(crate) fn read_pixels(&self, app: &tauri::AppHandle, frame: ClickFrame) -> impl FnOnce(String) -> ClickRead {
        use tauri::Manager;
        let ClickFrame { target, geometry, image, .. } = frame;
        let original = image.clone();
        let enabled = app.state::<crate::App>().turn_cfg.lock().unwrap().system_one().is_some();
        #[cfg(windows)]
        let gallery = enabled.then(|| {
            let frame = image.clone();
            let dir = app.path().app_data_dir();
            tokio::spawn(async move {
                super::live_icons::gallery(dir.map_err(|e| e.to_string())?.join("models"), frame).await
            })
        });
        let text = tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let lines = screen_text(&image)?;
            Ok((lines, start.elapsed().as_millis()))
        });
        move |jpeg| ClickRead {
            image: original,
            #[cfg(windows)]
            gallery,
            jpeg,
            target, geometry, text,
            controls: enabled.then(|| {
                let driver = self.driver.clone();
                let stop = self.stop.clone();
                tokio::spawn(async move { driver.click_controls(target, &stop).await })
            }),
        }
    }

    // None means name resolution finished without a target. No input was sent.
    pub(crate) async fn input(&self, app: &tauri::AppHandle, key: &str, stop: &AtomicBool,
        desktop: &mut super::OmniDesktop<'_>, goal: &str, call: &mut crate::live::realtime::DirectCall) -> Result<Option<String>, String>
    {
        let target = desktop.target.ok_or("本轮没有绑定前台窗口，操作未发送")?;
        crate::live::wait_dispatch(app, key).await?;
        live_window::check_target(target).map_err(|e| format!("{e}，操作未发送"))?;
        let (tool, params) = input_step(call.name, call.args.clone());
        let mut args = json!({"delivery_mode":"foreground","steps":[{(tool):params}],"observe":false});
        // Named clicks still resolve through the original OCR and control matcher.
        if call.read.is_none() && named_click(&mut args["steps"][0]).is_some() {
            match self.next_frame(target, Instant::now(), false).await {
                Ok((jpeg, frame)) => call.read = Some(self.prepare_click(app, frame, jpeg)),
                Err(error) => Trace::run(Some(key)).record("omni_ocr", json!({"captured":false}), || json!({"error":error})),
            }
        }
        let mut current;
        let obs = if call.executor_pixels {
            // The executor's screenshot defines the click, independent of the watcher's preview.
            let frame = desktop.frame.ok_or("没有执行 Agent 的窗口截图，操作未发送")?;
            super::live_batch::from_pixels("run_steps", &mut args, frame.live_size());
            frame
        } else {
            current = super::Observation::window(target)?;
            let source = call.source.as_ref();
            if source.is_some_and(|r| r.target != target || r.geometry != current.geometry)
                || call.read.as_ref().is_some_and(|r| r.target != target || r.geometry != current.geometry)
            {
                return Err("截图对应的窗口或布局已变化，操作未发送".into());
            }
            current.capture.original = source.map(|r| r.image.clone()).or_else(|| call.read.as_ref().map(|r| r.image.clone()));
            let (_, _, w, h) = current.geometry.rect;
            let (w, h) = current.capture.original.as_ref().map_or((w as u32, h as u32), |r| (r.width(), r.height()));
            let params = &mut args["steps"][0][tool];
            unpad_omni(tool, params, w, h);
            if tool == "click" && let Some(frame) = source {
                let tracked = frame.relocate(&current, params).await?;
                Trace::run(Some(key)).event("omni_click_tracking", tracked.clone());
                call.control = Some(tracked);
            }
            &current
        };
        let mut cadence = super::live_stream::Cadence {
            parallel: desktop.parallel.as_deref_mut(),
            ..Default::default()
        };
        if let Some(click) = named_click(&mut args["steps"][0]) {
            let read = call.read.take();
            let selected = tokio::select! {
                biased;
                _ = crate::live::until_plan_change(app, key) => {
                    call.interrupted = true;
                    return Ok(None);
                }
                true = cadence.hold_input(key, true) => {
                    call.interrupted = true;
                    return Ok(None);
                }
                result = self.driver.resolve_omni_click(app, key, obs, click, stop, goal, read) => result?,
            };
            let Some(selected) = selected else { return Ok(None) };
            if let actions::ClickTarget::Window(control) = &selected { call.control = control.clone(); }
            #[cfg(windows)]
            if let actions::ClickTarget::Taskbar(bar, button) = selected {
                crate::live::wait_dispatch(app, key).await?;
                if crate::live::plan_changed(app, key) || cadence.hold_input(key, false).await {
                    call.interrupted = true;
                    return Ok(None);
                }
                live_window::check_target(target).map_err(|e| format!("{e}，点击未发送"))?;
                let dispatch = Instant::now();
                let geometry = platform::window_geometry(bar)?;
                let input = super::ForegroundInput { target, stop };
                let _overlay = crate::cu_overlay::ForegroundOverlay::enter(app, None, false)?;
                call.hit = Some(format!("任务栏按钮「{}」", button.label));
                let result = actions::foreground_action(&self.driver, input, geometry, tool, &args["steps"][0][tool], bar, Some(key), None)
                    .await.map(|_| format!("已点击任务栏按钮「{}」", button.label))
                    .map_err(|err| err.tool_output().1);
                Trace::run(Some(key)).event("omni_dispatch", json!({
                    "tool":"click","scope":"taskbar","duration_ms":dispatch.elapsed().as_millis(),"ok":result.is_ok()
                }));
                return result.map(Some);
            }
            #[cfg(not(windows))]
            let _ = selected;
        }
        cadence.direct_click_hit = (tool == "click").then_some(&mut call.hit);
        #[cfg(windows)]
        if call.source.is_some() && let Some(vision) = crate::live::vision(app) {
            let post_click = &mut desktop.post_click;
            cadence.after_release = Some(Box::new(move || {
                let started = Instant::now();
                let frame = tokio::spawn(async move { vision.next_frame(target, started, true).await });
                *post_click = Some(PostClick { started, frame });
            }));
        }
        let dispatch = Instant::now();
        let outcome = self.driver.run_guarded_steps(obs, &args, app, stop, Some((key, target)), Some((&mut cadence, false))).await?;
        call.interrupted = cadence.interrupted;
        Trace::run(Some(key)).event("omni_dispatch", json!({
            "tool":call.name,"duration_ms":dispatch.elapsed().as_millis(),"ok":outcome.ok
        }));
        if outcome.ok && call.name == "scroll" { crate::live::scrolled(app, key, target); }
        if outcome.ok { Ok(Some(outcome.text)) } else { Err(outcome.text) }
    }

    // A native window event can arrive while a desktop readback is still in flight.
    // Without a window stream, compare the latest sample outside the lock.
    pub(crate) async fn changed_since(&self, frame: &ClickFrame, after: Instant) -> Instant {
        let sampled = self.data.lock().unwrap().sampled.clone();
        loop {
            let next = sampled.notified();
            let latest = {
                let state = self.data.lock().unwrap();
                let latest = state.latest(frame.target, frame.geometry, Instant::now());
                if let Some(content) = &state.window_changed {
                    let at = *content.borrow();
                    if latest.is_some() && at > after { return at; }
                    None
                } else {
                    latest
                }
            };
            if let Some((at, image)) = latest && at > after && image != frame.image {
                return at;
            }
            next.await;
        }
    }

    pub(crate) async fn next_frame(&self, target: WindowTarget, after: Instant, operator: bool)
        -> Result<(String, ClickFrame), String>
    {
        #[cfg(windows)]
        {
            let mut data = self.data.lock().unwrap();
            data.operator_window = (operator && !target.is_desktop()).then_some(target);
            data.active_until = Some(Instant::now() + Duration::from_secs(2));
        }
        #[cfg(target_os = "macos")]
        self.pulse(false);
        self.read_frame(target, Some(after), move |_, image, _, geometry| {
            #[cfg(windows)]
            let controls = if operator { tracking_controls(target) } else { None };
            let edge = if operator { OPERATOR_EDGE } else { FRAME_EDGE };
            let result = Self::preview(target, geometry, image, None, edge);
            #[cfg(windows)]
            let result = result.map(|(jpeg, frame)| (jpeg, ClickFrame { controls, ..frame }));
            result
        }).await
    }

    fn preview(target: WindowTarget, geometry: WindowGeometry, image: Arc<DynamicImage>, jpeg: Option<Vec<u8>>, edge: u32)
        -> Result<(String, ClickFrame), String>
    {
        let (w, h) = (image.width(), image.height());
        let (cw, ch) = omni_canvas(w, h);
        let padded;
        let source = if (w, h) != (cw, ch) {
            let mut pixels = image::RgbaImage::new(cw, ch);
            pixels.copy_from(&image.to_rgba8(), 0, 0).map_err(|e| e.to_string())?;
            padded = DynamicImage::ImageRgba8(pixels);
            &padded
        } else {
            image.as_ref()
        };
        let compress = |quality| encode_jpeg(source, edge, quality)
            .ok_or_else(|| format!("实时模型画面 JPEG 编码失败，原图 {w}×{h}"));
        let mut jpeg = match jpeg { Some(bytes) => bytes, None => compress(None)? };
        let original = jpeg.len();
        // Adjust quality by the measured byte ratio, always encoding from the original pixels.
        let mut quality = 75;
        while jpeg.len() > OMNI_JPEG_BYTES && quality > 1 {
            quality = (quality * OMNI_JPEG_BYTES / jpeg.len()).max(1);
            jpeg = compress(Some(quality as u8))?;
        }
        if jpeg.len() > OMNI_JPEG_BYTES {
            return Err(format!("实时模型画面压缩后仍超过大小限制，原图 {w}×{h}，JPEG {original} → {} 字节，上限 {OMNI_JPEG_BYTES} 字节", jpeg.len()));
        }
        let compression = (original > OMNI_JPEG_BYTES).then(|| json!({
            "original_jpeg_bytes":original,"jpeg_bytes":jpeg.len(),"quality":quality
        }));
        Ok((STANDARD.encode(jpeg), ClickFrame {
            target, geometry, image, compression, preview_px: scaled_size(cw, ch, edge),
            #[cfg(windows)]
            controls: None,
        }))
    }

    // The driver may have pixels even if a local sample is unavailable.
    // Use that observation as a dated key only. Its control IDs stay local
    // to the observation and never enter the history tool.
    pub(super) fn observed(&self, window: WindowTarget, image: &str) {
        if image.len() > 2 * 1024 * 1024 {
            return;
        }
        let mut data = self.data.lock().unwrap();
        if data
            .current
            .as_ref()
            .is_some_and(|(w, _, at, _)| *w == window && at.elapsed() <= FRESH)
        {
            return;
        }
        let at = Instant::now();
        data.keys.push_back(Key {
            window,
            at,
            preview: Arc::new(image.to_string()),
        });
        data.trim(at);
    }

    pub(crate) fn status(&self, target: Option<WindowTarget>) -> Value {
        let data = self.data.lock().unwrap();
        json!({"samples":data.samples,"errors":data.errors,"sample_error":data.sample_error,"preview_skips":data.preview_skips,
            "preview_ms":data.preview_ms,
            "input_keys":data.input.iter().filter(|k| Some(k.window)==target).count(),
            "age_ms":data.current.as_ref().filter(|(w,..)| Some(*w)==target).map(|(_,_,t,_)|t.elapsed().as_millis())})
    }

    pub(super) async fn recent(&self, w: WindowTarget, ms: Option<u64>) -> Result<(String, String, Instant), String> {
        if let Some(ms) = ms {
            let data = self.data.lock().unwrap();
            let (key, age) = data.history(w, ms).ok_or("该时间没有此窗口的画面")?;
            let times = data
                .input
                .iter()
                .rev()
                .filter(|k| k.window == w)
                .map(|k| data.anchor.unwrap().duration_since(k.at).as_millis())
                .collect::<Vec<_>>();
            return Ok((
                format!(
                    "输入前 {age} ms 的历史画面，来自内存。可用时间点（毫秒）{times:?}。相邻请求可能命中同一帧。"
                ),
                key.preview.as_ref().clone(),
                key.at,
            ));
        }
        let (image, at, _, _) = self.frame(w, None).await?;
        Ok(("当前窗口画面。".into(), image, at))
    }

    #[cfg(windows)]
    pub(super) async fn observe_frame(&self, target: WindowTarget, name: &str, since: Instant, trace: Trace<'_>)
        -> Result<Observation, String>
    {
        let start = Instant::now();
        let (url, at, source, frame) = self.frame(target, Some(since)).await?;
        let mut obs = Observation::at(target, frame.geometry);
        obs.set_live_frame(url, at, frame);
        obs.app_name = name.to_owned();
        obs.window_title = platform::browser_caption(target).unwrap_or_default();
        trace.event("foreground_frame", json!({"tool":"observe","source":source,
            "age_ms":obs.capture.received.map(|at|at.elapsed().as_millis()),"duration_ms":start.elapsed().as_millis()}));
        Ok(obs)
    }

    // Keep the original pixels with the preview selected for this observation.
    pub(super) async fn frame(&self, w: WindowTarget, not_before: Option<Instant>)
        -> Result<(String, Instant, &'static str, Arc<ClickFrame>), String>
    {
        self.read_frame(w, not_before, move |at, image, source, geometry| {
            let frame = ClickFrame::executor(w, geometry, image);
            // Unbound previews are display-only. Start UIA alongside JPEG for decision frames.
            #[cfg(windows)]
            let frame = ClickFrame { controls: not_before.and_then(|_| tracking_controls(w)), ..frame };
            let bytes = encode(&frame.image, FRAME_EDGE).ok_or("截图编码失败")?;
            Ok((url(&bytes), at, source, Arc::new(frame)))
        }).await
    }

    async fn read_frame<T: Send + 'static>(&self, w: WindowTarget, not_before: Option<Instant>,
        encode: impl FnOnce(Instant, Arc<DynamicImage>, &'static str, WindowGeometry) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String>
    {
        live_window::check_target(w)?;
        let geometry = platform::window_geometry(w)?;
        let cached = self.data.lock().unwrap().latest(w, geometry, Instant::now())
            .filter(|(at, _)| not_before.is_none_or(|min| *at >= min));
        let frame = tokio::task::spawn_blocking(move || {
            let (at, image, source) = if let Some((at, image)) = cached {
                (at, image, "sample")
            } else {
                let at = Instant::now();
                let image = capture(w, geometry)?;
                (at, Arc::new(image), "capture")
            };
            encode(at, image, source, geometry)
        }).await.map_err(|e| e.to_string())??;
        live_window::check_target(w)?;
        if platform::window_geometry(w)? != geometry {
            return Err("截图期间窗口位置、大小或缩放已变化".into());
        }
        Ok(frame)
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{"name":"recent_view",
        "description":"查看当前窗口画面，不改变快照。before_input_ms 回看输入前 5 秒内的关键帧，0 表示输入前最后一张。",
        "parameters":{"type":"object","properties":{"before_input_ms":{"type":"integer","minimum":0,"maximum":5000}}}}})
}

pub(super) fn url(bytes: &[u8]) -> String {
    format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes))
}

pub(super) fn encode(img: &DynamicImage, edge: u32) -> Option<Vec<u8>> {
    encode_jpeg(img, edge, None)
}

fn encode_jpeg(img: &DynamicImage, edge: u32, quality: Option<u8>) -> Option<Vec<u8>> {
    #[cfg(windows)]
    if let Some(pixels) = img.as_rgba8()
        && let Ok(bytes) = jpeg_bgra(pixels, edge, quality)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }
    let resized = (img.width().max(img.height()) > edge).then(|| img.thumbnail(edge, edge));
    let view = resized.as_ref().unwrap_or(img);
    #[cfg(windows)]
    let rgb = {
        view.as_rgba8()?;
        crate::context::screen::screen_rgb(view)
    };
    #[cfg(not(windows))]
    let rgb = view.to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality.unwrap_or(75))
        .encode_image(&rgb).ok()?;
    Some(bytes)
}

// The desktop capture already delivers BGRA. Scale and compress those bytes directly instead
// of walking every pixel in the unoptimized application crate. No driver
// screenshot or image from another source passes through this path.
#[cfg(windows)]
pub(super) fn encode_bgra(pixels: &image::RgbaImage, edge: u32) -> windows::core::Result<Vec<u8>> {
    jpeg_bgra(pixels, edge, None)
}

#[cfg(windows)]
fn jpeg_bgra(pixels: &image::RgbaImage, edge: u32, quality: Option<u8>) -> windows::core::Result<Vec<u8>> {
    use windows::Foundation::{PropertyType, PropertyValue};
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTypedValue};
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    // windows-core keeps the MTA alive for its cached WinRT factories. Tearing
    // it down per image invalidates DataReader's factory on the next encode.
    let (w,h) = pixels.dimensions();
    let stream = InMemoryRandomAccessStream::new()?;
    let codec = BitmapEncoder::JpegEncoderId()?;
    let encoder = if let Some(quality) = quality {
        let options = BitmapPropertySet::new()?;
        let value = PropertyValue::CreateSingle(f32::from(quality) / 100.)?;
        options.Insert(&"ImageQuality".into(), &BitmapTypedValue::Create(&value, PropertyType::Single)?)?;
        BitmapEncoder::CreateWithEncodingOptionsAsync(codec, &stream, &options)?
    } else {
        BitmapEncoder::CreateAsync(codec, &stream)?
    }.get()?;
    encoder.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore,
        w, h, 96., 96., pixels.as_raw())?;
    if w.max(h) > edge {
        let transform = encoder.BitmapTransform()?;
        let (w, h) = scaled_size(w, h, edge);
        transform.SetScaledWidth(w)?;
        transform.SetScaledHeight(h)?;
    }
    encoder.FlushAsync()?.get()?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    let size = stream.Size()? as u32;
    reader.LoadAsync(size)?.get()?;
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

struct Preview {
    window: WindowTarget,
    at: Instant,
    image: Arc<DynamicImage>,
}

impl Preview {
    fn publish(self, data: &Mutex<Timeline>) {
        if self.at.elapsed() > HISTORY { return; }
        let Some(bytes) = encode(&self.image, HISTORY_EDGE) else { return };
        let key = Key {
            window: self.window,
            at: self.at,
            preview: Arc::new(url(&bytes)),
        };
        let mut state = data.lock().unwrap();
        state.preview_ms = Some(key.at.elapsed().as_millis());
        // A driver read may already have supplied a newer frame.
        if key.at.elapsed() <= HISTORY && state.keys.back().is_none_or(|k| k.at < key.at) {
            state.keys.push_back(key);
            state.trim(Instant::now());
        }
    }
}

#[cfg(target_os = "macos")]
fn capture(w: WindowTarget, _: WindowGeometry) -> Result<DynamicImage, String> {
    crate::context::macos::window_image_by_id(w.id as u32).ok_or_else(|| "截不到这个窗口".into())
}

#[cfg(windows)]
fn capture(w: WindowTarget, g: WindowGeometry) -> Result<DynamicImage, String> {
    if w.is_desktop() {
        crate::context::desktop_bgra(g.rect)
    } else {
        crate::context::foreground_bgra(w.id, w.pid, g.rect)
    }
}

fn sample(session: u64, data: &Mutex<Timeline>, stop: &AtomicBool,
    previews: std::sync::mpsc::SyncSender<Preview>,
    #[cfg(windows)] names: std::sync::mpsc::SyncSender<WindowTarget>) {
    let trace = Trace::session(session);
    let mut bound = None;
    let mut active = Instant::now() + Duration::from_secs(2);
    let mut work = Duration::ZERO;
    let started = Instant::now();
    #[cfg(windows)]
    let apartment = unsafe {
        use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
        RoInitialize(RO_INIT_MULTITHREADED)
    };
    #[cfg(windows)]
    let mut watch = None;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let target = live_window::front();
        if bound != target {
            #[cfg(windows)]
            if target == Some(WindowTarget::DESKTOP) {
                let raw = platform::foreground_window();
                trace.event("desktop_observation", json!({
                    "foreground":crate::live::trace::window(raw),
                    "reason":raw.map_or(Some("没有前台窗口"), |w| platform::live_screen_status(w).err())
                }));
            }
            bound = target;
            let mut state = data.lock().unwrap();
            state.current = None;
            state.window_changed = None;
            #[cfg(windows)]
            { watch = None; }
            state.sample_error = None;
            #[cfg(windows)]
            state.set_desktop(None);
            active = now + Duration::from_secs(2);
        }
        let mut failed = false;
        if let Some(w) = target {
            #[cfg(windows)]
            let _ = names.try_send(w);
            #[cfg(windows)]
            {
                let active = {
                    let state = data.lock().unwrap();
                    state.operator_window == Some(w) && state.active_until.is_some_and(|until| until > now)
                };
                if active && apartment.is_ok() {
                    watch.get_or_insert_with(|| {
                        let (signal, receiver) = tokio::sync::watch::channel(started);
                        let sampled = data.lock().unwrap().sampled.clone();
                        let stream = crate::context::WindowChanges::open(w.id, w.pid, move || {
                            signal.send_replace(Instant::now());
                            sampled.notify_waiters();
                        });
                        trace.event("vision_window_watch", json!({"ok":stream.is_ok(),"error":stream.as_ref().err()}));
                        if stream.is_ok() { data.lock().unwrap().window_changed = Some(receiver); }
                        stream.ok()
                    });
                } else if watch.is_some() {
                    watch = None;
                    data.lock().unwrap().window_changed = None;
                }
            }
            let frame = platform::window_geometry(w).and_then(|g| {
                #[cfg(windows)]
                let img = capture(w, g)?;
                #[cfg(target_os = "macos")]
                let img = crate::context::macos::window_image_by_id(w.id as u32)
                    .ok_or("capture unavailable")?;
                Ok((g, img))
            });
            match frame {
                Ok((g, img))
                    if live_window::check_target(w).is_ok()
                        && platform::window_geometry(w).ok() == Some(g)
                        && !stop.load(Ordering::Acquire)
                        && u64::from(img.width()) * u64::from(img.height()) <= 12_000_000 =>
                {
                    let img = Arc::new(img);
                    let mut state = data.lock().unwrap();
                    state.samples += 1;
                    state.sample_error = None;
                    state.current = Some((w, g, now, img.clone()));
                    state.sampled.notify_waiters();
                    let frame = Preview { window: w, at: now, image: img };
                    if previews.try_send(frame).is_err() {
                        state.preview_skips += 1;
                    }
                }
                Err(error) => {
                    let mut state = data.lock().unwrap();
                    state.errors += 1;
                    state.current = None;
                    if state.errors.is_power_of_two() {
                        trace.event(
                            "vision_unavailable",
                            json!({"error":error,"count":state.errors,"target":crate::live::trace::window(Some(w))}),
                        );
                    }
                    state.sample_error = Some(error);
                    failed = true;
                }
                Ok((g, img)) => {
                    let reason = format!("采样未保留，原图 {}×{}，窗口 {:?}，当前前台 {:?}，当前窗口 {:?}",
                        img.width(), img.height(), g, platform::foreground_window(), platform::window_geometry(w));
                    let mut state = data.lock().unwrap();
                    state.current = None;
                    state.sample_error = Some(reason);
                }
            }
        }
        let busy = {
            let mut state = data.lock().unwrap();
            state.trim(Instant::now());
            active > now || state.active_until.is_some_and(|t| t > now)
        };
        let period = Duration::from_millis(if failed {
            1000
        } else if busy && target.is_some() {
            100
        } else {
            450
        });
        work += now.elapsed();
        std::thread::park_timeout(
            period
                .saturating_sub(now.elapsed())
                .max(Duration::from_millis(10)),
        );
    }
    #[cfg(windows)]
    {
        drop(watch);
        if apartment.is_ok() { unsafe { windows::Win32::System::WinRT::RoUninitialize() }; }
    }
    let state = data.lock().unwrap();
    trace.event(
        "vision_closed",
        json!({"samples":state.samples,"errors":state.errors,
        "busy_ms":work.as_millis(),"elapsed_ms":started.elapsed().as_millis()}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Observation {
        Observation::at(
            WindowTarget { pid: 5, id: 7 },
            WindowGeometry { rect: (0., 0., 920., 640.), scale: 2. },
        )
    }

    async fn screenshot() -> Result<Observation, String> {
        let mut frame = window();
        let source = ClickFrame::executor(frame.target, frame.geometry, Arc::new(DynamicImage::new_rgba8(920, 640)));
        frame.set_live_frame("preview".into(), Instant::now(), Arc::new(source));
        Ok(frame)
    }

    #[tokio::test]
    async fn executor_tracks_each_click_from_the_displayed_preview_in_native_pixels() {
        let mut obs = window();
        obs.geometry.rect = (-13., -13., 3226., 1930.);
        // A moving glyph with a stationary, visually identical neighbour.
        let menu = |cy: u32| {
            let mut image = image::GrayImage::new(3226, 1930);
            for y in [cy, 536] {
                for dy in 0..24 {
                    for dx in 0..38 {
                        image.put_pixel(800 + dx, y - 12 + dy, image::Luma([(120 + dx + dy) as u8]));
                    }
                }
            }
            DynamicImage::ImageLuma8(image)
        };
        let source = ClickFrame::executor(obs.target, obs.geometry, Arc::new(menu(594)));
        obs.set_live_frame("frame".into(), Instant::now(), Arc::new(source));
        assert_eq!(obs.live_size(), (1600, 957));
        let frame = obs.capture.click_frame.as_ref().unwrap();
        let mut args = json!({"x":409,"y":295,"count":2,"hold_ms":40});
        crate::computer::live_batch::from_pixels("click", &mut args, obs.live_size());
        let original = actions::point("click", &args, obs.geometry, "x", "y").unwrap();
        for dy in [0, 92, 36] {
            let mut step = args.clone();
            let tracked = frame.relocate_with(&obs, &mut step, move |_, geometry| {
                let (left, top, w, h) = geometry.rect;
                Ok(menu(594 + dy).crop_imm((left + 13.) as u32, (top + 13.) as u32, w as u32, h as u32))
            }).await.unwrap();
            assert_eq!(tracked["tracking"], "template");
            let actual = actions::point("click", &step, obs.geometry, "x", "y").unwrap();
            assert_eq!((actual.0.round(), actual.1.round()), (original.0.round(), original.1.round() + f64::from(dy)));
            assert_eq!((step["count"].as_u64(), step["hold_ms"].as_u64()), (Some(2), Some(40)));
        }
    }

    #[tokio::test]
    async fn executor_cannot_track_another_window_or_resized_capture() {
        let mut obs = screenshot().await.unwrap();
        let frame = obs.capture.click_frame.clone().unwrap();
        let mut args = json!({"x":250,"y":500});
        let wrong_size = frame.relocate_with(&obs, &mut args, |_, _| Ok(DynamicImage::new_rgb8(10, 10))).await;
        assert!(wrong_size.unwrap_err().contains("尺寸"));
        obs.geometry.scale += 1.;
        assert!(frame.relocate_with(&obs, &mut args, |_, _| panic!()).await.is_err());
        obs.geometry = frame.geometry;
        obs.target.id += 1;
        assert!(frame.relocate_with(&obs, &mut args, |_, _| panic!()).await.is_err());
        assert_eq!(args, json!({"x":250,"y":500}));
        obs.invalidate_snapshot();
        assert!(obs.capture.click_frame.is_none());
    }

    #[tokio::test]
    async fn foreground_pixels_survive_failed_window_controls() {
        let (pixels, warning) = observe_window(screenshot(), None::<std::future::Ready<_>>).await;
        assert!(pixels.unwrap().image_data_url.is_some() && warning.is_none());

        let (result, warning) = observe_window(screenshot(), Some(async { Err("no window".into()) })).await;
        let obs = result.unwrap();
        assert_eq!(obs.image_data_url.as_deref(), Some("preview"));
        assert_eq!(obs.live_size(), (920, 640));
        assert!(obs.capture.original.is_some() && obs.capture.pixel_size().is_none());
        assert!(obs.capture.click_frame.is_some());
        assert!(obs.driver_snapshot_id.is_none() && obs.elements.is_empty());
        assert!(warning.unwrap().contains("no window"));
    }

    #[tokio::test]
    async fn controls_and_pixels_are_independent_and_bound_to_one_window() {
        let mut controls = window();
        controls.driver_snapshot_id = Some("s42".into());
        controls.visible_text = "text".into();
        let (result, warning) = observe_window(screenshot(), Some(async { Ok(controls) })).await;
        let obs = result.unwrap();
        assert!(warning.is_none());
        assert_eq!(obs.driver_snapshot_id.as_deref(), Some("s42"));
        assert_eq!(obs.visible_text, "text");
        assert_eq!(obs.image_data_url.as_deref(), Some("preview"));
        assert!(Arc::ptr_eq(obs.capture.original.as_ref().unwrap(), &obs.capture.click_frame.as_ref().unwrap().image));

        let mut moved = window();
        moved.geometry.rect.0 += 1.;
        assert!(observe_window(screenshot(), Some(async { Ok(moved) })).await.0.is_err());
        let mut other = window();
        other.target.id += 1;
        assert!(observe_window(screenshot(), Some(async { Ok(other) })).await.0.is_err());
    }

    #[tokio::test]
    async fn screenshot_failure_keeps_controls_but_never_invents_a_snapshot() {
        let failed = || async { Err("capture failed".into()) };
        let (result, warning) = observe_window(failed(), Some(async { Ok(window()) })).await;
        assert!(result.unwrap().image_data_url.is_none());
        assert!(warning.unwrap().contains("capture failed"));
        let (result, _) = observe_window(failed(), Some(async { Err("driver failed".into()) })).await;
        let error = result.err().unwrap();
        assert!(error.contains("capture failed") && error.contains("driver failed"));
    }

    #[tokio::test]
    async fn an_obsolete_read_releases_the_driver() {
        let (mut send, recv) = tokio::sync::oneshot::channel();
        let read = ControlRead { snapshot: 7, task: tokio::spawn(async move { recv.await.unwrap() }) };
        drop(read);
        send.closed().await;
    }

    #[tokio::test]
    async fn screenshot_returns_while_controls_remain_available_for_the_action() {
        use futures_util::FutureExt;
        let (send, recv) = tokio::sync::oneshot::channel();
        let mut pending = Some(ControlRead { snapshot: 7, task: tokio::spawn(async move { recv.await.unwrap() }) });
        let (image, warning) = ControlRead::with_frame(&mut pending, screenshot().await, window().target, Trace::default())
            .now_or_never().unwrap();
        assert_eq!(image.unwrap().image_data_url.as_deref(), Some("preview"));
        assert!(warning.is_none());
        let read = pending.take().unwrap();
        assert!(send.send(Err("driver stopped".into())).is_ok());
        let result = read.finish(WindowTarget::DESKTOP, Trace::default()).await;
        assert_eq!(result.err().as_deref(), Some("driver stopped"));
    }

    #[test]
    fn desktop_names_follow_the_current_window_and_preserve_shell_labels() {
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let shell = WindowTarget { pid: 8, id: 9 };
        let context = |window| {
            let mut context = json!({"操作系统":"windows"});
            v.add_desktop_names(Some(window), &mut context);
            context
        };
        v.data.lock().unwrap().desktop = Some((shell, vec!["项目 A".into(), "项目 B".into()], vec!["窗口 - 2".into()]));
        assert_eq!(context(shell), json!({"操作系统":"windows","桌面项目":["项目 A","项目 B"],"任务栏应用按钮":["窗口 - 2"]}));
        assert_eq!(context(WindowTarget { id: 10, ..shell }), json!({"操作系统":"windows"}));
        v.data.lock().unwrap().desktop = Some((WindowTarget::DESKTOP, vec!["项目 A".into()], vec!["窗口".into()]));
        assert_eq!(context(WindowTarget::DESKTOP)["桌面项目"], json!(["项目 A"]));
        assert_eq!(context(shell), json!({"操作系统":"windows"}));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires a designated off-screen foreground window on the interactive desktop"]
    async fn unavailable_foreground_uses_fresh_desktop_pixels() {
        let original = platform::foreground_window().unwrap();
        assert_eq!(original.id, std::env::var("FAIRY_TEST_ROOT").unwrap().parse::<i64>().unwrap());
        assert!(live_window::check_target(original).is_err());
        let desktop = WindowTarget::DESKTOP;
        assert_eq!(live_window::front(), Some(desktop));
        let transition = live_window::transferred(original, original, &AtomicBool::new(false)).await;
        assert_eq!(transition, Some(("桌面".into(), desktop)));
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        assert!(v.next_frame(original, Instant::now(), false).await.is_err());
        let (_, frame) = v.next_frame(desktop, Instant::now(), false).await.unwrap();
        assert_eq!(frame.target, desktop);
        let (_, _, width, height) = platform::window_geometry(desktop).unwrap().rect;
        assert_eq!(frame.dimensions()["source_px"], json!([width as u32, height as u32]));
        let (target, items, buttons) = platform::desktop_names(desktop).unwrap();
        assert_eq!(target, desktop);
        println!("desktop {width}×{height}, items={} taskbar={}", items.len(), buttons.len());
    }

    #[test]
    fn large_omni_preview_fits_the_wire_limit_without_losing_resolution() {
        let mut bits = 1u32;
        let pixels = image::RgbaImage::from_fn(1920, 1080, |_, _| {
            bits = bits.wrapping_mul(1664525).wrapping_add(1013904223);
            let [_, r, g, b] = bits.to_le_bytes();
            image::Rgba([r, g, b, 255])
        });
        let source = Arc::new(DynamicImage::ImageRgba8(pixels));
        let g = WindowGeometry { rect: (0.,0.,1920.,1080.), scale: 1. };
        let (payload, frame) = Vision::preview(WindowTarget { pid: 3, id: 4 }, g, source.clone(), None, FRAME_EDGE).unwrap();
        let info = frame.compression.unwrap();
        assert!(info["original_jpeg_bytes"].as_u64().unwrap() > OMNI_JPEG_BYTES as u64);
        assert!(payload.len() <= 256 * 1024);
        let jpeg = STANDARD.decode(payload).unwrap();
        assert_eq!(info["jpeg_bytes"], jpeg.len());
        let view = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((view.width(), view.height()), (1600, 900));
        assert!(Arc::ptr_eq(&frame.image, &source));
    }

    #[test]
    fn realtime_clicks_keep_one_target_and_the_requested_button_and_count() {
        for (name, count, button) in [("click", 1, "left"), ("double_click", 2, "left"), ("right_click", 1, "right")] {
            for target in [json!({"name":"目录"}), json!({"x":250,"y":500,"modifiers":["ctrl"]})] {
                let (tool, params) = input_step(name, target.clone());
                assert_eq!(tool, "click");
                assert_eq!(params["count"], count);
                assert_eq!(params["button"].as_str().unwrap_or("left"), button);
                for (key, value) in target.as_object().unwrap() {
                    assert_eq!(&params[key], value);
                }
            }
        }
    }

    #[test]
    fn operator_resizes_only_the_preview_and_keeps_native_tracking_pixels() {
        let image = Arc::new(DynamicImage::new_rgba8(1920, 1080));
        let g = WindowGeometry { rect: (-960., 40., 960., 540.), scale: 2. };
        let (payload, frame) = Vision::preview(WindowTarget::DESKTOP, g, image.clone(), None, OPERATOR_EDGE).unwrap();
        assert_eq!(frame.dimensions(), json!({"source_px":[1920,1080],"preview_px":[1280,720]}));
        let view = image::load_from_memory(&STANDARD.decode(payload).unwrap()).unwrap();
        assert_eq!((view.width(), view.height()), (1280, 720));
        assert!(Arc::ptr_eq(&frame.image, &image));
        let mut args = json!({"x":250.,"y":500.});
        unpad_omni("click", &mut args, 1920, 1080);
        assert_eq!(actions::point("click", &args, g, "x", "y").unwrap(), (-720., 310.));
    }

    #[test]
    fn preview_edge_does_not_change_the_click_on_wide_tall_or_padded_windows() {
        for (w, h) in [(1936, 1056), (1440, 2560), (3200, 100), (100, 3200), (900, 611)] {
            let g = WindowGeometry { rect: (-1200., 40., w as f64 / 2., h as f64 / 2.), scale: 2. };
            let (cw, ch) = omni_canvas(w, h);
            let (pw, ph) = scaled_size(cw, ch, OPERATOR_EDGE);
            assert!(pw.max(ph) <= 1280);
            for (nx, ny) in [(0., 0.), (0.213, 0.457), (0.81, 0.92), (1., 1.)] {
                let x = nx * w as f64 * pw as f64 / cw as f64;
                let y = ny * h as f64 * ph as f64 / ch as f64;
                let mut args = json!({"x":x * 1000. / pw as f64, "y":y * 1000. / ph as f64});
                unpad_omni("click", &mut args, w, h);
                let (x, y) = actions::point("click", &args, g, "x", "y").unwrap();
                let (l, t, width, height) = g.rect;
                assert!((x - l - (nx * width).min(width - 1.)).abs() < 1e-6);
                assert!((y - t - (ny * height).min(height - 1.)).abs() < 1e-6);
            }
        }
    }

    #[tokio::test]
    async fn only_new_pixels_from_the_same_view_can_replace_a_pending_frame() {
        use futures_util::FutureExt;
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let w = WindowTarget { pid: 3, id: 7 };
        let g = WindowGeometry { rect: (0., 0., 80., 60.), scale: 1. };
        let original = Arc::new(DynamicImage::new_rgba8(80, 60));
        let (_, frame) = Vision::preview(w, g, original, None, OPERATOR_EDGE).unwrap();
        let different = Arc::new(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(80, 60, image::Rgba([1; 4]))));
        let sent = Instant::now();
        let mut changed = std::pin::pin!(v.changed_since(&frame, sent));
        let publish = |sample| {
            let mut state = v.data.lock().unwrap();
            state.current = Some(sample);
            state.sampled.notify_waiters();
        };
        for sample in [
            (w, g, sent, different.clone()),
            (WindowTarget::DESKTOP, g, Instant::now(), different.clone()),
            (w, WindowGeometry { scale: 2., ..g }, Instant::now(), different.clone()),
            (w, g, Instant::now(), Arc::new(DynamicImage::new_rgba8(80, 60))),
        ] {
            publish(sample);
            assert!(changed.as_mut().now_or_never().is_none());
        }
        // The composed screen can change solely because our overlay animated.
        let (tx, rx) = tokio::sync::watch::channel(sent);
        v.data.lock().unwrap().window_changed = Some(rx);
        publish((w, g, Instant::now(), different.clone()));
        assert!(changed.as_mut().now_or_never().is_none());
        let at = Instant::now();
        tx.send_replace(at);
        v.data.lock().unwrap().sampled.notify_waiters();
        assert_eq!(changed.now_or_never(), Some(at));
    }

    #[test]
    fn chat_resizes_even_a_cached_history_preview_to_720p() {
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let window = WindowTarget { pid: 8, id: 9 };
        let geometry = WindowGeometry { rect: (0., 0., 1440., 810.), scale: 1. };
        let at = Instant::now();
        let image = Arc::new(DynamicImage::new_rgba8(1440, 810));
        v.data.lock().unwrap().current = Some((window, geometry, at, image.clone()));
        Preview { window, at, image }.publish(&v.data);
        for (chat, size) in [(true, (1280, 720)), (false, (1440, 810))] {
            let (payload, frame) = v.speech_frame(window, chat).unwrap();
            let view = image::load_from_memory(&STANDARD.decode(payload).unwrap()).unwrap();
            assert_eq!((view.width(), view.height()), size);
            assert_eq!(frame.preview_px, size);
        }
    }

    #[test]
    fn speech_history_reuse_is_exact_and_never_substitutes_an_older_sample() {
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let window = WindowTarget { pid: 8, id: 9 };
        let geometry = WindowGeometry { rect: (0., 0., 320., 192.), scale: 1. };
        let at = Instant::now();
        let image = Arc::new(DynamicImage::new_rgba8(320, 192));
        v.data.lock().unwrap().current = Some((window, geometry, at, image.clone()));
        let first = v.speech_frame(window, false).unwrap().0;
        Preview { window, at, image }.publish(&v.data);
        assert_eq!(v.speech_frame(window, false).unwrap().0, first);
        let next = Arc::new(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(320, 192, image::Rgba([255; 4]))));
        v.data.lock().unwrap().current = Some((window, geometry, at + Duration::from_millis(1), next.clone()));
        let (payload, frame) = v.speech_frame(window, false).unwrap();
        assert_ne!(payload, first);
        assert!(Arc::ptr_eq(&frame.image, &next));
    }

    #[test]
    fn speech_preview_uses_only_the_requested_window_and_keeps_the_original() {
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let w = WindowTarget { pid: 8, id: 9 };
        let g = WindowGeometry { rect: (0.,0.,3200.,96.), scale: 1. };
        let pixels = image::RgbaImage::from_pixel(3200, 96, image::Rgba([255; 4]));
        let source = Arc::new(DynamicImage::ImageRgba8(pixels));
        assert_eq!(v.speech_frame(w, false).err().as_deref(), Some("没有当前采样画面"));
        v.data.lock().unwrap().current = Some((w,g,Instant::now(),source.clone()));
        assert!(v.speech_frame(WindowTarget { id: 10, ..w }, false).err().unwrap().contains("采样窗口与前台不同"));
        let (frame, original) = v.speech_frame(w, false).unwrap();
        assert!(Arc::ptr_eq(&source, &original.image));
        assert_eq!(original.dimensions(), json!({"source_px":[3200,96],"preview_px":[1600,63]}));
        assert!(frame.len() <= 256 * 1024);
        let jpg = image::load_from_memory(&STANDARD.decode(frame).unwrap()).unwrap().to_luma8();
        assert_eq!(jpg.dimensions(), (1600, 63));
        assert!(jpg.get_pixel(800, 38)[0] > 240 && jpg.get_pixel(800, 56)[0] < 15);
        assert_eq!((source.width(),source.height()), (3200,96));
        assert_eq!(omni_canvas(96, 3200), (125, 3200));
        assert_eq!(omni_canvas(3200, 2000), (3200, 2000));
    }

    #[test]
    fn looking_up_a_named_click_leaves_key_steps_unchanged() {
        let mut step = json!({"press_key":{"key":"w","hold_ms":2000}});
        let original = step.clone();
        assert!(named_click(&mut step).is_none());
        assert_eq!(step, original);
    }

    #[test]
    fn click_description_preserves_the_accessible_name_or_reports_it_missing() {
        assert_eq!(click_description(Some(("按钮".into(), "下一步".into()))), "按钮「下一步」");
        assert_eq!(click_description(Some(("画布".into(), String::new()))), "画布（未读到控件名称）");
        assert!(click_description(None).contains("未读到控件名称"));
    }

    #[test]
    fn omni_points_only_account_for_padding_on_the_short_axis() {
        let mut click = json!({"x":250,"y":400});
        unpad_omni("click", &mut click, 3200, 2000);
        assert_eq!(click, json!({"x":250,"y":400}));
        unpad_omni("click", &mut click, 3200, 100);
        assert_eq!(click, json!({"x":250.0,"y":500.0}));
        let mut drag = json!({"from_x":400,"from_y":100,"to_x":600,"to_y":900,"hold_ms":350});
        unpad_omni("drag", &mut drag, 100, 3200);
        assert_eq!(drag, json!({"from_x":500.0,"from_y":100.0,"to_x":750.0,"to_y":900.0,"hold_ms":350}));
    }

    #[cfg(windows)]
    #[test]
    fn successive_native_previews_scale_bgra_without_swapping_red_and_blue() {
        use image::GenericImageView;
        let bgra = image::RgbaImage::from_pixel(640,360,image::Rgba([10,20,230,255]));
        for _ in 0..2 {
            let bytes = encode_bgra(&bgra,320).unwrap();
            let view = image::load_from_memory(&bytes).unwrap();
            assert_eq!(view.dimensions(), (320,180));
            let p = view.get_pixel(30,30);
            assert!(p[0] > 210 && p[2] < 30);
        }
    }

    #[test]
    fn sample_is_bound_to_the_window_geometry_and_age() {
        let now = Instant::now();
        let w = WindowTarget { pid: 1, id: 2 };
        let g = WindowGeometry { rect:(0.,0.,900.,600.),scale:1. };
        let state = Timeline { current:Some((w,g,now,Arc::new(DynamicImage::new_rgb8(4,2)))), ..Default::default() };
        assert!(state.latest(w,g,now).is_some());
        assert!(state.latest(w,g,now + FRESH * 2).is_none());
        assert!(state.latest(WindowTarget {id:3,..w},g,now).is_none());
        assert!(state.latest(w,WindowGeometry {scale:2.,..g},now).is_none());
    }
    #[test]
    fn delayed_preview_cannot_replace_newer_readback() {
        let data = Mutex::new(Timeline::default());
        let now = Instant::now();
        let image = Arc::new(DynamicImage::new_rgba8(32, 32));
        let window = WindowTarget { pid: 3, id: 42 };
        for age in [50,100,40] {
            Preview { window, at: now - Duration::from_millis(age), image: image.clone() }
                .publish(&data);
        }
        let state = data.lock().unwrap();
        assert_eq!(state.keys.len(), 2);
        assert_eq!(state.keys[0].at, now - Duration::from_millis(50));
        assert_eq!(state.keys[1].at, now - Duration::from_millis(40));
    }

    #[test]
    fn history_is_bound_to_window_and_input_time() {
        let now = Instant::now();
        let w = WindowTarget { pid: 7, id: 3 };
        let other = WindowTarget { pid: 7, id: 4 };
        let mut timeline = Timeline::default();
        for (window, ms) in [(w, 5100), (w, 1800), (other, 1000), (w, 200)] {
            timeline.keys.push_back(Key {
                window,
                at: now - Duration::from_millis(ms),
                preview: Arc::default(),
            });
        }
        timeline.trim(now);
        timeline.anchor = Some(now);
        timeline.input = timeline.keys.iter().cloned().collect();
        timeline.trim(now + HISTORY);
        assert!(timeline.keys.is_empty());
        assert_eq!(timeline.history(w, 0).unwrap().1, 200);
        assert_eq!(timeline.history(w, 900).unwrap().1, 1800);
        assert!(timeline.history(w, 2000).is_none());
    }
}
