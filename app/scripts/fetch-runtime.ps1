# Fetch the DeepSeek Harness SDK runtime (the agent behind Fairy's background tasks) into
# src-tauri/runtime/win-x64/, from where `pnpm tauri build` bundles it into the installer.
#
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-runtime.ps1            # from PyPI
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-runtime.ps1 -Wheel D:\dsh\runtime.whl
param(
    [string]$Version = "0.2.2rc2",
    [string]$Wheel = ""
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Write-Output "fetch-runtime"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root "src-tauri\runtime\win-x64"
$exe = Join-Path $dest "deepseek-harness-sdk-runtime-win-x64.exe"
if ((Test-Path $exe) -and -not $Wheel) {
    Write-Output "runtime already present: $exe"
    exit 0
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("dsh-runtime-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    if (-not $Wheel) {
        $meta = Invoke-RestMethod "https://pypi.org/pypi/deepseek-harness-runtime-bin/$Version/json"
        $file = $meta.urls | Where-Object { $_.filename -like "*win_amd64.whl" } | Select-Object -First 1
        if (-not $file) { throw "no win_amd64 wheel for version $Version" }
        $Wheel = Join-Path $tmp $file.filename
        Write-Output "downloading $($file.url)"
        Invoke-WebRequest $file.url -OutFile $Wheel
        $hash = (Get-FileHash $Wheel -Algorithm SHA256).Hash.ToLower()
        if ($hash -ne $file.digests.sha256) { throw "sha256 mismatch for $($file.filename)" }
    }
    $zip = Join-Path $tmp "wheel.zip"
    Copy-Item $Wheel $zip
    Expand-Archive $zip -DestinationPath (Join-Path $tmp "x") -Force
    $src = Join-Path $tmp "x\deepseek_harness_runtime\runtime"
    if (-not (Test-Path (Join-Path $src "deepseek-harness-sdk-runtime-win-x64.exe"))) { throw "runtime exe not found in the wheel" }
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    Copy-Item -Recurse (Join-Path $src "*") $dest
    # Its licenses travel with it.
    Get-ChildItem (Join-Path $tmp "x") -Recurse -Include LICENSE, THIRD_PARTY_NOTICES.md |
        ForEach-Object { Copy-Item $_.FullName (Join-Path $dest $_.Name) -Force }
    Get-ChildItem -Recurse $dest | Where-Object { -not $_.PSIsContainer } | ForEach-Object { Write-Output ("{0,12}  {1}" -f $_.Length, $_.FullName.Substring($dest.Length + 1)) }
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
