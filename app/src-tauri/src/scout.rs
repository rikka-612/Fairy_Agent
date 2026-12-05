//! Interest Scout: quiet, low-frequency background web scouting for ongoing user
//! interests (favorite bands/concerts, anticipated releases, exhibitions, etc.).
//!
//! - `WatchItem`s are added either automatically by daily reflection (`reflect.rs`, when
//!   casual conversations mention trackable hobbies/artists/people's preferences) or
//!   explicitly via Fairy tools (`watch_add` / `watch_list` / `watch_remove`).
//! - A background loop checks at most once every `MIN_RUN_GAP_SECS` (12 h), picking up
//!   to `MAX_PER_RUN` (2) due items and running a silent, read-only `dsh` web search
//!   (no visible task, no spinning eye, every write/shell approval denied).
//! - Only when the search finds a genuinely timely, verified, unseen event (with real
//!   `http(s)` links and a new dedupe fingerprint) does it hand the verified facts to
//!   Fairy (`fairy::Input::Event`), subject to `config.proactive_per_day`. Otherwise
//!   it stays completely silent.

use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Maximum active (non-muted) watchlist items kept at once.
const MAX_WATCHES: usize = 12;
/// Minimum interval between background scout runs (seconds).
const MIN_RUN_GAP_SECS: u64 = 12 * 3600;
/// Maximum due watchlist items checked in a single background run.
const MAX_PER_RUN: usize = 2;
/// Default check cadence (days) and allowed bounds.
const DEFAULT_CADENCE_DAYS: u64 = 3;
const MIN_CADENCE_DAYS: u64 = 2;
const MAX_CADENCE_DAYS: u64 = 14;
/// Retain reported event fingerprints for this many days so we never repeat a notice.
const SEEN_KEEP_DAYS: u64 = 90;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WatchItem {
    pub id: String,
    /// Short description of what to watch (e.g. "DOUDOU、回春丹 演出/音乐节").
    pub topic: String,
    /// Why the user cares (e.g. "用户提到她喜欢 DOUDOU 和回春丹").
    pub context: String,
    /// Optional city / region bias (e.g. "广东/大湾区").
    pub region: String,
    /// Check cadence in days (`MIN_CADENCE_DAYS..=MAX_CADENCE_DAYS`).
    pub cadence_days: u64,
    /// Unix timestamp (secs) when this item was last scouted (0 = never).
    pub last_checked: u64,
    /// Unix timestamp (secs) when created.
    pub created: u64,
    /// "reflect" | "fairy" | "user"
    pub by: String,
    /// Muted by the user: kept so reflection will not re-add it.
    pub muted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SeenEvent {
    fingerprint: String,
    summary: String,
    reported_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    items: Vec<WatchItem>,
    seen: Vec<SeenEvent>,
    last_run: u64,
}

pub struct Scout {
    doc: crate::db::DocStore,
    state: Mutex<State>,
    running: AtomicBool,
}

impl Scout {
    pub fn load(doc: crate::db::DocStore) -> Self {
        let state = doc.load(None).unwrap_or_default();
        Self { doc, state: Mutex::new(state), running: AtomicBool::new(false) }
    }

    fn save(&self, s: &State) {
        self.doc.save(s);
    }

    /// Add or update a watch item. If a similar topic was explicitly muted by the user
    /// and `by == "reflect"`, skip it so reflection respects user dismissals.
    pub fn add(&self, topic: &str, context: &str, region: &str, cadence_days: u64, by: &str) -> Result<WatchItem, String> {
        let topic = topic.trim().replace('\n', " ");
        if topic.is_empty() {
            return Err("关注主题不能为空".into());
        }
        let context = context.trim().replace('\n', " ");
        let region = region.trim().replace('\n', " ");
        let cadence = cadence_days.clamp(MIN_CADENCE_DAYS, MAX_CADENCE_DAYS);
        let now = session::now_secs();
        let mut s = self.state.lock().unwrap();
        let topic_key = norm(&topic);
        if let Some(existing) = s.items.iter_mut().find(|w| norm(&w.topic) == topic_key) {
            if existing.muted && by == "reflect" {
                return Err("该主题已被用户取消关注".into());
            }
            existing.muted = false;
            if !context.is_empty() {
                existing.context = context;
            }
            if !region.is_empty() {
                existing.region = region;
            }
            existing.cadence_days = cadence;
            let out = existing.clone();
            self.save(&s);
            return Ok(out);
        }
        let active_count = s.items.iter().filter(|w| !w.muted).count();
        if active_count >= MAX_WATCHES {
            if by == "reflect" {
                return Err("关注列表已满".into());
            }
            // User-requested watch evicts the oldest reflection-added active item if any.
            if let Some(pos) = s.items.iter().position(|w| !w.muted && w.by == "reflect") {
                s.items.remove(pos);
            } else {
                return Err(format!("关注列表最多保留 {MAX_WATCHES} 条，请先删掉不再关注的一项"));
            }
        }
        let item = WatchItem {
            id: format!("w-{now:x}-{}", s.items.len()),
            topic,
            context,
            region,
            cadence_days: cadence,
            last_checked: 0,
            created: now,
            by: by.to_string(),
            muted: false,
        };
        s.items.push(item.clone());
        self.save(&s);
        Ok(item)
    }

    /// Mute/remove a watch item matching `id_or_topic`.
    pub fn remove(&self, id_or_topic: &str) -> Option<String> {
        let q = id_or_topic.trim();
        if q.is_empty() {
            return None;
        }
        let ql = norm(q);
        let mut s = self.state.lock().unwrap();
        let idx = s.items.iter().position(|w| !w.muted && (w.id == q || norm(&w.topic) == ql || norm(&w.topic).contains(&ql)))?;
        let topic = s.items[idx].topic.clone();
        s.items[idx].muted = true;
        self.save(&s);
        Some(topic)
    }

    pub fn active_items(&self) -> Vec<WatchItem> {
        self.state.lock().unwrap().items.iter().filter(|w| !w.muted).cloned().collect()
    }

    pub fn list_text(&self) -> String {
        let items = self.active_items();
        if items.is_empty() {
            return String::new();
        }
        items
            .iter()
            .map(|w| {
                let reg = if w.region.is_empty() { String::new() } else { format!(" · 地域：{}", w.region) };
                let ctx = if w.context.is_empty() { String::new() } else { format!("（{}）", w.context) };
                format!("- [{}] {}{ctx}{reg} · 每 {} 天巡检", w.id, w.topic, w.cadence_days)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn due_items(&self, now: u64) -> Vec<WatchItem> {
        let s = self.state.lock().unwrap();
        if now.saturating_sub(s.last_run) < MIN_RUN_GAP_SECS {
            return Vec::new();
        }
        let mut due: Vec<WatchItem> = s
            .items
            .iter()
            .filter(|w| !w.muted && now.saturating_sub(w.last_checked) >= w.cadence_days.max(MIN_CADENCE_DAYS) * 86400)
            .cloned()
            .collect();
        due.sort_by_key(|w| w.last_checked);
        due.truncate(MAX_PER_RUN);
        due
    }

    fn mark_checked(&self, id: &str, now: u64) {
        let mut s = self.state.lock().unwrap();
        s.last_run = now;
        if let Some(w) = s.items.iter_mut().find(|x| x.id == id) {
            w.last_checked = now;
        }
        let cutoff = now.saturating_sub(SEEN_KEEP_DAYS * 86400);
        s.seen.retain(|e| e.reported_at >= cutoff);
        self.save(&s);
    }

    fn recent_seen_lines(&self) -> String {
        let s = self.state.lock().unwrap();
        s.seen
            .iter()
            .rev()
            .take(20)
            .map(|e| format!("- [{}] {}", e.fingerprint, e.summary.chars().take(80).collect::<String>()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn is_seen(&self, fp: &str) -> bool {
        let key = norm(fp);
        if key.is_empty() {
            return false;
        }
        self.state.lock().unwrap().seen.iter().any(|e| norm(&e.fingerprint) == key)
    }

    fn record_seen(&self, fingerprint: String, summary: String, now: u64) {
        let mut s = self.state.lock().unwrap();
        s.seen.push(SeenEvent { fingerprint, summary, reported_at: now });
        let cutoff = now.saturating_sub(SEEN_KEEP_DAYS * 86400);
        s.seen.retain(|e| e.reported_at >= cutoff);
        self.save(&s);
    }
}

fn norm(s: &str) -> String {
    s.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect()
}

/// Silent read-only sink for background scouting: never updates UI, denies all write approvals.
struct ScoutSink;

impl dsh::TurnSink for ScoutSink {
    fn event(&self, _ev: StreamEvent) {}

    fn approval(&self, _action: String, _reason: String, _detail: String) -> tokio::sync::oneshot::Receiver<bool> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(false);
        rx
    }
}

/// Start the low-frequency background interest scouting loop.
pub fn setup(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        // Let startup settle (reflect/mail/voice preload first).
        std::thread::sleep(Duration::from_secs(300));
        loop {
            let h = app.clone();
            tauri::async_runtime::spawn(async move { run_if_due(&h).await });
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

async fn run_if_due(app: &AppHandle) {
    let st = app.state::<App>();
    if st.cfg.proactive_per_day == 0 || st.cfg.dsh_runtime.trim().is_empty() {
        return;
    }
    if !st.schedule.may_speak(st.cfg.proactive_per_day) {
        return;
    }
    let now = session::now_secs();
    let due = st.scout.due_items(now);
    if due.is_empty() {
        return;
    }
    if st.scout.running.swap(true, Ordering::SeqCst) {
        return;
    }
    for item in due {
        if !st.schedule.may_speak(st.cfg.proactive_per_day) {
            break;
        }
        scout_item(app, &item, now).await;
    }
    st.scout.running.store(false, Ordering::SeqCst);
}

#[derive(Deserialize)]
struct ScoutHit {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    links: Vec<ScoutLink>,
}

#[derive(Deserialize)]
struct ScoutLink {
    #[serde(default)]
    label: String,
    #[serde(default)]
    url: String,
}

async fn scout_item(app: &AppHandle, item: &WatchItem, now: u64) {
    let st = app.state::<App>();
    st.scout.mark_checked(&item.id, now);
    let profile = st.memory.profile();
    let seen = st.scout.recent_seen_lines();
    let today = schedule::fmt(schedule::now());
    let region_line = if item.region.is_empty() {
        "（未指定，可参考用户档案中的所在地）".to_string()
    } else {
        item.region.clone()
    };
    let prompt = format!(
        "你是后台静默信息巡检员，只在联网查到真正有价值、有时效的新动态时才汇报。不要读写任何本地文件，也不要运行修改系统的命令，只做联网搜索核实。\n\
今天是：{today}\n\
关注主题：{}\n\
背景原因：{}\n\
地域偏好：{region_line}\n\
用户档案参考：\n{profile}\n\
已经汇报过的事件（绝对不要重复）：\n{}\n\n\
任务要求：\n\
1. 联网搜索与「{}」相关的最新动态（例如未来 60 天内的演出/音乐节阵容与开票时间、重磅新发布/展览/论文等）。\n\
2. 特别留意多个喜好在同一天/同一场次的交集，或即将开票/截止的高时效信息。\n\
3. 核实日期、地点、开票时间与真实可访问的官方/购票页面链接，绝不编造链接或日期。\n\
4. 宁缺毋滥：如果没有真正新鲜、高相关且值得主动提醒用户的动态，只输出 JSON：{{\"found\": false}}\n\
5. 如果确有值得主动告诉用户的动态，只输出 JSON：\n\
{{\"found\": true, \"fingerprint\": \"简短稳定的英文/数字去重键如 2026-12-26-foshan-yinhezuoan\", \"summary\": \"2-3句清晰事实摘要（含日期、地点、开票时间、为什么匹配用户）\", \"links\": [{{\"label\": \"阵容公告\", \"url\": \"https://...\"}}, {{\"label\": \"大麦\", \"url\": \"https://...\"}}]}}",
        item.topic,
        if item.context.is_empty() { "用户长期关注的兴趣" } else { &item.context },
        if seen.is_empty() { "（无）" } else { &seen },
        item.topic,
    );
    let session_id = format!("scout-{}-{now:x}", item.id);
    let ws = st.dsh.fallback_workspace().to_path_buf();
    let sink = ScoutSink;
    log!("scout: checking {:?} ({})", item.topic, item.id);
    let res = match st.dsh.run_turn(&st.cfg, &session_id, &ws, prompt, None, &sink).await {
        Ok(r) => r,
        Err(e) => {
            log!("scout: {:?} failed: {e}", item.topic);
            return;
        }
    };
    let Some(hit) = parse_hit(&res.answer) else {
        log!("scout: {:?} returned non-JSON or nothing", item.topic);
        return;
    };
    if !hit.found || hit.summary.trim().is_empty() {
        log!("scout: {:?} -> nothing new", item.topic);
        return;
    }
    let fp = if hit.fingerprint.trim().is_empty() {
        hit.summary.chars().take(40).collect::<String>()
    } else {
        hit.fingerprint.trim().to_string()
    };
    if st.scout.is_seen(&fp) {
        log!("scout: {:?} already reported ({fp})", item.topic);
        return;
    }
    let links: Vec<String> = hit
        .links
        .into_iter()
        .filter(|l| (l.url.starts_with("https://") || l.url.starts_with("http://")) && !l.label.trim().is_empty())
        .take(3)
        .map(|l| format!("[{}]({})", l.label.trim(), l.url.trim()))
        .collect();
    let link_block = if links.is_empty() {
        String::new()
    } else {
        format!("\n核实过的来源链接（可直接用 Markdown 链接嵌进回复里）：{}", links.join("、"))
    };
    st.scout.record_seen(fp.clone(), hit.summary.trim().to_string(), now);
    st.schedule.spoke();
    log!("scout: {:?} found hit ({fp}), notifying Fairy", item.topic);
    let event_text = format!(
        "后台顺手巡检你惦记的兴趣线索「{}」（背景：{}）时，发现一条新动态：\n{}{link_block}\n\
请判断这条信息现在告诉用户是否真的有帮助、够贴心；值得就用自然、像朋友一样的简短口吻发给用户（保留关键时间/地点和 Markdown 来源链接）；觉得不够有价值或用户已经知道就只回复 [静默]。",
        item.topic,
        if item.context.is_empty() { "长期关注" } else { &item.context },
        hit.summary.trim()
    );
    tauri::async_runtime::spawn(fairy::turn(
        app.clone(),
        fairy::Input::Event { text: event_text, approval: None, reminder: None },
        None,
    ));
}

fn parse_hit(text: &str) -> Option<ScoutHit> {
    let trimmed = text.trim();
    if let Ok(h) = serde_json::from_str::<ScoutHit>(trimmed) {
        return Some(h);
    }
    // Extract the outermost JSON object if the agent wrapped it in prose or ```json fences.
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    serde_json::from_str::<ScoutHit>(&trimmed[start..=end]).ok()
}

/// Tools exposed to Fairy for managing the user's interest watchlist.
pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "watch_add",
            "description": "把一个值得长期留意的兴趣线索加入后台巡检清单（如喜欢的乐队/演出、期待的新作品/展览/赛事等）。之后 Fairy 会在后台低频静默联网留意，撞上真正有时效的好消息才主动告诉你。",
            "parameters": {"type": "object", "properties": {
                "topic": {"type": "string", "description": "要留意的主题，简短清晰，例如“DOUDOU、回春丹 演出/音乐节”"},
                "context": {"type": "string", "description": "为什么在意（如“用户提到她喜欢这两支乐队”）"},
                "region": {"type": "string", "description": "地域偏好（可选，如“广东/大湾区”）"},
                "cadence_days": {"type": "integer", "description": "每隔几天留意一次，默认 3（范围 2-14）"}
            }, "required": ["topic"]}
        }}),
        json!({"type": "function", "function": {
            "name": "watch_list",
            "description": "查看当前在后台留意的兴趣关注清单。",
            "parameters": {"type": "object", "properties": {}}
        }}),
        json!({"type": "function", "function": {
            "name": "watch_remove",
            "description": "停止留意某个兴趣主题（用户说不用再关注时调用）。",
            "parameters": {"type": "object", "properties": {
                "topic": {"type": "string", "description": "要取消关注的主题或 id"}
            }, "required": ["topic"]}
        }}),
    ]
}

pub fn run_tool(st: &App, name: &str, args: &Value) -> String {
    match name {
        "watch_add" => {
            let topic = args["topic"].as_str().unwrap_or_default();
            let context = args["context"].as_str().unwrap_or_default();
            let region = args["region"].as_str().unwrap_or_default();
            let cadence = args["cadence_days"].as_u64().unwrap_or(DEFAULT_CADENCE_DAYS);
            match st.scout.add(topic, context, region, cadence, "fairy") {
                Ok(w) => format!("已加入关注清单：「{}」（每 {} 天静默留意一次）。", w.topic, w.cadence_days),
                Err(e) => format!("没能加入关注清单：{e}"),
            }
        }
        "watch_list" => {
            let list = st.scout.list_text();
            if list.is_empty() { "当前没有在后台留意的兴趣主题。".into() } else { list }
        }
        "watch_remove" => {
            let q = args["topic"].as_str().unwrap_or_default();
            match st.scout.remove(q) {
                Some(t) => format!("已停止留意「{t}」。"),
                None => "关注清单里没找到这一项。".into(),
            }
        }
        _ => format!("未知工具：{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hit_handles_fenced_json() {
        let raw = "查完了：\n```json\n{\"found\": true, \"fingerprint\": \"2026-12-26-foshan\", \"summary\": \"佛山音乐节\", \"links\": [{\"label\": \"大麦\", \"url\": \"https://damai.cn\"}]}\n```";
        let hit = parse_hit(raw).expect("should parse");
        assert!(hit.found);
        assert_eq!(hit.fingerprint, "2026-12-26-foshan");
        assert_eq!(hit.links.len(), 1);
    }

    #[test]
    fn parse_hit_handles_not_found() {
        let hit = parse_hit("{\"found\": false}").expect("should parse");
        assert!(!hit.found);
    }
}
