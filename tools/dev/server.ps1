<#
.SYNOPSIS
    Rebuilds, stages, and restarts only the Yivacy engine server
    (artifacts\yivacy-server.exe).

.DESCRIPTION
    This is the hot development loop for algorithm work. The input-method
    algorithm is the library `yivacy-core`; this script rebuilds it together
    with the thin `yivacy-server` process that serves it over the engine
    channel, then restarts that process. The TSF bridge and the candidate window
    are not touched: the bridge reconnects to the new process on its own and
    re-attaches document contexts on the next key.

    The built binary is copied into artifacts\, the single runtime location for
    the product. A running server locks its own executable, so the previous
    instance is stopped before the copy.

.EXAMPLE
    .\tools\dev\server.ps1
    .\tools\dev\server.ps1 -Pack build\base.yvp -Foreground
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
$exe = Join-Path $artifacts "yivacy-server.exe"

function Stop-ServerProcesses {
    $running = Get-Process yivacy-server -ErrorAction SilentlyContinue
    if ($running) {
        $running | Stop-Process -Force
        $running | ForEach-Object { Write-Output "stopped yivacy-server (pid $($_.Id))" }
        Start-Sleep -Milliseconds 200
    }
}

if ($Stop) {
    Stop-ServerProcesses
    Write-Output "server stopped; the TSF bridge now passes keys to the host until a server is running again"
    exit 0
}

Stop-ServerProcesses

if (-not $NoBuild) {
    cargo build --offline -p yivacy-server
    if ($LASTEXITCODE -ne 0) { throw "cargo build -p yivacy-server failed" }
}

$built = Join-Path $root "target\debug\yivacy-server.exe"
if (-not (Test-Path $built)) { throw "server binary not found: $built" }
New-Item -ItemType Directory -Force $artifacts | Out-Null
Copy-Item $built $exe -Force
$staged = Get-Item $exe
Write-Output ("staged {0} (debug, {1:N1} MB, {2})" -f $staged.FullName, ($staged.Length / 1MB), $staged.LastWriteTime)

$serverArgs = @("--address", $Address, "--log", (Join-Path $root "build\server.log"))
if ($Pack) {
    $serverArgs += @("--pack", (Resolve-Path $Pack).Path)
}

if ($Foreground) {
    Write-Output "running $exe $($serverArgs -join ' ')"
    & $exe @serverArgs
    exit $LASTEXITCODE
}

$process = Start-Process -FilePath $exe -ArgumentList $serverArgs -PassThru -WindowStyle Hidden
Write-Output "server started (pid $($process.Id)) on HTTP $Address"
Write-Output "changed part: engine server and algorithm library only - ctfmon, the TSF DLL and the candidate window keep running"
Write-Output "note: artifacts\manifest.json still describes the last packaged build"
