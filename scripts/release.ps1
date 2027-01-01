# Builds, tests and packages a release from this checkout. Nothing is installed, pushed or uploaded.
#
#   scripts\release.ps1 [-Jobs 2] [-NoLaunch]
#
# Needs the pinned ffmpeg.exe in the repository root (installer\ffmpeg.sha256) and
# BornCut-FFmpeg-source.zip in the repository root (or dist\).
# Output: dist-X.Y.Z\ and release-X.Y.Z\ (MSI, portable zip, FFmpeg source zip, SHA256SUMS.txt).
param([int]$Jobs = 2, [switch]$NoLaunch)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

function Assert([bool]$ok, [string]$message) { if (-not $ok) { throw "release: $message" } }
function Hash($path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }
# Relative path -> SHA-256 of every file under a folder.
function Get-Tree($root) {
    $full = (Resolve-Path -LiteralPath $root).Path
    $map = @{}
    Get-ChildItem -LiteralPath $full -Recurse -File -Force | ForEach-Object {
        $map[$_.FullName.Substring($full.Length + 1)] = Hash $_.FullName
    }
    $map
}
function Assert-SameTree($expected, $actual, [string]$what) {
    $names = @($expected.Keys) + @($actual.Keys) | Sort-Object -Unique
    $bad = @($names | Where-Object { $expected[$_] -ne $actual[$_] })
    Assert ($bad.Count -eq 0) "$what differs from the staged folder: $($bad -join ', ')"
}

# ---- 1. Clean sources and one version everywhere.
Set-Location $repo
$dirty = @(git status --porcelain --untracked-files=all -- native |
        Where-Object { $_.Substring(3) -ne 'native/crates/gui/examples/playback_probe.rs' })
Assert ($LASTEXITCODE -eq 0) 'git status failed'
Assert ($dirty.Count -eq 0) "native\ has uncommitted changes:`n$($dirty -join "`n")"

$manifest = Get-Content native\Cargo.toml -Raw
Assert ($manifest -match '(?ms)\[workspace\.package\].*?^version\s*=\s*"(\d+\.\d+\.\d+)"') 'no workspace version'
$version = $Matches[1]
& pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\check-release.ps1
Assert ($LASTEXITCODE -eq 0) 'version check failed'

$notices = Get-Content installer\licenses\THIRD-PARTY-NOTICES.txt -Raw
$crates = cargo tree --manifest-path native\Cargo.toml --locked -e normal,no-proc-macro --target x86_64-pc-windows-msvc --prefix none -f '{p}' -p borncut-gui -p borncut-cli
Assert ($LASTEXITCODE -eq 0) 'cargo tree failed'
foreach ($line in $crates) {
    $name, $crateVersion = ($line -replace ' \(.*$', '') -split ' v'
    if (-not $name -or $name -like 'borncut*') { continue }
    Assert ($notices.Contains("$name $crateVersion |")) "THIRD-PARTY-NOTICES.txt does not list $name $crateVersion"
}

$sourceZip = Join-Path $repo 'BornCut-FFmpeg-source.zip'
if (-not (Test-Path -LiteralPath $sourceZip -PathType Leaf)) {
    $sourceZip = Join-Path $repo 'dist\BornCut-FFmpeg-source.zip'
}
Assert (Test-Path -LiteralPath $sourceZip -PathType Leaf) 'BornCut-FFmpeg-source.zip not found in the repository root or dist\'
& pwsh -NoProfile -ExecutionPolicy Bypass -File tools\lean-ffmpeg\verify-source-bundle.ps1 -Path $sourceZip
Assert ($LASTEXITCODE -eq 0) 'corresponding-source bundle verification failed'

$dist = Join-Path $repo "dist-$version"
$out = Join-Path $repo "release-$version"
$work = Join-Path $repo 'test-output\release'
foreach ($folder in $out, $work) { if (Test-Path $folder) { Remove-Item $folder -Recurse -Force } }
New-Item -ItemType Directory -Force $out, $work | Out-Null
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'   # inherited by cargo, rustc and WiX

# ---- 2. Test and build from a neutral path, so no user folder ends up in the binaries.
# --remap-path-prefix covers file!() and panic locations; env!("CARGO_MANIFEST_DIR") is only
# neutral when cargo itself runs from a neutral folder, hence the junction.
$neutral = Join-Path $env:PUBLIC "borncut-build-$PID"
$source = Join-Path $neutral 'src'
New-Item -ItemType Directory -Force $neutral | Out-Null
New-Item -ItemType Junction -Path $source -Target $repo | Out-Null
$previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    Set-Location $source
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    # The last matching prefix wins, so the general one comes first.
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        '-Ctarget-feature=+crt-static'
        "--remap-path-prefix=$($env:USERPROFILE)=home"
        "--remap-path-prefix=$cargoHome=cargo"
        "--remap-path-prefix=$(rustc --print sysroot)=rust"
        "--remap-path-prefix=$source=borncut"
    ) -join [char]0x1f

    & pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\run_isolated.ps1 -DataDir test-output\release\test-data `
        -Command "cargo test --workspace --locked -j $Jobs --manifest-path native/Cargo.toml; exit `$LASTEXITCODE"
    Assert ($LASTEXITCODE -eq 0) 'tests failed'

    # Only the two bins, with no features: examples (playback_probe) and pointer-probe stay out.
    cargo build --release --locked -j $Jobs --manifest-path native\Cargo.toml -p borncut-gui -p borncut-cli --bins
    Assert ($LASTEXITCODE -eq 0) 'release build failed'
    $built = @{}
    foreach ($name in 'BornCut.exe', 'BornCut-cli.exe') { $built[$name] = Hash "native\target\release\$name" }

    # ---- 3. Stage.
    & .\native\package.ps1 -SkipBuild -DistDir (Join-Path $source "dist-$version")
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags
    Set-Location $repo
    [IO.Directory]::Delete($source)    # removes the junction only
    [IO.Directory]::Delete($neutral)
}

foreach ($name in $built.Keys) {
    Assert ((Hash (Join-Path $dist $name)) -eq $built[$name]) "staged $name is not the built one"
    $info = (Get-Item (Join-Path $dist $name)).VersionInfo
    Assert ($info.ProductVersion -eq "$version.0" -and $info.FileVersion -eq "$version.0") "$name properties say '$($info.ProductVersion)'"
}
$exes = @(Get-ChildItem $dist -Recurse -Filter *.exe | ForEach-Object Name | Sort-Object)
Assert (($exes -join ',') -eq 'BornCut-cli.exe,BornCut.exe,ffmpeg.exe') "unexpected executables: $($exes -join ', ')"

# Nothing personal, and no test-only build, in what ships. ffmpeg.exe is the pinned upstream file.
$private = @($env:USERNAME, (git config user.email), (git config user.name)) | Where-Object { $_ -and $_.Length -ge 4 }
foreach ($file in Get-ChildItem $dist -Recurse -File | Where-Object Name -ne 'ffmpeg.exe') {
    $bytes = [IO.File]::ReadAllBytes($file.FullName)
    $texts = [Text.Encoding]::Latin1.GetString($bytes), [Text.Encoding]::Unicode.GetString($bytes)
    foreach ($word in $private) {
        foreach ($text in $texts) {
            Assert ($text.IndexOf($word, [StringComparison]::OrdinalIgnoreCase) -lt 0) "$($file.Name) contains personal data"
        }
    }
    if ($file.Name -eq 'BornCut.exe') { Assert (-not $texts[0].Contains('BORNCUT_UI_SCALE')) 'BornCut.exe was built with pointer-probe' }
}

# ---- 4. Run the staged app as a clean PC would: another folder with spaces and Thai letters,
# an empty data folder, and no developer tools or FFmpeg on PATH. It must open and close cleanly.
if ($NoLaunch) {
    Write-Warning 'launch check skipped (-NoLaunch)'
} else {
    $clean = Join-Path $work 'clean PC ทดสอบ โฟลเดอร์'
    $app = Join-Path $clean 'App'
    $data = Join-Path $clean 'data'
    New-Item -ItemType Directory -Force $data | Out-Null
    Copy-Item $dist $app -Recurse
    $previousPath = $env:PATH
    $previousData = $env:BORNCUT_DATA_DIR
    try {
        $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
        $env:BORNCUT_DATA_DIR = $data
        $cliVersion = & (Join-Path $app 'BornCut-cli.exe') --version
        Assert ($LASTEXITCODE -eq 0 -and "$cliVersion" -eq "BornCut-cli $version") "BornCut-cli --version said '$cliVersion'"
        $process = Start-Process (Join-Path $app 'BornCut.exe') -WorkingDirectory $app -PassThru
        $null = $process.Handle
        try {
            $deadline = (Get-Date).AddSeconds(30)
            do { Start-Sleep -Milliseconds 250; $process.Refresh() } until ($process.HasExited -or $process.MainWindowTitle -or (Get-Date) -gt $deadline)
            Assert (-not $process.HasExited) "BornCut exited at start with code $($process.ExitCode)"
            Assert ($process.MainWindowTitle -eq 'BornCut') "unexpected window title '$($process.MainWindowTitle)'"
            Start-Sleep -Seconds 5
            & (Join-Path $repo 'scripts\capture-window.ps1') -Mode print -ProcessId $process.Id -Out (Join-Path $work 'clean-start.png')
            Assert ($process.CloseMainWindow()) 'the window did not take the close request'
            Assert ($process.WaitForExit(30000)) 'BornCut did not close'
            Assert ($process.ExitCode -eq 0) "BornCut closed with code $($process.ExitCode)"
        } finally {
            if (-not $process.HasExited) { $process.Kill() }
        }
    } finally {
        $env:PATH = $previousPath
        $env:BORNCUT_DATA_DIR = $previousData
    }
    Assert-SameTree (Get-Tree $dist) (Get-Tree $app) 'the app folder after a run'
}

# ---- 5. MSI, portable zip, checksums.
$staged = Get-Tree $dist
& .\installer\build-msi.ps1 -DistDir $dist -OutDir (Join-Path $work 'wix')
$msi = Join-Path $out "BornCut-$version-Setup.msi"
Copy-Item (Join-Path $work 'wix\BornCut-Setup.msi') $msi

$installer = New-Object -ComObject WindowsInstaller.Installer
$database = $installer.OpenDatabase($msi, 0)
function Get-MsiProperty([string]$name) {
    $view = $database.OpenView("SELECT Value FROM Property WHERE Property='$name'")
    $null = $view.Execute()
    $row = $view.Fetch()
    if ($row) { $row.StringData(1) }
    $null = $view.Close()
}
Assert ((Get-MsiProperty 'ProductVersion') -eq $version) 'MSI ProductVersion differs'
Assert ((Get-MsiProperty 'UpgradeCode') -eq '{43211B8A-FCC2-4AFC-AF0E-3D37A520267B}') 'MSI UpgradeCode changed'
Assert (-not (Get-MsiProperty 'ALLUSERS')) 'MSI is not per-user'
[void][Runtime.InteropServices.Marshal]::ReleaseComObject($database)
[void][Runtime.InteropServices.Marshal]::ReleaseComObject($installer)
[GC]::Collect(); [GC]::WaitForPendingFinalizers()

# Administrative extraction unpacks the files; it does not install.
$extract = Join-Path $work 'msi-extract'
$admin = Start-Process msiexec.exe -ArgumentList "/a `"$msi`" /qn TARGETDIR=`"$extract`"" -Wait -PassThru
Assert ($admin.ExitCode -eq 0) "msiexec /a failed with $($admin.ExitCode)"
$extracted = Get-ChildItem $extract -Recurse -Filter BornCut.exe | Select-Object -First 1
Assert ($null -ne $extracted) 'BornCut.exe is not in the extracted MSI'
Assert-SameTree $staged (Get-Tree $extracted.DirectoryName) 'the MSI'

$zip = Join-Path $out "BornCut-$version-win-x64-portable.zip"
$folder = Join-Path $work "zip\BornCut-$version"
New-Item -ItemType Directory -Force (Split-Path $folder) | Out-Null
Copy-Item $dist $folder -Recurse
Compress-Archive -Path $folder -DestinationPath $zip -CompressionLevel Optimal
Expand-Archive $zip (Join-Path $work 'zip-check')
Assert-SameTree $staged (Get-Tree (Join-Path $work "zip-check\BornCut-$version")) 'the zip'

$releaseSource = Join-Path $out 'BornCut-FFmpeg-source.zip'
Copy-Item -LiteralPath $sourceZip -Destination $releaseSource -Force

$sums = foreach ($file in $msi, $zip, $releaseSource) { "$((Hash $file).ToLower())  $(Split-Path $file -Leaf)" }
[IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"))

"release: $version ready"
foreach ($file in (Join-Path $dist 'BornCut.exe'), (Join-Path $dist 'BornCut-cli.exe'), $msi, $zip, $releaseSource) {
    '{0}  {1,12:N0} bytes  {2}' -f (Hash $file), (Get-Item $file).Length, $file
}
