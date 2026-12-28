param([string]$SourcePath = "")
node "$PSScriptRoot\build-cua.mjs" $SourcePath
exit $LASTEXITCODE
