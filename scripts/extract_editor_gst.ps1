param(
    [Parameter(Mandatory)][string]$Msi,
    [Parameter(Mandatory)][string]$Output,
    [Parameter(Mandatory)][string]$SevenZip
)
$ErrorActionPreference = 'Stop'
$Msi = (Resolve-Path $Msi).Path
$SevenZip = (Resolve-Path $SevenZip).Path
$Output = [IO.Path]::GetFullPath($Output)
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../test-output'))
if (!$Output.StartsWith("$root\", [StringComparison]::OrdinalIgnoreCase) -or (Test-Path $Output)) {
    throw 'Use a new extraction directory under test-output.'
}
$release = 'https://gstreamer.freedesktop.org/data/pkg/windows/1.26.11/msvc/gstreamer-1.0-msvc-x86_64-1.26.11.msi'
$checksum = curl.exe -fLsS --proto '=https' "$release.sha256sum"
if ($LASTEXITCODE -or ($checksum -split '\s+')[0] -ne (Get-FileHash $Msi).Hash) {
    throw 'Publisher checksum verification failed.'
}
$runtime = (New-Item -ItemType Directory "$Output/runtime" -Force).FullName
$cab = (New-Item -ItemType Directory "$Output/cab").FullName
$payload = (New-Item -ItemType Directory "$Output/payload").FullName
$checksum | Set-Content "$Output/publisher-sha256.txt"
& $SevenZip e $Msi '-i!*.cab' "-o$cab" -y
if ($LASTEXITCODE) { throw 'MSI cabinet extraction failed.' }
foreach ($archive in Get-ChildItem $cab -Filter '*.cab') {
    & $SevenZip e $archive.FullName "-o$payload" -y
    if ($LASTEXITCODE) { throw "Cabinet extraction failed: $archive" }
}

$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase($Msi, 0)
function Leaf($Value) {
    $name = (($Value -split ':')[0] -split '\|')[-1]
    if ($name -ne '.' -and ($name -in @('', '..') -or
        $name.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0)) {
        throw "Unsafe MSI path component: $Value"
    }
    return $name
}
$parents = @{}
$names = @{}
$view = $db.OpenView('SELECT `Directory`,`Directory_Parent`,`DefaultDir` FROM `Directory`')
$view.Execute()
while ($row = $view.Fetch()) {
    $parents[$row.StringData(1)] = $row.StringData(2)
    $names[$row.StringData(1)] = Leaf $row.StringData(3)
}
$destinations = @{ SDKROOTDIR = $runtime }
function Destination($Id) {
    if ($destinations.ContainsKey($Id)) { return $destinations[$Id] }
    if (!$Id -or !$parents[$Id]) { return $null }
    $parent = Destination $parents[$Id]
    if (!$parent) { return $null }
    $destinations[$Id] = Join-Path $parent $names[$Id]
    return $destinations[$Id]
}
$components = @{}
$view = $db.OpenView('SELECT `Component`,`Directory_` FROM `Component`')
$view.Execute()
while ($row = $view.Fetch()) {
    $components[$row.StringData(1)] = Destination $row.StringData(2)
}
$view = $db.OpenView('SELECT `File`,`Component_`,`FileName`,`FileSize` FROM `File`')
$view.Execute()
$rows = while ($row = $view.Fetch()) {
    $target = $components[$row.StringData(2)]
    if (!$target) { continue }
    $source = Join-Path $payload (Leaf $row.StringData(1))
    $dest = Join-Path $target (Leaf $row.StringData(3))
    if ((Get-Item -LiteralPath $source).Length -ne $row.IntegerData(4)) {
        throw "Invalid payload size: $source"
    }
    if (Test-Path -LiteralPath $dest) {
        if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $dest).Hash) {
            throw "Conflicting payload mapping: $source -> $dest"
        }
        continue
    }
    New-Item -ItemType Directory $target -Force | Out-Null
    Copy-Item -LiteralPath $source -Destination $dest
    [pscustomobject]@{ relative_path = [IO.Path]::GetRelativePath($runtime, $dest); bytes = $row.IntegerData(4) }
}
$rows | Export-Csv "$Output/runtime-files.csv" -NoTypeInformation
"$($rows.Count) files at $runtime"
