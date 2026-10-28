[CmdletBinding(DefaultParameterSetName = "Install")]
[Diagnostics.CodeAnalysis.SuppressMessageAttribute("PSUseShouldProcessForStateChangingFunctions", "", Justification = "These private helpers execute the install operation selected by the script caller.")]
param(
    [Parameter(ParameterSetName = "Unregister")]
    [switch]$Unregister,
    [Parameter(ParameterSetName = "Activate")]
    [switch]$ActivateOnly,
    [Parameter(ParameterSetName = "Register")]
    [switch]$RegisterOnly,
    [switch]$NoPause
)

$ErrorActionPreference = "Stop"
$source = $PSScriptRoot
$cliName = "yivacy.exe"
$serverName = "yivacy-server.exe"
$dllName = "yivacy_tsf.dll"
$windowName = "yivacy-ui.exe"
$dictionaryName = "yivacyime.yvp"
$dictionaryLicensesName = "LICENSES"
$logoIconName = "assets\logo.ico"
$zhIconName = "assets\yivacy-zh.ico"
$enIconName = "assets\yivacy-en.ico"
$emojiTableName = "assets\extensions\emoji.json"
$extensionLicensesName = "assets\extensions\LICENSES"
$uninstallName = "uninstall.ps1"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"
$packageFiles = @($serverName, $dllName, $windowName, $cliName, $dictionaryName, $dictionaryLicensesName, $logoIconName, $zhIconName, $enIconName, $emojiTableName, $extensionLicensesName, $uninstallName)

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Start-ElevatedSetup {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ('"{0}"' -f $PSCommandPath))
    $arguments += if ($Unregister) { "-Unregister" } else { "-RegisterOnly" }
    $arguments += "-NoPause"
    try {
        $process = Start-Process -FilePath $powershell -Verb RunAs -ArgumentList $arguments `
            -WorkingDirectory $PSScriptRoot -WindowStyle Hidden -PassThru -Wait
        return $process.ExitCode
    } catch [System.ComponentModel.Win32Exception] {
        if ($_.Exception.NativeErrorCode -eq 1223) {
            return 1223
        }
        throw
    }
}

if ($ActivateOnly -and (Test-Elevated)) {
    Write-Output "TSF activation must run from a non-elevated process"
    exit 4
}

if (-not $ActivateOnly -and -not (Test-Elevated)) {
    Write-Output "requesting administrator permission..."
    $setupExitCode = Start-ElevatedSetup
    if ($null -eq $setupExitCode) { throw "elevated setup did not report an exit code" }
    if ($setupExitCode -ne 0) {
        Write-Output "elevated TSF setup failed or was cancelled (exit $setupExitCode)"
        exit $setupExitCode
    }
    if ($Unregister -or $RegisterOnly) { exit 0 }
    $ActivateOnly = [switch]::new($true)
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
    $sessionId = (Get-Process -Id $PID).SessionId
    return Test-Path ("\\.\pipe\{0}.session-{1}" -f $Name, $sessionId)
}

function Write-RuntimeDiagnostic {
    $serverReady = Test-NamedPipe "YivacyIme.Engine"
    $candidateReady = Test-NamedPipe "YivacyIme.Ui"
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

function Start-InteractiveActivation {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -ActivateOnly"
    if ($NoPause) { $arguments += " -NoPause" }
    $shell = New-Object -ComObject Shell.Application
    $desktopHwnd = 0
    # Use the desktop's Shell object so Explorer launches with the interactive user's token.
    $desktop = $shell.Windows().FindWindowSW(0, $null, 8, [ref]$desktopHwnd, 1)
    if (-not $desktop) { throw "Windows Explorer desktop is unavailable for TSF activation" }
    $desktop.Document.Application.ShellExecute($powershell, $arguments, $source, "open", 1)
}

$registered = Get-RegisteredDll

if ($Unregister) {
    $unregisterRoot = if ($registered -and (Test-Path $registered)) { Split-Path $registered -Parent } else { $source }
    $cli = Join-Path $unregisterRoot $cliName
    if (-not (Test-Path $cli)) { $cli = Join-Path $source $cliName }
    if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
        Write-Output "$cliName was not found; TSF unregistration requires the packaged CLI"
        exit 2
    } else {
        & $cli tsf unregister
        if ($LASTEXITCODE -ne 0) {
            Write-Output "yivacy tsf unregister failed (exit $LASTEXITCODE)"
            exit $LASTEXITCODE
        }
    }
    Write-Output "Yivacy profile and product-owned registry keys removed; user data was not touched"
    exit 0
}

$runtimeRoot = $source

$cli = Join-Path $runtimeRoot $cliName
$dll = Join-Path $runtimeRoot $dllName
foreach ($name in $packageFiles) {
    if (-not (Test-Path (Join-Path $runtimeRoot $name))) {
        Write-Output "$name is missing from $runtimeRoot"
        exit 2
    }
}
if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
    Write-Output "$cliName is missing from $runtimeRoot"
    exit 2
}

if (-not $ActivateOnly) {
    $registered = Get-RegisteredDll
    if ($registered -and ($registered -ne $dll)) {
        Write-Output "the profile currently points at: $registered"
    }

    Stop-ProductRuntime
    & $cli tsf unregister
    if ($LASTEXITCODE -ne 0) {
        Write-Output "yivacy tsf unregister failed (exit $LASTEXITCODE)"
        exit $LASTEXITCODE
    }
    & $cli tsf register $dll
    if ($LASTEXITCODE -ne 0) {
        Write-Output "yivacy tsf register failed (exit $LASTEXITCODE)"
        exit $LASTEXITCODE
    }
    Write-Output "registered $dll (profile and TSF categories refreshed)"
}

$registeredAfter = Get-RegisteredDll
if (-not [string]::Equals($registeredAfter, $dll, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Output "TSF registration did not point at the runtime DLL for this user"
    Write-Output "expected: $dll"
    Write-Output "actual:   $registeredAfter"
    exit 4
}
if ($RegisterOnly) { exit 0 }

if (Test-Elevated) {
    Stop-ProductRuntime
    Start-InteractiveActivation
    Write-Output "started TSF activation in the interactive desktop"
    exit 0
}

Stop-ProductRuntime
Restart-TsfHost
& $cli tsf activate
if ($LASTEXITCODE -ne 0) {
    Write-Output "yivacy tsf activate failed (exit $LASTEXITCODE)"
    exit $LASTEXITCODE
}
Write-RuntimeDiagnostic
Write-Output "activated Yivacy Pinyin from $runtimeRoot"
Write-Output "the TSF bridge will start the server and candidate window from this directory"
if (-not $NoPause -and -not [Console]::IsInputRedirected) {
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
}
exit 0
