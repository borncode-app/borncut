param(
    [Parameter(Mandatory)][int]$RunnerPid,
    [Parameter(Mandatory)][string]$Output
)

$ErrorActionPreference = 'Stop'
if (Test-Path $Output) { throw "Output already exists: $Output" }
$paths = @('\GPU Process Memory(*)\Dedicated Usage', '\GPU Process Memory(*)\Shared Usage')
while (Get-Process -Id $RunnerPid -ErrorAction SilentlyContinue) {
    $targets = Get-CimInstance Win32_Process -Filter "ParentProcessId=$RunnerPid" |
        Where-Object Name -ne 'conhost.exe'
    if ($targets) {
        $counter = Get-Counter -Counter $paths -ErrorAction SilentlyContinue
        foreach ($target in $targets) {
            $instances = $counter.CounterSamples |
                Where-Object InstanceName -Like "pid_$($target.ProcessId)_*"
            [pscustomobject]@{
                utc = [DateTime]::UtcNow.ToString('o')
                pid = $target.ProcessId
                dedicated_bytes = ($instances | Where-Object Path -Like '*dedicated usage' |
                    Measure-Object CookedValue -Sum).Sum
                shared_bytes = ($instances | Where-Object Path -Like '*shared usage' |
                    Measure-Object CookedValue -Sum).Sum
                counter_instances = @($instances).Count
            } | Export-Csv $Output -NoTypeInformation -Append
        }
    }
    Start-Sleep -Milliseconds 950
}
