# Behaviour check for the titlebar: drag, minimise, close.
#
# All three go through Win32 paths that GPUI either does not implement on
# Windows or implements in a way this window cancels, so none of them can be
# covered by a unit test - they are only true of a live HWND. This drives the
# real panel with real mouse input and measures what the window does.
#
# Usage:  pwsh scripts/verify-window.ps1
# Exit:   0 all checks pass, 1 otherwise. Quits RapidCap on the way out.

$ErrorActionPreference = 'Stop'

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class RcInput {
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(IntPtr c, string n);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int c, uint f);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L,T,R,B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X,Y; }
}
"@ -ErrorAction SilentlyContinue

# Pinned to DPI-*unaware* on purpose, which is the opposite of what
# verify-design.ps1 wants and for the opposite reason. That script measures
# rendered pixels, so it needs the physical grid. This one drives input and
# matches the panel on its size, and every constant below - the cursor
# positions - is written in logical pixels. Left un-pinned, the
# thread's awareness depends on which assemblies happened to load, so the panel
# measures 400 wide on one run and 500 on another and the finder stops finding
# it. Windows virtualises both the rects and the cursor here, consistently.
$UNAWARE = [IntPtr](-1)
[void][RcInput]::SetThreadDpiAwarenessContext($UNAWARE)

$proc = Get-Process -Name RapidCap -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host "FAIL  RapidCap is not running"; exit 1 }
# MainWindowHandle reads 0 once the panel is hidden to the tray, so look the
# window up by title, the same way the app does.
function Panel { [RcInput]::FindWindowW([IntPtr]::Zero, "RapidCap") }
$h = Panel
if ($h -eq [IntPtr]::Zero) { Write-Host "FAIL  no RapidCap window"; exit 1 }

$script:pass = 0
$script:fail = 0
function Check([string]$name, [bool]$ok, [string]$detail) {
  if ($ok) { $script:pass++; Write-Host ("  PASS  {0}" -f $name) }
  else { $script:fail++; Write-Host ("  FAIL  {0} - {1}" -f $name, $detail) -ForegroundColor Red }
}

# Synthetic input is not always allowed: a remote-desktop host swallows injected
# clicks. Without this gate the whole run turns red and blames the app.
[void][RcInput]::SetCursorPos(900, 500)
Start-Sleep -Milliseconds 250
$probe = New-Object RcInput+POINT
[void][RcInput]::GetCursorPos([ref]$probe)
if ([Math]::Abs($probe.X - 900) -gt 3 -or [Math]::Abs($probe.Y - 500) -gt 3) {
  Write-Host ("SKIP  this session does not take synthetic mouse input - the pointer landed at {0},{1}" -f $probe.X, $probe.Y) -ForegroundColor Yellow
  exit 2
}

# Settings > Accessibility > Text size, the same value the app reads. Every
# coordinate below is a design pixel from theme.rs, and the panel draws them
# multiplied by this - so a script that clicks the raw design number lands short
# of the control it is aiming at.
$textScale = 1.0
$stored = (Get-ItemProperty -Path 'HKCU:\Software\Microsoft\Accessibility' -Name TextScaleFactor -ErrorAction SilentlyContinue).TextScaleFactor
if ($stored) { $textScale = [Math]::Min([Math]::Max($stored / 100.0, 1.0), 2.25) }
# Design unit -> the client coordinates this script works in. No display scale:
# the thread is pinned DPI-unaware above, so those coordinates are already
# 96-DPI logical ones.
function Du([double]$design) { [int][Math]::Round($design * $textScale) }

# Park the panel on a clear patch, topmost, so the synthetic clicks land on it.
$TOPMOST = [IntPtr](-1)
$NOSIZE_NOACTIVATE = 0x0001 -bor 0x0010
[void][RcInput]::SetWindowPos($h, $TOPMOST, 300, 300, 0, 0, $NOSIZE_NOACTIVATE)
Start-Sleep -Milliseconds 400
$origin = New-Object RcInput+POINT
[void][RcInput]::ClientToScreen($h, [ref]$origin)

Write-Host ""
Write-Host "RapidCap titlebar - behaviour" -ForegroundColor Cyan
Write-Host ""

# --- drag ------------------------------------------------------------------
$before = New-Object RcInput+RECT
[void][RcInput]::GetWindowRect($h, [ref]$before)
# TITLEBAR_H is 40, so y=20 is the middle of the bar.
[void][RcInput]::SetCursorPos($origin.X + (Du 60), $origin.Y + (Du 20))
Start-Sleep -Milliseconds 250
[RcInput]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 120
foreach ($step in 1..6) {
  [void][RcInput]::SetCursorPos($origin.X + (Du 60) + ($step * 20), $origin.Y + (Du 20) + ($step * 10))
  Start-Sleep -Milliseconds 80
}
[RcInput]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 400
$after = New-Object RcInput+RECT
[void][RcInput]::GetWindowRect($h, [ref]$after)
$dx = $after.L - $before.L
$dy = $after.T - $before.T
Check "titlebar drag moves the panel" (([Math]::Abs($dx - 120) -le 2) -and ([Math]::Abs($dy - 60) -le 2)) "moved $dx,$dy, expected 120,60"
# The panel used to follow the cursor and then jump back the moment the button
# came up: DefWindowProc's move loop was being cancelled. Measured after the
# release, not during, so that failure cannot pass.
Check "the panel stays where it was dropped" ($dx -ne 0 -or $dy -ne 0) "snapped back to its starting rect"

# --- minimise --------------------------------------------------------------
# Window buttons are WIN_BTN_W 34 wide, flush right on the 372 panel:
# minimise spans 304..338 (centre 321), close 338..372 (centre 355).
[void][RcInput]::SetCursorPos($origin.X + (Du 321) + ($after.L - $before.L), $origin.Y + (Du 20) + ($after.T - $before.T))
Start-Sleep -Milliseconds 250
[RcInput]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 90
[RcInput]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 700
Check "minimise hides the panel to the tray" (-not [RcInput]::IsWindowVisible($h)) "the panel is still on screen"
Check "minimise does not leave a taskbar button" (-not [RcInput]::IsIconic($h)) "the window was iconified instead of hidden"

[void][RcInput]::ShowWindow($h, 9)
Start-Sleep -Milliseconds 600
Check "the tray brings the panel back" ([RcInput]::IsWindowVisible($h)) "SW_RESTORE did not show the panel"

# --- close -----------------------------------------------------------------
$spot = New-Object RcInput+POINT
[void][RcInput]::ClientToScreen($h, [ref]$spot)
[void][RcInput]::SetCursorPos($spot.X + (Du 355), $spot.Y + (Du 20))
Start-Sleep -Milliseconds 250
[RcInput]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 90
[RcInput]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 1200
$alive = $null -ne (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)
Check "close quits the app" (-not $alive) "RapidCap is still running"

Write-Host ""
Write-Host ("  {0} passed, {1} failed" -f $script:pass, $script:fail)
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
