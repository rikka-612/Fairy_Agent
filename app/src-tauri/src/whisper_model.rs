//! Whisper (encoder + decoder), adapted from candle-transformers' `whisper::model` (MIT /
//! Apache-2.0) with one change: the decoder keeps a self-attention key/value cache, so
//! each new token costs one position instead of re-running the whole sequence (the
//! upstream decoder recomputes everything every step: ~320 ms per token for whisper-small
//! on an Intel laptop CPU, vs a few tens of ms with the cache), and the decoder's weights
//! are quantized to 8 bits when loaded: generating a token is bound by reading the
//! weights from memory (~600 MB per token in f32), so a quarter of the bytes is about a
//! quarter of the time. The encoder runs once per utterance and stays f32.

use candle_core::quantized::{GgmlDType, QMatMul, QTensor};
use candle_core::{Device, IndexOp, Result, Tensor};
use candle_nn::{embedding, Conv1d, Conv1dConfig, Embedding, LayerNorm, Module, VarBuilder};

/// A linear layer, f32 or 8-bit quantized.
enum Linear {
    F32(candle_nn::Linear),
    Q8 { w: QMatMul, b: Option<Tensor> },
}

impl Linear {
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        match self {
            Linear::F32(l) => l.forward(x),
            Linear::Q8 { w, b } => {
                let y = w.forward(x)?;
                match b {
                    Some(b) => y.broadcast_add(b),
                    None => Ok(y),
                }
            }
        }
    }
}

fn lin(d_in: usize, d_out: usize, bias: bool, q8: bool, vb: VarBuilder) -> Result<Linear> {
    let w = vb.get((d_out, d_in), "weight")?;
    let b = if bias { Some(vb.get(d_out, "bias")?) } else { None };
    if q8 {
        Ok(Linear::Q8 { w: QMatMul::from_qtensor(QTensor::quantize(&w, GgmlDType::Q8_0)?)?, b })
    } else {
        Ok(Linear::F32(candle_nn::Linear::new(w, b)))
    }
}
use candle_transformers::models::whisper::Config;

fn conv1d(in_c: usize, out_c: usize, k: usize, config: Conv1dConfig, vb: VarBuilder) -> Result<Conv1d> {
    let weight = vb.get((out_c, in_c, k), "weight")?;
    let bias = vb.get(out_c, "bias")?;
    Ok(Conv1d::new(weight, Some(bias), config))
}

fn layer_norm(size: usize, vb: VarBuilder) -> Result<LayerNorm> {
    Ok(LayerNorm::new(vb.get(size, "weight")?, vb.get(size, "bias")?, 1e-5))
}

struct MultiHeadAttention {
    query: Linear,
    key: Linear,
    value: Linear,
    out: Linear,
    n_head: usize,
    /// Cross-attention: the projected audio features (computed once per utterance).
    /// Self-attention: the keys/values of all positions so far.
    cache: Option<(Tensor, Tensor)>,
}

impl MultiHeadAttention {
    fn load(n_state: usize, n_head: usize, q8: bool, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            query: lin(n_state, n_state, true, q8, vb.pp("q_proj"))?,
            key: lin(n_state, n_state, false, q8, vb.pp("k_proj"))?,
            value: lin(n_state, n_state, true, q8, vb.pp("v_proj"))?,
            out: lin(n_state, n_state, true, q8, vb.pp("out_proj"))?,
            n_head,
            cache: None,
        })
    }

    /// `xa`: audio features (cross-attention). `cached`: self-attention appends to and
    /// attends over the cache (decoder); without it (encoder) nothing is kept.
    fn forward(&mut self, x: &Tensor, xa: Option<&Tensor>, mask: Option<&Tensor>, cached: bool) -> Result<Tensor> {
        let q = self.query.forward(x)?;
        let (k, v) = match xa {
            Some(xa) => {
                if self.cache.is_none() {
                    self.cache = Some((self.key.forward(xa)?, self.value.forward(xa)?));
                }
                self.cache.clone().unwrap()
            }
            None => {
                let (k, v) = (self.key.forward(x)?, self.value.forward(x)?);
                if cached {
                    let (k, v) = match &self.cache {
                        Some((pk, pv)) => (Tensor::cat(&[pk, &k], 1)?, Tensor::cat(&[pv, &v], 1)?),
                        None => (k, v),
                    };
                    self.cache = Some((k.clone(), v.clone()));
                    (k, v)
                } else {
                    (k, v)
                }
            }
        };
        let wv = self.qkv_attention(&q, &k, &v, mask)?;
        self.out.forward(&wv)
    }

    fn reshape_head(&self, x: &Tensor) -> Result<Tensor> {
        let (b, n, s) = x.dims3()?;
        x.reshape((b, n, self.n_head, s / self.n_head))?.transpose(1, 2)
    }

    fn qkv_attention(&self, q: &Tensor, k: &Tensor, v: &Tensor, mask: Option<&Tensor>) -> Result<Tensor> {
        let (_, n_q, n_state) = q.dims3()?;
        let n_k = k.dim(1)?;
        let scale = ((n_state / self.n_head) as f64).powf(-0.25);
        let q = (self.reshape_head(q)? * scale)?;
        let k = (self.reshape_head(k)?.transpose(2, 3)? * scale)?;
        let v = self.reshape_head(v)?.contiguous()?;
        let mut qk = q.matmul(&k)?;
        if let Some(mask) = mask {
            // The new rows (the last n_q positions) against all keys so far.
            qk = qk.broadcast_add(&mask.i((n_k - n_q..n_k, 0..n_k))?)?;
        }
        let w = candle_nn::ops::softmax_last_dim(&qk)?;
        w.matmul(&v)?.transpose(1, 2)?.flatten_from(2)
    }
}

struct ResidualAttentionBlock {
    attn: MultiHeadAttention,
    attn_ln: LayerNorm,
    cross_attn: Option<(MultiHeadAttention, LayerNorm)>,
    mlp_linear1: Linear,
    mlp_linear2: Linear,
    mlp_ln: LayerNorm,
}

impl ResidualAttentionBlock {
    /// `ca`: with cross-attention (decoder blocks, which are also quantized).
    fn load(n_state: usize, n_head: usize, ca: bool, vb: VarBuilder) -> Result<Self> {
        let q8 = ca;
        let cross_attn = if ca {
            // Its keys/values project the whole audio (hundreds of rows, once): f32, where
            // a quantized matmul over many rows is slow.
            let va = vb.pp("encoder_attn");
            let a = MultiHeadAttention {
                query: lin(n_state, n_state, true, q8, va.pp("q_proj"))?,
                key: lin(n_state, n_state, false, false, va.pp("k_proj"))?,
                value: lin(n_state, n_state, true, false, va.pp("v_proj"))?,
                out: lin(n_state, n_state, true, q8, va.pp("out_proj"))?,
                n_head,
                cache: None,
            };
            Some((a, layer_norm(n_state, vb.pp("encoder_attn_layer_norm"))?))
        } else {
            None
        };
        Ok(Self {
            attn: MultiHeadAttention::load(n_state, n_head, q8, vb.pp("self_attn"))?,
            attn_ln: layer_norm(n_state, vb.pp("self_attn_layer_norm"))?,
            cross_attn,
            mlp_linear1: lin(n_state, n_state * 4, true, q8, vb.pp("fc1"))?,
            mlp_linear2: lin(n_state * 4, n_state, true, q8, vb.pp("fc2"))?,
            mlp_ln: layer_norm(n_state, vb.pp("final_layer_norm"))?,
        })
    }

    fn forward(&mut self, x: &Tensor, xa: Option<&Tensor>, mask: Option<&Tensor>, cached: bool) -> Result<Tensor> {
        let attn = self.attn.forward(&self.attn_ln.forward(x)?, None, mask, cached)?;
        let mut x = (x + attn)?;
        if let Some((attn, ln)) = &mut self.cross_attn {
            x = (&x + attn.forward(&ln.forward(&x)?, xa, None, cached)?)?;
        }
        let mlp = self.mlp_linear2.forward(&self.mlp_linear1.forward(&self.mlp_ln.forward(&x)?)?.gelu()?)?;
        x + mlp
    }

    fn reset(&mut self) {
        self.attn.cache = None;
        if let Some((a, _)) = &mut self.cross_attn {
            a.cache = None;
        }
    }
}

fn sinusoids(length: usize, channels: usize, device: &Device) -> Result<Tensor> {
    let max_timescale = 10000f32;
    let inc = max_timescale.ln() / (channels / 2 - 1) as f32;
    let inv: Vec<f32> = (0..channels / 2).map(|i| (i as f32 * -inc).exp()).collect();
    let inv = Tensor::new(inv.as_slice(), device)?.unsqueeze(0)?;
    let arange = Tensor::arange(0, length as u32, device)?.to_dtype(candle_core::DType::F32)?.unsqueeze(1)?;
    let sh = (length, channels / 2);
    let t = (arange.broadcast_as(sh)? * inv.broadcast_as(sh)?)?;
    Tensor::cat(&[t.sin()?, t.cos()?], 1)
}

pub struct AudioEncoder {
    conv1: Conv1d,
    conv2: Conv1d,
    positional_embedding: Tensor,
    blocks: Vec<ResidualAttentionBlock>,
    ln_post: LayerNorm,
}

impl AudioEncoder {
    fn load(vb: VarBuilder, cfg: &Config) -> Result<Self> {
        let n_state = cfg.d_model;
        let c1 = Conv1dConfig { padding: 1, stride: 1, groups: 1, dilation: 1, cudnn_fwd_algo: None };
        let c2 = Conv1dConfig { padding: 1, stride: 2, groups: 1, dilation: 1, cudnn_fwd_algo: None };
        Ok(Self {
            conv1: conv1d(cfg.num_mel_bins, n_state, 3, c1, vb.pp("conv1"))?,
            conv2: conv1d(n_state, n_state, 3, c2, vb.pp("conv2"))?,
            positional_embedding: sinusoids(cfg.max_source_positions, n_state, vb.device())?,
            blocks: (0..cfg.encoder_layers)
                .map(|i| ResidualAttentionBlock::load(n_state, cfg.encoder_attention_heads, false, vb.pp(format!("layers.{i}"))))
                .collect::<Result<Vec<_>>>()?,
            ln_post: layer_norm(n_state, vb.pp("layer_norm"))?,
        })
    }

    pub fn forward(&mut self, x: &Tensor) -> Result<Tensor> {
        let x = self.conv1.forward(x)?.gelu()?;
        let x = self.conv2.forward(&x)?.gelu()?.transpose(1, 2)?;
        let seq = x.dim(1)?;
        let mut x = x.broadcast_add(&self.positional_embedding.narrow(0, 0, seq)?)?;
        for b in self.blocks.iter_mut() {
            x = b.forward(&x, None, None, false)?;
        }
        self.ln_post.forward(&x)
    }
}

pub struct TextDecoder {
    token_embedding: Embedding,
    positional_embedding: Tensor,
    blocks: Vec<ResidualAttentionBlock>,
    ln: LayerNorm,
    mask: Tensor,
    /// The token embedding as a quantized output projection (vocabulary logits).
    unembed: QMatMul,
    /// Positions already in the self-attention caches.
    offset: usize,
}

impl TextDecoder {
    fn load(vb: VarBuilder, cfg: &Config) -> Result<Self> {
        let n_state = cfg.d_model;
        let n_ctx = cfg.max_target_positions;
        let mask: Vec<f32> = (0..n_ctx).flat_map(|i| (0..n_ctx).map(move |j| if j > i { f32::NEG_INFINITY } else { 0.0 })).collect();
        let token_embedding = embedding(cfg.vocab_size, n_state, vb.pp("embed_tokens"))?;
        let unembed = QMatMul::from_qtensor(QTensor::quantize(token_embedding.embeddings(), GgmlDType::Q8_0)?)?;
        Ok(Self {
            token_embedding,
            unembed,
            positional_embedding: vb.get((n_ctx, n_state), "embed_positions.weight")?,
            blocks: (0..cfg.decoder_layers)
                .map(|i| ResidualAttentionBlock::load(n_state, cfg.decoder_attention_heads, true, vb.pp(format!("layers.{i}"))))
                .collect::<Result<Vec<_>>>()?,
            ln: layer_norm(n_state, vb.pp("layer_norm"))?,
            mask: Tensor::from_vec(mask, (n_ctx, n_ctx), vb.device())?,
            offset: 0,
        })
    }

    /// Start a new utterance (clears both caches).
    pub fn reset(&mut self) {
        self.offset = 0;
        for b in self.blocks.iter_mut() {
            b.reset();
        }
    }

    /// Feed the next tokens (all of the prompt first, then one at a time); returns the
    /// hidden state of the last one.
    pub fn forward(&mut self, tokens: &Tensor, xa: &Tensor) -> Result<Tensor> {
        let n = tokens.dim(1)?;
        let emb = self.token_embedding.forward(tokens)?;
        let mut x = emb.broadcast_add(&self.positional_embedding.narrow(0, self.offset, n)?)?;
        for b in self.blocks.iter_mut() {
            x = b.forward(&x, Some(xa), Some(&self.mask), true)?;
        }
        self.offset += n;
        let x = self.ln.forward(&x)?;
        x.i((.., n - 1..n, ..))
    }

    pub fn logits(&self, h: &Tensor) -> Result<Tensor> {
        self.unembed.forward(&h.i(0)?)?.i(0)
    }
}

pub struct Whisper {
    pub encoder: AudioEncoder,
    pub decoder: TextDecoder,
    pub config: Config,
}

impl Whisper {
    pub fn load(vb: &VarBuilder, config: Config) -> Result<Self> {
        Ok(Self {
            encoder: AudioEncoder::load(vb.pp("model.encoder"), &config)?,
            decoder: TextDecoder::load(vb.pp("model.decoder"), &config)?,
            config,
        })
    }
}
