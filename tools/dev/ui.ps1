<#
.SYNOPSIS
    Rebuilds, stages, and restarts only the Yivacy candidate window (src\ui\,
    Tauri/WebView2) as artifacts\yivacy-ui.exe.

.DESCRIPTION
    TypeScript, CSS and HTML changes are picked up by the Vite dev server without
    any restart. This script is for the Rust side of the window or for a clean
    reload, and it never touches ctfmon or the server process.

    This stages an embedded development-profile build: it first builds the Vite page into
    src\ui\dist, then enables Tauri custom-protocol so the staged executable loads
    that page without a dev server. `cargo xtask package` stages the production
    release window the same way.

    When the caller is elevated, the window is started through a limited
    interactive scheduled task so it runs at the same integrity level as the TSF
    host, which is required for the candidate Named Pipe to be reachable.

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
$exe = Join-Path $artifacts "yivacy-ui.exe"

if ($Build) {
    Push-Location $uiRoot
    try {
        $npm = (Get-Command npm.cmd -ErrorAction Stop).Source
        & $npm run build
        if ($LASTEXITCODE -ne 0) { throw "Vite production build for the candidate window failed" }
    } finally {
        Pop-Location
    }
    Push-Location (Join-Path $uiRoot "src-tauri")
    try {
        cargo build --features custom-protocol --offline
        if ($LASTEXITCODE -ne 0) { throw "cargo build for the embedded candidate window failed" }
    } finally {
        Pop-Location
    }
}
$built = Join-Path $uiRoot "src-tauri\target\debug\yivacy-ui.exe"
if (-not (Test-Path $built)) { throw "candidate window binary not found: $built (pass -Build)" }

# The staged debug Tauri binary embeds the production frontend via custom-protocol.

Get-Process yivacy-ui -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force $artifacts | Out-Null
Copy-Item $built $exe -Force
$staged = Get-Item $exe
Write-Output ("staged {0} (debug, embedded frontend, {1:N0} bytes, {2})" -f $staged.FullName, $staged.Length, $staged.LastWriteTime)

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$elevated = (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
$arguments = @()
if ($Preview) { $arguments += "--preview" }

if ($elevated) {
    $task = "YivacyUI-$($identity.User.Value.Replace('\','-'))"
    $wrapper = Join-Path $PSScriptRoot "ui-user.ps1"
    $forwardedArguments = if ($arguments.Count) { " " + ($arguments -join " ") } else { "" }
    $wrapperArguments = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$wrapper`"$forwardedArguments"
    $action = New-ScheduledTaskAction -Execute "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" `
        -Argument $wrapperArguments `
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
    Write-Output "candidate window started (pid $(Get-Process yivacy-ui -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Id))"
}

Write-Output "changed part: candidate window only - ctfmon and the server process keep running"
Write-Output "TypeScript/CSS changes apply through Vite HMR without any restart."
Write-Output "note: this is a development build; run cargo xtask package to stage the production window"
