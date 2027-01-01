<#
.SYNOPSIS
Samples RAM and CPU time of one already-running process, for interactive render timing.

.DESCRIPTION
Pick one existing process by name (-ProcessName) or id (-ProcessId), start this script just
before clicking Render in that application, and press Ctrl+C when the render finishes. The
script only reads WorkingSet64, PrivateMemorySize64 and CPU of that single process through
Get-Process -Id; it never launches, stops, reprioritises or inspects child processes, and
never reads or changes any application setting.

Ctrl+C is caught with [Console]::CancelKeyPress (e.Cancel = $true) so the loop stops cleanly
and still prints the summary and writes -Json / -Md. The script also stops cleanly with a
summary when the process exits or when -StopAfterSeconds is reached.

Elapsed time is measured with a monotonic Stopwatch from the first sample to the moment
sampling stops. In interactive use that window includes the delay between starting the script
and clicking Render and the delay between render completion and pressing Ctrl+C (about +/-1 s
or one sample interval); report it as the sampled window, not as an exact engine time.

.PARAMETER ProcessName
Process name without .exe (for example Resolve). Must match exactly one running process;
if several match, re-run with -ProcessId.

.PARAMETER ProcessId
Process id to sample. Default 0 (use -ProcessName).

.PARAMETER IntervalMs
Sampling interval in milliseconds. Default 500.

.PARAMETER StopAfterSeconds
Stop automatically after this many seconds. Default 0 = sample until Ctrl+C or process exit.

.PARAMETER Json
Optional path for the JSON result. Parent folders are created.

.PARAMETER Md
Optional path for the Markdown result. Parent folders are created.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\benchmark_process.ps1 -ProcessName Resolve -Json out\resolve.json -Md out\resolve.md

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\benchmark_process.ps1 -ProcessId 1234 -IntervalMs 250 -StopAfterSeconds 10
#>
[CmdletBinding()]
param(
    [string]$ProcessName = '',
    [int]$ProcessId = 0,
    [ValidateRange(10, 3600000)]
    [int]$IntervalMs = 500,
    [ValidateRange(0.0, 604800.0)]
    [double]$StopAfterSeconds = 0,
    [string]$Json = '',
    [string]$Md = ''
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$MB = 1000000.0
$Inv = [System.Globalization.CultureInfo]::InvariantCulture

function Fail([string]$Message) {
    [Console]::Error.WriteLine("error: $Message")
    exit 2
}

function Resolve-FullPath([string]$Path) {
    $full = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($Path)
    $dir = [System.IO.Path]::GetDirectoryName($full)
    if ($dir -and -not [System.IO.Directory]::Exists($dir)) {
        [void][System.IO.Directory]::CreateDirectory($dir)
    }
    return $full
}

function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $full = Resolve-FullPath $Path
    [System.IO.File]::WriteAllText($full, $Text, (New-Object System.Text.UTF8Encoding($false)))
    return $full
}

if ($ProcessId -gt 0 -and $ProcessName) {
    Fail 'use either -ProcessName or -ProcessId, not both.'
}
if ($ProcessId -le 0 -and -not $ProcessName) {
    Fail 'specify -ProcessName (for example Resolve) or -ProcessId.'
}

# Resolve the one target process. After this block the sampling loop only calls Get-Process -Id.
if ($ProcessId -gt 0) {
    $found = @(Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)
    if ($found.Count -eq 0) { Fail "no running process with id $ProcessId." }
} else {
    $want = $ProcessName.Trim()
    if ($want.EndsWith('.exe', [System.StringComparison]::OrdinalIgnoreCase)) {
        $want = $want.Substring(0, $want.Length - 4)
    }
    $pattern = [System.Management.Automation.WildcardPattern]::Escape($want)
    $found = @(Get-Process -Name $pattern -ErrorAction SilentlyContinue)
    if ($found.Count -eq 0) { Fail "no running process named '$ProcessName'." }
    if ($found.Count -gt 1) {
        $list = ($found | ForEach-Object { "$($_.ProcessName) (pid $($_.Id))" }) -join ', '
        Fail "more than one process matches '$ProcessName': $list. Re-run with -ProcessId <pid>."
    }
}
$targetPid = [int]$found[0].Id
$targetName = [string]$found[0].ProcessName

# Ctrl+C handler in compiled code: safe to call from the console event thread, sets a flag and
# cancels default termination so the loop can stop and still write the summary and files.
if (-not ('BornCutBenchCancel' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
public static class BornCutBenchCancel
{
    public static volatile bool Requested;
    public static void OnCancel(object sender, ConsoleCancelEventArgs e)
    {
        e.Cancel = true;
        Requested = true;
    }
    public static readonly ConsoleCancelEventHandler Handler = new ConsoleCancelEventHandler(OnCancel);
}
'@
}
[BornCutBenchCancel]::Requested = $false
$cancelHandler = [BornCutBenchCancel]::Handler
[Console]::add_CancelKeyPress($cancelHandler)

$script:targetPid = $targetPid
$script:samples = New-Object 'System.Collections.Generic.List[object]'
$script:peakWs = [int64]0
$script:peakPriv = [int64]0
$script:cpuStart = $null
$script:cpuEnd = $null

function Add-Sample {
    param([double]$AtSec)
    $p = Get-Process -Id $script:targetPid -ErrorAction SilentlyContinue
    if ($null -eq $p) { return $false }
    try {
        $ws = [int64]$p.WorkingSet64
        $priv = [int64]$p.PrivateMemorySize64
        $cpu = $p.CPU
    } catch {
        return $false
    }
    $cpuVal = $null
    if ($null -ne $cpu) { $cpuVal = [double]$cpu }
    if ($ws -gt $script:peakWs) { $script:peakWs = $ws }
    if ($priv -gt $script:peakPriv) { $script:peakPriv = $priv }
    if ($null -ne $cpuVal) {
        if ($null -eq $script:cpuStart) { $script:cpuStart = $cpuVal }
        $script:cpuEnd = $cpuVal
    }
    $cpuRounded = $null
    if ($null -ne $cpuVal) { $cpuRounded = [Math]::Round($cpuVal, 3) }
    $script:samples.Add([ordered]@{
        t_sec = [Math]::Round($AtSec, 3)
        working_set_mb = [Math]::Round($ws / $MB, 3)
        private_mb = [Math]::Round($priv / $MB, 3)
        cpu_sec = $cpuRounded
    })
    return $true
}

$startedAt = [DateTimeOffset]::Now
$sw = [System.Diagnostics.Stopwatch]::StartNew()
if (-not (Add-Sample -AtSec 0)) {
    [Console]::remove_CancelKeyPress($cancelHandler)
    Fail "process $targetName (pid $targetPid) exited before the first sample."
}

Write-Output "Sampling $targetName (pid $targetPid) every $IntervalMs ms; press Ctrl+C to stop."

$nextTickMs = [double]$IntervalMs
$stopAfterMs = 0.0
if ($StopAfterSeconds -gt 0) { $stopAfterMs = $StopAfterSeconds * 1000.0 }
$stopReason = ''
try {
    while ($true) {
        if ([BornCutBenchCancel]::Requested) { $stopReason = 'ctrl+c'; break }
        $nowMs = $sw.Elapsed.TotalMilliseconds
        if ($stopAfterMs -gt 0 -and $nowMs -ge $stopAfterMs) { $stopReason = 'stop-after-seconds'; break }
        $targetMs = $nextTickMs
        if ($stopAfterMs -gt 0 -and $stopAfterMs -lt $targetMs) { $targetMs = $stopAfterMs }
        $waitMs = $targetMs - $nowMs
        if ($waitMs -gt 0) {
            # Short slices keep Ctrl+C and stop checks responsive between samples.
            $slice = [Math]::Min(100.0, $waitMs)
            Start-Sleep -Milliseconds ([int][Math]::Ceiling($slice))
            continue
        }
        if (-not (Add-Sample -AtSec $sw.Elapsed.TotalSeconds)) { $stopReason = 'process-exit'; break }
        $nextTickMs += [double]$IntervalMs
        $afterMs = $sw.Elapsed.TotalMilliseconds
        if ($nextTickMs -le $afterMs) { $nextTickMs = $afterMs + [double]$IntervalMs }
    }
} finally {
    $elapsedSec = $sw.Elapsed.TotalSeconds
    $endedAt = [DateTimeOffset]::Now
    $sw.Stop()
    [Console]::remove_CancelKeyPress($cancelHandler)
}

$sampleCount = $script:samples.Count
$peakWsBytes = [int64]$script:peakWs
$peakPrivBytes = [int64]$script:peakPriv
$peakWsMb = [Math]::Round($peakWsBytes / $MB, 3)
$peakPrivMb = [Math]::Round($peakPrivBytes / $MB, 3)

$cpuDelta = $null
if ($null -ne $script:cpuStart -and $null -ne $script:cpuEnd) {
    $rawDelta = [double]$script:cpuEnd - [double]$script:cpuStart
    if ($rawDelta -ge 0) { $cpuDelta = $rawDelta }
}
$avgCores = $null
if ($null -ne $cpuDelta -and $elapsedSec -gt 0) { $avgCores = $cpuDelta / $elapsedSec }

$startedText = $startedAt.ToString('yyyy-MM-ddTHH:mm:ss.fffzzz', $Inv)
$endedText = $endedAt.ToString('yyyy-MM-ddTHH:mm:ss.fffzzz', $Inv)
$elapsedRounded = [Math]::Round($elapsedSec, 3)

$cpuStartRounded = $null
$cpuEndRounded = $null
$cpuDeltaRounded = $null
$avgCoresRounded = $null
if ($null -ne $script:cpuStart) { $cpuStartRounded = [Math]::Round([double]$script:cpuStart, 3) }
if ($null -ne $script:cpuEnd) { $cpuEndRounded = [Math]::Round([double]$script:cpuEnd, 3) }
if ($null -ne $cpuDelta) { $cpuDeltaRounded = [Math]::Round($cpuDelta, 3) }
if ($null -ne $avgCores) { $avgCoresRounded = [Math]::Round($avgCores, 3) }

$stopText = switch ($stopReason) {
    'ctrl+c' { 'Ctrl+C pressed' }
    'process-exit' { 'process exited' }
    'stop-after-seconds' { "StopAfterSeconds ($StopAfterSeconds s) reached" }
    default { $stopReason }
}

$jsonPath = ''
$mdPath = ''
if ($Json) { $jsonPath = $Json }
if ($Md) { $mdPath = $Md }

$result = [ordered]@{
    tool = 'benchmark_process.ps1'
    schema = 1
    process_name = $targetName
    pid = $targetPid
    started_at = $startedText
    ended_at = $endedText
    stop_reason = $stopReason
    elapsed_sec = $elapsedRounded
    sample_interval_ms = $IntervalMs
    stop_after_sec = $StopAfterSeconds
    sample_count = $sampleCount
    peak_working_set_mb = $peakWsMb
    peak_working_set_bytes = $peakWsBytes
    peak_private_mb = $peakPrivMb
    peak_private_bytes = $peakPrivBytes
    process_cpu_sec = $cpuDeltaRounded
    process_cpu_start_sec = $cpuStartRounded
    process_cpu_end_sec = $cpuEndRounded
    avg_cpu_cores = $avgCoresRounded
    units = 'MB = 1,000,000 bytes (decimal); time = seconds; CPU = Get-Process .CPU (total processor seconds)'
    samples = @($script:samples.ToArray())
}

$writtenJson = ''
$writtenMd = ''
if ($jsonPath) {
    $jsonText = ($result | ConvertTo-Json -Depth 6) + "`n"
    $writtenJson = Write-Utf8NoBom $jsonPath $jsonText
}

if ($mdPath) {
    $cpuText = 'n/a'
    if ($null -ne $cpuDeltaRounded) {
        $cpuText = "$cpuDeltaRounded s ($cpuStartRounded -> $cpuEndRounded s)"
    }
    $avgText = 'n/a'
    if ($null -ne $avgCoresRounded) { $avgText = "$avgCoresRounded cores" }

    $mdLines = New-Object 'System.Collections.Generic.List[string]'
    $mdLines.Add("# Process sample benchmark: $targetName (pid $targetPid)")
    $mdLines.Add('')
    $mdLines.Add('- Tool: `scripts/benchmark_process.ps1` (samples one existing process via `Get-Process -Id` only)')
    $mdLines.Add("- Process: ``$targetName`` (pid $targetPid)")
    $mdLines.Add("- Window: $startedText -> $endedText ($elapsedRounded s)")
    $mdLines.Add("- Stop: $stopText")
    $mdLines.Add("- Samples: $sampleCount every $IntervalMs ms")
    $mdLines.Add("- Peak working set: $peakWsMb MB | Peak private: $peakPrivMb MB")
    $mdLines.Add("- Process CPU: $cpuText | Average: $avgText over elapsed")
    $mdLines.Add('- Units: MB = 1,000,000 bytes (decimal); time in seconds; CPU from `Get-Process .CPU`.')
    $mdLines.Add('- Elapsed is the sampled window (first sample to stop); in interactive use it includes start-click and stop latency (about +/-1 s).')
    $mdLines.Add('')
    $mdLines.Add('## Summary')
    $mdLines.Add('')
    $mdLines.Add('| Process | PID | Stop | Elapsed s | Samples | Peak working set MB | Peak private MB | CPU delta s | Avg CPU cores |')
    $mdLines.Add('| --- | --- | --- | --- | --- | --- | --- | --- | --- |')
    $cpuCell = 'n/a'
    if ($null -ne $cpuDeltaRounded) { $cpuCell = "$cpuDeltaRounded" }
    $avgCell = 'n/a'
    if ($null -ne $avgCoresRounded) { $avgCell = "$avgCoresRounded" }
    $mdLines.Add("| $targetName | $targetPid | $stopText | $elapsedRounded | $sampleCount | $peakWsMb | $peakPrivMb | $cpuCell | $avgCell |")
    $mdLines.Add('')
    $mdLines.Add('## Samples')
    $mdLines.Add('')
    $mdLines.Add('| t s | Working set MB | Private MB | CPU s |')
    $mdLines.Add('| --- | --- | --- | --- |')
    foreach ($s in $script:samples) {
        $cpuCell = 'n/a'
        if ($null -ne $s.cpu_sec) { $cpuCell = "$($s.cpu_sec)" }
        $mdLines.Add("| $($s.t_sec) | $($s.working_set_mb) | $($s.private_mb) | $cpuCell |")
    }
    $writtenMd = Write-Utf8NoBom $mdPath (($mdLines.ToArray() -join "`n") + "`n")
}

Write-Output "summary: $targetName (pid $targetPid) | stop: $stopReason | elapsed $elapsedRounded s | samples $sampleCount every $IntervalMs ms"
$cpuSummary = 'n/a'
if ($null -ne $cpuDeltaRounded) {
    $cpuSummary = "$cpuDeltaRounded s ($cpuStartRounded -> $cpuEndRounded s)"
}
$avgSummary = 'n/a'
if ($null -ne $avgCoresRounded) { $avgSummary = "$avgCoresRounded cores" }
Write-Output "  peak working set $peakWsMb MB | peak private $peakPrivMb MB | CPU delta $cpuSummary | avg $avgSummary"
Write-Output "  window $startedText -> $endedText"
if ($writtenJson) { Write-Output "  json: $writtenJson" }
if ($writtenMd) { Write-Output "  md: $writtenMd" }
exit 0
