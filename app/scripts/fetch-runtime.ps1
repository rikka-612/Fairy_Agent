# Fetch the official Codex CLI Windows x64 runtime (`@openai/codex-win32-x64`) into
# src-tauri/runtime/win-x64/, from where `pnpm tauri build` bundles it into the installer.
#
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-runtime.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-runtime.ps1 -Version 0.174.0
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-runtime.ps1 -Source D:\codex-latest\node_modules\@openai\codex-win32-x64
param(
    [string]$Version = "latest",
    [string]$Source = ""
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Write-Output "fetch-runtime (codex)"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root "src-tauri\runtime\win-x64"
$exe = Join-Path $dest "bin\codex.exe"
if ((Test-Path $exe) -and -not $Source) {
    Write-Output "codex runtime already present: $exe"
    exit 0
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("codex-runtime-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $pkgRoot = $Source
    if (-not $pkgRoot) {
        $meta = Invoke-RestMethod "https://registry.npmjs.org/@openai/codex/$Version"
        $platVer = $meta.optionalDependencies.'@openai/codex-win32-x64'
        if (-not $platVer) { throw "no @openai/codex-win32-x64 dependency found for @openai/codex@$Version" }
        $platMeta = Invoke-RestMethod "https://registry.npmjs.org/@openai/codex-win32-x64/$platVer"
        $tarUrl = $platMeta.dist.tarball
        if (-not $tarUrl) { throw "no tarball URL for @openai/codex-win32-x64@$platVer" }
        $tgz = Join-Path $tmp "codex-win32-x64.tgz"
        Write-Output "downloading $tarUrl"
        Invoke-WebRequest $tarUrl -OutFile $tgz
        $extract = Join-Path $tmp "x"
        New-Item -ItemType Directory -Force -Path $extract | Out-Null
        tar -xzf $tgz -C $extract
        $pkgRoot = Join-Path $extract "package"
    }

    $vendor = Join-Path $pkgRoot "vendor\x86_64-pc-windows-msvc"
    if (-not (Test-Path (Join-Path $vendor "bin\codex.exe"))) {
        throw "bin\codex.exe not found under $vendor"
    }

    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    Copy-Item -Recurse (Join-Path $vendor "*") $dest
    # Fairy ships its own voice pipeline; drop Codex's GStreamer voice bundle (~19 MB).
    $voiceDir = Join-Path $dest "codex-resources\voice"
    if (Test-Path $voiceDir) { Remove-Item -Recurse -Force $voiceDir }
    foreach ($doc in @("LICENSE", "NOTICE", "README.md")) {
        $srcDoc = Join-Path $pkgRoot $doc
        if (Test-Path $srcDoc) { Copy-Item $srcDoc (Join-Path $dest $doc) -Force }
    }
    Get-ChildItem -Recurse $dest | Where-Object { -not $_.PSIsContainer } |
        ForEach-Object { Write-Output ("{0,12}  {1}" -f $_.Length, $_.FullName.Substring($dest.Length + 1)) }
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
