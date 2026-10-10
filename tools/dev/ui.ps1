<#
.SYNOPSIS
    Rebuilds, stages, and restarts only the Yivacy candidate window (src\ui\,
    Tauri/WebView2) as artifacts\yivacy-candidate-ui.exe.

.DESCRIPTION
    TypeScript, CSS and HTML changes are picked up by the Vite dev server without
    any restart. This script is for the Rust side of the window or for a clean
    reload, and it never touches ctfmon or the engine process.

    This stages a development build: it loads its page from Vite on
    http://127.0.0.1:1420/. `cargo xtask package` stages the production window
    instead, which embeds the page and needs no dev server.

    When the caller is elevated, the window is started through a limited
    interactive scheduled task so it runs at the same integrity level as the TSF
    host, which is required for the candidate HTTP endpoint to be reachable.

.EXAMPLE
    .\tools\dev\ui.ps1
    .\tools\dev\ui.ps1 -Preview -Build
#>
[CmdletBinding()]
param(
    [switch]$Preview,
    [switch]$Build
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$uiRoot = Join-Path $root "src\ui"
$artifacts = Join-Path $root "artifacts"
$exe = Join-Path $artifacts "yivacy-candidate-ui.exe"

if ($Build) {
    Push-Location (Join-Path $uiRoot "src-tauri")
    try {
        cargo build --offline
        if ($LASTEXITCODE -ne 0) { throw "cargo build for the candidate window failed" }
    } finally {
        Pop-Location
    }
}
$built = Join-Path $uiRoot "src-tauri\target\debug\yivacy-candidate-ui.exe"
if (-not (Test-Path $built)) { throw "candidate window binary not found: $built (pass -Build)" }

# The debug Tauri binary loads its page from the Vite dev server.
$ready = $false
try {
    $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
    $ready = $response.StatusCode -eq 200
} catch { }
if (-not $ready) {
    $npm = (Get-Command npm.cmd -ErrorAction Stop).Source
    Start-Process -WindowStyle Hidden -FilePath $npm -ArgumentList "run", "dev" -WorkingDirectory $uiRoot
    for ($i = 0; $i -lt 50; $i++) {
        Start-Sleep -Milliseconds 200
        try {
            $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
            if ($response.StatusCode -eq 200) { $ready = $true; break }
        } catch { }
    }
}
if (-not $ready) { throw "Vite candidate frontend did not start on http://127.0.0.1:1420/" }

Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force $artifacts | Out-Null
Copy-Item $built $exe -Force
$staged = Get-Item $exe
Write-Output ("staged {0} (debug, Vite-backed, {1:N0} bytes, {2})" -f $staged.FullName, $staged.Length, $staged.LastWriteTime)

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$elevated = (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
$arguments = @()
if ($Preview) { $arguments += "--preview" }

if ($elevated) {
    $task = "YivacyCandidateUI-$($identity.User.Value.Replace('\','-'))"
    $wrapper = Join-Path $PSScriptRoot "ui-user.ps1"
    $action = New-ScheduledTaskAction -Execute "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" `
        -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$wrapper`"" `
        -WorkingDirectory $uiRoot
    $limited = New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName $task -Action $action -Principal $limited -Force | Out-Null
    Start-ScheduledTask -TaskName $task
    Write-Output "candidate window started through limited task $task"
} else {
    $argumentLine = $arguments -join " "
    if ($argumentLine) {
        Start-Process -WindowStyle Hidden -FilePath $exe -ArgumentList $argumentLine -WorkingDirectory $artifacts
    } else {
        Start-Process -WindowStyle Hidden -FilePath $exe -WorkingDirectory $artifacts
    }
    Write-Output "candidate window started (pid $(Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Id))"
}

Write-Output "changed part: candidate window only - ctfmon and the engine process keep running"
Write-Output "TypeScript/CSS changes apply through Vite HMR without any restart."
Write-Output "note: this is a development build; run cargo xtask package to stage the production window"
