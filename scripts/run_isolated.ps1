# Runs a BornCut test (an exe under native\target, a script, or a command) against an isolated
# data folder and proves the user's real profile did not change because of it.
#
#   scripts\run_isolated.ps1 -Exe native\target\release\BornCut.exe -Arguments @('--x')
#   scripts\run_isolated.ps1 -Script test-output\next9\gui-check.ps1
#   scripts\run_isolated.ps1 -Command 'cargo test --manifest-path native/Cargo.toml -p borncut-core'
#
# Exit codes: 0 ok (or differences that cannot be attributed to this run, reported loudly),
#             1 the test changed the real profile, 2 bad arguments, else the child's exit code.
[CmdletBinding(DefaultParameterSetName = 'Exe')]
param(
    [Parameter(ParameterSetName = 'Exe', Mandatory = $true)][string]$Exe,
    [Parameter(ParameterSetName = 'Exe')][string[]]$Arguments = @(),
    [Parameter(ParameterSetName = 'Script', Mandatory = $true)][string]$Script,
    [Parameter(ParameterSetName = 'Command', Mandatory = $true)][string]$Command,
    [string]$DataDir,
    [int]$TimeoutSec = 900,
    # Self-test only: watch these folders instead of the real profile (must be under test-output).
    [string[]]$ProfileRoots
)
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$testOutput = Join-Path $repo 'test-output'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$runDir = Join-Path $testOutput "runs\$stamp"

function Fail([string]$message, [int]$code = 2) {
    [Console]::Error.WriteLine("run_isolated: $message")
    exit $code
}

# ---- 1. Validate the run before anything starts.
if ($PSCmdlet.ParameterSetName -eq 'Exe') {
    $exePath = [IO.Path]::GetFullPath((Join-Path $repo $Exe))
    $buildRoot = [IO.Path]::GetFullPath((Join-Path $repo 'native\target'))
    if (-not $exePath.StartsWith($buildRoot + '\', [StringComparison]::OrdinalIgnoreCase)) {
        Fail "only exes under native\target are tested here; refusing '$exePath' (dist folders are for the user)"
    }
    if (-not (Test-Path $exePath -PathType Leaf)) { Fail "exe not found: $exePath" }
}

if (-not $DataDir) { $DataDir = Join-Path $runDir 'data' }
# Join-Path would glue an absolute folder onto the repo path, so only relative folders are joined.
$dataFull = if ([IO.Path]::IsPathRooted($DataDir)) {
    [IO.Path]::GetFullPath($DataDir)
} else {
    [IO.Path]::GetFullPath((Join-Path $repo $DataDir))
}
$testFull = [IO.Path]::GetFullPath($testOutput) + '\'
if (-not $dataFull.StartsWith($testFull, [StringComparison]::OrdinalIgnoreCase)) {
    Fail "BORNCUT_DATA_DIR must be under test-output: '$dataFull'"
}
New-Item -ItemType Directory -Force $dataFull | Out-Null
New-Item -ItemType Directory -Force $runDir | Out-Null

# ---- 2. Real profile snapshot: relative path -> length, last write, and SHA-256 for small files.
$realRoots = @()
if ($ProfileRoots) {
    foreach ($root in $ProfileRoots) {
        $full = [IO.Path]::GetFullPath($root)
        if (-not $full.StartsWith([IO.Path]::GetFullPath($testOutput) + '\', [StringComparison]::OrdinalIgnoreCase)) {
            Fail "-ProfileRoots is a self-test hook and must be under test-output: '$full'"
        }
        $realRoots += $full
    }
} else {
    foreach ($var in 'APPDATA', 'LOCALAPPDATA') {
        $base = [Environment]::GetEnvironmentVariable($var)
        if ($base) { $realRoots += (Join-Path $base 'BornCut') }
    }
}
$hashLimit = 4MB

function Get-Snapshot {
    $map = @{}
    foreach ($root in $realRoots) {
        if (-not (Test-Path $root)) { continue }
        Get-ChildItem $root -Recurse -File -Force | ForEach-Object {
            $rel = $_.FullName.Substring($root.Length)
            $key = (Split-Path $root -Leaf) + $rel
            $hash = if ($_.Length -le $hashLimit) { (Get-FileHash $_.FullName -Algorithm SHA256).Hash } else { '-' }
            $map[$key] = "{0}|{1}|{2}" -f $_.Length, $_.LastWriteTimeUtc.Ticks, $hash
        }
    }
    return $map
}

# BornCut processes that were running before this run are the user's own.
$userPids = @(Get-Process BornCut -ErrorAction SilentlyContinue | ForEach-Object Id)
$before = Get-Snapshot
"run_isolated: data folder  $dataFull"
"run_isolated: real profile $($before.Count) files before the run"
$runningNow = @(Get-CimInstance Win32_Process -Filter "Name='BornCut.exe'" -ErrorAction SilentlyContinue)
"run_isolated: BornCut already running before this run: $(if ($runningNow) { ($runningNow | ForEach-Object { "pid $($_.ProcessId) $($_.ExecutablePath)" }) -join '; ' } else { 'none' })"

# ---- 3. Run the test with the isolated folder set for the whole child process tree.
$previous = $env:BORNCUT_DATA_DIR
$env:BORNCUT_DATA_DIR = $dataFull
$exitCode = 0
$ours = @()
try {
    switch ($PSCmdlet.ParameterSetName) {
        'Exe' {
            $proc = Start-Process -FilePath $exePath -ArgumentList $Arguments -PassThru
            $ours += $proc.Id
            if (-not $proc.WaitForExit($TimeoutSec * 1000)) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                $exitCode = 124
                [Console]::Error.WriteLine("run_isolated: timed out after $TimeoutSec s; killed our process $($proc.Id)")
            } else {
                $exitCode = $proc.ExitCode
            }
        }
        'Script' {
            & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repo $Script)
            $exitCode = $LASTEXITCODE
        }
        'Command' {
            & pwsh -NoProfile -Command $Command
            $exitCode = $LASTEXITCODE
        }
    }
} finally {
    $env:BORNCUT_DATA_DIR = $previous
}

# ---- 4. Compare the real profile after the run.
$after = Get-Snapshot
$added = @($after.Keys | Where-Object { -not $before.ContainsKey($_) })
$removed = @($before.Keys | Where-Object { -not $after.ContainsKey($_) })
$changed = @($after.Keys | Where-Object { $before.ContainsKey($_) -and $before[$_] -ne $after[$_] })
$diff = @()
$diff += $added | ForEach-Object { "+ $_" }
$diff += $removed | ForEach-Object { "- $_" }
$diff += $changed | ForEach-Object { "~ $_" }

$newUserPids = @(Get-Process BornCut -ErrorAction SilentlyContinue | ForEach-Object Id | Where-Object { $_ -notin $userPids })
$diffFile = Join-Path $runDir 'profile-diff.txt'
$diff | Set-Content -Encoding UTF8 $diffFile

"run_isolated: real profile $($after.Count) files after the run; child exit code $exitCode"
if ($diff.Count -eq 0) {
    'run_isolated: real profile unchanged'
} elseif ($userPids.Count -gt 0) {
    # The user's own BornCut was running: its writes are not this run's. Report, do not blame.
    [Console]::Error.WriteLine("run_isolated: NOT ATTRIBUTED - $($diff.Count) change(s) in the real profile while the user's BornCut (pid $($userPids -join ', ')) was running. Listed in $diffFile")
    $diff | Select-Object -First 40 | ForEach-Object { "  $_" }
} else {
    [Console]::Error.WriteLine("run_isolated: FAIL - the test changed $($diff.Count) file(s) in the real profile. Listed in $diffFile")
    $diff | Select-Object -First 40 | ForEach-Object { "  $_" }
    exit 1
}
exit $exitCode
