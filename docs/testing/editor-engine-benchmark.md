# Windows timeline engine benchmark

**Recommendation: retain the native BornCut preview.** GES sustained 60 fps
with a smaller memory footprint in its clocked headless path. BornCut started
and sought faster in its tested path, and already sustained 60 fps while
submitting to its composition swap chain. GES is a viable candidate for a
reversible integration trial if memory becomes a product constraint. The
observed memory gap is not evidence for a particular BornCut code change:
the paths have different decode APIs, rendering boundaries and audio clocks.

## Reproduce

Run from the repository root. Use the existing release `probe.exe` of the
revision under test and the SHA-256-verified Shotcut Windows portable ZIP from
its [official release](https://github.com/mltframework/shotcut/releases/tag/v26.11.15).
Extract under ignored `test-output`; point `-MltRoot` at its `Shotcut` directory.
The scripts do not fetch or install anything. Use fresh output paths.

```powershell
./scripts/benchmark_editor_windows.ps1 `
  -Project test-output/timeline/playfix/projects/p220-nosong.json `
  -BornCutProbe test-output/next6/candidate.exe `
  -MltRoot test-output/editor-benchmark/shotcut/Shotcut `
  -Output test-output/editor-benchmark/repeat
python -B scripts/summarize_editor_benchmark.py test-output/editor-benchmark/repeat
python -B scripts/editor_benchmark.py test-output/timeline/playfix/projects/p220-nosong.json `
  test-output/editor-benchmark/verify-repeat --mlt test-output/editor-benchmark/shotcut/Shotcut --verify-mlt
```

For GES, download the [official GStreamer 1.26.11 Windows MSVC x64 runtime
MSI](https://gstreamer.freedesktop.org/data/pkg/windows/1.26.11/msvc/gstreamer-1.0-msvc-x86_64-1.26.11.msi)
under `test-output`. The extractor checks the publisher's independent HTTPS
checksum, opens the MSI database read-only and maps files from embedded CABs
using an existing 7-Zip executable. It never invokes the installer.

```powershell
./scripts/extract_editor_gst.ps1 -Msi test-output/editor-benchmark/gst-1.26.11.msi `
  -SevenZip 'C:/Program Files/7-Zip/7z.exe' -Output test-output/editor-benchmark/gst-repeat
./scripts/benchmark_editor_windows.ps1 `
  -Project test-output/timeline/playfix/projects/p220-nosong.json `
  -GesRoot test-output/editor-benchmark/gst-repeat/runtime `
  -Output test-output/editor-benchmark/ges-repeat
python -B scripts/summarize_editor_benchmark.py test-output/editor-benchmark/ges-repeat `
  --manifest test-output/editor-benchmark/verify-repeat/frames.json
python -B scripts/benchmark_editor_ges.py test-output/timeline/playfix/projects/p220-nosong.json `
  test-output/editor-benchmark/gst-repeat/runtime test-output/editor-benchmark/ges-verify-repeat `
  --verify-cuts --dump-graph --registry test-output/editor-benchmark/ges-repeat/gst-registry.bin
```

Add `-MltRealtime` with `-MltRoot` to use the native SDL2 consumer instead of the
synchronous pull adapter. Pass all three runtime options to rotate arms in one
invocation. Use a clean session so inherited benchmark or decode overrides do
not affect the runs.

The workload is the existing next6 stress project: 220 shots from seven real
source files (189 Apex shots, 31 Valorant shots), 14,376 timeline frames
(239.600 seconds). Keep that mix to reproduce next6. The target is 854×480 at
60 fps, with game audio and no song. `frames.json` records absolute source
paths, project-order starts and half-open source intervals. MLT uses inclusive
out points; XGES uses nanoseconds rounded at absolute timeline boundaries so
serialization introduces no gaps. The manifest and both XML files matched all
220 cuts structurally. The XGES file was not runtime-validated.

Warm up both arms, then alternate execution order across three fresh-process
pairs. OS file caches are not flushed. Each arm uses an isolated data directory.
The common seek inputs are `(i * 7919 + 13) % 14376` for `i = 0..39`. Run without
machine-wide decode overrides or ad hoc tracing. First-image time is measured
inside each probe; process wall time and resource samples are logged separately.

- **BornCut:** stock next6 probe with Media Foundation/D3D11VA, muted WASAPI
  mix clock and offscreen composition swap-chain submissions. First-image
  latency includes engine initialization but excludes project load. Drops and
  gaps refer to submitted timeline pictures, not monitor scanout. Seek success
  requires a fresh presentation of the requested timeline position; it does
  not verify source pixels independently.
- **MLT:** native `libmlt-7.dll` from Shotcut, `avformat` producer, 854×480 RGBA
  plus 48 kHz stereo PCM pulls. First-image latency includes library and XML
  graph setup. The harness paces successful pulls against a monotonic clock,
  retains late frames and does no presentation or audio-device output. Report
  arrivals by 60 seconds and cut pull gaps; do not treat them as viewer drops
  or as measurements of MLT's asynchronous playback consumers.
- **GES:** constructs and verifies the full audio/video graph through GES C
  APIs from the same source ranges. The first-frame graph dump shows NVIDIA
  `d3d12h264dec` and `avdec_aac`. The clock-synchronized RGBA appsink receives
  timestamped video; a synchronized `fakesink` consumes decoded audio. There is
  no audio device or video presentation. The measured fresh processes reuse a
  warmed isolated plugin registry. The cold-registry warm-up required 4.42 s
  to first preroll; a separate fresh-registry smoke run took 11.22 s.
- **MLT real-time:** `sdl2` consumer with `real_time=1`, buffer 12, prefill 6,
  software video output and SDL dummy video/audio drivers verified before
  starting the consumer. Measures rendered `consumer-frame-show` callbacks.
  SDL renders into its dummy backend; this is not Windows presentation or
  WASAPI audio. Seek numbers are from the separate MLT synchronous probe.

Raw samples in `root-process.csv` are sampled every ~250 ms for the root PID:
CPU seconds across all threads, working set and private bytes. These adapters
decode in process. The separate PID-based Windows GPU Process Memory samples
sum the reported dedicated/shared instances per PID; absence of instances is
reported separately from a measured zero. To repeat, launch the benchmark in
its own PowerShell process and run `scripts/sample_editor_gpu.ps1 -RunnerPid
<benchmark PowerShell PID> -Output <new CSV>` from another process. Join on
the PID saved in each run's `process.txt`.

## Results

All three measured runs on each available arm exited successfully. Raw evidence
is under `test-output/editor-benchmark/`: `interleaved/*/stdout.txt`,
`interleaved/*/stderr.txt`, `interleaved/*/root-process.csv`,
`interleaved/gpu-process.csv`, and `summary.jsonl`.

| BornCut swap-chain submission | Range across three runs |
|---|---:|
| First picture including engine setup | 425–572 ms |
| Exact seek median / p95 | 45.5–53.5 ms / 75–92 ms |
| Drops / timeline skips / audio underruns | 0 / 0 / 0 in every run |
| Longest submission gap at a cut (106 cut intervals per run) | 20.2–22.1 ms |
| Longest submission gap anywhere | 22.3–33.7 ms |
| Root CPU time, all phases | 15.1–16.0 s |
| Root peak working / private memory | 535–545 / 803–813 MiB |
| Root peak dedicated / shared GPU memory | 342 / 174–177 MiB (two sampled runs) |

| MLT synchronous software graph pull | Range across three runs |
|---|---:|
| First graph image including XML load | 3.40–4.11 s |
| Seek median / p95 | 69–89 ms / 323–420 ms |
| Seek and sequential positions reported | 40/40 and 3,600/3,600 per run |
| Target positions delivered by 60 s | 2,649–2,822 of 3,600 |
| Wall time to final pull | 76.3–82.1 s |
| Longest cut pull gap | 415–483 ms |
| Root CPU time, all phases | 201–213 s |
| Root peak working / private memory | 655–661 / 2,229–2,235 MiB |
| Root GPU memory instances | None observed |

In the separate MLT mapping pass, all 440 cut endpoints matched the engine's
decoded frame timeline position, original producer resource and source frame
position. The pass also recorded a SHA-256 fingerprint of each returned
picture (`mlt-verify.jsonl`). This verifies MLT's source-position metadata and
successful image retrieval, not independent cross-decoder pixel equivalence.

BornCut's native preview handled this workload in real time. The direct MLT
pull incurred substantial cut stalls and did not maintain real time. These
are separate measurement boundaries and hardware paths: the absolute times
are useful within each arm, but do not quantify a preview speed ratio. No
product change or new distribution was justified.

| GES 1.26.11 clocked headless output | Range across three runs |
|---|---:|
| First preroll, including graph creation, warmed registry | 1.387–1.390 s |
| Accurate seek median / p95 | 167–173 / 206–211 ms |
| Requested seek positions received | 40/40 per run |
| Distinct frames by 60 s / missing positions | 3,600 / 0 per run |
| Longest gap at a cut / anywhere | 18.0–18.3 / 18.8–19.1 ms |
| Root CPU time, all phases | 42.2–44.5 s |
| Root peak working / private memory | 502–515 / 558–568 MiB |
| Root peak dedicated / shared GPU memory | 104–105 / 134–135 MiB |

GES runs are in `test-output/editor-benchmark/ges-measured/` with
`ges-summary.jsonl` one directory up. These three runs were consecutive after
the original BornCut/MLT interleaved batch, before the MLT SDL2 batch. No claim
is made that the 2–4 ms difference in cut gaps is a GES presentation advantage.

The GES C API read-back matched all 220 source assets, starts, inpoints and
durations, totaling 239.600 s. The separate paused-seek sweep matched **439/440**
cut-endpoint timestamps. At requested timeline frame 6263, the final frame of
the `23.56.14.27` Apex cut, the returned buffer PTS was 104.400 s (frame 6264,
the following cut). The verifier flagged the mismatch and exited nonzero.
This is a timestamp check plus clip mapping read-back, not an independent
comparison of decoded source pixels. See `ges-verify.jsonl`, `ges-verify.stderr`
and `ges-verify/first-picture.dot`.

Targeted retesting reproduced the miss on all four requests for frame 6263,
and a request for frame 6262 also returned frame 6264. A separate three-second
playback from frame 6155 delivered both 6262 and 6263 in order before the cut.
The observed miss is in paused seek/preroll, not continuous playback across
that cut. See `ges-seek-repro.jsonl`, mismatch graphs in `ges-seek-repro/`, and
`ges-boundary-play.jsonl`. The combined three-arm runner also passed a
three-second smoke run (`three-arm-smoke/`).

| MLT SDL2 real-time read-ahead, dummy drivers | Range across three runs |
|---|---:|
| First render callback, including graph load | 3.37–3.50 s |
| Distinct rendered positions in 60 wall seconds | 3,644–3,646 |
| Missing positions within delivered timeline span | 0 per run |
| Longest gap across a cut / anywhere | 146–158 ms |
| Root CPU time, playback without seek phase | 133.6–135.5 s |
| Root peak working / private memory | 606–612 / 2,176–2,179 MiB |
| Root GPU memory instances | None observed |

The asynchronous SDL2 consumer showed substantially shorter cut gaps than
the MLT synchronous pull probe. The dummy clock
advanced about 0.7–0.8 timeline seconds beyond 60 wall seconds; its callback
count is not a drop or A/V drift guarantee for a physical device. These runs
did not measure seeks. See `test-output/editor-benchmark/mlt-realtime/`,
`mlt-rt-summary.jsonl` and `mlt-rt-gpu.csv` in its parent.

## Runtime and distribution

Test hardware: Ryzen 5 5600 and GeForce GTX 1650 (4 GiB, driver 621.47).
BornCut is the release probe at `280f74c`, SHA-256
`786CA90D8ECC25A0D367EA6C3BC9023F9E769A129D7C084A289778C886F12879`.
Its existing full next6 distribution is 213,003,218 bytes (39 files).
Shotcut 26.11.15 carries MLT 7.43.0. The portable archive is 196,097,953 bytes
and its complete extracted application is 499,251,302 bytes (4,672 files).
Those are full application sizes; neither establishes the incremental size of
a curated playback runtime. Official Shotcut ZIP SHA-256:
`d704c12a8ce6d1fbe1a13155578ee5cf36b749a26503500cce38d8e68f900b0d`.

BornCut's code is MIT and its preview uses Windows platform APIs; the existing
export stack has its own notices. MLT's framework is LGPL, with GPL modules;
Shotcut is GPL. GES uses the LGPL; a GStreamer bundle needs a plugin-by-plugin
review, including codec components and any external libraries. Either
alternative adds a Windows plugin/DLL distribution and update surface. A real
integration would need an exact redistributable bill of materials and
applicable source/notice obligations, rather than embedding an editor bundle.

GES packaging evidence: the official 1.26.11 MSVC x64 MSI (88,322,048 bytes)
was verified against its publisher SHA-256
`31cbc21fa0950b5c1e79c80959b2799805cb05a7a35953a13a9f790776137605`
and extracted as data under `test-output/editor-benchmark/gst-verified/`.
The runtime contains 1,266 files (322,344,477 bytes) after deduplicating
identical mapped files. See `publisher-sha256.txt` and `runtime-files.csv`
in that directory and `gst-extraction.txt` one directory up.

## Follow-up: bound the native inactive reader cache

The GES first-picture DOT graph shows one connected `d3d12h264dec7`, three
buffers (9,331,200 bytes) in the decoded source queue, and one of three
slots occupied in the playsink video queue. The appsink's four-buffer cap
is set by our adapter. In repeated boundary seeks, the connected
`uridecodebin193` stays named the same but its decoder changes through
`d3d12h264dec9`, `11`, `13`, `15`, and `17`. These snapshots show decoder
replacement inside a reused bin for those seeks. They do not establish
GES's decoder-surface pool size or the lifetime of disconnected decoders.
Evidence: `ges-verify/first-picture.dot` and `ges-seek-repro/seek-mismatch-*.dot`
under `test-output/editor-benchmark/`.

BornCut has three decoder workers, each retaining up to two Media Foundation
source readers, including its current reader. Separately, each worker queues
six decoded frames and recycles shared NV12 textures. The sole experimental
change caps open readers at one per worker, removing the inactive cache entry
while keeping worker count, lookahead, frame queues, and audio unchanged. This
tests whether idle reader retention explains part of the memory footprint;
the expected tradeoff is more reader opens when the same worker returns to
a recently used source.

The A/B compares the unmodified next6 probe against a release probe built
with the one-line cap in an isolated Cargo target directory. Both use the
same game-audio decode and muted WASAPI output, hardware video decode,
composition swap-chain submission, 40 deterministic paused seeks and exact
220-shot fixture. A two-second post-edit pair runs first to warm both
probes and check playback around the restored first cut. Three 60-second
pairs then alternate order. As in the earlier benchmark, Windows memory
counters report sampled root-process peaks rather than allocation totals.
The local runner, candidate binary, patch and raw samples are under
`test-output/editor-benchmark/` (`run-reader-cap.ps1`, `reader-cap/`).

The two-second restore-after-edit check submitted 119/119 pictures on both
builds with no skips, late pictures or audio underruns. The worst cut
interval was 19.1 ms on next6 and 18.8 ms on the cap. Trim-to-play was
40/44 ms and reorder-to-play 116/121 ms, respectively.

| Same native boundary, three 60 s runs each | next6: two readers | Experiment: one reader |
|---|---:|---:|
| Peak working set | 538–548 MiB | 391–396 MiB |
| Peak private memory | 809–819 MiB | 547–554 MiB |
| Peak dedicated GPU memory | 342 MiB | 230–233 MiB |
| Peak shared GPU memory | 174–178 MiB | 147–150 MiB |
| First picture including engine setup | 393–414 ms | 397–430 ms |
| Seek median / p95 | 45–46 / 72–76 ms | 44.5–46 / 63–64 ms |
| Probe wall-slot drops | 0 in all runs | 0 in all runs |
| Timeline skips | 0 in all runs | 0, 0, 1 |
| Longest interval at a cut | 19.3–19.9 ms | 18.9–29.1 ms |
| Longest interval anywhere | 20.2–24.5 ms | 21.0–45.2 ms |

**Keep next6's cap.** The candidate saved 254–269 MiB of private memory
and 110–113 MiB of dedicated GPU memory in paired runs and improved seek
p95. It also introduced one timeline skip and a 45.2 ms submission gap in
the third run. These are distinct from the probe's wall-slot drop count.
That cadence regression is enough to withhold this otherwise worthwhile
memory lever. The released source setting was restored; the candidate and
one-line patch remain under ignored `reader-cap/`, with `summary.jsonl`
and per-run logs. All seven candidate playback library tests passed,
including the post-edit lookahead test.

## UI-frame gap during playback (the 197 ms trace)

The eventless gap came from the test driver. UI Automation tree queries are answered on the app's
UI thread, and `scripts/ui.ps1` searches the whole tree before it invokes a button. In the seven
`test-output/frame/base*` traces that contain the gap, it starts 6.64-6.72 s after `play_start`,
when the driver (6 s sleep, then a new `ui.ps1` process) looked up "Pause montage".

Release build, Shots page, 54 files / 194 shots, 60 Hz display, 60 s per run:

| Runs | UI gaps over 50 ms |
|---|---|
| Three with no UIA call during playback | 0, 0, 0 (max 19.9-24.8 ms) |
| Two with a whole-tree query every 10 s | 5, 5 (467-494 ms, one per query) |

Do not query the tree while measuring frame times: look elements up before playback and end the
measured window before the next lookup.
