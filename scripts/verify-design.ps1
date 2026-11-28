# Pixel conformance check for the RapidCap panel.
#
# Captures the running window, *measures* every edge, and compares the result
# with docs/design-system/screens/main-window.html. Nothing here assumes an
# offset: a hard-coded probe point tests the script, not the app.
#
# Usage:  pwsh scripts/verify-design.ps1
# Exit:   0 all checks pass, 1 otherwise.

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class RcWin {
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern IntPtr GetWindowLongPtrW(IntPtr h, int index);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int s);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@ -ErrorAction SilentlyContinue

$proc = Get-Process -Name RapidCap -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host "FAIL  RapidCap is not running"; exit 1 }
# Not `$h`: PowerShell variable names are case-insensitive, so the frame
# height assigned to `$H` below overwrote the handle, and every call made
# with it afterwards was reading window 375.
$hwnd = [IntPtr]$proc.MainWindowHandle
if (-not [RcWin]::IsWindowVisible($hwnd)) { Write-Host "FAIL  window is not visible"; exit 1 }

# Everything below measures a screen grab, which is in *physical* pixels, while
# the design is specified in *logical* ones. On a 100% display those are the
# same number and the difference never shows. At 125% every band is 1.25x the
# size the design names, and this script used to report ten failures against an
# app that was laying out correctly.
#
# The awareness is pinned rather than inherited: loading System.Drawing flips
# the process into per-monitor mode on its own, so an un-pinned run measures
# physical or logical depending on what happened to be loaded first.
$PER_MONITOR_V2 = [IntPtr](-4)
[void][RcWin]::SetThreadDpiAwarenessContext($PER_MONITOR_V2)
$scale = [RcWin]::GetDpiForWindow($hwnd) / 96.0

# Settings > Accessibility > Text size, the same value the app reads. The panel
# is authored in design pixels and multiplied by this on the way to the screen,
# so a script that only undoes the DPI scale measures every band as too big by
# whatever the slider is set to.
$textScale = 1.0
$stored = (Get-ItemProperty -Path 'HKCU:\Software\Microsoft\Accessibility' -Name TextScaleFactor -ErrorAction SilentlyContinue).TextScaleFactor
if ($stored) { $textScale = [Math]::Min([Math]::Max($stored / 100.0, 1.0), 2.25) }
$unit = $scale * $textScale

# Design unit -> physical, for a coordinate the design gives us.
function Du([double]$design) { [int][Math]::Round($design * $unit) }
# Physical -> design units, for a distance we measured off the bitmap.
function Lg([double]$physical) { $physical / $unit }

# Capture by asking the window to draw itself, not by grabbing the screen under
# it. A background console cannot take the foreground - Windows' foreground lock
# denies it - so a screen grab returns whatever the user has on top instead of
# the panel. This script used to work around that by moving the panel to a clear
# patch and pinning it topmost, which left their window parked in a corner and
# in front of everything else on the desktop.
#
# PW_RENDERFULLCONTENT is the flag that makes this work on a
# hardware-composited window; without it a GPUI panel prints blank.
$PW_RENDERFULLCONTENT = 2
$win = New-Object RcWin+RECT
[void][RcWin]::GetWindowRect($hwnd, [ref]$win)
$r = New-Object RcWin+RECT
[void][RcWin]::DwmGetWindowAttribute($hwnd, 9, [ref]$r, 16)
$W = $r.R - $r.L
$H = $r.B - $r.T

# PrintWindow draws the whole window, invisible resize border included, so the
# frame rect is cropped back out - every measurement below is relative to the
# DWM frame the way it was when this grabbed the screen.
$full = New-Object System.Drawing.Bitmap(($win.R - $win.L), ($win.B - $win.T))
$g = [System.Drawing.Graphics]::FromImage($full)
$dc = $g.GetHdc()
$printed = [RcWin]::PrintWindow($hwnd, $dc, $PW_RENDERFULLCONTENT)
$g.ReleaseHdc($dc)
$g.Dispose()
if (-not $printed) { Write-Host "FAIL  PrintWindow returned false"; exit 1 }
$crop = New-Object System.Drawing.Rectangle(($r.L - $win.L), ($r.T - $win.T), $W, $H)
$bmp = $full.Clone($crop, $full.PixelFormat)
$full.Dispose()
$style = [int64][RcWin]::GetWindowLongPtrW($hwnd, -16)

$script:pass = 0
$script:fail = 0
function Hex([int]$x, [int]$y) { $c = $bmp.GetPixel($x, $y); '#{0:X2}{1:X2}{2:X2}' -f $c.R, $c.G, $c.B }
# Glass is white at a few percent over the body, so its tone is a blend that
# the GPU may round a step either way. Within 3 per channel is the same token.
function Like([string]$got, [string]$want) {
  foreach ($i in 1, 3, 5) {
    if ([Math]::Abs([Convert]::ToInt32($got.Substring($i, 2), 16) - [Convert]::ToInt32($want.Substring($i, 2), 16)) -gt 3) { return $false }
  }
  $true
}

function Check([string]$name, [bool]$ok, [string]$detail) {
  if ($ok) { $script:pass++; Write-Host ("  PASS  {0}" -f $name) }
  else { $script:fail++; Write-Host ("  FAIL  {0} - {1}" -f $name, $detail) -ForegroundColor Red }
}
function Expect([string]$name, $got, $want) {
  Check $name ($got -eq $want) "expected $want, measured $got"
}
# The DWM frame rect includes a resize border whose exact width Windows decides,
# so window-derived totals are allowed one pixel either way. Everything measured
# *inside* the client area is exact.
function ExpectNear([string]$name, $got, $want) {
  Check $name ([Math]::Abs($got - $want) -le 1) "expected $want +/-1, measured $got"
}
# Measured physical distance against a design value. Rounding is done per
# element by GPUI, so a design pixel of slack is the honest tolerance.
function ExpectDesign([string]$name, $physical, $want) {
  $got = [Math]::Round((Lg $physical), 1)
  Check $name ([Math]::Abs($got - $want) -le 1) "expected $want design px +/-1, measured $got ($physical physical)"
}

# --- measure, never assume -------------------------------------------------

# The panel titlebar has no fill of its own: it is body tone #14161B (theme
# `bg_body_glass`) from the client top down, so its height cannot be read off a
# tone change. First row from the top whose centre pixel is the body tone.
$top = 0
while ($top -lt $H -and (Hex ([int]($W / 2)) $top) -ne '#14161B') { $top++ }

# The body starts TITLEBAR_H (40) below the client top.
$bodyTop = $top + (Du 40)

# Walk a column inside the left card, well clear of the centred icon and label.
# x=186 is the middle of the 8px gap between the two cards; x=30 is 18px into the card.
# Stated in design pixels and converted, so the probe lands in the same place
# whatever the display scale and text size are set to.
$col = Du 30
# Card and chip bands are the runs of card tone bounded by body tone.
$bands = @()
$inBand = $false
$start = 0
for ($y = $bodyTop; $y -lt $H - 2; $y++) {
  $isCard = (Hex $col $y) -ne '#14161B'
  if ($isCard -and -not $inBand) { $inBand = $true; $start = $y }
  elseif (-not $isCard -and $inBand) { $inBand = $false; $bands += [pscustomobject]@{ Top = $start; Height = $y - $start } }
}

Write-Host ""
Write-Host "RapidCap panel - pixel conformance" -ForegroundColor Cyan
Write-Host ("  window {0} x {1} physical at {2}x display scale, {3}x text scale, client top at y={4}" -f $W, $H, $scale, $textScale, $top)
Write-Host ""

Write-Host "Geometry"
# The 2px is the physical resize border, subtracted before converting.
ExpectDesign "panel width 372" ($W - 2) 372
ExpectDesign "panel height 280" ($H - $top) 280
# The header contributes bands of its own (segmented track, fps chips), so the
# two card rows and the footer are the last three.
Check "at least three bands found" ($bands.Count -ge 3) "found $($bands.Count)"
if ($bands.Count -ge 3) {
  $bands = $bands[-3..-1]
  ExpectDesign "card row 1 height 70" $bands[0].Height 70
  ExpectDesign "card row 2 height 70" $bands[1].Height 70
  ExpectDesign "gap between card rows 8" ($bands[1].Top - ($bands[0].Top + $bands[0].Height)) 8
  ExpectDesign "gap card row 2 to footer 8" ($bands[2].Top - ($bands[1].Top + $bands[1].Height)) 8
  ExpectDesign "footer chip height 26" $bands[2].Height 26
  # pad 12 + header (SEG_H 22 + 2 * SEG_PAD 2) + the column gap 8 that the
  # flex container adds between every pair of children.
  ExpectDesign "body padding above card row 1" ($bands[0].Top - $bodyTop) (12 + 26 + 8)
  # Counted inclusively: the last client row is $H - 1, and the first row
  # after the chip is already padding, so the run is both ends included.
  # Every other check here is a difference between two rows of the same
  # capture, where the frame offset cancels; this one measures to the edge,
  # and dropping the row on the end reported a 12px pad as 10.8.
  ExpectDesign "body padding below footer 12" ($H - ($bands[2].Top + $bands[2].Height)) 12
}

Write-Host ""
Write-Host "Tokens"
$cardTop = if ($bands.Count -ge 1) { $bands[0].Top } else { $bodyTop }
Check "titlebar #14161B" ((Hex ([int]($W / 2)) ($top + (Du 20))) -eq '#14161B') ("got " + (Hex ([int]($W / 2)) ($top + (Du 20))))
Check "body #14161B" ((Hex (Du 6) ($bodyTop + (Du 20))) -eq '#14161B') ("got " + (Hex (Du 6) ($bodyTop + (Du 20))))
# Cards are glass: white 6% fill (#222428 on the body) inside a white 8% rim,
# which lands near #333539 over the fill. See theme.rs `glass` / `glass_edge`.
Check "card border ~#333539" (Like (Hex $col $cardTop) '#333539') ("got " + (Hex $col $cardTop))
Check "card fill ~#222428" (Like (Hex $col ($cardTop + (Du 20))) '#222428') ("got " + (Hex $col ($cardTop + (Du 20))))

# The Video card is one undivided surface now that the frame rate control is
# gone. Scan its row right-to-left: no split-button hairline, and the card fill
# runs all the way to the edge.
$cardRight = 0
if ($bands.Count -ge 2) {
  $mid = $bands[1].Top + (Du 32)
  for ($x = [int]($W / 2) - (Du 4); $x -gt (Du 20); $x--) {
    if ((Hex $x $mid) -ne '#14161B') { $cardRight = $x; break }
  }
  $divider = 0
  for ($x = $cardRight; $x -gt (Du 20); $x--) {
    if ((Hex $x $mid) -eq '#444444') { $divider = $x; break }
  }
  Check "the Video card has no split-button divider" ($divider -eq 0) "a #444444 divider is still drawn at x=$divider"
  Check "card fill runs to the right edge" (Like (Hex ($cardRight - (Du 6)) $mid) '#222428') ("got " + (Hex ($cardRight - (Du 6)) $mid))
}

# Segmented control: the active slot draws a 2px accent ring.
$foundAccent = $false
for ($y = $bodyTop; $y -lt $bodyTop + (Du 60) -and -not $foundAccent; $y++) {
  for ($x = [int]($W / 2); $x -lt $W - (Du 4); $x++) {
    if ((Hex $x $y) -eq '#3478F6') { $foundAccent = $true; break }
  }
}
Check "active countdown slot ring #3478F6" $foundAccent "no accent pixel in the header"

# --- artifacts -------------------------------------------------------------
#
# GPUI's overflow_hidden is a rectangular content mask - it does not follow a
# corner radius. Anything absolutely positioned inside a rounded parent has to
# clear the curve itself, or it draws across the outside of the shape. The top
# highlight was where that went wrong; it is gone, and what replaced it is a
# border on all four sides. So the check is now that every side is there - a
# missing edge is the failure a one-sided treatment used to hide.

Write-Host ""
Write-Host "Artifacts"
if ($bands.Count -ge 3) {
  $chipTop = $bands[2].Top
  $chipMid = $chipTop + (Du 13)
  $chipL = 0
  for ($x = (Du 6); $x -lt $W - (Du 6); $x++) { if ((Hex $x $chipMid) -ne '#14161B') { $chipL = $x; break } }
  $chipR = 0
  for ($x = $chipL; $x -lt $W - (Du 6); $x++) { if ((Hex $x $chipMid) -eq '#14161B') { $chipR = $x - 1; break } }
  Check "footer chip found" ($chipL -gt 0 -and $chipR -gt $chipL) "measured x $chipL..$chipR"

  # A pill's radius is half its height, so top and bottom are only flat in the
  # middle - sampled at the centre, which is the one column on both that is.
  $chipC = [int](($chipL + $chipR) / 2)
  $chipBottom = $chipTop + $bands[2].Height - 1
  Check "chip border left ~#333539" (Like (Hex $chipL $chipMid) '#333539') ("got " + (Hex $chipL $chipMid))
  Check "chip border right ~#333539" (Like (Hex $chipR $chipMid) '#333539') ("got " + (Hex $chipR $chipMid))
  Check "chip border top ~#333539" (Like (Hex $chipC $chipTop) '#333539') ("got " + (Hex $chipC $chipTop))
  Check "chip border bottom ~#333539" (Like (Hex $chipC $chipBottom) '#333539') ("got " + (Hex $chipC $chipBottom))
}

Write-Host ""
Write-Host "Window"
$THICKFRAME = 0x40000
$MAXIMIZEBOX = 0x10000
Check "panel is not resizable" (($style -band $THICKFRAME) -eq 0) "WS_THICKFRAME is set"
Check "panel cannot be maximised" (($style -band $MAXIMIZEBOX) -eq 0) "WS_MAXIMIZEBOX is set"

Write-Host ""
Write-Host ("  {0} passed, {1} failed" -f $script:pass, $script:fail)
$bmp.Dispose()
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
