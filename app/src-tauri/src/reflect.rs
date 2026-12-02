//! Reflection: once a day, look back over the conversations since the last time and
//! update what is known about the user in `profile.md`.
//!
//! Facts that come from a single conversation go in as guesses ("（推测）…"); when a later
//! reflection sees them backed up by another conversation they become plain facts;
//! guesses not backed up for `FADE_DAYS` are dropped. Lines the reflection did not
//! write (what the user said to remember, or edited by hand) are never touched.
//! Its own bookkeeping is in `<memory>/reflect.json`.

use super::*;
use memory::{SECTIONS, TENTATIVE};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How often it runs.
const EVERY_SECS: u64 = 24 * 3600;
/// Unconfirmed guesses older than this are dropped.
const FADE_DAYS: u64 = 60;
/// Material per run, at most.
const MAX_CARDS: usize = 20;
const MAX_MAIN: usize = 60;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Fact {
    section: String,
    tentative: bool,
    first_seen: u64,
    last_seen: u64,
    /// Conversations that back it up.
    evidence: Vec<String>,
}

impl Fact {
    fn line(&self, text: &str) -> String {
        if self.tentative { format!("{TENTATIVE}{text}") } else { text.to_string() }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    last_run: u64,
    /// Cards updated up to this time (unix secs) have been reflected on.
    cards_upto: u64,
    /// Main-conversation messages before this index have been reflected on.
    main_seen: usize,
    /// The facts the reflection wrote, by text (without the guess mark).
    facts: BTreeMap<String, Fact>,
}

pub struct Reflector {
    path: PathBuf,
    state: Mutex<State>,
    running: std::sync::atomic::AtomicBool,
}

impl Reflector {
    pub fn load(memory_dir: &std::path::Path) -> Self {
        let path = memory_dir.join("reflect.json");
        let state = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { path, state: Mutex::new(state), running: Default::default() }
    }

    fn save(&self, s: &State) {
        if let Ok(json) = serde_json::to_string_pretty(s) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

/// Check every half hour (first shortly after start); reflect when a day has passed
/// since the last run.
pub fn setup(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(90));
        let due = {
            let st = app.state::<App>();
            let last = st.reflector.state.lock().unwrap().last_run;
            session::now_secs().saturating_sub(last) >= EVERY_SECS
        };
        if due {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { reflect(&app).await });
        }
        std::thread::sleep(Duration::from_secs(30 * 60 - 90));
    });
}

const PROMPT: &str = "你在整理用户的长期档案。根据下面最近的对话材料和现有档案，提出对档案的修改。\n\
档案只记关于用户这个人、几个月后大概率仍然成立的事，分四栏：\n\
- 身份背景：职业、学校、专业或研究方向、所在地、使用的语言\n\
- 在做的事：长期的项目、课题、在学的东西\n\
- 偏好习惯：希望回答的方式、工作方式、作息\n\
- 工具链：常用的编程语言、框架、软件、设备\n\
不要记：电脑配置、系统信息、目录和命令输出；一次性的任务、测试和临时状态；助手自己做了什么；只从一次任务结果里猜出来的东西。\
助手或 agent 用了什么工具、跑了什么命令，不代表用户常用；只有用户自己提到或要求的才算。\n\
证据只来自用户自己说的话和用户反复在做的事。可以合理推断（比如反复问 ARPES 数据处理 → 可能做 ARPES 实验），\
但只在一段对话里看到、不完全确定的，tentative 设为 true（记为推测）。\n\
已有的推测被新材料再次印证，用 confirm。和新材料冲突的，用 replace 或 remove。\n\
标着 [用户写的] 的条目不能改也不能删，和它意思重复的也不要再加。宁缺毋滥：没有把握的就不写，没有值得改的就返回空数组。\n\
fact 写成一句简短的话，无主语，例如“物理方向博士生，做 ARPES 实验”。\n\
另外，找出材料里用户提到的、将来某个时间要发生的事（会议、出行、截止日期、考试、要交的东西），\
而现有日程里还没有的，为每件事安排一次跟进（followups）：选一个帮得上忙的时间（如会议当天早上、截止前几个小时），\
about 写清用户说了什么、到时打算做什么；需要提前查资料的写 prepare_prompt。时间已过或不确定的不要安排，没有就返回空数组。\n\
只输出 JSON：{\"ops\": [\
{\"op\": \"add\", \"section\": \"四栏之一\", \"fact\": \"…\", \"tentative\": true, \"evidence\": [\"材料 id\"]}, \
{\"op\": \"confirm\", \"fact\": \"已有条目原文（不含（推测））\", \"evidence\": [\"材料 id\"]}, \
{\"op\": \"replace\", \"old\": \"已有条目原文\", \"fact\": \"…\", \"tentative\": false, \"evidence\": [\"材料 id\"]}, \
{\"op\": \"remove\", \"old\": \"已有条目原文\"}], \
\"followups\": [{\"title\": \"…\", \"about\": \"…\", \"at\": \"YYYY-MM-DD HH:MM\", \"prepare_prompt\": \"可选\"}]}";

/// One reflection run (skipped when one is already running or there is nothing new).
pub async fn reflect(app: &AppHandle) {
    let st = app.state::<App>();
    let r = &st.reflector;
    if r.running.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let result = run(app).await;
    r.running.store(false, std::sync::atomic::Ordering::SeqCst);
    match result {
        Ok(n) => log!("reflect: done, {n} changes"),
        Err(e) => log!("reflect: {e}"),
    }
}

async fn run(app: &AppHandle) -> Result<usize, String> {
    let st = app.state::<App>();
    let now = session::now_secs();
    let (cards_upto, main_seen) = {
        let mut s = st.reflector.state.lock().unwrap();
        // The user may have deleted or reworded what reflection wrote: it is theirs now.
        let present: Vec<String> = st.memory.sections().into_iter().flat_map(|(_, fs)| fs).collect();
        s.facts.retain(|text, f| present.contains(&f.line(text)));
        (s.cards_upto, s.main_seen)
    };

    // Material: conversations carded since the last run (not Fairy's helpers: their
    // "questions" are Fairy's prompts), and what the user said to Fairy.
    let cards: Vec<memory::Card> = st.memory.cards_since(cards_upto).into_iter().filter(|c| c.app != "Fairy").collect();
    let newest_card = st.memory.cards_since(cards_upto).last().map(|c| c.updated_at).unwrap_or(cards_upto);
    let (main_said, main_upto) = st.fairy.user_messages_since(main_seen);
    if cards.is_empty() && main_said.is_empty() {
        let mut s = st.reflector.state.lock().unwrap();
        s.last_run = now;
        st.reflector.save(&s);
        return Ok(0);
    }
    let mut material = String::new();
    for c in cards.iter().rev().take(MAX_CARDS).rev() {
        material += &format!("[{}] {}（{}，{}）\n摘要：{}\n", c.id, c.title, if c.workspace.is_empty() { &c.app } else { &c.workspace }, memory::ago(c.updated_at), c.summary);
        for t in c.transcript.iter().take(6) {
            material += &format!("  用户说：{}\n", t.question.chars().take(200).collect::<String>());
        }
        material.push('\n');
    }
    if !main_said.is_empty() {
        material += "[main] 用户在主对话里对助手说的话：\n";
        for m in main_said.iter().rev().take(MAX_MAIN).rev() {
            material += &format!("  - {}\n", m.chars().take(200).collect::<String>());
        }
    }
    let profile = {
        let s = st.reflector.state.lock().unwrap();
        let mut out = String::new();
        for (section, facts) in st.memory.sections() {
            out += &format!("{section}：\n");
            for f in facts {
                let plain = f.trim_start_matches(TENTATIVE).to_string();
                let mine = s.facts.get(&plain).is_some_and(|m| m.line(&plain) == f);
                out += &format!("- {f}{}\n", if mine { "" } else { " [用户写的]" });
            }
        }
        out
    };
    let prompt = vec![
        json!({"role": "system", "content": PROMPT}),
        json!({"role": "user", "content": format!(
            "现在是 {}。\n\n现有档案：\n{profile}\n\n现有日程：\n{}\n\n最近的对话材料：\n{material}",
            schedule::fmt(schedule::now()),
            { let l = schedule::list_text(&st); if l.is_empty() { "（无）".to_string() } else { l } }
        )}),
    ];
    log!("reflect: {} cards, {} main messages", cards.len(), main_said.len());
    let v = st.llm.complete_json(&st.cfg, &st.cfg.model, prompt).await.ok_or("the model call failed")?;
    let ops = v["ops"].as_array().cloned().unwrap_or_default();
    let mut changes = apply(&st, &ops, now);
    for f in v["followups"].as_array().cloned().unwrap_or_default() {
        let r = fairy::run_schedule_tool(&st, "plan_followup", &f, "reflect");
        log!("reflect: follow-up {:?} -> {r}", f["title"]);
        changes += usize::from(r.starts_with("跟进已安排"));
    }
    let mut s = st.reflector.state.lock().unwrap();
    // Guesses nobody backed up for a long time go away.
    let stale: Vec<(String, Fact)> = s
        .facts
        .iter()
        .filter(|(_, f)| f.tentative && now.saturating_sub(f.last_seen) > FADE_DAYS * 86400)
        .map(|(t, f)| (t.clone(), f.clone()))
        .collect();
    for (text, f) in &stale {
        let line = f.line(text);
        st.memory.edit_profile(|sections| {
            for (_, fs) in sections.iter_mut() {
                fs.retain(|x| *x != line);
            }
        });
        s.facts.remove(text);
        log!("reflect: faded {line:?}");
    }
    s.last_run = now;
    s.cards_upto = newest_card.max(cards_upto);
    s.main_seen = main_upto;
    st.reflector.save(&s);
    Ok(changes + stale.len())
}

/// Apply the model's edits to the profile; only lines the reflection owns change.
fn apply(st: &App, ops: &[Value], now: u64) -> usize {
    let mut s = st.reflector.state.lock().unwrap();
    let mut changes = 0;
    for op in ops {
        let get = |k: &str| op[k].as_str().map(|v| v.trim().trim_start_matches("- ").trim_start_matches(TENTATIVE).to_string()).filter(|v| !v.is_empty());
        let evidence: Vec<String> = op["evidence"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let tentative = op["tentative"].as_bool().unwrap_or(true);
        match op["op"].as_str().unwrap_or_default() {
            "add" => {
                let Some(fact) = get("fact") else { continue };
                let section = op["section"].as_str().filter(|x| SECTIONS.contains(x)).unwrap_or(memory::DEFAULT_SECTION).to_string();
                let known = st.memory.sections().iter().flat_map(|(_, fs)| fs.clone()).any(|f| f.trim_start_matches(TENTATIVE) == fact);
                if known || s.facts.contains_key(&fact) {
                    continue;
                }
                // A new inference is a guess unless two different conversations back it up.
                let distinct: std::collections::BTreeSet<&String> = evidence.iter().collect();
                let tentative = tentative || distinct.len() < 2;
                let f = Fact { section: section.clone(), tentative, first_seen: now, last_seen: now, evidence };
                let line = f.line(&fact);
                st.memory.edit_profile(|sections| match sections.iter_mut().find(|(x, _)| *x == section) {
                    Some((_, fs)) => fs.push(line.clone()),
                    None => sections.push((section.clone(), vec![line.clone()])),
                });
                log!("reflect: added {line:?} under {section}");
                s.facts.insert(fact, f);
                changes += 1;
            }
            "confirm" => {
                let Some(fact) = get("fact") else { continue };
                let Some(f) = s.facts.get_mut(&fact) else { continue };
                let old = f.line(&fact);
                f.last_seen = now;
                for e in evidence {
                    if !f.evidence.contains(&e) {
                        f.evidence.push(e);
                    }
                }
                // Backed up by a second conversation: no longer a guess.
                if f.tentative && f.evidence.len() >= 2 {
                    f.tentative = false;
                    let new = f.line(&fact);
                    st.memory.edit_profile(|sections| {
                        for (_, fs) in sections.iter_mut() {
                            for x in fs.iter_mut().filter(|x| **x == old) {
                                *x = new.clone();
                            }
                        }
                    });
                    log!("reflect: confirmed {fact:?}");
                    changes += 1;
                }
            }
            "replace" => {
                let (Some(old), Some(fact)) = (get("old"), get("fact")) else { continue };
                let Some(prev) = s.facts.remove(&old) else { continue };
                let f = Fact { section: prev.section.clone(), tentative, first_seen: prev.first_seen, last_seen: now, evidence };
                let (from, to) = (prev.line(&old), f.line(&fact));
                st.memory.edit_profile(|sections| {
                    for (_, fs) in sections.iter_mut() {
                        for x in fs.iter_mut().filter(|x| **x == from) {
                            *x = to.clone();
                        }
                    }
                });
                log!("reflect: {from:?} -> {to:?}");
                s.facts.insert(fact, f);
                changes += 1;
            }
            "remove" => {
                let Some(old) = get("old") else { continue };
                let Some(prev) = s.facts.remove(&old) else { continue };
                let line = prev.line(&old);
                st.memory.edit_profile(|sections| {
                    for (_, fs) in sections.iter_mut() {
                        fs.retain(|x| *x != line);
                    }
                });
                log!("reflect: removed {line:?}");
                changes += 1;
            }
            _ => {}
        }
    }
    st.reflector.save(&s);
    changes
}
