$ErrorActionPreference = "Stop"
$env:YIVACY_TSF_DEBUG_FILE = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) "build\windows-ui-live.log"
$exe = Join-Path $PSScriptRoot "src-tauri\target\debug\yivacy-candidate-ui.exe"
if (-not (Test-Path $exe)) { throw "Candidate UI binary not found: $exe" }
& $exe
