# DaVinci Resolve 20.3 Free comparison kit

Status (2026-12-30): **DaVinci Resolve was NOT launched and no Resolve settings were changed.** This kit contains everything needed for a human to run the comparison on this machine: the FCP7 XML timeline, a single-process sampler, exact Resolve 20.3 Free Deliver settings and the results tables. The BornCut reference rows (B1, B2) are filled from BornCut's own measurements below; the Resolve row (R1) is **not measured yet**. Do not claim BornCut is "faster than Resolve" (or publish any Resolve timing) until R1 has actually been recorded here.

Results from this kit are labelled **"Resolve 20.3 Free"** (edition and version together). Both sides render the same 124-cut project: `test-output\round3\apex54-final.json`, exported as `samples\resolve_benchmark\apex54_resolve.xml` (124 cuts, 13,581 frames, 226.35 s, 1920x1080 60 fps, no song).

## Kit files

| File | Purpose |
| --- | --- |
| `samples\resolve_benchmark\apex54_resolve.xml` | Resolve timeline for the benchmark project: 124 clips, 13,581 frames (226.35 s), 124 markers, 1920x1080 60 fps, no song |
| `samples\resolve_benchmark\short_resolve.xml` | Optional sanity import from `test-output\round3\final\final.json`: 16 clips, 1,947 frames (32.45 s), 16 markers, song included with fade |
| `scripts\benchmark_process.ps1` | Samples RAM and CPU time of one existing process (`Resolve.exe`) for one render; writes JSON and Markdown |
| `scripts\benchmark_render.py` | Fixed BornCut benchmark: wall time, RAM, CPU, GPU, stages for the CLI + FFmpeg process tree |
| `scripts\verify_timeline.py` | Checks the XML against the project (clip count, frame round-trip, source URLs, linked audio, markers, song) |
| `scripts\verify_render_sync.py` | Optional output check for either renderer: frame count, full decode, A/V sync |

Both XMLs were exported with `dist\BornCut-cli.exe export-timeline <project> --app resolve --out <temp>` and pass `scripts\verify_timeline.py`:

```
OK apex54_resolve.xml: 124 clips, sequence 13581 frames (226.35 s), 124 markers, max frame round-trip error 0.00 ms, no song
OK short_resolve.xml: 16 clips, sequence 1947 frames (32.45 s), 16 markers, max frame round-trip error 0.00 ms, song included
```

The XMLs reference the original source clips in place (absolute `file://localhost/...` paths, no copied media) and contain no song for the 124-cut project. All referenced paths exist on this machine; if the media is moved, relink in Resolve before rendering. Import/render inside Resolve is untested until the human run below.

## Official sources

- Blackmagic Design, *DaVinci Resolve 20 Supported Formats and Codecs* (PDF): <https://documents.blackmagicdesign.com/SupportNotes/DaVinci_Resolve_20_Supported_Codec_List.pdf>
  - Windows table, p7: H.264 (mov/mkv/mp4) decode and encode = **"8-bit OS-supported profiles. More profiles and GPU acceleration in Studio."**
  - Consequence: Resolve 20.3 **Free** on Windows encodes H.264 only through the OS-supported 8-bit path; NVENC/GPU H.264 encode is Studio-only. The Free run must use the native/software H.264 encoder, never a GPU encoder option.
- Blackmagic Design, *DaVinci Resolve 20.3 Reference Manual* (PDF): <https://documents.blackmagicdesign.com/UserManuals/DaVinci_Resolve_20.3_Reference_Manual.pdf>
  - p103: Decode Options.
  - p4053: YouTube H.264 preset settings.
  - p4065-4069: Deliver controls (MP4, H.264, Quality, Restrict to X Kb/s, Encoding Profile High, Entropy Mode CABAC, audio AAC).
  - p4068 mentions accelerated options on capable workstations, but the codec list above restricts GPU acceleration to Studio. This kit uses only controls present in Free: if a hardware option is absent in Free, record that and do not use it; if a Studio-only control appears, do not select it.

Page numbers refer to the PDFs published at the URLs above.

## BornCut renderer reference (for fairness)

- Container/codec: MP4 H.264 High profile, 1920x1080 60 fps, single clip/timeline.
- Video rate control: 12,000 kbps average target (`-b:v 12000k`), `-maxrate 18000k`, `-bufsize 24000k`.
- Audio: AAC 192 kb/s, 48 kHz stereo.
- NVENC encoder flags: `-c:v h264_nvenc -preset p1 -rc vbr -tune hq -multipass fullres -profile:v high`; no output thread cap.
- x264 encoder flags: `-c:v libx264 -preset faster -profile:v high` plus `-threads min(12, logical CPUs)` with NVDEC decode (or `min(8, logical CPUs)` with software decode).
- Decode: probe-selected NVDEC by default (`-hwaccel cuda -hwaccel_output_format cuda`, GPU frames downloaded with `hwdownload,format=nv12,`) with bounded software fallback (`BORNCUT_CUDA_DECODE=0` forces software).
- Pipeline: FFmpeg CLI renders sequentially in tuned chunks of at most 6 cuts for NVENC + NVDEC horizontal (vertical 4; NVENC + software 4 / 3; x264 + NVDEC 3 / 2; x264 + software 2 / 2), muxes them with stream-copy video + single AAC audio/mix, then fully decodes the output to verify it. Montages with at most the tuning's chunk size render in one pass.

Fairness caveats to record with the results:

- Resolve's **"Restrict to 12000 Kb/s"** is a **maximum data-rate** field, not an average target. BornCut targets 12,000 kbps average with an 18,000 kbps cap and a 24,000 kbps buffer. Record the actual video bitrate, audio bitrate and file size of every output (Resolve and BornCut) so the comparison is honest about this rate-control difference.
- Audio in Resolve: set AAC 192 kb/s if the Free UI offers it; if it does not, record the actual value/default used and keep it in the results notes.
- Free cannot use GPU H.264 encode, so BornCut **B1 (NVENC + NVDEC, hardware)** compares a hardware encoder against Resolve's software encoder; **B2 (libx264, CPU)** is software-vs-software for encoding (on this GPU machine B2 still used NVDEC decode under the default build; `BORNCUT_CUDA_DECODE=0` forces the pure-software path). Neither is a like-for-like codec comparison beyond container/profile/resolution/frame rate.
- `benchmark_render.py` `attempts_total` is the sum of per-output attempts on the Done rows and `attempts_max` is the maximum per output. A dual-output run showing `2` is two outputs × 1 attempt each, not a retry. The B1/B2 runs below use `--youtube` (one output), so `attempts_total = 1`; all B1/B2 attempts = 1.
- B1 is a 3-run mean and B2 is a **single measured run**, both measured with background desktop load. A 3-run x264 mean has not been run yet; the planned 3-run x264 command below still applies if one is wanted. An earlier same-tuning single run (2026-12-30 09:24, `opt-long-youtube-x264`) measured 221.472 s / 1.022x under lighter load.

## Resolve 20.3 Free steps (human runs later)

1. **Confirm edition and version.** Open Help > About in DaVinci Resolve; it must show **DaVinci Resolve 20.3 Free**. Record the exact version/build string. If it is not Free, stop: the label must match the edition that actually ran.
2. **Project settings.** New project. In Project Settings set timeline resolution **1920x1080** and timeline frame rate **60 fps** (and playback 60 fps). If Resolve prompts to change project settings to match the imported timeline, accept when it matches 1920x1080 60 fps.
3. **Import the timeline.** File > Import > Timeline, choose `samples\resolve_benchmark\apex54_resolve.xml`. Optionally import `short_resolve.xml` first as a quick path check (16 cuts, 32.45 s); do not use it for timing.
4. **Verify the timeline.** The imported timeline must be about **226.35 s / 13,581 frames** (timecode 00:03:46:21 at 60 fps) with 124 clips on one video track, 124 markers and all media online (no offline/red media). Fourteen ShadowPlay sources are variable frame rate and flagged "not 60 fps" by the exporter; let Resolve conform them as it normally does.
5. **Deliver page, single clip.** Choose a new empty output folder for each run (for example `test-output\bench\resolve-free\run-1`). Set only the Free-present controls:
   - Render: **Single clip**
   - Format: **MP4**
   - Codec: **H.264**
   - Encoder: **Native** (Free software encoder; do not select a hardware/accelerated encoder)
   - Resolution: **1920x1080**
   - Frame rate: **60**
   - Quality: **Automatic**
   - Restrict to: **12000 Kb/s**
   - Encoding Profile: **High**
   - Entropy Mode: **CABAC**
   - Audio: **AAC**, **192 kb/s** if the Free UI offers it; otherwise record the value/default actually used
   - Data burn-in: **off**; subtitles: **none**; proxy: **off**; Export Video: **on**; Export Audio: **on**
6. **Record any Free-UI differences.** If a listed field is absent in Free, record that and leave the default; if a Studio-only or hardware control appears, do not select it. Note which fields were defaulted in the results notes.
7. **Render.** Click **Render All** and wait for the job to report Completed. Do not touch Resolve during the render.

## Measuring a Resolve render

Start the sampler immediately before clicking Render All, and press Ctrl+C immediately after the job reports Completed:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\benchmark_process.ps1 -ProcessName Resolve -Json test-output\bench\resolve-free\run-1.json -Md test-output\bench\resolve-free\run-1.md
```

(`pwsh -NoProfile -ExecutionPolicy Bypass -File ...` works too.) Wait for `Sampling Resolve (pid ...)` to appear, then click Render All. Press Ctrl+C when the render finishes: the script catches it through `[Console]::CancelKeyPress`, prints a summary and still writes the JSON and Markdown files. It also stops cleanly with a summary if Resolve exits, or automatically with `-StopAfterSeconds`.

- **What is measured:** one process only, `Resolve.exe`, via `Get-Process -Id` and its `WorkingSet64`, `PrivateMemorySize64` and `CPU` fields, sampled every 500 ms by default. Outputs: every sample, peak working set MB, peak private MB, process CPU seconds (last sample minus first sample), average CPU cores (delta / elapsed), pid, name, stop reason and start/end timestamps. MB = 1,000,000 bytes (decimal), matching `benchmark_render.py`.
- **What it never does:** launch, stop, reprioritise or inspect child processes, or read/change any Resolve setting.
- **Wall-time warning:** `elapsed_sec` is the sampled window from the first sample to the stop, measured with a monotonic stopwatch. In interactive use it includes the delay between the script being ready and the Render click, and the delay between render completion and Ctrl+C: about +/-1 s, plus up to one sample interval. Report `elapsed_sec` as-is (approximate +/-1 s); do not hand-trim it.
- **Runs:** repeat **3 runs** on an idle machine (no other heavy CPU/GPU/disk work, no other renders; Resolve open and project imported before run 1). Use a fresh empty output folder per run and files `run-1`, `run-2`, `run-3` in `test-output\bench\resolve-free\`.
- **Output facts:** for each run record file size and actual video/audio bitrate of the MP4 (for example with `ffprobe -show_streams -show_format`, if available). Optional output verification with the BornCut checker:

  ```powershell
  python scripts\verify_render_sync.py test-output\round3\apex54-final.json <resolve-output.mp4>
  ```

## Measuring BornCut renders

Run on the same machine, idle, from the repository root, 3 runs each. Both encoder paths are measured as requested (the B1 row above uses 3 runs; the B2 row currently has one measured final-build run, so re-run the x264 command with `--runs 3` if a 3-run mean is wanted):

```powershell
python scripts\benchmark_render.py --project test-output\round3\apex54-final.json --label borncut-nvenc --encoder nvenc --targets youtube --runs 3 --json test-output\bench\borncut-nvenc.json --md test-output\bench\borncut-nvenc.md
python scripts\benchmark_render.py --project test-output\round3\apex54-final.json --label borncut-x264-cpu --encoder x264 --targets youtube --runs 3 --json test-output\bench\borncut-x264-cpu.json --md test-output\bench\borncut-x264-cpu.md
```

- NVENC requires a working NVIDIA encoder on this machine; x264 requires the FFmpeg `libx264` path; `benchmark_render.py` needs `psutil` and `dist\BornCut-cli.exe`.
- The script renders only the `youtube` target (1920x1080 60 fps MP4, one output), deletes each run folder after recording stats unless `--keep-outputs` is passed, refuses to start while `ffmpeg.exe` or `BornCut*.exe` is busy, and marks a run FAIL if output validation fails.
- **Scope difference:** the fixed BornCut script samples the CLI **plus its FFmpeg child processes** (whole tree: peak RAM is a sampled total of CLI + FFmpeg, CPU is CLI + FFmpeg, plus GPU via `nvidia-smi`). `benchmark_process.ps1` samples **only `Resolve.exe`**. Wall time is the headline comparison; RAM/CPU columns are not defined identically and must be labelled as "Resolve.exe only" vs "BornCut CLI + FFmpeg total".

## Results

R1 stays empty until the Resolve runs exist. **R1 is not measured yet**: BornCut rows B1/B2 are filled from BornCut's own benchmark runs (2026-12-30) and are reference measurements only — no Resolve timing exists and no "faster than Resolve" claim can be made until R1 is recorded. `Speed x = 226.35 s / mean wall s`.

| Row | Label | Encoder and rate control | Run 1 wall s | Run 2 wall s | Run 3 wall s | Mean wall s | Speed x | Peak RAM MB | CPU s | Actual video kb/s | Actual audio kb/s | Size MB | Output verified |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| R1 | **Resolve 20.3 Free** | Native H.264 (software), Quality Automatic, Restrict to 12000 Kb/s (max-rate field), AAC 192 kb/s (or recorded default) | not measured yet | not measured yet | not measured yet | not measured yet | - | - | - | - | - | - | - |
| B1 | BornCut NVENC (`--label borncut-nvenc`) | NVENC `p1`/`vbr`/`hq`/`fullres` + NVDEC decode (default), 12,000 kbps average, maxrate 18,000 kbps, bufsize 24,000 kbps; AAC 192 kb/s | 112.191 | 109.166 | 111.639 | 110.999 | 2.040 | 697.3 | 262.9 | 12,406 | 197 | 356.9 | Yes — `verify_render_sync.py --all-cuts` PASS (13,581 frames, 495 audio windows, 0 outliers) |
| B2 | BornCut x264 CPU (`--label borncut-x264-cpu`) | libx264 `faster`/High (CPU encode; NVDEC decode default on this machine), 12,000 kbps average, maxrate 18,000 kbps, bufsize 24,000 kbps; AAC 192 kb/s | 331.065 | not run | not run | 331.065 (1 run) | 0.684 | 968.9 | 1709.5 | 12,140 | 197 | 349.4 | Benchmark run OK (BornCut internal metadata + full decode); no separate `verify_render_sync.py` run on this output |

Column notes:

- **Peak RAM MB:** R1 = Resolve.exe working set peak from `benchmark_process.ps1` (private peak is in the same JSON); B1/B2 = sampled total working set peak of the BornCut CLI + FFmpeg tree from `benchmark_render.py` (B1 private peak 2,189.3 MB; B2 1,905.9 MB; B1 GPU peak/delta 2,370.8 / 1,519.4 MB; B2 1,830.8 / 900.7 MB). Not the same scope.
- **CPU s:** R1 = Resolve.exe CPU delta between first and last sample; B1/B2 = sum of CLI + FFmpeg CPU seconds (B1 3-run mean 262.9 s; B2 single run 1,709.5 s = CLI 0.578 + FFmpeg 1,708.875; CPU cores 2.37 vs 5.16). Not the same scope.
- **Actual bitrates / size:** from the rendered MP4; this is the honest check on Resolve's 12000 Kb/s cap versus BornCut's 12,000 kbps average target. B2 actual video 12,140 kb/s, audio 197 kb/s, 349,426,843 B = 349.4 MB decimal; the output was kept in the temp benchmark run folder (`--keep-outputs`).
- **B2 run detail:** single final-build run measured with background desktop load, 1 attempt, 107 threads, 46 FFmpeg child processes, GPU decoder max 43 %, temp peak 736.8 MB, write 867.6 MB, stages chunk 302.83 / mux 6.82 / verify 20.86 / uncovered 0.56 s. A 3-run x264 mean has not been run yet (an earlier same-tuning single run at 09:24 was 221.472 s / 1.022x under lighter load; see Run notes).
- **Byte units:** MB = 1,000,000 bytes (decimal); GPU MB = MiB × 1.048576.

Output parity record:

| Row | Output file | Container / codec / profile | Resolution / fps | Duration / frames | Video kb/s | Audio codec / kb/s | Size MB | Notes (skipped/free-UI-defaulted settings, verification result) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| R1 | | | | | | | | |
| B1 | `borncut__youtube_1080p60_12Mbps.mp4` | MP4 / H.264 High / yuv420p | 1920x1080 / 60 | 13,581 frames / 226.35 s | 12,406 | AAC / 197 | 356.9 | Final check output (356,873,098 B, SHA-256 `778A36B3348B00A6AE852462CD4CCF9467359562022F2B8325449000E292FB9F`); `verify_render_sync.py --all-cuts` PASS; NVENC + NVDEC, 1 attempt |
| B2 | `borncut__youtube_1080p60_12Mbps.mp4` | MP4 / H.264 High / yuv420p (libx264) | 1920x1080 / 60 | 13,581 frames / 226.35 s (3:46.35) | 12,140 | AAC 48 kHz stereo / 197 | 349.4 | Final-build single measured run (background desktop load): 349,426,843 B, x264 1 attempt, 107 threads, 46 FFmpeg child processes; output kept in the temp benchmark run folder (`--keep-outputs`); benchmark run OK = BornCut internal metadata + full decode verification passed; no separate `verify_render_sync.py` run on this output |

Run notes:

- Resolve Help > About string: _not recorded yet_
- Free UI fields absent or defaulted: _not recorded yet_
- Machine / GPU / driver / CPU: _not recorded yet_
- Output verification commands and results (R1): _not recorded yet_
- BornCut B1 evidence: `test-output\bench\final-hw-long-nvenc.json` / `.md` (runs 112.191 / 109.166 / 111.639 s, mean 110.999 s, 148 threads, 25 FFmpeg processes; measured with background desktop load); final output verification in `test-output\round3\render-final-check\sync-all.txt` (all-cuts PASS, elapsed 1051.3 s: 13,581/13,581 frames, 495 windows, 0 outliers, offsets min -4.69 / median 0.00 / max +3.31 ms, PSNR 620/620 min 44.1 / median 47.5 dB). The same output is the 124-cut NVENC final check in `docs/features/export.md`.
- BornCut B2 evidence: `test-output\bench\final-long-youtube-x264.json` / `.md` — final-build single measured run with background desktop load: 331.065 s (0.684x), 1 attempt, WS 968.9 MB, private 1,905.9 MB, GPU peak/delta 1,830.8 / 900.7 MB, GPU decoder max 43 %, CPU 5.16 cores (43.0 % of 12), total CPU 1,709.5 s (CLI 0.578 + FFmpeg 1,708.875), 107 threads, 46 FFmpeg child processes, temp peak 736.8 MB, write 867.6 MB, stages chunk 302.83 / mux 6.82 / verify 20.86 / uncovered 0.56 s, output 349,426,843 B (349.4 MB), video 12,140 kb/s, audio 197 kb/s, 13,581 frames / 226.35 s. Output kept in `%TEMP%\borncut-bench\final-long-youtube-x264\runs\run-1\borncut__youtube_1080p60_12Mbps.mp4` (`--keep-outputs`). Benchmark run OK = BornCut internal metadata + full decode verification passed; no separate `verify_render_sync.py` run on this output. Earlier same-tuning single run (`test-output\bench\opt-long-youtube-x264.json` / `.md`, 2026-12-30 09:24, lighter load): 221.472 s / 1.022x, WS 979.8 MB, private 1,909.8 MB, GPU peak/delta 2,077.2 / 796.9 MB, CPU 6.83 cores, 349,423,138 B.
- Resolve R1 remains **not measured yet**; Resolve was not launched and no Resolve settings were changed.
