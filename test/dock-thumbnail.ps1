# Lucent Obsidian -- see the dock through a DWM thumbnail (the dock presents with DirectComposition, which
# GDI screen captures miss; a DWM thumbnail shows the window's real content).
#
#   powershell -ExecutionPolicy Bypass -File test\dock-thumbnail.ps1
param([string]$Out = (Join-Path $PSScriptRoot 'dock-thumb.png'))
$ErrorActionPreference = 'Stop'
Add-Type -Namespace T -Name D -MemberDefinition @'
public delegate bool EnumProc(IntPtr h, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr CreateWindowExW(int ex, string cls, string title, int style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr inst, IntPtr p);
[DllImport("kernel32.dll")] public static extern IntPtr GetModuleHandleW(string name);
[DllImport("user32.dll")] public static extern bool DestroyWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, System.Text.StringBuilder s, int n);
[DllImport("dwmapi.dll")] public static extern int DwmRegisterThumbnail(IntPtr dest, IntPtr src, out IntPtr id);
[DllImport("dwmapi.dll")] public static extern int DwmUpdateThumbnailProperties(IntPtr id, ref THUMB p);
[DllImport("dwmapi.dll")] public static extern int DwmUnregisterThumbnail(IntPtr id);
[DllImport("dwmapi.dll")] public static extern int DwmFlush();
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
[StructLayout(LayoutKind.Sequential)] public struct THUMB { public int flags; public RECT dest; public RECT src; public byte opacity; [MarshalAs(UnmanagedType.Bool)] public bool visible; [MarshalAs(UnmanagedType.Bool)] public bool clientOnly; }
'@
# The dock windows (one per monitor, class LucentObsidianDock).
$docks = New-Object System.Collections.ArrayList
$cb = [T.D+EnumProc]{
  param($h, $l)
  $cn = New-Object System.Text.StringBuilder 128; [void][T.D]::GetClassNameW($h, $cn, 128)
  if ($cn.ToString() -eq 'LucentObsidianDock') { [void]$docks.Add($h) }
  return $true
}
[void][T.D]::EnumWindows($cb, [IntPtr]::Zero)
if ($docks.Count -eq 0) { throw 'no LucentObsidianDock window' }
$dock = $docks[0]
$r = New-Object T.D+RECT; [void][T.D]::GetWindowRect($dock, [ref]$r)
Write-Output ("dock hwnd={0} rect={1},{2}-{3},{4}" -f $dock, $r.L, $r.T, $r.R, $r.B)
$w = 1200; $hgt = 120
$dest = [T.D]::CreateWindowExW(0, 'STATIC', 'lucent thumb', 0x80000000, 20, 20, $w, $hgt, [IntPtr]::Zero, [IntPtr]::Zero, [T.D]::GetModuleHandleW($null), [IntPtr]::Zero)
if ($dest -eq [IntPtr]::Zero) { throw 'create window failed' }
$id = [IntPtr]::Zero
$hr = [T.D]::DwmRegisterThumbnail($dest, $dock, [ref]$id)
Write-Output ("register hr=0x{0:X} id={1}" -f $hr, $id)
$t = New-Object T.D+THUMB
$t.flags = 0x1 -bor 0x2 -bor 0x4 -bor 0x8   # DEST | SOURCE | OPACITY | VISIBLE
$t.dest = New-Object T.D+RECT
$t.dest.L = 0; $t.dest.T = 0; $t.dest.R = $w; $t.dest.B = $hgt
$t.src = New-Object T.D+RECT
$t.src.L = 0; $t.src.T = [Math]::Max(0, ($r.B - $r.T) - $hgt); $t.src.R = ($r.R - $r.L); $t.src.B = ($r.B - $r.T)
$t.opacity = 255; $t.visible = $true; $t.clientOnly = $false
Write-Output ("update hr=0x{0:X}" -f [T.D]::DwmUpdateThumbnailProperties($id, [ref]$t))
[void][T.D]::SetWindowPos($dest, [IntPtr]::Zero, 20, 20, $w, $hgt, 0x0040)
[void][T.D]::ShowWindow($dest, 5)
[void][T.D]::DwmFlush()
Start-Sleep -Milliseconds 700
Add-Type -AssemblyName System.Drawing
$bmp = New-Object System.Drawing.Bitmap($w, $hgt)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen(20, 20, 0, 0, $bmp.Size)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
[void][T.D]::DwmUnregisterThumbnail($id)
[void][T.D]::DestroyWindow($dest)
Write-Output ("saved " + (Get-Item $Out).Length)
