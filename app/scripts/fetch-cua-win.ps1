# Build the pinned Windows driver with Fairy's UIA traversal and untitled window fixes.
param([string]$ArchivePath = "")
$ErrorActionPreference = "Stop"

$dest = Join-Path (Split-Path -Parent $PSScriptRoot) "src-tauri\cua-win"
$tmp = Join-Path $env:TEMP ("cua-win-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp,$dest | Out-Null
try {
    # Preserve the explicit offline install of the original 0.73.7 release.
    if ($ArchivePath) {
        $sha = "d8a984cfad3207abab60fdf80e14b9aeefb81f7676d6f71941611efa264abf7c"
        if ((Get-FileHash $ArchivePath -Algorithm SHA256).Hash -ne $sha) { throw "Archive SHA256 mismatch" }
        Expand-Archive -Path $ArchivePath -DestinationPath $tmp
        $dir = (Get-ChildItem $tmp -Filter "cua-driver.exe" -Recurse).DirectoryName
        $exe = Join-Path $dir "cua-driver.exe"
        $sha = "343d6e7667e2851e3c914c43bbdc9589220c9369e686665595c49f868e185042"
        if ((Get-FileHash $exe -Algorithm SHA256).Hash -ne $sha) { throw "Executable SHA256 mismatch" }
        Write-Warning "Installing the unpatched upstream driver. Omit -ArchivePath for the UIA self-link and untitled window fixes."
        Copy-Item $exe,(Join-Path $dir "LICENSE"),(Join-Path $dir "THIRD_PARTY_NOTICES.md") $dest -Force
        return
    }

    $revision = "fb3fb6b9a05ac64c9a3775e226814aab2718a0c9"
    git clone --config core.autocrlf=false --depth 1 --filter=blob:none --sparse --branch cua-driver-rs-v0.73.7 https://github.com/trycua/cua.git $tmp
    if ($LASTEXITCODE -or (git -C $tmp rev-parse HEAD) -ne $revision) { throw "Cannot verify Cua source revision" }
    git -C $tmp sparse-checkout set --skip-checks libs/cua-driver/rust libs/cua/skills `
        libs/cua/crates/cua-agent-setup libs/cua/crates/cua-home libs/cua/crates/cua-telemetry `
        libs/cua/crates/cua-teleport/src/ux libs/images/sandbox-images.json
    if ($LASTEXITCODE) { throw "Cannot check out Cua sources" }
    git -C $tmp apply --ignore-space-change (Join-Path $PSScriptRoot "cua-win-uia.patch")
    if ($LASTEXITCODE) { throw "Cannot apply the UIA fix" }

    $driver = Join-Path $tmp "libs\cua-driver\rust"
    $target = Join-Path (Split-Path $dest) "target\cua-driver"
    Push-Location $driver
    try {
        cargo build --locked --release -p cua-driver --bin cua-driver --target-dir $target
        if ($LASTEXITCODE) { throw "Cua Driver build failed" }
    } finally {
        Pop-Location
    }
    Copy-Item "$target\release\cua-driver.exe" $dest -Force
    Copy-Item "$tmp\LICENSE.md" "$dest\LICENSE" -Force
    Copy-Item "$driver\THIRD_PARTY_NOTICES.md" $dest -Force
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
