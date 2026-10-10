<#
.SYNOPSIS
    Rebuilds, stages, and restarts only the Yivacy algorithm backend
    (artifacts\yivacy-engine.exe).

.DESCRIPTION
    This is the hot development loop for algorithm work. The TSF bridge and the
    candidate window are not touched: the bridge reconnects to the new process on
    its own and re-attaches document contexts on the next key.

    The built binary is copied into artifacts\, the single runtime location for
    the product. A running engine locks its own executable, so the previous
    instance is stopped before the copy.

.EXAMPLE
    .\tools\dev\engine.ps1
    .\tools\dev\engine.ps1 -Pack build\base.yvp -Foreground
#>
[CmdletBinding()]
param(
    [string]$Pack,
    [string]$Address = "127.0.0.1:27990",
    [switch]$Stop,
    [switch]$Foreground,
    [switch]$NoBuild
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $root
$artifacts = Join-Path $root "artifacts"
$exe = Join-Path $artifacts "yivacy-engine.exe"

function Stop-EngineProcesses {
    $running = Get-Process yivacy-engine -ErrorAction SilentlyContinue
    if ($running) {
        $running | Stop-Process -Force
        $running | ForEach-Object { Write-Output "stopped yivacy-engine (pid $($_.Id))" }
        Start-Sleep -Milliseconds 200
    }
}

if ($Stop) {
    Stop-EngineProcesses
    Write-Output "engine stopped; the TSF bridge now passes keys to the host until an engine is running again"
    exit 0
}

Stop-EngineProcesses

if (-not $NoBuild) {
    cargo build --offline -p yivacy-engine
    if ($LASTEXITCODE -ne 0) { throw "cargo build -p yivacy-engine failed" }
}

$built = Join-Path $root "target\debug\yivacy-engine.exe"
if (-not (Test-Path $built)) { throw "engine binary not found: $built" }
New-Item -ItemType Directory -Force $artifacts | Out-Null
Copy-Item $built $exe -Force
$staged = Get-Item $exe
Write-Output ("staged {0} (debug, {1:N1} MB, {2})" -f $staged.FullName, ($staged.Length / 1MB), $staged.LastWriteTime)

$engineArgs = @("--address", $Address, "--log", (Join-Path $root "build\engine.log"))
if ($Pack) {
    $engineArgs += @("--pack", (Resolve-Path $Pack).Path)
}

if ($Foreground) {
    Write-Output "running $exe $($engineArgs -join ' ')"
    & $exe @engineArgs
    exit $LASTEXITCODE
}

$process = Start-Process -FilePath $exe -ArgumentList $engineArgs -PassThru -WindowStyle Hidden
Write-Output "engine started (pid $($process.Id)) on HTTP $Address"
Write-Output "changed part: algorithm backend only - ctfmon, the TSF DLL and the candidate window keep running"
Write-Output "note: artifacts\manifest.json still describes the last packaged build"
