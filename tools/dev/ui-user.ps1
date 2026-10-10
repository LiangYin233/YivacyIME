<#
.SYNOPSIS
    Limited-integrity launcher for the candidate window.

.DESCRIPTION
    Used by ui.ps1 when the caller is elevated: the TSF host runs at medium
    integrity, so the candidate window must run there too for the candidate HTTP
    endpoint to be reachable. Not intended to be run directly.
#>
$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$env:YIVACY_TSF_DEBUG_FILE = Join-Path $root "build\candidate-ui.log"
$exe = Join-Path $root "artifacts\yivacy-candidate-ui.exe"
if (-not (Test-Path $exe)) { throw "candidate window binary not found: $exe; run .\tools\dev\ui.ps1 -Build first" }
& $exe @args
