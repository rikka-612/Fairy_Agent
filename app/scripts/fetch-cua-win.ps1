# Fetch pinned Cua Driver 0.73.7 for Windows x86_64 into app/src-tauri/cua-win/.
param([string]$ArchivePath = "")
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$version = "0.73.7"
$zipName = "cua-driver-rs-$version-windows-x86_64.zip"
$expectedZipSha = "d8a984cfad3207abab60fdf80e14b9aeefb81f7676d6f71941611efa264abf7c"
$expectedExeSha = "343d6e7667e2851e3c914c43bbdc9589220c9369e686665595c49f868e185042"
$dest = Join-Path (Split-Path -Parent $PSScriptRoot) "src-tauri\cua-win"
$exeDest = Join-Path $dest "cua-driver.exe"

if (-not $ArchivePath -and (Test-Path $exeDest) -and (Test-Path (Join-Path $dest "LICENSE")) -and (Test-Path (Join-Path $dest "THIRD_PARTY_NOTICES.md"))) {
    $actual = (Get-FileHash $exeDest -Algorithm SHA256).Hash.ToLower()
    if ($actual -eq $expectedExeSha) {
        exit 0
    }
}

$tmp = Join-Path $env:TEMP ("cua-win-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $zipFile = Join-Path $tmp $zipName
    if ($ArchivePath) {
        Copy-Item $ArchivePath $zipFile -Force
    } else {
        $url = "https://github.com/trycua/cua/releases/download/cua-driver-rs-v$version/$zipName"
        Invoke-WebRequest -Uri $url -OutFile $zipFile -TimeoutSec 180
    }
    $zipHash = (Get-FileHash $zipFile -Algorithm SHA256).Hash.ToLower()
    if ($zipHash -ne $expectedZipSha) {
        throw "Archive SHA256 mismatch: expected $expectedZipSha, got $zipHash"
    }
    $ext = Join-Path $tmp "ext"
    Expand-Archive -Path $zipFile -DestinationPath $ext -Force
    $inner = Get-ChildItem $ext -Directory | Select-Object -First 1
    if (-not $inner) { $inner = Get-Item $ext }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    foreach ($fn in @("cua-driver.exe", "LICENSE", "THIRD_PARTY_NOTICES.md")) {
        Copy-Item (Join-Path $inner.FullName $fn) (Join-Path $dest $fn) -Force
    }
    $exeHash = (Get-FileHash $exeDest -Algorithm SHA256).Hash.ToLower()
    if ($exeHash -ne $expectedExeSha) {
        throw "Executable SHA256 mismatch: expected $expectedExeSha, got $exeHash"
    }
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
