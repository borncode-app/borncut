param(
    [Parameter(Mandatory = $true)]
    [string]$Ffmpeg,
    [string]$StockFfmpeg = ""
)

$ErrorActionPreference = "Stop"
$ffmpeg = (Resolve-Path -LiteralPath $Ffmpeg).Path
$work = Join-Path ([IO.Path]::GetTempPath()) ("borncut-lean-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work -Force | Out-Null

$script:Passed = 0
$script:Failed = 0
$script:Skipped = 0

function Assert-Check {
    param([bool]$Condition, [string]$Name)
    if ($Condition) {
        $script:Passed++
        Write-Host "[PASS] $Name"
    } else {
        $script:Failed++
        Write-Host "[FAIL] $Name"
    }
}

function Invoke-Ffmpeg {
    param([string]$Exe, [string[]]$Arguments)
    $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Exe
    $startInfo.UseShellExecute = $false
    $startInfo.RedirectStandardInput = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.CreateNoWindow = $true
    foreach ($argument in $Arguments) {
        $startInfo.ArgumentList.Add($argument)
    }
    $process = [System.Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    [void]$process.Start()
    $process.StandardInput.Close()
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    $code = $process.ExitCode
    $process.Dispose()
    [pscustomobject]@{ Code = $code; StdOut = $stdout; StdErr = $stderr; Text = ($stdout + $stderr) }
}

function Get-NvencProbeResult {
    param([int]$ExitCode, [string]$Output)
    if ($ExitCode -eq 0) {
        return [pscustomobject]@{ Ok = $true; Succeeded = $true; Reason = "succeeded" }
    }
    $knownErrors = @(
        @{ Name = "missing NVENC driver library"; Pattern = "Cannot load nvEncodeAPI64\.dll" },
        @{ Name = "missing CUDA driver library"; Pattern = "Cannot load nvcuda\.dll" },
        @{ Name = "missing NVENC driver symbol"; Pattern = "Cannot load NvEncodeAPI" },
        @{ Name = "NVIDIA driver too old"; Pattern = "The minimum required Nvidia driver for nvenc is .* or newer" },
        @{ Name = "NVIDIA driver too old"; Pattern = "Driver does not support the required nvenc API version\." },
        @{ Name = "no CUDA capable devices"; Pattern = "No CUDA capable devices found" },
        @{ Name = "no NVENC capable devices"; Pattern = "No capable devices found" },
        @{ Name = "CUDA driver/GPU init failed"; Pattern = "cu(Init\(0\)|DeviceGetCount) failed -> CUDA_ERROR_" },
        @{ Name = "NVENC session unavailable"; Pattern = "OpenEncodeSessionEx failed: (no encode device|unsupported device|incompatible client key)" },
        @{ Name = "GPU does not support NVENC"; Pattern = "does not support NVENC|Provided device doesn't support required NVENC features" }
    )
    foreach ($entry in $knownErrors) {
        if ($Output -match $entry.Pattern) {
            return [pscustomobject]@{ Ok = $true; Succeeded = $false; Reason = "recognized missing-driver/GPU error: " + $entry.Name }
        }
    }
    $firstLine = ($Output -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -First 1)
    if (-not $firstLine) { $firstLine = "no output" }
    return [pscustomobject]@{ Ok = $false; Succeeded = $false; Reason = "unrecognized failure: " + $firstLine.Trim() }
}

function Get-EncoderNames {
    param([string]$ListText)
    return @([regex]::Matches($ListText, "(?m)^\s*[VAS][A-Z.]{5}\s+([A-Za-z0-9_]+)\s") | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
}

function Test-ListName {
    param([string]$ListText, [string]$Name)
    $escaped = [regex]::Escape($Name)
    return [bool]($ListText -match "(?m)^\s*\S+\s+$escaped(\s|,|$)")
}

function Test-DemuxerName {
    param([string]$ListText, [string]$Name)
    $escaped = [regex]::Escape($Name)
    return [bool]($ListText -match "(?m)^\s*D\S*\s+$escaped(\s|,|$)")
}

function Get-DurationSeconds {
    param([string]$Text)
    $match = [regex]::Match($Text, "Duration: (\d{2}):(\d{2}):(\d{2}(?:\.\d+)?)")
    if (-not $match.Success) { return $null }
    return [double]$match.Groups[1].Value * 3600 + [double]$match.Groups[2].Value * 60 + [double]$match.Groups[3].Value
}

function Get-ProbeText {
    param([string]$Path)
    $result = Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-i", $Path)
    Assert-Check ($result.Code -ne 0) ("probe exits non-zero: " + (Split-Path -Leaf $Path))
    return $result.Text
}

function Get-DecodeCheckResult {
    param(
        [string]$Path,
        [int]$ExpectedFrames,
        [string[]]$InputOptions = @(),
        [string[]]$OutputOptions = @("-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac")
    )
    $arguments = @("-hide_banner", "-nostdin", "-nostats", "-v", "error", "-xerror", "-progress", "pipe:1") + $InputOptions + @("-i", $Path) + $OutputOptions + @("-f", "null", "-")
    $result = Invoke-Ffmpeg $ffmpeg $arguments
    $frameMatch = [regex]::Matches($result.StdOut, "(?m)^frame=(\d+)\s*$") | Select-Object -Last 1
    $frames = if ($frameMatch) { [int]$frameMatch.Groups[1].Value } else { -1 }
    $errorOutput = $result.StdErr.Trim()
    return [pscustomobject]@{
        Ok             = ($result.Code -eq 0) -and ($errorOutput.Length -eq 0) -and ($frames -eq $ExpectedFrames)
        Code           = $result.Code
        Frames         = $frames
        ExpectedFrames = $ExpectedFrames
        ErrorOutput    = $errorOutput
    }
}

function Assert-DecodeClean {
    param(
        [string]$Name,
        [string]$Path,
        [int]$ExpectedFrames,
        [string[]]$InputOptions = @(),
        [string[]]$OutputOptions = @("-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac")
    )
    $result = Get-DecodeCheckResult -Path $Path -ExpectedFrames $ExpectedFrames -InputOptions $InputOptions -OutputOptions $OutputOptions
    $errorState = if ($result.ErrorOutput.Length -eq 0) { "empty stderr" } else { "stderr non-empty" }
    Assert-Check $result.Ok ("$Name (frames $($result.Frames)/$ExpectedFrames, exit $($result.Code), $errorState)")
    if (-not $result.Ok) {
        Write-Host ("Decode diagnostics for " + $Name + ": exit " + $result.Code + ", frames " + $result.Frames + "/" + $ExpectedFrames)
        if ($result.ErrorOutput.Length -gt 0) { Write-Host $result.ErrorOutput }
    }
    return $result
}

function Get-PeImports {
    param([string]$Path)
    $bytes = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    if ([Text.Encoding]::ASCII.GetString($bytes, $pe, 4) -ne "PE`0`0") { throw "Not a PE file: $Path" }
    $coff = $pe + 4
    $sections = [BitConverter]::ToUInt16($bytes, $coff + 2)
    $optionalSize = [BitConverter]::ToUInt16($bytes, $coff + 16)
    $optional = $coff + 20
    if ([BitConverter]::ToUInt16($bytes, $optional) -ne 0x20B) { throw "Not a PE32+ file: $Path" }
    $dataDir = $optional + 112
    $importRva = [BitConverter]::ToUInt32($bytes, $dataDir + 8)
    $sectionTable = $optional + $optionalSize
    $sectionList = @()
    for ($i = 0; $i -lt $sections; $i++) {
        $offset = $sectionTable + $i * 40
        $sectionList += [pscustomobject]@{
            Va     = [BitConverter]::ToUInt32($bytes, $offset + 12)
            Size   = [Math]::Max([BitConverter]::ToUInt32($bytes, $offset + 8), [BitConverter]::ToUInt32($bytes, $offset + 16))
            RawPtr = [BitConverter]::ToUInt32($bytes, $offset + 20)
        }
    }
    function Convert-RvaToOffset([uint32]$Rva) {
        foreach ($section in $sectionList) {
            if ($Rva -ge $section.Va -and $Rva -lt ($section.Va + $section.Size)) {
                return [int]($Rva - $section.Va + $section.RawPtr)
            }
        }
        throw "RVA 0x$('{0:X}' -f $Rva) is outside the PE sections"
    }
    $names = New-Object System.Collections.Generic.List[string]
    $descriptor = Convert-RvaToOffset $importRva
    while ($true) {
        $nameRva = [BitConverter]::ToUInt32($bytes, $descriptor + 12)
        if ($nameRva -eq 0) { break }
        $nameOffset = Convert-RvaToOffset $nameRva
        $end = $nameOffset
        while ($bytes[$end] -ne 0) { $end++ }
        $names.Add([Text.Encoding]::ASCII.GetString($bytes, $nameOffset, $end - $nameOffset))
        $descriptor += 20
    }
    return @($names | Sort-Object -Unique)
}

try {
    $version = Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-version")
    Assert-Check ($version.Code -eq 0 -and $version.Text -match "ffmpeg version 9\.1") "ffmpeg reports version 9.1"
    Assert-Check ($version.Text -match "--enable-libdav1d" -and $version.Text -match "--enable-libx264" -and $version.Text -match "--enable-libmp3lame" -and $version.Text -match "--enable-gpl") "build enables libdav1d, libx264, libmp3lame (GPL)"
    Assert-Check ($version.Text -match "--enable-nvdec" -and $version.Text -notmatch "--disable-nvdec") "build enables NVDEC"
    Assert-Check ($version.Text -notmatch "--enable-small") "build does not use --enable-small"
    Assert-Check ($version.Text -match "--disable-network") "build disables network"
    $license = Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-L")
    Assert-Check ($license.Code -eq 0 -and $license.Text -match "GNU General Public License" -and $license.Text -match "either version 2 of the License") "license is GPL version 2 or later"

    $decoders = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-decoders")).Text
    foreach ($name in @(
        "libdav1d", "av1", "h264", "hevc", "vp9", "vp8", "mpeg4", "mpeg2video", "msmpeg4", "wmv3", "vc1", "flv", "theora", "h263", "mjpeg",
        "aac", "mp3", "flac", "vorbis", "opus", "alac", "wmav2", "pcm_s16le", "pcm_s24le", "pcm_f32le", "pcm_s16be", "ac3", "eac3"
    )) {
        Assert-Check (Test-ListName $decoders $name) "decoder listed: $name"
    }

    $demuxers = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-demuxers")).Text
    foreach ($name in @("mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm", "avi", "flv", "mpegts", "mpeg", "ogg", "asf", "aiff", "wav", "mp3", "aac", "flac", "image2")) {
        Assert-Check (Test-DemuxerName $demuxers $name) "demuxer listed: $name"
    }

    $encoders = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-encoders")).Text
    $encoderNames = Get-EncoderNames $encoders
    $expectedEncoders = @("aac", "h264_nvenc", "libmp3lame", "libx264", "mjpeg", "pcm_f32le", "pcm_s16le", "rawvideo")
    $missingEncoders = @($expectedEncoders | Where-Object { $_ -notin $encoderNames })
    $extraEncoders = @($encoderNames | Where-Object { $_ -notin $expectedEncoders })
    foreach ($name in $expectedEncoders) {
        Assert-Check (Test-ListName $encoders $name) "encoder listed: $name"
    }
    Assert-Check (($missingEncoders.Count -eq 0) -and ($extraEncoders.Count -eq 0)) ("encoder allowlist is exactly aac, h264_nvenc, libmp3lame, libx264, mjpeg, pcm_f32le, pcm_s16le, rawvideo (found: " + ($encoderNames -join ", ") + ")")

    $muxers = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-muxers")).Text
    foreach ($name in @("mp4", "mov", "matroska", "mp3", "image2", "rawvideo", "s16le", "f32le", "null", "mjpeg", "h264")) {
        Assert-Check ([bool]($muxers -match "(?m)^\s*E\S*\s+$([regex]::Escape($name))(\s|,|$)")) "muxer listed: $name"
    }

    $filters = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-filters")).Text
    foreach ($name in @(
        "setpts", "fps", "tpad", "trim", "scale", "crop", "pad", "setsar", "format",
        "atrim", "asetpts", "aresample", "aformat", "apad", "volume", "afade", "amix", "alimiter",
        "concat", "null", "hwdownload", "anullsrc", "color", "testsrc2", "sine", "testsrc"
    )) {
        Assert-Check (Test-ListName $filters $name) "filter listed: $name"
    }

    $hwaccels = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-hwaccels")).Text
    Assert-Check ([bool]($hwaccels -match "(?m)^\s*cuda\s*$")) "cuda hwaccel listed"

    $devices = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-devices")).Text
    Assert-Check (Test-ListName $devices "lavfi") "lavfi device listed"

    $protocols = (Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-protocols")).Text
    function Test-ProtocolName([string]$ListText, [string]$Name) {
        $escaped = [regex]::Escape($Name)
        return [bool]($ListText -match "(?m)^\s*$escaped\s*$")
    }
    foreach ($name in @("file", "pipe")) {
        Assert-Check (Test-ProtocolName $protocols $name) "protocol listed: $name"
    }
    $networkProtocols = @()
    foreach ($name in @("http", "https", "rtmp", "rtmps", "tcp", "udp", "tls", "ftp", "srt", "rtsp", "prompeg")) {
        if (Test-ProtocolName $protocols $name) { $networkProtocols += $name }
    }
    Assert-Check ($networkProtocols.Count -eq 0) ("network protocols absent" + $(if ($networkProtocols.Count) { ": found " + ($networkProtocols -join ", ") } else { "" }))

    $imports = Get-PeImports $ffmpeg
    $allowedImports = @(
        "KERNEL32.dll", "USER32.dll", "ADVAPI32.dll", "SHELL32.dll", "ole32.dll", "oleaut32.dll",
        "msvcrt.dll", "ucrtbase.dll", "bcrypt.dll", "crypt32.dll", "ntdll.dll", "ws2_32.dll",
        "winmm.dll", "gdi32.dll", "comdlg32.dll", "comctl32.dll", "secur32.dll", "iphlpapi.dll",
        "dbghelp.dll", "psapi.dll", "shlwapi.dll", "avicap32.dll"
    )
    $outside = @($imports | Where-Object { $allowedImports -notcontains $_ -and $_ -notmatch "^api-ms-win-" })
    Assert-Check ($imports.Count -gt 0 -and $outside.Count -eq 0) ("DLL imports are Windows system DLLs only: " + ($imports -join ", ") + $(if ($outside.Count) { " [unexpected: " + ($outside -join ", ") + "]" } else { "" }))

    $probe = Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=256x144:r=1", "-frames:v", "1", "-c:v", "h264_nvenc", "-preset", "p1", "-rc", "vbr", "-tune", "hq", "-multipass", "fullres", "-f", "null", "-")
    $probeResult = Get-NvencProbeResult -ExitCode $probe.Code -Output $probe.Text
    Assert-Check $probeResult.Ok ("NVENC lavfi probe: " + $probeResult.Reason + " (exit " + $probe.Code + ")")
    if (-not $probeResult.Ok) {
        Write-Host ("NVENC probe diagnostics (exit " + $probe.Code + "):")
        Write-Host $(if ($probe.Text.Trim()) { $probe.Text.Trim() } else { "(no output)" })
    }

    $sourceMp4 = Join-Path $work "source.mp4"
    $encode = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "info",
        "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30:duration=2",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2",
        "-c:v", "libx264", "-preset", "faster", "-b:v", "300k", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "128k", $sourceMp4
    )
    Assert-Check ($encode.Code -eq 0 -and (Test-Path -LiteralPath $sourceMp4)) "encode H.264 + AAC MP4"
    Assert-Check ($encode.Text -match "time=\d{2}:\d{2}:\d{2}\.\d{2}") "encode reports progress time="
    Assert-Check ((Get-Item -LiteralPath $sourceMp4).Length -gt 20000) "encoded MP4 is non-trivial"

    $probeText = Get-ProbeText $sourceMp4
    Assert-Check ([bool]($probeText -match "Video: h264")) "probe detects H.264 video"
    Assert-Check ([bool]($probeText -match "Audio: aac")) "probe detects AAC audio"
    $sourceDuration = Get-DurationSeconds $probeText
    Assert-Check ($null -ne $sourceDuration -and $sourceDuration -gt 1.8 -and $sourceDuration -lt 2.4) ("probe duration ~2s (" + $sourceDuration + ")")

    $sourceDecode = Assert-DecodeClean "decode H.264 + AAC MP4" $sourceMp4 60

    $thaiInput = Join-Path $work "วิดีโอทดสอบ-เสียงไทย.mp4"
    Copy-Item -LiteralPath $sourceMp4 -Destination $thaiInput
    $thaiProbe = Get-ProbeText $thaiInput
    Assert-Check ([bool]($thaiProbe -match "Video: h264") -and [bool]($thaiProbe -match "Audio: aac")) "probe Thai filename"
    [void](Assert-DecodeClean "decode Thai filename" $thaiInput 60)

    $corrupted = Join-Path $work "corrupted.mp4"
    $sourceBytes = [IO.File]::ReadAllBytes($sourceMp4)
    $corruptOffset = [int]($sourceBytes.Length * 0.35)
    $corruptLength = [Math]::Min(2048, $sourceBytes.Length - $corruptOffset)
    for ($i = $corruptOffset; $i -lt $corruptOffset + $corruptLength; $i++) { $sourceBytes[$i] = 0xFF }
    [IO.File]::WriteAllBytes($corrupted, $sourceBytes)
    $corruptedResult = Get-DecodeCheckResult -Path $corrupted -ExpectedFrames 60
    $corruptedDiagnostic = $corruptedResult.ErrorOutput
    $decodeErrorPattern = '(?i)(Invalid data found when processing input|Error while decoding|Invalid NAL|concealing|corrupt|Error submitting packet|Failed to decode|decode_slice_header error|non-existing PPS|no frame!)'
    $unrelatedFailurePattern = '(?i)(No such file or directory|Permission denied|Unrecognized option|Option .* not found|Invalid argument|At least one output file|Trailing option|Error opening input)'
    $corruptedIsDecodeError = $sourceDecode.Ok -and (-not $corruptedResult.Ok) -and ($corruptedResult.Code -ne 0) -and ($corruptedDiagnostic.Length -gt 0) -and ($corruptedDiagnostic -match $decodeErrorPattern) -and ($corruptedDiagnostic -notmatch $unrelatedFailurePattern)
    Assert-Check $corruptedIsDecodeError ("corrupted sample rejected as decode error (original clean: " + $sourceDecode.Ok + ", frames " + $corruptedResult.Frames + "/60, exit " + $corruptedResult.Code + ", stderr " + $(if ($corruptedDiagnostic.Length -gt 0) { "non-empty" } else { "empty" }) + ")")
    if (-not $corruptedIsDecodeError) {
        Write-Host ("Corrupted sample diagnostics: original clean=" + $sourceDecode.Ok + ", exit " + $corruptedResult.Code + ", frames " + $corruptedResult.Frames + "/60")
        if ($corruptedDiagnostic.Length -gt 0) { Write-Host $corruptedDiagnostic }
    }

    if ($probeResult.Ok -and (-not $probeResult.Succeeded)) {
        $script:Skipped++
        Write-Host ("[SKIP] full multi-second NVENC encode: probe reported " + $probeResult.Reason)
    } else {
        $nvencOutput = Join-Path $work "nvenc.mp4"
        $nvencEncode = Invoke-Ffmpeg $ffmpeg @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-i", $sourceMp4,
            "-c:v", "h264_nvenc", "-preset", "p1", "-rc", "vbr", "-tune", "hq", "-multipass", "fullres", "-b:v", "1500k",
            "-fps_mode", "passthrough", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "128k", $nvencOutput
        )
        Assert-Check ($nvencEncode.Code -eq 0 -and (Test-Path -LiteralPath $nvencOutput)) ("full multi-second NVENC encode with app arguments (exit " + $nvencEncode.Code + ")")
        if ($nvencEncode.StdErr.Trim().Length -gt 0) {
            Write-Host ("NVENC encode diagnostics: " + $nvencEncode.StdErr.Trim())
        }
        if (Test-Path -LiteralPath $nvencOutput) {
            $nvencProbe = Get-ProbeText $nvencOutput
            Assert-Check ([bool]($nvencProbe -match "Video: h264") -and [bool]($nvencProbe -match "Audio: aac")) "probe NVENC output H.264 + AAC"
            [void](Assert-DecodeClean "decode NVENC output" $nvencOutput 60)
        }
    }

    $sourceMkv = Join-Path $work "source.mkv"
    $mkv = Invoke-Ffmpeg $ffmpeg @("-y", "-hide_banner", "-loglevel", "error", "-i", $sourceMp4, "-c", "copy", $sourceMkv)
    Assert-Check ($mkv.Code -eq 0 -and (Test-Path -LiteralPath $sourceMkv)) "remux MP4 to MKV"

    $remuxed = Join-Path $work "remuxed.mp4"
    $remux = Invoke-Ffmpeg $ffmpeg @("-y", "-hide_banner", "-loglevel", "error", "-i", $sourceMkv, "-c", "copy", "-movflags", "+faststart", $remuxed)
    Assert-Check ($remux.Code -eq 0 -and (Test-Path -LiteralPath $remuxed)) "remux MKV to MP4 (-c copy -movflags +faststart)"
    $remuxProbe = Get-ProbeText $remuxed
    Assert-Check ([bool]($remuxProbe -match "Audio: aac")) "remuxed MP4 keeps AAC audio"
    [void](Assert-DecodeClean "decode remuxed MP4" $remuxed 60)

    $trimmed = Join-Path $work "trimmed.mp4"
    $trim = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "info",
        "-ss", "0.500", "-i", $sourceMp4, "-t", "1.000",
        "-c:v", "libx264", "-preset", "faster", "-b:v", "300k",
        "-fps_mode", "passthrough", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "128k", $trimmed
    )
    Assert-Check ($trim.Code -eq 0 -and (Test-Path -LiteralPath $trimmed)) "trim encode (-ss/-t, -fps_mode passthrough)"
    Assert-Check ($trim.Text -match "time=\d{2}:\d{2}:\d{2}\.\d{2}") "trim encode reports progress"
    $trimDuration = Get-DurationSeconds (Get-ProbeText $trimmed)
    Assert-Check ($null -ne $trimDuration -and $trimDuration -gt 0.8 -and $trimDuration -lt 1.3) ("trimmed duration ~1s (" + $trimDuration + ")")
    [void](Assert-DecodeClean "decode trimmed MP4" $trimmed 30)

    $chunk = Join-Path $work "chunk.mov"
    $chunkEncode = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "error",
        "-i", $sourceMp4,
        "-c:v", "libx264", "-preset", "faster", "-pix_fmt", "yuv420p",
        "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2", "-f", "mov", $chunk
    )
    Assert-Check ($chunkEncode.Code -eq 0 -and (Test-Path -LiteralPath $chunk)) "encode H.264 + PCM MOV chunk"
    if (Test-Path -LiteralPath $chunk) {
        $chunkProbe = Get-ProbeText $chunk
        Assert-Check ([bool]($chunkProbe -match "Video: h264") -and [bool]($chunkProbe -match "Audio: pcm_s16le")) "probe PCM MOV chunk"
        [void](Assert-DecodeClean "decode PCM MOV chunk" $chunk 60)
    }

    $mp3 = Join-Path $work "song.mp3"
    $mp3Encode = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "error",
        "-i", $sourceMp4, "-vn", "-c:a", "libmp3lame", "-q:a", "0", $mp3
    )
    Assert-Check ($mp3Encode.Code -eq 0 -and (Test-Path -LiteralPath $mp3)) "encode MP3 with libmp3lame"
    if (Test-Path -LiteralPath $mp3) {
        $mp3Probe = Get-ProbeText $mp3
        Assert-Check ([bool]($mp3Probe -match "Audio: mp3")) "probe MP3"
        $mp3Decode = Invoke-Ffmpeg $ffmpeg @("-hide_banner", "-v", "error", "-xerror", "-i", $mp3, "-f", "null", "-")
        Assert-Check ($mp3Decode.Code -eq 0 -and $mp3Decode.StdErr.Trim().Length -eq 0) "decode MP3"
    }

    $rawOut = Join-Path $work "frame.gray"
    $rawEncode = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "error", "-ss", "0.500", "-i", $sourceMp4,
        "-frames:v", "1", "-vf", "scale=160:120,format=gray", "-f", "rawvideo", "-pix_fmt", "gray", $rawOut
    )
    Assert-Check ($rawEncode.Code -eq 0 -and (Test-Path -LiteralPath $rawOut) -and (Get-Item -LiteralPath $rawOut).Length -eq 19200) "rawvideo gray frame output"
    $pcmOut = Join-Path $work "audio.s16le"
    $pcmEncode = Invoke-Ffmpeg $ffmpeg @(
        "-y", "-hide_banner", "-loglevel", "error", "-i", $sourceMp4,
        "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", $pcmOut
    )
    Assert-Check ($pcmEncode.Code -eq 0 -and (Test-Path -LiteralPath $pcmOut) -and (Get-Item -LiteralPath $pcmOut).Length -gt 1000) "s16le raw audio output"

    $frame = Join-Path $work "frame.jpg"
    $extract = Invoke-Ffmpeg $ffmpeg @("-y", "-hide_banner", "-loglevel", "error", "-ss", "0.500", "-i", $sourceMp4, "-frames:v", "1", "-vf", "scale=960:540:force_original_aspect_ratio=decrease", "-q:v", "4", $frame)
    Assert-Check ($extract.Code -eq 0 -and (Test-Path -LiteralPath $frame)) "extract JPEG preview"
    if (Test-Path -LiteralPath $frame) {
        $frameBytes = [IO.File]::ReadAllBytes($frame)
        $jpegMagic = $frameBytes.Length -gt 3 -and $frameBytes[0] -eq 0xFF -and $frameBytes[1] -eq 0xD8 -and $frameBytes[2] -eq 0xFF
        Assert-Check ($jpegMagic -and $frameBytes.Length -gt 500) "extracted frame is JPEG"
        [void](Assert-DecodeClean "decode JPEG preview" $frame 1 -OutputOptions @("-c:v", "mjpeg"))
    }

    $thaiFrame = Join-Path $work "ภาพตัวอย่าง-ไทย.jpg"
    $extractThai = Invoke-Ffmpeg $ffmpeg @("-y", "-hide_banner", "-loglevel", "error", "-ss", "0.500", "-i", $thaiInput, "-frames:v", "1", "-vf", "scale=960:540:force_original_aspect_ratio=decrease", "-q:v", "4", $thaiFrame)
    Assert-Check ($extractThai.Code -eq 0 -and (Test-Path -LiteralPath $thaiFrame)) "extract JPEG to Thai filename"

    if ($StockFfmpeg) {
        $stock = (Resolve-Path -LiteralPath $StockFfmpeg).Path
        Write-Host "-- Optional stock-generated format samples --"

        $hevc = Join-Path $work "hevc.mov"
        $gen = Invoke-Ffmpeg $stock @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24:duration=1",
            "-f", "lavfi", "-i", "sine=frequency=660:sample_rate=44100:duration=1",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "64k", $hevc
        )
        if ($gen.Code -eq 0) {
            $hevcProbe = Get-ProbeText $hevc
            Assert-Check ([bool]($hevcProbe -match "Video: hevc") -and [bool]($hevcProbe -match "Audio: aac")) "probe HEVC + AAC MOV"
            [void](Assert-DecodeClean "decode HEVC + AAC MOV" $hevc 24)
        } else {
            Assert-Check $false ("stock ffmpeg could not generate HEVC sample: " + $gen.Text.Trim())
        }

        $hevc10 = Join-Path $work "hevc10.mov"
        $gen = Invoke-Ffmpeg $stock @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24:duration=1",
            "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=44100:duration=1",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p10le",
            "-c:a", "aac", "-b:a", "64k", $hevc10
        )
        if ($gen.Code -eq 0) {
            $hevc10Probe = Get-ProbeText $hevc10
            Assert-Check ([bool]($hevc10Probe -match "Video: hevc") -and [bool]($hevc10Probe -match "yuv420p10le") -and [bool]($hevc10Probe -match "Audio: aac")) "probe 10-bit HEVC + AAC MOV"
            [void](Assert-DecodeClean "decode 10-bit HEVC + AAC MOV" $hevc10 24)
        } else {
            Assert-Check $false ("stock ffmpeg could not generate 10-bit HEVC sample: " + $gen.Text.Trim())
        }

        $vp9 = Join-Path $work "vp9.webm"
        $gen = Invoke-Ffmpeg $stock @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24:duration=1",
            "-f", "lavfi", "-i", "sine=frequency=660:sample_rate=48000:duration=1",
            "-c:v", "libvpx-vp9", "-b:v", "150k", "-deadline", "realtime", "-cpu-used", "8",
            "-c:a", "libopus", "-b:a", "48k", $vp9
        )
        if ($gen.Code -eq 0) {
            $vp9Probe = Get-ProbeText $vp9
            Assert-Check ([bool]($vp9Probe -match "Video: vp9") -and [bool]($vp9Probe -match "Audio: opus")) "probe VP9 + Opus WebM"
            [void](Assert-DecodeClean "decode VP9 + Opus WebM" $vp9 24)
        } else {
            Assert-Check $false ("stock ffmpeg could not generate VP9 sample: " + $gen.Text.Trim())
        }

        $av1 = Join-Path $work "av1.mkv"
        $gen = Invoke-Ffmpeg $stock @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=160x120:rate=10:duration=1",
            "-c:v", "libaom-av1", "-usage", "realtime", "-cpu-used", "8", "-row-mt", "1", "-threads", "4",
            "-crf", "45", "-b:v", "0", "-pix_fmt", "yuv420p", $av1
        )
        if ($gen.Code -eq 0) {
            $av1Probe = Get-ProbeText $av1
            Assert-Check ([bool]($av1Probe -match "Video: av1")) "probe AV1 MKV"
            $av1OutputOptions = @("-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p")
            [void](Assert-DecodeClean "decode AV1 with default decoder" $av1 10 -OutputOptions $av1OutputOptions)
            [void](Assert-DecodeClean "decode AV1 via libdav1d" $av1 10 -InputOptions @("-c:v", "libdav1d") -OutputOptions $av1OutputOptions)
        } else {
            Assert-Check $false ("stock ffmpeg could not generate AV1 sample: " + $gen.Text.Trim())
        }

        $mpeg4 = Join-Path $work "mpeg4.avi"
        $gen = Invoke-Ffmpeg $stock @(
            "-y", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24:duration=1",
            "-f", "lavfi", "-i", "sine=frequency=660:sample_rate=44100:duration=1",
            "-c:v", "mpeg4", "-q:v", "5", "-c:a", "libmp3lame", "-b:a", "64k", $mpeg4
        )
        if ($gen.Code -eq 0) {
            $mpeg4Probe = Get-ProbeText $mpeg4
            Assert-Check ([bool]($mpeg4Probe -match "Video: mpeg4") -and [bool]($mpeg4Probe -match "Audio: mp3")) "probe MPEG-4 + MP3 AVI"
            [void](Assert-DecodeClean "decode MPEG-4 + MP3 AVI" $mpeg4 24)
        } else {
            Assert-Check $false ("stock ffmpeg could not generate MPEG-4 AVI sample: " + $gen.Text.Trim())
        }
    }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ("Smoke tests: {0} passed, {1} failed, {2} skipped" -f $script:Passed, $script:Failed, $script:Skipped)
if ($script:Failed -gt 0) { exit 1 }
