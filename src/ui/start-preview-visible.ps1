$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
Set-Location $root

$ready = $false
try {
  $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
  $ready = $response.StatusCode -eq 200
} catch { }
if (-not $ready) {
  $npm = (Get-Command npm.cmd -ErrorAction Stop).Source
  Start-Process -WindowStyle Hidden -FilePath $npm -ArgumentList 'run','dev' -WorkingDirectory $root
  for ($i = 0; $i -lt 60; $i++) {
    Start-Sleep -Milliseconds 250
    try {
      $response = Invoke-WebRequest -UseBasicParsing http://127.0.0.1:1420/ -TimeoutSec 1
      if ($response.StatusCode -eq 200) { $ready = $true; break }
    } catch { }
  }
}
if (-not $ready) { throw 'Vite candidate frontend did not start on http://127.0.0.1:1420/' }

$src = @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class PreviewWindowGuard {
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr p);
  [DllImport("user32.dll")] static extern int GetWindowText(IntPtr h, StringBuilder b, int n);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
  delegate bool EnumProc(IntPtr h, IntPtr p);
  public static bool Ensure() {
    bool found = false;
    EnumWindows((h,p) => {
      var b = new StringBuilder(128); GetWindowText(h,b,b.Capacity);
      if (b.ToString() == "Yivacy Candidates") {
        ShowWindow(h, 5);
        SetWindowPos(h, new IntPtr(-1), 100, 100, 480, 180, 0);
        SetForegroundWindow(h);
        found = true;
        return false;
      }
      return true;
    }, IntPtr.Zero);
    return found;
  }
}
'@
Add-Type -TypeDefinition $src -Language CSharp
$exe = Join-Path $root 'src-tauri\target\debug\yivacy-candidate-ui.exe'
Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Process -WindowStyle Hidden -FilePath $exe -ArgumentList '--preview' -WorkingDirectory (Split-Path -Parent $exe)
for (;;) {
  if (-not [PreviewWindowGuard]::Ensure()) {
    $process = Get-Process yivacy-candidate-ui -ErrorAction SilentlyContinue
    if (-not $process) { break }
  }
  Start-Sleep -Milliseconds 500
}
