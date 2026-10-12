[CmdletBinding()]
param(
    [switch]$PurgeData,
    [switch]$TaskName
)

$ErrorActionPreference = "Stop"
$installedRoot = Join-Path $env:LOCALAPPDATA "YivacyIME\bin"
$dataRoot = Join-Path $env:LOCALAPPDATA "YivacyIME"
$clsidKey = "HKCU:\Software\Classes\CLSID\{81071AD1-BCF4-4EE4-A598-93CC8954DC01}\InprocServer32"

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-Elevated) -and -not $TaskName) {
    $powershell = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
    $arguments = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ('"{0}"' -f $PSCommandPath), "-TaskName")
    if ($PurgeData) { $arguments += "-PurgeData" }
    $process = Start-Process -FilePath $powershell -Verb RunAs -ArgumentList $arguments -WorkingDirectory $PSScriptRoot -PassThru -Wait
    $exitCode = $process.ExitCode
    if ($null -ne $exitCode -and $exitCode -ne 0) { exit $exitCode }
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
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
$roots += $installedRoot
$roots = $roots | Where-Object { $_ } | Select-Object -Unique

$cli = $null
foreach ($root in $roots) {
    $candidate = Join-Path $root "yivacy.exe"
    if (Test-Path $candidate) { $cli = $candidate; break }
}
if ($cli) {
    & $cli tsf unregister | Out-Host
    if ($LASTEXITCODE -ne 0) { Write-Warning "TSF unregister returned exit code $LASTEXITCODE" }
} else {
    Write-Warning "yivacy.exe was not found; removing the owned COM registration directly"
    Remove-Item -LiteralPath $clsidKey -Recurse -Force -ErrorAction SilentlyContinue
}

Get-Process -Name ctfmon -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
Start-Process (Join-Path $env:WINDIR "System32\ctfmon.exe") -WindowStyle Hidden

if (Test-Path $installedRoot) {
    Remove-Item -LiteralPath $installedRoot -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $installedRoot) {
        Write-Warning "installed runtime could not be removed completely: $installedRoot"
    } else {
        Write-Output "removed installed runtime: $installedRoot"
    }
}
if ($PurgeData -and (Test-Path $dataRoot)) {
    Remove-Item -LiteralPath $dataRoot -Recurse -Force
    Write-Output "removed user data: $dataRoot"
} else {
    Write-Output "user data preserved: $dataRoot"
}
Write-Output "Yivacy IME uninstalled; restart any host applications that were using the input method."
if (-not $TaskName) {
    Write-Output "press any key to exit"
    $null = $Host.UI.RawUI.ReadKey("NoEcho,IncludeKeyDown")
}
