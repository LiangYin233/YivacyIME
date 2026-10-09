<#
.SYNOPSIS
    Registers, installs, and runs the packaged Yivacy IME from this folder.

.DESCRIPTION
    `cargo xtask package` writes this script into the artifacts folder together
    with the four binaries, so it always matches the build that sits next to it.

    Default action: make sure the staged bridge DLL is the registered one, then
    activate the Yivacy profile in the interactive user session. Registration
    writes HKCU and calls the TSF profile and category APIs, so it needs an
    elevated PowerShell; activation runs at the same integrity level as ctfmon.

    The TSF bridge starts the engine and candidate window when Windows activates
    the profile. The installer only registers the profile and does not own their
    runtime lifetime.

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

.EXAMPLE
    .\install.ps1
    .\install.ps1 -Install
    .\install.ps1 -Unregister
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Unregister,
    [string]$TaskName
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

function Relaunch-Elevated {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = @(
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        ('"{0}"' -f $PSCommandPath)
    )
    if ($Install) { $arguments += "-Install" }
    if ($Unregister) { $arguments += "-Unregister" }
    Start-Process -FilePath $powershell -Verb RunAs -ArgumentList $arguments -WorkingDirectory $PSScriptRoot | Out-Null
}

if (-not $TaskName -and -not (Test-Elevated)) {
    Write-Output "requesting administrator permission..."
    Relaunch-Elevated
    exit 0
}

function Get-RegisteredDll {
    if (Test-Path $clsidKey) { return (Get-ItemProperty $clsidKey).'(default)' }
    return $null
}

function Remove-SetupTask {
    if ($TaskName) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
    }
}

function Start-InteractiveSetup {
    $taskName = "YivacyIME-Setup-$PID"
    $taskScript = if ($Install) { Join-Path $root "install.ps1" } else { $PSCommandPath }
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$taskScript`" -TaskName `"$taskName`""
    $principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
    $action = New-ScheduledTaskAction -Execute $powershell -Argument $arguments -WorkingDirectory $root
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    $task = New-ScheduledTask -Action $action -Principal $principal -Settings $settings
    Register-ScheduledTask -TaskName $taskName -InputObject $task -Force | Out-Null
    Start-ScheduledTask -TaskName $taskName
    Write-Output "registered the profile; continuing in the interactive user session"
}

$root = $source
if ($Install) { $root = Join-Path $env:LOCALAPPDATA "YivacyIME\bin" }

$cli = Join-Path $root $cliName
if (-not (Test-Path $cli)) { $cli = Join-Path $source $cliName }
$dll = Join-Path $root $dllName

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

foreach ($name in @($engineName, $dllName, $windowName, $cliName)) {
    if (-not (Test-Path (Join-Path $source $name))) {
        Write-Output "$name is missing from $source; run cargo xtask package to build the product"
        exit 2
    }
}

if ($Install) {
    New-Item -ItemType Directory -Force $root | Out-Null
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
    & $cli tsf unregister | Out-Null
    & $cli tsf register $dll
    if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf register failed (exit $LASTEXITCODE)"; exit 4 }
    Write-Output "registered $dll"
} else {
    Write-Output "profile already registered for this copy: $dll"
}

if ((Test-Elevated) -and -not $TaskName) {
    Start-InteractiveSetup
    exit 0
}

& $cli tsf activate
if ($LASTEXITCODE -ne 0) {
    Remove-SetupTask
    Write-Output "yivacy tsf activate failed (exit $LASTEXITCODE)"
    exit 4
}
Write-Output "activated the Yivacy Pinyin profile"
Write-Output "the TSF bridge will start the engine and candidate window when the profile is loaded"
Remove-SetupTask

exit 0
