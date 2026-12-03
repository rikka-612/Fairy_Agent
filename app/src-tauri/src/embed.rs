//! Local embeddings for recall: bge-small-zh-v1.5 (BERT, 512 dims) run on the CPU with
//! candle (pure Rust: no native runtime, the same build on Intel/Apple Macs and
//! Windows). The model (~96 MB) is downloaded once on first use into
//! `<app data>/models/`, from hf-mirror.com first (reachable in China), then
//! huggingface.co; the weights are checked against their SHA-256.
//!
//! A background worker embeds every chunk the database has no vector for yet (new
//! turns, cards, and all old text after the model first arrives), and keeps the
//! vectors in memory for search (brute-force cosine: thousands of 512-d vectors take
//! a few milliseconds). Turned off with `embeddings: false` in the config.

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::Manager;

pub const MODEL: &str = "bge-small-zh-v1.5";
const REPO: &str = "BAAI/bge-small-zh-v1.5";
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];
const WEIGHTS_SHA256: &str = "354763b9b1357bc9c44f62c6be2276321081ed2567773608c0d0785b61d5a026";
const HOSTS: [&str; 2] = ["https://hf-mirror.com", "https://huggingface.co"];
/// bge recommends this prefix on queries (not on the passages) for retrieval.
const QUERY_PREFIX: &str = "为这个句子生成表示以用于检索相关文章：";
/// Characters of a chunk that are embedded (the model reads at most 512 tokens).
const MAX_CHARS: usize = 600;

struct Loaded {
    model: BertModel,
    tokenizer: tokenizers::Tokenizer,
}

pub struct Embedder {
    dir: PathBuf,
    loaded: Mutex<Option<Arc<Mutex<Loaded>>>>,
    /// (conversation, unit vector) of everything embedded so far.
    cache: Mutex<Vec<(String, Vec<f32>)>>,
}

impl Embedder {
    pub fn new(models_dir: PathBuf) -> Self {
        Self { dir: models_dir.join(MODEL), loaded: Mutex::new(None), cache: Mutex::new(Vec::new()) }
    }

    fn ready_files(&self) -> bool {
        FILES.iter().all(|f| self.dir.join(f).is_file())
    }

    /// Download the model if it is not there yet.
    async fn download(&self, http: &reqwest::Client) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&self.dir);
        for f in FILES {
            let path = self.dir.join(f);
            if path.is_file() {
                continue;
            }
            let mut last = String::new();
            let mut ok = false;
            for host in HOSTS {
                let url = format!("{host}/{REPO}/resolve/main/{f}");
                match fetch(http, &url).await {
                    Ok(bytes) => {
                        if f == "model.safetensors" {
                            use sha2::Digest;
                            let sum = format!("{:x}", sha2::Sha256::digest(&bytes));
                            if sum != WEIGHTS_SHA256 {
                                last = format!("{url}: checksum mismatch");
                                continue;
                            }
                        }
                        let tmp = path.with_extension("part");
                        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
                        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
                        crate::log!("embed: downloaded {f} ({} bytes) from {host}", bytes.len());
                        ok = true;
                        break;
                    }
                    Err(e) => last = format!("{url}: {e}"),
                }
            }
            if !ok {
                return Err(format!("downloading {f} failed: {last}"));
            }
        }
        Ok(())
    }

    fn load(&self) -> Result<Arc<Mutex<Loaded>>, String> {
        if let Some(l) = self.loaded.lock().unwrap().clone() {
            return Ok(l);
        }
        let e = |x: &dyn std::fmt::Display| x.to_string();
        let cfg: Config = serde_json::from_str(&std::fs::read_to_string(self.dir.join("config.json")).map_err(|x| e(&x))?).map_err(|x| e(&x))?;
        let mut tokenizer = tokenizers::Tokenizer::from_file(self.dir.join("tokenizer.json")).map_err(|x| e(&x))?;
        tokenizer.with_padding(Some(tokenizers::PaddingParams::default()));
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams { max_length: 512, ..Default::default() }))
            .map_err(|x| e(&x))?;
        // SAFETY: the file is ours and not modified while mapped.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[self.dir.join("model.safetensors")], DType::F32, &Device::Cpu) }.map_err(|x| e(&x))?;
        let model = BertModel::load(vb, &cfg).map_err(|x| e(&x))?;
        let l = Arc::new(Mutex::new(Loaded { model, tokenizer }));
        *self.loaded.lock().unwrap() = Some(l.clone());
        crate::log!("embed: model loaded");
        Ok(l)
    }

    /// A second embedder over another database: same model (shared, not reloaded),
    /// its own vectors.
    pub(crate) fn fork(&self) -> Self {
        Self { dir: self.dir.clone(), loaded: Mutex::new(self.loaded.lock().unwrap().clone()), cache: Mutex::new(Vec::new()) }
    }

    /// Download the model if needed (the benchmarks; the app's worker retries).
    pub(crate) async fn ensure_model(&self) -> Result<(), String> {
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(600)).build().unwrap_or_default();
        self.download(&http).await
    }

    /// Embed up to `batch` chunks that have no vector yet; how many were done.
    pub(crate) fn embed_pending(&self, db: &crate::db::Db, batch: usize) -> Result<usize, String> {
        let pending = db.pending_chunks(MODEL, batch);
        if pending.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = pending.iter().map(|(_, t)| t.clone()).collect();
        let vs = self.embed(&texts)?;
        let n = pending.len();
        db.put_vectors(MODEL, &pending.into_iter().map(|(id, _)| id).zip(vs).collect::<Vec<_>>());
        Ok(n)
    }

    /// Reload the in-memory vectors from the database.
    pub(crate) fn reload(&self, db: &crate::db::Db) {
        *self.cache.lock().unwrap() = db.vectors(MODEL);
    }

    /// Unit vectors for `texts` (CLS pooling, as bge is trained).
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let l = self.load()?;
        let l = l.lock().unwrap();
        let e = |x: &dyn std::fmt::Display| x.to_string();
        let texts: Vec<String> = texts.iter().map(|t| t.chars().take(MAX_CHARS).collect()).collect();
        let enc = l.tokenizer.encode_batch(texts, true).map_err(|x| e(&x))?;
        let ids: Vec<Tensor> = enc.iter().map(|x| Tensor::new(x.get_ids(), &Device::Cpu)).collect::<Result<_, _>>().map_err(|x| e(&x))?;
        let mask: Vec<Tensor> = enc.iter().map(|x| Tensor::new(x.get_attention_mask(), &Device::Cpu)).collect::<Result<_, _>>().map_err(|x| e(&x))?;
        let ids = Tensor::stack(&ids, 0).map_err(|x| e(&x))?;
        let mask = Tensor::stack(&mask, 0).map_err(|x| e(&x))?;
        let types = ids.zeros_like().map_err(|x| e(&x))?;
        let out = l.model.forward(&ids, &types, Some(&mask)).map_err(|x| e(&x))?;
        let cls = out.narrow(1, 0, 1).and_then(|t| t.squeeze(1)).map_err(|x| e(&x))?;
        let norm = cls.sqr().and_then(|t| t.sum_keepdim(1)).and_then(|t| t.sqrt()).map_err(|x| e(&x))?;
        cls.broadcast_div(&norm).and_then(|t| t.to_vec2()).map_err(|x| e(&x))
    }

    /// The query's vector, if the model is ready.
    pub fn query(&self, text: &str) -> Option<Vec<f32>> {
        if self.loaded.lock().unwrap().is_none() && !self.ready_files() {
            return None;
        }
        self.embed(&[format!("{QUERY_PREFIX}{text}")]).ok()?.pop()
    }

    /// A passage's vector (no query prefix), if the model is ready: compares a new
    /// fact with stored ones.
    pub fn embed_passage(&self, text: &str) -> Option<Vec<f32>> {
        if self.loaded.lock().unwrap().is_none() && !self.ready_files() {
            return None;
        }
        self.embed(&[text.to_string()]).ok()?.pop()
    }

    /// Conversations nearest to `q`: (conversation, best cosine), best first. Facts
    /// ("fact:<id>") are left out; `nearest_facts` finds them.
    pub fn nearest(&self, q: &[f32], limit: usize) -> Vec<(String, f32)> {
        self.nearest_where(q, limit, false)
    }

    pub fn nearest_facts(&self, q: &[f32], limit: usize) -> Vec<(String, f32)> {
        self.nearest_where(q, limit, true)
    }

    fn nearest_where(&self, q: &[f32], limit: usize, facts: bool) -> Vec<(String, f32)> {
        let mut best: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
        let cache = self.cache.lock().unwrap();
        for (conv, v) in cache.iter().filter(|(c, _)| c.starts_with("fact:") == facts) {
            let s: f32 = v.iter().zip(q).map(|(a, b)| a * b).sum();
            let e = best.entry(conv.as_str()).or_insert(f32::MIN);
            if s > *e {
                *e = s;
            }
        }
        let mut v: Vec<(String, f32)> = best.into_iter().map(|(k, s)| (k.to_string(), s)).collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        v.truncate(limit);
        v
    }

}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let r = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    r.bytes().await.map(|b| b.to_vec()).map_err(|e| e.to_string())
}

/// The background worker: get the model, then keep every chunk embedded.
pub fn setup(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<crate::App>();
        if !st.cfg.embeddings {
            crate::log!("embed: off (config)");
            return;
        }
        // The model download goes through the system proxy if there is one (unlike
        // the API calls, which go direct).
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(600)).build().unwrap_or_default();
        let mut wait = 5;
        while let Err(e) = st.embedder.download(&http).await {
            crate::log!("embed: {e}; retrying in {wait} min");
            tokio::time::sleep(std::time::Duration::from_secs(wait * 60)).await;
            wait = (wait * 2).min(240);
        }
        st.embedder.reload(&st.db);
        crate::log!("embed: {} vectors loaded", st.embedder.cache.lock().unwrap().len());
        loop {
            let app2 = app.clone();
            let result = tauri::async_runtime::spawn_blocking(move || {
                let st = app2.state::<crate::App>();
                st.embedder.embed_pending(&st.db, 16)
            })
            .await;
            match result {
                Ok(Ok(0)) => tokio::time::sleep(std::time::Duration::from_secs(20)).await,
                Ok(Ok(n)) => {
                    // Simplest correct cache: reload (cheap at this size).
                    st.embedder.reload(&st.db);
                    crate::log!("embed: embedded {n} chunks");
                }
                Ok(Err(e)) => {
                    crate::log!("embed: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                }
                Err(e) => crate::log!("embed: worker failed: {e}"),
            }
        }
    });
}
