# Lucent Obsidian -- genie animation measurement / dock behaviour check.
#
# Generated test helpers live here, under test/, per the project rule.
#
#   powershell -ExecutionPolicy Bypass -File test\genie-perf.ps1 -Mode measure
#   powershell -ExecutionPolicy Bypass -File test\genie-perf.ps1 -Mode measure -Latency 2 -Vsync 1
#   powershell -ExecutionPolicy Bypass -File test\genie-perf.ps1 -Mode summary
#
# -Mode measure  : restarts the app from the release build with LUCENT_PERF=1, opens Paint, clicks its
#                  title-bar minimize button (the low-level hook turns it into the genie) and prints the
#                  per-frame gaps / draw costs of the run, plus the GPU calls inside each frame.
# -Mode summary  : only re-reads the perf log of the last run.
param(
  [ValidateSet('measure','summary')][string]$Mode = 'measure',
  [int]$Latency = 1,
  [int]$Vsync = 0,
  [string]$AppArgs = '',
  # The release build to run: by default the one a `cargo build --release -p lucent-app` left behind
  # (`target\release`, or the `target-dir` of .cargo/config.toml).
  [string]$Exe = ''
)
$ErrorActionPreference = 'Stop'
if (-not $Exe) {
  $root = Split-Path $PSScriptRoot -Parent
  $candidates = @((Join-Path $root 'target\release\lucent-obsidian.exe'))
  $config = Join-Path $root '.cargo\config.toml'
  if (Test-Path $config) {
    $m = Select-String -Path $config -Pattern '^\s*target-dir\s*=\s*"([^"]+)"'
    if ($m) { $candidates += (Join-Path $m.Matches[0].Groups[1].Value 'release\lucent-obsidian.exe') }
  }
  $Exe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Exe -or -not (Test-Path $Exe)) { throw 'lucent-obsidian.exe not found: build it or pass -Exe <path>' }
$exe = $Exe
$log = Join-Path $env:APPDATA 'lucent-obsidian\perf.log'
Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
'@
function Click([int]$x, [int]$y) {
  [W.U]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 60
  [W.U]::mouse_event(0x02, 0, 0, 0, [IntPtr]::Zero)
  Start-Sleep -Milliseconds 40
  [W.U]::mouse_event(0x04, 0, 0, 0, [IntPtr]::Zero)
}
function Summary {
  $lines = @(Get-Content $log -ErrorAction SilentlyContinue)
  $start = 0
  for ($i = $lines.Count - 1; $i -ge 0; $i--) { if ($lines[$i] -match 'genie minimize') { $start = $i; break } }
  $run = @($lines[$start..([Math]::Max($start, $lines.Count - 1))] | Where-Object { $_ -match 'genie' })
  $run | Where-Object { $_ -notmatch 'genie frame ' } | ForEach-Object { Write-Host $_ }
  $gaps = @(); $gpu = @()
  foreach ($l in $run) {
    if ($l -match 'gap=([\d.]+)ms draw=([\d.]+)ms') { $gaps += [pscustomobject]@{ gap = [double]$Matches[1]; draw = [double]$Matches[2] } }
    if ($l -match 'acquire=([\d.]+)ms submit=([\d.]+)ms present=([\d.]+)ms') { $gpu += [pscustomobject]@{ acq = [double]$Matches[1]; sub = [double]$Matches[2]; pres = [double]$Matches[3] } }
  }
  if ($gaps.Count) {
    $s = $gaps | Measure-Object gap -Average -Maximum
    $d = $gaps | Measure-Object draw -Average -Maximum
    $slow = @($gaps | Where-Object { $_.gap -gt 20 }).Count
    Write-Host ("FRAMES={0} gap avg={1:N2} max={2:N1} ms | draw avg={3:N2} max={4:N1} ms | slow>20ms={5}" -f $gaps.Count, $s.Average, $s.Maximum, $d.Average, $d.Maximum, $slow)
  }
  if ($gpu.Count) {
    $ga = $gpu | Measure-Object acq -Average -Maximum; $gs = $gpu | Measure-Object sub -Average -Maximum; $gp = $gpu | Measure-Object pres -Average -Maximum
    Write-Host ("GPU calls avg acquire={0:N2} submit={1:N2} present={2:N2} ms ; max acquire={3:N1} submit={4:N1} present={5:N1} ms" -f $ga.Average, $gs.Average, $gp.Average, $ga.Maximum, $gs.Maximum, $gp.Maximum)
  }
}
function MinimizePaint {
  $p = Get-Process mspaint -ErrorAction SilentlyContinue | Select-Object -First 1
  if (-not $p) { $p = Start-Process mspaint.exe -PassThru; Start-Sleep -Seconds 2 }
  $h = [IntPtr]::Zero
  for ($i = 0; $i -lt 30; $i++) { $q = Get-Process -Id $p.Id -ErrorAction SilentlyContinue; if ($q -and $q.MainWindowHandle -ne 0) { $h = $q.MainWindowHandle; break }; Start-Sleep -Milliseconds 200 }
  if ($h -eq [IntPtr]::Zero) { throw 'Paint window not found' }
  [W.U]::ShowWindow($h, 9) | Out-Null
  [W.U]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Seconds 4
  $r = New-Object W.U+RECT; [W.U]::GetWindowRect($h, [ref]$r) | Out-Null
  $x = $r.R - 115; $y = $r.T + 16
  Write-Host "clicking minimize of Paint at $x,$y"
  Click $x $y
  Start-Sleep -Seconds 2
  Write-Host ("iconic: {0}" -f [W.U]::IsIconic($h))
}

if ($Mode -eq 'measure') {
  Get-Process lucent-obsidian -ErrorAction SilentlyContinue | Stop-Process -Force
  Start-Sleep -Seconds 2
  Remove-Item $log -Force -ErrorAction SilentlyContinue
  $env:LUCENT_PERF = '1'
  $env:LUCENT_GENIE_LATENCY = "$Latency"
  if ($Vsync -eq 1) { $env:LUCENT_GENIE_VSYNC = '1' } else { Remove-Item Env:LUCENT_GENIE_VSYNC -ErrorAction SilentlyContinue }
  if ($AppArgs) {
    Start-Process -FilePath $exe -ArgumentList @($AppArgs.Split(' ', [StringSplitOptions]::RemoveEmptyEntries))
  } else {
    Start-Process -FilePath $exe
  }
  Start-Sleep -Seconds 6
  Write-Host "app started (latency=$Latency vsync=$Vsync)"
  MinimizePaint
  Summary
}
if ($Mode -eq 'summary') { Summary }
