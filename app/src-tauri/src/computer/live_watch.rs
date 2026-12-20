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
    checks: usize,
    comparisons: usize,
    last_change: Option<usize>,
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
            checks: 0,
            comparisons: 0,
            last_change: None,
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
        self.first_send.get_or_insert_with(Instant::now);
    }

    pub(in crate::computer) fn check(
        &mut self,
        target: WindowTarget,
        spec: &Value,
    ) -> Result<(), &'static str> {
        self.check_at(target, spec, Instant::now())
    }

    fn check_at(
        &mut self,
        target: WindowTarget,
        spec: &Value,
        now: Instant,
    ) -> Result<(), &'static str> {
        if target != self.window || spec["expect"] == "free" {
            return Ok(());
        }
        self.checks += 1;
        if self.anchor.is_none() {
            self.anchor = self.baseline();
        }
        let Some(anchor) = &self.anchor else {
            return Ok(());
        };
        let pair = {
            let data = self.data.lock().unwrap();
            data.scenes
                .iter()
                .rev()
                .take(2)
                .take_while(|s| {
                    self.matches(s)
                        && s.at > anchor.at
                        && s.at > self.since
                        && s.at <= now
                        && now.duration_since(s.at) <= FRESH * 2
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let Some(newest) = pair.first().filter(|s| now.duration_since(s.at) <= FRESH) else {
            return Ok(());
        };
        let bounds = region(spec);
        let Some(delta) = difference(anchor, newest, bounds) else {
            return Ok(());
        };
        self.comparisons += 1;
        self.last_change = Some(delta);
        // An isolated flash or one changed tile is not a scene replacement.
        let Some(prior) = pair.get(1) else {
            return Ok(());
        };
        let limit = if spec["expect"] == "stable" { 80 } else { 350 };
        let failed = if spec["expect"] == "change" && self.first_send.is_some() {
            let after = Duration::from_millis(spec["after_ms"].as_u64().unwrap_or(600));
            if prior.at.saturating_duration_since(self.first_send.unwrap()) < after {
                return Ok(());
            }
            delta == 0 && difference(anchor, prior, bounds) == Some(0)
        } else {
            delta >= limit && difference(anchor, prior, bounds).is_some_and(|d| d >= limit)
        };
        if !failed {
            return Ok(());
        }
        self.interrupted = true;
        Err(if delta == 0 {
            "监测区域未出现预期变化，余下操作已暂停。按新观察继续，勿重放已发送步骤。"
        } else {
            "监测区域已明显改变，原操作可能过时。根据新观察继续，勿重放已发送步骤。"
        })
    }

    pub(in crate::computer) fn stats(&self) -> Value {
        json!({"checks":self.checks,"anchor":self.anchor.is_some(),"comparisons":self.comparisons,
            "change_per_mille":self.last_change,"sent":self.first_send.is_some(),"interrupted":self.interrupted})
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
