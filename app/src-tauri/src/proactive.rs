//! Short-lived conversation threads. These never dispatch tasks or run tools.
use super::*;
use fairy::ScoutOutcome;
use serde::Deserialize;

const DAY: i64 = 86400;
const HISTORY_MAX: usize = 30;
#[derive(Clone, Serialize, Deserialize)]
struct Topic {
    id: String,
    title: String,
    about: String,
    due: i64,
    expires: i64,
    #[serde(default)]
    explored: bool,
    #[serde(default)]
    silenced: bool,
}
#[derive(Clone, Serialize, Deserialize)]
struct Decision {
    at: i64,
    kind: String,
    topic: String,
    outcome: String,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct State {
    topics: Vec<Topic>,
    last_personal: String,
    #[serde(default)]
    sent: (String, u32, i64),
    #[serde(default)]
    exploration: (String, u32),
    #[serde(default)]
    rejected: std::collections::BTreeSet<String>,
    #[serde(default)]
    history: Vec<Decision>,
}
pub struct Pool {
    doc: db::DocStore,
    state: Mutex<State>,
    drafting: tokio::sync::Mutex<()>,
}
fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}
fn key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}
fn fingerprint(title: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(key(title)))
}
impl Topic {
    fn temporary(&self) -> bool {
        self.id.starts_with("explore-")
    }
}
// An urgent finding can bypass the social cooldown; explicit reminders never use this pool.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Debug)]
pub enum Signal {
    Whisper,
    Explore,
    Watch,
    Personal,
    Practical,
    Urgent,
}
impl Signal {
    pub fn notice(id: &str, urgent: bool) -> Self {
        if urgent {
            Self::Urgent
        } else if id.starts_with("personal-") {
            Self::Personal
        } else if id.starts_with("explore-") {
            Self::Explore
        } else {
            Self::Watch
        }
    }
}
impl State {
    fn available(&self, now: i64, limit: u32) -> bool {
        limit > 0
            && (self.sent.0 != today() || self.sent.1 < limit.min(config::MAX_PROACTIVE_PER_DAY))
            && (self.sent.2 == 0 || now - self.sent.2 >= config::PROACTIVE_GAP_SECS as i64)
    }
    fn record(&mut self, now: i64) {
        self.sent = (
            today(),
            if self.sent.0 == today() {
                self.sent.1 + 1
            } else {
                1
            },
            now,
        );
    }

    fn log_decision(&mut self, at: i64, kind: &str, topic: &str, outcome: &str) {
        self.history.push(Decision {
            at,
            kind: kind.to_string(),
            topic: topic.chars().take(60).collect(),
            outcome: outcome.to_string(),
        });
        if self.history.len() > HISTORY_MAX {
            let drop = self.history.len() - HISTORY_MAX;
            self.history.drain(..drop);
        }
    }

    fn room(&self, x: &Topic) -> bool {
        if x.temporary() {
            !x.explored && (self.exploration.0 != today() || self.exploration.1 < 2)
        } else {
            self.last_personal != today()
        }
    }
}
impl Pool {
    pub fn load(doc: db::DocStore) -> Self {
        Self {
            state: Mutex::new(doc.load(None).unwrap_or_default()),
            drafting: tokio::sync::Mutex::new(()),
            doc,
        }
    }
    fn edit<T>(&self, f: impl FnOnce(&mut State) -> T) -> Result<T, String> {
        let mut guard = self.state.lock().unwrap();
        let mut next = guard.clone();
        let result = f(&mut next);
        self.doc.try_save(&next)?;
        *guard = next;
        Ok(result)
    }
    pub fn plan(&self, title: String, about: String, due: i64, now: i64) -> Result<String, String> {
        self.insert(title, about, due, now, false)
    }
    pub fn explore(&self, title: String, about: String, now: i64) -> Result<String, String> {
        self.insert(title, about, now + 3600, now, true)
    }
    fn insert(
        &self,
        title: String,
        about: String,
        due: i64,
        now: i64,
        temporary: bool,
    ) -> Result<String, String> {
        if key(&title).is_empty()
            || title.chars().count() > 80
            || about.chars().count() > 400
            || about.trim().is_empty()
            || due <= now
            || due > now + 366 * DAY
        {
            return Err("检查标题、背景或跟进时间".into());
        }
        self.edit(|s| {
            s.topics.retain(|x| x.expires > now);
            if s.rejected.contains(&fingerprint(&title)) {
                return Err("此话题已被拒绝".into());
            }
            if s.topics.iter().any(|x| key(&x.title) == key(&title)) {
                return Err("已记录这个话题".into());
            }
            if s.topics
                .iter()
                .filter(|x| x.temporary() == temporary)
                .count()
                >= if temporary { 15 } else { 10 }
            {
                return Err("待聊话题已满".into());
            }
            let id = format!(
                "{}-{}",
                if temporary { "explore" } else { "personal" },
                schedule::new_id()
            );
            s.log_decision(
                now,
                if temporary { "explore" } else { "personal" },
                &title,
                "Added",
            );
            s.topics.push(Topic {
                id: id.clone(),
                explored: false,
                silenced: false,
                title,
                about,
                due,
                expires: (now + 7 * DAY).max(due + 2 * DAY),
            });
            Ok(id)
        })?
    }
    pub fn blocked(&self, title: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .rejected
            .contains(&fingerprint(title))
    }
    pub fn reply_topic(&self, id: &str) -> Option<String> {
        self.state.lock().unwrap().topics.iter()
            .find(|t| t.temporary() && t.id == id && t.explored && !t.silenced)
            .map(|t| t.title.clone())
    }
    pub fn temporary_id(&self, title: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .topics
            .iter()
            .find(|x| x.temporary() && x.expires > schedule::now() && key(&x.title) == key(title))
            .map(|x| x.id.clone())
    }
    pub fn feedback(
        &self,
        update: &Value,
        said: &[String],
        activity: &str,
        now: i64,
    ) -> Option<String> {
        let id = update["id"].as_str()?;
        let quote = update["evidence"].as_str()?.trim();
        let action = update["action"].as_str()?;
        if quote.chars().count() < 2 {
            return None;
        }
        let user = said.iter().any(|m| m.contains(quote));
        let mut promote = None;
        self.edit(|s| {
            let Some(x) = s.topics.iter_mut().find(|x| x.id == id && x.expires > now) else {
                return;
            };
            match action {
                "reject" if user => {
                    s.rejected.insert(fingerprint(&x.title));
                    s.topics.retain(|t| t.id != id);
                }
                "close" if user => s.topics.retain(|t| t.id != id),
                "later" if user && !x.temporary() => {
                    if let Some(at) = update["at"]
                        .as_str()
                        .and_then(schedule::parse_at)
                        .map(|t| t.timestamp())
                        .filter(|t| *t > now && *t <= now + 366 * DAY)
                    {
                        x.due = at;
                        x.expires = at + 2 * DAY;
                    }
                }
                "refine" if user && x.temporary() => {
                    if let Some(about) = update["about"].as_str().filter(|a| !a.trim().is_empty()) {
                        x.about = about.chars().take(200).collect();
                    }
                }
                "promote"
                    if x.temporary()
                        && (user
                            || (activity.contains(quote)
                                && key(quote).contains(&key(&x.title))
                                && now >= x.expires - 6 * DAY)) =>
                {
                    promote = Some(x.title.clone());
                }
                _ => {}
            }
        })
        .ok()?;
        if user || promote.is_some() {
            log!(
                "proactive: feedback applied, promotion={}",
                promote.is_some()
            );
        }
        promote
    }
    pub fn cancel(&self, id: &str) -> bool {
        self.edit(|s| {
            let n = s.topics.len();
            s.topics.retain(|x| x.id != id);
            n != s.topics.len()
        })
        .unwrap_or(false)
    }
    pub fn context(&self, now: i64, due_only: bool) -> String {
        self.state
            .lock()
            .unwrap()
            .topics
            .iter()
            .filter(|x| x.expires > now && (!due_only || (!x.temporary() && x.due <= now)))
            .take(if due_only { 3 } else { 25 })
            .map(|x| {
                format!(
                    "{} {} {} {}\n",
                    x.id,
                    schedule::fmt(x.due),
                    x.title,
                    if x.silenced {
                        format!("上次起草已静默（未发出），不再提起 {}", x.about)
                    } else if x.explored {
                        format!("已聊过，不再提起 {}", x.about)
                    } else {
                        x.about.clone()
                    }
                )
            })
            .collect()
    }
    pub fn alternatives(&self, id: &str, now: i64) -> Vec<String> {
        let s = self.state.lock().unwrap();
        s.topics
            .iter()
            .filter(|t| t.id != id && t.due <= now && now < t.expires && s.room(t))
            .take(4)
            .map(|t| t.title.clone())
            .collect()
    }
    fn next(&self, now: i64) -> Option<Topic> {
        let s = self.state.lock().unwrap();

        s.topics
            .iter()
            .filter(|x| x.due <= now && now < x.expires && s.room(x))
            .min_by_key(|x| (x.temporary(), x.due))
            .cloned()
    }
    // Compare ready candidates from independent producers without moving private mail
    // or desktop data into the model. Final wording/abstention uses current chat.
    pub fn ready(&self, st: &App, signal: Signal) -> bool {
        if st.cfg.proactive_per_day == 0 || st.scout.quiet_now() {
            return false;
        }
        if signal == Signal::Urgent {
            return true;
        }
        let now = schedule::now();
        if st.companion.should_defer_whisper()
            || st.fairy.in_conversation()
            || !self
                .state
                .lock()
                .unwrap()
                .available(now, st.cfg.proactive_per_day)
        {
            return false;
        }
        if signal < Signal::Watch && st.scout.pending_ready(now as u64) {
            return false;
        }
        let interest = st.scout.may_tell();
        !self
            .next(now)
            .is_some_and(|t| (!t.temporary() || interest) && Signal::notice(&t.id, false) > signal)
    }
    // Serialize admission and the local delivery, never model/network calls.
    pub fn publish(
        &self,
        id: &str,
        limit: u32,
        send: impl FnOnce() -> ScoutOutcome,
    ) -> ScoutOutcome {
        let mut s = self.state.lock().unwrap();
        let now = schedule::now();
        let kind = Signal::notice(id, false);
        if !s.available(now, limit)
            || (matches!(kind, Signal::Personal | Signal::Explore)
                && !s
                    .topics
                    .iter()
                    .any(|x| x.id == id && x.due <= now && now < x.expires && s.room(x)))
        {
            return ScoutOutcome::Deferred;
        }
        let outcome = send();
        if outcome == ScoutOutcome::Published {
            s.record(now);
            let title = s
                .topics
                .iter()
                .find(|x| x.id == id)
                .map(|x| x.title.clone())
                .unwrap_or_else(|| id.to_string());
            s.log_decision(now, &format!("{kind:?}"), &title, "Published");
            if kind == Signal::Explore {
                if s.exploration.0 != today() {
                    s.exploration = (today(), 0)
                }
                s.exploration.1 += 1;
                if let Some(x) = s.topics.iter_mut().find(|x| x.id == id) {
                    x.explored = true
                }
            } else if kind == Signal::Personal {
                s.last_personal = today();
                s.topics.retain(|x| x.id != id);
            }
            self.doc.save(&*s);
        }
        outcome
    }
    pub fn local(&self, st: &App, signal: Signal, send: impl FnOnce() -> bool) -> bool {
        self.ready(st, signal)
            && self.publish("local", st.cfg.proactive_per_day, || {
                if send() {
                    ScoutOutcome::Published
                } else {
                    ScoutOutcome::Deferred
                }
            }) == ScoutOutcome::Published
    }
    fn prune(&self, now: i64) {
        let mut s = self.state.lock().unwrap();
        let before = s.topics.len();
        s.topics.retain(|x| x.expires > now);
        if before != s.topics.len() {
            self.doc.save(&*s);
            log!("proactive: expired {} candidates", before - s.topics.len());
        }
    }
    fn finish(&self, x: &Topic, result: ScoutOutcome, now: i64) {
        log!(
            "proactive: {:?} decision={result:?}",
            Signal::notice(&x.id, false)
        );
        if result == ScoutOutcome::Published {
            return;
        }

        if let Err(e) = self.edit(|s| {
            s.log_decision(
                now,
                &format!("{:?}", Signal::notice(&x.id, false)),
                &x.title,
                &format!("{result:?}"),
            );
            if !s
                .topics
                .iter()
                .any(|t| t.id == x.id && t.due == x.due && t.about == x.about)
            {
                return;
            }
            if matches!(
                result,
                ScoutOutcome::Silent | ScoutOutcome::AlreadyPublished
            ) {
                if x.temporary() {
                    if let Some(t) = s.topics.iter_mut().find(|t| t.id == x.id) {
                        t.explored = true;
                        if result == ScoutOutcome::Silent {
                            t.silenced = true;
                        }
                    }
                } else {
                    s.topics.retain(|t| t.id != x.id)
                }
            } else if let Some(t) = s.topics.iter_mut().find(|t| t.id == x.id) {
                t.due = now + 3600
            }
        }) {
            log!("proactive: saving decision failed: {e}")
        }
    }
}
pub fn tick(app: &AppHandle, now: i64) {
    let st = app.state::<App>();
    st.proactive.prune(now);
    if st.cfg.proactive_per_day == 0 || st.scout.quiet_now() || st.companion.should_defer_whisper()
    {
        return;
    }
    let Some(x) = st.proactive.next(now) else {
        return;
    };
    if x.temporary() && st.reflector.interests().quiet(&x.title, now as u64) {
        st.proactive.cancel(&x.id);
        return;
    }
    if !st.proactive.ready(&st, Signal::notice(&x.id, false))
        || (x.temporary() && !st.scout.may_tell())
    {
        return;
    }
    // Do not change the due time during drafting: chat can still take precedence.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<App>();
        let Ok(_guard) = st.proactive.drafting.try_lock() else {
            return;
        };
        let result = fairy::scout_turn(
            &app,
            fairy::ScoutNotice {
                id: x.id.clone(),
                watch_id: x.id.clone(),
                urgent: false,
                topic: x.title.clone(),
                context: x.about.clone(),
                summary: if x.temporary() {
                    "一次性探索"
                } else {
                    "关心结果"
                }
                .into(),
                sources: vec![],
            },
        )
        .await;
        st.proactive.finish(&x, result, schedule::now());
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn personal_window_persists_and_cancels() {
        let db = db::temp("personal-window");
        let open = || Pool::load(db::DocStore::new(db.clone(), "topics"));
        let p = open();
        let id = p.plan("面试".into(), "英文交流".into(), 200, 100).unwrap();
        assert!(p.plan(" 面试！".into(), "结果".into(), 201, 100).is_err());
        assert!(p.next(199).is_none());
        assert!(p.next(200).is_some());
        assert!(p.next(200 + 7 * DAY).is_none());
        let p = open();
        let t = p.next(200).unwrap();
        p.finish(&t, ScoutOutcome::Deferred, 200);
        assert!(p.next(201).is_none());
        assert!(p.cancel(&id));
        assert!(open().next(4000).is_none());
    }
    #[test]
    fn exploration_is_bounded_and_once_only() {
        let p = Pool::load(db::DocStore::new(db::temp("explore-once"), "pool"));
        let now = schedule::now();
        let id = p
            .explore("游戏".into(), "昨晚试过".into(), now - 4000)
            .unwrap();
        let t = p.next(now).unwrap();
        assert_eq!(
            p.publish(&id, 3, || ScoutOutcome::Published),
            ScoutOutcome::Published
        );
        p.finish(&t, ScoutOutcome::Published, now);
        assert!(p.next(now).is_none());
        assert!(p.context(now, true).is_empty());
        assert!(p.explore("游戏".into(), "相同".into(), now).is_err());
        assert!(p
            .explore("游戏".into(), "新的观察".into(), now + 8 * DAY)
            .is_ok());
    }
    #[test]
    fn feedback_needs_fresh_evidence_and_respects_rejection() {
        let db = db::temp("feedback");
        let open = || Pool::load(db::DocStore::new(db.clone(), "topics"));
        let p = open();
        let now = schedule::now();
        let id = p.explore("Game".into(), "test".into(), now).unwrap();
        let mut u = json!({"id":id,"action":"promote","evidence":"Game"});
        assert!(p.feedback(&u, &[], "", now + DAY).is_none());
        assert!(p.feedback(&u, &[], "Game", now).is_none());
        assert_eq!(
            p.feedback(&u, &[], "Game", now + DAY).as_deref(),
            Some("Game")
        );
        u["action"] = json!("reject");
        p.feedback(&u, &[], "Game", now);
        assert!(!p.blocked("Game"));
        p.feedback(&u, &["Game 不要再提".into()], "", now);
        assert!(open().blocked("game!"));
        assert!(open()
            .explore("Game".into(), "more".into(), now + 8 * DAY)
            .is_err());
    }
    #[test]
    fn shared_budget_only_counts_delivery_and_survives_restart() {
        let db = db::temp("pool-budget");
        let open = || Pool::load(db::DocStore::new(db.clone(), "pool"));
        let p = open();
        assert_eq!(
            p.publish("local", 3, || ScoutOutcome::Silent),
            ScoutOutcome::Silent
        );
        assert_eq!(
            p.publish("local", 3, || ScoutOutcome::Published),
            ScoutOutcome::Published
        );
        assert_eq!(
            open().publish("scout-1", 3, || panic!()),
            ScoutOutcome::Deferred
        );
    }

    #[test]
    fn shared_budget_spaces_five_messages_and_respects_lower_limits() {
        let mut s = State::default();
        let mut now = 100;
        assert!(!s.available(now, 0));
        for sent in 0..5 {
            assert!(s.available(now, 5));
            assert!(!s.available(now, sent));
            s.record(now);
            now += 90 * 60;
            assert!(!s.available(now - 1, 5));
        }
        assert!(!s.available(now, 5));
        assert!(!s.available(now, 99));
        s.sent.0.clear();
        assert!(s.available(now, 5));
    }

    #[test]
    fn updated_window_wins_over_old_draft() {
        let p = Pool::load(db::DocStore::new(db::temp("window-update"), "pool"));
        let now = schedule::now();
        let id = p
            .plan("面试".into(), "结果".into(), now - 20, now - 100)
            .unwrap();
        let draft = p.next(now).unwrap();
        let u = json!({"id":id,"action":"later","evidence":"改期","at":chrono::DateTime::from_timestamp(now+DAY,0).unwrap().to_rfc3339()});
        p.feedback(&u, &["面试改期了".into()], "", now);
        assert_eq!(p.publish(&id, 3, || panic!()), ScoutOutcome::Deferred);
        p.finish(&draft, ScoutOutcome::Silent, now);
        assert!(p.next(now).is_none());
        assert!(p.next(now + DAY).is_some());
        p.prune(now + 4 * DAY);
        assert!(p.state.lock().unwrap().topics.is_empty());
    }
    #[test]
    fn racing_sources_get_one_slot() {
        let p = Pool::load(db::DocStore::new(db::temp("pool-race"), "pool"));
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| p.publish("local", 3, || ScoutOutcome::Published)))
                .collect();
            assert_eq!(
                jobs.into_iter()
                    .map(|j| j.join().unwrap())
                    .filter(|r| *r == ScoutOutcome::Published)
                    .count(),
                1
            );
        });
    }
    #[test]
    fn silenced_exploration_differs_from_published_and_logs_history() {
        let p = Pool::load(db::DocStore::new(db::temp("silenced-history"), "pool"));
        let now = schedule::now();
        p.explore("代理配置".into(), "正在折腾网络质量".into(), now - 4000)
            .unwrap();
        let t = p.next(now).unwrap();
        p.finish(&t, ScoutOutcome::Silent, now);
        assert!(p.next(now).is_none());
        let ctx = p.context(now, false);
        assert!(ctx.contains("上次起草已静默（未发出）"), "got: {ctx}");
        let hist = p.state.lock().unwrap().history.clone();
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].outcome, "Added");
        assert_eq!(hist[1].outcome, "Silent");
    }

    #[test]
    fn capacity_and_priority_are_independent() {
        let p = Pool::load(db::DocStore::new(db::temp("pool-cap"), "pool"));
        for i in 0..15 {
            p.explore(format!("Game{i}"), "abc".into(), 1).unwrap();
        }
        for i in 0..10 {
            p.plan(format!("Meet{i}"), "abc".into(), 3700, 1).unwrap();
        }
        assert!(p.explore("too many".into(), "abc".into(), 1).is_err());
        assert!(p.plan("too many".into(), "abc".into(), 3700, 1).is_err());
        assert!(!p.next(3800).unwrap().temporary());
    }
}
