[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Unregister,
    [string]$TaskName
)

$ErrorActionPreference = "Stop"
$source = $PSScriptRoot
$installedRoot = Join-Path $env:LOCALAPPDATA "YivacyIME\bin"
$cliName = "yivacy.exe"
$serverName = "yivacy-server.exe"
$dllName = "yivacy_tsf.dll"
$windowName = "yivacy-ui.exe"
$logoIconName = "assets\logo.ico"
$zhIconName = "assets\yivacy-zh.ico"
$enIconName = "assets\yivacy-en.ico"
$uninstallName = "uninstall.ps1"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"
$packageFiles = @($serverName, $dllName, $windowName, $cliName, $logoIconName, $zhIconName, $enIconName, $uninstallName)
$installScriptName = "install.ps1"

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
    try {
        Start-Process -FilePath $powershell -Verb RunAs -ArgumentList $arguments -WorkingDirectory $PSScriptRoot | Out-Null
        return $true
    } catch [System.ComponentModel.Win32Exception] {
        if ($_.Exception.NativeErrorCode -eq 1223) {
            Write-Output "administrator permission was declined; installation was cancelled"
            return $false
        }
        throw
    }
}

if (-not $TaskName -and -not (Test-Elevated)) {
    Write-Output "requesting administrator permission..."
    if (-not (Relaunch-Elevated)) { exit 0 }
    exit 0
}

function Get-RegisteredDll {
    if (Test-Path $clsidKey) { return (Get-ItemProperty $clsidKey).'(default)' }
    return $null
}

function Stop-ProductRuntime {
    foreach ($name in @("yivacy-server", "yivacy-ui")) {
        Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 300
}

function Test-NamedPipe {
    param([string]$Name)
    return Test-Path ("\\.\pipe\{0}" -f $Name)
}

function Write-RuntimeDiagnostics {
    $serverReady = Test-NamedPipe "YivacyIme.Engine.v1"
    $candidateReady = Test-NamedPipe "YivacyIme.Ui.v1"
    $server = Get-Process -Name "yivacy-server" -ErrorAction SilentlyContinue
    $window = Get-Process -Name "yivacy-ui" -ErrorAction SilentlyContinue
    Write-Output ("runtime server={0} (process={1}), ui={2} (process={3})" -f `
        $(if ($serverReady) { "listening" } else { "closed" }),
        $(if ($server) { "running" } else { "missing" }),
        $(if ($candidateReady) { "listening" } else { "closed" }),
        $(if ($window) { "running" } else { "missing" }))
    if (-not $serverReady -or -not $candidateReady) {
        Write-Output "TSF activated, but one or more Named Pipe endpoints did not start; inspect the YivacyIME logs directory"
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

function Install-PackageFiles {
    param([string]$Destination, [string]$ScriptPath)
    New-Item -ItemType Directory -Force $Destination | Out-Null
    foreach ($name in $packageFiles) {
        $target = Join-Path $Destination $name
        $targetParent = Split-Path $target -Parent
        New-Item -ItemType Directory -Force $targetParent | Out-Null
        if (Test-Path -LiteralPath $target) {
            $retired = "$target.retired"
            Remove-Item -LiteralPath $retired -Force -ErrorAction SilentlyContinue
            Rename-Item -LiteralPath $target -NewName (Split-Path $retired -Leaf) -ErrorAction SilentlyContinue
        }
        Copy-Item -LiteralPath (Join-Path $source $name) -Destination $target -Force
    }
    $installedScript = Join-Path $Destination $installScriptName
    if (-not ($ScriptPath -eq $installedScript)) {
        Copy-Item -LiteralPath $ScriptPath -Destination $installedScript -Force
    }
}

function Remove-RetiredFiles {
    Get-ChildItem -LiteralPath $installedRoot -Filter "*.retired" -File -Recurse -ErrorAction SilentlyContinue |
        Remove-Item -Force -ErrorAction SilentlyContinue
}

function Remove-LegacyVersionDirectories {
    $legacyRoot = Join-Path $installedRoot "versions"
    if (-not (Test-Path -LiteralPath $legacyRoot)) { return }
    Remove-Item -LiteralPath $legacyRoot -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $legacyRoot) {
        Write-Output "the retired version folders are still held by a running host: $legacyRoot"
    } else {
        Write-Output "removed the retired version folders: $legacyRoot"
    }
}

function Start-InteractiveSetup {
    $taskName = "YivacyIME-Setup-$PID"
    $taskScript = Join-Path $installedRoot $installScriptName
    if (-not (Test-Path $taskScript)) { $taskScript = $PSCommandPath }
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$taskScript`" -TaskName `"$taskName`""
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
    $unregisterRoot = if ($registered -and (Test-Path $registered)) { Split-Path $registered -Parent } else { $source }
    $cli = Join-Path $unregisterRoot $cliName
    if (-not (Test-Path $cli)) { $cli = Join-Path $source $cliName }
    if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
        Write-Output "$cliName was not found; removing the owned COM registration directly"
        Remove-Item -LiteralPath $clsidKey -Recurse -Force -ErrorAction SilentlyContinue
    } else {
        & $cli tsf unregister
        if ($LASTEXITCODE -ne 0) { Write-Output "yivacy tsf unregister reported a failure (exit $LASTEXITCODE)" }
    }
    Write-Output "Yivacy profile and product-owned registry keys removed; user data was not touched"
    exit 0
}

if ($Install) {
    foreach ($name in $packageFiles) {
        if (-not (Test-Path (Join-Path $source $name))) {
            Write-Output "$name is missing from $source; run cargo xtask package to build the product"
            Remove-SetupTask
            exit 2
        }
    }
    $sourcePath = [IO.Path]::GetFullPath($source).TrimEnd('\\')
    $destinationPath = [IO.Path]::GetFullPath($installedRoot).TrimEnd('\\')
    if (-not [string]::Equals($sourcePath, $destinationPath, [StringComparison]::OrdinalIgnoreCase)) {
        Install-PackageFiles -Destination $installedRoot -ScriptPath $PSCommandPath
    } else {
        Write-Output "source is already the installed runtime; skipping package copy"
    }
    $runtimeRoot = $installedRoot
    Write-Output "installed the package into $runtimeRoot"
} else {
    $runtimeRoot = $source
}

$cli = Join-Path $runtimeRoot $cliName
$dll = Join-Path $runtimeRoot $dllName
foreach ($name in $packageFiles) {
    if (-not (Test-Path (Join-Path $runtimeRoot $name))) {
        Write-Output "$name is missing from $runtimeRoot"
        Remove-SetupTask
        exit 2
    }
}
if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
    Write-Output "$cliName is missing from $runtimeRoot"
    Remove-SetupTask
    exit 2
}

$registered = Get-RegisteredDll
if ($registered -and ($registered -ne $dll)) {
    Write-Output "the profile currently points at: $registered"
}

Stop-ProductRuntime
$unregisterOutput = & $cli tsf unregister 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Output ($unregisterOutput -join [Environment]::NewLine)
    Write-Output "yivacy tsf unregister reported a failure (exit $LASTEXITCODE)"
}
$registerOutput = & $cli tsf register $dll 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Output ($registerOutput -join [Environment]::NewLine)
    Remove-SetupTask
    Write-Output "yivacy tsf register failed (exit $LASTEXITCODE)"
    exit 4
}
$registeredAfter = Get-RegisteredDll
if (-not [string]::Equals($registeredAfter, $dll, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Output "TSF registration did not point at the installed DLL"
    Write-Output "expected: $dll"
    Write-Output "actual:   $registeredAfter"
    Remove-SetupTask
    exit 4
}
Write-Output ($registerOutput -join [Environment]::NewLine)
Write-Output "registered $dll (profile and TSF categories refreshed)"

if ((Test-Elevated) -and -not $TaskName) {
    Stop-ProductRuntime
    if (-not (Start-InteractiveSetup)) {
        Remove-SetupTask
        exit 4
    }
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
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
if ($runtimeRoot -eq $installedRoot) {
    Remove-RetiredFiles
    Remove-LegacyVersionDirectories
}
Write-Output "activated Yivacy Pinyin from $runtimeRoot"
Write-Output "the TSF bridge will start the server and candidate window from this directory"
Remove-SetupTask
if (-not $TaskName) {
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
}
exit 0
