//! Local visual timeline for an open Live session. A preview is never a
//! driver capture, a snapshot ID, or evidence that an edit succeeded.
use super::{Observation, WindowGeometry, WindowTarget, actions, platform};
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
const OMNI_EDGE: u32 = 1024;

pub(crate) struct ClickControls {
    pub(super) window: Result<super::Observation, String>,
    pub(super) window_ms: u128,
    pub(super) taskbar: Vec<(WindowTarget, super::UiElement)>,
}

pub(crate) struct ClickFrame {
    target: WindowTarget,
    geometry: WindowGeometry,
    image: Arc<DynamicImage>,
}

impl ClickFrame {
    pub(crate) fn dimensions(&self) -> Value {
        let (w, h) = (self.image.width(), self.image.height());
        let (pw, ph) = scaled_size(w, h, OMNI_EDGE);
        json!({"source_px":[w,h],"preview_px":[pw.max(32),ph.max(32)]})
    }
}

pub(crate) struct ClickRead {
    #[cfg(windows)]
    pub(crate) image: Arc<DynamicImage>,
    pub(crate) controls: Option<tokio::task::JoinHandle<Result<ClickControls, String>>>,
    pub(crate) text: tokio::task::JoinHandle<Result<(Vec<ocr::Line>, u128), String>>,
    pub(crate) target: WindowTarget,
    pub(crate) geometry: WindowGeometry,
}

// One control tree belongs to one document observation. An obsolete read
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

    pub fn take(pending: &mut Option<Self>, required: bool) -> Option<Self> {
        pending.take_if(|r| required || r.task.is_finished())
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
        trace.event("document_controls", json!({"snapshot":self.snapshot,"ready":ready,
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

    pub(super) fn set_live_frame(&mut self, url: String, at: Instant, original: Arc<DynamicImage>) {
        self.image_data_url = Some(url);
        self.capture.received = Some(at);
        self.capture.original = Some(original);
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
                                    #[cfg(windows)]
                                    let window = frame.window;
                                    frame.publish(timeline);
                                    #[cfg(windows)]
                                    {
                                        let names = platform::desktop_names(window);
                                        let mut state = timeline.lock().unwrap();
                                        if state.current.as_ref().is_some_and(|(w,..)| *w == window) {
                                            state.set_desktop(names);
                                        }
                                    }
                                }
                            });
                        sample(session, &data, &stop, tx);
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

    pub(crate) fn speech_frame(&self, window: WindowTarget) -> Result<(String, ClickFrame), String> {
        let (target, geometry, _, image) = self.data.lock().unwrap().current.clone().ok_or("没有当前采样画面")?;
        if target != window { return Err(format!("采样窗口与前台不同，采样窗口 {target:?}")); }
        Ok((Self::preview(&image)?, ClickFrame { target, geometry, image }))
    }

    // A direct action may have opened or dismissed a dialog. Read the new
    // foreground without starting another click or encoding a preview.
    pub(crate) async fn foreground_text(&self) -> Result<Vec<ocr::Line>, String> {
        let target = platform::foreground_window().filter(|w| w.pid != i64::from(std::process::id()))
            .ok_or("没有可读取的前台窗口")?;
        self.read_frame(target, Some(Instant::now()), |_, image, _, _| screen_text(&image)).await
    }

    pub(crate) fn prepare_click(&self, app: &tauri::AppHandle, frame: ClickFrame) -> ClickRead {
        use tauri::Manager;
        let ClickFrame { target, geometry, image } = frame;
        #[cfg(windows)]
        let original = image.clone();
        let text = tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let lines = screen_text(&image)?;
            Ok((lines, start.elapsed().as_millis()))
        });
        let controls = app.state::<crate::App>().turn_cfg.lock().unwrap().providers.get("systemone").map(|_| {
            let driver = self.driver.clone();
            let stop = self.stop.clone();
            tokio::spawn(async move { driver.click_controls(target, &stop).await })
        });
        ClickRead {
            #[cfg(windows)]
            image: original,
            target, geometry, text, controls,
        }
    }

    pub(crate) async fn input(&self, app: &tauri::AppHandle, key: &str, stop: &AtomicBool,
        desktop: &mut super::OmniDesktop<'_>, goal: &str, call: &mut crate::live::realtime::DirectCall) -> Result<String, String>
    {
        let target = desktop.target.ok_or("本轮没有绑定前台窗口，操作未发送")?;
        crate::live::wait_dispatch(app, key).await?;
        if !platform::is_foreground(target) { return Err("前台窗口已切换，操作未发送".into()); }
        let tool = if call.name == "press_key" && call.args["modifiers"].is_array() {
            "hotkey"
        } else { call.name };
        let mut args = json!({"delivery_mode":"foreground","steps":[{(tool):call.args}],"observe":false});
        let current;
        let obs = if call.args["x"].is_number() {
            // The executor's screenshot defines the click, independent of the watcher's preview.
            let frame = desktop.frame.ok_or("没有执行 Agent 的窗口截图，操作未发送")?;
            super::live_batch::from_pixels("run_steps", &mut args, frame.live_size());
            frame
        } else {
            current = super::Observation::window(target)?;
            &current
        };
        if let Some(click) = args["steps"][0]["click"].as_object_mut() {
            // A second action from the same response cannot reuse the first one's frame.
            let mut read = call.read.take();
            if read.is_none() && click.contains_key("name") && !target.is_desktop() {
                let frame = self.read_frame(target, Some(Instant::now()), move |_, image, _, geometry| {
                    Ok(ClickFrame { target, geometry, image })
                }).await;
                match frame {
                    Ok(frame) => read = Some(self.prepare_click(app, frame)),
                    Err(error) => Trace::run(Some(key)).record("omni_ocr", json!({"captured":false}), || json!({"error":error})),
                }
            }
            let selected = self.driver.resolve_omni_click(app, key, obs, click, stop, goal, read).await?;
            if let actions::ClickTarget::Window(control) = &selected { call.control = control.clone(); }
            #[cfg(windows)]
            if let actions::ClickTarget::Taskbar(bar, button) = selected {
                crate::live::wait_dispatch(app, key).await?;
                super::ForegroundInput { target, stop }.check()?;
                let dispatch = Instant::now();
                let result = tokio::task::spawn_blocking(move || {
                    platform::ax_press(bar, &button, "invoke")
                        .map(|_| format!("已调用任务栏按钮「{}」", button.label))
                        .map_err(|err| err.tool_output().1)
                }).await.map_err(|e| e.to_string())?;
                Trace::run(Some(key)).event("omni_dispatch", json!({
                    "tool":"click","scope":"taskbar","duration_ms":dispatch.elapsed().as_millis(),"ok":result.is_ok()
                }));
                return result;
            }
            #[cfg(not(windows))]
            let _ = selected;
        }
        let dispatch = Instant::now();
        let outcome = self.driver.run_guarded_steps(obs, &args, app, stop, Some((key, target)), None).await?;
        Trace::run(Some(key)).event("omni_dispatch", json!({
            "tool":call.name,"duration_ms":dispatch.elapsed().as_millis(),"ok":outcome.ok
        }));
        if outcome.ok && call.name == "scroll" { crate::live::scrolled(app, key, target); }
        if outcome.ok { Ok(outcome.text) } else { Err(outcome.text) }
    }

    pub(crate) async fn next_frame(&self, target: WindowTarget, after: Instant)
        -> Result<(String, ClickFrame), String>
    {
        self.pulse(false);
        self.read_frame(target, Some(after), move |_, image, _, geometry| {
            let preview = Self::preview(&image)?;
            Ok((preview, ClickFrame { target, geometry, image }))
        }).await
    }

    fn preview(image: &DynamicImage) -> Result<String, String> {
        let edge = OMNI_EDGE;
        // Omni rejects very thin frames (e.g. 768×23). Pad to 32 px at preview scale.
        let (w, h) = (image.width(), image.height());
        let min = (w.max(h).max(edge) * 32).div_ceil(edge);
        let jpeg = if w.min(h) < min {
            let mut padded = image::RgbaImage::new(w.max(min), h.max(min));
            padded.copy_from(&image.to_rgba8(), 0, 0).map_err(|e| e.to_string())?;
            encode(&padded.into(), edge)
        } else {
            encode(image, edge)
        }.ok_or_else(|| format!("千问画面 JPEG 编码失败，原图 {w}×{h}"))?;
        // Omni accepts up to 256 KiB after Base64 encoding, without a data URL prefix.
        if jpeg.len() > 192 * 1024 {
            return Err(format!("千问画面超过大小限制，原图 {w}×{h}，JPEG {} 字节，Base64 {} 字节，上限 262144 字节",
                jpeg.len(), jpeg.len().div_ceil(3) * 4));
        }
        Ok(STANDARD.encode(jpeg))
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
        json!({"samples":data.samples,"errors":data.errors,"preview_skips":data.preview_skips,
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
        let (mut obs, source) = self.read_frame(target, Some(since), move |at, image, source, geometry| {
            let bytes = encode(&image, FRAME_EDGE).ok_or("截图编码失败")?;
            let mut obs = Observation::at(target, geometry);
            obs.set_live_frame(url(&bytes), at, image);
            Ok((obs, source))
        }).await?;
        obs.app_name = name.to_owned();
        obs.window_title = platform::browser_caption(target).unwrap_or_default();
        trace.event("foreground_frame", json!({"tool":"observe","source":source,
            "age_ms":obs.capture.received.map(|at|at.elapsed().as_millis()),"duration_ms":start.elapsed().as_millis()}));
        Ok(obs)
    }

    // Keep the original pixels with the preview selected for this observation.
    pub(super) async fn frame(&self, w: WindowTarget, not_before: Option<Instant>)
        -> Result<(String, Instant, &'static str, Arc<DynamicImage>), String>
    {
        self.read_frame(w, not_before, |at, image, source, _| {
            let bytes = encode(&image, FRAME_EDGE).ok_or("截图编码失败")?;
            Ok((url(&bytes), at, source, image))
        }).await
    }

    async fn read_frame<T: Send + 'static>(&self, w: WindowTarget, not_before: Option<Instant>,
        encode: impl FnOnce(Instant, Arc<DynamicImage>, &'static str, WindowGeometry) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String>
    {
        let geometry = platform::window_geometry(w)?;
        if w.is_desktop() || !platform::is_foreground(w) {
            return Err("窗口或画面已变".into());
        }
        let cached = self.data.lock().unwrap().latest(w, geometry, Instant::now())
            .filter(|(at, _)| not_before.is_none_or(|min| *at >= min));
        let frame = tokio::task::spawn_blocking(move || {
            let (at, image, source) = if let Some((at, image)) = cached {
                (at, image, "sample")
            } else {
                let at = Instant::now();
                #[cfg(windows)]
                let image = crate::context::foreground_bgra(w.id, w.pid)?;
                #[cfg(target_os = "macos")]
                let image = crate::context::macos::window_image_by_id(w.id as u32).ok_or("截不到这个窗口")?;
                (at, Arc::new(image), "capture")
            };
            encode(at, image, source, geometry)
        }).await.map_err(|e| e.to_string())??;
        if !platform::is_foreground(w) || platform::window_geometry(w)? != geometry {
            return Err("窗口或画面已变".into());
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

fn encode(img: &DynamicImage, edge: u32) -> Option<Vec<u8>> {
    #[cfg(windows)]
    if let Some(pixels) = img.as_rgba8()
        && let Ok(bytes) = encode_bgra(pixels, edge)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }
    let view = if img.width().max(img.height()) > edge {
        img.thumbnail(edge, edge)
    } else {
        img.clone()
    };
    #[cfg(windows)]
    let mut view = view;
    #[cfg(windows)]
    for p in view.as_mut_rgba8()?.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    crate::context::screen::to_jpeg(&view)
}

// The desktop capture already delivers BGRA. Scale and compress those bytes directly instead
// of walking every pixel in the unoptimized application crate. No driver
// screenshot or image from another source passes through this path.
#[cfg(windows)]
pub(super) fn encode_bgra(pixels: &image::RgbaImage, edge: u32) -> windows::core::Result<Vec<u8>> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat};
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    // windows-core keeps the MTA alive for its cached WinRT factories. Tearing
    // it down per image invalidates DataReader's factory on the next encode.
    let (w,h) = pixels.dimensions();
    let stream = InMemoryRandomAccessStream::new()?;
    let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId()?, &stream)?.get()?;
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
        let Some(bytes) = encode(&self.image, 1440) else { return };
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

fn sample(session: u64, data: &Mutex<Timeline>, stop: &AtomicBool,
    previews: std::sync::mpsc::SyncSender<Preview>) {
    let trace = Trace::session(session);
    let mut bound = None;
    let mut active = Instant::now() + Duration::from_secs(2);
    let mut work = Duration::ZERO;
    let started = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let target = platform::foreground_window()
            .filter(|w| !w.is_desktop() && w.pid != i64::from(std::process::id()))
            .and_then(|w| platform::window_geometry(w).ok().map(|g| (w, g)));
        if bound != target {
            bound = target;
            let mut state = data.lock().unwrap();
            state.current = None;
            #[cfg(windows)]
            state.set_desktop(None);
            active = now + Duration::from_secs(2);
        }
        let mut failed = false;
        if let Some((w, g)) = target {
            #[cfg(windows)]
            let frame = crate::context::foreground_bgra(w.id, w.pid);
            #[cfg(target_os = "macos")]
            let frame = crate::context::macos::window_image_by_id(w.id as u32)
                .ok_or("capture unavailable");
            match frame {
                Ok(img)
                    if platform::is_foreground(w)
                        && platform::window_geometry(w).ok() == Some(g)
                        && !stop.load(Ordering::Acquire)
                        && u64::from(img.width()) * u64::from(img.height()) <= 12_000_000 =>
                {
                    let img = Arc::new(img);
                    let mut state = data.lock().unwrap();
                    state.samples += 1;
                    state.current = Some((w, g, now, img.clone()));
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
                            json!({"error":error,"count":state.errors}),
                        );
                    }
                    failed = true;
                }
                _ => {}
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
        frame.set_live_frame("preview".into(), Instant::now(), Arc::new(DynamicImage::new_rgba8(920, 640)));
        Ok(frame)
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
    async fn document_read_leaves_slow_controls_for_the_caller_that_needs_them() {
        let (send, recv) = tokio::sync::oneshot::channel();
        let mut pending = Some(ControlRead { snapshot: 7, task: tokio::spawn(async move { recv.await.unwrap() }) });
        assert!(ControlRead::take(&mut pending, false).is_none());
        let read = ControlRead::take(&mut pending, true).unwrap();
        assert!(pending.is_none());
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
        v.data.lock().unwrap().desktop = None;
        assert_eq!(context(shell), json!({"操作系统":"windows"}));
    }

    #[test]
    fn speech_preview_uses_only_the_requested_window_and_keeps_the_original() {
        let v = Vision { data: Default::default(), stop: Default::default(), worker: None, driver: Default::default() };
        let w = WindowTarget { pid: 8, id: 9 };
        let g = WindowGeometry { rect: (0.,0.,3200.,50.), scale: 1. };
        let pixels = image::RgbaImage::from_pixel(3200, 50, image::Rgba([255; 4]));
        let source = Arc::new(DynamicImage::ImageRgba8(pixels));
        assert_eq!(v.speech_frame(w).err().as_deref(), Some("没有当前采样画面"));
        v.data.lock().unwrap().current = Some((w,g,Instant::now(),source.clone()));
        assert!(v.speech_frame(WindowTarget { id: 10, ..w }).err().unwrap().contains("采样窗口与前台不同"));
        let (frame, original) = v.speech_frame(w).unwrap();
        assert!(Arc::ptr_eq(&source, &original.image));
        assert_eq!(original.dimensions(), json!({"source_px":[3200,50],"preview_px":[1024,32]}));
        assert!(frame.len() <= 256 * 1024);
        let jpg = image::load_from_memory(&STANDARD.decode(frame).unwrap()).unwrap().to_luma8();
        assert_eq!(jpg.dimensions(), (1024, 32));
        assert!(jpg.get_pixel(512, 8)[0] > 240 && jpg.get_pixel(512, 24)[0] < 15);
        assert_eq!((source.width(),source.height()), (3200,50));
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
