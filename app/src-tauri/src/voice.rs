//! Native microphone capture. Cloud recognition streams PCM directly from Rust.
//! Unconfigured ordinary chat keeps the existing offline Whisper backend.
mod doubao;
pub(crate) mod settings;

use candle_core::{Device, Tensor};
use candle_nn::VarBuilder;
use crate::whisper_model::Whisper;
use candle_transformers::models::whisper::{self as w, audio, Config};
use serde::Serialize;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

pub const MODEL: &str = "whisper-small";
/// Put before a dictated message for the model (never shown): homophones and names may
/// be mis-transcribed, so it reads for the meaning and writes things correctly.
pub const NOTE: &str = "（这段话是语音输入转写的，可能有同音字或专有名词识别错误。请按最合理的意思理解，回答和后续操作里使用正确写法，不要逐字纠正用户；只有当不同的理解会导致明显不同的操作时，才简短确认。）";
const REPO: &str = "openai/whisper-small";
const WEIGHTS: &str = "model.safetensors";
const WEIGHTS_SHA256: &str = "1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b";
const FILES: [&str; 3] = ["config.json", "tokenizer.json", WEIGHTS];
const HOSTS: [&str; 2] = ["https://hf-mirror.com", "https://huggingface.co"];
/// Longest recording kept (seconds); Whisper reads 30 s at a time, so it is transcribed in
/// 30 s pieces.
const MAX_SECONDS: usize = 120;
/// Biases Mandarin towards simplified characters and punctuation (Whisper otherwise often
/// writes traditional characters and no punctuation).
const ZH_PROMPT: &str = "以下是普通话的句子，使用简体中文，带标点符号。";
/// Languages the first decoding step may pick from.
const LANGS: &[&str] = &["zh", "en", "ja", "ko", "yue", "fr", "de", "es", "ru"];

struct Loaded {
    model: Whisper,
    tokenizer: tokenizers::Tokenizer,
    filters: Vec<f32>,
}

struct Recording {
    owner: String,
    id: String,
    live: Option<u64>,
    stop: std::sync::mpsc::Sender<()>,
    cancel: tokio::sync::oneshot::Sender<()>,
}

pub struct Voice {
    cloud: Mutex<settings::Settings>,
    changing: tokio::sync::Mutex<()>,
    /// Where a downloaded model goes (and is used from when there is no bundled one).
    dir: PathBuf,
    /// The model shipped with the app, if any.
    bundled: Option<PathBuf>,
    loaded: Mutex<Option<Arc<Mutex<Loaded>>>>,
    downloading: AtomicBool,
    recording: Mutex<Option<Recording>>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    provider:&'static str,
    ready: bool,
    downloading: bool,
    recording: bool,
}

impl Voice {
    /// `resource_dir`: the app's bundled resources (`voice/whisper-small/`).
    pub fn new(models_dir: PathBuf, resource_dir: Option<PathBuf>) -> Self {
        let candidates = [
            resource_dir.map(|r| r.join("voice").join(MODEL)),
            // Dev builds: the copy scripts/fetch-voice-model.* put in the source tree.
            cfg!(debug_assertions).then(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("voice").join(MODEL)),
        ];
        let bundled = candidates.into_iter().flatten().find(|d| FILES.iter().all(|f| d.join(f).is_file()));
        Self {
            dir: models_dir.join(MODEL),
            bundled,
            loaded: Mutex::new(None),
            downloading: AtomicBool::new(false),
            recording: Mutex::new(None),
            cloud: Mutex::default(),
            changing: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_speech_config(mut self, config_dir: &std::path::Path) -> Self {
        self.cloud = Mutex::new(settings::Settings::load(config_dir));
        self
    }

    fn key(&self) -> Result<Option<doubao::Key>, String> {
        self.cloud.lock().unwrap().key.clone().transpose()
    }

    fn uses_cloud(&self) -> bool {
        self.cloud.lock().unwrap().key.is_some()
    }

    /// The model in use: the bundled one, else the downloaded one.
    fn model_dir(&self) -> &std::path::Path {
        self.bundled.as_deref().unwrap_or(&self.dir)
    }

    fn ready(&self) -> bool {
        self.uses_cloud() || FILES.iter().all(|f| self.model_dir().join(f).is_file())
    }

    fn status(&self) -> Status {
        let cloud = self.key();
        let offline = matches!(cloud, Ok(None));
        Status {
            provider: if offline { "whisper" } else { "doubao" },
            ready: cloud.is_ok() && (!offline || self.ready()),
            downloading: offline && self.downloading.load(Ordering::SeqCst),
            recording: self.recording.lock().unwrap().is_some(),
        }
    }

    fn load(&self) -> Result<Arc<Mutex<Loaded>>, String> {
        if let Some(l) = self.loaded.lock().unwrap().clone() {
            return Ok(l);
        }
        let started = std::time::Instant::now();
        let e = |x: &dyn std::fmt::Display| x.to_string();
        let dir = self.model_dir();
        let cfg: Config = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).map_err(|x| e(&x))?).map_err(|x| e(&x))?;
        let tokenizer = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|x| e(&x))?;
        // SAFETY: the file is ours and not modified while mapped. The bundled weights are
        // f16; VarBuilder hands them out as f32.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[dir.join(WEIGHTS)], w::DTYPE, &Device::Cpu) }.map_err(|x| e(&x))?;
        let filters = mel_filters(cfg.num_mel_bins, w::N_FFT, w::SAMPLE_RATE);
        let model = Whisper::load(&vb, cfg).map_err(|x| e(&x))?;
        let l = Arc::new(Mutex::new(Loaded { model, tokenizer, filters }));
        *self.loaded.lock().unwrap() = Some(l.clone());
        crate::log!("voice: model loaded from {} in {:?}", dir.display(), started.elapsed());
        Ok(l)
    }
}

// ---------- model download ----------

async fn download(app: &AppHandle) -> Result<(), String> {
    let st = app.state::<crate::App>();
    let dir = st.voice.dir.clone();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Large file: through the system proxy if there is one, generous timeout.
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(3600))
        .build()
        .map_err(|e| e.to_string())?;
    for f in FILES {
        let path = dir.join(f);
        if path.is_file() {
            continue;
        }
        let mut last = String::new();
        let mut ok = false;
        for host in HOSTS {
            if st.voice.uses_cloud() { return Err("已切换到云端转写".into()); }
            let url = format!("{host}/{REPO}/resolve/main/{f}");
            match fetch_to(app, &http, &url, &path.with_extension("part"), f == WEIGHTS).await {
                Ok(sum) => {
                    if f == WEIGHTS && sum != WEIGHTS_SHA256 {
                        last = format!("{url}: checksum mismatch");
                        let _ = std::fs::remove_file(path.with_extension("part"));
                        continue;
                    }
                    std::fs::rename(path.with_extension("part"), &path).map_err(|e| e.to_string())?;
                    crate::log!("voice: downloaded {f} from {host}");
                    ok = true;
                    break;
                }
                Err(e) => last = format!("{url}: {e}"),
            }
        }
        if !ok {
            return Err(format!("下载语音模型失败：{last}"));
        }
    }
    Ok(())
}

/// Stream `url` into `to`, continuing a partial file from an earlier attempt and giving
/// up on a connection that stalls for a minute (the caller retries); reports progress for
/// the weights; returns the SHA-256 of the whole file.
async fn fetch_to(app: &AppHandle, http: &reqwest::Client, url: &str, to: &std::path::Path, progress: bool) -> Result<String, String> {
    use sha2::Digest;
    let have = std::fs::metadata(to).map(|m| m.len()).unwrap_or(0);
    let mut req = http.get(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let mut r = req.send().await.map_err(|e| e.to_string())?;
    let resumed = r.status().as_u16() == 206;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    let mut hash = sha2::Sha256::new();
    let mut file = if resumed {
        // Hash what is already there, then append.
        let mut f = std::fs::File::open(to).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut hash).map_err(|e| e.to_string())?;
        std::fs::OpenOptions::new().append(true).open(to).map_err(|e| e.to_string())?
    } else {
        std::fs::File::create(to).map_err(|e| e.to_string())?
    };
    let mut done = if resumed { have } else { 0 };
    let total = r.content_length().map(|n| n + done).unwrap_or(0);
    let mut last_pct = u64::MAX;
    loop {
        let chunk = match tokio::time::timeout(std::time::Duration::from_secs(60), r.chunk()).await {
            Err(_) => return Err("下载停滞超过一分钟".into()),
            Ok(c) => c.map_err(|e| e.to_string())?,
        };
        let Some(chunk) = chunk else { break };
        if app.state::<crate::App>().voice.uses_cloud() { return Err("已切换到云端转写".into()); }
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        hash.update(&chunk);
        done += chunk.len() as u64;
        if progress && total > 0 {
            let pct = done * 100 / total;
            if pct != last_pct {
                last_pct = pct;
                let _ = app.emit("voice:download", serde_json::json!({"pct": pct}));
            }
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    Ok(format!("{:x}", hash.finalize()))
}

// ---------- recording ----------

/// Record the default microphone on a thread of its own (a cpal stream is not `Send`)
/// until stopped. Drain cloud audio incrementally. Only offline mode keeps the full buffer.
fn record(
    stop: std::sync::mpsc::Receiver<()>,
    output: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    continuous: bool,
    events: Events,
) -> Result<(Vec<f32>, u32), String> {
    let level = Arc::new(AtomicU32::new(0));
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or("没有找到麦克风")?;
    let config = device.default_input_config().map_err(|e| format!("麦克风不可用：{e}"))?;
    let rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    let max = MAX_SECONDS * rate as usize;
    let buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(rate as usize * 10)));

    fn push(buf: &Mutex<Vec<f32>>, level: &AtomicU32, frames: impl Iterator<Item = f32>, max: usize) {
        let mut b = buf.lock().unwrap();
        let start = b.len();
        for s in frames {
            if b.len() >= max {
                break;
            }
            b.push(s);
        }
        let new = &b[start..];
        if !new.is_empty() {
            let rms = (new.iter().map(|s| s * s).sum::<f32>() / new.len() as f32).sqrt();
            level.store(((rms * 6.0).min(1.0) * 1000.0) as u32, Ordering::Relaxed);
        }
    }

    let failed = Arc::new(AtomicBool::new(false));
    let fault = failed.clone();
    let err = move |_: cpal::StreamError| fault.store(true, Ordering::Relaxed);
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => {
            let (b, l) = (buf.clone(), level.clone());
            device.build_input_stream(
                &config.clone().into(),
                move |data: &[f32], _: &_| {
                    push(&b, &l, data.chunks(channels).map(|f| f.iter().sum::<f32>() / channels as f32), max)
                },
                err,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let (b, l) = (buf.clone(), level.clone());
            device.build_input_stream(
                &config.clone().into(),
                move |data: &[i16], _: &_| {
                    push(
                        &b,
                        &l,
                        data.chunks(channels)
                            .map(|f| f.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / channels as f32),
                        max,
                    )
                },
                err,
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let (b, l) = (buf.clone(), level.clone());
            device.build_input_stream(
                &config.clone().into(),
                move |data: &[u16], _: &_| {
                    push(
                        &b,
                        &l,
                        data.chunks(channels).map(|f| {
                            f.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).sum::<f32>() / channels as f32
                        }),
                        max,
                    )
                },
                err,
                None,
            )
        }
        other => return Err(format!("不支持的麦克风格式 {other:?}")),
    }
    .map_err(|e| format!("打不开麦克风：{e}（请在系统设置的隐私里允许本应用使用麦克风）"))?;
    stream.play().map_err(|e| format!("打不开麦克风：{e}"))?;
    events.send(Event::Started).map_err(|_| "语音输入窗口已关闭")?;
    let mut stream = Some(stream);
    let mut frame = Vec::new();
    let mut next_meter = std::time::Instant::now();
    let size = (rate as usize * 80 / 1000).max(1);
    let start = std::time::Instant::now();
    loop {
        let finish = !matches!(
            stop.recv_timeout(std::time::Duration::from_millis(40)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) || (!continuous && start.elapsed().as_secs() >= MAX_SECONDS as u64);
        if failed.load(Ordering::Relaxed) {
            return Err("麦克风连接已断开。".into());
        }
        if finish {
            drop(stream.take());
        }
        if let Some(out) = &output {
            {
                let mut samples = buf.lock().unwrap();
                frame.append(&mut *samples);
            }
            let count = if finish { frame.len() } else { frame.len() / size * size };
            for block in frame[..count].chunks(size) {
                let pcm = doubao::pcm16(&resample(block, rate));
                out.try_send(pcm).map_err(|_| "语音数据发送不畅，请检查网络。")?;
            }
            frame.drain(..count);
        }
        if finish {
            break;
        }
        if std::time::Instant::now() >= next_meter {
            next_meter = std::time::Instant::now() + std::time::Duration::from_millis(80);
            events
                .send(Event::Level(level.load(Ordering::Relaxed) as f32 / 1000.0))
                .map_err(|_| "语音窗口已关闭")?;
        }
    }
    let samples = std::mem::take(&mut *buf.lock().unwrap());
    Ok((samples, rate))
}

/// Linear resampling to Whisper's 16 kHz (speech needs no better).
fn resample(samples: &[f32], from: u32) -> Vec<f32> {
    let to = w::SAMPLE_RATE as u32;
    if from == to || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = (samples.len() as f64 / ratio) as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * ratio;
            let j = pos as usize;
            let t = (pos - j as f64) as f32;
            let a = samples[j];
            let b = *samples.get(j + 1).unwrap_or(&a);
            a + (b - a) * t
        })
        .collect()
}

// ---------- Whisper ----------

/// The mel filterbank Whisper was trained with: librosa.filters.mel(sr, n_fft, n_mels),
/// Slaney scale and normalization, as `n_mels × (n_fft/2 + 1)` row-major.
fn mel_filters(n_mels: usize, n_fft: usize, sr: usize) -> Vec<f32> {
    let n_freqs = n_fft / 2 + 1;
    let f_sp = 200.0 / 3.0;
    let (min_log_hz, min_log_mel, logstep) = (1000.0, 1000.0 / (200.0 / 3.0), (6.4f64).ln() / 27.0);
    let hz_to_mel = |hz: f64| if hz >= min_log_hz { min_log_mel + (hz / min_log_hz).ln() / logstep } else { hz / f_sp };
    let mel_to_hz = |m: f64| if m >= min_log_mel { min_log_hz * (logstep * (m - min_log_mel)).exp() } else { f_sp * m };
    let fmax = sr as f64 / 2.0;
    let (mmin, mmax) = (hz_to_mel(0.0), hz_to_mel(fmax));
    let mel_f: Vec<f64> = (0..n_mels + 2).map(|i| mel_to_hz(mmin + (mmax - mmin) * i as f64 / (n_mels + 1) as f64)).collect();
    let fft_freqs: Vec<f64> = (0..n_freqs).map(|i| fmax * i as f64 / (n_freqs - 1) as f64).collect();
    let mut out = vec![0f32; n_mels * n_freqs];
    for m in 0..n_mels {
        let (lo, ce, hi) = (mel_f[m], mel_f[m + 1], mel_f[m + 2]);
        let enorm = 2.0 / (hi - lo);
        for (k, &f) in fft_freqs.iter().enumerate() {
            let lower = (f - lo) / (ce - lo);
            let upper = (hi - f) / (hi - ce);
            out[m * n_freqs + k] = (lower.min(upper).max(0.0) * enorm) as f32;
        }
    }
    out
}

fn token(tok: &tokenizers::Tokenizer, s: &str) -> Result<u32, String> {
    tok.token_to_id(s).ok_or_else(|| format!("tokenizer has no {s}"))
}

/// Transcribe 16 kHz mono audio.
fn transcribe(l: &mut Loaded, pcm: &[f32]) -> Result<String, String> {
    let e = |x: candle_core::Error| x.to_string();
    // Silence: nothing to decode (Whisper would make something up).
    let rms = (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
    if pcm.len() < w::SAMPLE_RATE / 3 || rms < 0.004 {
        return Ok(String::new());
    }
    let cfg = l.model.config.clone();
    let mut out = String::new();
    // 30 s at a time (the encoder's window).
    for piece in pcm.chunks(w::N_SAMPLES) {
        let mel = audio::pcm_to_mel(&cfg, piece, &l.filters);
        let n_mels = cfg.num_mel_bins;
        let mel_len = mel.len() / n_mels;
        let mel = Tensor::from_vec(mel, (1, n_mels, mel_len), &Device::Cpu).map_err(e)?;
        // Only the frames that hold the audio (plus a second), not the 30 s padding:
        // several times faster for a short sentence.
        let frames = ((piece.len() / w::HOP_LENGTH) + 100).min(w::N_FRAMES).min(mel_len);
        let frames = frames + frames % 2;
        let mel = mel.narrow(2, 0, frames.min(mel_len)).map_err(e)?;
        let text = decode(l, &mel)?;
        out.push_str(text.trim());
    }
    Ok(out)
}

fn decode(l: &mut Loaded, mel: &Tensor) -> Result<String, String> {
    let e = |x: candle_core::Error| x.to_string();
    let tok = &l.tokenizer;
    let sot = token(tok, w::SOT_TOKEN)?;
    let eot = token(tok, w::EOT_TOKEN)?;
    let transcribe = token(tok, w::TRANSCRIBE_TOKEN)?;
    let no_ts = token(tok, w::NO_TIMESTAMPS_TOKEN)?;
    let prev = token(tok, "<|startofprev|>")?;
    let t0 = std::time::Instant::now();
    let features = l.model.encoder.forward(mel).map_err(e)?;
    let t_enc = t0.elapsed();
    let vocab = l.model.config.vocab_size;
    let row = |t: &[u32]| Tensor::new(t, &Device::Cpu).and_then(|t| t.unsqueeze(0));

    // Language: the most likely language token after <|startoftranscript|>.
    let lang_ids: Vec<(u32, &str)> = LANGS.iter().filter_map(|c| tok.token_to_id(&format!("<|{c}|>")).map(|id| (id, *c))).collect();
    l.model.decoder.reset();
    let h = l.model.decoder.forward(&row(&[sot]).map_err(e)?, &features).map_err(e)?;
    let logits: Vec<f32> = l.model.decoder.logits(&h).map_err(e)?.to_vec1().map_err(e)?;
    let (lang_id, lang) = lang_ids
        .iter()
        .max_by(|a, b| logits[a.0 as usize].total_cmp(&logits[b.0 as usize]))
        .copied()
        .ok_or("no language tokens")?;

    let mut prompt: Vec<u32> = Vec::new();
    if lang == "zh" {
        prompt.push(prev);
        prompt.extend(tok.encode(ZH_PROMPT, false).map_err(|x| x.to_string())?.get_ids());
    }
    prompt.extend([sot, lang_id, transcribe, no_ts]);

    // Only text and <|endoftext|>: every special token after it (languages, tasks,
    // timestamps) and the config's suppressed tokens are masked.
    let mut mask = vec![0f32; vocab];
    for (i, m) in mask.iter_mut().enumerate() {
        if (i as u32) > eot || l.model.config.suppress_tokens.contains(&(i as u32)) {
            *m = f32::NEG_INFINITY;
        }
    }
    let mask = Tensor::new(mask.as_slice(), &Device::Cpu).map_err(e)?;

    // The prompt in one pass, then one token per step (the decoder caches the rest).
    l.model.decoder.reset();
    let mut h = l.model.decoder.forward(&row(&prompt).map_err(e)?, &features).map_err(e)?;
    let mut out: Vec<u32> = Vec::new();
    let max_len = l.model.config.max_target_positions - prompt.len() - 1;
    for _ in 0..max_len.min(200) {
        let logits = l.model.decoder.logits(&h).map_err(e)?.broadcast_add(&mask).map_err(e)?;
        let next = logits.argmax(0).map_err(e)?.to_scalar::<u32>().map_err(e)?;
        if next == eot {
            break;
        }
        out.push(next);
        // A decoding stuck in a loop (Whisper's known failure): stop.
        let n = out.len();
        if n >= 12 && out[n - 6..] == out[n - 12..n - 6] {
            out.truncate(n - 6);
            break;
        }
        h = l.model.decoder.forward(&row(&[next]).map_err(e)?, &features).map_err(e)?;
    }
    crate::log!("voice: encoder {t_enc:?}, {} tokens in {:?} total ({lang})", out.len(), t0.elapsed());
    tok.decode(&out, true).map_err(|x| x.to_string())
}

// ---------- commands ----------

/// Fetch the model in the background after startup (retrying with backoff), so voice
/// input simply works when first used.
pub fn setup(app: &AppHandle) {
    if app.state::<crate::App>().voice.uses_cloud() { return; }
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        // Let startup (and the first-run key setup) settle first.
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        let mut wait = 2u64;
        loop {
            let st = h.state::<crate::App>();
            if st.voice.ready() {
                return;
            }
            if !st.is_configured() {
                // Not set up yet: the restart after the key brings us back here.
                return;
            }
            if !st.voice.downloading.swap(true, Ordering::SeqCst) {
                crate::log!("voice: fetching the model");
                let r = download(&h).await;
                st.voice.downloading.store(false, Ordering::SeqCst);
                if st.voice.uses_cloud() { return; }
                match r {
                    Ok(()) => {
                        let _ = h.emit("voice:ready", ());
                        return;
                    }
                    Err(e) => {
                        crate::log!("voice: {e}; retrying in {wait} min");
                        let _ = h.emit("voice:error", e);
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(wait * 60)).await;
            wait = (wait * 2).min(120);
        }
    });
}

#[tauri::command]
pub fn voice_status(app: AppHandle) -> Status {
    app.state::<crate::App>().voice.status()
}

/// Download the model in the background (progress as `voice:download`, then
/// `voice:ready` or `voice:error`).
#[tauri::command]
pub fn voice_prepare(app: AppHandle) {
    let st = app.state::<crate::App>();
    if st.voice.ready() || st.voice.downloading.swap(true, Ordering::SeqCst) {
        return;
    }
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let r = download(&h).await;
        let st = h.state::<crate::App>();
        st.voice.downloading.store(false, Ordering::SeqCst);
        if st.voice.uses_cloud() { return; }
        match r {
            Ok(()) => {
                let _ = h.emit("voice:ready", ());
                // Load it now, so the first transcription is not slow.
                let h2 = h.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let _ = h2.state::<crate::App>().voice.load();
                });
            }
            Err(e) => {
                crate::log!("voice: {e}");
                let _ = h.emit("voice:error", e);
            }
        }
    });
}

#[derive(Serialize, Clone)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Event {
    Started,
    Level(f32),
    Partial(String),
    Final(String),
    Done(String),
    Error(String),
}

type Events = tauri::ipc::Channel<Event>;

enum Cloud {
    Doubao(doubao::Key),
    Omni(u64, crate::live::settings::VideoKey),
}

// Each recording has its own channel, owner and cancellation signal. A closing
// Live bar can never stop a hold-to-talk recording in the main panel.
async fn capture(
    app: AppHandle,
    live: Option<u64>,
    id: String,
    cloud: Option<Cloud>,
    stop: std::sync::mpsc::Receiver<()>,
    events: Events,
) -> Result<String, String> {
    let (tx, rx) = tokio::sync::mpsc::channel(144);
    let output = cloud.as_ref().map(|_| tx);
    let updates = events.clone();
    let reader = async move {
        tauri::async_runtime::spawn_blocking(move || record(stop, output, live.is_some(), updates))
            .await
            .map_err(|_| "麦克风线程已结束".to_string())?
    };
    if let Some(Cloud::Omni(session, key)) = cloud {
        let worker = crate::live::omni(&app, session, &id, key, rx, events);
        tokio::try_join!(reader, worker)?;
        return Ok(String::new());
    }
    if let Some(Cloud::Doubao(key)) = cloud {
        let mut prior = String::new();
        let worker = doubao::recognize(key, rx, |update| {
            use doubao::Update::*;
            let send = |e| events.send(e).map_err(|_| "语音输入窗口已关闭".to_string());
            match update {
                Speaking => {
                    if let Some(session) = live {
                        crate::live::speech_started(&app, session, &id)?;
                    }
                }
                Partial(text) => {
                    if let Some(session)=live {
                        crate::live::speech_partial(&app,session,&id,&text);
                    }
                    send(Event::Partial(if live.is_some() { text } else { format!("{prior}{text}") }))?
                }
                Final { text, more } => {
                    if let Some(session) = live {
                        crate::live::speech_final(&app, session, &id, text.clone(), more)?;
                        send(Event::Final(text))?;
                    } else if !text.is_empty() {
                        prior.push_str(&text);
                        prior.push(' ');
                        send(Event::Partial(prior.trim().to_owned()))?;
                    }
                }
            }
            Ok(())
        });
        let (_, text) = tokio::try_join!(reader, worker)?;
        return Ok(text);
    }
    let (samples, rate) = reader.await?;
    tauri::async_runtime::spawn_blocking(move || {
        let pcm = resample(&samples, rate);
        let loaded = app.state::<crate::App>().voice.load()?;
        transcribe(&mut loaded.lock().unwrap(), &pcm)
    })
    .await
    .map_err(|_| "本地语音转写失败".to_owned())?
}

#[tauri::command]
pub fn voice_start(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: String,
    session: Option<u64>,
    on_event: Events,
) -> Result<(), String> {
    let owner = window.label().to_owned();
    if !matches!((owner.as_str(), session), ("main", None) | ("live-bar", Some(_)))
        || id.is_empty()
        || id.len() > 80
    {
        return Err("语音输入窗口无效".into());
    }
    let st = app.state::<crate::App>();
    let cloud = if let Some(s) = session && let Some(key) = crate::live::settings::session_key(&app)? {
        Some(Cloud::Omni(s, key))
    } else {
        st.voice.key()?.map(Cloud::Doubao)
    };
    if session.is_some() && cloud.is_none() {
        return Err("请在左上角设置里配置视频流模型或豆包语音。".into());
    }
    if cloud.is_none() && !st.voice.ready() {
        return Err("本地语音模型尚未就绪".into());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (cancel, cancelled) = tokio::sync::oneshot::channel();
    {
        let mut rec = st.voice.recording.lock().unwrap();
        if rec.is_some() {
            return Err("另一个窗口正在使用麦克风。".into());
        }
        if let Some(s) = session {
            crate::live::voice_open(&app, s, &id)?;
        }
        *rec = Some(Recording { owner, id: id.clone(), live: session, stop: tx, cancel });
    }
    if cloud.is_none() {
        let h = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _ = h.state::<crate::App>().voice.load();
        });
    }
    tauri::async_runtime::spawn(async move {
        let result = tokio::select! {
            biased;
            _=cancelled=>return,
            result=capture(app.clone(),session,id.clone(),cloud,rx,on_event.clone())=>result,
        };
        if let Some(s) = session {
            crate::live::trace::Trace::session(s).record("voice_capture_result",
                serde_json::json!({"recording": id, "ok": result.is_ok()}),
                || serde_json::json!({"error": result.as_ref().err()}));
            crate::live::voice_end(&app, s, &id);
        }
        let st = app.state::<crate::App>();
        let mut slot = st.voice.recording.lock().unwrap();
        if slot.as_ref().is_some_and(|r| r.id == id) {
            slot.take();
            drop(slot);
            let _ = on_event.send(match result {
                Ok(text) => Event::Done(if session.is_some() { String::new() } else { text }),
                Err(e) => Event::Error(e),
            });
        }
    });
    Ok(())
}

#[tauri::command]
pub fn voice_stop(app: AppHandle, window: tauri::WebviewWindow, id: String) -> Result<(), String> {
    let st = app.state::<crate::App>();
    let slot = st.voice.recording.lock().unwrap();
    let rec = slot.as_ref().filter(|r| r.owner == window.label() && r.id == id).ok_or("录音已结束")?;
    let _ = rec.stop.send(());
    Ok(())
}

fn cancel(app: &AppHandle, owns: impl FnOnce(&Recording) -> bool) {
    let Some(st) = app.try_state::<crate::App>() else { return };
    let mut slot = st.voice.recording.lock().unwrap();
    if !slot.as_ref().is_some_and(owns) {
        return;
    }
    let rec = slot.take().unwrap();
    drop(slot);
    let _ = rec.stop.send(());
    let _ = rec.cancel.send(());
    if let Some(session) = rec.live {
        crate::live::voice_cancel(app, session, &rec.id);
    }
}

pub(crate) fn cancel_live(app: &AppHandle, session: u64) {
    cancel(app, |r| r.live == Some(session))
}

#[tauri::command]
pub fn voice_cancel(app: AppHandle, window: tauri::WebviewWindow, id: String) {
    cancel(&app, |r| r.owner == window.label() && r.id == id)
}

/// Decode a 16-bit PCM WAV buffer (mono or stereo) into f32 samples and its sample rate.
fn decode_wav_pcm16(bytes: &[u8]) -> Result<(Vec<f32>, u32), String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("无效的 WAV 音频格式".into());
    }
    let mut pos = 12usize;
    let mut sample_rate = 16000u32;
    let mut channels = 1u16;
    let mut bits_per_sample = 16u16;
    let mut data_slice: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(bytes.len());
        if id == b"fmt " && end - start >= 16 {
            let fmt = u16::from_le_bytes([bytes[start], bytes[start + 1]]);
            if fmt != 1 {
                return Err(format!("仅支持 PCM WAV (got format {fmt})"));
            }
            channels = u16::from_le_bytes([bytes[start + 2], bytes[start + 3]]).max(1);
            sample_rate = u32::from_le_bytes([bytes[start + 4], bytes[start + 5], bytes[start + 6], bytes[start + 7]]).max(8000);
            bits_per_sample = u16::from_le_bytes([bytes[start + 14], bytes[start + 15]]);
        } else if id == b"data" {
            data_slice = Some(&bytes[start..end]);
            break;
        }
        pos = start.saturating_add(size + (size & 1));
    }
    let data = data_slice.ok_or("WAV 缺少音频数据")?;
    if bits_per_sample != 16 {
        return Err(format!("仅支持 16-bit PCM WAV (got {bits_per_sample}-bit)"));
    }
    let frame_bytes = (channels as usize) * 2;
    let max_frames = (sample_rate as usize) * MAX_SECONDS;
    let mut samples = Vec::with_capacity((data.len() / frame_bytes).min(max_frames));
    for frame in data.chunks_exact(frame_bytes).take(max_frames) {
        let mut acc = 0.0f32;
        for ch in 0..(channels as usize) {
            let s = i16::from_le_bytes([frame[ch * 2], frame[ch * 2 + 1]]) as f32 / 32768.0;
            acc += s;
        }
        samples.push(acc / channels as f32);
    }
    if samples.is_empty() {
        return Err("录音为空".into());
    }
    Ok((samples, sample_rate))
}

/// Mobile supplies a complete PCM WAV. It uses the same provider without disclosing the key.
pub async fn transcribe_wav(app: AppHandle, wav_bytes: Vec<u8>) -> Result<String, String> {
    let configured = app.state::<crate::App>().voice.key()?;
    if let Some(key) = configured {
        let pcm = tauri::async_runtime::spawn_blocking(move || {
            let (samples, rate) = decode_wav_pcm16(&wav_bytes)?;
            Ok::<_, String>(resample(&samples, rate))
        })
        .await
        .map_err(|_| "无法解码音频")??;
        return doubao::from_samples(key, pcm).await;
    }
    let h = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (samples, rate) = decode_wav_pcm16(&wav_bytes)?;
        let pcm = resample(&samples, rate);
        let started = std::time::Instant::now();
        let loaded = h.state::<crate::App>().voice.load()?;
        let text = transcribe(&mut loaded.lock().unwrap(), &pcm)?;
        crate::log!(
            "voice(mobile): {:.1}s of audio -> {} chars in {:?}",
            pcm.len() as f32 / 16000.0,
            text.chars().count(),
            started.elapsed()
        );
        Ok(text)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mel_filters_match_librosa_shape_and_normalization() {
        let f = mel_filters(80, 400, 16000);
        assert_eq!(f.len(), 80 * 201);
        // Every band has weight, and Slaney-normalized triangles have equal area in Hz.
        for m in 0..80 {
            assert!(f[m * 201..(m + 1) * 201].iter().any(|&v| v > 0.0), "band {m} empty");
        }
        // Against Whisper's own assets/mel_filters.npz ("mel_80").
        assert!((f[1] - 0.024862595).abs() < 1e-5, "got {}", f[1]);
        assert!((f[201 + 2] - 0.022871772).abs() < 1e-5, "got {}", f[201 + 2]);
        let band40 = f[40 * 201..41 * 201].iter().cloned().fold(0.0f32, f32::max);
        assert!((band40 - 0.014735566).abs() < 1e-5, "got {band40}");
        let band79 = &f[79 * 201..80 * 201];
        let argmax = (0..201).max_by(|&a, &b| band79[a].total_cmp(&band79[b])).unwrap();
        assert_eq!(argmax, 192);
    }

    #[test]
    fn resampling_keeps_duration() {
        let s: Vec<f32> = (0..48000).map(|i| (i as f32 / 10.0).sin()).collect();
        assert_eq!(resample(&s, 48000).len(), 16000);
        assert_eq!(resample(&s[..16000], 16000).len(), 16000);
    }

    /// Needs the model in $RIKKA_WHISPER_DIR and a 16 kHz mono f32le file in
    /// $RIKKA_WHISPER_PCM: `cargo test --lib voice -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn transcribes_a_sample() {
        let dir = PathBuf::from(std::env::var("RIKKA_WHISPER_DIR").unwrap());
        let raw = std::fs::read(std::env::var("RIKKA_WHISPER_PCM").unwrap()).unwrap();
        let pcm: Vec<f32> = raw.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let v = Voice { bundled: Some(dir.clone()), ..Voice::new(dir.clone(), None) };
        let l = v.load().unwrap();
        let t = std::time::Instant::now();
        let text = transcribe(&mut l.lock().unwrap(), &pcm).unwrap();
        println!("{:.1}s audio -> {text:?} in {:?}", pcm.len() as f32 / 16000.0, t.elapsed());
        assert!(!text.is_empty());
    }
}
