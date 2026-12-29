//! Read-only local and SystemOne matching for a Live named click.
//! Only the winning original proposal is returned to the input dispatcher.
use super::*;
use crate::computer::live_vision;
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use std::time::Instant;

type Params = serde_json::Map<String, Value>;
type Trace<'a> = crate::live::trace::Trace<'a>;

// Center, width and height, all in 0..1000 coordinates of the same window.
#[derive(Clone, Copy, Debug)]
struct Region {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Region {
    fn visual([x, y, w, h]: [f64; 4]) -> Self {
        Self { x: x * 1000., y: y * 1000., w: w * 1000., h: h * 1000. }
    }

    fn control((x, y, w, h): (i32, i32, i32, i32)) -> Self {
        Self { x: x as f64 + w as f64 / 2., y: y as f64 + h as f64 / 2., w: w as f64, h: h as f64 }
    }

    fn point(self, view: WindowGeometry) -> (f64, f64) {
        super::super::screen_point(view, self.x, self.y)
    }

    fn contains(self, other: Self) -> bool {
        (self.x - other.x).abs() * 2. < self.w && (self.y - other.y).abs() * 2. < self.h
    }

    fn coverage(self, other: Self) -> f64 {
        let axis =
            |x: f64, w: f64, y: f64, h: f64| ((x + w / 2.).min(y + h / 2.) - (x - w / 2.).max(y - h / 2.)).max(0.);
        let area = axis(self.x, self.w, other.x, other.w) * axis(self.y, self.h, other.y, other.h);
        area / (self.w * self.h).min(other.w * other.h)
    }

    fn crop(self, image: &image::DynamicImage) -> Option<String> {
        let (sx, sy) = (image.width() as f64 / 1000., image.height() as f64 / 1000.);
        let (x, y) = (((self.x - self.w / 2.) * sx) as u32, ((self.y - self.h / 2.) * sy) as u32);
        let (w, h) = ((self.w * sx).ceil() as u32, (self.h * sy).ceil() as u32);
        if x >= image.width() || y >= image.height() || w == 0 || h == 0 {
            return None;
        }
        // SystemOne rejects a JPEG with either dimension below 14 px.
        // Pad the crop without adding pixels from adjacent controls.
        const EDGE: u32 = 320;
        let mut tile = image.crop_imm(x, y, w.min(image.width() - x), h.min(image.height() - y));
        let (w, h) = (tile.width(), tile.height());
        let min = 14.max((w.max(h) * 14).div_ceil(EDGE));
        if w.min(h) < min {
            let mut canvas = image::DynamicImage::new_rgba8(w.max(min), h.max(min));
            image::imageops::replace(&mut canvas, &tile, 0, 0);
            tile = canvas;
        }
        live_vision::encode(&tile, EDGE).map(|v| live_vision::url(&v))
    }
}

pub(super) struct Pick {
    source: &'static str,
    region: Option<Region>,
    pub(super) params: Params,
    pub(super) target: ClickTarget,
}

impl Pick {
    fn label(&self) -> String {
        match &self.target {
            ClickTarget::Window(Some(c)) => {
                let role = c["role"].as_str().unwrap_or_default();
                let name = c["label"].as_str().unwrap_or_default();
                let detail = c["ocr_line"].as_str().unwrap_or_default();
                format!("{role}「{name}」 {detail}")
            }
            ClickTarget::Taskbar(_, button) => format!("任务栏按钮「{}」", button.label),
            _ => String::new(),
        }
    }

    fn evidence(&self) -> Value {
        json!({"来源":self.source, "候选":self.label(),
            "中心及宽高":self.region.map(|r|[r.x,r.y,r.w,r.h].map(f64::round)),
            "点击次数":self.params.get("count")})
    }
}

#[cfg(any(windows, test))]
fn unique_control<'a>(controls: &'a ClickControls, name: &str) -> Option<&'a UiElement> {
    let mut same = controls.window.as_ref().ok()?.elements.iter().filter(|e| e.label == name);
    let item = same.next()?;
    if same.next().is_some() || controls.taskbar.iter().any(|(_, b)| b.label == name) {
        return None;
    }
    Some(item)
}

#[cfg(any(windows, test))]
async fn local_pick(
    obs: &Observation,
    params: &Params,
    item: &UiElement,
    hits: &[live_ocr::Hit<'_>],
    matches: impl FnOnce(&str, (f64, f64), Option<(f64, f64)>) -> bool + Send + 'static,
) -> Result<Option<Pick>, String> {
    let Some(region) = item.frame.map(Region::control) else {
        return Ok(None);
    };
    // A substring (e.g. 保存 in 不保存) is not a second full label.
    let mut exact = hits.iter().filter(|h| h.matched && h.label == item.label);
    let text = exact.next().map(|h| Region::visual([h.x, h.y, h.width, h.height]).point(obs.geometry));
    if exact.next().is_some() {
        return Ok(None);
    }
    let point = region.point(obs.geometry);
    let name = item.label.clone();
    if !tokio::task::spawn_blocking(move || matches(&name, point, text)).await.map_err(|e| e.to_string())? {
        return Ok(None);
    }
    let mut params = params.clone();
    let control = control_click(obs, &mut params, item, None, true)?;
    Ok(Some(Pick { source: "control", region: Some(region), params, target: ClickTarget::Window(Some(control)) }))
}

pub(super) struct Query<'a> {
    pub overview: Option<String>,
    pub app: &'a crate::App,
    pub route: &'a crate::config::ProviderAccount,
    pub trace: Trace<'a>,
    pub obs: &'a Observation,
    pub goal: &'a str,
    pub name: &'a str,
    pub params: &'a Params,
}

impl Query<'_> {
    fn state(&self) -> Value {
        json!({"本次点击目标":self.params,"整个任务":self.goal,
            "坐标系":"原窗口归一化坐标，左上 (0,0)，右下 (1000,1000)"})
    }

    async fn choose(
        &self,
        source: &str,
        mut state: Value,
        groups: Vec<Value>,
    ) -> Result<Option<(String, usize)>, String> {
        if groups.is_empty() {
            return Ok(None);
        }
        if let Some(url) = &self.overview {
            let image = json!({"type":"image","image_url":url});
            if let Some(parts) = state.as_array_mut() {
                parts.push(image);
            } else {
                state = Value::Array(vec![json!({"type":"text","text":state}), image]);
            }
        }
        let size: usize = groups.iter().map(|v| v.as_object().unwrap().len() - 1).sum();
        let start = Instant::now();
        let answer = live_choice(self.app, self.route, self.trace, state, groups, Some(source)).await?;
        let id = click_answer(&answer)?;
        let count = self.params.get("count").unwrap_or(&answer["count"]);
        self.trace.event(
            "omni_match",
            json!({"source":source,"candidates":size,
            "duration_ms":start.elapsed().as_millis(),"choice":id,"count":count}),
        );
        if id == "none" {
            return Ok(None);
        }
        let count = match (count.as_u64(), count.as_str()) {
            (Some(n), _) => n as usize,
            (_, Some("单击")) => 1,
            (_, Some("双击")) => 2,
            _ => return Err("SystemOne 未返回点击次数".into()),
        };
        Ok(Some((id.into(), count)))
    }

    async fn read_controls(
        &self,
        driver: &Driver,
        stop: &AtomicBool,
        pending: Option<tokio::task::JoinHandle<Result<ClickControls, String>>>,
    ) -> Result<ClickControls, String> {
        let wait = Instant::now();
        let prefetched = pending.is_some();
        let controls = match pending {
            Some(job) => job.await.map_err(|e| e.to_string())??,
            None => driver.click_controls(self.obs.target, stop).await?,
        };
        self.trace.record("omni_controls",json!({"prefetched":prefetched,"wait_ms":wait.elapsed().as_millis(),
            "window_ms":controls.window_ms,"window_ok":controls.window.is_ok(),"taskbar_count":controls.taskbar.len()}),
            || json!({"error":controls.window.as_ref().err()}));
        if controls.window.as_ref().is_ok_and(|fresh| !self.obs.same_window(fresh)) {
            return Err("前台窗口或布局已变化，操作未发送".into());
        }
        Ok(controls)
    }

    async fn controls(&self, controls: ClickControls) -> Result<Option<Pick>, String> {
        let mut state = self.state();
        let elements = match &controls.window {
            Ok(fresh) => fresh.elements.as_slice(),
            Err(e) => {
                state["窗口控件读取错误"] = json!(e);
                &[]
            }
        };
        let groups = click_choices(elements, &[], self.obs.geometry, Some(&controls.taskbar));
        let Some((id, count)) = self.choose("control", state, groups).await? else { return Ok(None) };
        let mut params = self.params.clone();
        if let Some(n) = id.strip_prefix('t').and_then(|s| s.parse::<usize>().ok()) {
            return Ok(controls.taskbar.into_iter().find(|(_, b)| b.id == n).map(|(bar, b)| Pick {
                source: "control",
                region: None,
                params,
                target: ClickTarget::Taskbar(bar, b),
            }));
        }
        let number = id.parse().ok();
        let region = elements.iter().find(|e| Some(e.id) == number).and_then(|e| e.frame).map(Region::control);
        let control = selected_click(self.obs, &mut params, elements, &[], &id, Some(count), cfg!(windows))?;
        Ok(control.map(|c| Pick { source: "control", region, params, target: ClickTarget::Window(Some(c)) }))
    }

    async fn read_text(
        &self,
        job: &mut tokio::task::JoinHandle<Result<(Vec<crate::kit::ocr::Line>, u128), String>>,
    ) -> Result<Option<Vec<crate::kit::ocr::Line>>, String> {
        let wait = Instant::now();
        let (lines, ms) = match job.await.map_err(|e| e.to_string())? {
            Ok(v) => v,
            Err(error) => {
                self.trace.record("omni_ocr", json!({"ok":false}), || json!({"error":error}));
                return Ok(None);
            }
        };
        self.trace
            .event("omni_ocr", json!({"duration_ms":ms,"lines":lines.len(),"wait_ms":wait.elapsed().as_millis()}));
        Ok(Some(lines))
    }

    fn hits<'a>(&self, lines: &'a [crate::kit::ocr::Line]) -> Vec<live_ocr::Hit<'a>> {
        let hits = live_ocr::candidates(lines, self.name);
        self.trace.event("omni_text_match", json!({"matches":hits.iter().filter(|h|h.matched).count()}));
        hits
    }

    async fn ocr(&self, hits: &[live_ocr::Hit<'_>]) -> Result<Option<Pick>, String> {
        let groups = click_choices(&[], hits, self.obs.geometry, None);
        let Some((id, count)) = self.choose("ocr", self.state(), groups).await? else {
            return Ok(None);
        };
        let hit = id
            .strip_prefix("ocr")
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|i| hits.get(i))
            .ok_or("SystemOne 未返回有效文字编号")?;
        let mut params = self.params.clone();
        let control = text_click(self.obs, &mut params, hit, Some(count));
        let region = Region::visual([hit.x, hit.y, hit.width, hit.height]);
        Ok(Some(Pick { source: "ocr", region: Some(region), params, target: ClickTarget::Window(Some(control)) }))
    }

    #[cfg(windows)]
    async fn gallery(
        &self,
        job: tokio::task::JoinHandle<Result<Option<crate::computer::live_icons::Gallery>, String>>,
    ) -> Result<Option<Pick>, String> {
        let ready = job.is_finished();
        let wait = Instant::now();
        let result = job.await.map_err(|e| e.to_string())?;
        let wait_ms = wait.elapsed().as_millis();
        let sheet = result.as_ref().ok().and_then(Option::as_ref);
        self.trace.record(
            "omni_gallery",
            json!({"wait_ms":wait_ms,"ready":ready,"ok":result.is_ok(),
            "prepare_ms":sheet.map(|g|g.prepare_ms),"inference_ms":sheet.map(|g|g.inference_ms),
            "draw_ms":sheet.map(|g|g.draw_ms),
            "duration_ms":sheet.map(|g|g.duration_ms),"regions":sheet.map_or(0,|g|g.regions.len())}),
            || json!({"error":result.as_ref().err()}),
        );
        let Ok(Some(sheet)) = result else { return Ok(None) };
        let mut state = self.state();
        let mut groups = Vec::new();
        add_gallery(&mut state, &mut groups, sheet.image, &sheet.regions);
        let Some((id, count)) = self.choose("gallery", state, groups).await? else { return Ok(None) };
        let mut params = self.params.clone();
        let Some((control, index)) = gallery_click(self.obs, &mut params, &sheet.regions, &id, count) else {
            return Ok(None);
        };
        let region = Region::visual(sheet.regions[index]);
        Ok(Some(Pick {
            source: "gallery",
            region: Some(region),
            params,
            target: ClickTarget::Window(Some(control)),
        }))
    }

    async fn arbitrate(
        &self,
        mut picks: Vec<Pick>,
        sources: &[&str],
        image: &image::DynamicImage,
    ) -> Result<Option<Pick>, String> {
        let mut state = self.state();
        state["未提供落点的来源"] =
            json!(sources.iter().filter(|s| !picks.iter().any(|p| p.source == **s)).collect::<Vec<_>>());
        let mut options = json!({"none":"这些位置都不是本次指定的点击目标"});
        let mut regions = Vec::new();
        for (index, pick) in picks.iter().enumerate() {
            state["候选"][pick.source] = pick.evidence();
            options[pick.source] = json!(pick.label());
            if let Some(r) = pick.region {
                for other in &picks[..index] {
                    if let Some(s) = other.region {
                        regions.push(json!({"候选":[other.source,pick.source],"交集占较小框比例":s.coverage(r),
                            "各自中心在对方框内":[r.contains(s),s.contains(r)]}));
                    }
                }
            }
        }
        state["候选区域关系"] = json!(regions);
        let mut parts = vec![json!({"type":"text","text":state})];
        if let Some(url) = &self.overview {
            parts.push(json!({"type":"image","image_url":url}));
        }
        for pick in &picks {
            if let Some(tile) = pick.region.and_then(|region| region.crop(image)) {
                parts.push(json!({"type":"text","text":{"局部截图":pick.source}}));
                parts.push(json!({"type":"image","image_url":tile}));
            }
        }
        let prompt = format!(
            "本次要点击「{}」。结合窗口全图和各候选局部图，哪个候选的实际落点和点击次数与这个目标相符？",
            self.name
        );
        let question = ("target", prompt.as_str(), options);
        let answer = self.app.llm.system_choices(self.route, self.trace, &[question], Value::Array(parts)).await?;
        let id = answer["target"].as_str().ok_or("SystemOne 未返回仲裁结果")?;
        if id == "none" {
            return Ok(None);
        }
        let index = picks.iter().position(|p| p.source == id).ok_or("SystemOne 返回了未知候选")?;
        Ok(Some(picks.swap_remove(index)))
    }

    pub(super) async fn resolve(
        mut self,
        driver: &Driver,
        stop: &AtomicBool,
        read: Option<ClickRead>,
    ) -> Result<Option<Pick>, String> {
        let Some(read) = read else {
            let controls = self.read_controls(driver, stop, None).await?;
            return self.controls(controls).await;
        };
        let start = Instant::now();
        let mut text = read.text;
        #[cfg(windows)]
        let controls = self.read_controls(driver, stop, read.controls).await?;
        #[cfg(windows)]
        let lines;
        #[cfg(windows)]
        let cached = if let Some(item) = unique_control(&controls, self.name) {
            lines = self.read_text(&mut text).await?;
            let hits = lines.as_deref().map(|l| self.hits(l));
            if let Some(hits) = &hits {
                let check = Instant::now();
                let pick = local_pick(self.obs, self.params, item, hits, platform::named_click_matches).await?;
                self.trace.event(
                    "omni_local_match",
                    json!({"matched":pick.is_some(),
                    "duration_us":check.elapsed().as_micros(),"elapsed_ms":start.elapsed().as_millis()}),
                );
                if pick.is_some() {
                    return Ok(pick);
                }
            }
            Some(hits.unwrap_or_default())
        } else {
            None
        };

        // A miss reuses both reads. With no unique control, OCR can finish
        // while the other model requests are running.
        self.overview = live_vision::encode(&read.image, 640).map(|bytes| live_vision::url(&bytes));
        let pending = FuturesUnordered::new();
        pending.push(
            async {
                #[cfg(not(windows))]
                let controls = self.read_controls(driver, stop, read.controls).await?;
                self.controls(controls).await
            }
            .boxed(),
        );
        pending.push(
            async {
                #[cfg(windows)]
                if let Some(hits) = cached {
                    return self.ocr(&hits).await;
                }
                let Some(lines) = self.read_text(&mut text).await? else {
                    return Ok(None);
                };
                self.ocr(&self.hits(&lines)).await
            }
            .boxed(),
        );
        #[cfg(windows)]
        if let Some(gallery) = read.gallery {
            pending.push(self.gallery(gallery).boxed());
        }
        let sources = &["control", "ocr", "gallery"][..pending.len()];
        let mut picks = Vec::new();
        if let Some(winner) = consensus(pending, &mut picks, self.obs.geometry, self.trace, start).await? {
            return Ok(Some(winner));
        }
        if picks.is_empty() {
            return Ok(None);
        }
        let t = Instant::now();
        let winner = self.arbitrate(picks, sources, &read.image).await?;
        self.trace.event(
            "omni_arbitration",
            json!({"selected":winner.as_ref().map(|p|p.source),
            "duration_ms":t.elapsed().as_millis(),"elapsed_ms":start.elapsed().as_millis()}),
        );
        Ok(winner)
    }
}

// On agreement, dropping the remaining read-only futures cancels outstanding
// model requests. A missing point is not a vote against a visible target.
async fn consensus(
    mut pending: FuturesUnordered<impl std::future::Future<Output = Result<Option<Pick>, String>>>,
    picks: &mut Vec<Pick>,
    view: WindowGeometry,
    trace: Trace<'_>,
    start: Instant,
) -> Result<Option<Pick>, String> {
    let mut compare = std::time::Duration::ZERO;
    while let Some(result) = pending.next().await {
        let Some(pick) = result? else { continue };
        trace.record(
            "omni_proposal",
            json!({"source":pick.source,"elapsed_ms":start.elapsed().as_millis()}),
            || pick.evidence(),
        );
        for prior in picks.iter() {
            let t = Instant::now();
            let same = agrees(prior, &pick, view).await;
            compare += t.elapsed();
            if same {
                trace.event(
                    "omni_consensus",
                    json!({"sources":[prior.source,pick.source],
                    "pending":pending.len(), "compare_us":compare.as_micros(),
                    "elapsed_ms":start.elapsed().as_millis(),"selected":pick.source}),
                );
                return Ok(Some(pick));
            }
        }
        picks.push(pick);
    }
    trace.event("omni_comparison", json!({"proposals":picks.len(),"compare_us":compare.as_micros()}));
    Ok(None)
}

async fn agrees(a: &Pick, b: &Pick, view: WindowGeometry) -> bool {
    if a.params.get("count") != b.params.get("count") {
        return false;
    }
    let (Some(a), Some(b)) = (a.region, b.region) else { return false };
    let (a, b) = (a.point(view), b.point(view));
    if a == b {
        return true;
    }
    tokio::task::spawn_blocking(move || platform::same_click(a, b)).await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: WindowGeometry = WindowGeometry { rect: (25., 65., 1000., 800.), scale: 1. };

    fn window() -> Observation {
        let mut obs = super::super::tests::sample_observation(WindowTarget { id: 17, pid: 2 });
        obs.elements[0].label = "保存".into();
        obs.elements[0].frame = Some((100, 200, 101, 51));
        obs.geometry = VIEW;
        obs
    }

    #[test]
    fn local_needs_one_full_window_name_including_taskbar_conflicts() {
        let mut controls = ClickControls { window: Ok(window()), window_ms: 0, taskbar: vec![] };
        assert!(unique_control(&controls, "存").is_none());
        let button = unique_control(&controls, "保存").unwrap().clone();
        controls.taskbar.push((WindowTarget { id: 18, pid: 3 }, button.clone()));
        assert!(unique_control(&controls, "保存").is_none());
        controls.taskbar.clear();
        controls.window.as_mut().unwrap().elements.push(button);
        assert!(unique_control(&controls, "保存").is_none());
        controls.window.as_mut().unwrap().elements.clear();
        assert!(unique_control(&controls, "保存").is_none());
        controls.window = Err("unavailable".into());
        assert!(unique_control(&controls, "保存").is_none());
    }

    fn line(text: &str) -> crate::kit::ocr::Line {
        crate::kit::ocr::Line { text: text.into(), x: 0., y: 0., w: 0.25, h: 0.5, spans: vec![] }
    }

    #[tokio::test]
    async fn local_control_alone_checks_the_owner_and_keeps_the_original_click() {
        let obs = window();
        let args = json!({"name":"保存","count":2,"hold_ms":150});
        let lines = [line("不保存")];
        let hits = live_ocr::candidates(&lines, "保存");
        let pick = local_pick(&obs, args.as_object().unwrap(), &obs.elements[0], &hits, |name, point, text| {
            assert_eq!(name, "保存");
            assert_eq!(point, (175.5, 245.4));
            assert!(text.is_none());
            true
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(json!(pick.params), json!({"count":2,"hold_ms":150,"x":150.5,"y":225.5}));
        let ClickTarget::Window(Some(c)) = pick.target else { panic!() };
        assert_eq!(c["label"], "保存");
        assert_eq!(c["frame"], json!([100, 200, 101, 51]));
    }

    #[tokio::test]
    async fn local_requires_a_verified_owner_and_unambiguous_ocr() {
        let mut obs = window();
        let args = json!({"name":"保存","button":"right"});
        let params = args.as_object().unwrap();
        let lines = [line("保存"), line("保存")];
        let single = live_ocr::candidates(&lines[..1], "保存");
        let both = live_ocr::candidates(&lines, "保存");
        let item = &obs.elements[0];
        let pick =
            local_pick(&obs, params, item, &single, |_, _, text| text == Some((150., 265.))).await.unwrap().unwrap();
        assert_eq!(json!(pick.params), json!({"button":"right","x":150.5,"y":225.5}));
        for hits in [&single[..], &[]] {
            assert!(local_pick(&obs, params, item, hits, |_, _, _| false).await.unwrap().is_none());
        }
        assert!(local_pick(&obs, params, item, &both, |_, _, _| panic!()).await.unwrap().is_none());
        obs.elements[0].frame = None;
        assert!(local_pick(&obs, params, &obs.elements[0], &[], |_, _, _| panic!()).await.unwrap().is_none());
    }

    fn pick(source: &'static str, count: i32) -> Pick {
        Pick {
            source,
            region: Some(Region::control((351, 486, 80, 30))),
            params: json!({"count":count,"x":391.,"y":501.,"hold_ms":140}).as_object().unwrap().clone(),
            target: ClickTarget::Window(None),
        }
    }

    #[tokio::test]
    async fn two_points_cancel_the_unfinished_request_and_keep_the_original_click() {
        let pending = FuturesUnordered::new();
        let (send, wait) = tokio::sync::oneshot::channel::<()>();
        pending.push(
            async move {
                let _ = wait.await;
                Ok(None)
            }
            .boxed(),
        );
        pending.push(async { Ok(Some(pick("control", 1))) }.boxed());
        pending.push(async { Ok(Some(pick("gallery", 1))) }.boxed());
        let mut rest = Vec::new();
        let answer = consensus(pending, &mut rest, VIEW, Trace::default(), Instant::now()).await.unwrap().unwrap();
        assert!(send.is_closed());
        assert_eq!(answer.params, pick("original", 1).params);
    }

    #[tokio::test]
    async fn a_missing_match_and_different_counts_do_not_cast_a_second_vote() {
        let pending = FuturesUnordered::new();
        for choice in [None, Some(pick("control", 1)), Some(pick("ocr", 2))] {
            pending.push(std::future::ready(Ok(choice)));
        }
        let mut rest = Vec::new();
        assert!(consensus(pending, &mut rest, VIEW, Trace::default(), Instant::now()).await.unwrap().is_none());
        assert_eq!(rest.len(), 2);
    }

    #[test]
    fn arbitration_crops_keep_the_minimum_jpeg_size_after_scaling() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let image = image::DynamicImage::new_rgba8(1000, 1000);
        for (w, h, size) in [(13, 25, (14, 25)), (640, 10, (320, 14)), (28, 31, (28, 31))] {
            let url = Region::control((0, 0, w, h)).crop(&image).unwrap();
            let jpeg = STANDARD.decode(url.split_once(',').unwrap().1).unwrap();
            let tile = image::load_from_memory(&jpeg).unwrap();
            assert_eq!((tile.width(), tile.height()), size);
        }
    }

    #[test]
    fn intersection_depends_on_each_target_extent_not_distance() {
        let button = Region::control((351, 486, 80, 30));
        let text = Region::visual([0.358, 0.501, 0.012, 0.014]);
        let neighbor = Region::control((340, 486, 10, 30));
        assert!(button.contains(text) && !text.contains(button));
        assert_eq!(button.coverage(text), 1.);
        assert_eq!(neighbor.coverage(text), 0.);
        assert_eq!(button.point(VIEW), (416., 465.8));
        assert!(!button.contains(Region { x: 431., ..button }));
    }
}
