[CmdletBinding()]
param(
    [switch]$PurgeData,
    [switch]$NoPause
)

$ErrorActionPreference = "Stop"
$dataRoot = Join-Path $env:LOCALAPPDATA "YivacyIME"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-Elevated)) {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ('"{0}"' -f $PSCommandPath), "-NoPause")
    if ($PurgeData) { $arguments += "-PurgeData" }
    try {
        $process = Start-Process -FilePath $powershell -Verb RunAs -ArgumentList $arguments `
            -WorkingDirectory $PSScriptRoot -WindowStyle Hidden -PassThru -Wait
    } catch [System.ComponentModel.Win32Exception] {
        if ($_.Exception.NativeErrorCode -eq 1223) {
            Write-Output "administrator permission was declined; uninstallation was cancelled"
            exit 1223
        }
        throw
    }
    $exitCode = $process.ExitCode
    if ($null -eq $exitCode) { throw "elevated uninstallation did not report an exit code" }
    if ($exitCode -ne 0) {
        Write-Output "elevated TSF uninstallation failed (exit $exitCode)"
        exit $exitCode
    }
    Write-Output "Yivacy IME uninstalled"
    if (-not $NoPause -and -not [Console]::IsInputRedirected) {
        Write-Output "press any key to exit"
        $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
    }
    exit 0
}

foreach ($name in @("yivacy-server", "yivacy-ui")) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 400

$registered = $null
if (Test-Path $clsidKey) {
    $registered = (Get-ItemProperty $clsidKey -ErrorAction SilentlyContinue).'(default)'
}
$roots = @()
if ($registered -and (Test-Path $registered)) { $roots += Split-Path $registered -Parent }
$roots += $PSScriptRoot
$roots = $roots | Where-Object { $_ } | Select-Object -Unique

$cli = $null
foreach ($root in $roots) {
    $candidate = Join-Path $root "yivacy.exe"
    if (Test-Path $candidate) { $cli = $candidate; break }
}
if ($cli) {
    & $cli tsf unregister
    if ($LASTEXITCODE -ne 0) {
        Write-Output "TSF unregister failed (exit $LASTEXITCODE)"
        exit $LASTEXITCODE
    }
} else {
    Write-Output "yivacy.exe was not found; TSF unregistration requires the packaged CLI"
    exit 2
}

Get-Process -Name ctfmon -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
Start-Process (Join-Path $env:WINDIR "System32\ctfmon.exe") -WindowStyle Hidden

if ($PurgeData -and (Test-Path $dataRoot)) {
    Remove-Item -LiteralPath $dataRoot -Recurse -Force
    Write-Output "removed user data: $dataRoot"
} else {
    Write-Output "user data preserved: $dataRoot"
}
Write-Output "Yivacy IME uninstalled; restart any host applications that were using the input method."
if (-not $NoPause -and -not [Console]::IsInputRedirected) {
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
}
exit 0
