# Lucent Obsidian -- the dock's visibility rule (Settings › « Hide over maximized windows »).
#
#   powershell -ExecutionPolicy Bypass -File test\dock-behavior.ps1
#
# Opens Paint, focuses it normal then maximized then normal again, and prints after each step whether the
# dock window is on screen. Expected: up, down, up.
$ErrorActionPreference = 'Stop'
Add-Type -Namespace W -Name E -MemberDefinition @'
public delegate bool EnumProc(IntPtr h, IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
'@
$main = Get-CimInstance Win32_Process -Filter "Name='lucent-obsidian.exe'" | Where-Object { $_.CommandLine -notmatch '--lucent-' } | Select-Object -First 1
if (-not $main) { throw 'lucent-obsidian is not running' }
Add-Type -AssemblyName System.Windows.Forms
$script:screenH = [System.Windows.Forms.SystemInformation]::VirtualScreen.Height
$pid0 = [uint32]$main.ProcessId
function DockVisible {
  $script:state = 'no dock window'
  $cb = [W.E+EnumProc]{
    param($h, $l)
    $p = [uint32]0
    [W.E]::GetWindowThreadProcessId($h, [ref]$p) | Out-Null
    if ($p -ne $script:pid0) { return $true }
    $r = New-Object W.E+RECT
    [W.E]::GetWindowRect($h, [ref]$r) | Out-Null
    $w = $r.R - $r.L; $hh = $r.B - $r.T
    if ($w -ge 1000 -and $hh -ge 100 -and $hh -le 400 -and ($r.B -ge ($script:screenH - 60))) {
      $script:state = if ([W.E]::IsWindowVisible($h)) { 'VISIBLE' } else { 'HIDDEN' }
    }
    return $true
  }
  [void][W.E]::EnumWindows($cb, [IntPtr]::Zero)
  return $script:state
}
$p = Get-Process mspaint -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { $p = Start-Process mspaint.exe -PassThru; Start-Sleep -Seconds 2 }
$h = [IntPtr]::Zero
for ($i = 0; $i -lt 30; $i++) { $q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue; if ($q -and $q.MainWindowHandle -ne 0) { $h = $q.MainWindowHandle; break }; Start-Sleep -Milliseconds 200 }
if ($h -eq [IntPtr]::Zero) { throw 'Paint window not found' }

Write-Output ('baseline (desktop/other): ' + (DockVisible))
# 1. A normal window in front: the bar stays.
[W.E]::ShowWindow($h, 9) | Out-Null
[W.E]::SetWindowPos($h, [IntPtr]::Zero, 400, 260, 1200, 800, 0x0040) | Out-Null
[W.E]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 1200
Write-Output ('normal window in front: ' + (DockVisible))
# 2. The same window maximized: the bar leaves.
[W.E]::ShowWindow($h, 3) | Out-Null
[W.E]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 1400
Write-Output ('maximized window in front: ' + (DockVisible))
# 3. Restored: the bar is back.
[W.E]::ShowWindow($h, 9) | Out-Null
[W.E]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 1400
Write-Output ('restored window in front: ' + (DockVisible))
