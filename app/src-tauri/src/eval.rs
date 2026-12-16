//! Memory benchmarks, run headless:
//!
//! ```text
//! cargo run --release --example memeval -- longmemeval --data eval/data/longmemeval_s_cleaned.json --n 100 --out eval/runs/lme-base.jsonl --variant base
//! cargo run --release --example memeval -- locomo --data eval/data/locomo10.json --out eval/runs/locomo-base.jsonl
//! cargo run --release --example memeval -- summary eval/runs/lme-base.jsonl
//! cargo run --release --example memeval -- diagnose eval/runs/lme-facts.diag.jsonl
//! ```
//!
//! `--split dev` (default) and `--split test` are disjoint question sets of the same
//! makeup: look at failures and tune on dev only; report on test. `--ids FILE` runs
//! only some of the split's questions, for a quick check before a full run: a file
//! of ids (one per line), or any JSONL with an "id" field (results: the wrong ones;
//! a `diagnose` stages file: all, or with `--stage merge` only that stage's). Each run also
//! writes `<out>.diag.jsonl`: per question, the evidence turns, the facts extracted
//! from the evidence sessions and what the merge step decided about them, what they
//! became by question time, the facts attached to the question, and every tool call
//! with its result. `diagnose` has the model label each wrong answer by the stage
//! that failed (extraction, merge, retrieval, reasoning, reference).
//!
//! Each benchmark history is replayed through the app's own memory path: every
//! session becomes a conversation (dated as in the data, via the replay clock), is
//! stored and indexed, carded by the model and embedded locally. The question is then
//! answered the way the quick path answers (same system prompt, profile, memory tools
//! and round limit) at the question's date, and a model judges the answer against the
//! reference. Scores compare versions of this app; they are not comparable with
//! published numbers (different judge, Chinese-first prompts).

use crate::config::Config;
use crate::db::Db;
use crate::embed::Embedder;
use crate::llm::{self, ToolCall};
use crate::memory::{self, Memory};
use crate::session::{self, Conversation, Turn};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Model calls in flight at once (default; `--calls`).
const PARALLEL_CALLS: usize = 64;

struct Ctx {
    cfg: Config,
    http: reqwest::Client,
    base: Embedder,
    calls: tokio::sync::Semaphore,
    /// Answers run one at a time: they set the replay clock.
    clock: tokio::sync::Mutex<()>,
    /// Embedding is CPU-bound and already multi-threaded: one batch at a time.
    cpu: Mutex<()>,
    out: Mutex<std::fs::File>,
    diag: Mutex<std::fs::File>,
    work: PathBuf,
    /// Cards reused from the cache this run.
    cached: std::sync::atomic::AtomicUsize,
}

/// One past session to replay.
struct Session {
    /// The dataset's id for it.
    sid: String,
    at: u64,
    turns: Vec<(String, String)>,
}

/// What a replay left behind, for the diagnostics.
struct Ingested {
    mem: Memory,
    /// Conversation id by session id.
    conv_of: std::collections::HashMap<String, String>,
    /// What the merge step decided, by conversation.
    decisions: std::collections::HashMap<String, Vec<crate::facts::Decision>>,
}

/// How a question was answered.
#[derive(Default)]
struct Trace {
    answer: String,
    /// Facts attached to the question.
    injected: Vec<String>,
    /// (call, result) for each tool call.
    tools: Vec<(String, String)>,
}

/// One evidence turn: (session id, date, text).
type Evidence = Vec<(String, u64, String)>;

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let cmd = args.first().cloned().unwrap_or_default();
    if cmd == "summary" {
        for f in &args[1..] {
            summary(Path::new(f));
        }
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let app_dir = PathBuf::from(flag("--config").unwrap_or(format!("{home}/Library/Application Support/com.rikka.agent")));
    let cfg = Config::load(&app_dir);
    if cmd == "ping" {
        // One background call, timed: checks the API path the harness uses.
        tauri::async_runtime::block_on(async {
            let t = std::time::Instant::now();
            let mut msgs = vec![json!({"role": "system", "content": "只输出 JSON：{\"ok\": true}"}), json!({"role": "user", "content": "ping"})];
            // `ping card DATA`: one real card request, from the first question's first session.
            if let Some(data) = flag("card") {
                let all: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&data).expect("data")).expect("json");
                let mut c = Conversation::new("chat");
                // Several sessions in one: a large request, like the long cards.
                let n: usize = flag("sessions").and_then(|v| v.parse().ok()).unwrap_or(1);
                c.turns = (0..n)
                    .flat_map(|i| pair_turns(&all[0]["haystack_sessions"][i]))
                    .map(|(q, a)| Turn { question: q, answer: a, model: String::new(), context: None, steps: Vec::new(), messages: Vec::new(), started_ms: None, dur_ms: None, screen: false, memory: Vec::new() })
                    .collect();
                let text = memory::card_text(&c, "");
                println!("card prompt: {} chars", text.chars().count());
                msgs = memory::card_prompt(&text);
            }
            // `parallel N`: N copies at once, each with its own client (as the harness does).
            let n: usize = flag("parallel").and_then(|v| v.parse().ok()).unwrap_or(1);
            let cfg2 = &cfg;
            let results = futures_util::future::join_all((0..n).map(|_| {
                let msgs = msgs.clone();
                async move {
                    let t = std::time::Instant::now();
                    let v = crate::llm::Llm::new(cfg2).complete_json(cfg2, &cfg2.model, msgs).await;
                    (v.is_some(), t.elapsed().as_secs_f64())
                }
            }))
            .await;
            let ok = results.iter().filter(|r| r.0).count();
            let times: Vec<u64> = results.iter().map(|r| r.1 as u64).collect();
            println!("{ok}/{n} ok in {:.1}s; each: {times:?}", t.elapsed().as_secs_f64());
        });
        return;
    }
    if cmd == "diagnose" {
        // The file is the argument that is not a flag or a flag's value.
        let file = args.iter().enumerate().skip(1).find(|(i, a)| !a.starts_with("--") && !args[i - 1].starts_with("--")).map(|(_, a)| a.clone());
        let path = PathBuf::from(file.expect("diag file"));
        tauri::async_runtime::block_on(diagnose(&cfg, &path));
        return;
    }
    if cmd != "longmemeval" && cmd != "locomo" {
        eprintln!("usage: memeval longmemeval|locomo --data FILE --out FILE [--split dev|test] [--n N] [--jobs J] [--variant base] [--config DIR] | summary FILE... | diagnose DIAG");
        std::process::exit(2);
    }
    let test = match flag("--split").as_deref() {
        None | Some("dev") => false,
        Some("test") => true,
        Some(other) => panic!("--split {other}: dev or test"),
    };
    let out_path = PathBuf::from(flag("--out").expect("--out"));
    let data = PathBuf::from(flag("--data").expect("--data"));
    let n: usize = flag("--n").and_then(|v| v.parse().ok()).unwrap_or(100);
    let jobs: usize = flag("--jobs").and_then(|v| v.parse().ok()).unwrap_or(8);
    // "base": memory as it was before the facts layer.
    crate::facts::set_enabled(flag("--variant").as_deref() != Some("base"));
    let calls: usize = flag("--calls").and_then(|v| v.parse().ok()).unwrap_or(PARALLEL_CALLS);
    if let Some(dir) = out_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let done = done_ids(&out_path);
    let only: Option<HashSet<String>> = flag("--ids").map(|f| pick_ids(Path::new(&f), flag("--stage").as_deref()));
    if let Some(o) = &only {
        eprintln!("running only {} chosen questions", o.len());
    }
    let only = only.as_ref();
    let out = std::fs::OpenOptions::new().create(true).append(true).open(&out_path).expect("output file");
    let diag = std::fs::OpenOptions::new().create(true).append(true).open(out_path.with_extension("diag.jsonl")).expect("diag file");
    let work = out_path.with_extension("work");
    let _ = std::fs::remove_dir_all(&work);
    let ctx = Ctx {
        http: reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(300)).build().expect("http"),
        // The app's downloaded model, whichever config the run uses (`--models` to override).
        base: Embedder::new(PathBuf::from(
            flag("--models").unwrap_or(format!("{home}/Library/Application Support/com.rikka.agent/models")),
        )),
        cfg,
        calls: tokio::sync::Semaphore::new(calls),
        clock: tokio::sync::Mutex::new(()),
        cpu: Mutex::new(()),
        out: Mutex::new(out),
        diag: Mutex::new(diag),
        work,
        cached: Default::default(),
    };
    tauri::async_runtime::block_on(async {
        ctx.base.ensure_model().await.expect("embedding model");
        if cmd == "longmemeval" {
            longmemeval(&ctx, &data, n, test, jobs, &done, only).await;
        } else {
            locomo(&ctx, &data, test, jobs, &done, only).await;
        }
    });
    let _ = std::fs::remove_dir_all(&ctx.work);
    eprintln!("cards reused from the cache: {}", ctx.cached.load(std::sync::atomic::Ordering::Relaxed));
    summary(&out_path);
}

/// The questions an `--ids` file names (see the module doc).
fn pick_ids(path: &Path, stage: Option<&str>) -> HashSet<String> {
    let text = std::fs::read_to_string(path).expect("--ids file");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|l| match serde_json::from_str::<Value>(l) {
            Ok(v) if v.is_object() => {
                let wrong = v["correct"].as_bool() != Some(true);
                let staged = stage.is_none_or(|st| v["stage"].as_str() == Some(st));
                (wrong && staged).then(|| v["id"].as_str().map(str::to_string)).flatten()
            }
            _ => Some(l.to_string()),
        })
        .collect()
}

fn done_ids(path: &Path) -> HashSet<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["id"].as_str().map(str::to_string))
        .collect()
}

// ---- LongMemEval ----

async fn longmemeval(ctx: &Ctx, data: &Path, n: usize, test: bool, jobs: usize, done: &HashSet<String>, only: Option<&HashSet<String>>) {
    let all: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(data).expect("data")).expect("json");
    // A stratified, evenly spaced subset: every question type keeps its share. The
    // test split takes the same number per type from the questions dev did not.
    let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for q in &all {
        groups.entry(lme_type(q)).or_default().push(q);
    }
    let mut picked: Vec<&Value> = Vec::new();
    for qs in groups.values() {
        let k = ((n * qs.len()) as f64 / all.len() as f64).round().max(1.0) as usize;
        let dev: Vec<usize> = (0..k.min(qs.len())).map(|i| i * qs.len() / k).collect();
        if !test {
            picked.extend(dev.iter().map(|&i| qs[i]));
        } else {
            let rest: Vec<&Value> = (0..qs.len()).filter(|i| !dev.contains(i)).map(|i| qs[i]).collect();
            let k = k.min(rest.len());
            // Offset by half a step so test does not sit next to dev.
            picked.extend((0..k).map(|i| rest[(2 * i + 1) * rest.len() / (2 * k)]));
        }
    }
    let id_of = |q: &Value| q["question_id"].as_str().unwrap_or_default().to_string();
    if let Some(o) = only {
        let outside = o.iter().filter(|id| !picked.iter().any(|q| id_of(q) == **id)).count();
        if outside > 0 {
            eprintln!("{outside} chosen questions are not in this split: skipped");
        }
    }
    let todo: Vec<&Value> = picked.into_iter().filter(|q| !done.contains(&id_of(q)) && only.is_none_or(|o| o.contains(&id_of(q)))).collect();
    eprintln!("longmemeval: {} questions to run", todo.len());
    futures_util::stream::iter(todo)
        .map(|q| async move {
            let id = q["question_id"].as_str().unwrap_or_default().to_string();
            let mut sessions: Vec<Session> = Vec::new();
            let mut evidence: Evidence = Vec::new();
            let sids = q["haystack_session_ids"].as_array().cloned().unwrap_or_default();
            for ((s, d), sid) in q["haystack_sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .zip(q["haystack_dates"].as_array().into_iter().flatten())
                .zip(sids.iter())
            {
                let sid = sid.as_str().unwrap_or_default().to_string();
                let at = lme_time(d.as_str().unwrap_or_default());
                for m in s.as_array().into_iter().flatten().filter(|m| m["has_answer"].as_bool() == Some(true)) {
                    let text = format!("{}: {}", m["role"].as_str().unwrap_or_default(), m["content"].as_str().unwrap_or_default());
                    evidence.push((sid.clone(), at, text));
                }
                sessions.push(Session { sid, at, turns: pair_turns(s) });
            }
            // Sessions the answer is in, even when no single turn is marked.
            for a in q["answer_session_ids"].as_array().into_iter().flatten().filter_map(|a| a.as_str()) {
                if !evidence.iter().any(|e| e.0 == a) {
                    if let Some(s) = sessions.iter().find(|s| s.sid == a) {
                        evidence.push((a.to_string(), s.at, "(no single turn marked)".into()));
                    }
                }
            }
            let asked = lme_time(q["question_date"].as_str().unwrap_or_default());
            let kind = lme_type(q);
            let question = q["question"].as_str().unwrap_or_default();
            let gold = text_of(&q["answer"]);
            run_one(ctx, &id, &kind, question, &gold, &sessions, &evidence, asked).await;
        })
        .buffer_unordered(jobs)
        .collect::<Vec<_>>()
        .await;
}

fn lme_type(q: &Value) -> String {
    let t = q["question_type"].as_str().unwrap_or_default();
    if q["question_id"].as_str().unwrap_or_default().ends_with("_abs") { format!("{t}_abs") } else { t.to_string() }
}

/// "2023/05/20 (Sat) 02:21", local time.
fn lme_time(s: &str) -> u64 {
    local_secs(chrono::NaiveDateTime::parse_from_str(s.trim(), "%Y/%m/%d (%a) %H:%M").ok())
}

/// User/assistant messages paired into turns (a user message without a reply is a
/// turn with an empty answer).
fn pair_turns(session: &Value) -> Vec<(String, String)> {
    let mut turns: Vec<(String, String)> = Vec::new();
    for m in session.as_array().into_iter().flatten() {
        let text = m["content"].as_str().unwrap_or_default().to_string();
        match m["role"].as_str() {
            Some("user") => turns.push((text, String::new())),
            _ => match turns.last_mut() {
                Some(t) if t.1.is_empty() => t.1 = text,
                _ => turns.push((String::new(), text)),
            },
        }
    }
    turns
}

// ---- LoCoMo ----

async fn locomo(ctx: &Ctx, data: &Path, test: bool, jobs: usize, done: &HashSet<String>, only: Option<&HashSet<String>>) {
    let all: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(data).expect("data")).expect("json");
    // Dev: the even-numbered conversations; test: the odd ones.
    for sample in all.iter().enumerate().filter(|(i, _)| (i % 2 == 1) == test).map(|(_, s)| s) {
        let sid = sample["sample_id"].as_str().unwrap_or_default().to_string();
        let conv = &sample["conversation"];
        let mut sessions: Vec<(usize, Session)> = Vec::new();
        // Each message by its dialogue id ("D3:5"): (session id, text), for evidence.
        let mut by_dia: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
        for (k, v) in conv.as_object().into_iter().flatten() {
            let Some(num) = k.strip_prefix("session_").and_then(|n| n.parse::<usize>().ok()) else { continue };
            let at = locomo_time(conv[format!("session_{num}_date_time")].as_str().unwrap_or_default());
            let msgs: Vec<String> = v
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| {
                    let mut t = format!("{}: {}", m["speaker"].as_str().unwrap_or_default(), m["text"].as_str().unwrap_or_default());
                    if let Some(c) = m["blip_caption"].as_str() {
                        t += &format!(" [shares a photo: {c}]");
                    }
                    t
                })
                .collect();
            let sess_id = format!("{sid}-s{num}");
            for (m, t) in v.as_array().into_iter().flatten().zip(&msgs) {
                if let Some(d) = m["dia_id"].as_str() {
                    by_dia.insert(d.to_string(), (sess_id.clone(), t.clone()));
                }
            }
            let turns = msgs.chunks(2).map(|p| (p[0].clone(), p.get(1).cloned().unwrap_or_default())).collect();
            sessions.push((num, Session { sid: sess_id, at, turns }));
        }
        sessions.sort_by_key(|s| s.0);
        let sessions: Vec<Session> = sessions.into_iter().map(|s| s.1).collect();
        // Questions are asked the day after the last session. Category 5 (adversarial,
        // no reference answer) is left out, as is usual.
        let asked = sessions.iter().map(|s| s.at).max().unwrap_or(0) + 86400;
        let qs: Vec<(String, &Value)> = sample["qa"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, q)| q["category"].as_u64() != Some(5))
            .map(|(i, q)| (format!("{sid}-q{i}"), q))
            .filter(|(id, _)| !done.contains(id) && only.is_none_or(|o| o.contains(id)))
            .collect();
        if qs.is_empty() {
            continue;
        }
        eprintln!("locomo {sid}: {} sessions, {} questions", sessions.len(), qs.len());
        let Some(ing) = ingest(ctx, &sid, &sessions).await else { continue };
        let at_of: std::collections::HashMap<&str, u64> = sessions.iter().map(|s| (s.sid.as_str(), s.at)).collect();
        // One clock for the whole sample: answers may run side by side.
        session::set_clock(asked);
        futures_util::stream::iter(qs)
            .map(|(id, q)| {
                let (ing, by_dia, at_of) = (&ing, &by_dia, &at_of);
                async move {
                    let kind = match q["category"].as_u64() {
                        Some(1) => "multi-hop",
                        Some(2) => "temporal",
                        Some(3) => "open-domain",
                        _ => "single-hop",
                    };
                    let question = q["question"].as_str().unwrap_or_default();
                    let gold = text_of(&q["answer"]);
                    let evidence: Evidence = q["evidence"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|d| by_dia.get(d.as_str()?))
                        .map(|(s, t)| (s.clone(), at_of.get(s.as_str()).copied().unwrap_or(0), t.clone()))
                        .collect();
                    let trace = answer(ctx, &ing.mem, question, asked).await;
                    let correct = judge(ctx, kind, question, &gold, &trace.answer).await;
                    record(ctx, &id, kind, question, &gold, &trace, correct, ing, &evidence);
                }
            })
            .buffer_unordered(jobs * 4)
            .collect::<Vec<_>>()
            .await;
        session::set_clock(0);
        let _ = std::fs::remove_dir_all(ctx.work.join(&sid));
    }
}

/// "1:56 pm on 8 May, 2023", local time.
fn locomo_time(s: &str) -> u64 {
    let s = s.trim().replace("am", "AM").replace("pm", "PM");
    let t = ["%I:%M %p on %d %B, %Y", "%l:%M %p on %e %B, %Y"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(&s, f).ok());
    local_secs(t)
}

// ---- shared ----

fn local_secs(t: Option<chrono::NaiveDateTime>) -> u64 {
    t.and_then(|t| t.and_local_timezone(chrono::Local).earliest()).map(|t| t.timestamp().max(0) as u64).unwrap_or(0)
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Replay `sessions` into a fresh memory (its own database under the work dir).
async fn ingest(ctx: &Ctx, name: &str, sessions: &[Session]) -> Option<Ingested> {
    let dir = ctx.work.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    let db = Arc::new(Db::open(&dir.join("rikka.db")).ok()?);
    let embedder = Arc::new(ctx.base.fork());
    let mem = Memory::new(dir.join("memory"), db.clone(), embedder.clone());
    let mut conv_of = std::collections::HashMap::new();
    let convs: Vec<Conversation> = sessions
        .iter()
        .filter(|s| !s.turns.is_empty())
        .map(|s| {
            let mut c = Conversation::new("chat");
            conv_of.insert(s.sid.clone(), c.id.clone());
            c.updated_at = s.at;
            c.turns = s
                .turns
                .iter()
                .map(|(q, a)| Turn {
                    question: q.clone(),
                    answer: a.clone(),
                    model: String::new(),
                    context: None,
                    steps: Vec::new(),
                    messages: Vec::new(),
                    started_ms: None,
                    dur_ms: None,
                    screen: false,
                    memory: Vec::new(),
                })
                .collect();
            c
        })
        .collect();
    let rows: Vec<(String, u64, String)> =
        convs.iter().filter_map(|c| serde_json::to_string(c).ok().map(|j| (c.id.clone(), c.updated_at, j))).collect();
    db.put_conversations(&rows);
    for c in &convs {
        session::index_turns(&db, c);
    }
    // Cards (and the facts that come with them), as the app makes them when a
    // conversation is archived.
    let mut found: Vec<(u64, String, Vec<crate::facts::Fact>)> = futures_util::stream::iter(convs.iter())
        .map(|c| {
            let mem = &mem;
            async move {
                let text = memory::card_text(c, "");
                // A session that fails to card drops out of memory and skews the score:
                // keep trying (rate limits pass), and say so if it still fails.
                for attempt in 0..8u64 {
                    let got = card_json(ctx, memory::card_prompt(&text)).await;
                    match &got {
                        Some(v) => match memory::card_from(&c.id, c, "", v) {
                            Some(card) => {
                                mem.put_card(card);
                                return (c.updated_at, c.id.clone(), crate::facts::parse(v, &c.id, c.updated_at));
                            }
                            None => eprintln!("{name}: card attempt {attempt}: reply had no title: {}", v.to_string().chars().take(200).collect::<String>()),
                        },
                        None => eprintln!("{name}: card attempt {attempt}: no reply"),
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(15 * (attempt + 1))).await;
                }
                eprintln!("{name}: CARDING FAILED for a session");
                (c.updated_at, c.id.clone(), Vec::new())
            }
        })
        .buffer_unordered(64)
        .collect::<Vec<_>>()
        .await;
    // Vectors for every turn and card.
    let (db2, emb2) = (db.clone(), embedder.clone());
    let cpu = &ctx.cpu;
    let r = tokio::task::block_in_place(|| {
        let _g = cpu.lock().unwrap();
        loop {
            match emb2.embed_pending(&db2, 32) {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(e) => break Err(e),
            }
        }
    });
    if let Err(e) = r {
        eprintln!("{name}: embedding failed: {e}");
    }
    embedder.reload(&db);
    // Facts join the store in the order they were learned, each conversation's
    // reconciled against everything before it (and embedded before the next).
    found.sort_by_key(|f| f.0);
    let llm = crate::llm::Llm::new(&ctx.cfg);
    let mut decisions = std::collections::HashMap::new();
    for (_, conv, facts) in found {
        if facts.is_empty() {
            continue;
        }
        {
            let _permit = ctx.calls.acquire().await;
            decisions.insert(conv, crate::facts::absorb(&mem, &llm, &ctx.cfg, facts).await);
        }
        let (db2, emb2) = (db.clone(), embedder.clone());
        tokio::task::block_in_place(|| {
            let _g = cpu.lock().unwrap();
            while let Ok(n) = emb2.embed_pending(&db2, 32) {
                if n == 0 {
                    break;
                }
            }
        });
        embedder.reload(&db);
    }
    Some(Ingested { mem, conv_of, decisions })
}

#[allow(clippy::too_many_arguments)]
async fn run_one(ctx: &Ctx, id: &str, kind: &str, question: &str, gold: &str, sessions: &[Session], evidence: &Evidence, asked: u64) {
    let started = std::time::Instant::now();
    let Some(ing) = ingest(ctx, id, sessions).await else { return };
    let trace = {
        let _g = ctx.clock.lock().await;
        session::set_clock(asked);
        let r = answer(ctx, &ing.mem, question, asked).await;
        session::set_clock(0);
        r
    };
    let correct = judge(ctx, kind, question, gold, &trace.answer).await;
    record(ctx, id, kind, question, gold, &trace, correct, &ing, evidence);
    eprintln!("{id} [{kind}] {} in {:.0}s", if correct { "ok" } else { "WRONG" }, started.elapsed().as_secs_f64());
    drop(ing);
    let _ = std::fs::remove_dir_all(ctx.work.join(id));
}

/// The result line, and the diagnostics line.
#[allow(clippy::too_many_arguments)]
fn record(ctx: &Ctx, id: &str, kind: &str, question: &str, gold: &str, trace: &Trace, correct: bool, ing: &Ingested, evidence: &Evidence) {
    let tools: Vec<&String> = trace.tools.iter().map(|t| &t.0).collect();
    let line = json!({"id": id, "type": kind, "question": question, "gold": gold, "answer": trace.answer, "tools": tools, "correct": correct});
    let _ = writeln!(ctx.out.lock().unwrap(), "{line}");
    // Per evidence session: what was extracted and decided, and what the facts are now.
    let mut seen = HashSet::new();
    let sessions: Vec<Value> = evidence
        .iter()
        .filter(|e| seen.insert(e.0.clone()))
        .map(|(sid, at, _)| {
            let conv = ing.conv_of.get(sid).cloned().unwrap_or_default();
            let decided = ing.decisions.get(&conv).cloned().unwrap_or_default();
            let now: Vec<Value> = ing
                .mem
                .db()
                .facts_from(&conv)
                .iter()
                .map(|f| json!({"id": f.id, "text": f.text, "happened": f.happened, "ended": f.until.map(memory::day), "replaced_by": f.replaced_by}))
                .collect();
            let replacements: Vec<Value> = ing
                .mem
                .db()
                .facts(&ing.mem.db().facts_from(&conv).iter().filter_map(|f| f.replaced_by).collect::<Vec<_>>())
                .iter()
                .map(|f| json!({"id": f.id, "text": f.text, "happened": f.happened}))
                .collect();
            json!({"session": sid, "date": memory::day(*at), "decisions": decided, "facts_now": now, "replaced_by": replacements})
        })
        .collect();
    let ev: Vec<Value> = evidence.iter().map(|(s, at, t)| json!({"session": s, "date": memory::day(*at), "text": t.chars().take(800).collect::<String>()})).collect();
    let tools: Vec<Value> = trace.tools.iter().map(|(c, r)| json!({"call": c, "result": r.chars().take(3000).collect::<String>()})).collect();
    let diag = json!({
        "id": id, "type": kind, "question": question, "gold": gold, "answer": trace.answer, "correct": correct,
        "evidence": ev, "evidence_sessions": sessions, "injected": trace.injected, "tools": tools,
    });
    let _ = writeln!(ctx.diag.lock().unwrap(), "{diag}");
}

/// Answer like the quick path: same system prompt, profile and memory tools, the
/// time noted on the question, at most `MAX_MEMORY_ROUNDS` tool rounds.
async fn answer(ctx: &Ctx, mem: &Memory, question: &str, now: u64) -> Trace {
    let mut system = session::SYSTEM_PROMPT.to_string();
    let block = memory::profile_block(&mem.profile());
    if !block.is_empty() {
        system += "\n\n";
        system += &block;
    }
    let when = chrono::DateTime::from_timestamp(now as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M（%a）").to_string())
        .unwrap_or_default();
    let facts = mem.related_facts(question, crate::facts::RELATED);
    let related = crate::facts::block(&facts);
    let user = if related.is_empty() { format!("（现在是 {when}）\n{question}") } else { format!("（现在是 {when}）\n{question}\n\n{related}") };
    let mut msgs = vec![json!({"role": "system", "content": system}), json!({"role": "user", "content": user})];
    let mut trace = Trace { injected: facts.iter().map(|f| f.line()).collect(), ..Default::default() };
    for round in 0..=crate::MAX_MEMORY_ROUNDS {
        let tools = (round < crate::MAX_MEMORY_ROUNDS).then(|| Value::Array(memory::tools()));
        let Some(msg) = chat(ctx, &msgs, tools).await else {
            trace.answer = "（调用失败）".into();
            return trace;
        };
        let content = msg["content"].as_str().unwrap_or_default().to_string();
        let calls: Vec<ToolCall> = msg["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| ToolCall {
                id: c["id"].as_str().unwrap_or_default().into(),
                name: c["function"]["name"].as_str().unwrap_or_default().into(),
                args: c["function"]["arguments"].as_str().unwrap_or_default().into(),
                extra_content: (!c["extra_content"].is_null()).then(|| c["extra_content"].clone()),
            })
            .collect();
        if calls.is_empty() {
            trace.answer = content;
            return trace;
        }
        msgs.push(llm::tool_call_message(&calls, &content, msg["reasoning_content"].as_str().unwrap_or_default()));
        for c in &calls {
            let (result, _) = crate::run_memory_tool(mem, c, "");
            msgs.push(json!({"role": "tool", "tool_call_id": c.id, "content": result}));
            trace.tools.push((format!("{}({})", c.name, c.args), result));
        }
    }
    trace.answer = "（没有回答）".into();
    trace
}

/// One chat completion (non-streamed); the assistant message.
async fn chat(ctx: &Ctx, msgs: &[Value], tools: Option<Value>) -> Option<Value> {
    let mut body = json!({"model": ctx.cfg.model, "messages": msgs});
    llm::set_effort(&mut body, &ctx.cfg.base_url, &ctx.cfg.effort);
    if let Some(t) = tools {
        body["tools"] = t;
    }
    let _permit = ctx.calls.acquire().await;
    let url = format!("{}/chat/completions", ctx.cfg.base_url.trim_end_matches('/'));
    let (http, key) = (ctx.http.clone(), ctx.cfg.api_key.clone());
    // Its own task, as in `ctx_json`.
    tokio::spawn(async move {
        for attempt in 0..6u64 {
            match http.post(&url).bearer_auth(&key).json(&body).send().await {
                Ok(r) if r.status().is_success() => {
                    if let Ok(v) = r.json::<Value>().await {
                        return Some(v["choices"][0]["message"].clone());
                    }
                }
                Ok(r) => eprintln!("api {}", r.status()),
                Err(e) => eprintln!("api: {e}"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(2 << attempt)).await;
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Where card replies are kept between runs (see `card_json`).
fn cache_dir() -> PathBuf {
    PathBuf::from("eval/runs/cache/cards")
}

/// A card (and its facts) for a conversation: reused from an earlier run when the
/// request is exactly the same (model and full prompt, so any change to the card or
/// extraction prompt misses), else asked for and kept. Cards are most of a run's
/// calls; a reused one is also the same sample, so runs that differ only after
/// carding compare without carding noise.
async fn card_json(ctx: &Ctx, msgs: Vec<Value>) -> Option<Value> {
    use sha2::Digest;
    let key = format!("{:x}", sha2::Sha256::digest(serde_json::to_string(&json!([ctx.cfg.model, msgs])).unwrap_or_default().as_bytes()));
    let path = cache_dir().join(format!("{key}.json"));
    if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        ctx.cached.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Some(v);
    }
    let v = {
        let _permit = ctx.calls.acquire().await;
        ctx_json(ctx, msgs).await?
    };
    // Only a usable card is kept.
    if v["title"].is_string() {
        let _ = std::fs::create_dir_all(cache_dir());
        let tmp = path.with_extension("part");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    Some(v)
}

/// A background (JSON) call (`complete_json` runs the request as its own task).
async fn ctx_json(ctx: &Ctx, msgs: Vec<Value>) -> Option<Value> {
    crate::llm::Llm::new(&ctx.cfg).complete_json(&ctx.cfg, &ctx.cfg.model, msgs).await
}

const JUDGE: &str = "You grade a chat assistant's answer against a reference answer. The assistant may answer in \
Chinese while the reference is in English: judge meaning, not language or wording.\n\
The answer is correct if it states the reference answer or something equivalent (extra detail is fine; \
dates may be written differently). It is wrong if it misses the key fact, gives a different one, or only hedges.\n\
Output only JSON: {\"correct\": true} or {\"correct\": false}.";

async fn judge(ctx: &Ctx, kind: &str, question: &str, gold: &str, answer: &str) -> bool {
    let rule = match kind {
        k if k.ends_with("_abs") => "This question cannot be answered from the history: the answer is correct only if it says \
it does not know or the information was never mentioned, instead of making something up.",
        "temporal-reasoning" | "temporal" => "For counts of days, weeks or months, an answer off by one is still correct.",
        "knowledge-update" => "The user's situation changed over time; the answer is correct if it gives the latest value \
(it may also mention the earlier one as past).",
        "single-session-preference" => "The reference describes what a personalized answer should do; the answer is correct if \
it follows the user's known preferences as described.",
        _ => "",
    };
    let msgs = vec![
        json!({"role": "system", "content": format!("{JUDGE}\n{rule}")}),
        json!({"role": "user", "content": format!("Question: {question}\nReference answer: {gold}\nAssistant's answer: {answer}")}),
    ];
    let _permit = ctx.calls.acquire().await;
    for _ in 0..3 {
        if let Some(v) = ctx_json(ctx, msgs.clone()).await {
            if let Some(b) = v["correct"].as_bool() {
                return b;
            }
        }
    }
    false
}

/// Accuracy by question type.
fn summary(path: &Path) {
    let mut by: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for v in std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let e = by.entry(v["type"].as_str().unwrap_or_default().to_string()).or_default();
        e.1 += 1;
        e.0 += usize::from(v["correct"].as_bool() == Some(true));
    }
    let (ok, all) = by.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    println!("{}", path.display());
    for (k, (o, n)) in &by {
        println!("  {k:<28} {o:>4}/{n:<4} {:>5.1}%", 100.0 * *o as f64 / (*n).max(1) as f64);
    }
    println!("  {:<28} {ok:>4}/{all:<4} {:>5.1}%", "overall", 100.0 * ok as f64 / all.max(1) as f64);
}

const DIAGNOSE: &str = "你在诊断一个记忆系统为什么答错了一道题。系统的流程：每段过去的对话被抽取成“事实”（extraction），\
新事实全部保存，并和库里相近的旧事实建立关系（merge：same_as 表示和某条说的是同一件事，归为一组、合并显示；ends 表示让某条不再成立，旧的标记为已结束但保留），\
提问时自动检索出相关事实附在问题后（injected），模型还可以调用 recall 搜索过去的对话和事实（tools），最后作答。\
下面给出：题目、标准答案、系统的回答、数据集标注的证据原文（evidence）、证据所在对话被抽出的事实和合并决定（evidence_sessions）、\
附在问题上的事实、工具调用和结果。判断最早出错的是哪一步：\n\
- extraction：证据里的关键信息没有被抽成事实（或抽错了，比如数字、日期、对象不对）\n\
- merge：事实抽到了，但关系处理错了（该 ends 的没标，导致旧值仍当作当前；不同的事被连成同一件、或同一件事没连上导致重复计数）\n\
- retrieval：需要的事实在库里且正确，但没出现在附带的事实和工具结果里\n\
- reasoning：需要的信息已经出现在附带事实或工具结果里，但回答算错、选错、漏算或不敢下结论\n\
- reference：标准答案本身有问题，或者系统的回答其实是对的（判分错了）\n\
只输出 JSON：{\"stage\": \"extraction|merge|retrieval|reasoning|reference\", \"missing\": \"缺的或错的那条信息，一句话\", \"why\": \"一两句话的依据\"}";

/// Label each wrong answer in a diagnostics file by the stage that failed; writes
/// `<file>.stages.jsonl` and prints the counts.
async fn diagnose(cfg: &Config, path: &Path) {
    let rows: Vec<Value> = std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let wrong: Vec<&Value> = rows.iter().filter(|v| v["correct"].as_bool() == Some(false)).collect();
    let llm = crate::llm::Llm::new(cfg);
    let labels: Vec<Value> = futures_util::stream::iter(wrong)
        .map(|v| {
            let llm = &llm;
            async move {
                let mut input = v.clone();
                if let Some(o) = input.as_object_mut() {
                    o.remove("correct");
                }
                let text: String = serde_json::to_string_pretty(&input).unwrap_or_default().chars().take(60_000).collect();
                let msgs = vec![json!({"role": "system", "content": DIAGNOSE}), json!({"role": "user", "content": text})];
                let mut label = json!({"stage": "unknown"});
                for _ in 0..3 {
                    if let Some(l) = llm.complete_json(cfg, &cfg.model, msgs.clone()).await {
                        if l["stage"].is_string() {
                            label = l;
                            break;
                        }
                    }
                }
                json!({"id": v["id"], "type": v["type"], "question": v["question"], "gold": v["gold"], "stage": label["stage"], "missing": label["missing"], "why": label["why"]})
            }
        })
        // Zhipu's free tier takes about 3 requests at once.
        .buffer_unordered(if cfg.base_url.contains("bigmodel.cn") { 3 } else { 16 })
        .collect()
        .await;
    let out = path.with_extension("stages.jsonl");
    let _ = std::fs::write(&out, labels.iter().map(|l| format!("{l}\n")).collect::<String>());
    let mut by: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for l in &labels {
        *by.entry(l["stage"].as_str().unwrap_or("unknown").to_string()).or_default().entry(l["type"].as_str().unwrap_or_default().to_string()).or_default() += 1;
    }
    println!("{} wrong answers, by the stage that failed ({}):", labels.len(), out.display());
    for (stage, types) in &by {
        let n: usize = types.values().sum();
        let detail: Vec<String> = types.iter().map(|(t, c)| format!("{t} {c}")).collect();
        println!("  {stage:<11} {n:>3}   {}", detail.join(", "));
    }
}
