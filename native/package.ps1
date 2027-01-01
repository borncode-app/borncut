# Builds the Rust binaries and stages a lean runnable app folder in ..\dist
param(
    [switch]$SkipBuild,
    # Cargo target folder and staging folder; the defaults are native\target and dist.
    [string]$TargetDir = "",
    [string]$DistDir = ""
)

$ErrorActionPreference = "Stop"
$nativeDir = $PSScriptRoot
$repoRoot = Split-Path $nativeDir -Parent

if (-not $TargetDir) { $TargetDir = Join-Path $nativeDir "target" }
if (-not $SkipBuild) {
    Push-Location $nativeDir
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    } finally {
        Pop-Location
    }
}

$releaseDir = Join-Path $targetDir "release"
if (-not $DistDir) { $DistDir = Join-Path $repoRoot "dist" }

$required = @("BornCut.exe", "BornCut-cli.exe")
foreach ($name in $required) {
    if (-not (Test-Path (Join-Path $releaseDir $name))) { throw "$name not found in $releaseDir" }
    # .cargo\config.toml links the C runtime statically; a clean Windows has no VCRUNTIME140.dll.
    $bytes = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Join-Path $releaseDir $name)))
    if ($bytes -match "(?i)(vcruntime|msvcp)\d+[_\d]*\.dll") { throw "$name needs $($Matches[0]), which the installer does not include" }
}

# FFmpeg only: ffprobe is never used (duration and stream info come from ffmpeg.exe itself).
# Order: ffmpeg.exe in the repository root, then ffmpeg.exe on PATH. Only the pinned build is
# shipped (installer\ffmpeg.sha256), and it is checked before dist\ is replaced.
$ffmpeg = Join-Path $repoRoot "ffmpeg.exe"
if (-not (Test-Path $ffmpeg)) {
    $onPath = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
    if ($onPath) { $ffmpeg = $onPath.Source }
}
$pinned = (Get-Content (Join-Path $repoRoot "installer\ffmpeg.sha256") -TotalCount 1).Trim()
if ((Test-Path $ffmpeg) -and (Get-FileHash $ffmpeg -Algorithm SHA256).Hash -ne $pinned) {
    throw "$ffmpeg is not the pinned FFmpeg build; put the one named in docs\build\build-and-release.md in the repository root"
}

if (Test-Path $distDir) { Remove-Item $distDir -Recurse -Force }
New-Item -ItemType Directory -Path $distDir | Out-Null

# Runtime files staged by windows-reactor-setup plus the two executables.
# Only English runtime resources are kept: the app UI is English-only and the
# other locale folders only add install clutter.
$skipTopLevel = @(
    "build", "examples", "incremental", "deps", ".fingerprint",
    "BornCut.exe", "BornCut-cli.exe", "fake-ffmpeg.exe", "fake-ytdlp.exe",
    "Microsoft.Web.WebView2.Core.dll",
    ".cargo-artifact-lock", ".cargo-build-lock", ".cargo-lock", ".windows-reactor-setup.lock"
)
$keepDirs = @("en-us", "Microsoft.UI.Xaml")
Get-ChildItem $releaseDir -Force | ForEach-Object {
    if ($_.Name -in $skipTopLevel) { return }
    if ($_.Name -like "fake-ffmpeg*" -or $_.Name -like "fake-ytdlp*") { return }
    if ($_.PSIsContainer) {
        if ($_.Name -notin $keepDirs) { return }
    } elseif ($_.Extension -in @(".exe", ".pdb", ".d", ".rlib", ".rmeta", ".lib", ".exp")) {
        return
    }
    Copy-Item $_.FullName -Destination (Join-Path $distDir $_.Name) -Recurse -Force
}
foreach ($name in $required) {
    Copy-Item (Join-Path $releaseDir $name) $distDir -Force
}

# Window icon and loading lockups. MSI and portable ZIP both consume this staged tree.
$assetsDir = Join-Path $distDir "assets\brand"
New-Item -ItemType Directory -Path $assetsDir -Force | Out-Null
foreach ($asset in "borncut.ico", "borncut-logo.png", "borncut-light.png") {
    Copy-Item (Join-Path $repoRoot "assets\brand\$asset") $assetsDir -Force
}
Copy-Item (Join-Path $repoRoot "installer\licenses\*") $distDir -Force
Copy-Item (Join-Path $repoRoot "README.md") $distDir -Force

# yt-dlp.exe / qjs.exe are never bundled; the app downloads them on demand into its local data
# folder.
if (Test-Path $ffmpeg) {
    Copy-Item $ffmpeg (Join-Path $distDir "ffmpeg.exe") -Force
} else {
    Write-Warning "ffmpeg.exe not found; copy one into the repository root or dist before installing"
}

$total = (Get-ChildItem $distDir -Recurse -File | Measure-Object Length -Sum).Sum
$files = (Get-ChildItem $distDir -Recurse -File | Measure-Object).Count
Write-Host ("Staged {0} files, {1:N1} MB -> {2}" -f $files, ($total / 1MB), $distDir) -ForegroundColor Green
