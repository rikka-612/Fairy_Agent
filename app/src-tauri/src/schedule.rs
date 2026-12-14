//! Time: reminders, routines, and Fairy's own follow-ups. Everything fires into the
//! main conversation through Fairy (`fairy::Input::Event`).
//!
//! - `remind`: the user asked to be reminded. Fairy says it at the time (plus a system
//!   notification), with "later" / "got it" buttons.
//! - `routine`: a recurring job ("every morning, summarize yesterday's commits"):
//!   Fairy dispatches its task at the time and reports as usual.
//! - `followup`: Fairy noticed something with a date the user did not schedule (a
//!   meeting tomorrow, a deadline) and plans to come back to it. Optionally a task
//!   prepares material beforehand. At the time Fairy first checks whether it is still
//!   worth saying (the user may have finished already) and may stay silent. At most
//!   `config.proactive_per_day` follow-ups speak per day.
//!
//! Missed times (asleep, app closed): a one-off fires late with a note; a repeating
//! one runs once (never N times), or is reported missed when a whole period passed;
//! a follow-up more than 6 hours late is dropped. Kept in the database (db.rs).

use super::*;
use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Weekday};
use serde::Deserialize;

/// A follow-up this late is no longer worth saying.
fn followup_stale_secs() -> i64 {
    config::pacing().followup_stale_hours as i64 * 3600
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    /// One-off: local "YYYY-MM-DD HH:MM".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Repeating: "daily", "weekdays", "weekly" or "monthly".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// Repeating: local "HH:MM".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// weekly: 1 = Monday … 7 = Sunday; monthly: days of the month.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    /// "remind", "routine" or "followup".
    pub kind: String,
    pub title: String,
    /// remind: what to say; followup: what it is about (context for Fairy).
    #[serde(default)]
    pub text: String,
    pub rule: Rule,
    /// routine: the task prompt; followup: an optional preparation task.
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    /// followup: start the preparation this many minutes before.
    #[serde(default)]
    pub prepare_minutes: u32,
    /// followup: what the preparation found (filled when it ends).
    #[serde(default)]
    pub prepared: Option<String>,
    #[serde(default)]
    pub prep_task: Option<String>,
    /// "user", "fairy", "reflect" or "email" (made from a message, mail/schedule.rs).
    pub by: String,
    /// What it was made from: "ics:<uid>" or "email:<message id>:<n>" (mail only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The message it was made from ("<id>"), and who sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    pub created: i64,
    /// Unix secs; None: done (one-off that fired).
    pub next_run: Option<i64>,
    #[serde(default)]
    pub last_run: Option<i64>,
}

pub struct Schedule {
    doc: crate::db::DocStore,
    items: Mutex<Vec<Item>>,
    /// Follow-ups that spoke today: (local date, count).
    spoken: Mutex<(String, u32)>,
    /// Called after every save (the app tells the frontend's schedule pill).
    changed: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

pub fn now() -> i64 {
    Local::now().timestamp()
}

pub(crate) fn parse_at(s: &str) -> Option<DateTime<Local>> {
    if let Ok(instant) = DateTime::parse_from_rfc3339(s.trim()) {
        return Some(instant.with_timezone(&Local));
    }
    let s = s.trim().replace('T', " ");
    let naive = NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S"))
        .ok()?;
    Local.from_local_datetime(&naive).earliest()
}

fn parse_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

/// Local date and time as "YYYY-MM-DD HH:MM (周X)".
pub fn fmt(ts: i64) -> String {
    let t = Local.timestamp_opt(ts, 0).single().unwrap_or_else(Local::now);
    let wd = ["一", "二", "三", "四", "五", "六", "日"][t.weekday().num_days_from_monday() as usize];
    format!("{}（周{wd}）", t.format("%Y-%m-%d %H:%M"))
}

impl Rule {
    pub fn is_once(&self) -> bool {
        self.at.is_some()
    }

    /// Seconds in one period (how late a repeating run may be and still count).
    fn period(&self) -> i64 {
        match self.every.as_deref() {
            Some("weekly") => 7 * 86400,
            Some("monthly") => 28 * 86400,
            _ => 86400,
        }
    }

    /// Check the rule; the error is for the model.
    pub fn validate(&self) -> Result<(), String> {
        match (&self.at, &self.every) {
            (Some(at), _) => parse_at(at).map(|_| ()).ok_or_else(|| format!("看不懂时间 {at}，要 YYYY-MM-DD HH:MM")),
            (None, Some(every)) => {
                if !["daily", "weekdays", "weekly", "monthly"].contains(&every.as_str()) {
                    return Err("every 只能是 daily / weekdays / weekly / monthly".into());
                }
                self.time.as_deref().and_then(parse_time).ok_or("重复的日程要 time（HH:MM）")?;
                if every == "monthly" && self.days.is_empty() {
                    return Err("monthly 要在 days 里写几号".into());
                }
                Ok(())
            }
            (None, None) => Err("要么给 at（一次性），要么给 every + time（重复）".into()),
        }
    }

    /// The first time strictly after `after` (unix secs), if any.
    pub fn next_after(&self, after: i64) -> Option<i64> {
        if let Some(at) = &self.at {
            let t = parse_at(at)?.timestamp();
            return (t > after).then_some(t);
        }
        let every = self.every.as_deref()?;
        let time = parse_time(self.time.as_deref()?)?;
        let start = Local.timestamp_opt(after, 0).single()?.date_naive();
        for i in 0..400 {
            let day: NaiveDate = start + chrono::Days::new(i);
            let ok = match every {
                "daily" => true,
                "weekdays" => !matches!(day.weekday(), Weekday::Sat | Weekday::Sun),
                "weekly" => {
                    let wd = day.weekday().number_from_monday();
                    if self.days.is_empty() { i % 7 == 0 } else { self.days.contains(&wd) }
                }
                "monthly" => self.days.contains(&day.day()),
                _ => false,
            };
            if !ok {
                continue;
            }
            let t = Local.from_local_datetime(&day.and_time(time)).earliest()?.timestamp();
            if t > after {
                return Some(t);
            }
        }
        None
    }

    /// In words, for Fairy and the list.
    pub fn describe(&self) -> String {
        if let Some(at) = &self.at {
            return at.clone();
        }
        let time = self.time.clone().unwrap_or_default();
        let days: Vec<String> = self.days.iter().map(u32::to_string).collect();
        match self.every.as_deref() {
            Some("daily") => format!("每天 {time}"),
            Some("weekdays") => format!("工作日 {time}"),
            Some("weekly") => format!("每周（{}）{time}", days.join("、")),
            Some("monthly") => format!("每月 {} 号 {time}", days.join("、")),
            _ => String::new(),
        }
    }
}

impl Schedule {
    /// `legacy`: the schedule.json of earlier versions, imported once.
    pub fn load(doc: crate::db::DocStore, legacy: Option<&std::path::Path>) -> Self {
        let items = doc.load(legacy).unwrap_or_default();
        Self { doc, items: Mutex::new(items), spoken: Mutex::new((String::new(), 0)), changed: std::sync::OnceLock::new() }
    }

    /// Run `f` whenever the list changes.
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.changed.set(Box::new(f));
    }

    fn try_store(&self, items: &[Item]) -> Result<(), String> {
        self.doc.try_save(items)?;
        if let Some(f) = self.changed.get() {
            f();
        }
        Ok(())
    }

    fn save(&self, items: &[Item]) {
        if let Err(e) = self.try_store(items) {
            log!("schedule: saving failed: {e}");
        }
    }

    pub fn add(&self, mut item: Item) -> Result<Item, String> {
        item.rule.validate()?;
        item.next_run = item.rule.next_after(now());
        if item.next_run.is_none() {
            return Err("这个时间已经过去了".into());
        }
        let mut items = self.items.lock().unwrap();
        items.push(item.clone());
        if let Err(e) = self.try_store(&*items) {
            items.pop();
            return Err(e);
        }
        log!("schedule: added {} {:?} at {}", item.kind, item.title, fmt(item.next_run.unwrap_or_default()));
        Ok(item)
    }

    pub fn remove(&self, id: &str) -> Option<Item> {
        self.try_remove(id).unwrap_or_else(|e| { log!("schedule: removing {id}: {e}"); None })
    }

    pub(crate) fn try_remove(&self, id: &str) -> Result<Option<Item>, String> {
        let mut items = self.items.lock().unwrap();
        let Some(i) = items.iter().position(|x| x.id == id) else { return Ok(None) };
        let it = items.remove(i);
        if let Err(e) = self.try_store(&*items) {
            items.insert(i, it);
            return Err(e);
        }
        Ok(Some(it))
    }

    pub fn update(&self, id: &str, f: impl FnOnce(&mut Item)) -> Option<Item> {
        self.try_update(id, f).unwrap_or_else(|e| { log!("schedule: updating {id}: {e}"); None })
    }

    pub(crate) fn try_update(&self, id: &str, f: impl FnOnce(&mut Item)) -> Result<Option<Item>, String> {
        let mut items = self.items.lock().unwrap();
        let Some(i) = items.iter().position(|x| x.id == id) else { return Ok(None) };
        let previous = items[i].clone();
        f(&mut items[i]);
        if let Err(e) = self.try_store(&*items) {
            items[i] = previous;
            return Err(e);
        }
        Ok(Some(items[i].clone()))
    }

    /// An item by id, also one that already fired (kept until its reminder is answered).
    pub fn find(&self, id: &str) -> Option<Item> {
        self.items.lock().unwrap().iter().find(|x| x.id == id).cloned()
    }

    /// Every item, fired ones included (dev evaluation).
    #[cfg(debug_assertions)]
    pub fn all(&self) -> Vec<Item> {
        self.items.lock().unwrap().clone()
    }

    /// An item made from mail, by its source key.
    pub fn by_source(&self, source: &str) -> Option<Item> {
        self.items.lock().unwrap().iter().find(|x| x.source.as_deref() == Some(source)).cloned()
    }

    /// Items made from mail since `after` (unix secs): all of them, and those from `sender`.
    pub fn from_mail_since(&self, after: i64, sender: &str) -> (usize, usize) {
        let items = self.items.lock().unwrap();
        let mine: Vec<&Item> = items.iter().filter(|x| x.by == "email" && x.source.is_some() && x.created >= after).collect();
        (mine.len(), mine.iter().filter(|x| x.sender.as_deref() == Some(sender)).count())
    }

    /// Remove everything made from one message; returns their titles.
    pub fn remove_from_mail(&self, mail_id: &str) -> Vec<String> {
        let mut items = self.items.lock().unwrap();
        let gone: Vec<String> = items.iter().filter(|x| x.mail.as_deref() == Some(mail_id)).map(|x| x.title.clone()).collect();
        items.retain(|x| x.mail.as_deref() != Some(mail_id));
        self.save(&items);
        gone
    }

    pub(crate) fn remove_from_mails(&self, mail_ids: &[String]) -> Result<(), String> {
        let mut items = self.items.lock().unwrap();
        let retained: Vec<_> = items.iter().filter(|it| {
            it.mail.as_ref().is_none_or(|id| !mail_ids.contains(id))
        }).cloned().collect();
        if retained.len() != items.len() {
            self.try_store(&retained)?;
            *items = retained;
        }
        Ok(())
    }

    /// What is still coming, soonest first.
    pub fn upcoming(&self) -> Vec<Item> {
        let mut v: Vec<Item> = self.items.lock().unwrap().iter().filter(|x| x.next_run.is_some()).cloned().collect();
        v.sort_by_key(|x| x.next_run);
        v
    }

    /// Drop one-offs that fired more than two days ago.
    fn prune(&self, t: i64) {
        let mut items = self.items.lock().unwrap();
        let n = items.len();
        items.retain(|x| x.next_run.is_some() || x.last_run.is_some_and(|r| t - r < 2 * 86400));
        if items.len() != n {
            self.save(&items);
        }
    }

    /// One more follow-up may speak today (`limit` a day).
    pub(crate) fn may_speak(&self, limit: u32) -> bool {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let mut s = self.spoken.lock().unwrap();
        if s.0 != today {
            *s = (today, 0);
        }
        s.1 < limit
    }

    pub(crate) fn publish_proactively(&self, limit: u32, publish: impl FnOnce() -> bool) -> bool {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let mut spent = self.spoken.lock().unwrap();
        if spent.0 != today {
            *spent = (today, 0);
        }
        if spent.1 >= limit || !publish() {
            return false;
        }
        spent.1 += 1;
        true
    }
}

pub fn new_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("s-{:x}-{}", tasks::now_ms(), SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// The list for Fairy's prompt and its schedule_list tool.
pub fn list_text(st: &App) -> String {
    list_items(&upcoming_visible(st))
}

pub fn upcoming_visible(st: &App) -> Vec<Item> {
    let account = st.mail.mailbox();
    st.schedule.upcoming().into_iter().filter(|it| {
        it.mail.as_deref().is_none_or(|id| crate::mail::store::contains(&st.db, &account, id))
    }).collect()
}

/// One upcoming item, for the schedule pill.
#[derive(serde::Serialize)]
pub struct ScheduleView {
    id: String,
    kind: String,
    title: String,
    text: String,
    /// Next run, unix secs.
    next_run: i64,
    /// The rule in words ("每天 09:00", or the one-off time).
    rule: String,
    repeats: bool,
    by: String,
    sender: Option<String>,
}

#[tauri::command]
pub fn schedule_list(app: AppHandle) -> Vec<ScheduleView> {
    let st = app.state::<App>();
    upcoming_visible(&st).into_iter().map(|x| ScheduleView {
        repeats: x.rule.every.is_some(),
        rule: x.rule.describe(),
        next_run: x.next_run.unwrap_or_default(),
        id: x.id, kind: x.kind, title: x.title, text: x.text, by: x.by, sender: x.sender,
    }).collect()
}

#[tauri::command]
pub fn schedule_delete(app: AppHandle, id: String) -> Result<(), String> {
    match app.state::<App>().schedule.try_remove(&id)? {
        Some(it) => {
            log!("schedule: {:?} removed from the pill", it.title);
            Ok(())
        }
        None => Err("这项安排已经不在了".into()),
    }
}

/// The list without what mail added: for the memory reflection, which must learn
/// about the user only from the user (a reminder made from a message would
/// otherwise end up in the profile as a guess).
pub fn list_text_own(st: &App) -> String {
    let own: Vec<Item> = st.schedule.upcoming().into_iter().filter(|x| x.by != "email").collect();
    list_items(&own)
}

fn list_items(items: &[Item]) -> String {
    items
        .iter()
        .take(15)
        .map(|x| {
            let kind = match x.kind.as_str() {
                "remind" => "提醒",
                "routine" => "例行",
                "mail_digest" => "邮件摘要",
                _ => if x.by == "user" { "跟进" } else { "你自己安排的跟进" },
            };
            let from = if x.by == "email" { format!(" · 从{}的邮件自动加的", x.sender.as_deref().unwrap_or("某人")) } else { String::new() };
            // What it is about (the event's own time, place): the reminder's time is
            // not the event's.
            let about: String = x.text.chars().take(80).collect();
            let about = if about.is_empty() || about == x.title { String::new() } else { format!(" · 内容：{about}") };
            format!("- [{}] {kind}「{}」· 提醒时间 {} · {}{about}{from}", x.id, x.title, fmt(x.next_run.unwrap_or_default()), x.rule.describe())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The scheduler: wakes every 20 s (sooner after a sleep is noticed by the clock
/// jumping) and runs what is due.
pub fn setup(app: &AppHandle) {
    {
        let handle = app.clone();
        app.state::<App>().schedule.on_change(move || {
            let _ = handle.emit("schedule:changed", ());
        });
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let mut last = now();
        loop {
            std::thread::sleep(Duration::from_secs(20));
            let t = now();
            if t - last > 120 {
                log!("schedule: clock jumped {} s (woke from sleep?)", t - last);
            }
            last = t;
            tick(&app, t);
            crate::proactive::tick(&app, t);
        }
    });
}

fn tick(app: &AppHandle, t: i64) {
    let st = app.state::<App>();
    st.schedule.prune(t);
    for it in upcoming_visible(&st) {
        let Some(at) = it.next_run else { continue };
        // A follow-up's preparation starts ahead of time.
        if it.kind == "followup" && it.prep_task.is_none() && it.prepared.is_none() {
            if let Some(prompt) = it.prompt.clone().filter(|_| at - (it.prepare_minutes as i64) * 60 <= t && t < at) {
                prepare(app, &it, &prompt);
            }
        }
        if at > t {
            continue;
        }
        let late = t - at;
        // Keep the original due time while busy. The normal stale window still applies.
        if it.kind == "followup" && it.mail.is_none() && late <= followup_stale_secs()
            && !st.proactive.ready(&st, crate::proactive::Signal::Practical) { continue; }
        let next = if it.rule.is_once() { None } else { it.rule.next_after(t) };
        st.schedule.update(&it.id, |x| {
            x.last_run = Some(t);
            x.next_run = next;
            x.prepared = None;
            x.prep_task = None;
        });
        fire(app, &it, at, late);
        // A fired one-off stays (next_run None) so its reminder can still be snoozed;
        // old ones are cleared below.
        let _ = next;
    }
}

/// Dispatch a follow-up's preparation; its result is kept for when the follow-up fires.
fn prepare(app: &AppHandle, it: &Item, prompt: &str) {
    let st = app.state::<App>();
    match fairy::start_task(app, &format!("准备：{}", it.title), prompt, it.workspace.clone()) {
        Ok(t) => {
            st.tasks.update(&t.id, |x| x.followup = Some(it.id.clone()));
            st.schedule.update(&it.id, |x| x.prep_task = Some(t.id.clone()));
            log!("schedule: preparing {:?} ({})", it.title, t.id);
        }
        Err(e) => log!("schedule: preparing {:?} failed: {e}", it.title),
    }
}

/// A preparation task ended: keep what it found for the follow-up.
pub fn prepared(app: &AppHandle, item_id: &str, t: &Task) {
    let st = app.state::<App>();
    let found = match t.state {
        TaskState::Done => t.answer.chars().take(3000).collect(),
        _ => format!("（准备没做成：{}）", t.error.clone().unwrap_or_default()),
    };
    st.schedule.update(item_id, |x| x.prepared = Some(found));
}

fn fire(app: &AppHandle, it: &Item, at: i64, late: i64) {
    let st = app.state::<App>();
    let late_note = if late > 5 * 60 { format!("（本该在 {} 发生，晚了约 {} 分钟：电脑之前睡着或者应用没开）", fmt(at), late / 60) } else { String::new() };
    if it.mail.as_deref().is_some_and(|id| !st.mail.owns_message(id)) {
        return;
    }
    log!("schedule: firing {} {:?}{}", it.kind, it.title, if late > 0 { format!(" ({late} s late)") } else { String::new() });
    if it.kind == "mail_digest" {
        if late > it.rule.period() {
            return;
        }
        crate::mail::digest(app);
        return;
    }
    match it.kind.as_str() {
        "remind" => {
            notify(app, &it.title, &it.text);
            let what = if it.text.is_empty() { &it.title } else { &it.text };
            if let Some(mail) = it.mail.clone() {
                let text = format!(
                    "到点提醒（{}从一封邮件里自动加的）：{}{late_note}。用一句自然的话提醒用户；如果最近的对话表明已经不需要了，就只回复 [静默]。",
                    memory::ago(it.created as u64),
                    what.trim_end_matches(['。', '.', '！', '!'])
                );
                crate::fairy::mail_event_with(app, text, &mail, Some(it.id.clone()));
                return;
            }
            let text = format!(
                "到点提醒（{}用户让你提醒的）：{}{late_note}。用一句自然的话提醒用户；\
如果最近的对话表明已经不需要了（用户说已经做完、取消了），就只回复 [静默]，不要说“我不提了”之类的话。",
                memory::ago(it.created as u64),
                what.trim_end_matches(['。', '.', '！', '!'])
            );
            spawn_event(app, text, Some(it.id.clone()));
        }
        "routine" => {
            if late > it.rule.period() {
                spawn_event(app, format!("例行任务「{}」错过了{late_note}，下次会照常做。简单告诉用户一声。", it.title), None);
                return;
            }
            let prompt = it.prompt.clone().unwrap_or_else(|| it.text.clone());
            if let Err(e) = fairy::start_task(app, &it.title, &prompt, it.workspace.clone()) {
                spawn_event(app, format!("例行任务「{}」没能开始：{e}", it.title), None);
            }
        }
        _ => {
            if late > followup_stale_secs() {
                log!("schedule: follow-up {:?} too late, dropped", it.title);
                return;
            }
            // Follow-ups made from mail were already limited when they were made
            // (mail/plan.rs: senders, quotas); limiting them again here would drop a
            // deadline silently. The daily limit is for Fairy's own ideas.
            if it.mail.is_none() && !st.schedule.may_speak(st.cfg.proactive_per_day) {
                log!("schedule: follow-up {:?} skipped (daily limit)", it.title);
                return;
            }
            if let Some(mail) = it.mail.clone() {
                let text = format!(
                    "跟进时间到了（从一封邮件里自动加的）：「{}」。背景：{}{late_note}\n先根据最近的对话判断现在还值不值得说；值得就简短提醒，不值得就只回复 [静默]。",
                    it.title, it.text
                );
                crate::fairy::mail_event_with(app, text, &mail, None);
                return;
            }
            let prepared = it.prepared.clone().map(|p| format!("\n事先准备的材料：\n{p}")).unwrap_or_default();
            let text = format!(
                "跟进时间到了：「{}」。背景：{}{late_note}{prepared}\n\
先根据最近的对话判断现在还值不值得说（比如用户已经说做完了、事情取消或改期了，就不用说）。\
值得就主动、简短地说，像朋友一样关心或给出有用的信息；不值得就只回复 [静默]。",
                it.title, it.text
            );
            // Reserve the schedule-specific slot here. Shared quota is charged only
            // if the model actually produces a message, not if it stays silent.
            st.schedule.publish_proactively(st.cfg.proactive_per_day, || {
                fairy::deliver_event(app, fairy::Input::Event {
                    text, approval: None, reminder: None, delivery: fairy::EventDelivery::Followup,
                });
                true
            });
        }
    }
}

fn spawn_event(app: &AppHandle, text: String, reminder: Option<String>) {
    fairy::deliver_event(app, fairy::Input::Event { text, approval: None, reminder, delivery: fairy::EventDelivery::Model });
}

/// A system notification (reminders only: easy to miss the eye in a full-screen app).
/// Dev builds: run an item now, as if its time had come (evaldrive.rs).
#[cfg(debug_assertions)]
pub fn fire_now(app: &AppHandle, id: &str) -> bool {
    let st = app.state::<App>();
    let Some(it) = st.schedule.find(id) else { return false };
    let Some(at) = it.next_run else { return false };
    let next = if it.rule.is_once() { None } else { it.rule.next_after(at) };
    st.schedule.update(&it.id, |x| {
        x.last_run = Some(now());
        x.next_run = next;
    });
    fire(app, &it, at, 0);
    true
}

pub(crate) fn notify(app: &AppHandle, title: &str, body: &str) {
    if std::env::var_os("RIKKA_EVAL_DIR").is_some() {
        return;
    }
    use tauri_plugin_notification::NotificationExt;
    let r = app.notification().builder().title(format!("Fairy · {title}")).body(if body.is_empty() { title } else { body }).show();
    if let Err(e) = r {
        log!("schedule: notification failed: {e}");
    }
}

/// "Later": the same reminder again in `minutes`.
pub fn snooze(st: &App, item: &Item, minutes: i64) -> Option<Item> {
    let at = Local.timestamp_opt(now() + minutes * 60, 0).single()?.format("%Y-%m-%d %H:%M").to_string();
    let again = Item {
        id: new_id(),
        // A snoozed copy is not the mail's item any more (no double counting, and
        // a later update to the invitation moves only the original).
        source: None,
        rule: Rule { at: Some(at), every: None, time: None, days: vec![] },
        created: now(),
        next_run: None,
        last_run: None,
        ..item.clone()
    };
    st.schedule.add(again).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> i64 {
        parse_at(s).unwrap().timestamp()
    }

    #[test]
    fn proactive_budget_counts_only_delivered_notices() {
        let s = Schedule::load(crate::db::DocStore::new(crate::db::temp("schedule-budget"), "schedule"), None);
        assert!(!s.publish_proactively(1, || false));
        assert!(s.may_speak(1));
        assert!(s.publish_proactively(1, || true));
        assert!(!s.publish_proactively(1, || panic!("notification should be skipped")));
    }

    #[test]
    fn rules_find_their_next_time() {
        let once = Rule { at: Some("2026-12-04 10:00".into()), every: None, time: None, days: vec![] };
        assert_eq!(once.next_after(at("2026-12-03 23:00")), Some(at("2026-12-04 10:00")));
        assert_eq!(once.next_after(at("2026-12-04 10:00")), None);

        let daily = Rule { at: None, every: Some("daily".into()), time: Some("09:00".into()), days: vec![] };
        assert_eq!(daily.next_after(at("2026-12-03 08:00")), Some(at("2026-12-03 09:00")));
        assert_eq!(daily.next_after(at("2026-12-03 09:00")), Some(at("2026-12-04 09:00")));

        // 2026-12-04 is a Friday.
        let weekdays = Rule { every: Some("weekdays".into()), ..daily.clone() };
        assert_eq!(weekdays.next_after(at("2026-12-04 10:00")), Some(at("2026-12-07 09:00")));

        let fridays = Rule { every: Some("weekly".into()), days: vec![5], ..daily.clone() };
        assert_eq!(fridays.next_after(at("2026-12-04 10:00")), Some(at("2026-12-11 09:00")));

        let monthly = Rule { every: Some("monthly".into()), days: vec![1, 15], ..daily.clone() };
        assert_eq!(monthly.next_after(at("2026-12-03 00:00")), Some(at("2026-12-15 09:00")));
        assert!(Rule { every: Some("hourly".into()), ..daily }.validate().is_err());
    }
}
