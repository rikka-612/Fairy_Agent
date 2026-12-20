//! Optional local semantic ranking. A cold index, a busy embedder, or a
//! changed goal must never block an action or reuse an old query vector.
use super::live_recommend::capability;
use crate::embed::Embedder;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

#[derive(Default)]
struct Index {
    vectors: HashMap<u64, Vec<f32>>,
    pending: HashSet<u64>,
}

static INDEX: LazyLock<Mutex<Index>> = LazyLock::new(Default::default);

fn key(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn catalog(tools: &Value) -> Vec<(&str, String)> {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let f = &t["function"];
            let name = f["name"].as_str()?;
            let label = capability(f);
            if label.is_empty()
                || matches!(name, "run_steps" | "observe" | "update_plan" | "finish")
            {
                return None;
            }
            Some((name, format!("{} {}", label, name.replace('_', " "))))
        })
        .collect()
}

// Cache only bounded hashes and vectors, never dynamic tool descriptions.
fn enqueue(model: &Arc<Embedder>, catalog: &[(&str, String)]) {
    let mut work = Vec::new();
    if let Ok(mut index) = INDEX.lock() {
        for (_, doc) in catalog {
            let k = key(doc);
            if !index.vectors.contains_key(&k) && index.pending.insert(k) {
                work.push((k, doc.clone()));
            }
        }
    }
    if work.is_empty() {
        return;
    }
    let model = model.clone();
    tauri::async_runtime::spawn_blocking(move || {
        for (k, doc) in work {
            let vector = model.embed_passage(&doc);
            if let Ok(mut index) = INDEX.lock() {
                index.pending.remove(&k);
                if let Some(v) = vector {
                    if index.vectors.len() >= 512 {
                        index.vectors.clear();
                    }
                    index.vectors.insert(k, v);
                }
            }
        }
    });
}

pub(crate) fn warm(st: &crate::App) {
    if !st.cfg.embeddings {
        return;
    }
    let mut tools = super::desktop_tool_list(true, crate::kit::shared_builtins());
    if let Some(list) = tools.as_array_mut() {
        super::live_window::add_live_tools(list);
        super::live_context::agent_tools(list);
    }
    enqueue(&st.embedder, &catalog(&tools));
}

#[derive(Default)]
pub(super) struct Query {
    focus: String,
    vector: Arc<OnceLock<Option<Vec<f32>>>>,
}

impl Query {
    pub(super) fn start(&mut self, st: &crate::App, focus: &str) {
        if !st.cfg.embeddings || focus.is_empty() || self.focus == focus {
            return;
        }
        let vector = Arc::new(OnceLock::new());
        self.focus = focus.to_owned();
        self.vector = vector.clone();
        let text = focus.to_owned();
        let model = st.embedder.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _ = vector.set(model.query(&text));
        });
    }

    pub(super) fn scores(
        &mut self,
        st: &crate::App,
        focus: &str,
        tools: &Value,
    ) -> BTreeMap<String, usize> {
        if !st.cfg.embeddings || focus.is_empty() {
            return Default::default();
        }
        self.start(st, focus);
        let docs = catalog(tools);
        enqueue(&st.embedder, &docs);
        let Some(Some(query)) = self.vector.get() else {
            return Default::default();
        };
        let Ok(index) = INDEX.lock() else {
            return Default::default();
        };
        let mut scores = docs
            .iter()
            .filter_map(|(name, text)| {
                let vector = index.vectors.get(&key(text))?;
                let cosine = query.iter().zip(vector).map(|(x, y)| x * y).sum::<f32>();
                Some((*name, cosine))
            })
            .collect::<Vec<_>>();
        drop(index);
        // Score only clear matches relative to this catalog. Do not promote a
        // random winner among the first few tools indexed at startup.
        if scores.len() < 4 || scores.len() * 2 < docs.len() {
            return Default::default();
        }
        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        let baseline = scores[scores.len() / 2].1;
        scores
            .iter()
            .take(5)
            .filter_map(|(name, s)| {
                let margin = *s - baseline;
                (margin > 0.055 && *s >= scores[0].1 - 0.06)
                    .then(|| (name.to_string(), (margin * 210.).min(48.) as usize))
            })
            .collect()
    }
}
