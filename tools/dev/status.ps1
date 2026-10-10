<#
.SYNOPSIS
    Reports which build of each Yivacy part is currently live.

.DESCRIPTION
    Answers the question this split exists for: after restarting one part, which
    process is running which build? It reports the contents of artifacts\ (the
    single runtime location), the packaged manifest, the running processes, the
    registered bridge DLL, and the local HTTP endpoints.

.EXAMPLE
    .\tools\dev\status.ps1
#>
[CmdletBinding()]
param(
    [string]$Address = "127.0.0.1:27990"
)

$ErrorActionPreference = "Continue"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $root
$artifacts = Join-Path $root "artifacts"

function Write-StagedFile {
    param([string]$Label, [string]$Name, [Nullable[datetime]]$ManifestTime)
    $path = Join-Path $artifacts $Name
    if (Test-Path $path) {
        $item = Get-Item $path
        $note = ""
        if ($ManifestTime -and $item.LastWriteTime -gt $ManifestTime) {
            $note = "  (staged by a dev loop after the last package)"
        }
        Write-Output ("{0,-9} {1}  {2:N0} bytes  {3}{4}" -f $Label, $Name, $item.Length, $item.LastWriteTime, $note)
    } else {
        Write-Output ("{0,-9} {1}  (missing)" -f $Label, $Name)
    }
}

Write-Output "== artifacts =="
$manifestPath = Join-Path $artifacts "manifest.json"
$manifest = $null
$manifestTime = $null
if (Test-Path $manifestPath) {
    try {
        $manifest = Get-Content $manifestPath -Raw | ConvertFrom-Json
        $manifestTime = (Get-Item $manifestPath).LastWriteTime
        Write-Output ("packaged {0}, profile {1}, git {2}{3}, built {4}" -f `
            $manifest.product, $manifest.profile, $manifest.git_head, `
            $(if ($manifest.git_dirty) { " (dirty)" } else { "" }), `
            ([datetimeoffset]::FromUnixTimeMilliseconds([int64]$manifest.built_ms).LocalDateTime))
        if ($manifest.protocols) {
            Write-Output ("protocols candidate {0}, settings {1}, engine {2}" -f `
                $manifest.protocols.candidate, $manifest.protocols.settings, $manifest.protocols.engine)
        }
    } catch {
        Write-Output "manifest.json could not be parsed: $($_.Exception.Message)"
    }
} else {
    Write-Output "no manifest.json yet - run cargo xtask package to build the full product"
}

Write-StagedFile "engine" "yivacy-engine.exe" $manifestTime
Write-StagedFile "bridge" "yivacy_tsf.dll" $manifestTime
Write-StagedFile "window" "yivacy-candidate-ui.exe" $manifestTime
Write-StagedFile "cli" "yivacy.exe" $manifestTime

Write-Output ""
Write-Output "== processes =="
$engine = Get-Process yivacy-engine -ErrorAction SilentlyContinue
if ($engine) {
    foreach ($process in $engine) {
        Write-Output ("engine    pid {0}, started {1}, {2}" -f $process.Id, $process.StartTime, $process.Path)
    }
} else {
    Write-Output "engine    not running (the TSF bridge passes keys to the host)"
}

$ctfmon = Get-Process ctfmon -ErrorAction SilentlyContinue
Write-Output ("ctfmon    {0}" -f $(if ($ctfmon) { "pid $($ctfmon[0].Id), started $($ctfmon[0].StartTime)" } else { "not running" }))

$clsid = "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
$registeredKey = "HKCU:\Software\Classes\CLSID\$clsid\InprocServer32"
if (Test-Path $registeredKey) {
    $registered = (Get-ItemProperty $registeredKey).'(default)'
    $inArtifacts = $registered -eq (Join-Path $artifacts "yivacy_tsf.dll")
    Write-Output ("bridge    registered {0}{1}" -f $registered, $(if ($inArtifacts) { "" } else { "  (not the staged artifacts copy)" }))
} else {
    Write-Output "bridge    not registered"
}

$ui = Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue
if ($ui) {
    Write-Output ("window    pid {0}, started {1}, {2}" -f $ui[0].Id, $ui[0].StartTime, $ui[0].Path)
} else {
    Write-Output "window    not running (typing and committing still work)"
}

Write-Output ""
Write-Output "== local endpoints =="
$endpoints = @("127.0.0.1:27990", "127.0.0.1:27991")
foreach ($endpoint in $endpoints) {
    $hostName, $port = $endpoint.Split(':')
    $open = $false
    try {
        $client = [System.Net.Sockets.TcpClient]::new()
        $open = $client.ConnectAsync($hostName, [int]$port).Wait(200)
        $client.Close()
    } catch { }
    Write-Output ("http      {0}  {1}" -f $endpoint, $(if ($open) { "listening" } else { "closed" }))
}

Write-Output ""
Write-Output "== backend status (HTTP $Address) =="
$cli = Join-Path $artifacts "yivacy.exe"
if (-not (Test-Path $cli)) { $cli = Join-Path $root "target\debug\yivacy.exe" }
if (Test-Path $cli) {
    & $cli engine status
    if ($LASTEXITCODE -ne 0) { Write-Output "engine is not reachable on HTTP $Address" }
} else {
    Write-Output "yivacy.exe not built yet (cargo build -p yivacy-cli or cargo xtask package)"
}
