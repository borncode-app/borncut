param(
    [Parameter(Mandatory = $true)]
    [string]$Path
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$tools = @(
    "app-third-party-notices.txt",
    "build.sh",
    "Dockerfile",
    "THIRD-PARTY.md",
    "extract-mingw-doc.sh",
    "make-notices.py",
    "make-source-bundle.py",
    "notice-sources.txt",
    "notice_common.py",
    "scan-notice-sources.py",
    "smoke-test.ps1",
    "verify-source-bundle.ps1"
)
$upstream = @(
    "sources/ffmpeg-9.1.tar.xz",
    "sources/dav1d-6c7bee685677fd997a431302be4fea8ea4017606.tar.gz",
    "sources/nv-codec-headers-88fee5c37318c991a8762d423530f91681e32e3a.tar.gz",
    "sources/x264-31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz",
    "sources/zlib-da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz",
    "sources/lame-3.100.tar.gz"
)
$debian = @(
    "sources/gcc-14_14.2.0.orig.tar.gz",
    "sources/gcc-14_14.2.0-19.debian.tar.xz",
    "sources/gcc-14_14.2.0-19.dsc",
    "sources/gcc-mingw-w64_27.tar.xz",
    "sources/gcc-mingw-w64_27.dsc",
    "sources/mingw-w64_12.0.0.orig.tar.bz2",
    "sources/mingw-w64_12.0.0-5.debian.tar.xz",
    "sources/mingw-w64_12.0.0-5.dsc"
)

$expected = New-Object 'System.Collections.Generic.List[string]'
$expected.Add("README.md")
$expected.Add("SHA256SUMS.txt")
foreach ($name in $tools) { $expected.Add("tools/lean-ffmpeg/$name") }
$expected.Add("installer/licenses/FFMPEG-COPYING.GPLv2.txt")
$expected.Add("installer/licenses/THIRD-PARTY-NOTICES.txt")
foreach ($name in $upstream) { $expected.Add($name) }
foreach ($name in $debian) { $expected.Add($name) }

if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
    throw "Source bundle not found: $Path"
}
$resolved = (Resolve-Path -LiteralPath $Path).Path

$archive = [System.IO.Compression.ZipFile]::OpenRead($resolved)
try {
    $entries = @{}
    foreach ($entry in $archive.Entries) {
        $name = $entry.FullName.Replace('\', '/')
        if ($name.EndsWith('/')) { throw "Source bundle contains unexpected directory entry: $name" }
        if ($entries.ContainsKey($name)) {
            throw "Duplicate entry in source bundle: $name"
        }
        $entries[$name] = $entry
    }
    foreach ($name in $expected) {
        if (-not $entries.ContainsKey($name)) {
            throw "Source bundle is missing required entry: $name"
        }
        if ($entries[$name].Length -le 0) {
            throw "Source bundle entry is empty: $name"
        }
    }
    foreach ($name in $entries.Keys) {
        if (-not ($expected -contains $name)) {
            throw "Source bundle contains unexpected entry: $name"
        }
    }

    $sumsEntry = $entries["SHA256SUMS.txt"]
    $reader = New-Object System.IO.StreamReader($sumsEntry.Open(), [System.Text.Encoding]::UTF8)
    try {
        $sumsText = $reader.ReadToEnd()
    } finally {
        $reader.Dispose()
    }
    if ([string]::IsNullOrWhiteSpace($sumsText)) {
        throw "SHA256SUMS.txt is empty"
    }

    $listed = @{}
    foreach ($line in ($sumsText -split "`r?`n")) {
        if ($line.Trim() -eq "") { continue }
        $match = [regex]::Match($line, '^([0-9a-fA-F]{64}) [ *](.+)$')
        if (-not $match.Success) {
            throw "Malformed SHA256SUMS.txt line: $line"
        }
        $hash = $match.Groups[1].Value.ToLowerInvariant()
        $name = $match.Groups[2].Value
        if ($name -eq "SHA256SUMS.txt") {
            throw "SHA256SUMS.txt must not list itself"
        }
        if ($listed.ContainsKey($name)) {
            throw "Duplicate SHA256SUMS.txt entry: $name"
        }
        $listed[$name] = $hash
    }

    foreach ($name in $expected) {
        if ($name -eq "SHA256SUMS.txt") { continue }
        if (-not $listed.ContainsKey($name)) {
            throw "SHA256SUMS.txt is missing expected file: $name"
        }
    }
    foreach ($name in $listed.Keys) {
        if (-not ($expected -contains $name)) {
            throw "SHA256SUMS.txt lists unexpected file: $name"
        }
        $stream = $entries[$name].Open()
        try {
            $sha = [System.Security.Cryptography.SHA256]::Create()
            try {
                $actualBytes = $sha.ComputeHash($stream)
            } finally {
                $sha.Dispose()
            }
        } finally {
            $stream.Dispose()
        }
        $actual = ([System.BitConverter]::ToString($actualBytes) -replace '-', '').ToLowerInvariant()
        if ($actual -ne $listed[$name]) {
            throw "SHA-256 mismatch for ${name}: expected $($listed[$name]), got $actual"
        }
    }
    Write-Host "Verified source bundle: $resolved ($($expected.Count) files)"
} finally {
    $archive.Dispose()
}
