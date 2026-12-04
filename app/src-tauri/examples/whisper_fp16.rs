//! Convert Whisper's f32 weights to f16 for bundling (half the size; Whisper was trained
//! in f16, so nothing is lost). voice.rs loads them back as f32.
//!
//!   cargo run --release --example whisper_fp16 -- <in.safetensors> <out.safetensors>
//!
//! Used by scripts/fetch-voice-model.{ps1,sh}.
use candle_core::{DType, Device};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: whisper_fp16 <in.safetensors> <out.safetensors>");
        std::process::exit(2);
    }
    let tensors = candle_core::safetensors::load(&args[1], &Device::Cpu).expect("reading the weights");
    let mut out = std::collections::HashMap::new();
    for (name, t) in tensors {
        let t = if t.dtype() == DType::F32 { t.to_dtype(DType::F16).expect("converting") } else { t };
        out.insert(name, t);
    }
    candle_core::safetensors::save(&out, &args[2]).expect("writing the weights");
    println!("wrote {} tensors to {}", out.len(), args[2]);
}
