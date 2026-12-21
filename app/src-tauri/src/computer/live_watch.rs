//! A cheap comparison at input boundaries. Samples carry no driver tokens.
//! A missing, unrelated or stale frame never constitutes a visual verdict.
use super::*;

#[derive(Clone)]
pub(super) struct Scene {
    pub(super) window: WindowTarget,
    pub(super) geometry: WindowGeometry,
    pub(super) at: Instant,
    pub(super) grid: Arc<Vec<[u8; 4]>>,
}

pub(in crate::computer) struct Watch {
    window: WindowTarget,
    geometry: WindowGeometry,
    since: Instant,
    data: Arc<Mutex<Timeline>>,
    anchor: Option<Scene>,
    first_send: Option<Instant>,
    last_send: Option<Instant>,
    between_inputs: usize,
    last_age_ms: Option<u128>,
    pairs: usize,
    checks: usize,
    comparisons: usize,
    last_change: Option<usize>,
    stable_click: bool,
    pub(in crate::computer) responsive: bool,
    first_check_ms: Option<u128>,
    pub(in crate::computer) interrupted: bool,
}

fn region(spec: &Value) -> [usize; 4] {
    let whole = [0, 0, 1000, 1000];
    let Some(r) = spec["region"].as_array().filter(|a| a.len() == 4) else {
        return whole;
    };
    let [x, y, w, h] = std::array::from_fn(|i| r[i].as_u64().unwrap_or(1001).min(1001) as usize);
    if w == 0 || h == 0 || x + w > 1000 || y + h > 1000 {
        return whole;
    }
    [x, y, x + w, y + h]
}

// A tenth of each window dimension covers about 10 x 5 grid samples.
fn click_bounds(p: &Value) -> Option<[usize; 4]> {
    if p["from_zoom"] == true || !p["selector"].is_null() {
        return None;
    }
    let start = |v: &Value| v.as_u64().filter(|&x| x <= 1000)
        .map(|x| (x as usize).saturating_sub(50).min(900));
    let (x, y) = (start(&p["x"])?, start(&p["y"])?);
    Some([x, y, x + 100, y + 100])
}

fn difference(before: &Scene, after: &Scene, bounds: [usize; 4]) -> Option<usize> {
    let [left, top, right, bottom] = bounds;
    let mut total = 0;
    let mut hits = 0;
    for (i, (a, b)) in before.grid.iter().zip(after.grid.iter()).enumerate() {
        let x = (i % 96 * 2 + 1) * 1000 / 192;
        let y = (i / 96 * 2 + 1) * 1000 / 108;
        if (left..right).contains(&x) && (top..bottom).contains(&y) {
            total += 1;
            hits += usize::from((0..3).any(|c| a[c].abs_diff(b[c]) > 32));
        }
    }
    (total >= 16).then(|| hits * 1000 / total)
}

impl Watch {
    pub(super) fn new(
        window: WindowTarget,
        geometry: WindowGeometry,
        since: Instant,
        data: Arc<Mutex<Timeline>>,
    ) -> Self {
        let mut watch = Self {
            window,
            geometry,
            since,
            data,
            anchor: None,
            first_send: None,
            last_send: None,
            between_inputs: 0,
            last_age_ms: None,
            pairs: 0,
            checks: 0,
            comparisons: 0,
            last_change: None,
            stable_click: false,
            responsive: false,
            first_check_ms: None,
            interrupted: false,
        };
        watch.anchor = watch.baseline();
        watch
    }

    fn matches(&self, s: &Scene) -> bool {
        s.window == self.window && s.geometry == self.geometry
    }

    fn baseline(&self) -> Option<Scene> {
        let gap = |s: &Scene| s.at.max(self.since).duration_since(s.at.min(self.since));
        self.data
            .lock()
            .unwrap()
            .scenes
            .iter()
            .rev()
            .take_while(|s| self.matches(s))
            .filter(|s| gap(s) <= FRESH && self.first_send.is_none_or(|sent| s.at < sent))
            .min_by_key(|s| gap(s))
            .cloned()
    }

    pub(in crate::computer) fn sent(&mut self) {
        if self.first_send.is_none() && self.anchor.is_none() {
            // No usable sample near the prompt. A frame just before input can
            // still serve as a baseline for changes during the batch itself.
            self.since = Instant::now();
            self.anchor = self.baseline();
        }
        let sent = Instant::now();
        self.first_send.get_or_insert(sent);
        self.last_send = Some(sent);
    }

    pub(in crate::computer) fn check(
        &mut self,
        target: WindowTarget,
        spec: &Value,
        click: Option<&Value>,
    ) -> Result<(), &'static str> {
        self.check_input(target, spec, click, Instant::now())
    }

    #[cfg(test)]
    fn check_at(&mut self, target: WindowTarget, spec: &Value, now: Instant) -> Result<(), &'static str> {
        self.check_input(target, spec, None, now)
    }

    fn check_input(
        &mut self,
        target: WindowTarget,
        spec: &Value,
        click: Option<&Value>,
        now: Instant,
    ) -> Result<(), &'static str> {
        if target != self.window || spec["expect"] == "free" {
            return Ok(());
        }
        self.checks += 1;
        let age = now.saturating_duration_since(self.since);
        self.first_check_ms.get_or_insert(age.as_millis());
        let delayed = self.first_send.is_none() && age > HISTORY;
        if self.anchor.is_none() {
            self.anchor = self.baseline();
        }
        // A compositor can stop producing frames when the UI settles.
        // Consume changes recorded *between* inputs even if the next key is
        // scheduled long after the last animation frame. A historical change
        // can invalidate a queued action, never prove a successful effect.
        let during_gap = |s: &Scene| {
            (delayed || self.last_send.is_some_and(|at| s.at > at))
                && now.saturating_duration_since(s.at) <= HISTORY
        };
        let expect_change = spec["expect"] == "change" && self.first_send.is_some();
        let pair = {
            let mut data = self.data.lock().unwrap();
            data.active_until = Some(now + Duration::from_secs(2));
            if self.anchor.is_none() && (delayed || self.last_send.is_some()) && !expect_change {
                // Cold start: compare subsequent movement from the first
                // frame of this burst, never from a different window.
                self.anchor = data
                    .scenes
                    .iter()
                    .rev()
                    .take_while(|s| self.matches(s))
                    .take_while(|s| {
                        s.at > self.since && s.at <= now && now.duration_since(s.at) <= HISTORY
                    })
                    .last()
                    .cloned();
            }
            let Some(anchor) = &self.anchor else {
                return Ok(());
            };
            self.last_age_ms = data
                .scenes
                .back()
                .filter(|s| self.matches(s))
                .map(|s| now.saturating_duration_since(s.at).as_millis());
            data.scenes
                .iter()
                .rev()
                .take(2)
                .take_while(|s| {
                    self.matches(s)
                        && s.at > anchor.at
                        && s.at > self.since
                        && s.at <= now
                        && (now.duration_since(s.at) <= FRESH * 2
                            || (!expect_change && during_gap(s)))
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let Some(anchor) = &self.anchor else {
            return Ok(());
        };
        let Some(newest) = pair
            .first()
            .filter(|s| now.duration_since(s.at) <= FRESH || (!expect_change && during_gap(s)))
        else {
            return Ok(());
        };
        let bounds = region(spec);
        let Some(delta) = difference(anchor, newest, bounds) else {
            return Ok(());
        };
        self.comparisons += 1;
        self.between_inputs += usize::from(now.duration_since(newest.at) > FRESH);
        self.last_change = Some(delta);
        // An isolated flash or one changed tile is not a scene replacement.
        let Some(prior) = pair.get(1) else {
            return Ok(());
        };
        self.pairs += 1;
        // Before the first input a changed layout cannot be the effect of
        // this batch. Afterwards allow the UI to react to our own actions.
        let limit = if self.first_send.is_none() || spec["expect"] == "stable" { 80 } else { 350 };
        let failed = if expect_change {
            let after = Duration::from_millis(spec["after_ms"].as_u64().unwrap_or(600));
            if prior.at.saturating_duration_since(self.first_send.unwrap()) < after {
                return Ok(());
            }
            delta == 0 && difference(anchor, prior, bounds) == Some(0)
        } else if delayed && self.responsive && spec["region"].is_null() && spec["expect"] != "stable" {
            // A time-sensitive decision outlived the visual history. A small
            // moving subject may occupy very little of the full window.
            changed(&anchor.grid, &newest.grid) && changed(&anchor.grid, &prior.grid)
        } else {
            delta >= limit && difference(anchor, prior, bounds).is_some_and(|d| d >= limit)
        };
        if !failed {
            return Ok(());
        }
        // Ignore unrelated loading only for an implicit first click. Honour
        // explicit watches, time-sensitive batches and any local movement.
        if self.first_send.is_none() && !self.responsive && spec.is_null()
            && let Some(area) = click.and_then(click_bounds)
            && difference(anchor, newest, area) == Some(0)
            && difference(anchor, prior, area) == Some(0)
        {
            self.stable_click = true;
            return Ok(());
        }
        self.interrupted = true;
        Err(if self.first_send.is_none() {
            "决策期间画面已改变，本批尚未发送。请根据新画面重新决定。若只依赖局部，用 watch.region 指明；若操作与变化无关，可用 watch.expect=free。"
        } else if delta == 0 {
            "监测区域未出现预期变化，余下操作已暂停。按新观察继续，勿重放已发送步骤。"
        } else {
            "监测区域已明显改变，原操作可能过时。根据新观察继续，勿重放已发送步骤。"
        })
    }

    pub(in crate::computer) fn stats(&self) -> Value {
        json!({"checks":self.checks,"anchor":self.anchor.is_some(),"comparisons":self.comparisons,
            "first_check_ms":self.first_check_ms,"responsive":self.responsive,
            "between_inputs":self.between_inputs,"last_age_ms":self.last_age_ms,"pairs":self.pairs,
            "stable_click":self.stable_click,"change_per_mille":self.last_change,"sent":self.first_send.is_some(),"interrupted":self.interrupted})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: WindowTarget = WindowTarget { pid: 12, id: 45 };
    const G: WindowGeometry = WindowGeometry {
        rect: (0., 0., 900., 600.),
        scale: 1.,
    };

    fn scene(at: Instant, columns: usize) -> Scene {
        Scene {
            window: W,
            geometry: G,
            at,
            grid: Arc::new(
                (0..96 * 54)
                    .map(|i| if i % 96 < columns { [200; 4] } else { [0; 4] })
                    .collect(),
            ),
        }
    }
    fn sample_pair(a: usize, b: usize) -> (Watch, Instant) {
        let now = Instant::now();
        let start = now - Duration::from_secs(2);
        let data = Arc::new(Mutex::new(Timeline::default()));
        data.lock().unwrap().scenes.extend([
            scene(start, 0),
            scene(now - Duration::from_millis(150), a),
            scene(now, b),
        ]);
        (Watch::new(W, G, start, data), now)
    }

    #[test]
    fn first_click_tolerates_only_unrelated_changes_in_both_samples() {
        let click = json!({"x":750, "y":500});
        let (mut watch, now) = sample_pair(20, 20);
        assert!(watch.check_input(W, &Value::Null, Some(&click), now).is_ok());
        assert!(watch.stable_click);
        for (a, b, spec) in [(80,20,Value::Null), (20,80,Value::Null), (20,20,json!({"expect":"stable"}))] {
            let (mut watch, now) = sample_pair(a, b);
            assert!(watch.check_input(W, &spec, Some(&click), now).is_err());
        }
    }

    #[test]
    fn layout_shift_before_input_is_not_mistaken_for_an_action_effect() {
        let (mut watch, now) = sample_pair(9, 10);
        assert!(watch.check_at(W, &Value::Null, now).is_err());
        let (mut watch, now) = sample_pair(9, 10);
        watch.first_send = Some(watch.since);
        assert!(watch.check_at(W, &Value::Null, now).is_ok());
    }

    #[test]
    fn slow_first_input_rechecks_settled_change_but_age_alone_never_blocks() {
        for (a,b,fast,stop) in [(0,0,true,false),(0,20,true,false),(13,14,false,true),
                                 (2,3,true,true),(2,3,false,false)] {
            let (mut w, now) = sample_pair(a,b);
            w.responsive = fast;
            w.since = now - Duration::from_secs(12);
            w.anchor = Some(scene(w.since, 0));
            assert_eq!(w.check_at(W, &Value::Null, now + Duration::from_secs(1)).is_err(), stop);
            assert!(w.check_at(W, &json!({"region":[500,0,500,1000]}), now).is_ok());
            assert!(w.check_at(W, &json!({"expect":"free"}), now).is_ok());
        }
    }

    #[test]
    fn detects_changes_while_deciding_and_between_inputs() {
        for sent in [true, false] {
            let (mut watch, now) = sample_pair(42, 55);
            if sent {
                watch.first_send = Some(watch.since);
            }
            assert!(watch.check_at(W, &Value::Null, now).is_err());
            assert!(watch.interrupted);
        }
    }

    #[test]
    fn ignores_noise_transient_motion_stale_or_unrelated_frames() {
        for (a, b) in [(0, 90), (90, 0), (2, 3)] {
            let (mut watch, now) = sample_pair(a, b);
            assert!(watch.check_at(W, &Value::Null, now).is_ok());
        }
        let (mut watch, now) = sample_pair(75, 75);
        assert!(watch.check_at(W, &json!({"expect":"free"}), now).is_ok());
        assert!(
            watch
                .check_at(W, &Value::Null, now + Duration::from_secs(1))
                .is_ok()
        );
        watch
            .data
            .lock()
            .unwrap()
            .scenes
            .back_mut()
            .unwrap()
            .window
            .id += 1;
        assert!(watch.check_at(W, &Value::Null, now).is_ok());
        assert_eq!(watch.comparisons, 0);
    }

    #[test]
    fn settled_transition_between_keys_is_not_lost_or_reused() {
        let (mut watch, now) = sample_pair(45, 48);
        let start = now - Duration::from_millis(400);
        watch.first_send = Some(start);
        watch.last_send = Some(start);
        let next = now + Duration::from_millis(570);
        assert!(watch.check_at(W, &Value::Null, next).is_err());
        assert_eq!(watch.between_inputs, 1);
        assert_eq!(watch.pairs, 1);
        watch.last_send = Some(next);
        assert!(
            watch
                .check_at(W, &Value::Null, next + Duration::from_millis(900))
                .is_ok()
        );
        assert_eq!(watch.comparisons, 1);
    }

    #[test]
    fn no_stale_no_change_verdict_or_single_flash_between_keys() {
        for (a, b) in [(0, 0), (90, 0), (0, 90)] {
            let (mut watch, now) = sample_pair(a, b);
            watch.first_send = Some(now - Duration::from_secs(1));
            watch.last_send = watch.first_send;
            let later = now + Duration::from_millis(620);
            assert!(
                watch
                    .check_at(W, &json!({"expect":"change"}), later)
                    .is_ok()
            );
            assert!(watch.check_at(W, &Value::Null, later).is_ok());
        }
    }

    #[test]
    fn model_can_watch_an_anchor_or_expect_a_response_without_blocking() {
        let (mut watch, now) = sample_pair(13, 13);
        assert!(
            watch
                .check_at(
                    W,
                    &json!({"expect":"stable","region":[500,0,500,1000]}),
                    now
                )
                .is_ok()
        );
        assert!(
            watch
                .check_at(W, &json!({"expect":"stable","region":[0,0,500,1000]}), now)
                .is_err()
        );
        let (mut watch, now) = sample_pair(0, 0);
        let spec = json!({"expect":"change","after_ms":700});
        assert!(watch.check_at(W, &spec, now).is_ok());
        watch.first_send = Some(now - Duration::from_millis(400));
        assert!(watch.check_at(W, &spec, now).is_ok());
        watch.first_send = Some(now - Duration::from_secs(1));
        assert!(watch.check_at(W, &spec, now).is_err());
    }
}
