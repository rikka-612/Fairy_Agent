#!/bin/sh
# Fetch the voice-input model (openai/whisper-small) into src-tauri/voice/whisper-small/,
# as f16 (~485 MB): dev builds read it from there and `pnpm release` bundles it.
#   sh scripts/fetch-voice-model.sh [existing-download-dir]
set -e
root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/src-tauri/voice/whisper-small"
sha=1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b  # f32 model.safetensors
if [ -f "$dest/model.safetensors" ] && [ -z "$1" ]; then echo "already present: $dest"; exit 0; fi
work=${1:-${TMPDIR:-/tmp}/whisper-small-f32}
mkdir -p "$work" "$dest"
for f in config.json tokenizer.json model.safetensors; do
  [ -f "$work/$f" ] && continue
  ok=
  for h in https://hf-mirror.com https://huggingface.co; do
    if curl -fL --retry 5 --retry-delay 3 --speed-limit 10000 --speed-time 60 -C - -o "$work/$f.part" "$h/openai/whisper-small/resolve/main/$f"; then
      mv "$work/$f.part" "$work/$f"; ok=1; break
    fi
  done
  [ -n "$ok" ] || { echo "download failed: $f" >&2; exit 1; }
done
got=$(shasum -a 256 "$work/model.safetensors" | cut -d' ' -f1)
[ "$got" = "$sha" ] || { echo "model.safetensors checksum mismatch ($got)" >&2; exit 1; }
cp "$work/config.json" "$work/tokenizer.json" "$dest/"
(cd "$root/src-tauri" && cargo run --release --example whisper_fp16 -- "$work/model.safetensors" "$dest/model.safetensors")
ls -l "$dest"
