//! Local visual timeline for an open Live session. A preview is never a
//! driver capture, a snapshot ID, or evidence that an edit succeeded.
use super::{WindowGeometry, WindowTarget, actions, platform};
use crate::live::trace::Trace;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, GenericImageView};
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

#[derive(Clone)]
struct Key {
    window: WindowTarget,
    at: Instant,
    changed: bool,
    preview: Arc<String>,
}

#[derive(Default)]
struct Timeline {
    current: Option<(WindowTarget, WindowGeometry, Instant, Arc<DynamicImage>)>,
    // A completed encode can be newer than the frame a slow caller is encoding.
    ready: Option<(WindowTarget, WindowGeometry, Instant, Arc<String>)>,
    scenes: VecDeque<Scene>,
    keys: VecDeque<Key>,
    input: Vec<Key>,
    anchor: Option<Instant>,
    active_until: Option<Instant>,
    samples: usize,
    preview_ms: Option<u128>,
    preview_skips: usize,
    changes: usize,
    errors: usize,
}

impl Timeline {
    fn latest(&self, w: WindowTarget, g: WindowGeometry, now: Instant) -> Option<(Instant, Arc<String>)> {
        let (target, geometry, at, image) = self.ready.as_ref()?;
        if *target != w || *geometry != g || now.saturating_duration_since(*at) > FRESH {
            return None;
        }
        // A menu can open while the previous JPEG is still being encoded.
        if let Some(last) = self.scenes.back().filter(|s| s.at > *at) {
            let encoded = self.scenes.iter().rev().find(|s| s.at == *at)?;
            if changed(&encoded.grid, &last.grid) { return None; }
        }
        Some((*at, image.clone()))
    }

    fn trim(&mut self, now: Instant) {
        while self.scenes.len() > 60 || self.scenes.front().is_some_and(|s| now.saturating_duration_since(s.at) > HISTORY) {
            self.scenes.pop_front();
        }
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
    pub(crate) fn start(session: u64) -> Self {
        let data = Arc::<Mutex<Timeline>>::default();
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
            changed: false,
            preview: Arc::new(image.to_string()),
        });
        data.trim(at);
    }

    // A visual epoch is only a freshness veto. Driver IDs and native
    // document bindings always come from real driver and document reads.
    pub(super) fn epoch(&self, target: WindowTarget) -> Option<(usize, usize, Instant)> {
        let data = self.data.lock().unwrap();
        let (w, _, at, _) = data.current.as_ref()?;
        (*w == target && at.elapsed() <= FRESH).then_some((data.changes, data.errors, *at))
    }

    pub(super) fn status(&self, target: Option<WindowTarget>) -> Value {
        let data = self.data.lock().unwrap();
        json!({"samples":data.samples,"changes":data.changes,"errors":data.errors,"preview_skips":data.preview_skips,
            "preview_ms":data.preview_ms,
            "ready_age_ms":data.ready.as_ref().filter(|(w,..)| Some(*w)==target).map(|(_,_,t,_)|t.elapsed().as_millis()),
            "input_keys":data.input.iter().filter(|k| Some(k.window)==target).count(),
            "age_ms":data.current.as_ref().filter(|(w,..)| Some(*w)==target).map(|(_,_,t,_)|t.elapsed().as_millis())})
    }

    // Keep the baseline across a long model call even when history rolls off.
    pub(super) fn watch(&self, obs: &super::Observation, view: Option<Instant>) -> Watch {
        // Keep the sampler above the freshness rate for this decision.
        // Once it outlives HISTORY, Watch also checks settled transitions.
        self.data.lock().unwrap().active_until = Some(Instant::now() + HISTORY);
        if let Some(worker) = &self.worker { worker.unpark(); }
        let since = view.or(obs.capture.received).unwrap_or_else(Instant::now);
        Watch::new(obs.target, obs.geometry, since, self.data.clone())
    }

    pub(super) fn preview(&self, obs: &super::Observation, since: Instant) -> Option<(Instant, Arc<String>)> {
        let latest = self.data.lock().unwrap().latest(obs.target, obs.geometry, Instant::now())?;
        (latest.0 > since && platform::is_foreground(obs.target)
            && platform::window_geometry(obs.target).ok() == Some(obs.geometry)).then_some(latest)
    }

    pub(super) fn activity(&self, target: WindowTarget) -> String {
        let data = self.data.lock().unwrap();
        let changes = data.keys.iter()
            .filter(|k| k.window == target && k.changed && k.at.elapsed() <= HISTORY).count();
        if changes == 0 { return String::new(); }
        format!("近 {} 秒此窗口采到 {changes} 次画面变化（可能含动画）。", HISTORY.as_secs())
    }

    pub(super) async fn read(
        &self,
        w: WindowTarget,
        ms: Option<u64>,
        not_before: Option<Instant>,
    ) -> Result<(String, String, Instant, &'static str), String> {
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
                key.at, "history",
            ));
        }
        let geometry = platform::window_geometry(w)?;
        if w.is_desktop() || !platform::is_foreground(w) {
            return Err("窗口或画面已变，请 observe".into());
        }
        let usable = |at: Instant| not_before.is_none_or(|min| at >= min);
        if let Some((at, image)) = self.data.lock().unwrap().latest(w, geometry, Instant::now())
            && usable(at) {
            return Ok(("当前窗口画面，来自本地采样。".into(), image.as_ref().clone(), at, "preview"));
        }
        // The idle sampling interval can exceed FRESH. On a cache miss,
        // read this same window once without replacing driver control IDs.
        let cached = self.data.lock().unwrap().current.clone()
            .filter(|(target, g, at, _)| *target == w && *g == geometry && usable(*at) && at.elapsed() <= FRESH);
        let capture = tokio::task::spawn_blocking(move || {
            if let Some((_, _, at, image)) = cached
                && let Some(bytes) = encode(&image, 1600)
                && at.elapsed() <= FRESH
            {
                return Some((at, url(&bytes), "sample"));
            }
            if !platform::is_foreground(w) || platform::window_geometry(w).ok() != Some(geometry) {
                return None;
            }
            let at = Instant::now();
            #[cfg(windows)]
            let image = url(&encode(&crate::context::foreground_bgra(w.id, w.pid).ok()?, 1600)?);
            #[cfg(target_os = "macos")]
            let image = url(&encode(&crate::context::macos::window_image_by_id(w.id as u32)?, 1600)?);
            Some((at, image, "capture"))
        })
            .await
            .map_err(|e| e.to_string())?;
        if !platform::is_foreground(w)
            || platform::window_geometry(w)? != geometry
        {
            return Err("窗口或画面已变，请 observe".into());
        }
        let (at, image, source) = capture.filter(|(at, ..)| at.elapsed() <= FRESH)
            .or_else(|| self.data.lock().unwrap().latest(w, geometry, Instant::now())
                .map(|(at, data)| (at, data.as_ref().clone(), "preview")))
            .filter(|(at,..)| usable(*at)).ok_or("未能取得足够新的窗口画面")?;
        Ok((
            "调用时的窗口画面，仅供阅读。".into(),
            image,
            at, source,
        ))
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"function","function":{"name":"recent_view",
        "description":"查看当前窗口的本地实时画面。若用户提到刚才，传 before_input_ms 回看输入前 5 秒内该窗口的关键帧，0 表示输入前最后一张。仅供阅读，操作定位用 observe。",
        "parameters":{"type":"object","properties":{"before_input_ms":{"type":"integer","minimum":0,"maximum":5000}}}}})
}

fn url(bytes: &[u8]) -> String {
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
fn encode_bgra(pixels: &image::RgbaImage, edge: u32) -> windows::core::Result<Vec<u8>> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat};
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) { unsafe { RoUninitialize() }; }
    }
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
    let _apartment = Apartment;
    let (w,h) = pixels.dimensions();
    let stream = InMemoryRandomAccessStream::new()?;
    let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId()?, &stream)?.get()?;
    encoder.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore,
        w, h, 96., 96., pixels.as_raw())?;
    let longest = w.max(h);
    if longest > edge {
        let transform = encoder.BitmapTransform()?;
        let scaled = |n: u32| ((n * edge + longest / 2) / longest).max(1);
        transform.SetScaledWidth(scaled(w))?;
        transform.SetScaledHeight(scaled(h))?;
    }
    encoder.FlushAsync()?.get()?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    let size = stream.Size()? as u32;
    reader.LoadAsync(size)?.get()?;
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

fn signature(img: &DynamicImage) -> Vec<[u8; 4]> {
    let mut grid = Vec::with_capacity(96 * 54);
    for y in 0..54 {
        for x in 0..96 {
            grid.push(
                img.get_pixel(
                    img.width() * (2 * x + 1) / 192,
                    img.height() * (2 * y + 1) / 108,
                )
                .0,
            );
        }
    }
    grid
}

fn changed(a: &[[u8; 4]], b: &[[u8; 4]]) -> bool {
    a.len() != b.len()
        || a.iter()
            .zip(b)
            .filter(|(a, b)| (0..3).any(|i| a[i].abs_diff(b[i]) > 24))
            .take(9)
            .count()
            >= 9
}

#[path = "live_watch.rs"]
mod watch;
use watch::Scene;
pub(in crate::computer) use watch::Watch;

struct Preview {
    window: WindowTarget,
    geometry: WindowGeometry,
    at: Instant,
    changed: bool,
    image: Arc<DynamicImage>,
}

impl Preview {
    fn publish(self, data: &Mutex<Timeline>) {
        if self.at.elapsed() > HISTORY { return; }
        let Some(bytes) = encode(&self.image, 1440) else { return };
        let key = Key {
            window: self.window,
            at: self.at,
            changed: self.changed,
            preview: Arc::new(url(&bytes)),
        };
        let mut state = data.lock().unwrap();
        state.preview_ms = Some(key.at.elapsed().as_millis());
        if key.at.elapsed() <= FRESH && state.current.as_ref().is_some_and(|(w,g,at,_)|
            *w == self.window && *g == self.geometry && *at >= self.at)
        {
            state.ready = Some((self.window, self.geometry, self.at, key.preview.clone()));
        }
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
    let mut grid = Vec::new();
    let mut last_key = None;
    let mut active = Instant::now() + Duration::from_secs(2);
    let mut work = Duration::ZERO;
    let started = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let target = platform::foreground_window()
            .filter(|w| !w.is_desktop() && w.pid != i64::from(std::process::id()))
            .and_then(|w| platform::window_geometry(w).ok().map(|g| (w, g)));
        if bound != target {
            grid.clear();
            bound = target;
            let mut state = data.lock().unwrap();
            state.current = None;
            state.ready = None;
            state.scenes.clear();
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
                    let captured = now;
                    let next = signature(&img);
                    let delta = changed(&grid, &next);
                    let changed_in_window = delta && !grid.is_empty();
                    if delta {
                        active = now + Duration::from_secs(2);
                    }
                    let save_key = (delta
                        && (grid.is_empty()
                            || last_key.is_none_or(|t| {
                                now.duration_since(t) >= Duration::from_millis(200)
                            })))
                        || last_key.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
                    // The input loop consumes a small signature. Publish it before
                    // encoding the history JPEG, which can take longer than a key burst.
                    let img = Arc::new(img);
                    {
                        let mut state = data.lock().unwrap();
                        state.samples += 1;
                        // An epoch cannot report the old counter alongside a new frame.
                        state.changes += usize::from(delta && save_key);
                        state.current = Some((w, g, captured, img.clone()));
                        if state.scenes.back().is_none_or(|s| s.at < captured) {
                            state.scenes.push_back(Scene { window: w, geometry: g, at: captured, grid: Arc::new(next.clone()) });
                        }
                        state.trim(now);
                    }
                    if save_key {
                        grid = next;
                        last_key = Some(now);
                        let frame = Preview { window: w, geometry: g, at: captured, changed: changed_in_window, image: img };
                        if previews.try_send(frame).is_err() {
                            data.lock().unwrap().preview_skips += 1;
                        }
                    }
                }
                Err(error) => {
                    let mut state = data.lock().unwrap();
                    state.errors += 1;
                    state.current = None;
                    state.ready = None;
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
        json!({"samples":state.samples,"changes":state.changes,"errors":state.errors,
        "busy_ms":work.as_millis(),"elapsed_ms":started.elapsed().as_millis()}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn native_preview_scales_bgra_without_swapping_red_and_blue() {
        let bgra = image::RgbaImage::from_pixel(640,360,image::Rgba([10,20,230,255]));
        let bytes = encode_bgra(&bgra,320).unwrap();
        let view = image::load_from_memory(&bytes).unwrap();
        assert_eq!(view.dimensions(), (320,180));
        let p = view.get_pixel(30,30);
        assert!(p[0] > 210 && p[2] < 30);
    }

    #[test]
    fn ready_preview_is_bound_to_the_window_geometry_and_age() {
        let now = Instant::now();
        let w = WindowTarget { pid: 1, id: 2 };
        let g = WindowGeometry { rect:(0.,0.,900.,600.),scale:1. };
        let state = Timeline { ready:Some((w,g,now,Arc::new("frame".into()))), ..Default::default() };
        assert!(state.latest(w,g,now).is_some());
        assert!(state.latest(w,g,now + FRESH * 2).is_none());
        assert!(state.latest(WindowTarget {id:3,..w},g,now).is_none());
        assert!(state.latest(w,WindowGeometry {scale:2.,..g},now).is_none());
    }
    #[test]
    fn a_changed_scene_invalidates_an_inflight_preview() {
        let at = Instant::now();
        let later = at + Duration::from_millis(100);
        let window = WindowTarget { pid: 3, id: 42 };
        let geometry = WindowGeometry { rect:(0.,0.,900.,600.), scale:1. };
        let mut state = Timeline { ready:Some((window,geometry,at,Arc::new("old".into()))), ..Default::default() };
        let scene = |at, color| Scene { window, geometry, at, grid:Arc::new(vec![[color;4]; 100]) };
        state.scenes.extend([scene(at, 0), scene(later, 0)]);
        assert!(state.latest(window,geometry,later).is_some());
        state.scenes.push_back(scene(later, 255));
        assert!(state.latest(window,geometry,later).is_none());
    }

    #[test]
    fn delayed_preview_cannot_replace_newer_readback() {
        let data = Mutex::new(Timeline::default());
        let now = Instant::now();
        let image = Arc::new(DynamicImage::new_rgba8(32, 32));
        let window = WindowTarget { pid: 3, id: 42 };
        for age in [50,100,40] {
            Preview { window, geometry: WindowGeometry {rect:(0.,0.,32.,32.),scale:1.},
                at: now - Duration::from_millis(age), changed: true, image: image.clone() }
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
                changed: false,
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
    #[test]
    fn single_pixel_noise_is_not_a_scene_change() {
        let a = [[0u8; 4]; 32];
        let mut b = a;
        b[0][0] = 255;
        assert!(!changed(&a, &b));
        b[1..10].fill([60; 4]);
        assert!(changed(&a, &b));
    }
}
