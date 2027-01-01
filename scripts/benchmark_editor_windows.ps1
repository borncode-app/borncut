param(
    [Parameter(Mandatory)][string]$Project,
    [string]$BornCutProbe,
    [string]$MltRoot,
    [string]$GesRoot,
    [switch]$MltRealtime,
    [Parameter(Mandatory)][string]$Output,
    [int]$Runs = 3,
    [double]$Seconds = 60
)

$ErrorActionPreference = 'Stop'
$Project = (Resolve-Path $Project).Path
$arms = @()
if ($BornCutProbe) { $BornCutProbe = (Resolve-Path $BornCutProbe).Path; $arms += 'borncut' }
if ($MltRoot) {
    $MltRoot = (Resolve-Path $MltRoot).Path
    if ($MltRealtime) { $arms += 'mlt-realtime' } else { $arms += 'mlt' }
} elseif ($MltRealtime) {
    throw '-MltRealtime requires -MltRoot.'
}
if ($GesRoot) { $GesRoot = (Resolve-Path $GesRoot).Path; $arms += 'ges' }
if (!$arms.Count) { throw 'Select at least one engine.' }
$Python = (Get-Command python.exe).Source
$Adapter = Join-Path $PSScriptRoot 'editor_benchmark.py'
$GesAdapter = Join-Path $PSScriptRoot 'benchmark_editor_ges.py'
$Output = [IO.Path]::GetFullPath($Output)
$TestOutput = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../test-output'))
if (!$Output.StartsWith("$TestOutput\", [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Output must be a new directory under the repository test-output.'
}
if (Test-Path $Output) { throw "Output already exists: $Output" }
New-Item -ItemType Directory $Output | Out-Null
$oldData = $env:BORNCUT_DATA_DIR

function Invoke-Arm($Arm, $Label, $Duration) {
    $run = (New-Item -ItemType Directory (Join-Path $Output "$Label-$Arm")).FullName
    $env:BORNCUT_DATA_DIR = (New-Item -ItemType Directory (Join-Path $run 'data')).FullName
    if ($Arm -eq 'borncut') {
        $exe = $BornCutProbe
        $arguments = "`"$Project`" $Duration"
    } elseif ($Arm -in 'mlt', 'mlt-realtime') {
        $exe = $Python
        $arguments = "-B `"$Adapter`" `"$Project`" `"$run\graph`" --mlt `"$MltRoot`" --seconds $Duration"
        if ($Arm -eq 'mlt-realtime') { $arguments += ' --realtime-mlt' }
    } else {
        $exe = $Python
        $arguments = "-B `"$GesAdapter`" `"$Project`" `"$GesRoot`" `"$run\graph`" --seconds $Duration --registry `"$Output\gst-registry.bin`""
    }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process $exe -ArgumentList $arguments -NoNewWindow -PassThru `
        -RedirectStandardOutput "$run/stdout.txt" -RedirectStandardError "$run/stderr.txt"
    $process.Id | Set-Content "$run/pid.txt"
    $samples = while (!$process.HasExited) {
        $process.Refresh()
        [pscustomobject]@{
            elapsed_ms = $timer.ElapsedMilliseconds
            cpu_s = $process.CPU
            working_bytes = $process.WorkingSet64
            private_bytes = $process.PrivateMemorySize64
        }
        Start-Sleep -Milliseconds 250
    }
    $samples | Export-Csv "$run/root-process.csv" -NoTypeInformation
    "pid=$($process.Id) exit=$($process.ExitCode) wall_ms=$($timer.ElapsedMilliseconds)" |
        Set-Content "$run/process.txt"
    Write-Host "$Label $Arm exit=$($process.ExitCode)"
    return $process.ExitCode
}

$failures = 0
try {
    foreach ($arm in $arms) {
        if ((Invoke-Arm $arm warmup 2) -ne 0) { $failures++ }
    }
    for ($index = 1; $index -le $Runs; $index++) {
        $order = @(for ($offset = 0; $offset -lt $arms.Count; $offset++) {
            $arms[($index - 1 + $offset) % $arms.Count]
        })
        foreach ($arm in $order) {
            if ((Invoke-Arm $arm $index $Seconds) -ne 0) { $failures++ }
        }
    }
} finally {
    $env:BORNCUT_DATA_DIR = $oldData
}
if ($failures) { throw "$failures benchmark runs failed; see $Output" }
