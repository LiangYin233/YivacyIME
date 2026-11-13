<#
.SYNOPSIS
    Rebuilds, stages, and restarts only the Yivacy engine server
    (artifacts\yivacy-server.exe).

.DESCRIPTION
    This is the hot development loop for algorithm work. The input-method
    engine is the library `yivacy-engine`; this script rebuilds it together
    with the thin `yivacy-server` process that serves it over the engine
    channel, then restarts that process. The TSF bridge and the candidate window
    are not touched: the bridge reconnects to the new process on its own and
    attaches a fresh active session on the next key.

    The built binary is copied into artifacts\, the single runtime location for
    the product. A running server locks its own executable, so the previous
    instance is stopped before the copy.

.EXAMPLE
    .\tools\dev\server.ps1
    .\tools\dev\server.ps1 -Dictionary build\base.bin -Foreground
#>
[CmdletBinding()]
param(
    [string]$Dictionary,
    [switch]$Stop,
    [switch]$Foreground,
    [switch]$NoBuild
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $root
$engineRoot = Join-Path $root "packages\engine"
$engineManifest = Join-Path $engineRoot "Cargo.toml"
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
    cargo build --manifest-path $engineManifest --locked --offline -p yivacy-server
    if ($LASTEXITCODE -ne 0) { throw "cargo build for yivacy-server failed" }
}

$built = Join-Path $engineRoot "target\debug\yivacy-server.exe"
if (-not (Test-Path $built)) { throw "server binary not found: $built" }
New-Item -ItemType Directory -Force $artifacts | Out-Null
Copy-Item $built $exe -Force
$staged = Get-Item $exe
Write-Output ("staged {0} (debug, {1:N1} MB, {2})" -f $staged.FullName, ($staged.Length / 1MB), $staged.LastWriteTime)

$serverArgs = @("--log", (Join-Path $root "build\server.log"))
if ($Dictionary) {
    $serverArgs += @("--dictionary", (Resolve-Path $Dictionary).Path)
}

if ($Foreground) {
    Write-Output "running $exe $($serverArgs -join ' ')"
    & $exe @serverArgs
    exit $LASTEXITCODE
}

$process = Start-Process -FilePath $exe -ArgumentList $serverArgs -PassThru -WindowStyle Hidden
Write-Output "server started (pid $($process.Id)) on the engine Named Pipe"
Write-Output "changed part: engine server and algorithm library only - ctfmon, the TSF DLL and the candidate window keep running"
Write-Output "note: artifacts\manifest.json still describes the last packaged build"
