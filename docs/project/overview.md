# Project Overview

> BornCut Draft 1 - a native Windows app that turns recorded game clips into montages and editor timelines.

---

## Purpose

BornCut scans a folder of recorded game clips (NVIDIA ShadowPlay DVR files and similar), classifies each clip by game (Apex Legends, Valorant, Unknown), detects shots in Apex Legends footage from the HUD and audio, lets the user review, reorder and trim the shots on a mouse-first montage timeline, preview it through a cached proxy, and exports finished montages (YouTube 1920x1080, Vertical 1080x1920, Discord size-capped) plus Final Cut Pro 7 XML timelines for Premiere Pro, VEGAS Pro and DaVinci Resolve. An optional song (local file or YouTube link) is mixed under the game audio.

Draft 1 is the first complete, verified vertical slice. It is intentionally limited (see "Not in Draft 1"). The `timeline` branch (code/release commit `e13b847`, base `main` `b965498`) adds the montage timeline editor, its core edit/proxy/media plumbing, manual song beat markers, the upright brand kit and a Fit-mode trim zoom lock (`e13b847`); it is not merged into `main`.

## Target Users

- Apex Legends players with a folder of ShadowPlay DVR recordings who want a knock/fight/elimination montage without scrubbing every clip
- Editors who want the cuts placed on a timeline in Premiere Pro, VEGAS Pro or DaVinci Resolve and then finish the edit there

## Tech Stack

| Component | Technology | Why |
| --- | --- | --- |
| Language | Rust 1.95+ (edition 2024) | One language for core, GUI and CLI, same as BornCompress |
| GUI | `windows-reactor` 0.101.0 (WinUI 3 / Windows App SDK) | Native Windows controls, Mica, light/dark theme, same stack as BornCompress |
| File pickers | `windows-pickers` 0.101.0 | Native open/save dialogs |
| Windows interop | `windows-sys` 0.101.0 (Win32 job objects) | Child processes die with the app; rendering and detection work runs on worker threads |
| Hashing | `sha2` 0.10 | SHA-256 of downloaded yt-dlp / QuickJS binaries and cache file names |
| Network | WinHTTP via `windows-sys` | GitHub release API and asset download for "Get yt-dlp" |
| Core library | `borncut-core` | Models, scan/classify, profiles, Apex detector, cache, render, timeline XML, timeline edit model, cached proxy, media cache, music, tools |
| Video processing | FFmpeg (`ffmpeg.exe` only) | Probe, classification frames, HUD scan, rendering, verification, MP3 conversion, timeline proxy/thumbnail/waveform extraction |
| YouTube music | official `yt-dlp.exe` + QuickJS-NG `qjs.exe` on demand | Not bundled; downloaded and checksum-verified only on click |
| Packaging | Cargo + `native/package.ps1` | `main`: lean `dist\` (39 files, 211.9 MB) with `BornCut.exe`, `BornCut-cli.exe`, WinUI runtime, app icon and `ffmpeg.exe`. `timeline`: `dist-timeline\` assembled by script (39 files, 202.8 MB, same file set, release exes + new upright icon) |
| Installer | WiX 3.11 MSI (`installer/`) | Per-machine install into `C:\Program Files\BornCut`, Start Menu + Desktop shortcuts; built for `main` only (70.5 MB, never run); no MSI built for `timeline` |

## Entry Points

1. **WinUI 3 window** (`BornCut.exe`) - three pages reached with footer Back/Next: Clips, Shots (shot list, compact preview and montage timeline card), Export
2. **CLI** (`BornCut-cli.exe`) - `scan`, `analyze`, `render`, `export-timeline`, `get-yt-dlp`
3. **Command-line arguments** - `BornCut.exe [project.borncut.json] [videos or folders...]`

## Context Snapshot

- Rust workspace in `native/`: `core` (library), `gui` (`BornCut.exe`), `cli` (`BornCut-cli.exe`)
- Version `0.1.0` in `native/Cargo.toml` (single source; read by `native/package.ps1` and `installer/build-msi.ps1`)
- English-only UI; minimal functional labels, no helper text or explanations (see `DESIGN.md`)
- Windows 10/11 x64; WinUI 3 runtime staged self-contained beside the exe; static C runtime
- FFmpeg is the only media binary the app needs; `ffprobe.exe` is never used
- Apex round-3 detector (`PROFILE_VERSION` `round3`, tag `apex@round3`, POC `poc-4` profile, rules in `core/src/apex/rows.rs`); raw detection cached per file under `RAW_VERSION` `raw1` and re-derived from cache when only the row/selection rules change
- Valorant `feed1` detects own kills and groups multi-kill fights. The editor queues included, unanalyzed Apex and Valorant clips on open. Explicit re-analysis can replace old unedited detector results; it keeps manual and trimmed shots.
- Apex analysis defaults to 2 files in parallel (1 on machines with fewer than 3 logical CPUs); with NVDEC available a parallel run uses 1 CUDA worker + `min(jobs - 1, 2)` software workers (max 3 active; Apex `supports_hw_decode()`, probe once per analyze run), a single stream stays software, and a CUDA worker retries a failed file once in software. Analysis scan FFmpeg processes run at below-normal priority.
- **Montage timeline (`timeline` branch):** full-width 224 px card on the Shots tab below the shot list and compact preview; separate toolbar, overview and canvas rows; fixed 164 px `Video` / `Song` track headers; ruler with range lane; one continuous playhead. Mouse-first editing: trim clip edges, reorder clips, scrub, range select + Remove range, song offset drag, single-pointer gestures with Esc cancel, Snap (8 px) for trim/range to cuts and playhead, dragged beat-marker slip snapped to the nearest knock tick, Ctrl+wheel zoom around the pointer. A trim started in Fit mode locks the press-time Fit zoom during the drag and refits on release (`e13b847`, fixing the edge overshoot 1.6 → 2.2167 s). Toolbar: Split, Remove, Undo, Redo, Remove range, time, Snap, zoom/Fit, More overflow; right-click menus; Q/W Start here/End here; Duplicate; Reset to detected; Clear range; mute + level sliders and Add song in track headers. Amber knock ticks hide within 6 px of clip edges. Manual song beat markers (`MusicRef.beat_markers`) are added by double-click, dragged to slip the song (snap to knock), deleted, undone/redone, persisted, and act as guides only. Playback uses a cached 480x270 60 fps H.264/AAC proxy (per-shot segments, mixed with levels/mute/song offset); edits invalidate it. Keyboard: Space, Left/Right, Up/Down, S, Delete, Q, W, Ctrl+Z/Y, Esc, with a typing guard. Core edits are non-destructive (`profile = None`, `detected_in`/`detected_out` kept); `game_muted` / `music_muted` (default false) zero effective levels in render and proxy; `offset` trims the song in render, proxy, XML and verifier; XML fade levels use stored `game_level`/`music_level` (mute flags are not applied to XML); edits preserve recoverability on re-analysis.
- **Brand (`assets/brand/`):** upright three-tier triangle mark (apex triangle up top, middle and base trapezoids, two parallel transparent cuts sloping slightly down to the right), strict-neutral silver/graphite palette (`#E9E9E9 #CFCFCF #737373 #404040 #181818 #0A0A0A`), `BornCut` vector lockups for dark and light backgrounds, 9-size `borncut.ico` (16–256 px, compact upright variant for 16–32 px), `borncut-preview.png`. The initial brand commit `d4c1b40` drew the mark sideways; `474df29` corrected it to upright. `BornCut.exe` `RT_ICON` payloads match `borncut.ico`. `installer/assets/hero.bmp` remains placeholder installer art.
- Outputs: H.264 High + AAC MP4 at 60 fps, and FCP7 XML (`.xml`) timelines; decode is probe-selected NVDEC (`-hwaccel cuda -hwaccel_output_format cuda`, GPU frames downloaded via `hwdownload,format=nv12,`) with bounded software fallback (`BORNCUT_CUDA_DECODE=0` forces software); montages render in one FFmpeg pass up to the tuning's chunk size (max `RENDER_CHUNK_CUTS = 6`: NVENC+NVDEC H 6 / V 4, NVENC+software H 4 / V 3, x264+NVDEC H 3 / V 2, x264+software H 2 / V 2), larger montages in sequential chunks (PCM-in-MOV intermediates, concat mux `-c:v copy` + single AAC) with retry tuning recomputed on NVENC→x264; render/verification FFmpeg calls run at below-normal priority; per-shot audio fills source PTS gaps ≥ 15 ms with silence in place; song-mix limiter uses `alimiter=limit=0.95:level=disabled:latency=1` (no +239-sample / +4.98 ms lookahead delay)
- Local data in `%LOCALAPPDATA%\BornCut\`: `cache\detect\` (raw1 raw-detection cache entries), `cache\timeline\` (bounded LRU timeline cache: filmstrip tiles, waveforms, proxy segments/MP4; default 256 MiB, `BORNCUT_TIMELINE_CACHE_MB`), `music\`, `yt-dlp.exe`, `qjs.exe`, `autosave.borncut.json`
- Tests at `e13b847` (timeline branch): **281 passing, 1 ignored** — borncut-core unit 222 passed + 1 ignored real-FFmpeg proxy smoke (`timeline_proxy::tests::real_proxy_smoke`), core integration 13, GUI 46; `scripts/test_verify_render_sync.py` 22 tests passing; clippy clean; rustfmt clean on timeline-changed files (one pre-existing unrelated diff in `native/crates/gui/examples/playback_probe.rs`, so full-repo fmt is not clean). At `main` `b965498`: 191 tests (150 / 13 / 28)
- Builds: `timeline` release `native/target/release/BornCut.exe` 6,150,656 bytes, SHA-256 `99F1C13869C208702ECF82EAFE2E179C7FCB84FD79908A0E5AD61C64A31F8550`; `BornCut-cli.exe` 1,672,192 bytes, SHA-256 `C05AEAB9B11A83ACFCCB693DA68829E1F604D8C16251043F8C93B9F0CA5405A0`; `dist-timeline\` 39 files, 212,636,114 bytes (202.8 MiB), same relative file set as `dist\` (36 identical files, 3 differing: `BornCut.exe`, `BornCut-cli.exe`, `assets/brand/borncut.ico`); icon verify PASS (9 `RT_ICON` payloads match the ICO, 9 `RT_GROUP_ICON` entries); release smoke `dist-timeline\BornCut.exe work/scenario3.json` shows `3 shots, 3 included, 0:04.80` (`shots-out/release-scenario3.png`), CLI `--help` exit 0. `main` untouched at `b965498`; `dist\` untouched (`dist\BornCut.exe` SHA-256 `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`, CLI `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`; MSI built on main only, never run). No MSI built or run for `timeline`.
- Timeline evidence is in `test-output/timeline/` (scenario render, mute/song-offset renders, beat-marker render, VFR XML check, traces, screenshots); end-to-end scenario results are in `test-output/timeline/RESULTS.md` (handler-level pointer bridge + UIA buttons; no physical mouse drag; trim 1.6 → 2.0 s, range removal to 4 shots / 4.70 s, reorder, Undo/Redo, beat marker snap, GUI export 4.700 s, music-muted CLI sync PASS, reopen and 920x620 narrow layout checked). See `docs/testing/testing-strategy.md` and `docs/build/build-and-release.md`.
- No network access at launch; only "Get yt-dlp" and YouTube song fetch use the network

## Not in Draft 1

- In-app updater and any update check, GitHub release workflow, code signing
- Microsoft Store / MSIX build
- Explorer context menu / shell extension
- Bundled yt-dlp / QuickJS binaries or a custom slim FFmpeg build
- Importing timelines back from editors, transitions, titles, colour or speed changes
- Transitions or video effects (manual beat markers are guides only)
- Real-editor import verification (the XML is verified structurally; the editors were not launched)
- Timeline branch limits: `timeline` is not merged to `main`; no MSI was built or run for it; no physical mouse drag was performed in the final end-to-end run (synthetic motion injection failed with `ERROR_INVALID_PARAMETER` 87; a temporary handler-level pointer bridge was removed before `e13b847`, buttons used UIA `InvokePattern`); high-contrast theme and 125% / 150% DPI scaling are untested; `scripts/verify_render_sync.py` models game audio only (music-bearing renders can flag audio correlation windows while offsets are 0.00 ms and video PSNR is clean); beat markers are guides only; the 480x270 proxy is preview-only

## When to Read This

- Starting work on this project for the first time
- Need to understand what the app is and how its parts fit

Read with:

- `docs/architecture/structure.md` [[docs/architecture/structure]]
- `docs/features/clips-and-analysis.md` [[docs/features/clips-and-analysis]]
- `docs/reference/ui-strings.md` [[docs/reference/ui-strings]]

---

Related: [[docs/architecture/structure]] | [[docs/features/clips-and-analysis]] | [[README]] | [[DESIGN]]
