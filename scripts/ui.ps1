param(
    [string]$Proc = "BornCut",
    [int]$ProcessId = 0,
    [Parameter(Mandatory = $true)][string]$Action,
    [string]$Name = "",
    [string]$Value = "",
    [int]$Index = 0,
    [int]$X = 0,
    [int]$Y = 0,
    [switch]$Contains
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class BornCutUi {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr hWnd, int x, int y, int w, int h, bool repaint);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, int data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
}
"@
[void][BornCutUi]::SetProcessDPIAware()

function Get-AppWindow {
    # -ProcessId selects one instance exactly; without it the first window named $Proc is used, which
# can be the user's own running copy, so tests always pass their own PID.
$p = if ($ProcessId -ne 0) {
    Get-Process -Id $ProcessId -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne [IntPtr]::Zero } | Select-Object -First 1
} else {
    Get-Process -Name $Proc -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne [IntPtr]::Zero } | Select-Object -First 1
}
    if (-not $p) { throw "No window for process $Proc" }
    return $p
}

function Get-Root($p) {
    return [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
}

function Find-Elements($p, $name, [switch]$contains) {
    $root = Get-Root $p
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $result = @()
    foreach ($el in $all) {
        $n = $el.Current.Name
        if ($null -eq $n) { continue }
        if ($contains) {
            if ($n -like "*$name*") { $result += $el }
        } elseif ($n -eq $name) {
            $result += $el
        }
    }
    return $result
}

function Show-Elements($p) {
    $root = Get-Root $p
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($el in $all) {
        $n = $el.Current.Name
        $ct = $el.Current.ControlType.ProgrammaticName
        $aid = $el.Current.AutomationId
        $r = $el.Current.BoundingRectangle
        $val = ""
        try {
            $vp = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
            if ($vp) { $val = " value=[" + $vp.Current.Value + "]" }
        } catch {}
        try {
            $tp = $el.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
            if ($tp) { $val += " toggle=" + $tp.Current.ToggleState }
        } catch {}
        try {
            $sp = $el.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
            if ($sp) { $val += " selected=" + $sp.Current.IsSelected }
        } catch {}
        if ($n -or $aid -or $val) {
            Write-Output ("{0} | name=[{1}] id=[{2}] rect=({3:0},{4:0},{5:0},{6:0}){7}" -f $ct.Replace("ControlType.", ""), $n, $aid, $r.X, $r.Y, $r.Width, $r.Height, $val)
        }
    }
}

function Invoke-Element($el) {
    $patterns = @(
        [System.Windows.Automation.InvokePattern]::Pattern,
        [System.Windows.Automation.TogglePattern]::Pattern,
        [System.Windows.Automation.SelectionItemPattern]::Pattern,
        [System.Windows.Automation.ExpandCollapsePattern]::Pattern
    )
    foreach ($pat in $patterns) {
        $obj = $null
        try { $obj = $el.GetCurrentPattern($pat) } catch {}
        if ($obj) {
            if ($pat -eq [System.Windows.Automation.TogglePattern]::Pattern) { $obj.Toggle(); return "toggled" }
            if ($pat -eq [System.Windows.Automation.InvokePattern]::Pattern) { $obj.Invoke(); return "invoked" }
            if ($pat -eq [System.Windows.Automation.SelectionItemPattern]::Pattern) { $obj.Select(); return "selected" }
            if ($pat -eq [System.Windows.Automation.ExpandCollapsePattern]::Pattern) { $obj.Expand(); return "expanded" }
        }
    }
    return "no pattern"
}

function Click-Point([int]$px, [int]$py, [switch]$right) {
    [void][BornCutUi]::SetCursorPos($px, $py)
    Start-Sleep -Milliseconds 60
    if ($right) {
        [BornCutUi]::mouse_event(0x0008, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 30
        [BornCutUi]::mouse_event(0x0010, 0, 0, 0, [UIntPtr]::Zero)
    } else {
        [BornCutUi]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 30
        [BornCutUi]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    }
    Start-Sleep -Milliseconds 80
}

function Activate-App($p) {
    $hwnd = $p.MainWindowHandle
    [void][BornCutUi]::ShowWindow($hwnd, 9)
    [void][BornCutUi]::SetForegroundWindow($hwnd)
    $rect = New-Object BornCutUi+RECT
    if (-not [BornCutUi]::GetWindowRect($hwnd, [ref]$rect)) { return }
    $fg = [BornCutUi]::GetForegroundWindow()
    if ($fg -ne $hwnd) {
        # A click on a neutral part of the title bar activates the window without pressing a control.
        $tx = [int]($rect.Left + ($rect.Right - $rect.Left) * 0.5)
        $ty = [int]($rect.Top + 16)
        [void][BornCutUi]::SetCursorPos($tx, $ty)
        Start-Sleep -Milliseconds 60
        [BornCutUi]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 30
        [BornCutUi]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 250
        [void][BornCutUi]::SetForegroundWindow($hwnd)
        Start-Sleep -Milliseconds 120
    }
}

$p = Get-AppWindow
switch ($Action) {
    "list" { Show-Elements $p }
    "focus" {
        Activate-App $p
    }
    "resize" {
        [void][BornCutUi]::MoveWindow($p.MainWindowHandle, 40, 40, [int]$Name, [int]$Index, $true)
    }
    "invoke" {
        $els = @(Find-Elements $p $Name -contains:$Contains)
        if ($els.Count -eq 0) { throw "Element not found: $Name" }
        if ($Index -ge $els.Count) { throw "Index $Index out of range ($($els.Count) matches for $Name)" }
        $el = $els[$Index]
        $r = $el.Current.BoundingRectangle
        if ($r.Width -lt 1 -or $r.Height -lt 1) { throw "Element has no bounds: $Name" }
        Activate-App $p
        Start-Sleep -Milliseconds 150
        $px = [int]($r.X + $r.Width / 2)
        $py = [int]($r.Y + $r.Height / 2)
        Click-Point $px $py
        Write-Output "clicked '$Name' at $px,$py (bounds $($r.X),$($r.Y) $($r.Width)x$($r.Height))"
    }
    "click" { Click-Point $X $Y }
    "rclick" { Click-Point $X $Y -right }
    "settext" {
        $els = @(Find-Elements $p $Name -contains:$Contains)
        if ($els.Count -eq 0) { throw "Element not found: $Name" }
        $el = $els[$Index]
        $r = $el.Current.BoundingRectangle
        Activate-App $p
        Start-Sleep -Milliseconds 150
        Click-Point ([int]($r.X + $r.Width / 2)) ([int]($r.Y + $r.Height / 2))
        Start-Sleep -Milliseconds 100
        [System.Windows.Forms.SendKeys]::SendWait("^a")
        Start-Sleep -Milliseconds 50
        [System.Windows.Forms.SendKeys]::SendWait($Value)
        Start-Sleep -Milliseconds 150
        Write-Output "typed into '$Name'"
    }
    "setvalue" {
        $els = @(Find-Elements $p $Name -contains:$Contains)
        if ($els.Count -eq 0) { throw "Element not found: $Name" }
        $el = $els[$Index]
        $vp = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        $vp.SetValue($Value)
        Start-Sleep -Milliseconds 200
        Write-Output "set value of '$Name'"
    }
    "keys" {
        Activate-App $p
        Start-Sleep -Milliseconds 150
        [System.Windows.Forms.SendKeys]::SendWait($Value)
    }
    "scroll" {
        Activate-App $p
        Start-Sleep -Milliseconds 150
        [void][BornCutUi]::SetCursorPos($X, $Y)
        Start-Sleep -Milliseconds 80
        [BornCutUi]::mouse_event(0x0800, 0, 0, [int]$Index, [UIntPtr]::Zero)
    }
    "dragm" {
        # Absolute mouse_event drag: X,Y = start; Value = end x; Index = end y; milliseconds per step optional in $Contains-less param? fixed 20ms.
        Activate-App $p
        Start-Sleep -Milliseconds 200
        $sw = [BornCutUi]::GetSystemMetrics(0)
        $sh = [BornCutUi]::GetSystemMetrics(1)
        $toAbs = { param($px, $py) @([int]($px * 65535 / ($sw - 1)), [int]($py * 65535 / ($sh - 1))) }
        $a = & $toAbs $X $Y
        [BornCutUi]::mouse_event(0x8001, [uint32]$a[0], [uint32]$a[1], 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 120
        [BornCutUi]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 150
        $steps = 30
        for ($i = 1; $i -le $steps; $i++) {
            $nx = $X + (([int]$Value - $X) * $i / $steps)
            $ny = $Y + (([int]$Index - $Y) * $i / $steps)
            $b = & $toAbs $nx $ny
            [BornCutUi]::mouse_event(0x8001, [uint32]$b[0], [uint32]$b[1], 0, [UIntPtr]::Zero)
            Start-Sleep -Milliseconds 22
        }
        Start-Sleep -Milliseconds 150
        [BornCutUi]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 250
        Write-Output "dragm $X,$Y -> $Value,$Index"
    }
    "drag" {
        Activate-App $p
        Start-Sleep -Milliseconds 150
        [void][BornCutUi]::SetCursorPos($X, $Y)
        Start-Sleep -Milliseconds 120
        [BornCutUi]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 120
        $steps = 24
        for ($i = 1; $i -le $steps; $i++) {
            $nx = [int]($X + (([int]$Value - $X) * $i / $steps))
            $ny = [int]($Y + (([int]$Index - $Y) * $i / $steps))
            [void][BornCutUi]::SetCursorPos($nx, $ny)
            Start-Sleep -Milliseconds 25
        }
        Start-Sleep -Milliseconds 150
        [BornCutUi]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 200
        Write-Output "dragged $X,$Y -> $Value,$Index"
    }
    default { throw "Unknown action $Action" }
}
