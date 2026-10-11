<#
.SYNOPSIS
    Installs or updates the packaged Yivacy IME.

.DESCRIPTION
    The installer registers the TSF bridge and activates it in the interactive
    user session. The TSF bridge owns the runtime lifetime and starts the engine
    and candidate window when the profile is loaded.

    Installations use a content-addressed version directory under
    %LOCALAPPDATA%\YivacyIME\bin\versions. This allows an update while an older
    TSF DLL is still loaded by ctfmon or an application. The new profile points
    at the new directory, ctfmon is restarted, and old runtime processes are
    stopped before activation.

.PARAMETER Install
    Copy this package into %LOCALAPPDATA%\YivacyIME\bin and register the new
    version. Running the script without -Install registers the package in place.

.PARAMETER Unregister
    Unregister the Yivacy profile and remove Yivacy-owned registry entries.

.EXAMPLE
    .\install.ps1 -Install
    .\install.ps1 -Unregister
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Unregister,
    [string]$TaskName,
    [string]$RuntimePath
)

$ErrorActionPreference = "Stop"
$source = $PSScriptRoot
$installedRoot = Join-Path $env:LOCALAPPDATA "YivacyIME\bin"
$root = if ($Install) { $installedRoot } else { $source }
$cliName = "yivacy.exe"
$engineName = "yivacy-engine.exe"
$dllName = "yivacy_tsf.dll"
$windowName = "yivacy-ui.exe"
$logoIconName = "logo.ico"
$zhIconName = "yivacy-zh.ico"
$enIconName = "yivacy-en.ico"
$uninstallName = "uninstall.ps1"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Relaunch-Elevated {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ('"{0}"' -f $PSCommandPath))
    if ($Install) { $arguments += "-Install" }
    if ($Unregister) { $arguments += "-Unregister" }
    if ($RuntimePath) { $arguments += @("-RuntimePath", ('"{0}"' -f $RuntimePath)) }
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

function Stop-ProductRuntime {
    foreach ($name in @("yivacy-engine", "yivacy-ui")) {
        Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 300
}

function Test-LocalEndpoint {
    param([string]$Address)
    $hostName, $port = $Address.Split(':')
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $client.ConnectAsync($hostName, [int]$port).Wait(250)
        return $client.Connected
    } catch {
        return $false
    } finally {
        $client.Dispose()
    }
}

function Write-RuntimeDiagnostics {
    $engineReady = Test-LocalEndpoint "127.0.0.1:27990"
    $candidateReady = Test-LocalEndpoint "127.0.0.1:27991"
    $controlReady = Test-LocalEndpoint "127.0.0.1:27992"
    $engine = Get-Process -Name "yivacy-engine" -ErrorAction SilentlyContinue
    $window = Get-Process -Name "yivacy-ui" -ErrorAction SilentlyContinue
    Write-Output ("runtime engine={0} (process={1}), ui={2} (process={3}), control={4}" -f `
        $(if ($engineReady) { "listening" } else { "closed" }),
        $(if ($engine) { "running" } else { "missing" }),
        $(if ($candidateReady) { "listening" } else { "closed" }),
        $(if ($window) { "running" } else { "missing" }),
        $(if ($controlReady) { "listening" } else { "closed" }))
    if (-not $engineReady -or -not $candidateReady) {
        Write-Output "TSF activated, but one or more runtime endpoints did not start; inspect %TEMP%\yivacy-engine.log and %TEMP%\yivacy-ui.log"
    }
}

function Restart-TsfHost {
    Get-Process -Name "ctfmon" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Start-Process (Join-Path $env:WINDIR "System32\ctfmon.exe") -WindowStyle Hidden
    Start-Sleep -Milliseconds 700
}

function Remove-SetupTask {
    if ($TaskName) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
    }
}

function Start-InteractiveSetup {
    param([string]$VersionPath)
    $taskName = "YivacyIME-Setup-$PID"
    $taskScript = Join-Path $installedRoot "install.ps1"
    if (-not (Test-Path $taskScript)) { $taskScript = $PSCommandPath }
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$taskScript`" -RuntimePath `"$VersionPath`" -TaskName `"$taskName`""
    $principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
    $action = New-ScheduledTaskAction -Execute $powershell -Argument $arguments -WorkingDirectory $installedRoot
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    $task = New-ScheduledTask -Action $action -Principal $principal -Settings $settings
    Register-ScheduledTask -TaskName $taskName -InputObject $task -Force | Out-Null
    Start-ScheduledTask -TaskName $taskName
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        Start-Sleep -Milliseconds 250
        $info = Get-ScheduledTaskInfo -TaskName $taskName -ErrorAction SilentlyContinue
        if ($info -and $info.LastRunTime -gt [datetime]::Now.AddSeconds(-15) -and $info.State -eq "Ready") {
            Write-Output ("interactive setup task completed (exit {0})" -f $info.LastTaskResult)
            return $info.LastTaskResult -eq 0
        }
    }
    Write-Output "interactive setup task did not report completion; inspect Task Scheduler"
    return $false
}

$registered = Get-RegisteredDll

if ($Unregister) {
    $unregisterRoot = if ($registered -and (Test-Path $registered)) { Split-Path $registered -Parent } else { $root }
    $cli = Join-Path $unregisterRoot $cliName
    if (-not (Test-Path $cli)) { $cli = Join-Path $root $cliName }
    & $cli tsf unregister
    if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf unregister reported a failure (exit $LASTEXITCODE)" }
    Write-Output "Yivacy profile and product-owned registry keys removed; user data was not touched"
    exit 0
}

if ($Install) {
    foreach ($name in @($engineName, $dllName, $windowName, $cliName, $logoIconName, $zhIconName, $enIconName, $uninstallName)) {
        if (-not (Test-Path (Join-Path $source $name))) {
            Write-Output "$name is missing from $source; run cargo xtask package to build the product"
            exit 2
        }
    }
    $hash = (Get-FileHash (Join-Path $source $dllName) -Algorithm SHA256).Hash.ToLowerInvariant()
    $runtimeRoot = Join-Path $installedRoot (Join-Path "versions" $hash)
    New-Item -ItemType Directory -Force $runtimeRoot | Out-Null
    foreach ($name in @($engineName, $dllName, $windowName, $cliName, $logoIconName, $zhIconName, $enIconName, $uninstallName)) {
        Copy-Item (Join-Path $source $name) (Join-Path $runtimeRoot $name) -Force
    }
    New-Item -ItemType Directory -Force $installedRoot | Out-Null
    Copy-Item $PSCommandPath (Join-Path $installedRoot "install.ps1") -Force
    Write-Output "installed package version $hash"
} elseif ($RuntimePath) {
    $runtimeRoot = $RuntimePath
} else {
    # A package invoked directly must register the files beside this script. Reusing
    # the previously registered directory makes upgrades fail when artifact names
    # or contents change between versions.
    $runtimeRoot = $source
}

$cli = Join-Path $runtimeRoot $cliName
$dll = Join-Path $runtimeRoot $dllName
foreach ($name in @($engineName, $dllName, $windowName, $cliName, $logoIconName, $zhIconName, $enIconName, $uninstallName)) {
    if (-not (Test-Path (Join-Path $runtimeRoot $name))) {
        Write-Output "$name is missing from $runtimeRoot"
        exit 2
    }
}

if ($registered -ne $dll) {
    Write-Output "the profile currently points at: $registered"
}

Stop-ProductRuntime
& $cli tsf unregister | Out-Null
& $cli tsf register $dll
if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf register failed (exit $LASTEXITCODE)"; exit 4 }
Write-Output "registered $dll (profile and TSF categories refreshed)"

if ((Test-Elevated) -and -not $TaskName) {
    Stop-ProductRuntime
    if (-not (Start-InteractiveSetup -VersionPath $runtimeRoot)) {
        exit 4
    }
    exit 0
}

Stop-ProductRuntime
Restart-TsfHost
& $cli tsf activate
if ($LASTEXITCODE -ne 0) {
    Remove-SetupTask
    Write-Output "yivacy tsf activate failed (exit $LASTEXITCODE)"
    exit 4
}
Write-RuntimeDiagnostics
Write-Output "activated Yivacy Pinyin version $(Split-Path $runtimeRoot -Leaf)"
Write-Output "the TSF bridge will start the engine and candidate window from this version"
Remove-SetupTask
exit 0
