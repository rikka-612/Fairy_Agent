//! Interest Scout: quiet, low-frequency background web scouting for ongoing user
//! interests (favorite bands/concerts, anticipated releases, exhibitions, etc.).
//!
//! - `WatchItem`s are added either automatically by daily reflection (`reflect.rs`, when
//!   casual conversations mention trackable hobbies/artists/people's preferences) or
//!   explicitly via Fairy tools (`watch_add` / `watch_list` / `watch_remove`).
//! - A background loop queries a read-only search API. A model with no tools selects
//!   an event supported by the returned snippets. The result is shown as a notice.

use super::*;
use crate::fairy::ScoutOutcome;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Maximum active (non-muted) watchlist items kept at once.
const MAX_WATCHES: usize = 12;
/// Minimum interval between background scout runs (seconds).
const MIN_RUN_GAP_SECS: u64 = 2 * 3600;
/// Maximum due watchlist items checked in a single background run.
const MAX_PER_RUN: usize = 4;
/// Default check cadence (days / hours) and allowed bounds.
const DEFAULT_CADENCE_DAYS: u64 = 1;
const MIN_CADENCE_DAYS: u64 = 1;
const MAX_CADENCE_DAYS: u64 = 14;
const MIN_CADENCE_HOURS: u64 = 12;
const MAX_CADENCE_HOURS: u64 = MAX_CADENCE_DAYS * 24;
/// Retain reported event fingerprints for this many days so we never repeat a notice.
const SEEN_KEEP_DAYS: u64 = 90;
const DISMISSED_KEEP_DAYS: u64 = 7;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WatchItem {
    pub id: String,
    /// Short description of what to watch (e.g. "DOUDOU、回春丹 演出/音乐节").
    pub topic: String,
    /// Why the user cares (e.g. "用户提到她喜欢 DOUDOU 和回春丹"); never sent to search APIs.
    pub context: String,
    /// Optional city / region bias (e.g. "广东/大湾区").
    pub region: String,
    /// Optional public search hints (e.g. "国际服 前瞻 兑换码"), safe to include in search queries.
    pub keywords: String,
    /// Check cadence in days (`MIN_CADENCE_DAYS..=MAX_CADENCE_DAYS`); fallback when `cadence_hours == 0`.
    pub cadence_days: u64,
    /// Fine-grained check cadence in hours (`MIN_CADENCE_HOURS..=MAX_CADENCE_HOURS`); 0 means use `cadence_days * 24`.
    pub cadence_hours: u64,
    /// Unix timestamp (secs) when this item was last scouted (0 = never).
    pub last_checked: u64,
    /// Unix timestamp (secs) when created.
    pub created: u64,
    /// "reflect" | "fairy" | "user"
    pub by: String,
    /// Muted by the user: kept so reflection will not re-add it.
    pub muted: bool,
}

impl WatchItem {
    pub fn effective_cadence_hours(&self) -> u64 {
        if self.cadence_hours > 0 {
            self.cadence_hours.clamp(MIN_CADENCE_HOURS, MAX_CADENCE_HOURS)
        } else {
            (self.cadence_days.max(MIN_CADENCE_DAYS) * 24).clamp(MIN_CADENCE_HOURS, MAX_CADENCE_HOURS)
        }
    }
}

fn format_cadence(hours: u64) -> String {
    if hours >= 24 && hours % 24 == 0 {
        format!("每 {} 天", hours / 24)
    } else {
        format!("每 {} 小时", hours)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SeenEvent {
    fingerprint: String,
    summary: String,
    reported_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DismissedEvent {
    fingerprint: String,
    until: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    items: Vec<WatchItem>,
    seen: Vec<SeenEvent>,
    dismissed: Vec<DismissedEvent>,
    last_run: u64,
}

pub struct Scout {
    doc: crate::db::DocStore,
    state: Mutex<State>,
    running: AtomicBool,
    pub(crate) llm: llm::Llm,
}

impl Scout {
    pub fn load(doc: crate::db::DocStore, cfg: &config::Config) -> Self {
        let state = doc.load(None).unwrap_or_default();
        Self { doc, state: Mutex::new(state), running: AtomicBool::new(false), llm: llm::Llm::new(cfg) }
    }

    fn save(&self, s: &State) {
        self.doc.save(s);
    }

    /// Add or update a watch item. If a similar topic was explicitly muted by the user
    /// and `by == "reflect"`, skip it so reflection respects user dismissals.
    pub fn add(&self, topic: &str, context: &str, region: &str, cadence_days: u64, by: &str) -> Result<WatchItem, String> {
        let hours = cadence_days.clamp(MIN_CADENCE_DAYS, MAX_CADENCE_DAYS) * 24;
        self.add_with_options(topic, context, region, "", hours, by)
    }

    pub fn add_with_options(
        &self, topic: &str, context: &str, region: &str, keywords: &str, cadence_hours: u64, by: &str,
    ) -> Result<WatchItem, String> {
        let topic = topic.trim().replace('\n', " ");
        if topic.is_empty() {
            return Err("关注主题不能为空".into());
        }
        let context = context.trim().replace('\n', " ");
        let region = region.trim().replace('\n', " ");
        let keywords = keywords.trim().replace('\n', " ");
        let hours = cadence_hours.clamp(MIN_CADENCE_HOURS, MAX_CADENCE_HOURS);
        let days = hours.div_ceil(24).clamp(MIN_CADENCE_DAYS, MAX_CADENCE_DAYS);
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
            if !keywords.is_empty() {
                existing.keywords = keywords;
            }
            existing.cadence_hours = hours;
            existing.cadence_days = days;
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
            keywords,
            cadence_days: days,
            cadence_hours: hours,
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
                let kw = if w.keywords.is_empty() { String::new() } else { format!(" · 检索词：{}", w.keywords) };
                let ctx = if w.context.is_empty() { String::new() } else { format!("（{}）", w.context) };
                format!("- [{}] {}{ctx}{reg}{kw} · {}巡检", w.id, w.topic, format_cadence(w.effective_cadence_hours()))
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
            .filter(|w| !w.muted && now.saturating_sub(w.last_checked) >= w.effective_cadence_hours() * 3600)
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
        s.dismissed.retain(|e| e.until > now);
        self.save(&s);
    }

    fn mark_checked(&self, id: &str, now: u64) {
        let mut s = self.state.lock().unwrap();
        if let Some(w) = s.items.iter_mut().find(|x| x.id == id) {
            w.last_checked = now;
        }
        self.save(&s);
    }

    fn already_handled(&self, fingerprint: &str, now: u64) -> bool {
        let s = self.state.lock().unwrap();
        s.seen.iter().any(|e| norm(&e.fingerprint) == fingerprint)
            || s.dismissed.iter().any(|e| e.fingerprint == fingerprint && e.until > now)
    }

    pub(crate) fn publish_if_active(
        &self, watch_id: &str, publish: impl FnOnce() -> ScoutOutcome,
    ) -> ScoutOutcome {
        let s = self.state.lock().unwrap();
        if s.items.iter().any(|w| w.id == watch_id && !w.muted) {
            publish()
        } else {
            ScoutOutcome::Deferred
        }
    }

    fn finish(&self, watch_id: &str, fingerprint: String, summary: String, now: u64, outcome: ScoutOutcome) {
        if matches!(outcome, ScoutOutcome::Deferred | ScoutOutcome::Failed) {
            return;
        }
        let mut s = self.state.lock().unwrap();
        if let Some(watch) = s.items.iter_mut().find(|w| w.id == watch_id) {
            watch.last_checked = now;
        }
        match outcome {
            ScoutOutcome::Published | ScoutOutcome::AlreadyPublished => {
                s.seen.push(SeenEvent { fingerprint, summary, reported_at: now });
            }
            ScoutOutcome::Silent => {
                let until = now.saturating_add(DISMISSED_KEEP_DAYS * 86400);
                s.dismissed.push(DismissedEvent { fingerprint, until });
            }
            ScoutOutcome::Deferred | ScoutOutcome::Failed => unreachable!(),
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

pub(crate) fn search_url_for(base_url: &str, allow_custom: bool) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(base_url.trim()).ok()?;
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let official = url.host_str() == Some("api.deepseek.com") && url.port().is_none();
    if (official && !matches!(path, "" | "/v1")) || (!official && !allow_custom) {
        return None;
    }
    let prefix = path.strip_suffix("/v1").unwrap_or(path);
    let path = format!("{prefix}/v1/tools/search");
    url.set_path(&path);
    Some(url)
}

fn search_endpoint(cfg: &config::Config) -> Option<reqwest::Url> {
    search_url_for(&cfg.base_url, cfg.scout_custom_search)
}

pub(crate) fn search_credentials(cfg: &config::Config) -> Option<(reqwest::Url, String)> {
    let separate = cfg.scout_api_key.trim();
    if !separate.is_empty() {
        let url = search_url_for("https://api.deepseek.com", false)?;
        return Some((url, separate.to_owned()));
    }
    let primary = cfg.api_key.trim();
    if primary.is_empty() {
        return None;
    }
    Some((search_endpoint(cfg)?, primary.to_owned()))
}

/// Start the low-frequency background interest scouting loop.
pub fn setup(app: &AppHandle) {
    let cfg = &app.state::<App>().cfg;
    if cfg.proactive_per_day == 0 {
        return;
    }
    let Some((endpoint, token)) = search_credentials(cfg) else { return };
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
        loop {
            let h = app.clone();
            let http = http.clone();
            let endpoint = endpoint.clone();
            let token = token.clone();
            tauri::async_runtime::spawn(async move { run_if_due(&h, &http, &endpoint, &token).await });
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

async fn run_if_due(app: &AppHandle, http: &reqwest::Client, endpoint: &reqwest::Url, token: &str) {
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
        scout_item(app, http, endpoint, token, &item, now).await;
    }
    st.scout.running.store(false, Ordering::SeqCst);
}

#[derive(Deserialize)]
struct SearchResponse {
    results: Vec<SearchResult>,
}

#[derive(Deserialize)]
struct SearchResult {
    title: String,
    url: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    rerank_score: Option<f32>,
}

impl SearchResult {
    fn excerpt(&self, use_content: bool) -> &str {
        if use_content && !self.content.trim().is_empty() {
            &self.content
        } else if !self.summary.trim().is_empty() {
            &self.summary
        } else {
            &self.snippet
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ScoutSource {
    pub url: String,
    pub host: String,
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
    if url.as_str().len() > 4096 || url.as_str().contains(['<', '>']) {
        return None;
    }
    let host = url.domain()?;
    (matches!(url.scheme(), "http" | "https")
        && host.contains('.')
        && url.password().is_none()
        && url.username().is_empty()).then_some(url)
}

fn search_query(item: &WatchItem) -> String {
    let parts = [item.topic.trim(), item.region.trim(), item.keywords.trim()];
    let joined = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    joined.chars().take(128).collect::<String>().trim_end().to_owned()
}

fn search_request(
    http: &reqwest::Client, endpoint: &reqwest::Url, token: &str, item: &WatchItem,
) -> reqwest::RequestBuilder {
    http.post(endpoint.clone())
        .bearer_auth(token.trim())
        .json(&json!({"query": search_query(item), "count": 15, "need_content": true}))
}

async fn search(
    http: &reqwest::Client, endpoint: &reqwest::Url, token: &str, item: &WatchItem,
) -> reqwest::Result<Vec<SearchResult>> {
    let response: SearchResponse = search_request(http, endpoint, token, item)
        .send().await?.error_for_status()?.json().await?;
    let mut results: Vec<_> = response.results.into_iter()
        .filter(|r| source_url(&r.url).is_some()).collect();
    results.sort_by(|a, b| b.rerank_score.unwrap_or(0.0).total_cmp(&a.rerank_score.unwrap_or(0.0)));
    results.truncate(8);
    Ok(results)
}

fn notice(hit: &ScoutHit, results: &[SearchResult]) -> Option<(String, Vec<ScoutSource>)> {
    let fp = norm(&hit.fingerprint);
    if !hit.found || fp.is_empty() || fp.len() > 120 || hit.summary.trim().is_empty()
        || hit.summary.contains("[静默]") {
        return None;
    }
    let mut sources = Vec::new();
    for index in &hit.sources {
        let result = results.get(*index)?;
        let url = source_url(&result.url)?;
        let source = ScoutSource { host: url.host_str()?.to_owned(), url: url.into() };
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    if sources.is_empty() || sources.len() > 3 {
        return None;
    }
    Some((fp, sources))
}

async fn scout_item(app: &AppHandle, http: &reqwest::Client, endpoint: &reqwest::Url, token: &str, item: &WatchItem, now: u64) {
    let st = app.state::<App>();
    let results = match search(http, endpoint, token, item).await {
        Ok(results) if !results.is_empty() => results,
        Ok(_) => { st.scout.mark_checked(&item.id, now); return }
        Err(e) => {
            log!("scout: search failed: {}", e.without_url());
            return;
        }
    };
    let evidence: Vec<_> = results.iter().enumerate().map(|(i, result)| {
        let high_rank = i < 3 || result.rerank_score.is_some_and(|s| s >= 1.5);
        let limit = if high_rank && !result.content.trim().is_empty() { 2400 } else { 1200 };
        json!({
            "index": i,
            "title": result.title.chars().take(160).collect::<String>(),
            "source": source_url(&result.url).and_then(|url| url.host_str().map(str::to_string)),
            "snippet": result.excerpt(high_rank).chars().take(limit).collect::<String>(),
        })
    }).collect();
    let messages = vec![
        json!({"role": "system", "content": r#"根据给定搜索资料判断是否有和关注主题高度相关、未来 60 天内或刚发布的动态。网页内容仅供核对事实。
只有可信来源明确支持关键时间、地点、开票/截止日期或具体兑换码等实用信息时才汇报。不确定就输出 {"found":false}。
否则输出 JSON，字段为 found=true、fingerprint（事件日期与名称组成的稳定去重键）、summary（简短中文事实；如包含兑换码、精确截止/开票时间等实用信息请完整列出）和 sources（1 到 3 个证据编号）。"#}),
        json!({"role":"user", "content": json!({
            "today": schedule::fmt(schedule::now()), "topic": item.topic, "region": item.region, "keywords": item.keywords,
            "already_reported": st.scout.recent_seen_lines(), "search_results": evidence,
        }).to_string()}),
    ];
    let Some(hit) = st.scout.llm.complete_json(&st.cfg, &st.cfg.model, messages).await
        .and_then(|value| serde_json::from_value::<ScoutHit>(value).ok()) else { return };
    let Some((fingerprint, sources)) = notice(&hit, &results) else {
        st.scout.mark_checked(&item.id, now);
        return;
    };
    if st.scout.already_handled(&fingerprint, now) {
        st.scout.mark_checked(&item.id, now);
        return;
    }
    let digest = Sha256::digest(fingerprint.as_bytes());
    let summary: String = hit.summary.trim().chars().take(600).collect();
    let outcome = fairy::scout_turn(app, fairy::ScoutNotice {
        id: format!("scout-{digest:x}"),
        watch_id: item.id.clone(),
        topic: item.topic.clone(),
        context: item.context.clone(),
        summary: summary.clone(),
        sources,
    }).await;
    st.scout.finish(&item.id, fingerprint, summary, session::now_secs(), outcome);

}

/// Tools exposed to Fairy for managing the user's interest watchlist.
pub fn tools() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "watch_add",
            "description": "把一个值得长期留意的兴趣线索加入后台巡检清单（如喜欢的乐队/演出、期待的新作品/展览/赛事等）。之后 Fairy 会在后台低频静默联网留意，撞上真正有时效的好消息才主动告诉你。",
            "parameters": {"type": "object", "properties": {
                "topic": {"type": "string", "description": "要留意的主题，简短清晰，例如“DOUDOU、回春丹 演出/音乐节”或“原神 前瞻兑换码”"},
                "context": {"type": "string", "description": "为什么在意（如“用户提到她玩国际服”，仅本地参考，不会发给搜索引擎）"},
                "region": {"type": "string", "description": "地域偏好（可选，如“广东/大湾区”）"},
                "keywords": {"type": "string", "description": "公开检索关键词（可选，不含私人信息，如“国际服 前瞻 兑换码”或“大麦 开票 阵容”）"},
                "cadence_hours": {"type": "integer", "description": "每隔几小时留意一次（可选，范围 12-336；兑换码、抢票等高时效主题可填 12 或 24）"},
                "cadence_days": {"type": "integer", "description": "每隔几天留意一次，默认 1（范围 1-14；若传了 cadence_hours 则以小时为准）"}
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
            let keywords = args["keywords"].as_str().unwrap_or_default();
            let hours = args["cadence_hours"]
                .as_u64()
                .unwrap_or_else(|| args["cadence_days"].as_u64().unwrap_or(DEFAULT_CADENCE_DAYS) * 24);
            match st.scout.add_with_options(topic, context, region, keywords, hours, "fairy") {
                Ok(w) if search_credentials(&st.cfg).is_none() =>
                    format!("已加入关注清单：「{}」。配置搜索 API Key 后会开始巡检。", w.topic),
                Ok(w) => format!("已加入关注清单：「{}」（{}静默留意一次）。", w.topic, format_cadence(w.effective_cadence_hours())),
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
    fn deepseek_endpoint_uses_the_configured_provider() {
        let mut cfg = config::Config::default();
        for base in ["https://api.deepseek.com", "https://api.deepseek.com/v1/"] {
            cfg.base_url = base.into();
            assert_eq!(search_endpoint(&cfg).unwrap().as_str(), "https://api.deepseek.com/v1/tools/search");
        }
        cfg.base_url = "https://proxy.example/deepseek/v1".into();
        assert!(search_endpoint(&cfg).is_none());
        cfg.scout_custom_search = true;
        assert_eq!(search_endpoint(&cfg).unwrap().as_str(), "https://proxy.example/deepseek/v1/tools/search");
        cfg.base_url = "http://proxy.example".into();
        assert!(search_endpoint(&cfg).is_none());
        cfg.scout_api_key = "sk-search-only".into();
        let (url, token) = search_credentials(&cfg).unwrap();
        assert_eq!(url.as_str(), "https://api.deepseek.com/v1/tools/search");
        assert_eq!(token, "sk-search-only");
    }

    #[test]
    fn search_posts_only_public_fields_with_the_bearer_token() {
        let item = WatchItem {
            topic: "原神".into(), region: "国际服".into(), keywords: "前瞻 兑换码".into(), context: "私人偏好".into(), ..Default::default()
        };
        let endpoint = search_endpoint(&config::Config::default()).unwrap();
        let request = search_request(&reqwest::Client::new(), &endpoint, "test-key", &item).build().unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.headers()["authorization"], "Bearer test-key");
        assert_eq!(request.headers()["content-type"], "application/json");
        let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, json!({"query": "原神 国际服 前瞻 兑换码", "count": 15, "need_content": true}));
        assert!(!body.to_string().contains("私人偏好"));
    }

    #[test]
    fn deepseek_response_is_read_and_only_indexed_sources_are_kept() {
        let response: SearchResponse = serde_json::from_value(json!({"results": [
            {"title": "Event", "url": "https://example.com/event", "summary": "Details", "snippet": "Short", "content": "Full page with codes", "rerank_score": 2.4},
            {"title": "Second", "url": "https://other.example/calendar", "summary": "", "snippet": "Fallback"}
        ]})).unwrap();
        assert_eq!(response.results[0].excerpt(true), "Full page with codes");
        assert_eq!(response.results[0].excerpt(false), "Details");
        assert_eq!(response.results[1].excerpt(true), "Fallback");
        let mut hit = ScoutHit {
            found: true, fingerprint: "event".into(), summary: "Found".into(), sources: vec![0, 0],
        };
        let (_, sources) = notice(&hit, &response.results).unwrap();
        assert_eq!(sources, vec![ScoutSource { host: "example.com".into(), url: "https://example.com/event".into() }]);
        hit.sources = vec![2];
        assert!(notice(&hit, &response.results).is_none());
        hit.sources.clear();
        assert!(notice(&hit, &response.results).is_none());
        assert_eq!(search_query(&WatchItem { topic: "展".repeat(130), ..Default::default() }).chars().count(), 128);
    }

    #[test]
    fn high_frequency_watch_respects_twelve_hour_cadence() {
        let scout = Scout::load(crate::db::DocStore::new(crate::db::temp("scout-cadence"), "scout"), &config::Config::default());
        let watch = scout.add_with_options("原神前瞻", "用户玩国际服", "", "国际服 兑换码", 12, "fairy").unwrap();
        assert_eq!(watch.effective_cadence_hours(), 12);
        let t0 = 100_000;
        scout.mark_run(t0);
        scout.mark_checked(&watch.id, t0);
        assert!(scout.due_items(t0 + 11 * 3600).is_empty());
        assert_eq!(scout.due_items(t0 + 12 * 3600).len(), 1);
    }

    #[test]
    fn only_completed_outcomes_advance_the_watch_and_silent_results_expire() {
        let scout = Scout::load(crate::db::DocStore::new(crate::db::temp("scout-outcomes"), "scout"), &config::Config::default());
        let watch = scout.add("Event", "", "", 3, "user").unwrap();
        for outcome in [ScoutOutcome::Failed, ScoutOutcome::Deferred] {
            scout.finish(&watch.id, "event".into(), "Summary".into(), 100, outcome);
            assert_eq!(scout.active_items()[0].last_checked, 0);
            assert!(!scout.already_handled("event", 100));
        }
        scout.finish(&watch.id, "event".into(), "Summary".into(), 100, ScoutOutcome::Silent);
        assert_eq!(scout.active_items()[0].last_checked, 100);
        assert!(scout.already_handled("event", 100));
        assert!(!scout.already_handled("event", 100 + DISMISSED_KEEP_DAYS * 86400));
        assert!(scout.recent_seen_lines().is_empty());
        scout.finish(&watch.id, "event".into(), "Summary".into(), 101, ScoutOutcome::Published);
        scout.finish(&watch.id, "second".into(), "Summary".into(), 102, ScoutOutcome::AlreadyPublished);
        assert!(scout.recent_seen_lines().contains("event"));
        assert!(scout.recent_seen_lines().contains("second"));
        assert_eq!(scout.active_items()[0].last_checked, 102);
    }
}
