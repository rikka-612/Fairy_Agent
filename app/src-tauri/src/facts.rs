//! The second memory layer: specific facts about the user's life (what happened, what
//! they have, plan, bought, scored, who is who), as opposed to the profile
//! (memory.rs), the small core that is sent with every request.
//!
//! - **Extracted** from each conversation when it is carded, by the same model call
//!   (`card_prompt` asks for `facts` too), each with the entities it is about and when
//!   it happened, resolved against the conversation's date.
//! - **Linked, never dropped**: every extracted fact is kept. New facts that look like
//!   existing ones go to the model with two questions: is it about the same thing as
//!   one of them (then they form a group, shown as one entry with all their details,
//!   so a thing told twice is neither counted twice nor loses what only the second
//!   telling said), and does it make one of them no longer true (then that one is
//!   ended, as Graphiti does: `until`, `replaced_by`, still there for "what was it
//!   before?"). A wrong link costs a display mix-up, not lost information. Only facts
//!   that were wrong, or whose conversation is forgotten, are deleted.
//! - **Retrieved by relevance** for every question (full text + local vectors, no
//!   model call) and shown with the question; `recall` shows them too.

use crate::config::Config;
use crate::llm::Llm;
use crate::memory::Memory;
use serde_json::{json, Value};

/// Off only for the benchmarks' baseline (`memeval --variant base`): no extraction,
/// no related facts, cards as before.
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Facts added per conversation, at most.
const MAX_PER_CONVERSATION: usize = 20;
/// Related facts shown with a question.
pub const RELATED: usize = 8;
/// Facts in a `recall` answer: more, since the model asked (counting across many
/// conversations needs every instance).
pub const RECALLED: usize = 20;
/// Below this cosine, a fact is not taken as related by meaning alone.
const MIN_SIM: f32 = 0.6;
/// Candidates closer than this are shown to the model as possible duplicates/updates.
const SIMILAR_SIM: f32 = 0.75;

#[derive(Clone, Debug, Default)]
pub struct Fact {
    pub id: i64,
    pub text: String,
    /// A profile section (memory::SECTIONS) or "事件" (something that happened).
    pub kind: String,
    /// Names it is about (people, places, things, organizations), "、"-separated.
    pub entities: String,
    /// When it happened or started to hold, as the conversation dated it
    /// ("2023-05-20", "2023-05", or empty).
    pub happened: String,
    /// When it was learned (the conversation's time).
    pub learned: u64,
    pub last_seen: u64,
    /// When it stopped holding, if it did.
    pub until: Option<u64>,
    pub replaced_by: Option<i64>,
    /// The conversation it came from.
    pub source: String,
    /// The first fact about the same thing (its group), if this is a later telling.
    pub same_as: Option<i64>,
}

impl Fact {
    /// What the search index sees.
    pub fn search_text(&self) -> String {
        format!("{}\n{}", self.text, self.entities)
    }

    /// The group it belongs to (its own id when it is the first telling).
    pub fn root(&self) -> i64 {
        self.same_as.unwrap_or(self.id)
    }

    /// The text with its date, and when it stopped holding.
    fn dated(&self) -> String {
        let when = if self.happened.is_empty() { format!("记于 {}", crate::memory::day(self.learned)) } else { self.happened.clone() };
        let past = match self.until {
            Some(u) => format!("；{} 起已不成立", crate::memory::day(u)),
            None => String::new(),
        };
        // Facts read from mail are what a third party wrote, not what the user said.
        let from = if self.source.starts_with("email:") { "（邮件里的说法）" } else { "" };
        format!("{from}{}（{when}{past}）", self.text)
    }

    /// One line for the model.
    pub fn line(&self) -> String {
        format!("- {}", self.dated())
    }
}

/// The facts about one thing (every telling of it), oldest first.
#[derive(Clone, Debug)]
pub struct Group(pub Vec<Fact>);

impl Group {
    /// Still true: some telling of it has not ended.
    pub fn current(&self) -> bool {
        self.0.iter().any(|f| f.until.is_none())
    }

    /// One entry for the model: one telling as a line; several as one entry with each
    /// telling's details and date.
    pub fn line(&self) -> String {
        match self.0.as_slice() {
            [one] => one.line(),
            many => format!("- {}（同一件事的 {} 次记录）", many.iter().map(Fact::dated).collect::<Vec<_>>().join("；"), many.len()),
        }
    }
}

/// What the card prompt adds: the facts to extract.
pub const EXTRACT: &str = "\"facts\": 关于用户本人的具体事实，以后可能被问起的：经历和发生的事、计划和安排、拥有或买了的东西、\
人际关系（谁是谁）、偏好和习惯、具体的数字（价格、次数、时长、距离、成绩、日期）、状态的变化（换了、搬了、改成了）。\
每条一句话，自足（写出具体名词和人名，不用“这个”“他”），用对话本来的语言写；\
text 里不要留相对的时间说法（昨天、上周二、一周前、最近、刚刚），一律按对话时间换算成具体日期写出来；“刚刚”“今天”“现在”就是对话当天。\
附 entities（涉及的人名、地点、物品、组织，数组，每项写成“名称（类别）”，类别用通用的名词，比如“张老师（导师）”“ARPES（实验方法）”）、\
happened（事情发生或开始成立的日期，按对话时间换算成 YYYY-MM-DD 或 YYYY-MM，说不准就空字符串）、\
kind（身份背景 / 在做的事 / 偏好习惯 / 工具链 / 事件 之一）。\
用户只是在问一般性的问题、让你写东西或查资料，那个话题本身不算关于用户的事实；助手说的话不算，除非用户采纳了。没有就空数组。";

/// The facts in a card reply, as new (unsaved) facts learned at `at` from `source`.
pub fn parse(v: &Value, source: &str, at: u64) -> Vec<Fact> {
    v["facts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let text = f["text"].as_str().or_else(|| f.as_str())?.trim().to_string();
            if text.is_empty() {
                return None;
            }
            let entities = match &f["entities"] {
                Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("、"),
                Value::String(s) => s.clone(),
                _ => String::new(),
            };
            let kind = f["kind"].as_str().filter(|k| *k == "事件" || crate::memory::SECTIONS.contains(k)).unwrap_or("事件").to_string();
            Some(Fact {
                text,
                kind,
                entities,
                happened: f["happened"].as_str().unwrap_or_default().trim().to_string(),
                learned: at,
                last_seen: at,
                source: source.to_string(),
                ..Default::default()
            })
        })
        .take(MAX_PER_CONVERSATION)
        .collect()
}

const RECONCILE: &str = "你在维护关于用户的事实库。下面是刚从一段对话里得到的新事实，每条后面附了库里和它相近的已有事实（带编号）。\
新事实一定会被保存；你只需要说明它和已有事实的关系，对每条新事实回答两个问题：\n\
1. same_as：它说的是不是和某条已有事实同一件事（同一个东西、同一次经历、同一个状态）？是就给出那条的编号，不是就 null。\
同一类事的又一次（又买了一件、又去了一次）不是同一件事。\n\
2. ends：它是否让某些已有事实现在不再成立（情况变了、数值更新了、计划改了）？给出这些编号的数组，没有就空数组。过去发生过的事不会因为后来的事而不成立。\n\
只输出 JSON：{\"links\": [{\"new\": 新事实序号, \"same_as\": 编号或 null, \"ends\": [编号]}]}";

/// How a new fact relates to what was known (for the benchmarks' diagnostics; the
/// app only logs).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Decision {
    pub text: String,
    pub happened: String,
    /// The group it joined (another telling of the same thing).
    pub same_as: Option<i64>,
    /// Existing facts it made no longer true.
    pub ends: Vec<i64>,
    /// The existing facts it was compared with: (id, text).
    pub candidates: Vec<(i64, String)>,
    /// Its id once stored.
    pub id: Option<i64>,
}

/// Store a conversation's new facts, linked to what was known. Returns what was
/// decided for each.
pub async fn absorb(mem: &Memory, llm: &Llm, cfg: &Config, new: Vec<Fact>) -> Vec<Decision> {
    if new.is_empty() || !enabled() {
        return Vec::new();
    }
    // Close existing facts for each new one.
    let similar: Vec<Vec<Fact>> = new.iter().map(|f| mem.similar_facts(&f.search_text(), SIMILAR_SIM)).collect();
    let mut links: Vec<(Option<i64>, Vec<i64>)> = vec![(None, Vec::new()); new.len()];
    if similar.iter().any(|s| !s.is_empty()) {
        let mut text = String::new();
        for (i, (f, sim)) in new.iter().zip(&similar).enumerate() {
            text += &format!("新事实 {i}：{}（{}）\n", f.text, if f.happened.is_empty() { "日期不明" } else { &f.happened });
            for s in sim {
                text += &format!("  已有 #{}：{}（{}）\n", s.id, s.text, if s.happened.is_empty() { crate::memory::day(s.learned) } else { s.happened.clone() });
            }
            if sim.is_empty() {
                text += "  （没有相近的已有事实）\n";
            }
        }
        let prompt = vec![json!({"role": "system", "content": RECONCILE}), json!({"role": "user", "content": text})];
        if let Some(v) = llm.complete_json(cfg, &cfg.model, prompt).await {
            for l in v["links"].as_array().into_iter().flatten() {
                let Some(i) = l["new"].as_u64().map(|i| i as usize).filter(|i| *i < new.len()) else { continue };
                // Only ids that were offered for this fact count.
                let offered = |id: &i64| similar[i].iter().any(|s| s.id == *id);
                let same_as = l["same_as"].as_i64().filter(offered);
                let ends: Vec<i64> = l["ends"].as_array().into_iter().flatten().filter_map(|x| x.as_i64()).filter(offered).collect();
                links[i] = (same_as, ends);
            }
        }
    }
    let mut out = Vec::new();
    for ((mut f, (same_as, ends)), sim) in new.into_iter().zip(links).zip(similar) {
        // Join the group of the fact it repeats.
        let root = same_as.and_then(|o| sim.iter().find(|s| s.id == o)).map(|s| s.root());
        f.same_as = root;
        let id = mem.db().add_fact(&f);
        if let Some(r) = root {
            mem.db().touch_fact(r, f.learned);
        }
        for o in &ends {
            // Every telling of the thing that stopped holding.
            if let Some(old) = sim.iter().find(|s| s.id == *o) {
                mem.db().end_group(old.root(), f.learned, id);
                crate::log!("facts: #{o} ended by {:?}", f.text);
            }
        }
        out.push(Decision {
            text: f.text,
            happened: f.happened,
            same_as: root,
            ends,
            candidates: sim.into_iter().map(|s| (s.id, s.text)).collect(),
            id,
        });
    }
    crate::log!("facts: {} stored, {} linked", out.len(), out.iter().filter(|d| d.same_as.is_some()).count());
    out
}

/// The block shown with a question: facts related to it.
pub fn block(facts: &[Group]) -> String {
    if facts.is_empty() {
        return String::new();
    }
    let mut s = String::from("<related_facts>\n记忆里和这个问题可能相关的事实。这只是按问题自动检索出的少量几条，可能不全，也可能混有不相关的；\
回答需要完整的信息（汇总、计数、列举），或需要了解用户的经历和偏好时，先调用 recall 再查。日期是事情发生或记下的时间：\n");
    for f in facts {
        s += &f.line();
        s.push('\n');
    }
    s += "</related_facts>";
    s
}

/// Facts in the recall tool's answer.
pub fn recall_block(facts: &[Group]) -> String {
    if facts.is_empty() {
        return String::new();
    }
    let mut s = String::from("相关的事实：\n");
    for f in facts {
        s += &f.line();
        s.push('\n');
    }
    s.push('\n');
    s
}

pub fn min_sim() -> f32 {
    MIN_SIM
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_are_found_ended_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("rikka-facts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::db::temp("facts");
        let mem = Memory::new(dir.join("memory"), db.clone(), std::sync::Arc::new(crate::embed::Embedder::new(dir.join("models"))));
        let v = json!({"facts": [
            {"text": "Graduated with a Business Administration degree", "entities": ["Business Administration"], "happened": "2019-06", "kind": "身份背景"},
            {"text": "养了一只叫 Luna 的猫", "entities": ["Luna"], "happened": "", "kind": "事件"}
        ]});
        let new = parse(&v, "c1", 1_700_000_000);
        assert_eq!(new.len(), 2);
        let llm = Llm::new(&Config::default());
        assert_eq!(tauri::async_runtime::block_on(absorb(&mem, &llm, &Config::default(), new)).iter().filter(|d| d.id.is_some()).count(), 2);
        let found = mem.related_facts("what degree did I graduate with", 5);
        assert_eq!(found.first().map(|g| g.0[0].text.as_str()), Some("Graduated with a Business Administration degree"));
        assert!(block(&found).contains("2019-06"));
        // The user says the cat fact was wrong: gone from the facts too.
        assert!(mem.retire("养了一只叫 Luna 的猫", false).is_some());
        assert!(mem.related_facts("Luna 猫", 5).is_empty());
        // Forgetting the conversation takes its facts with it.
        mem.forget("c1");
        assert!(mem.related_facts("degree graduate", 5).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tellings_of_one_thing_show_as_one_and_end_together() {
        let dir = std::env::temp_dir().join(format!("rikka-facts-group-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::db::temp("facts-group");
        let mem = Memory::new(dir.join("memory"), db.clone(), std::sync::Arc::new(crate::embed::Embedder::new(dir.join("models"))));
        let fact = |text: &str, at: u64, same_as: Option<i64>| Fact { text: text.into(), kind: "事件".into(), learned: at, last_seen: at, source: "c".into(), same_as, ..Default::default() };
        let a = db.add_fact(&fact("Ordered a hiking backpack online", 100, None)).unwrap();
        // A later telling of the same purchase, with a detail the first lacked.
        db.add_fact(&fact("The hiking backpack arrived five days after ordering", 200, Some(a))).unwrap();
        let other = db.add_fact(&fact("Ordered hiking boots online", 300, None)).unwrap();
        let found = mem.related_facts("hiking backpack", 5);
        let g = found.iter().find(|g| g.0[0].id == a).expect("the backpack group");
        assert_eq!(g.0.len(), 2, "both tellings, one entry");
        assert!(g.line().contains("arrived five days") && g.line().contains("2 次记录"));
        assert!(found.iter().all(|g| g.0.iter().filter(|f| f.id == a).count() <= 1), "a group appears once");
        // Ending the thing ends every telling of it, and only it; it is still there.
        db.end_group(a, 400, Some(other));
        let g = mem.related_facts("hiking backpack", 5).into_iter().find(|g| g.0[0].id == a).unwrap();
        assert!(!g.current() && g.line().contains("起已不成立"));
        assert!(db.facts(&[other])[0].until.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
