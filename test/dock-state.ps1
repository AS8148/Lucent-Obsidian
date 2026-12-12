# Lucent Obsidian -- which of the app's top-level windows are on screen (dock visibility checks).
#
#   powershell -ExecutionPolicy Bypass -File test\dock-state.ps1
#
# Prints, for the main lucent-obsidian process, every top-level window with its rectangle and whether it is
# visible, then a one-line verdict: the dock is up when a wide window sits along a screen edge.
$ErrorActionPreference = 'Stop'
Add-Type -Namespace W -Name E -MemberDefinition @'
public delegate bool EnumProc(IntPtr h, IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
'@
$main = Get-CimInstance Win32_Process -Filter "Name='lucent-obsidian.exe'" | Where-Object { $_.CommandLine -notmatch '--lucent-' } | Select-Object -First 1
if (-not $main) { throw 'lucent-obsidian is not running' }
$pid0 = [uint32]$main.ProcessId
$found = New-Object System.Collections.ArrayList
$cb = [W.E+EnumProc]{
  param($h, $l)
  $p = [uint32]0
  [W.E]::GetWindowThreadProcessId($h, [ref]$p) | Out-Null
  if ($p -eq $pid0) {
    $r = New-Object W.E+RECT
    [W.E]::GetWindowRect($h, [ref]$r) | Out-Null
    $w = $r.R - $r.L; $hh = $r.B - $r.T
    if ($w -gt 100 -and $hh -gt 20) {
      [void]$found.Add([pscustomobject]@{ Handle = $h; Visible = [W.E]::IsWindowVisible($h); L = $r.L; T = $r.T; W = $w; H = $hh; Ex = [W.E]::GetWindowLong($h, -20) })
    }
  }
  return $true
}
[void][W.E]::EnumWindows($cb, [IntPtr]::Zero)
Add-Type -AssemblyName System.Windows.Forms
$screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
Write-Output ("screen: {0}x{1}" -f $screen.Width, $screen.Height)
$found | Sort-Object T | Format-Table -AutoSize | Out-String -Width 160 | Write-Output
$dock = $found | Where-Object { $_.W -ge 200 -and $_.H -ge 20 -and $_.H -le 400 -and ($_.T + $_.H -ge $screen.Height - 12 -or $_.T -le 12) }
if ($dock) {
  foreach ($d in $dock) { Write-Output ("DOCK handle={0} visible={1} rect={2},{3} {4}x{5} ex=0x{6:X}" -f $d.Handle, $d.Visible, $d.L, $d.T, $d.W, $d.H, $d.Ex) }
} else { Write-Output 'DOCK not found among the app windows' }
