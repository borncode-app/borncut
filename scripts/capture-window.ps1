param(
    [string]$ProcessName = "BornCut",
    [int]$ProcessId = 0,
    [long]$WindowHandle = 0,
    [Parameter(Mandatory = $true)][string]$Out,
    [ValidateSet("screen", "print")][string]$Mode = "screen",
    [switch]$ClientOnly
)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class BornCutCapture {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT point);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attr, out RECT rect, int size);
}
"@

[void][BornCutCapture]::SetProcessDPIAware()

function Find-Window {
    $procs = if ($ProcessId -ne 0) { Get-Process -Id $ProcessId -ErrorAction SilentlyContinue } else { Get-Process -Name $ProcessName -ErrorAction SilentlyContinue }
    foreach ($p in $procs) {
        $p.Refresh()
        if ($p.MainWindowHandle -ne [IntPtr]::Zero -and [BornCutCapture]::IsWindowVisible($p.MainWindowHandle)) {
            return $p
        }
    }
    return $null
}

$proc = $null
if ($WindowHandle -ne 0 -and $Mode -ne "print") {
    throw "An explicit window handle requires print mode"
}
if ($WindowHandle -ne 0) {
    $hwnd = [IntPtr]$WindowHandle
} else {
    for ($i = 0; $i -lt 60; $i++) {
        $proc = Find-Window
        if ($proc) { break }
        Start-Sleep -Milliseconds 250
    }
    if (-not $proc) { Write-Error "No visible window found"; exit 1 }
    $hwnd = $proc.MainWindowHandle
}

if ($Mode -eq "screen") {
    [void][BornCutCapture]::ShowWindow($hwnd, 9)
    [void][BornCutCapture]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 450
}

$rect = New-Object BornCutCapture+RECT
if ($ClientOnly) {
    [void][BornCutCapture]::GetClientRect($hwnd, [ref]$rect)
    $origin = New-Object BornCutCapture+POINT
    [void][BornCutCapture]::ClientToScreen($hwnd, [ref]$origin)
    $rect.Left = $origin.X; $rect.Top = $origin.Y
    $rect.Right = $origin.X + ($rect.Right - $rect.Left)
    $rect.Bottom = $origin.Y + ($rect.Bottom - $rect.Top)
} else {
    $dwm = New-Object BornCutCapture+RECT
    if ([BornCutCapture]::DwmGetWindowAttribute($hwnd, 9, [ref]$dwm, 16) -eq 0 -and
        $dwm.Right -gt $dwm.Left -and $dwm.Bottom -gt $dwm.Top) {
        $rect = $dwm
    } else {
        [void][BornCutCapture]::GetWindowRect($hwnd, [ref]$rect)
    }
}
$w = $rect.Right - $rect.Left
$h = $rect.Bottom - $rect.Top
if ($w -le 0 -or $h -le 0) { Write-Error "Window has no size"; exit 1 }

$bmp = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
if ($Mode -eq "print") {
    $hdc = $g.GetHdc()
    $ok = [BornCutCapture]::PrintWindow($hwnd, $hdc, 2)
    $g.ReleaseHdc($hdc)
    if (!$ok) { throw "PrintWindow failed for $hwnd" }
} else {
    $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size $w, $h), ([System.Drawing.CopyPixelOperation]::SourceCopy))
}
$g.Dispose()
$dir = Split-Path -Parent $Out
if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
Write-Output ("{0} {1}x{2} hwnd={3} title={4}" -f $Out, $w, $h, $hwnd, $proc.MainWindowTitle)
