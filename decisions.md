# Design Decisions

> Records notable design choices and their rationale.
> Add new entries at the top. Headings carrying a release version end in `(X.Y.Z)` (checked by `scripts/check-release.ps1`).

---

## 2027-01-02: First public release and lean FFmpeg build (1.2.1)

- Version 1.2.1 is the first public release. BornCut ships its own smaller `ffmpeg.exe` built from pinned upstream sources (FFmpeg 9.1, x264, dav1d, zlib, LAME 3.100, nv-codec-headers and the MinGW runtime) under GPL v2 or later, without `--enable-small` and without network support because the app and yt-dlp download files themselves.
- The build enables NVDEC (without cuvid decoders), NVENC, libx264, AAC, MJPG, PCM s16le/f32le, rawvideo and libmp3lame. `installer/ffmpeg.sha256` pins the binary; `BornCut-FFmpeg-source.zip` is published next to each release and listed in `SHA256SUMS.txt`.

## 2027-01-01: Export names, platform quality levels, list multi-selection (1.2.0)

- Export settings store a Windows-safe output name and one named quality level per platform; old projects map their bitrate to the nearest level. Identical vertical platforms render once and copy the verified file; Instagram peaks are capped at 25 Mbps.
- Clips and Shots support Ctrl/Shift multi-selection and batch row actions, and undo snapshots include list selections alongside the project. Shot rows show a short source label beside the duration.

## 2027-01-01: Editable downbeats (1.1.0)

- Keep the song stationary during phase correction. Persist the planner's last grid and cached inputs as optional project data; group the grid and fitted shot ranges in the same undo step.

## 2027-01-01: First release (1.0.0)

- Version 1.0.0 in `native/Cargo.toml`; the exe properties, the footer and the MSI read it from there.
- Release files are built by `scripts/release.ps1`: build paths are remapped, and the MSI and portable zip come from one staged folder.

## 2026-12-30: Clip checks and Apex knock default (next7 phase 1)

- Clip inclusion is a per-clip checkbox stored as `Project.excluded_files` (default: all checked). It is separate from multi-select and Remove. Old projects keep their effective choices, including a legacy disabled game group, which stays unchecked until one of its clips is checked.
- Newly detected Apex shots start included only when the typed kind is `KnockedDown` or `Fight` and the detector enabled them. Elimination-only and assist shots, including assist-knocks, start excluded. Other games keep the detector's proposal.
- Shot view filters never change inclusion. `Select all visible shots` changes only the visible rows, and each bulk change is one undo step.

## 2026-12-30: Timeline preview windows and Clips song selection (0.1.0)

- Start playback by preparing a bounded window at the playhead, then prefetch local windows into one native player. Direct trimmed source items were ruled out by the playback probe: some overran their duration and others skipped the start. Mixed windows use the montage song clock and stay separate from export.
- Edit the shared project song in Clips, including before any video is imported. Scan and analysis keep the current song. Stale picker or fetch results cannot overwrite it.
- Start file dialogs in a validated Windows folder. Automated runs can use `BORNCUT_DATA_DIR` to isolate BornCut storage without redirecting Windows known folders.

## 2026-12-30: Fit-mode trim zoom lock (0.1.0)

`e13b847` (`GUI: keep timeline zoom steady while trimming in Fit mode`, parent `474df29`,
2 files, 122 insertions / 1 deletion) fixes a trim bug found during end-to-end validation.
Still `0.1.0`.

### Lock press-time Fit zoom during a trim gesture

- **Decision**: when a trim starts in Fit mode, `TimelineState` records the press-time zoom in
  `zoom_lock` and `TimelineDrag::Trim` carries `refit_on_release`; `view_for` freezes
  `px_per_sec` and `view_start` for the drag, and release, cancel (Esc) and project swaps call
  `clear_zoom_lock()` to restore Fit. Trims that start in a manually zoomed view keep normal
  zoom behavior. New test `zoom_lock_freezes_fit_zoom_during_trim_and_refits_after`.
- **Why**: in Fit mode the fit zoom is derived from the current timeline duration, so extending
  a clip rescaled the fit zoom on every pointer move. The dragged edge ran away from the
  pointer: dragging to 2.0 s overshot to 2.2167 s instead of 2.0 s (px/s 196.667 to 182.122).
  Freezing the press-time view keeps pointer mapping stable for the gesture; refitting on
  release shows the new whole timeline.
- **Verification**: at `e13b847`, 281 Rust tests pass (core unit 222 passed + 1 ignored
  real-FFmpeg proxy smoke, integration 13, GUI 46), clippy clean; rustfmt is clean on changed
  files with the pre-existing `playback_probe.rs` diff remaining. In the end-to-end scenario the
  trim extended the first clip to 2.0 s with total 5.20 s exactly. Full release and scenario
  facts are in `docs/build/build-and-release.md` and `test-output/timeline/RESULTS.md`.
- **Impact**: `native/crates/gui/src/timeline.rs`, `native/crates/gui/src/main.rs`.

---

## 2026-12-30: Montage timeline editor, cached proxy playback and non-destructive edits (0.1.0)

The `timeline` branch (`e13b847`, including `474df29` brand and the `e13b847` Fit-mode trim
zoom lock; base `main` `b965498`, not merged) adds a mouse-first montage timeline to the Shots tab. Still `0.1.0`; project schema stays `schema: 1` with defaults for the
new optional fields. `dist\` and `main` are untouched.

### Timeline card, mouse-first editing and non-destructive edits

- **Decision**: the Shots tab carries a full-width 224 px timeline card below the shot list and
  compact preview: 32 px toolbar, 24 px overview, 136 px canvas (28 px ruler with an 8 px range
  lane, 62 px video row, 32 px song row, 6 px scrollbar), fixed 164 px track headers and one
  playhead carried across rows. Toolbar: Split, Remove, Undo, Redo, Remove range, playhead/total
  time, Snap, zoom out/in, Fit, More. More and right-click context menus share: Duplicate clip,
  Start here, End here, Reset to detected range, Split at playhead, Remove from timeline,
  Add/Remove beat marker, Clear range. Headers hold mute + level sliders for game and song and
  `Add song`. Pointer gestures are single-button press/drag/release with Esc restoring the
  pre-gesture snapshot: edge drag trims one boundary with ripple (minimum 6 frames / 0.10 s),
  body drag past 4 px reorders, ruler drag scrubs, range-lane drag selects a range (2 px
  threshold), song drag changes the offset (3 px threshold), wheel scrolls 80 px per notch and
  Ctrl+wheel zooms 1.25x per notch around the pointer. Trim/range snap to cut boundaries and the
  playhead within 8 px when Snap is on. Undo entries are one per gesture; level and mute slider
  changes coalesce within 600 ms.
- **Decision**: core `timeline_edit.rs` owns the frame-exact `TimelineLayout`, `TimelineView`
  (fit, zoom around anchor, clamped scroll), hit testing and pure edit APIs: `trim_shot`,
  `split_shot`, `reorder_included_shot`, `duplicate_included_shot`, `remove_from_timeline`,
  `remove_timeline_range`, `trim_edge_at_frame` (Start here / End here), `set_song_offset` and
  the song-marker helpers. Undo/redo snapshots stay in the GUI. Every split, duplicate, trim and
  range edit sets `profile = None` while keeping/clamping `detected_in`/`detected_out`, so
  re-analysis keeps user-edited shots and Reset to detected range still works. The old windowed
  trim bar (`trim.rs`) was removed in `116a67b`.
- **Why**: a timeline with fixed track headers and a single playhead matches how montage cuts
  are actually assembled and reviewed, while keeping the edit model pure and testable without
  the GUI. Marking edited shots `profile = None` prevents a later re-analysis from overwriting
  hand edits, and the non-destructive shot model keeps Reset available.
- **Impact**: `native/crates/core/src/timeline_edit.rs`, `native/crates/gui/src/timeline.rs`,
  `shots.rs`, `main.rs` (shortcuts and typing guard), `analyze.rs` re-analysis policy.

### Knock ticks and manual song beat markers

- **Decision**: detected `EventKind::KnockedDown` events of included shots are projected onto
  the timeline as amber ticks on the video row; ticks within `KNOCK_EDGE_INSET_PX = 6` px of a
  clip's visible edges are hidden because the cut already represents them. Manual song beat
  markers are stored in `MusicRef.beat_markers` in song-source seconds, added by
  double-clicking the song row (400 ms / 6 px window) or via the menus, removed with Delete (a
  selected marker takes priority over removing a clip) or the menu, and persisted in the
  project. Dragging a marker slips `MusicRef.offset` so the marker follows the pointer, snapped
  to the nearest knock tick within 8 px. Markers are normalized, clamped and deduplicated at
  1/240 s.
- **Why**: knocks are the natural musical accents in gameplay footage, so showing them beside
  the song row helps line cuts up with the music without adding a beat detector. Keeping
  markers as explicit, undoable project data makes the guide layer predictable.
- **Limit**: manual beat markers are visual guides only. The renderer, proxy audio mix and XML
  export never read `beat_markers`; there is no automatic beat detection, beat-synced retiming,
  transition or effects feature.
- **Impact**: `model.rs` (`MusicRef.beat_markers`), `timeline_edit.rs` marker helpers,
  `timeline.rs` (GUI knock/marker rendering and interactions).

### Cached proxy playback, lazy media and bounded cache

- **Decision**: timeline playback uses a cached 480x270 60 fps H.264 (libx264 ultrafast, CRF 30)
  + AAC 96 kbps proxy (`PROXY_VERSION` `proxy-v1`) on the compact preview surface through the
  same WMF `Player`. `timeline_proxy.rs` caches per-shot MOV segments keyed by source identity,
  source frame range, encoder tag and version, and assembles a full MP4 keyed by frame
  count/duration, effective game/music levels, segment keys and the normalized song (identity,
  offset, duration; beat markers do not change the key or audio). Level, mute, offset and
  in-place song changes re-assemble from cached segments; only changed/edited shots re-render
  segments. The audio mix reuses the render audio graph. Edits pause playback and invalidate the
  proxy (`invalidate_timeline_playback`).
- **Decision**: visible-only filmstrip tiles (85x48) and waveform peaks (4 kHz mono PCM, up to
  `MAX_WAVE_BINS = 8192`) are produced by `timeline_media.rs` and stored in `MediaCache`
  (`media_cache.rs`): bounded LRU disk cache under
  `%LOCALAPPDATA%\BornCut\cache\timeline`, default 256 MiB (`DEFAULT_MEDIA_CACHE_BYTES`),
  override `BORNCUT_TIMELINE_CACHE_MB`, atomic temp+rename inserts and eviction to the byte cap.
  Cache hits skip FFmpeg. The GUI requests media only for the visible range, debounced 100 ms,
  and cancels stale generations. Optional tracing via `BORNCUT_TIMELINE_TRACE=<path>` logs
  `app_view_ms`, `media_request`/`media_done`, `proxy_built`, `proxy_open_ms`, `first_frame_ms`,
  `play_end`, `invalidate` and related events.
- **Why**: playing the original clips through WMF stutters across clip boundaries and cannot
  reflect levels, mutes or song offset; a single small proxy gives continuous montage playback
  while keeping exports sourced from the original clips. A byte-bounded cache prevents timeline
  scrubbing from filling the disk.
- **Impact**: `timeline_proxy.rs`, `timeline_media.rs`, `media_cache.rs`, GUI `preview.rs`,
  `player.rs`, `timeline.rs`, `main.rs`. Proxy is preview-only; exports never use it.

### Mute flags, song offset and verification

- **Decision**: `ExportSettings.game_muted` and `music_muted` (default false) zero only
  `effective_game_level()` / `effective_music_level()`; the stored sliders are unchanged.
  Render and proxy use the effective levels. `MusicRef.offset` (clamped by `effective_offset()`)
  trims the song in render, proxy, XML export and `scripts/verify_timeline.py`; XML export uses
  the stored `game_level`/`music_level` (mute flags are not applied to XML fade math) and shifts
  the song clip `<in>/<out>` by the offset. `ExportSettings` and `MusicRef` keep defaults for
  older projects.
- **Verification (at `e13b847`)**: **281 Rust tests** pass — borncut-core unit 222 passed + 1
  ignored real-FFmpeg `timeline_proxy::tests::real_proxy_smoke`, runner integration 13,
  borncut-gui unit 46; `scripts/test_verify_render_sync.py` 22 tests. Clippy `-D warnings` is
  clean; rustfmt is clean on timeline-changed files, with one pre-existing unrelated diff in
  `native/crates/gui/examples/playback_probe.rs` (do not claim full-repo fmt clean). Evidence in
  `test-output\timeline\`: scenario-3 CLI render 4.80 s passes `verify_render_sync.py --all-cuts`
  (3 cuts, 13 windows, 0 outliers, offsets 0.00 ms, corr min 0.9382, PSNR 15/15 min 45.7 / median
  48.2 dB); mute renders verified by volumedetect (unmuted mean -27.2 / max -5.8 dB; game muted
  -46.3 / -30.1; music muted -27.2 / -6.1; all muted -91.0 / -91.0); song-offset tone renders
  verified (offset 0 first 0.8 s 440 Hz; offset 2 880 Hz; offset 3 880 Hz then 220 Hz at 1.3 s);
  beat-marker render offsets 0.00 ms and PSNR 15/15 min 45.6 / median 48.4 dB, with 7 audio
  windows flagged because the verifier models game audio only; VFR Resolve XML check
  `verify_timeline.py` OK (3 clips, 1757 frames, 3 markers, max frame round-trip error 4.67 ms,
  no song); old project opens (`shots-out/old-project.png`: 24 shots, 16 included, 4:46.12,
  missing sources red). End-to-end scenario (`test-output\timeline\RESULTS.md`): temporary
  handler-level pointer bridge + UIA buttons (no physical mouse drag) — trim 1.6 -> 2.0 s /
  total 5.20 s; range removal to 4 shots / 4.70 s / 282 frames; reorder `s77` first; undo/redo;
  beat marker 2.6 s dragged to first knock 1.55 s (offset 1.049986); GUI export defaults
  YouTube 1920x1080 / Vertical 1080x1920 8.4 / 8.5 MB, 282 frames, 4.700000 s, NVENC 1 attempt;
  GUI YouTube sync 4/4 cuts offsets 0.00 ms PSNR 20/20 min 45.5 / median 47.6 dB with 1
  music-model correlation outlier (corr 0.8483); music-muted CLI render PASS (4 cuts, 9 windows,
  0 outliers, offsets 0.00 ms, corr min 0.9883, PSNR 20/20 min 44.6 / median 48.5 dB); reopen
  persists order and offset 0:01.05; narrow 920x620 client (922x623 capture) toolbar fits
  (x 1996-2860, no overlap). Runtime debug runs: 220 shots WS 280.1 MB / private 254.5 MB,
  `app_view_ms` median 38 / p95 57 / max 70; 124 cuts WS 316.7–321.7 MB / private ~299 MB,
  median 36 / p95 52 / max 59; zoomed 220 media 28.45 s cold for 42 items, Fit 8 items 686 ms,
  cache 188 files / 16.9 MB. Trace `trace-scenario3-muteall.log`: `proxy_built build_ms=224
  rendered=0 reused=3 full_hit=false`, `proxy_open_ms 168`, `first_frame_ms 72` then `34`,
  `play_end pos=4.804`. Builds: `BornCut.exe` 6,150,656 bytes, SHA-256
  `99F1C13869C208702ECF82EAFE2E179C7FCB84FD79908A0E5AD61C64A31F8550`; `BornCut-cli.exe`
  1,672,192 bytes, SHA-256
  `C05AEAB9B11A83ACFCCB693DA68829E1F604D8C16251043F8C93B9F0CA5405A0`; `dist-timeline\` 39
  files / 212,636,114 bytes, same relative file set as `dist\` (36 identical, 3 differ:
  `BornCut.exe`, `BornCut-cli.exe`, `assets/brand/borncut.ico`); release smoke shows
  `3 shots, 3 included, 0:04.80` (`shots-out/release-scenario3.png`), CLI `--help` exit 0.
  `dist\` and `main` untouched.
- **Limits**: end-to-end results are in `test-output\timeline\RESULTS.md`; no physical mouse
  drag was performed in the final run (synthetic motion injection failed
  `ERROR_INVALID_PARAMETER` 87; temporary handler-level pointer bridge removed before `e13b847`,
  not in release; buttons via UIA `InvokePattern`); high-contrast theme and 125% / 150% DPI
  scaling are untested; `verify_render_sync.py` models game audio only; no MSI was built or run
  for the timeline branch; `installer/assets/hero.bmp` remains placeholder.

---

## 2026-12-30: Upright three-tier BornCut brand mark (0.1.0)

- **Decision**: the BornCut mark is an **upright three-tier triangle**: apex pointing up, broad
  horizontal base at the bottom, divided by two parallel slanted transparent cuts (8 degrees)
  sloping slightly down to the right into a top apex triangle, middle trapezoid and base
  trapezoid. Fills and rims use a strictly neutral monochrome palette (`#E9E9E9`, `#CFCFCF`,
  `#737373`, `#404040`, `#181818`, `#0A0A0A`; every color has R = G = B) with silver apex and
  graphite middle/base tiers. Transparent cuts show the background through the mark; no white
  or opaque gap strokes are drawn.
- **Assets**: `assets/brand/` holds `borncut-icon.svg` (204x204 viewBox), `borncut-icon.png`
  (1024x1024 RGBA), dark/light `BornCut` vector lockups (`borncut-logo.svg`,
  `borncut-light.svg`, both 490x151; PNGs 980x302), `borncut.ico` (18,427 bytes; nine PNG-
  compressed 32-bit frames 16–256 px, rendered individually from SVG at each size; 16–32 px use
  a compact flat upright variant) and `borncut-preview.png` (1440x1312). `assets/brand/README.md`
  documents geometry, palette, files and checks. `gui/build.rs` embeds `borncut.ico` and
  `VERSIONINFO`; release and debug `BornCut.exe` RT_ICON payloads match the ICO's nine entries.
  `installer/assets/hero.bmp` remains placeholder installer art.
- **History**: the first brand commit `d4c1b40` drew the mark sideways as a right-facing play
  triangle; `474df29` corrected the geometry to the upright three-tier mark. Never revert to a
  right-facing play symbol. `dist\` and `main` were not rebuilt or changed for the brand
  commit; the branch candidate in `dist-timeline\` carries the corrected icon.
- **Why**: a right-facing triangle reads as a generic video Play button and loses the intended
  BornCut identity; an upright tiered triangle is distinctive at 16 px, matches the Born family
  layer language without copying another mark, and a strict neutral gradient keeps the icon
  legible on both dark and light Windows surfaces. True transparent gaps avoid halo artifacts.
- **Impact**: `assets/brand/`, `docs/project/overview.md`, `README.md`, `docs/build/build-and-release.md`;
  no application logic change beyond the embedded icon resource.

---

## 2026-12-30: Render/analysis optimization, NVDEC default with software fallback, benchmark and Resolve kit (0.1.0)

Final optimization pass on rendering and Apex analysis after the audio-offset follow-up. Still
`0.1.0`; project schema, cache format, detector rules and render time mapping are unchanged. Code
committed at `6fcbbf0`; test-only `fake_ffmpeg.rs` fix at `ee7176e` (no app binary change).

### Probe-selected NVDEC decode default with bounded software fallback

- **Decision**: render cut inputs decode with NVDEC (`-hwaccel cuda -hwaccel_output_format cuda
  -threads 4`, frames downloaded with `hwdownload,format=nv12`) only when a real probe succeeds.
  The probe runs a 1-frame libx264 encode followed by NVDEC decode, has a 15 s timeout per step
  and is cached per FFmpeg path. On failure (or when the probe cannot run) rendering falls back to
  bounded software decode with GPU frames off. `BORNCUT_CUDA_DECODE=1` forces CUDA on, `=0`
  forces software; invalid values follow the probe. GPU plans prefix filters with
  `hwdownload,format=nv12,` and skip scale/pad when the source matches the output size.
- **Why**: NVDEC moves H.264 decode off the CPU so NVENC encodes are not decode-starved; a
  probed fallback keeps machines without working CUDA decode (or with an FFmpeg build lacking
  NVDEC) on the previous software path, and `BORNCUT_CUDA_DECODE=0` gives memory-constrained
  machines an opt-in low-GPU mode.
- **Measured** (3-run means; decimal MB = 1,000,000 bytes; GPU MB = MiB × 1.048576; long =
  124-cut / 226.35 s project, short = 16-cut / 32.45 s project; `test-output\bench\`):

  | Config | Wall s | Speed x | WS MB | Priv MB | GPU peak / delta MB |
  | --- | --- | --- | --- | --- | --- |
  | Short NVENC baseline (pre-opt) | 26.302 | 1.234 | 1681.9 | 1797.5 | 1389.0 / 112.2 |
  | Short NVENC optimized (earlier) | 13.584 | 2.390 | 666.9 | 1924.9 | 2520.8 / 1240.5 |
  | Short NVENC final hardware | 15.042 | 2.168 | 667.7 | 1925.9 | 2137.7 / 1245.0 |
  | Short NVENC final software (`BORNCUT_CUDA_DECODE=0`) | 17.190 | 1.891 | 913.5 | 1029.9 | 920.3 / 111.1 |
  | Long NVENC baseline (pre-opt) | 197.010 | 1.149 | 2463.4 | 2579.1 | 1401.9 / 110.8 |
  | Long NVENC optimized (earlier) | 93.438 | 2.423 | 689.4 | 2185.7 | 2759.9 / 1479.5 |
  | Long NVENC final hardware | 110.999 | 2.040 | 697.3 | 2189.3 | 2370.8 / 1519.4 |
  | Long NVENC final software (`BORNCUT_CUDA_DECODE=0`) | 122.812 | 1.843 | 924.0 | 1039.8 | 908.4 / 108.7 |

  Single runs: long x264 baseline 392.208 s (0.577x, WS 2906.7, priv 3114.4) vs optimized
  221.472 s (1.022x, WS 979.8, priv 1909.8, GPU peak 2077.2 / delta 796.9, CPU 6.83 cores,
  CUDA decode + CPU encode, output 349,423,138 bytes); final build x264 single run 331.065 s
  (0.684x, WS 968.9, priv 1905.9, GPU peak 1830.8 / delta 900.7, CPU 5.16 cores, output
  349,426,843 bytes, video 12,140 kb/s / audio 197 kb/s, benchmark OK: internal metadata + full
  decode, no separate sync verifier run) — same tuning, slower under background desktop load
  (Chrome active; the earlier 221.472 s / 1.022x run was under lighter load); no 3-run x264
  mean was measured. Long dual-output YouTube+Vertical NVENC baseline 529.343 s (0.428x, WS
  5191.9, priv 5326.9) vs opt2 226.786 s (0.998x, WS 964.7, priv 2195.0; speed = project
  duration / wall over two outputs). Final hardware runs varied with desktop background load
  (short runs 13.572 / 15.633 / 15.921 s; long runs 112.191 / 109.166 / 111.639 s); both speed
  thresholds passed on mean and median.
- **Budget verdict**: default hardware meets working set < 1 GB (667.7–697.3 MB) and ≥ 2x
  realtime (final 2.168x short / 2.040x long, earlier 2.390x / 2.423x), but misses ≤ 1 GB
  private/commit (1925.9–2189.3 MB) and reserves ~1.24–1.52 GB GPU delta (CUDA context/frame
  pools add ~1.1–1.4 GB private). Software keeps private near 1 GB (1029.9–1039.8 MB decimal
  ≈ 0.99 GiB, slightly over 1.000 GB) and GPU ~0.11 GB, mostly the FFmpeg render process, but
  final loaded runs failed ≥ 2x (1.891x short / 1.843x long; 2.26x at 100.158 s on a quieter
  idle run). A chunk-3 software experiment was not adopted (115.194 s / 1.965x, WS 824.0 MB,
  priv 938.7 MB). Peak WS/private stay flat with length under bounded chunks: hardware WS
  +4.4% / priv +13.7% short→long, software WS +1.1% / priv +1.0%, baseline WS +46% / priv +43%.
- **Impact**: `core/src/render.rs` (`DecodeMode`, `RenderTuning`, CUDA probe, `BORNCUT_CUDA_DECODE`),
  `docs/integrations/ffmpeg.md`, `docs/reference/constants.md`.

### Per-tuning chunks, exact vertical crop, below-normal FFmpeg priority

- **Decision**: chunk size depends on encoder + decode mode + orientation: NVENC+CUDA 6 (H) /
  4 (V), NVENC+software 4/3, x264+CUDA 3/2, x264+software 2/2; `RENDER_CHUNK_CUTS = 6` is the
  maximum. Montages with cuts <= the tuning chunk size stay single-pass; larger ones render
  sequentially in chunks of that size. Decoder threads per cut input: 4 (NVENC+CUDA), 8
  (NVENC+software), 4 (x264+CUDA and x264+software). x264 adds output `-threads`
  `min(12, logical CPUs)` with CUDA decode and `min(8, logical CPUs)` with software decode;
  NVENC has no output `-threads` flag. Vertical output normalises crop-first:
  `crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920` (no
  `force_original_aspect_ratio=increase` upscale); horizontal nonmatching sources keep
  scale/pad. Below-normal FFmpeg calls (`hidden_command_below_normal`) are analysis video/audio
  scans, media/song probes (`probe_media`/`probe_audio_duration`), render chunk/mux (`run_plan`)
  and output verification (metadata probe + full decode); normal-priority `hidden_command` calls
  are only the NVENC probe, CUDA decode probe, HUD RGB frame extraction (`extract_rgb_frame`)
  and thumbnail/preview JPEG extraction (`extract_frame`).
  Chunked path unchanged in shape: PCM-in-MOV chunks (video encoded once), ffconcat final mux
  with `-c:v copy` + single AAC encode; Discord retries re-encode chunks, NVENC falls back to
  x264.
- **Why**: each encoder/decode pair has a different memory/thread sweet spot; bounded chunks keep
  the number of open decoders and memory flat regardless of montage length. Crop-first avoids
  scaling the full frame before cropping to 1080x1920 and makes vertical crops exact. Below-normal
  scans, media/song probes, render and verification keep the GUI responsive during long work (UI
  probes below).
- **Impact**: `core/src/render.rs` (`RENDER_CHUNK_CUTS = 6`, `RenderTuning`, vertical chain,
  `hidden_command_below_normal` for `run_plan` and verification), `core/src/apex/scan.rs`,
  `core/src/lib.rs` (`probe_media`/`probe_audio_duration` below-normal; NVENC probe, HUD and
  thumbnail/preview extraction stay normal).

### Hybrid Apex analysis scan (1 CUDA + up to 2 software workers)

- **Decision**: `plan_scan_workers(jobs, cuda)` in `core/src/analyze.rs`: if the profile reports
  `supports_hw_decode()` (Apex true; Valorant/Test false), the NVDEC probe succeeds (checked
  once per analyze run) and `jobs >= 2`, the run uses 1 CUDA worker + `min(jobs-1, 2)` software
  workers (at most 3 active). Otherwise the existing `jobs` software workers are kept unchanged.
  A single stream stays software decode. A CUDA worker failure retries that file once in
  software unless cancelled. `default_analyze_jobs()` is still 2 (1 on fewer than 3 logical
  CPUs). Raw scan, cache format, events, shots and ordering are unchanged.
- **Why**: software H.264 scan workers saturate the CPU (~10–11x aggregate) and NVDEC alone caps
  at ~9–10x; one NVDEC worker beside up to 2 software workers mixes GPU and CPU decode for
  ~14.6–15.2x aggregate using ~8 CPU cores, while extra software workers only compete for the
  saturated CPU. A single NVDEC stream is no faster than software and adds download overhead.
- **Measured**: cold 54-DVR run with isolated `LOCALAPPDATA` (`analyze apex54-cold.json --jobs 6`):
  exit 0, **490.85 s** vs the round-3 634.68 s (1.29x faster / 22.7% less time), 54 analyzed,
  194 shots, 226 events, 0 missing, 54 cache files. Earlier 2-file A/B: old jobs=2 27.19 s vs
  hybrid jobs=2 18.37 s / jobs=6 17.81 s. Equivalence vs `test-output\round3\apex54-final.json`:
  events 226/226 identical signatures; shots 194/194 identical including `enabled` and
  `detected_enabled`; enabled 124; files/group_enabled/music/name/export/schema same. JSON IDs
  and `next_id` differ (cold project kept `next_id` 475, new IDs start around s477/e475,
  `next_id` 895) — semantics and order identical, not byte-identical IDs. Against
  `apex54.json` shots are equal ignoring the later `detected_enabled` flag.
- **Impact**: `core/src/analyze.rs`, `core/src/profile.rs` (`supports_hw_decode`),
  `core/src/apex/scan.rs`, `docs/features/clips-and-analysis.md`.

### Benchmark harness, verification evidence and Resolve 20.3 Free kit

- **Decision**: `scripts/benchmark_render.py` runs fixed CLI renders and records wall time,
  speed x realtime, process-tree working set/private commit, GPU peaks/delta via nvidia-smi
  (MiB × 1.048576), CPU cores, temp disk, write bytes, FFmpeg stage sums (chunk/mux/verify),
  threads, outputs and attempts; MB is decimal (1,000,000 bytes). `attempts_total` is the sum
  over outputs: dual-output YouTube+Vertical `attempts_total` 2 with `attempts_max` 1 is two
  outputs × 1 attempt each, not a retry. `scripts/benchmark_process.ps1` samples RAM/CPU of one
  running process (Resolve kit).
- **Verifier sampling**: default cut selection in `scripts/verify_render_sync.py` now covers
  first cut, last cut, all VFR-source cuts and both sides of every chunk boundary for all
  production chunk sizes `(2, 3, 4, 6)` (all 124 cuts on the 124-cut project); `--all-cuts`
  unchanged; `scripts/test_verify_render_sync.py` has **22 tests**.
- **Final verification/quality**: 124-cut final NVENC render
  `test-output\round3\render-final-check\borncut__youtube_1080p60_12Mbps.mp4` (356,873,098 bytes,
  SHA-256 `778A36B3348B00A6AE852462CD4CCF9467359562022F2B8325449000E292FB9F`, identical to the
  earlier `render-opt-long`) passes `--all-cuts` in 1051.3 s: 13,581/13,581 frames, full decode
  OK, 124/124 cuts, 495 audio windows, 0 outliers, offsets min -4.69 / median 0.00 / max
  +3.31 ms, corr min 0.9638, PSNR 620/620 min 44.1 / median 47.5 dB. Equal-bitrate render
  (`--bitrate 11.715`, 342,495,996 bytes, video 11,898 kb/s vs baseline 12,111 kb/s, 1.8% lower)
  has full-length VMAF 96.086827, SSIM All 0.973263, PSNR average 38.954665 dB vs the old
  baseline, and 22 sampled cuts / 110 frames vs source min PSNR 44.668 / median 48.641 dB, 0
  failures — no quality loss at ~equal bitrate. Final VFR x264 (`final-vfr-x264`: 1757 frames,
  43,473,288 bytes) and Discord 19 MB (`final-discord`: 17,770,292 bytes < 19,000,000 cap, full
  decode OK) checks pass. UI probes on the final build: render ping during render p95 0.51 ms /
  max 0.64 ms (40 samples, 0 > 100 ms), cancel render → "Export cancelled" 230.7 ms, FFmpeg
  gone 155.6 ms, temp dir removed 198.1 ms; analysis ping during analysis p95 0.69 ms / max
  1.00 ms (0 > 100 ms), cancel analysis UI busy gone 169.6 ms, FFmpeg gone 174.4 ms; FFmpeg
  children run `BelowNormal` during both; GUI cancel ≤ 1 s met. Tests: **191 Rust** (150 unit,
  13 integration, 28 GUI), **22 Python**. `fake_ffmpeg.rs` raw-HUD branch now returns after
  `hud_frame()` instead of falling through to the thumbnail writer (`fs::write("pipe:1", ...)`
  stray `native/crates/core/pipe`), test-only commit `ee7176e`. Final build: `dist\` 39 files /
  211,924,607 bytes; `BornCut.exe` SHA-256
  `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`, `BornCut-cli.exe`
  SHA-256 `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`;
  `BornCut-Setup.msi` 70,508,544 bytes, SHA-256
  `22EB4DC063F71078AB69A1A3823D8E430BA618B4B580EA4A158282116D91476F`, built but never executed.
- **Resolve 20.3 Free kit**: `scripts/benchmark_process.ps1`,
  `docs/integrations/resolve-benchmark-kit.md`, `samples/resolve_benchmark/apex54_resolve.xml`
  and `short_resolve.xml` (both `verify_timeline.py` OK). Resolve 20.3 was never launched and no
  Resolve settings changed; there are no Resolve timings; results are labelled "Resolve 20.3
  Free" and there are no faster-than-Resolve claims until measured. BornCut is measured beside
  it (NVENC final 3-run mean 110.999 s / 2.040x; x264 final-build single run 331.065 s / 0.684x
  under desktop load, earlier same-tuning 221.472 s / 1.022x).
- **Impact**: `scripts/benchmark_render.py`, `scripts/benchmark_process.ps1`,
  `scripts/verify_render_sync.py`, `scripts/test_verify_render_sync.py`,
  `native/crates/core/tests/bin/fake_ffmpeg.rs` (test only), `docs/testing/testing-strategy.md`,
  `docs/build/build-and-release.md`, `docs/integrations/resolve-benchmark-kit.md`.

---

## 2026-12-30: Audio-sync verifier correction, hard-gap resync reference, limiter latency=1 (0.1.0)

Follow-up to the round-3 audio PTS-gap fix. Still `0.1.0`; the per-shot renderer chain and
12-cut chunked pipeline from the round-3 entry below are unchanged. This follow-up corrects the
verifier reference (the renderer was deterministic), fixes a song-mix limiter delay and adds
regression tests.

### Verifier reference vs renderer: PTS-faithful per-cut audio reference

- **Decision**: `scripts/verify_render_sync.py` no longer derives expected cut audio from a
  full-source `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0` pass. The
  reference uses raw mono 48 kHz PCM + audio packet PTS: each cut's expected buffer is anchored at
  `T = start_frame * 800` with ideal leading silence for any gap at cut start; sub-15 ms jitter is
  otherwise contiguous; hard-gap resync is at absolute packet PTS (`desired = P[m] - T`,
  `diff = desired - emitted_pos`): `diff >= 720` pads silence to `desired`, `diff <= -720`
  trims/skips head samples (a full 1024 drops the packet), `|diff| < 720` appends contiguous. The
  legacy full-source reference is retained as a fallback only for exotic sources where
  `len(raw) != len(pts) * 1024`. Default sampling (`select_default_cuts`) measures first cut,
  last cut, all cuts from the VFR source (`03.43.48.13`) and both sides of every 12-cut chunk
  boundary, in project order; `--all-cuts` still measures every included cut. (Superseded by the
  optimization entry above: default sampling now covers both sides of every chunk boundary for
  all production chunk sizes `(2, 3, 4, 6)`; `--all-cuts` is unchanged.)
- **Why**: the earlier full-source reference used by the verifier was wrong, not the renderer
  production chain: it collapsed sub-15 ms initial AAC packet gaps and hopped at accumulated
  >= 15 ms drift. A fresh NVENC re-render of the 124-cut project is byte-identical to the user's
  original (`test-output\round3\nvenc-recheck\borncut__youtube_1080p60_12Mbps.mp4`, SHA-256
  `3FAD90CC58BEAECC6E278139FE5539D125F998CC8F283C91694328D0AE5EB880`, 348,510,003 bytes),
  proving deterministic renderer output. True renderer deviations are sub-5 ms packet-PTS start
  artifacts (lead gaps < 15 ms early, overlapping packet tail late), within the 10 ms thresholds.
- **Measured** (`test-output\round3\apex54-final.json`):
  - BEFORE (old verifier on the user's original, byte-identical file): `--all-cuts` exit 1, 65
    failures = 64 audio windows failing (cuts 17, 18, 20, 21, 22, 29, 30, 70, 71, 73, 74, 101,
    102, 103, 104, 105) + cut 31 rel 0.15 corr 0.7089.
  - AFTER (new verifier on the byte-identical fresh NVENC file): `--all-cuts --out
    test-output\round3\nvenc-recheck\sync-allcuts.txt` exit 0, **PASS**, elapsed **769.7 s**
    (`sync-allcuts-time.txt`): 13,581/13,581 frames decoded, full decode OK, audio 10,865,664
    samples vs expected 10,864,800 (+864 AAC tail padding); audio **495 windows, 0 outliers**,
    offsets min -4.69 / median +0.00 / max +3.31 ms, p95(|offset|) 0.35 ms, worst |offset| 4.69 ms
    at cut 12 rel 0.150 s; corr min 0.9638 / p10 0.9902 / median 0.9949; video PSNR 620/620
    samples, 0 below 30 dB, min 44.0 / median 47.4 dB, best offset +0 620/620. PTS-faithful
    diagnostic on the original: 495 windows, 0 outliers, offsets -4.69..+3.31 ms, corr min
    0.9638.
  - Default selection on the fresh 124-cut file (report
    `test-output\round3\nvenc-recheck\sync-default.txt`): PASS,
    23 measured cuts, 93 windows, 0 outliers, offsets min -4.69 / median +0.00 / max +0.00 ms,
    corr min 0.9638, PSNR 115/115 min 45.1 dB.
  - VFR 3-cut (`test-output\round3\vfr-export\borncut__youtube_1080p60_12Mbps.mp4`, x264, report
    `test-output\round3\vfr-export\sync-pts.txt`): PASS, 13 windows, 0 outliers, offsets all
    +0.00 ms, corr min 0.9876, PSNR 15/15 min 48.6 dB; cut 2 rel 1.000 s (45.1 ms gap) corr
    0.9996, offset +0.00 ms (pre-hard-gap-resync reference gave 0.8696 / -4.35 ms). Old pre-fix
    VFR render still fails.
- **Impact**: `scripts/verify_render_sync.py`; new `scripts/test_verify_render_sync.py`;
  `docs/testing/testing-strategy.md`, `docs/features/export.md`, `docs/integrations/ffmpeg.md`.

### Song-mix limiter `latency=1`

- **Decision**: shared `audio_mix_filter` uses `alimiter=limit=0.95:level=disabled:latency=1`;
  tests updated.
- **Why**: FFmpeg `alimiter` has a 5 ms lookahead (`attack=5`, 240 samples at 48 kHz) and with
  `latency` default false it delayed every song-mixed render by **+239 samples (+4.98 ms)**.
- **Measured**: fresh mixed song render
  `test-output\round3\final-recheck-music\borncut__youtube_1080p60_12Mbps.mp4` (48,765,216 bytes,
  wall 32.9 s, NVENC 1 attempt, 16 cuts / 1947 frames / 32.45 s, song 80 % + 2 s fade, game 100 %)
  vs fresh no-song control
  `test-output\round3\final-recheck-nosong\borncut__youtube_1080p60_12Mbps.mp4` (48,767,985 bytes,
  wall 35.07 s, NVENC 1 attempt; verifier PASS, 17 windows, 0 outliers, offsets min -4.69 /
  median 0 / max 0 ms, corr min 0.9896, PSNR 20/20 min 47.1 / median 48.8 dB, 1947 frames, full
  decode OK): exact **lag 0 samples** (was +239 samples / +4.98 ms before the fix); video stream
  MD5 identical `MD5=ca1ff60604365fd55be42cd17f2b9b17`; both 1947 frames / 1,558,528 decoded
  samples (+928 AAC tail); mixed total RMS -23.51 vs no-song -25.99 dBFS; residual (song) RMS
  -27.09 dBFS, corr 0.9845 with the MP3 after alignment and pre-fade gain median 0.7938 (~80 %),
  fade envelope decreases to ~0.10 in the final 0.5 s; tail 0.5 s mixed -25.03 vs no-song -25.05
  dBFS (only song fades; game stays). Running the game-only verifier on the mixed file alone
  reports 8 correlation outliers (corr min 0.2702) with offsets still within tolerance because
  the song is mixed in; offset is aligned (lag 0) as shown by the no-song control. Evidence:
  `test-output\round3\final-recheck-nosong\` and
  `test-output\round3\final-recheck-music\audio-compare.txt` (+ `sync.txt`).
- **Impact**: `core/src/render.rs` (`audio_mix_filter` and its tests).

### Audio-sync regression tests

- **Decision/Impact**: new real-FFmpeg Rust test
  `render::tests::many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked`
  in `native/crates/core/src/render.rs` tests, using a NUT fixture with 1024-sample audio packets
  whose PTS carry an initial 510-sample (10.625 ms, < 15 ms) gap: 12-cut single pass decoded
  230400 samples = expected 230400, worst lag 0, corr 0.9999; 25-cut chunked path decoded 480256
  vs expected 480000, worst lag 0, cuts 12|13 and 24|25 lag 0; runs ~15 s and needs real ffmpeg.
  New `scripts/test_verify_render_sync.py`: **17 tests**, all pass; `py_compile` clean. Final
  test state: **180 passed** = borncut-core unit 139, core integration 13, borncut-gui unit 28;
  fmt and clippy clean.

---

## 2026-12-30: Round 3: Apex rules, raw cache, re-analysis, audio gap fix, chunked rendering (0.1.0)

Round 3 replaces the round-2 Apex selection rules with the full POC round-3 (`poc-4`) rules,
splits the detection cache into raw scan and derived output, defines how older projects are
re-analyzed without losing user edits, fixes source audio packet PTS gaps in the renderer and
renders large montages in 12-cut chunks. Still `0.1.0`; project schema stays 1.

### Apex Legends round-3 detector (`poc-4`)

- **Decision**: `core/src/apex/profile.json` is the POC `poc-4` profile exactly (`post_multi_sec`
  0.7, `continuity_quiet_sec` 1.5, `min_shot_sec` 0.8, `fight_lookback_sec` 7.5,
  `activity_gap_sec` 2.0, `merge_gap_sec` 0.55, `fight_gap_sec` 5.25, `pre_margin_sec` 1.4,
  `elim_collapse_sec` 6.5, `elim_validate_window_sec` 2.5, ...). `PROFILE_VERSION = "round3"` ->
  analyzed tag `apex@round3` (`ApexProfile::version` is `round3`). `core/src/apex/rows.rs`
  implements the full POC round-3 selection/merge/length rules: duplicate-banner dedupe,
  elimination attachment, continuity-gated fight clustering with the quiet-gap merge split (a
  run of quiet samples >= `continuity_quiet_sec` splits two otherwise mergeable knocks), adaptive
  engagement lookback bounded by the previous own cut (`find_engagement_index_bounded`,
  `fight_lookback_sec`), 0.7 s end after the last knock of a multi-knock engagement, 0.8 s
  minimum shot extension (`extend_to_min_length`; rows that still cannot reach it are disabled
  `too_short`), assist/standalone elimination support validation and the overlap guard. All 25
  ported POC rows tests live in `rows.rs`. `MIN_SHOT_SECONDS` remains 0.10 s at the project layer
  (POC 0.05 s rows become 0.10 s).
- **Why**: round 3 is the POC's final selection logic: a long quiet stretch no longer glues
  separate fights into one multi-knock row, engagement lookback cannot reach into the previous
  own cut, multi-knock rows end before the death recap overlay, and short isolated rows are
  extended to 0.8 s instead of being dropped.
- **Measured**: 54 Apex DVRs scanned to `test-output\round3\apex54.json` (7.24 s, all Apex
  Legends, 0 missing); cold `analyze --jobs 6` **634.68 s** (10 m 35 s), exit 0, 54 analyzed, 0
  from cache, 194 shots + 226 events (`test-output\round3\analyze.log`, `analyze-time.txt`),
  faster than POC round 3's 670.58 s with jobs=2. Comparison against
  `BornCut-poc\output\round3_full\events.csv` + `cuts.csv` (`scripts\compare_apex_events.py`,
  output `test-output\round3\compare.txt`): **`COMPARE RESULT: OK (only expected differences)`**;
  events 226 = 226, 0 mismatches (knocked_down 123 / assist 69 / eliminated 34 both); shots 194 =
  194, 0 mismatches (BornCut kinds assist 67 off, eliminated 15 = 12 on / 3 off, fight 4 on,
  knocked_down 108 on; enabled 124 = 112 own_fight/fight + 12 elimination); 4 multi-knock rows,
  1 `extended_min_length`, 0 `too_short`. Expected differences: 3 event ends clamped to file
  duration (`2026.12.24 - 01.35.54.05` knocked_down 120.500 -> 120.480, event 96;
  `2026.12.25 - 05.40.21.27` knocked_down 120.500 -> 120.390, event 141;
  `2026.12.26 - 03.28.59.04` assist 120.250 -> 120.180, event 148) and 3 POC 3-frame (0.05 s)
  `assist_knock` rows become 0.10 s via `MIN_SHOT_SECONDS` (POC cut ids 29, 63, 160; files
  `...01.12.33.32`, `...01.53.02.40`, `...02.23.30.02`). Labels/notes mapping is unchanged.
- **Impact**: `core/src/apex/{profile.json,mod.rs,rows.rs,config.rs,detect.rs}`,
  `core/src/profile.rs`; `docs/features/clips-and-analysis.md`; test inventory in
  `docs/testing/testing-strategy.md`.

### Raw detection cache (`RAW_VERSION = "raw1"`)

- **Decision**: `RAW_VERSION = "raw1"` and `ApexProfile::raw_version()` returns `"raw1"`. Cache
  entries in `%LOCALAPPDATA%\BornCut\cache\detect\<profile_id>-<hash>.json` hold
  `path,size,mtime_ns,profile_id,raw_version,output`; the key hashes path + size + mtime_ns +
  profile_id + raw_version. `DetectOutput` carries `raw: Option<Box<RawDetection>>` (`version`,
  `duration`, `events`, `samples: Vec<FrameScore>`, `gunfire: Vec<u16>`); a cache JSON has
  top-level `raw_version: "raw1"` and `output.raw`. The raw payload is cache-only and never
  stored in project files. On a hit `DetectCache::load` calls `profile.derive_cached()` ->
  `apex::build_detection(&raw)`, which rebuilds shots and events from the cached raw events,
  support samples and gunfire using the current `rows.rs` rules; raw-less or stale-raw entries
  are rejected and are misses. Old round-2 entries carried `profile_version` and no raw payload,
  so they are always misses.
- **Why**: the raw scan (video/audio decode, template matching, HUD deltas, event grouping) is
  slow and unchanged by row/selection rules. Keeping raw and derived layers separate means a
  rule-only change in `rows.rs` does not force a rescan as long as `RAW_VERSION` stays `raw1`.
- **Impact**: `core/src/apex/mod.rs`, `core/src/profile.rs` (`raw_version`, `derive_cached`),
  `core/src/cache.rs`. Changing the detector, templates, scan rates or raw event grouping
  requires bumping `RAW_VERSION`; a rule-only change bumps `PROFILE_VERSION` (currently
  `"round3"`), which re-tags files as pending and re-derives them from cache without rescanning.
  Measured: the 54-DVR cold run wrote 54 `raw1` entries; a fresh scan of the same 54 files
  (`test-output\round3\apex54-warm.json`) analyzed in **0.168 s** with `analyzed 54, added 194
  shots and 226 events, 54 from cache`, and `files`, `events`, `shots` and `group_enabled` were
  identical to the cold project; the fresh project `apex54-final.json` analyzed in 0.09 s from
  cache (194 round-3 shots: 124 `detected_enabled: true`, 70 false) with compare OK.

### Existing projects: re-analysis policy and `Shot.detected_enabled`

- **Decision**: opening a project never runs detection; files whose `analyzed_by` tag differs
  from the current profile tag are simply pending. On explicit Analyze/`analyze` of a file with an
  older `analyzed_by` tag: old events for that file are removed and new events appended. Old
  non-manual shots from that file whose `profile == old_tag`, whose range equals
  `detected_in..detected_out` (`is_detected_range()`) and whose `enabled` still equals the
  detector's proposed state are replaced by the new round-3 shots; manual shots, trimmed or
  extended shots, user-toggled shots, legacy/other-tag shots and the relative order of kept
  shots are preserved. New shots are inserted where the first removed shot was, or after the last
  remaining shot of that file when none was removed; fresh files append as before. New
  `Shot.detected_enabled: Option<bool>` (serde default, skipped when `None`; schema stays 1)
  stores the detector's proposed enabled state for new shots. For legacy round-2 shots without
  it, `legacy_proposed_enabled` uses: Assist false, Eliminated with `unsupported` in the reason
  false, else true, plus the round-2 overlap-guard heuristic — a legacy disabled validated
  elimination whose range overlaps another enabled old-tag shot of the same file is treated as
  detector-disabled and replaced, while an isolated user-disabled validated elimination is
  treated as edited and kept. Narrow unavoidable ambiguity: a round-2 user-disabled validated
  elimination that overlaps another enabled old-tag shot looks identical to the round-2 overlap
  guard and is replaced; round-2 projects do not record the difference.
- **Why**: upgrading the detector must refresh untouched detector output without discarding user
  work, and opening a project must never mutate it or start slow analysis.
- **Measured**: re-analyzing the 54-DVR round-2 project (`test-output\apex-54\apex54.json`; copy
  `test-output\round3\apex54-from-round2.json`) with the new build was served from the raw cache
  in 0.093 s and yielded exactly 194 shots / 124 enabled, `compare_apex_events.py` OK, with shot
  and event signatures equal to a fresh round-3 run (after the legacy overlap-disabled
  elimination fix). The real final project migration (`test-output\round3\final\final.json`) kept
  one user-disabled round-2 shot and produced 20 total shots (19 Apex including the kept old shot
  + 1 manual Valorant), 16 enabled, 1947 frames / 32.45 s. The three sample timelines were
  regenerated from that project (`samples\README.md`).
- **Impact**: `core/src/analyze.rs` (`apply_detection`, `is_replaceable_old_shot`,
  `legacy_proposed_enabled`), `core/src/model.rs` (`Shot.detected_enabled`, `is_detected_range`),
  `docs/features/clips-and-analysis.md`.

### Audio PTS-gap fix in the render chain

- **Decision**: the per-shot audio chain is
  `atrim=start=<lead>:duration=<shot>,asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=<N*800>,asetpts=PTS-STARTPTS`.
  Hard gap compensation >= 15 ms fills source audio packet PTS gaps with silence at the same
  timeline position instead of collapsing later audio earlier than video; `max_soft_comp=0`
  disables slow drift stretching and `first_pts=0` anchors/stabilizes the resampled stream.
  Silent `lavfi` and music branches are unchanged (`music async=0`).
- **Why**: ShadowPlay DVR captures can carry source audio packet PTS gaps; with plain
  `aresample=48000:async=1` the gap collapsed and every later sound in the shot arrived early
  relative to video. The real clip `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4` has a 45.1 ms
  source audio PTS gap at 2.774 s (in the region of cut #189 of the 54-DVR montage).
- **Measured**: synthetic +45 ms gap fixture pre-fix: beep measured at 0.700 s vs expected
  0.745 s (gap 2160 samples at 10176, 76800 samples total, 96 frames, flash at frame 66); fixed
  moves the beep to 0.745 s. Covered by the unit filter-graph assertion
  `audio_shots_fill_source_pts_gaps_with_hard_compensation` and real-FFmpeg
  `render::tests::audio_pts_gap_is_filled_and_keeps_av_sync` (skips if no real ffmpeg). On the
  real VFR clip, the fixed render passes the new `scripts/verify_render_sync.py`: the old pre-fix
  render fails (cut 2 rel 1.000 s corr 0.6499 at the gap; PSNR min 48.7 dB), the fresh fixed
  render passes (13/13 windows, cut 2 rel 1.000 corr 0.9996 offset +0.00 ms, PSNR min 48.6 dB).
  GUI preview uses Windows `MediaPlayer` on the source clip, independent of the FFmpeg render
  chain: the same VFR clip played smoothly (playhead 0:05 -> 0:14.99 over ~10 s then looped to
  0:05.00, Play/Pause toggled, video frame rendered).
- **Impact**: `core/src/render.rs`; new dev script `scripts/verify_render_sync.py <project.json>
  <montage.mp4> [--all-cuts] [--out report.txt]` (mirrors shot inclusion/resolve/frame math,
  checks output metadata/frame count/full decode/audio sample count with AAC tail-padding
  tolerance, measures audio offsets by normalized cross-correlation in 0.35 s windows and video
  time mapping PSNR on 60 fps slots; default measures first cut, last cut and every cut from
  `03.43.48.13`); `docs/features/export.md`, `docs/integrations/ffmpeg.md`.

### Large montages render in chunks of at most 12 cuts

- **Decision**: single-pass `build_render_plan` stays for montages with <= 12 cuts. Larger
  montages render sequentially in chunks of at most 12 cuts (`RENDER_CHUNK_CUTS = 12`), each cut
  input capped at `-threads 2` (`INPUT_DECODE_THREADS = "2"`), with the same time-based chain.
  `chunk_ranges` splits the cuts; `build_chunk_plan` renders each chunk with the same per-shot
  inputs, filters and chosen video encoder/bitrate into `attempt-<n>-chunk-<i>.mov`
  (`-video_track_timescale 60000`, `-c:a pcm_s16le -ar 48000 -ac 2 -f mov`; video encoded once,
  music never mixed into chunks). `build_mux_plan` reads the ffconcat chunk list with
  `-f concat -safe 0 -i <list>`, maps `0:v:0` with `-c:v copy` and the single audio graph `[aout]`
  (game/music levels, song trim/fade, `amix`, `alimiter` on `0:a`) with `-c:a aac -b:a <kbps>`,
  `-video_track_timescale 60000`, `-movflags +faststart`. Discord retries re-encode chunks.
- **Why**: a single FFmpeg pass with 124 simultaneous 1080p h264 decoders needed about 6.4 GB
  RSS even with `-threads 2` per input and failed with OOM (`Could not allocate memory` /
  `get_buffer() failed`). The POC used 12-cut chunks.
- **Measured**: the 54-DVR round-3 project (124 included cuts) single-pass attempt failed OOM:
  exit 1 after 12.92 s (19.0 s wall), 627 peak threads, 6,431.4 MB peak FFmpeg working set. The
  chunked pipeline (final release build: `BornCut-cli render test-output\round3\apex54-final.json
  --out test-output\round3\export --youtube --encoder x264`) exited 0, x264, 1 attempt, **253.58 s**
  wall through 11 sequential chunks (10 × 12 cuts + 1 × 4 cuts) and the final mux; 14 FFmpeg
  processes total (11 chunk encodes + final mux + probe/full-decode verification), no temp chunks
  left. Output `borncut__youtube_1080p60_12Mbps.mp4`: 342,888,098 bytes (342.9 MB decimal / 327.0
  MiB), SHA-256 `4CCD1AB52FB19736D913942ADBCB861D167A661B73EA15D0532149F0C07D84AB`, H.264 High
  yuv420p 1920x1080 60/1, 13,581 frames = 226.35 s, ~11.91 Mbps video, AAC 48 kHz stereo ~197 kbps;
  full decode exit 0 (0 stderr bytes, 11.3 s), audio 10,865,664 samples vs expected 10,864,800
  (+864 samples = AAC tail padding). Peak single-process FFmpeg working set **2,758.2 MB** (vs
  6,431.4 MB single pass) and peak **103** threads (vs 627 at `-threads 2`, ~1991 at auto).
  `scripts\verify_render_sync.py ... --out test-output\round3\sync.txt` -> `RESULT: PASS`: 5
  measured cuts (1, 119-121 = VFR `03.43.48.13` source cuts / POC cut IDs 189-191, 124); 21 audio
  windows, 0 outliers, offsets -4.94 / -0.19 / +6.42 ms (min/median/max), worst 6.42 ms at cut 124
  rel 0.150 s, corr min 0.9638; video PSNR 25/25, min 44.2 / median 49.0 dB, best +0 25/25.
  Evidence: `test-output\round3\export-render.log`, `export-render-time.txt`,
  `export-render-stats.json`, `sync.txt`, `decode-full.err`. Chunk behaviour is covered by 6 render
  tests (`chunk_ranges_batch_large_montages_in_twelve_cut_chunks`,
  `chunk_plan_bounds_inputs_and_keeps_gap_fill_and_rate_flags`,
  `mux_plan_copies_video_and_mixes_audio_once`,
  `ffconcat_quote_escapes_single_quotes_and_backslashes`,
  `thirteen_shot_montage_renders_through_chunk_pipeline`,
  `thirteen_shot_montage_with_music_mixes_audio_in_final_mux`).
- **Impact**: `core/src/render.rs`, `docs/features/export.md`, `docs/integrations/ffmpeg.md`,
  `docs/reference/constants.md`.

---

## 2026-12-30: Polish round (0.1.0)

Polish pass on the 0.1.0 slice after real-clip review: trim precision, UI latency during analysis, and
layout/copy cleanup. No project schema, cache key or render changes.

### Windowed trim view, edge scrolling and the handle-arrow shortcut fix

- **Decision**: the trim track shows a zoomable view window (`TrimView`) instead of the full source.
  Default view is `[max(0, start - 5), min(duration, end + 5)]` (`VIEW_MARGIN_SECONDS = 5.0`), or the
  whole source when the source is no longer than the shot plus 10 s; applied when a shot opens and on
  `Reset to detected`. A compact row under the range readout holds `Zoom out` / `Zoom in` / `Whole
  source` (`Zoom out trim view`, `Zoom in trim view`, `Show whole source`) and `Reset to detected`
  (`Reset to detected range`) on the right; `Detected a to b` stays below. Zoom in halves the span
  down to `min(duration, 2 s)` (`MIN_VIEW_SPAN`); zoom out doubles it up to the whole source; both are
  centre-anchored and clamped to `[0, duration]`, disabled at their limits and while dragging or
  preparing, and zoom pauses playback. During a handle drag, a 24 px edge zone (`EDGE_ZONE = 24.0`) at
  either usable track edge starts a 33 ms timer (`TRIM_TICK`, `Message::TrimScrollTick`,
  `TrimState::scroll_timer`) that pans the view by `max(span * 0.06, 0.20 s)`
  (`SCROLL_PAN_FRACTION`, `SCROLL_PAN_MIN`) per tick and recomputes the handle time at the pointer in
  the new view, so the handle stays under the pointer and advances continuously; it stops when the
  handle clamps (0.10 s minimum shot length or source bounds), the pointer leaves the zone, drag ends
  or the view reaches its bound. Drag start/move/end never recentre or zoom; at whole-source view there
  is nothing to scroll. Drawing is clipped to the view: detected band, selection, handles, playhead
  line + label are only drawn when inside the view; the 8 px magnet only applies when the playhead is
  inside the view. Playback ticks and keyboard handle nudges call `ensure_visible` to pan minimally
  when the playhead/handle would leave the view. Undo/Redo records are unchanged (drag start, nudge,
  reset; no record per scroll tick).
- **Keyboard bug fixed during verification**: the root `shortcuts()` preview handler consumed
  Left/Right before a focused handle's handler could run, so handle arrow nudges never fired. `App`
  now holds a shared `trim_focus: Arc<AtomicU8>`; handle borders store `1` (Start) / `2` (End) on
  `on_got_focus`, clear only their own value on `on_lost_focus`, `TrimState::drop` clears it, and
  `shortcuts()` returns false for Left/Right (including Shift) while the flag is non-zero so the
  focused handle's existing handler gets them (Left/Right 1/60 s, Shift 1 s, Home/End source bounds).
  Play-button focus still steps the playhead; Space and Ctrl+Z/Y are unchanged.
- **Why**: a default 11.6 s window (for a 1.6 s shot) makes a short shot's handles and detected band
  usable at a glance on 2 min sources; edge scrolling lets a drag reach any point of the source without
  a separate pan mode or a jump mid-drag, and the zoom/whole-source buttons keep any part of a long
  shot reachable.
- **Impact**: `gui/src/trim.rs` (`TrimView`, `Timeline` view mapping, `EdgeScroll`, zoom/pan,
  `TRIM_TICK` also drives the edge-scroll timer), `gui/src/main.rs` (`TrimZoomOut/In`,
  `TrimWholeSource`, `TrimScrollTick`, `trim_focus` and `shortcuts`). Geometry constants live at the
  top of `trim.rs`; 23 trim unit tests (19 new: 18 view/geometry/scroll tests covering mapping/clamping,
  default views for middle/start/end/short/long/0.10 s very short shots, zoom limits/anchor/whole
  source, handle clamping, edge scrolling both directions and stopping at bounds/minimum length/whole
  view, no-jump reversal, magnet only inside the view, `ensure_visible` and snap, plus the
  handle-focus flag get/lost test) and one shortcut arrow-gating test in `main.rs`. Verified in the
  release GUI (screenshots 31-35, 38); the handle-arrow and Undo check on the rebuilt release GUI
  passed after the focus-flag fix (see `docs/testing/testing-strategy.md`, Polish round).

### Analysis: below-normal FFmpeg priority + default 2 workers

- **Decision**: both Apex analysis FFmpeg spawns (video scan and audio scan, `apex/scan.rs`) use
  `proc::hidden_command_below_normal` = `CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS` (unit test
  spawns `ping.exe` and checks `GetPriorityClass`). `default_analyze_jobs()` returns 2 when at least 3
  logical CPUs are available, else 1; GUI `analyze_worker` and CLI `analyze` without `--jobs` use it.
  Explicit `--jobs <n>` still overrides and `--jobs 1` keeps the sequential path. CLI help: `--jobs
  <n>  Files analyzed in parallel (default 2)`. Cache semantics unchanged.
- **Why**: during analysis UI Automation latency in the app was ~9-10 s because 4 normal-priority
  FFmpeg scans starved the window; 2 below-normal workers bring interaction latency back near idle.
- **Measured** (same 4 fresh Apex DVRs as hardlinks, cold cache, logs `test-output\perf\before.log`
  and `test-output\perf\after.log`, 4 files -> 14 shots):

  | Metric | Before (4 workers, Normal) | After (2 workers, BelowNormal) |
  | --- | --- | --- |
  | Idle UIA `list` | 0.89 s | 1.03 s |
  | `list` during analysis | 9.88 s | 1.81 s |
  | Invoke `Shots tab` during analysis | 9.03 s | 1.68 s |
  | `list` right after tab switch | 8.79 s | 1.31 s |
  | Total to `Analysis complete` | 47.96 s | 63.18 s |

  Trade-off: UI Automation latency during analysis drops from ~9-10 s to ~1.3-1.8 s (near idle) while
  total time rises 15.2 s (+32 %) for these 4 files with 2 workers instead of 4.
- **Impact**: `core/src/{proc,analyze,lib}.rs`, `core/src/apex/scan.rs`, `gui/src/main.rs`,
  `cli/src/main.rs`; `docs/reference/constants.md` and `docs/testing/testing-strategy.md`.

### UI polish: shot row, clips groups, export Song card

- **Decision**: shot rows are 96x54 thumbnail | title (`reason`, or kind label when empty) | compact
  include checkbox (`min_width(0)`, `Include {title}`) | fixed 104 px right block with game name,
  `format_clock_precise(duration)` (`0:01.60`) and `Missing` in red when the source is missing; the
  kind is no longer repeated in a second line and game/duration are never ellipsized. Clips: game
  groups with zero files are not rendered at all (empty-group cards and the empty-group message are
  gone; the zero-files empty state stays); counts use singular/plural (`1 file`, `2 files`, `1 shot`,
  `2 shots`, `1 missing`, `2 missing`); the group `ToggleSwitch` sets `min_width(0)` so the game name
  sits ~10 px after the switch. Export: left column order is Montage, Outputs, Song, Levels, Output
  folder; the whole Song card is visible at the default 1182x781 window; the Song card shows only the
  title (`Song` when empty) and duration (`10:34.7`), no path or path tooltip, and `Missing |
  {duration}` in red (or `Missing` when duration is 0) with `Fetch again` when missing.
- **Why**: the old shot row repeated the kind and ellipsized game/duration; empty game cards wasted
  space; the path in the Song card made the card tall and pushed Levels down, and the copy rules do
  not need the path.
- **Impact**: `gui/src/{shots,clips,export}.rs`; unit test for singular/plural count labels; UI
  strings updated in `docs/reference/ui-strings.md`; screenshots 36-37.

---

## 2026-12-30: BornCut Draft 1 (0.1.0)

Draft 1 is the first complete slice of BornCut, a BornCompress-shaped WinUI 3 app that turns Apex
Legends / Valorant recordings into montages and editor timelines. Scope: Clips → Analyze → Shots →
Export, CLI parity, YouTube music, FCP7 XML timelines, MSI built but not run. Not in Draft 1:
in-app updater, Store/MSIX build, shell extension, Valorant detector, bundled yt-dlp/QuickJS,
real-editor import verification.

### Time-based cutting on a 60 fps grid (no source frame counts)

- **Decision**: every cut is by time (`round(seconds * 60)`), never by source frame index. The POC's
  round-2 `trim=end_frame=N,setpts=N*...` video chain was **not** ported. Each shot input decodes up
  to `PRE_ROLL_FRAMES = 60` frames (1 s) before the cut: `-ss (start_frame - lead)/60 -t (lead + N)/60`
  (lead = `min(start_frame, 60)`). Video: `fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=(lead+N)/60,trim=start_frame=lead:end_frame=lead+N,setpts=PTS-STARTPTS,<normalise>,setsar=1,format=yuv420p`.
  Audio from the same input: `atrim=start=lead/60:duration=N/60,...apad,atrim=end_sample=N*800`.
  Same `round(seconds * 60)` mapping for preview, thumbnails, trim and the NLE timeline.
- **Why**: NVIDIA ShadowPlay clips are variable frame rate. Measured on the real clip
  `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4`: 2178 frames, 41.282 s span, 52.735 fps average,
  75 gaps > 20 ms, 12 > 100 ms, largest 490.7 ms; frame-count cutting deletes those gaps (fast
  playback, audio desync). `setpts=PTS-STARTPTS` before `fps` rebases the grid to the first decoded
  frame, which shifts the shot when the start falls inside a gap; anchoring the grid at `start_time=0`
  on a pre-roll makes a start inside a gap hold the *previous* frame, and `tpad` does the same at the
  tail. A synthetic VFR clip (gaps 0.12-0.50 s, flash frames + 880 Hz beeps) renders every flash on
  the exact expected frame and beeps within 3.3 ms; the real clip passes the time-mapping MAD check
  and the gap edge check (start/end inside the 0.491 s gap hold the pre-gap frame).
- **Impact**: `synthetic` and real VFR checks live in `scripts/verify_vfr_render.py` and
  `scripts/verify_vfr_gap.py`; `docs/integrations/ffmpeg.md` documents the chain; `tpad` holds at
  most the input window, so gaps longer than 1 s before a cut are outside the guarantee.

### Apex Legends detector: round-2 port, round-3 rules isolated in `rows.rs`

- **Decision**: port the round-2 POC as `ApexProfile` (`id "apex"`, `version "round2"`, tag
  `apex@round2`) in `core/src/apex/`. Selection/merge/length rules live only in `core/src/apex/rows.rs`
  (`build_rows`, `finalize_rows`, `apply_max_duration`, `window_counts`, `find_engagement_index`).
  Rows map to `KnockedDown` / `Fight (N knocks)` (+ ` + elimination`) / `Assist` (off) / `Eliminated`
  / `Eliminated (unsupported)` (off); raw events keep POC notes and scores. POC 0.05 s rows become
  0.10 s (`MIN_SHOT_SECONDS`). FFmpeg is passed in (no PATH lookup), only `ffmpeg.exe`, no ffprobe.
- **Why**: round 3 (shot merge/length fixes) was not finished when Draft 1 closed
  (`BornCut-poc\ROUND3_DONE.md` absent), so Draft 1 ships round-2 selection; keeping the rules in one
  module makes the round-3 swap a one-file change. Concise labels follow the no-botsplaining copy
  rules. 0.05 s shots would be invisible in the review list and shorter than `MIN_SHOT_SECONDS`.
- **Impact**: bumping the detector behaviour requires bumping `PROFILE_VERSION` so the cache and
  `analyzed_by` tags invalidate. Real 54-clip comparison against the POC `events.csv` is recorded
  in `docs/testing/testing-strategy.md`. Superseded by the round-3 entry above: `PROFILE_VERSION`
  is now `"round3"` (tag `apex@round3`) and the cache is keyed by `raw_version` `"raw1"`.

### Detection cache + parallel analysis

- **Decision**: `DetectCache` stores one JSON file per detected file in
  `%LOCALAPPDATA%\BornCut\cache\detect\<profile_id>-<sha256>.json`, keyed on profile id + version,
  absolute path, size and mtime (100 ns ticks); `load` re-checks every field and treats anything else
  as a miss; `store` is atomic and ignores write errors. `analyze_project(..., cache, jobs)` runs
  misses on up to `jobs` threads (CLI `--jobs`; originally default `min(CPUs, 4)` and GUI 4, now
  `default_analyze_jobs()` — 2 on 3+ logical CPUs, else 1; see the polish round entry above) and
  applies results in file order so ids/order match a sequential run; cache hits skip FFmpeg and are
  counted in `cache_hits`. Progress callbacks stay on the calling thread.
- **Why**: the POC took 691 s for 54 DVRs with 2 jobs; re-adding or re-analyzing unchanged clips
  must be instant, and the UI must stay responsive during long analysis (FFmpeg on worker threads).
- **Impact**: deleting `%LOCALAPPDATA%\BornCut\cache` is always safe. The 54-clip cold run with 4
  jobs and the warm cache-hit run are recorded in `docs/testing/testing-strategy.md`. Superseded
  by the raw-cache entry above (round 3): entries now use `raw_version` and hold the raw
  detection payload.

### Job objects kill children on close

- **Decision**: `JobGuard::attach` sets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` on every child job
  object (FFmpeg scan/render, yt-dlp, tool install helpers).
- **Why**: closing the window must stop FFmpeg and leave no partial files; workers are cancelled and
  joined on close, but a hard kill or crash of BornCut would otherwise leave FFmpeg processes
  running. With kill-on-job-close Windows terminates them when the process dies for any reason.
- **Impact**: `core/src/proc.rs`; tests cover normal cancel/cleanup paths.

### FFmpeg discovery: `ffmpeg.exe` only

- **Decision**: `find_ffmpeg` looks for `ffmpeg.exe` next to the executable, then on `PATH`.
  `ffprobe` is never invoked by the app; duration/streams come from `ffmpeg -hide_banner -i` and
  NVENC is probed with a real one-frame encode (falls back to `libx264`). The slim FFmpeg component
  list is documented, not built.
- **Why**: matches BornCompress; one binary to ship. The POC needed ffprobe for duration, the app
  does not.

### YouTube music: official yt-dlp + QuickJS-NG, downloaded on click

- **Decision**: `yt-dlp.exe` and `qjs.exe` are not bundled. "Get yt-dlp" / `BornCut-cli get-yt-dlp`
  reads the latest stable GitHub releases of `yt-dlp/yt-dlp` and `quickjs-ng/quickjs`, requires a
  `sha256:` digest in the release asset metadata for each asset, verifies size and SHA-256 after
  download, and installs them as `%LOCALAPPDATA%\BornCut\yt-dlp.exe` and `qjs.exe` (QuickJS must be
  >= 0.12.0). Song fetches run `yt-dlp` with `--ignore-config --no-playlist --no-js-runtimes
  --js-runtimes quickjs:<full path> --ffmpeg-location <dir> --match-filter "!is_live & duration > 0 &
  duration <= 1200" --max-filesize 300M ... --extract-audio --audio-format mp3 --audio-quality 0 --
  <url>`; URLs must be `https` YouTube links with a single video id; no cookies, no `--remote-components`.
  Songs are saved as `<safe title> [<id>].mp3` in `%LOCALAPPDATA%\BornCut\music`, reused when the
  same video is fetched again, removed with the temp dir on failure, and recorded in the project
  with their source URL.
- **Why**: latest yt-dlp handles YouTube changes without an app release; official unmodified
  binaries with digest verification avoid redistributing third-party tools and avoid pinning a JS
  runtime in the repo. QuickJS-NG is a single ~2 MB exe that yt-dlp supports natively.
- **Measured**: `get-yt-dlp` 1.6 s: yt-dlp `2026.12.12` (23,676,803 bytes, sha256 `4ecf269c…76b6`),
  QuickJS `v0.19.0` (1,979,896 bytes, sha256 `b1315b12…628c`), 25,656,699 bytes total. Real fetch of
  `https://www.youtube.com/watch?v=aqz-KE-bpKQ` (Big Buck Bunny, CC BY 3.0) → 19,228,943-byte MP3,
  634.656 s, 242 kbps VBR 48 kHz stereo, decode OK. CLI `render --music <file|URL>` also stores the
  music on the project so a same-run timeline includes the song.

### FCP7 XML timelines: one format for Premiere, VEGAS and Resolve

- **Decision**: write Final Cut Pro 7 XML (`xmeml` v5) for all three apps; the `--app`/Timeline app
  picker only labels the output. Sequence 1920x1080, `timebase 60`, `ntsc FALSE`, NDF; one video
  track referencing original clips (`file://localhost/` + RFC 3986-encoded absolute path), two mono
  game-audio tracks linked to the video, two mono song tracks with level and 2 s end-fade keyframes,
  one marker per shot with game/kind/source/in/out in the comment. Only enabled shots (and enabled
  groups) are written; disabled groups and assists are out. Clip names are `<reason> - <game>`.
  Frame indices use `round(seconds * 60)`. Copy media copies used originals + song into
  `<xml stem>_media/` after checking needed bytes + 20 MB free and the UI shows the copy size.
  `TimelineReport.vfr_clips` lists used sources whose average fps differs from 60 by more than 0.05.
- **Why**: FCP7 XML is the one interchange format all three editors import (Premiere `File >
  Import`; VEGAS `File > Import > Final Cut Pro 7/DaVinci Resolve (*.xml)`; Resolve `File > Import >
  Timeline`). No vendor documents a different dialect for cuts, levels and markers; `.prproj`/`.veg`
  are proprietary. 60/1 non-NTSC matches what the renderer produces; VFR sources are flagged rather
  than pre-conformed because clips must reference originals.
- **Impact**: real import into the three editors is UNTESTED (Resolve 20.3 is installed on the dev
  machine; Premiere and VEGAS are not). Structure is verified by `scripts/verify_timeline.py`; three
  sample timelines live in `samples/`.

### GUI: three tabs, embedded trim editor, autosave, no updater

- **Decision**: one window (1180x780, min 920x620) with `Clips`, `Shots`, `Export` tabs; the trim
  editor is embedded on the right of the shot list; Exporting and Done replace the tabs in place.
  Autosave to `%LOCALAPPDATA%\BornCut\autosave.borncut.json` (600 ms debounce) and the last export
  folder in `%APPDATA%\BornCut\settings.json`; CLI ignores settings. Theme override
  `BORNCUT_THEME=light|dark`. No updater, no Store build, no context menu.
- **Why**: the workflow is linear (clips → shots → export), so tabs keep one window; embedding trim
  avoids a modal screen for 200+ shots; autosave protects long reviews. Leaving out the updater/store/
  shell work keeps Draft 1 verifiable.
- **Impact**: `gui/src/{main,clips,shots,trim,export,player}.rs`; `Drop for App` cancels workers and
  cleans temp files. The trim bar was updated in the 2026-12-30 polish round: it shows a default ±5 s
  view window with Zoom out / Zoom in / Whole source and edge scrolling during a handle drag (see the
  polish round entry above); the detected range is marked, handles can extend past detection
  (non-destructive: `detected_in`/`detected_out` untouched; Reset restores), handles take
  arrow/Shift/Home/End keys when focused, Left/Right step one frame on the main border.

### Placeholder brand assets and MSI

- **Decision**: `assets/brand/borncut.ico` / `borncut-placeholder.png` and
  `installer/assets/hero.bmp` are labelled placeholders, not the BornCode mark. `installer/build-msi.ps1`
  builds a per-machine WiX 3.11 MSI into `installer\out\BornCut-Setup.msi` and never runs it; the WiX
  zip is downloaded once with a pinned SHA-256. `.githooks` + `scripts/check-release.ps1` mirror
  BornCompress (version sync, outdated-checkout check).
- **Why**: brand art needs approval before any public release; building the MSI proves packaging and
  static-CRT/dist staging work without installing anything in Draft 1.
- **Superseded (2026-12-30)**: the brand kit is now real artwork - `assets/brand/` holds the
  upright three-tier monochrome silver/graphite icon (apex triangle, middle trapezoid, base
  trapezoid; two transparent cuts sloping down to the right), `borncut.ico`, both lockups and
  `borncut-preview.png` (see `assets/brand/README.md`); `borncut-placeholder.png` is removed.
  `installer/assets/hero.bmp` remains placeholder installer art. The first brand commit
  (`d4c1b40`) drew the mark sideways; the orientation was corrected to upright in the follow-up
  brand commit.

### Testing without the network or real editors

- **Decision**: core logic is tested with fake `ffmpeg.exe` / `yt-dlp.exe` binaries (env
  `CARGO_BIN_EXE_fake-*`) and an isolated `LOCALAPPDATA`; real FFmpeg is exercised by scripts and
  manual runs (`test-output/`, scripts in `scripts/`). The 54-clip Apex comparison and VFR checks are
  scripts run against the release CLI.
- **Why**: deterministic unit/integration tests plus real-media evidence without making tests slow
  or network-dependent.

---

## Earlier decisions (BornCompress lineage)

BornCut follows BornCompress's established choices: a core crate owning every rule, thin GUI and
CLI, pinned `windows-reactor` family `=0.101.0`, Mica + system theme brushes + Accent primary action,
English-only copy without botsplaining, static CRT (`+crt-static`), delay-load of
`api-ms-win-appmodel-runtime-l1-1-5.dll` for Windows 10, lean `dist\` staging via `native\package.ps1`,
per-machine WiX 3.11 MSI, `.githooks` release checks. Differences: no in-app updater or release
workflow, no shell extension or Store build, FFmpeg is not shipped in this repository, and the
output targets are montages and timelines instead of a size-capped clip.

---

Related: [[CLAUDE]] | [[docs/_index]] | [[docs/build/build-and-release]]
