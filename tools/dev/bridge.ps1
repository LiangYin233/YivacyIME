<#
.SYNOPSIS
    Rebuilds the Windows TSF bridge and stages it as artifacts\yivacy_tsf.dll.

.DESCRIPTION
    The bridge is the only part that needs a TSF host restart: Windows keeps the
    DLL mapped in ctfmon.exe and in every host application that hosts the text
    service, so the staged file cannot be replaced while those processes run.

    artifacts\ is the single runtime location, so the registered profile always
    points at artifacts\yivacy_tsf.dll and never at a cargo target directory.

    Host applications that host TSF in-process (Notepad, Word, browsers, ...)
    must be restarted before they pick up the new build; signing out and back in
    reloads everything.

.EXAMPLE
    .\tools\dev\bridge.ps1
    .\tools\dev\bridge.ps1 -Register -Activate -AlsoClose notepad
#>
[CmdletBinding()]
param(
    [switch]$Register,
    [switch]$Activate,
    [switch]$NoBuild,
    [string[]]$AlsoClose = @()
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $root
$artifacts = Join-Path $root "artifacts"
$dll = Join-Path $artifacts "yivacy_tsf.dll"

$clsid = "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
$registeredKey = "HKCU:\Software\Classes\CLSID\$clsid\InprocServer32"
$registered = $null
if (Test-Path $registeredKey) {
    $registered = (Get-ItemProperty $registeredKey).'(default)'
}

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Write-DllHolders {
    Write-Output "the DLL is still mapped in these processes:"
    Get-Process | ForEach-Object {
        $process = $_
        try {
            $module = $process.Modules | Where-Object { $_.ModuleName -eq "yivacy_tsf.dll" }
            if ($module) { Write-Output ("  {0} (pid {1})" -f $process.ProcessName, $process.Id) }
        } catch { }
    }
}

if (-not $NoBuild) {
    cargo build --offline --locked -p yivacy-tsf
    if ($LASTEXITCODE -ne 0) { throw "cargo build -p yivacy-tsf failed" }
}
$built = Join-Path $root "target\debug\yivacy_tsf.dll"
if (-not (Test-Path $built)) { throw "bridge DLL not found: $built" }

# The staged copy is what hosts map, so it has to be released first.
$hosts = @("ctfmon") + $AlsoClose
foreach ($name in $hosts) {
    $running = Get-Process $name -ErrorAction SilentlyContinue
    if ($running) {
        try {
            $running | Stop-Process -Force -ErrorAction Stop
            Write-Output "stopped $name (pid $($running[0].Id)) to release the DLL"
        } catch {
            Write-Output "could not stop $name ($($_.Exception.Message)); continuing - staging reports a clear error if it still holds the DLL"
        }
    }
}
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force $artifacts | Out-Null
try {
    Copy-Item $built $dll -Force -ErrorAction Stop
} catch {
    Write-DllHolders
    throw "could not stage ${dll}: close the listed hosts, or sign out and back in, then retry"
}
$staged = Get-Item $dll
Write-Output ("staged {0} (debug, {1:N0} bytes, {2})" -f $staged.FullName, $staged.Length, $staged.LastWriteTime)

if ($registered -and ($registered -ne $dll)) {
    Write-Output "the profile currently points at: $registered"
    if (-not $Register) {
        Write-Output "run with -Register from an elevated PowerShell to point it at $dll"
    }
}

if ($Register) {
    if (-not (Test-Elevated)) {
        throw "registration needs an elevated PowerShell (TSF profile and category APIs)"
    }
    & cargo run --offline --quiet --package yivacy-cli -- tsf register $dll
    if ($LASTEXITCODE -ne 0) { throw "yivacy tsf register failed" }
}

if ($Activate) {
    & cargo run --offline --quiet --package yivacy-cli -- tsf activate
    if ($LASTEXITCODE -ne 0) { throw "yivacy tsf activate failed" }
}

Write-Output "ctfmon restarts on demand. Host applications must be restarted (or sign out and back in) before they load this build."
Write-Output "changed part: TSF bridge only - the engine process and the candidate window keep running"
Write-Output "note: artifacts\manifest.json still describes the last packaged build"
