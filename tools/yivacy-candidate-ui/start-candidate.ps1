$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
Set-Location $root

# The debug Tauri binary loads its page from Vite at port 1420.
$ready = $false
try {
    $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
    $ready = $response.StatusCode -eq 200
} catch { }
if (-not $ready) {
    $npm = (Get-Command npm.cmd -ErrorAction Stop).Source
    Start-Process -WindowStyle Hidden -FilePath $npm -ArgumentList "run", "dev" -WorkingDirectory $root
    for ($i = 0; $i -lt 50; $i++) {
        Start-Sleep -Milliseconds 200
        try {
            $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
            if ($response.StatusCode -eq 200) { $ready = $true; break }
        } catch { }
    }
}
if (-not $ready) { throw "Vite candidate frontend did not start on http://127.0.0.1:1420/" }

$exe = Join-Path $root "src-tauri\target\debug\yivacy-candidate-ui.exe"
if (-not (Test-Path $exe)) { throw "Candidate UI binary not found: $exe" }
Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue | Stop-Process -Force
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $task = "YivacyCandidateUI-$($identity.User.Value.Replace('\','-'))"
    $wrapper = Join-Path $root "start-candidate-user.ps1"
    $action = New-ScheduledTaskAction -Execute "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$wrapper`"" -WorkingDirectory $root
    $limited = New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName $task -Action $action -Principal $limited -Force | Out-Null
    Start-ScheduledTask -TaskName $task
} else {
    Start-Process -WindowStyle Hidden -FilePath $exe -WorkingDirectory (Split-Path -Parent $exe)
}
Write-Output "Yivacy candidate UI started with Vite at http://127.0.0.1:1420/"
