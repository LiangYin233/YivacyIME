$ErrorActionPreference = "Stop"
Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue | Stop-Process -Force
$env:YIVACY_TSF_DEBUG_FILE = "G:\Others\YivacyIME\build\windows-ui-preview.log"
$exe = Join-Path $PSScriptRoot "src-tauri\target\debug\yivacy-candidate-ui.exe"
if (-not (Test-Path $exe)) { throw "Candidate UI binary not found: $exe" }
& $exe --preview

