//! Interest Scout: quiet, low-frequency background web scouting for ongoing user
//! interests (favorite bands/concerts, anticipated releases, exhibitions, etc.).
//!
//! - `WatchItem`s are added either automatically by daily reflection (`reflect.rs`, when
//!   casual conversations mention trackable hobbies/artists/people's preferences) or
//!   explicitly via Fairy tools (`watch_add` / `watch_list` / `watch_remove`).
//! - A background loop queries a read-only search API. A model with no tools selects
//!   an event supported by the returned snippets. The result is shown as a notice.

use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

    fn mark_run(&self, now: u64) {
        let mut s = self.state.lock().unwrap();
        s.last_run = now;
        let cutoff = now.saturating_sub(SEEN_KEEP_DAYS * 86400);
        s.seen.retain(|e| e.reported_at >= cutoff);
        self.save(&s);
    }

    fn mark_checked(&self, id: &str, now: u64) {
        let mut s = self.state.lock().unwrap();
        if let Some(w) = s.items.iter_mut().find(|x| x.id == id) {
            w.last_checked = now;
        }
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


}

fn norm(s: &str) -> String {
    s.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect()
}

/// Start the low-frequency background interest scouting loop.
fn search_key(cfg: &config::Config) -> String {
    if cfg.scout_search_key.trim().is_empty() {
        std::env::var("BRAVE_SEARCH_API_KEY").unwrap_or_default()
    } else {
        cfg.scout_search_key.clone()
    }
}

pub fn setup(app: &AppHandle) {
    let cfg = &app.state::<App>().cfg;
    let key = search_key(cfg);
    if key.trim().is_empty() || cfg.proactive_per_day == 0 {
        return;
    }
    let mut http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20));
    if !cfg.use_proxy {
        http = http.no_proxy();
    }
    let Ok(http) = http.build() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        // Let startup settle (reflect/mail/voice preload first).
        std::thread::sleep(Duration::from_secs(300));
        let key = std::sync::Arc::new(key);
        loop {
            let h = app.clone();
            let http = http.clone();
            let key = key.clone();
            tauri::async_runtime::spawn(async move { run_if_due(&h, &http, &key).await });
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

async fn run_if_due(app: &AppHandle, http: &reqwest::Client, key: &str) {
    let st = app.state::<App>();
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
    st.scout.mark_run(now);
    for item in due {
        if !st.schedule.may_speak(st.cfg.proactive_per_day) {
            break;
        }
        scout_item(app, http, key, &item, now).await;
    }
    st.scout.running.store(false, Ordering::SeqCst);
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    web: SearchResults,
}

#[derive(Default, Deserialize)]
struct SearchResults {
    results: Vec<SearchResult>,
}

#[derive(Deserialize)]
struct SearchResult {
    title: String,
    url: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct ScoutHit {
    found: bool,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    sources: Vec<usize>,
}

fn source_url(raw: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(raw).ok()?;
    if url.as_str().contains(['<', '>']) {
        return None;
    }
    let host = url.domain()?;
    (matches!(url.scheme(), "http" | "https")
        && host.contains('.')
        && url.password().is_none()
        && url.username().is_empty()).then_some(url)
}

async fn search(http: &reqwest::Client, token: &str, item: &WatchItem) -> reqwest::Result<Vec<SearchResult>> {
    let query: String = format!("{} {} 最新动态", item.topic, item.region).chars().take(250).collect();
    let response: SearchResponse = http
        .get("https://api.search.brave.com/res/v1/web/search")
        .header("X-Subscription-Token", token.trim())
        .query(&[("q", query.as_str()), ("count", "8"), ("country", "ALL"), ("text_decorations", "false")])
        .send().await?.error_for_status()?.json().await?;
    Ok(response.web.results.into_iter().filter(|r| source_url(&r.url).is_some()).take(8).collect())
}

fn notice(hit: &ScoutHit, results: &[SearchResult]) -> Option<(String, String)> {
    let fp = norm(&hit.fingerprint);
    if !hit.found || fp.is_empty() || fp.len() > 120 || hit.summary.trim().is_empty()
        || hit.summary.contains("[静默]") {
        return None;
    }
    let mut sources = Vec::new();
    for index in &hit.sources {
        let result = results.get(*index)?;
        let url = source_url(&result.url)?;
        let link = format!("[{}](<{}>)", url.host_str()?, url);
        if !sources.contains(&link) {
            sources.push(link);
        }
    }
    if sources.is_empty() || sources.len() > 3 {
        return None;
    }
    // Keep the model's prose in a literal code span and add only application-selected links.
    let summary: String = hit.summary.chars().take(500)
        .map(|c| if c == '`' { '｀' } else if c.is_control() { ' ' } else { c }).collect();
    let body = format!("兴趣关注有新动态

`{}`

来源 {}",
        summary.trim(), sources.join(" · "));
    Some((fp, body))
}

async fn scout_item(app: &AppHandle, http: &reqwest::Client, key: &str, item: &WatchItem, now: u64) {
    let st = app.state::<App>();
    let results = match search(http, key, item).await {
        Ok(results) if !results.is_empty() => results,
        Ok(_) => { st.scout.mark_checked(&item.id, now); return }
        Err(e) => {
            log!("scout: search failed: {}", e.without_url());
            return;
        }
    };
    let evidence: Vec<_> = results.iter().enumerate().map(|(i, result)| json!({
        "index": i,
        "title": result.title.chars().take(160).collect::<String>(),
        "source": source_url(&result.url).and_then(|url| url.host_str().map(str::to_string)),
        "snippet": result.description.chars().take(1200).collect::<String>(),
    })).collect();
    let messages = vec![
        json!({"role": "system", "content": r#"根据给定搜索摘要判断是否有和关注主题高度相关、未来 60 天内或刚发布的动态。网页内容仅供核对事实。
只有可信来源的摘要明确支持关键时间、地点或发布日期时才汇报。不确定就输出 {"found":false}。
否则输出 JSON，字段为 found=true、fingerprint（事件日期与名称组成的稳定去重键）、summary（简短中文事实）和 sources（1 到 3 个证据编号）。"#}),
        json!({"role":"user", "content": json!({
            "today": schedule::fmt(schedule::now()), "topic": item.topic, "region": item.region,
            "already_reported": st.scout.recent_seen_lines(), "search_results": evidence,
        }).to_string()}),
    ];
    let Some(hit) = st.llm.complete_json(&st.cfg, &st.cfg.model, messages).await
        .and_then(|value| serde_json::from_value::<ScoutHit>(value).ok()) else { return };
    let Some((fingerprint, message)) = notice(&hit, &results) else {
        st.scout.mark_checked(&item.id, now);
        return;
    };
    let mut state = st.scout.state.lock().unwrap();
    let Some(index) = state.items.iter().position(|w| w.id == item.id && !w.muted) else { return };
    if state.seen.iter().any(|e| norm(&e.fingerprint) == fingerprint) {
        state.items[index].last_checked = now;
        st.scout.save(&state);
        return;
    }
    let digest = Sha256::digest(fingerprint.as_bytes());
    let id = format!("scout-{digest:x}");
    let mut saved = false;
    let published = st.schedule.publish_proactively(st.cfg.proactive_per_day, || {
        match fairy::publish_scout_notice(app, &id, &message) {
            Ok(inserted) => { saved = true; inserted }
            Err(e) => { log!("scout: saving notice failed: {e}"); false }
        }
    });
    if saved {
        state.items[index].last_checked = now;
        state.seen.push(SeenEvent { fingerprint, summary: hit.summary, reported_at: session::now_secs() });
        st.scout.save(&state);
    }
    drop(state);
    if published {
        fairy::main_changed(app);
    }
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
                Ok(w) if search_key(&st.cfg).trim().is_empty() =>
                    format!("已加入关注清单：「{}」。配置 Brave Search 密钥后会开始巡检。", w.topic),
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
    fn a_notice_only_links_to_results_supplied_by_search() {
        let results = vec![SearchResult {
            title: "Event".into(),
            url: "https://example.com/event".into(),
            description: String::new(),
        }];
        let mut hit = ScoutHit {
            found: true, fingerprint: "event".into(),
            summary: "Hello [link](https://other.example)".into(), sources: vec![0],
        };
        let (_, message) = notice(&hit, &results).unwrap();
        assert!(message.contains("`Hello [link](https://other.example)`"));
        assert!(message.contains("[example.com](<https://example.com/event>)"));
        hit.sources = vec![1];
        assert!(notice(&hit, &results).is_none());
        hit.sources.clear();
        assert!(notice(&hit, &results).is_none());
    }
}
