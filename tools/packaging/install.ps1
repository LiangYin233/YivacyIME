<#
.SYNOPSIS
    Registers, installs, and runs the packaged Yivacy IME from this folder.

.DESCRIPTION
    `cargo xtask package` writes this script into the artifacts folder together
    with the four binaries, so it always matches the build that sits next to it.

    Default action: make sure the staged bridge DLL is the registered one, then
    start the backend and the candidate window. Registration writes HKCU and
    calls the TSF profile and category APIs, so it needs an elevated PowerShell;
    starting the parts does not.

    After the DLL changes, applications that already loaded the old copy
    (ctfmon, Notepad, Word, browsers) must be restarted - or sign out and back in
    - before they use the new build.

.PARAMETER Install
    Copy the four files to %LOCALAPPDATA%\YivacyIME\bin and register that copy.
    The registered path then stops depending on this build folder, and a later
    `cargo xtask package` can overwrite the build folder while the product runs.

.PARAMETER Unregister
    Unregister the TSF profile and remove the product-owned HKCU keys. User
    dictionaries and learning data are never touched.

.PARAMETER Stop
    Stop the backend process and the candidate window.

.PARAMETER NoStart
    Register only; do not start the backend or the window.

.PARAMETER Foreground
    Run the backend in this console instead of hidden, so its log stays visible.

.EXAMPLE
    .\install.ps1
    .\install.ps1 -Install
    .\install.ps1 -Stop
    .\install.ps1 -Unregister
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Unregister,
    [switch]$Stop,
    [switch]$NoStart,
    [switch]$Foreground
)

$ErrorActionPreference = "Stop"

$source = $PSScriptRoot
$cliName = "yivacy.exe"
$engineName = "yivacy-engine.exe"
$dllName = "yivacy_tsf.dll"
$windowName = "yivacy-candidate-ui.exe"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-RegisteredDll {
    if (Test-Path $clsidKey) { return (Get-ItemProperty $clsidKey).'(default)' }
    return $null
}

function Stop-Part {
    foreach ($name in @("yivacy-engine", "yivacy-candidate-ui")) {
        $process = Get-Process $name -ErrorAction SilentlyContinue
        if ($process) {
            $process | Stop-Process -Force
            Write-Output "stopped $name (pid $($process[0].Id))"
        }
    }
    Start-Sleep -Milliseconds 200
}

$root = $source
if ($Install) { $root = Join-Path $env:LOCALAPPDATA "YivacyIME\bin" }

$cli = Join-Path $root $cliName
if (-not (Test-Path $cli)) { $cli = Join-Path $source $cliName }
$dll = Join-Path $root $dllName
$engine = Join-Path $root $engineName
$window = Join-Path $root $windowName

if ($Unregister) {
    if (-not (Test-Elevated)) {
        Write-Output "unregistering needs an elevated PowerShell (TSF profile and category APIs)"
        exit 3
    }
    & $cli tsf unregister
    if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf unregister reported a failure (exit $LASTEXITCODE)" }
    Write-Output "Yivacy profile and product-owned registry keys removed; user data was not touched"
    exit 0
}

if ($Stop) {
    Stop-Part
    Write-Output "backend and candidate window stopped; keys now pass to the host application"
    exit 0
}

foreach ($name in @($engineName, $dllName, $windowName, $cliName)) {
    if (-not (Test-Path (Join-Path $source $name))) {
        Write-Output "$name is missing from $source; run cargo xtask package to build the product"
        exit 2
    }
}

if ($Install) {
    New-Item -ItemType Directory -Force $root | Out-Null
    Stop-Part
    foreach ($name in @($engineName, $dllName, $windowName, $cliName)) {
        Copy-Item (Join-Path $source $name) (Join-Path $root $name) -Force
    }
    # Keep the installed folder self-contained: the same switches work from there.
    $ownScript = Join-Path $source "install.ps1"
    if (Test-Path $ownScript) { Copy-Item $ownScript (Join-Path $root "install.ps1") -Force }
    Write-Output "installed the packaged files to $root"
}

$registered = Get-RegisteredDll
if ($registered -ne $dll) {
    if (-not (Test-Elevated)) {
        Write-Output "the Yivacy profile is not registered for this copy yet:"
        Write-Output ("  registered: {0}" -f $(if ($registered) { $registered } else { "<none>" }))
        Write-Output ("  this build: {0}" -f $dll)
        Write-Output "open PowerShell as administrator and run:"
        Write-Output ("  & '{0}'{1}" -f $PSCommandPath, $(if ($Install) { " -Install" } else { "" }))
        exit 3
    }
    Stop-Part
    & $cli tsf unregister | Out-Null
    & $cli tsf register $dll
    if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf register failed (exit $LASTEXITCODE)"; exit 4 }
    & $cli tsf activate
    if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf activate failed (exit $LASTEXITCODE)"; exit 4 }
    Write-Output "registered $dll and activated the Yivacy Pinyin profile"
    Write-Output "restart ctfmon and every application that already loaded the old DLL, or sign out and back in"
} else {
    Write-Output "profile already registered for this copy: $dll"
}

if ($NoStart) { exit 0 }

Stop-Part
$log = Join-Path $env:TEMP "yivacy-engine.log"
if ($Foreground) {
    Write-Output "running $engine --log $log (Ctrl+C stops the backend)"
    & $engine --log $log
    exit $LASTEXITCODE
}

$backend = Start-Process -FilePath $engine -ArgumentList @("--log", $log) -PassThru -WindowStyle Hidden
Write-Output "backend started (pid $($backend.Id)), log $log"
$candidate = Start-Process -FilePath $window -WorkingDirectory $root -PassThru -WindowStyle Hidden
Write-Output "candidate window started (pid $($candidate.Id))"

Start-Sleep -Milliseconds 600
$status = & $cli engine status 2>$null
if ($LASTEXITCODE -eq 0) {
    try {
        $parsed = $status | ConvertFrom-Json
        Write-Output ("backend answering: build {0}, profile {1}, sessions {2}" -f $parsed.engine_build, $parsed.profile_id, $parsed.session_count)
    } catch {
        Write-Output "backend answered, but its status could not be read"
    }
} else {
    Write-Output "backend is not answering yet; check $log"
}
