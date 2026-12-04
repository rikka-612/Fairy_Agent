# Fetch the voice-input model (openai/whisper-small) into src-tauri/voice/whisper-small/,
# as f16 (~485 MB): dev builds read it from there and `pnpm release` bundles it.
#
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-voice-model.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-voice-model.ps1 -Source D:\whisper-small   # reuse a download
param([string]$Source = "")
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Write-Output "fetch-voice-model"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root "src-tauri\voice\whisper-small"
$sha = "1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b"  # f32 model.safetensors
if ((Test-Path (Join-Path $dest "model.safetensors")) -and -not $Source) {
    Write-Output "already present: $dest"
    exit 0
}
$work = if ($Source) { $Source } else { Join-Path ([IO.Path]::GetTempPath()) "whisper-small-f32" }
New-Item -ItemType Directory -Force -Path $work, $dest | Out-Null
foreach ($f in "config.json", "tokenizer.json", "model.safetensors") {
    $out = Join-Path $work $f
    if (Test-Path $out) { continue }
    $ok = $false
    foreach ($h in "https://hf-mirror.com", "https://huggingface.co") {
        # curl resumes a partial file (-C -) and gives up on a stalled connection.
        & curl.exe -fL --retry 5 --retry-delay 3 --speed-limit 10000 --speed-time 60 -C - -o "$out.part" "$h/openai/whisper-small/resolve/main/$f"
        if ($LASTEXITCODE -eq 0) { Move-Item -Force "$out.part" $out; $ok = $true; break }
    }
    if (-not $ok) { throw "download failed: $f" }
}
$got = (Get-FileHash (Join-Path $work "model.safetensors") -Algorithm SHA256).Hash.ToLower()
if ($got -ne $sha) { throw "model.safetensors checksum mismatch ($got)" }
Copy-Item (Join-Path $work "config.json"), (Join-Path $work "tokenizer.json") $dest -Force
Push-Location (Join-Path $root "src-tauri")
try {
    & cargo run --release --example whisper_fp16 -- (Join-Path $work "model.safetensors") (Join-Path $dest "model.safetensors")
    if ($LASTEXITCODE -ne 0) { throw "conversion failed" }
} finally { Pop-Location }
Get-ChildItem $dest | ForEach-Object { "{0,12}  {1}" -f $_.Length, $_.Name }
