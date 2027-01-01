# FFmpeg

BornCut uses a single executable, `ffmpeg.exe`. `ffprobe.exe` is never invoked: duration, resolution, frame rate and audio presence are read from `ffmpeg -hide_banner -i <file>` output, and audio-only files (songs) are probed the same way.

## Discovery

1. `ffmpeg.exe` next to `BornCut.exe` (or `BornCut-cli.exe`; the executable's own folder).
2. `ffmpeg.exe` on `PATH`.

If neither exists the GUI shows an error ("FFmpeg is missing") and disables export; the CLI exits with a clear message. No download or install of FFmpeg is attempted.

## How FFmpeg is called

Every call goes through `borncut_core::proc` (`CREATE_NO_WINDOW`, no shell), with a job object so child processes die with the app. `hidden_command_below_normal` (`CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS`) is used by the Apex analysis video/audio scans, media/song probes (`probe_media`, `probe_audio_duration`), render chunk/mux invocations (`run_plan`), and output verification (metadata probe + full decode). The only normal-priority (`hidden_command`) FFmpeg calls are the NVENC probe, CUDA decode probe, HUD RGB frame extraction (`extract_rgb_frame`) and thumbnail/preview JPEG extraction (`extract_frame`). Real child FFmpeg processes were verified `PriorityClass=BelowNormal` for render and analysis. Stdin is null; stdout/stderr are drained on separate pipes with a bounded tail for error details.

| Purpose | Call shape |
| --- | --- |
| Probe media / song | `ffmpeg -hide_banner -i <file>` (parse `Duration`, video `WxH`, `fps`, `Audio:`); `probe_media` / `probe_audio_duration`, below-normal priority |
| Encoder probe | NVENC is probed with a real 1-frame encode: `-hide_banner -f lavfi -i color=black:s=256x144:r=1 -frames:v 1 -c:v h264_nvenc -f null -` (15 s timeout; normal priority); any failure falls back to `libx264` |
| CUDA decode probe | tiny 1-frame `libx264` encode, then NVDEC decode: `-hwaccel cuda -hwaccel_output_format cuda -threads 4 -i <probe.h264> -vf hwdownload,format=nv12 -f null -` (15 s timeout per step; normal priority; cached per FFmpeg path; `BORNCUT_CUDA_DECODE=1\|0` overrides) |
| HUD classification frames | `-v error -ss <t> -i <file> -frames:v 1 -vf scale=640:360 -f rawvideo -pix_fmt rgb24 pipe:1` at 30 %, 50 %, 70 % of the clip (`extract_rgb_frame`, normal priority) |
| Thumbnails | `-v error -ss <t> -i <file> -frames:v 1 -vf scale=320:180:... -q:v 4 <jpg>` (`extract_frame`, normal priority) |
| Preview (GUI) | not FFmpeg: Windows `MediaPlayer` (WMF) plays the source clip; core `extract_frame` stills are the fallback when the player/audio device is unavailable |
| Apex video scan | below-normal priority; software: `-hide_banner -loglevel error -nostdin -i <file> -an -sn -vf fps=4,scale=960:540:flags=area,format=gray -f rawvideo -pix_fmt gray pipe:1`; NVDEC variant adds `-hwaccel cuda -hwaccel_output_format cuda -threads 4` before `-i` and prefixes the filter with `hwdownload,format=nv12,` |
| Apex audio scan | below-normal priority: `-hide_banner -loglevel error -nostdin -i <file> -vn -sn -ac 1 -ar 8000 -f s16le pipe:1` |
| Montage render, single pass (≤ tuning chunk size, max 6 cuts) | one input per shot with `[-hwaccel cuda -hwaccel_output_format cuda] -threads <4\|8> -ss ... -t ... -i <clip>` (threads before `-ss`; up to 1 s of pre-roll, see Time mapping), `-/filter_complex <temp>`, `-map [vout] -map [aout]`, x264 or NVENC + AAC, `-frames:v K -t K/60`, `-movflags +faststart`, hidden temp file published on success; runs below-normal priority |
| Montage render, larger montages (chunked) | sequential chunk renders of at most the tuning's chunk size (2–6 cuts; table below), same per-shot inputs/decode args/filters with x264 output `-threads` cap, video encoded once with x264/NVENC + `pcm_s16le` audio into a MOV chunk; final mux (`build_mux_plan`) reads an ffconcat list with `-f concat -safe 0 -i <list>`, maps `0:v:0` with `-c:v copy` and `[aout]` with `-c:a aac`, music/levels on `0:a` in the final mux (see Chunked rendering); runs below-normal priority |
| Output verification | below-normal priority: `ffmpeg -hide_banner -i <output>` (metadata probe) then `ffmpeg -v error -xerror -i <output> -f null -` (full decode) |
| Song conversion (yt-dlp) | yt-dlp runs with `--ffmpeg-location <folder of ffmpeg.exe>` and calls `ffmpeg` to produce MP3 (`--extract-audio --audio-format mp3 --audio-quality 0`) |

## Time mapping

Everything in BornCut is expressed in seconds and mapped to 60 fps frames only at the edges:

- A shot's frames are `start_frame = round(start * 60)`, `end_frame = round(end * 60)`, `frames = end_frame - start_frame`.
- Rendering cuts by time on a 60 fps grid anchored at a pre-roll before the cut. `lead = min(start_frame, 60)` (up to 1 s), `seek_frame = start_frame - lead`; the input is `[-hwaccel cuda -hwaccel_output_format cuda] -threads <tuning decode threads> -ss seek_frame/60 -t (lead + frames)/60 -i <source>` (threads before `-ss`, hwaccel only with NVDEC) with no `setpts` reset before resampling. The video filter is `[hwdownload,format=nv12,]fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=<lead+frames>/60,trim=start_frame=lead:end_frame=lead+frames,setpts=PTS-STARTPTS,<normalise>,setsar=1,format=yuv420p` (the `hwdownload,format=nv12,` prefix only with NVDEC). `<normalise>` is omitted when the source dimensions already equal the output dimensions; horizontal non-matching sources use `scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black`; vertical uses crop-first `crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920` (`exact=1` avoids even-pixel crop rounding and no upscaled intermediate is allocated). Grid frame `k` is source time `(seek_frame + k)/60`; `fps` resamples by timestamp (holding the frame in effect across gaps), `trim` keeps exactly the shot's `frames` frames (grid indices `lead .. lead + frames`) and resets PTS for the concat. The pre-roll lets a shot that starts inside a VFR gap begin with the frame *before* the gap and keeps the grid aligned to the requested start. `tpad` holds the last frame for up to the whole input window so a shot whose tail ends inside a gap still reaches `frames`; it only materialises frames the trim actually needs.
- Audio is cut from the same input seek with `atrim=start=lead/60:duration=frames/60,asetpts=PTS-STARTPTS`, then `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0`, `aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo`, `apad`, `atrim=end_sample=frames*800`, `asetpts=PTS-STARTPTS` (48 kHz / 60 = 800 samples per frame). The montage is the concatenation of those exact segments. Music uses `aresample=48000:async=0` and is mixed in the output graph (`volume`, `amix`, `alimiter=limit=0.95:level=disabled:latency=1`); a silent clip uses a `lavfi` `anullsrc` input.
- **Audio PTS-gap compensation**: source audio packets can carry timestamp gaps (ShadowPlay VFR captures do). With plain `async=1` FFmpeg collapsed such a gap and shifted every later sound in the shot earlier than video. `min_hard_comp=0.015` makes any gap of 15 ms or more get filled with silence at the same timeline position; `max_soft_comp=0` disables slow drift stretching and `first_pts=0` anchors/stabilizes the resampled stream. Measured on the real clip `03.43.48.13`: 45.1 ms source audio PTS gap at 2.774 s; on a synthetic +45 ms gap fixture the beep after the gap moved from 0.700 s (pre-fix, expected 0.745 s) to 0.745 s (fixed). `scripts/verify_render_sync.py` checks the rendered output against a PTS-faithful per-cut reference built from raw mono 48 kHz PCM + audio packet PTS (per-cut expected buffer anchored at `T = start_frame * 800`; ideal leading silence for any gap at cut start; sub-15 ms jitter otherwise contiguous; hard-gap resync at absolute packet PTS `desired = P[m] - T`, `diff = desired - emitted_pos`: `diff >= 720` pads silence to `desired`, `diff <= -720` trims/skips head samples and a full 1024 drops the packet, `|diff| < 720` appends contiguous; legacy full-source `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0` fallback only for exotic sources where `len(raw) != len(pts) * 1024`). The earlier full-source reference was wrong, not the renderer: it collapsed sub-15 ms initial AAC packet gaps and hopped at accumulated >= 15 ms drift; a fresh NVENC re-render of the 124-cut project is byte-identical to the user's original (`SHA-256 3FAD90CC58BEAECC6E278139FE5539D125F998CC8F283C91694328D0AE5EB880`, 348,510,003 bytes). True renderer deviations are sub-5 ms packet-PTS start artifacts (lead gaps < 15 ms early, overlapping packet tail late), within the 10 ms thresholds. Current default sampling (`select_default_cuts`) measures first cut, last cut, all cuts from the VFR source `03.43.48.13` and both sides of every chunk boundary for all production chunk sizes `(2, 3, 4, 6)` — in the 124-cut project this covers all 124 cuts; `--all-cuts` still measures every included cut. `scripts/test_verify_render_sync.py` covers the verifier with 22 tests. On the round-3 VFR clip render (report `test-output\round3\vfr-export\sync-pts.txt`, historical pre-optimization output): PASS, 13 windows, 0 outliers, offsets all +0.00 ms, corr min 0.9876, PSNR 15/15 min 48.6 dB; cut 2 rel 1.000 s corr 0.9996 offset +0.00 ms (pre-hard-gap-resync reference 0.8696 / -4.35 ms); old pre-fix render still fails. Current final-build checks are in `docs/features/export.md` (Final optimized render checks); see `docs/testing/testing-strategy.md` for before/after reports.
- The same `round(seconds * 60)` mapping is used by preview seeking, thumbnails, the trim bar and the FCP7 XML timeline (`in`, `out`, `start`, `end`, markers, file duration). Preview playback itself is Windows `MediaPlayer` on the source clip, independent of the FFmpeg render chain.

This matters for ShadowPlay variable-frame-rate clips. Measured on a real Apex clip (`Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4`): 2178 frames, 41.282 s from first to last frame, 52.735 fps average, 75 frame gaps over 20 ms, 12 over 100 ms, largest gap 490.7 ms; FFmpeg reports `r_frame_rate=240/1`, `avg_frame_rate=3564000/67579`. A frame-count cut would delete those gaps and play fast; the time-based chain keeps real time, duplicates/holds frames to fill gaps and keeps audio in sync. `docs/integrations/timeline-export.md` describes how VFR clips are flagged in NLE exports.

## Decode selection, decoder threads and chunked rendering

Render decode is probe-selected: `detect_cuda_decode(ffmpeg)` runs a real probe once per FFmpeg path (a tiny 1-frame `libx264` encode, then NVDEC decode with `-hwaccel cuda -hwaccel_output_format cuda -threads 4` and `hwdownload,format=nv12` to null, 15 s timeout per step, stderr must be empty) and caches the result. When it succeeds, cut inputs use NVDEC and GPU frames are downloaded to CPU nv12 by the `hwdownload,format=nv12,` filter prefix; otherwise rendering uses bounded software decode. `BORNCUT_CUDA_DECODE=1` forces NVDEC and `BORNCUT_CUDA_DECODE=0` forces software decode (the override bypasses the probe/cache). Silent `lavfi` and music inputs keep default threading.

Every tuning fixes input decode threads, chunk size (also the single-pass threshold) and, for x264, an output thread cap:

| Encoder + decode | Horizontal chunk cuts | Vertical chunk cuts | Input `-threads` | x264 output `-threads` |
| --- | --- | --- | --- | --- |
| NVENC + NVDEC | 6 | 4 | 4 | none (NVENC hardware threads) |
| NVENC + software | 4 | 3 | 8 | none |
| x264 + NVDEC | 3 | 2 | 4 | `min(12, logical CPUs)` |
| x264 + software | 2 | 2 | 4 | `min(8, logical CPUs)` |

`RENDER_CHUNK_CUTS = 6` is the maximum (NVENC + NVDEC horizontal). A montage with at most the tuning's chunk size renders in one pass with `build_render_plan`; larger montages render sequentially in chunks of at most that size:

1. Each chunk is a normal time-based render of its cuts (`build_chunk_plan`: the shared per-shot graph, same inputs, decode args, NVDEC prefix, normalisation and x264 output threads, `-/filter_complex`, `-map [vout] -map [acat]`, video encoder args, `-pix_fmt yuv420p -r 60 -fps_mode cfr -video_track_timescale 60000`) with the chosen video encoder and bitrate, writing `attempt-<n>-chunk-<i>.mov` with `-c:a pcm_s16le -ar 48000 -ac 2 -f mov -frames:v <chunk frames> -t <chunk duration>` (video encoded once; no AAC yet; music is never mixed into a chunk). Chunk and final-mux invocations run below normal priority and pass `-stats -stats_period 0.25` so chunk progress can be aggregated.
2. A final mux (`build_mux_plan`) reads the ffconcat chunk list with `-f concat -safe 0 -i <list>`, maps the video with `-map 0:v:0 -c:v copy` and the audio filter output `[aout]` with `-c:a aac -b:a <kbps> -ar 48000 -ac 2 -video_track_timescale 60000 -movflags +faststart -frames:v K -t <duration>`, and runs below normal priority. The audio filter graph runs once on `0:a`: game `volume`, optional song (input 1; `atrim=duration=<montage>,asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=<music level>`, then `afade=t=out:st=<end − fade>:d=<fade>` with `end = min(song duration, montage duration)` and `fade = min(2 s, end/2)`), `amix=inputs=2:duration=first:dropout_transition=0:normalize=0`, `alimiter=limit=0.95:level=disabled:latency=1`. `latency=1` compensates FFmpeg `alimiter`'s 5 ms lookahead (`attack=5`, 240 samples at 48 kHz); with `latency` default false every song-mixed render was delayed by +239 samples (+4.98 ms). Measured after the fix, the mixed and no-song renders have exact lag 0 samples and the same 1947 frames / 1,558,528 decoded samples (+928 AAC tail), with identical video stream MD5 `MD5=ca1ff60604365fd55be42cd17f2b9b17`; see `docs/testing/testing-strategy.md` (Round 3) for the mixed/no-song comparison.
3. Discord retries re-encode the chunks at the lowered bitrate; an NVENC → x264 retry recomputes the x264 tuning (chunk size, decode threads, x264 output threads), so the retry uses the x264 chunk size. Temp chunks and the list live in the per-output `.borncut-tmp-*` work folder and are removed on success, cancel or failure.

After each attempt `verify_output` checks metadata and runs the full decode (`-v error -xerror -i <output> -f null -`), both at below-normal priority (`probe_media` for metadata, `hidden_command_below_normal` for the decode).

Historical note: the earlier pipeline used `-threads 2` on every cut input (`INPUT_DECODE_THREADS = "2"`) and 12-cut chunks (`RENDER_CHUNK_CUTS = 12`; the POC used the same 12-cut size). A single pass with 124 cuts at 1080p in that pipeline needed about 6.4 GB RSS and failed OOM (`Could not allocate memory`, `get_buffer() failed`), which introduced the chunked path. Those constants are superseded by the per-tuning table above; final numbers are in `docs/features/export.md` (Final optimized render checks) and `docs/testing/testing-strategy.md`.

## Lean FFmpeg build

From 1.2.1 BornCut ships its own lean `ffmpeg.exe` (FFmpeg 9.1, GPL v2 or later) built by
`.github\workflows\lean-ffmpeg.yml` with the tools in `tools\lean-ffmpeg`. `installer\ffmpeg.sha256`
pins the binary; the matching `BornCut-FFmpeg-source.zip` is attached to each release and listed in
`SHA256SUMS.txt`. `installer\licenses\FFMPEG-COPYING.GPLv2.txt` and `THIRD-PARTY-NOTICES.txt` are
generated by `tools\lean-ffmpeg\make-notices.py` and staged next to the app.

The build enables exactly these encoders: `libx264`, `h264_nvenc`, `aac`, `mjpeg`, `pcm_s16le`,
`pcm_f32le`, `rawvideo` and `libmp3lame`. It enables `libdav1d`, zlib, `--enable-ffnvcodec`,
`--enable-nvenc` and `--enable-nvdec` (without cuvid decoders; the app uses `-hwaccel cuda`), keeps
the built-in decoders/demuxers/muxers/filters, and does not use `--enable-small` or
`--enable-version3`. Network support is disabled (`--disable-network`): BornCut's YouTube clip code
downloads HLS parts itself over HTTPS with Rust and passes only local files to FFmpeg for muxing,
and yt-dlp does its own downloads. The build links FFmpeg 9.1, x264, dav1d 1.5.5, zlib 1.3.2, LAME
3.100 and nv-codec-headers statically against the MinGW-w64 runtime.

Required components retained by the lean build (format support beyond this list is optional):

**Demuxers / input formats**
`mov` (MP4, M4V, M4A, M4B, 3GP, MOV), `matroska` (MKV, WebM), `avi`, `flv`, `mpegts` (TS, MTS, M2TS), `mpeg` (MPG, MPEG), `ogg` (OGV, OGG), `asf` (WMV, WMA), `aiff`, `wav`, `mp3`, `aac` (ADTS), `flac`, `image2` (reading is not required, but it is grouped with the thumbnail encoder below), and the `lavfi` input device (for `anullsrc` and the NVENC probe's `color` source).

**Decoders — video**
`h264` (Apex DVRs and most game clips), `hevc`, `vp8`, `vp9`, `av1` (native decoder or `libdav1d`), `mpeg4`, `mpeg2video`, `msmpeg4` (MS MPEG-4 v3)/`wmv3`/`vc1`, `flv` (Sorenson Spark/H.263), `theora`, `h263` (3GP). If a format's decoder is dropped, drop its extension from the accepted list.

**Decoders — audio**
`aac`, `mp3`, `opus`, `vorbis`, `flac`, `alac`, `wmav2`, `pcm_s16le`, `pcm_s24le`, `pcm_f32le`, `pcm_s16be` (AIFF), `ac3`, `eac3`. The Opus/Vorbis/AAC/MP3 decoders are also what yt-dlp's audio conversion needs.

**Parsers**
`h264`, `hevc`, `vp8`, `vp9`, `av1`, `mpeg4video`, `mpegvideo`, `aac`, `mpegaudio`, `flac`, `opus`, `vorbis`, `ac3`.

**Filters and lavfi sources**
`setpts`, `fps`, `tpad`, `trim`, `scale`, `crop`, `pad`, `setsar`, `format`, `atrim`, `asetpts`, `aresample`, `aformat`, `apad`, `volume`, `afade`, `amix`, `alimiter`, `concat`, `null`, and `hwdownload` (optional: NVDEC render/analysis decode path); libavfilter sources `anullsrc` and `color`.

**Encoders**
`libx264` (software H.264, required), `h264_nvenc` (optional; used when the real probe succeeds), `aac` (native), `pcm_s16le` (uncompressed audio in chunk intermediates and s16le scans), `pcm_f32le` (f32le audio scans), `rawvideo` (HUD/classification frames), `libmp3lame` (MP3 for YouTube songs), `mjpeg` (thumbnails and preview fallback frames).

**Muxers**
`mp4` (with `faststart`), `mov` (chunk intermediates), `mp3`, `image2`, `rawvideo`, `s16le`, `f32le`, `null`, `lavfi` (for the NVENC probe input).

**Libraries / protocols**
`swscale`, `swresample`, file and pipe protocols; the `cuda` hardwareaccel/NVDEC path is optional (when absent or the probe fails, render and analysis fall back to bounded software decode). No network protocols, no filters such as overlay/zoompan/subtitles, no ffprobe, no ffplay.

### Updating ffmpeg.exe

1. Run the manual `Lean FFmpeg` workflow on `lean-ffmpeg` (a push touching `tools/lean-ffmpeg/**` or the workflow also triggers it) and wait for both jobs to pass.
2. Download the `lean-ffmpeg` (`ffmpeg.exe`) and `lean-ffmpeg-source` (`BornCut-FFmpeg-source.zip`) artifacts from the run and record both SHA-256 hashes.
3. Put `ffmpeg.exe` in the repository root (it is git-ignored, not committed), update `installer\ffmpeg.sha256`, and commit any regenerated `installer\licenses` files. Never ship a new binary with an old source bundle.
4. For a release, place `BornCut-FFmpeg-source.zip` beside the MSI, portable zip and `SHA256SUMS.txt`; `scripts\release.ps1` copies it from `dist\` and adds its hash to `SHA256SUMS.txt`.

## Failure handling

- A missing or unreadable source stops that file (scan/analysis) or that output (render/timeline) with FFmpeg's stderr tail shown under "Details".
- Cancelling or closing the window kills the FFmpeg child process and removes `.part` files and the per-run temp folder (`.borncut-tmp-*`, filter scripts, copied media on failure).
- Outputs are written to a `.part` file and published under a non-existing name (`name_2`, `name_3`, ...) so an existing file is never overwritten.
