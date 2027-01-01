# BornCut - Project Hub

> Central operational hub for AI agents working on this codebase. `CLAUDE.md` mirrors this file.
> Full documentation: [[docs/_index]].

---

## Identity

| Field | Value |
|-------|-------|
| Name | BornCut |
| Type | Desktop utility (Windows 10/11 x64, WinUI 3) |
| Stack | Rust 1.95+ (edition 2024), windows-reactor 0.101 (WinUI 3), windows-pickers, windows-sys (job objects + WinHTTP), FFmpeg (`ffmpeg.exe` only), yt-dlp + QuickJS-NG (downloaded on demand), WiX 3.11 MSI |
| Version | 1.2.0 |
| License | MIT (application code); third-party tools keep their own licences, see [[docs/third-party]] |
| Status | `v1` integrates the GUI and engine fixes, Valorant detection, the foreground wheel hook, and 1.0.0 release files. YouTube clip import is pending. |

Current state (2026-12-30, `timeline` branch: code/release commit `e13b847` (HEAD also includes the docs commit(s) that follow it), base `main` `b965498`): the Shots tab carries a full-width, mouse-first montage timeline card (224 px tall) below the shot list and compact preview: separate toolbar, overview and canvas rows; fixed 164 px track headers; ruler with a dedicated range lane; video row, song row and scrollbar; one continuous playhead across rows. Core `timeline_edit.rs` owns frame-exact layout/viewport/hit-testing and pure edit operations (trim one edge with ripple, split, reorder included shots, duplicate, remove from timeline, remove range, Start here / End here, song offset, beat-marker helpers); edits set `profile = None` so re-analysis keeps them, and the GUI Reset to detected range restores the stored `detected_in`/`detected_out` bounds. Toolbar primary controls: Split, Remove, Undo, Redo, Remove range, playhead/total time, Snap, zoom out/in, Fit, More overflow (Duplicate clip, Start here, End here, Reset to detected range, Split at playhead, Remove from timeline, Add/Remove beat marker, Clear range); right-click context menus reuse the same actions; single-pointer trim/reorder/song-offset drag with Esc cancel; wheel scroll and Ctrl+wheel zoom around the pointer; Snap (8 px) applies to trim and range edges (cut boundaries and the playhead), while dragged beat markers snap to the nearest knock tick. A trim started in Fit mode locks the view at the press-time Fit zoom for the gesture and returns to Fit on release (Esc restores); `e13b847` fixed the old rescaling that made an edge dragged to 2.0 s overshoot to 2.2167 s (px/s 196.667 to 182.122). Track headers hold mute + level slider for game and song plus `Add song`. Detected knock ticks are amber on the video row, hidden within 6 px of clip edges, and are snap targets for dragged beat markers. Manual song beat markers live in `MusicRef.beat_markers` (song source seconds; double-click the song row at that time or use the menu at the playhead, drag to slip the song offset snapped to the nearest knock, Delete/More menu, undo/redo, persisted; guides only, never rendered or exported). Keyboard on the Shots tab (ignored while typing): Space play/pause, Left/Right step one frame, Up/Down previous/next cut, S split, Delete remove, Q/W Start here/End here, Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y undo/redo, Esc cancel gesture. Montage playback uses the native engine in `native/crates/playback` (`borncut-playback`): original clips are decoded on the GPU (Media Foundation, D3D11VA; software fallback via `BORNCUT_SOFTWARE_DECODE`), pictures are blitted to the preview swap chain, and a WASAPI mixer (game audio plus song with offset, end fade, levels and limiter) is the clock. No preview file is encoded; the proxy encoder was removed in `30ee230`. Edits re-plan the engine. `ExportSettings.game_muted` / `music_muted` (default false) zero only the effective levels (`effective_game_level()` / `effective_music_level()`, used by render and proxy; XML export keeps stored `game_level`/`music_level`); `MusicRef.offset` trims the song in render, proxy, XML and `verify_timeline.py`. Lazy filmstrips (85x48 tiles) and waveforms come from a bounded LRU disk cache (`media_cache.rs`, default 256 MiB, `BORNCUT_TIMELINE_CACHE_MB`, `%LOCALAPPDATA%\BornCut\cache\timeline`). Optional trace via `BORNCUT_TIMELINE_TRACE=<path>` logs `app_view_ms`, `media_request`/`media_done`, (the native engine does not write playback trace events yet). The brand kit (`assets/brand/`) is real artwork: an **upright three-tier triangle** (apex triangle on top, middle and base trapezoids, two parallel transparent cuts sloping slightly down to the right) in strict-neutral monochrome silver/graphite, with `BornCut` wordmark lockups, 9-size ICO and `borncut-preview.png`; `d4c1b40` drew it sideways and `474df29` corrected it to upright - never revert to a right-facing play triangle. Branch history: `c0d62c7` edit model, `d19a4bf` playback probe example (dev), `57dc586` media cache, `20d0b60` proxy, `116a67b` GUI editor/shortcuts, `89e76c9` proxy playback/trace, `abcdff2` lazy media, `c8cd155` card redesign, `74def70` core mute/duplicate/range/markers, `37a735c` mouse-first workflows, `2891f8c` knock + beat markers, `61b5719` knock inset, `d4c1b40`/`474df29` brand, `e13b847` Fit-mode trim zoom lock.

Timeline checks and builds (at `e13b847`): **281 Rust tests pass** (borncut-core unit 222 passed + 1 ignored real-FFmpeg `timeline_proxy::tests::real_proxy_smoke`, runner integration 13, borncut-gui unit 46), 0 failed; `cargo clippy --workspace --all-targets -- -D warnings` clean; rustfmt clean on the timeline-changed files, except one pre-existing unrelated diff in `native/crates/gui/examples/playback_probe.rs` (do not claim full-repo fmt clean); `scripts/test_verify_render_sync.py` **22 tests** pass. Timeline evidence: `test-output/timeline/`; end-to-end scenario results in `test-output/timeline/RESULTS.md` (handler-level pointer bridge removed before commit + UIA buttons; no physical mouse drag): trim edge 1.6→2.0 s / total 5.20 s, range removal → 4 shots / 4.70 s / 282 frames, reorder, undo/redo, beat marker 2.6 s dragged to first knock 1.55 s (offset 1.049986), GUI export defaults YouTube 8.4 MB / Vertical 8.5 MB (282 frames, 4.700 s), GUI YouTube sync 4/4 cuts offsets 0.00 ms PSNR 20/20 min 45.5 / median 47.6 dB (1 music-model correlation outlier), music-muted CLI render PASS (4 cuts, 9 windows, 0 outliers, offsets 0.00 ms, PSNR 20/20 min 44.6 / median 48.5 dB), reopen persisted (4 shots, 0:04.70, order and offset 0:01.05), narrow 920x620 client toolbar fits (capture 922x623; buttons x 1996–2860, no overlap). Scenario-3 CLI render 4.80 s passes `verify_render_sync.py --all-cuts` (3 cuts, 13 windows, 0 outliers, offsets 0.00 ms, corr min 0.9382, PSNR 15/15 min 45.7 / median 48.2 dB, `scenario-render/sync.txt`); mute renders verified by volumedetect (unmuted mean -27.2 / max -5.8 dB; game muted -46.3 / -30.1; music muted -27.2 / -6.1; all muted -91.0 / -91.0); song-offset tone renders verified (offset 0 440 Hz; offset 2 880 Hz; offset 3 880 Hz then 220 Hz at 1.3 s); beat-marker render offsets 0.00 ms and PSNR 15/15 45.6/48.4 dB, with 7 audio windows flagged because the verifier models game audio only (`out-scenario-markers/sync.txt`); old projects open (`shots-out/old-project.png`, 24 shots, 16 included, 4:46.12, missing red); VFR Resolve XML check passes (3 clips, 1757 frames, 3 markers, max error 4.67 ms). Runtime debug measurements: 220 shots WS 280.1 MB / private 254.5 MB, `app_view_ms` median 38 / p95 57 / max 70; 124 cuts WS 316.7-321.7 MB / private ~299 MB, median 36 / p95 52 / max 59; zoomed 220 media 28.45 s cold debug for 42 items, Fit 8 items 686 ms, cache 188 files 16.9 MB; proxy trace `proxy_built` 224 ms, `proxy_open_ms` 168, `first_frame_ms` 72 first / 34 replay, `play_end` pos 4.804. Builds: `cargo build --release --workspace` in `native/`; debug exe `native/target/debug/BornCut.exe`; release exe `native/target/release/BornCut.exe` 6,150,656 bytes SHA-256 `99F1C13869C208702ECF82EAFE2E179C7FCB84FD79908A0E5AD61C64A31F8550`, CLI `BornCut-cli.exe` 1,672,192 bytes SHA-256 `C05AEAB9B11A83ACFCCB693DA68829E1F604D8C16251043F8C93B9F0CA5405A0`; `dist-timeline/` reassembled by copying the release exes, WinUI runtime, `ffmpeg.exe` from `dist/` and `assets/brand/borncut.ico` (`test-output/timeline/assemble_dist_timeline.ps1`, ignored via `.gitignore`): **39 files, 212,636,114 bytes (202.8 MiB)**, same relative file set as `dist/` (36 files identical, 3 differ: `BornCut.exe`, `BornCut-cli.exe`, `assets/brand/borncut.ico`); icon verify PASS (9 `RT_ICON` payloads match `assets/brand/borncut.ico`, `RT_GROUP_ICON` 9 entries, planes normalized 0→1); release smoke `dist-timeline/BornCut.exe work/scenario3.json` shows `3 shots, 3 included, 0:04.80` (`shots-out/release-scenario3.png`), `BornCut-cli --help` exit 0. `dist/` and `main` are untouched (`main` at `b9654981ece507868e4aa346349a2e2aaa1ab83f`; `dist/BornCut.exe` SHA-256 `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`; CLI `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`). No MSI was built or run for the timeline branch; `installer/assets/hero.bmp` remains placeholder installer art.

Main baseline (at `b965498`, 2026-12-30 round 3 + render/analysis optimization + audio-offset fix): Apex round 3 (`apex@round3`, POC `poc-4`, rules in `core/src/apex/rows.rs`), raw detection cache (`RAW_VERSION` `raw1`), re-analysis policy (`Shot.detected_enabled`), probe-selected NVDEC default with bounded software fallback and tuned chunks up to 6 cuts, hybrid analysis, FCP7 XML timelines, YouTube music tools, `alimiter=limit=0.95:level=disabled:latency=1`; detailed rules are in the Key Warnings below, [[docs/testing/testing-strategy]] and [[decisions]]. At `b965498`: 191 Rust tests (150 core unit, 13 integration, 28 GUI), `scripts/test_verify_render_sync.py` 22 tests; final 124-cut NVENC render `test-output\round3\render-final-check\borncut__youtube_1080p60_12Mbps.mp4` (356,873,098 bytes, SHA-256 `778A36B3348B00A6AE852462CD4CCF9467359562022F2B8325449000E292FB9F`) passes `--all-cuts` (124/124 cuts, 495 windows, 0 outliers, offsets -4.69..+3.31 ms, PSNR 620/620 min 44.1 / median 47.5 dB); `dist\` 39 files / 211,924,607 bytes; `BornCut-cli.exe` SHA-256 `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`; `BornCut-Setup.msi` 70,508,544 bytes, SHA-256 `22EB4DC063F71078AB69A1A3823D8E430BA618B4B580EA4A158282116D91476F`, version 0.1.0, **built on main only and never executed**. Resolve 20.3 Free comparison kit is in `docs/integrations/resolve-benchmark-kit.md` (Resolve was never launched; no Resolve timings, no faster-than-Resolve claims). See [[docs/testing/testing-strategy]], [[docs/build/build-and-release]], [[decisions]].

---

## Timeline playback and song follow-up

- Clips keeps song selection above the scrolling game groups. Export shows the shared song with `Change song`; scan and analysis preserve the current selection.
- Montage Play builds a preview window at the playhead and prefetches subsequent windows in the same player. Export still uses original video. See [[docs/features/review-and-trim]] and `test-output/timeline/playfix/`.
- For isolated test runs, use `BORNCUT_DATA_DIR` (an absolute path). Leave Windows profile and known folders alone. Pickers use validated preferred/known folders with a Computer fallback.
- Explicit paused seeks prioritize the target picture; Play resumes decoder lookahead. For noninteractive exact-seek timing, use the release `borncut-playback` `probe` example. Timeline `ui_frame` trace events are composition callbacks; they do not measure video presentation.

## Read First

- `docs/_index.md` [[docs/_index]] - full documentation map
- `docs/project/overview.md` [[docs/project/overview]] - identity, scope, not-in-Draft-1
- `DESIGN.md` [[DESIGN]] - UI direction, states, copy rules
- `decisions.md` [[decisions]] - why things are the way they are

---

## Task Routing

| Task | Read First |
|------|------------|
| Clips, classification, Apex round-3 detector, raw cache, re-analysis, parallel/hybrid analysis | `docs/features/clips-and-analysis.md` |
| Shots tab: shot list, review rows, preview | `docs/features/review-and-trim.md`, `native/crates/gui/src/shots.rs`, `preview.rs` |
| Montage timeline editor (card geometry, interactions, markers, native playback, trace) | `native/crates/gui/src/timeline.rs`, `native/crates/core/src/{timeline_edit,timeline_media,media_cache}.rs`, `native/crates/playback/`, `docs/architecture/structure.md`, `DESIGN.md` (Timeline card) |
| Brand kit (upright three-tier mark, lockups, multi-res ICO, preview) | `assets/brand/README.md`, `DESIGN.md` (Brand), `native/crates/gui/build.rs` |
| Render chain, audio PTS-gap fix, probe-selected NVDEC default + software fallback, tuned chunks up to 6 cuts, montage modes, Discord size, verification | `docs/features/export.md`, `docs/integrations/ffmpeg.md` |
| A/V sync and video time mapping of a rendered montage | `scripts/verify_render_sync.py`, `scripts/test_verify_render_sync.py`, `docs/testing/testing-strategy.md` (Round 3, audio-offset follow-up and final optimization) |
| Render benchmark and Resolve 20.3 Free comparison kit | `scripts/benchmark_render.py`, `scripts/benchmark_process.ps1`, `docs/integrations/resolve-benchmark-kit.md`, `docs/testing/testing-strategy.md` (Round 3 final optimization) |
| YouTube music / "Get yt-dlp" download | `docs/integrations/youtube-music.md` |
| FCP7 XML timeline export | `docs/integrations/timeline-export.md` |
| UI strings (English) | `docs/reference/ui-strings.md`, `DESIGN.md` |
| Building, packaging, MSI, release checks | `docs/build/build-and-release.md` |
| Tests, fake binaries, manual checklist | `docs/testing/testing-strategy.md` |
| Constants and limits | `docs/reference/constants.md` |
| Third-party licences and reasoning | `docs/third-party.md` |

---

## Directory Tree (Authoritative)

```text
borncut/
├── .cargo/config.toml            # +crt-static for the workspace
├── .githooks/                    # pre-commit / pre-push release checks (core.hooksPath)
├── assets/brand/                 # Brand kit: upright three-tier icon, lockups, borncut.ico, preview, README.md
├── docs/
│   ├── _index.md                 # Documentation navigation hub
│   ├── third-party.md            # yt-dlp, QuickJS-NG, FFmpeg, WiX: licences and how they are obtained
│   ├── project/overview.md       # Identity, scope, not-in-Draft-1
│   ├── architecture/structure.md # Crates, core modules (timeline edit/media/cache), `native/crates/playback` (native montage engine), GUI screens/workers (timeline card, native playback), CLI
│   ├── features/
│   │   ├── clips-and-analysis.md # Scan, classify, Apex round-3 detector, raw cache, re-analysis, parallel/hybrid analysis, manual shots
│   │   ├── review-and-trim.md    # Shot list, reorder, preview, non-destructive trim, keyboard
│   │   └── export.md             # Montage modes, targets, render chain (audio gap fix, NVDEC default + software fallback, tuned chunks up to 6), song, Discord sizing, verification
│   ├── integrations/
│   │   ├── ffmpeg.md             # Single ffmpeg.exe: discovery, calls, NVDEC probe/software fallback, time mapping, audio gap fix, tuned chunks, slim component list
│   │   ├── youtube-music.md      # yt-dlp + QuickJS-NG, URL rules, invocation, real fetch
│   │   ├── timeline-export.md    # FCP7 XML for Premiere/VEGAS/Resolve, copy media, VFR, samples
│   │   └── resolve-benchmark-kit.md # Resolve 20.3 Free comparison kit (not run): sample timelines, benchmark_process.ps1, method
│   ├── build/build-and-release.md# Cargo, package.ps1, WiX MSI, hooks, versioning, main build record, timeline dist-timeline record
│   ├── testing/testing-strategy.md # Cargo tests (281), fake FFmpeg/yt-dlp, VFR checks, round-3/final optimization, timeline validation, manual checklist, results
│   ├── reference/
│   │   ├── constants.md          # Tunable constants and limits
│   │   └── ui-strings.md         # English UI and CLI strings
│   └── demo/                     # README screenshots (placeholder copies of app states)
├── native/
│   ├── Cargo.toml                # Workspace version 0.1.0: core, gui, cli
│   ├── package.ps1               # cargo build --release + lean dist\
│   └── crates/
│       ├── core/                 # borncut-core: model, scan, classify, profile, apex/ (round 3), cache (raw1), analyze (re-analysis, hybrid scan), render (gap fix, NVDEC+software fallback, tuned chunks up to 6, song offset, mute), timeline (XML + song offset), timeline_edit (frame-exact edit model), timeline_proxy (cached 480x270 60 fps proxy), timeline_media + media_cache (bounded LRU filmstrip/waveform cache), music, tools, proc
│       ├── gui/                  # borncut-gui -> BornCut.exe (main, clips, shots, preview, timeline, export, player; examples/playback_probe.rs dev probe)
│       └── cli/                  # borncut-cli -> BornCut-cli.exe
├── installer/
│   ├── BornCut.wxs               # Per-machine WiX MSI source
│   ├── Ui.wxs                    # Installer pages (adapted from BornCompress)
│   ├── build-msi.ps1             # Downloads WiX 3.11, generates Files.wxs, builds the MSI (never runs it)
│   └── assets/hero.bmp           # Placeholder installer artwork
├── scripts/
│   ├── check-release.ps1         # Version sync + outdated-checkout checks
│   ├── verify_timeline.py        # Structural verification of exported FCP7 XML against the project
│   ├── make_vfr_fixture.py       # Synthetic VFR clip with gaps, flash frames and beeps
│   ├── verify_vfr_render.py      # Synthetic + real VFR render checks
│   ├── verify_vfr_gap.py         # Real VFR gap edge check (start/end inside a gap)
│   ├── verify_render_sync.py     # Real montage A/V sync offsets + video time mapping (PSNR), PTS-faithful per-cut reference; default cuts cover production chunk sizes 2/3/4/6
│   ├── test_verify_render_sync.py # Unit tests for the verifier reference and default cut selection (22)
│   ├── benchmark_render.py       # Fixed BornCut CLI render benchmark: wall, speed, RAM, GPU, CPU, disk, stages, attempts
│   ├── benchmark_process.ps1     # Samples RAM/CPU of one running process (Resolve comparison kit)
│   ├── compare_apex_events.py    # Compare Apex project shots/events against POC events.csv / cuts.csv
│   └── capture-window.ps1, ui.ps1 # Screenshot and UI automation helpers (dev only)
├── samples/                      # Three ready sample timeline exports with their source projects
├── dist/                         # Staged runnable app from main (gitignored; untouched by timeline)
├── dist-timeline/                # Timeline branch release candidate, 39 files / 202.8 MiB (gitignored; assembled; no MSI)
├── DESIGN.md                     # BornCut design system
├── AGENTS.md / CLAUDE.md         # This hub
├── decisions.md                  # Design decisions log
├── README.md                     # User-facing documentation
├── LICENSE                       # MIT
└── test-output/                  # Gitignored evidence, trace logs, PROGRESS.md, timeline/RESULTS.md
```

---

## Quick Commands

```powershell
.\native\package.ps1                                   # build workspace + stage dist\
.\installer\build-msi.ps1                              # -> installer\out\BornCut-Setup.msi (built, never run)
native\target\release\BornCut.exe                      # run GUI
native\target\release\BornCut-cli.exe help             # CLI
cargo test --workspace --manifest-path native\Cargo.toml   # core 211, integration 13, GUI 48, playback 3 pass after the proxy removal (+1 ignored real-FFmpeg proxy smoke)
cargo test --workspace --manifest-path native\Cargo.toml -- --ignored   # no ignored tests remain since the proxy encoder was removed (30ee230)
cargo clippy --workspace --all-targets --manifest-path native\Cargo.toml -- -D warnings
cargo fmt --all --manifest-path native\Cargo.toml -- --check   # currently one pre-existing diff in native/crates/gui/examples/playback_probe.rs; format changed files
cargo build --release --workspace --manifest-path native\Cargo.toml   # -> native\target\release\BornCut.exe + BornCut-cli.exe
powershell -NoProfile -ExecutionPolicy Bypass -File test-output\timeline\assemble_dist_timeline.ps1   # timeline candidate -> dist-timeline\ (gitignored script)
python scripts\verify_timeline.py test-output\timeline\old-format-check\vfr\borncut_timeline.xml test-output\timeline\vfr-timeline.json
python scripts\benchmark_render.py --project test-output\round3\apex54-final.json --label final-long --targets youtube --encoder nvenc --runs 3
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\benchmark_process.ps1 -ProcessName Resolve -Json out\resolve.json -Md out\resolve.md
git config core.hooksPath .githooks                    # enable release checks once per clone
```

---

## Working Rules

1. **English-only UI, no botsplaining** - every user-facing string is English; labels name controls or actions, no subtitles/helper paragraphs/explanations, no middle-dot punctuation. Check [[docs/reference/ui-strings]] and `DESIGN.md` before adding a string.
2. **FFmpeg only** - a single `ffmpeg.exe`; `ffprobe.exe` is never invoked at runtime. Use `borncut_core::find_ffmpeg` and handle the missing case (GUI InfoBar, CLI exit 1).
3. **Core owns the rules** - models, scan/classify, profiles, Apex detection, cache, analysis, render plan and chain, timeline, music, tools and process handling live in `crates/core`; GUI and CLI are thin. Do not put business rules in `crates/gui`.
4. **All cutting is by time** - never cut video by source frame count. Cuts use `round(seconds * 60)` everywhere; render decodes up to 1 s of pre-roll, resamples by timestamp (`fps=60:start_time=0`), trims to exact frame indices on that grid, and cuts audio to `N * 800` samples. See [[docs/integrations/ffmpeg]] and `decisions.md`.
5. **Apex round-3 selection rules stay isolated in `core/src/apex/rows.rs`** - the full POC round-3 (`poc-4`) selection/merge/length rules live there (duplicate dedupe, quiet-gap merge split, bounded engagement lookback, 0.7 s multi-knock end, 0.8 s minimum shot, overlap guard), with `PROFILE_VERSION = "round3"` (tag `apex@round3`). Do not spread row logic into `render.rs`, `timeline.rs` or the GUI.
6. **Detection results are cached per file by raw scan** - key is path + size + mtime_ns + profile id + `raw_version` (`core/src/cache.rs`; `RAW_VERSION = "raw1"`, `ApexProfile::raw_version()` returns `"raw1"`). Cache entries hold the raw detection (`output.raw`: version, duration, events, support samples, gunfire) separately from derived shots/events; cache hits re-derive through `derive_cached()` / `apex::build_detection` using the current `rows.rs` rules. A rule-only change in `rows.rs` bumps `PROFILE_VERSION` (currently `round3`) and does not rescan as long as `RAW_VERSION` stays `raw1`; any detector/raw-extraction change must bump `RAW_VERSION`. Re-analysis of an older-tag file replaces unedited detector shots/events and keeps manual/trimmed/toggled shots (`Shot.detected_enabled`; legacy round-2 heuristic + documented overlap ambiguity); opening a project never runs detection; project schema stays 1.
7. **`windows-reactor` is pinned** (`=0.101.0`, same for `windows-pickers`, `windows`, `windows-sys`). Keep UI code thin; blocking work stays on worker threads and returns through `ComponentCompletion`; UI state changes only on the UI thread. `gui/build.rs` delay-loads `api-ms-win-appmodel-runtime-l1-1-5.dll` for Windows 10.
8. **Outputs are never overwritten** - renders and timelines publish under the first free name (`_2`, `_3`, ...); partial outputs are removed on cancel/failure; every video is verified (metadata + full decode) before publishing.
9. **No network at launch** - only "Get yt-dlp" / `get-yt-dlp` (SHA-256 verified official assets) and a user-requested YouTube song fetch touch the network. No cookies, no `--remote-components`, no bundled yt-dlp/QuickJS.
10. **Version + release stay in sync** - `native/Cargo.toml` is the single version source. Record every version under `Versioning` in [[docs/build/build-and-release]] and as a heading ending in `(X.Y.Z)` in `decisions.md`; `AGENTS.md` and `CLAUDE.md` carry `| Version | X.Y.Z |`. `.githooks` enforces this.
11. **Brand mark is the upright three-tier triangle** - `assets/brand/` is real artwork: an upright triangle (apex up, broad base) split by two parallel slanted transparent cuts into apex, middle and base tiers, monochrome silver/graphite with strict neutral R=G=B, plus `BornCut` wordmark lockups and a 9-size ICO (16-32 px use the compact upright variant). Never revert to a right-facing play triangle: the first brand commit `d4c1b40` drew it sideways and `474df29` corrected it to upright. `assets/brand/README.md` is the source; `installer/assets/hero.bmp` is still placeholder installer art.
12. **Draft 1 boundaries** - no in-app updater, no Store build, no shell extension. Real editor import is untested. Do not claim otherwise in docs or reports.
13. **Timeline edits are non-destructive** - `timeline_edit.rs` marks edited/split/duplicated shots `profile = None` so re-analysis keeps them and keeps `detected_in`/`detected_out` for Reset to detected; `MusicRef.beat_markers` are editor guides only (never rendered or exported); `ExportSettings.game_muted` / `music_muted` only zero the effective level (`effective_*_level()`), the stored level is kept and XML export still writes the stored levels.

---

## Doc Workflow

When creating or significantly modifying a feature:

1. Create or update the feature doc in `docs/features/` (or the matching category)
2. Add wiki links in the doc's Related section
3. Update the Documentation Map below
4. Update `docs/_index.md` if a doc was added
5. Update `decisions.md` for lasting design choices
6. Update `docs/reference/ui-strings.md` and `docs/reference/constants.md` when strings or numbers change

### Where to put docs

| Category | Path | When |
|----------|------|------|
| Feature workflow | `docs/features/` | New user-facing behavior |
| Architecture | `docs/architecture/` | Structural changes |
| Reference | `docs/reference/` | New constants, options, strings |
| Build/release | `docs/build/` | Build process changes |
| Integration | `docs/integrations/` | External tool changes |
| Testing | `docs/testing/` | Test strategy, fixtures, measurements |

---

## Documentation Map

### Project
- [[docs/project/overview]] - purpose, users, tech stack, entry points, timeline status, brand mark, not-in-Draft-1
- [[DESIGN]] - BornCut design system (layout, timeline card, states, copy rules, brand, screenshots)
- [[docs/third-party]] - third-party tools and licences

### Architecture
- [[docs/architecture/structure]] - crates, core modules (incl. `timeline_edit`, `timeline_media`, `media_cache`; native montage playback in `native/crates/playback`), GUI state/workers (timeline card, media worker, proxy playback, trace), CLI

### Features
- [[docs/features/clips-and-analysis]] - scan, classification, Apex round-3 detector (`apex@round3`), raw detection cache (`raw1`), re-analysis policy (`detected_enabled`), parallel/hybrid analysis, manual shots
- [[docs/features/review-and-trim]] - shot list, thumbnails, reorder, preview, keyboard (timeline-branch changes: see `DESIGN.md` and `docs/architecture/structure.md` until the feature doc is synced)
- [[docs/features/export]] - montage modes, targets, song, time-based render chain (audio PTS-gap fix, probe-selected NVDEC default + software fallback, tuned chunks up to 6 cuts), Discord sizing, verification, round-3 export checks

### Integrations
- [[docs/integrations/ffmpeg]] - single `ffmpeg.exe`, call shapes, NVDEC probe + software fallback, time mapping, audio PTS-gap compensation, per-tuning chunks/threads, VFR measurements, slim build components
- [[docs/integrations/youtube-music]] - yt-dlp + QuickJS-NG download, link rules, invocation, safe names, real fetch
- [[docs/integrations/timeline-export]] - FCP7 XML for Premiere/VEGAS/Resolve, structure, copy media, VFR notes, samples
- [[docs/integrations/resolve-benchmark-kit]] - Resolve 20.3 Free comparison kit: sample timelines, `scripts/benchmark_process.ps1`, measurement method (Resolve never launched, no timings)

### Build
- [[docs/build/build-and-release]] - Cargo, `native/package.ps1`, WiX MSI, hooks, release checks, versioning, main build record, timeline branch release candidate (`dist-timeline\`, release hashes, no MSI)

### Testing
- [[docs/testing/testing-strategy]] - cargo tests (281 at `e13b847`), fake FFmpeg/yt-dlp, VFR checks, round-3 Apex/cache/migration/audio-sync verification, final optimization benchmarks, timeline branch tests/renders/trace/scenario (`RESULTS.md`), GUI checklist, measured results

### Reference
- [[docs/reference/constants]] - tunable constants, limits, timings
- [[docs/reference/ui-strings]] - English UI and CLI string reference

---

## Key Warnings

- **English-only UI, no botsplaining** - see [[docs/reference/ui-strings]] and `DESIGN.md`
- **FFmpeg is required but not in the repo** - single `ffmpeg.exe`; `ffprobe` is a development tool only (never called by the app)
- **VFR ShadowPlay clips** - the real clip `03.43.48.13` averages 52.7 fps with gaps up to 0.49 s; never use frame-count cutting (the POC round-2 `trim=end_frame=N,setpts=N*...` chain is wrong and was not ported). The render chain uses pre-roll + `fps=60:start_time=0` + exact frame-index trim, and audio cut by time to `N*800` samples with hard PTS-gap compensation (`min_hard_comp=0.015:max_soft_comp=0:first_pts=0`).
- **Round 3 landed** - `ApexProfile` is round 3 (`PROFILE_VERSION` `round3`, tag `apex@round3`, embedded POC `poc-4` profile); `core/src/apex/rows.rs` holds the full round-3 rules and the 25 ported POC rows tests. Raw scans are cached under `RAW_VERSION` `raw1` and re-derived from raw on rule-only changes; opening a project never runs detection; explicit analysis of an older-tag file replaces unedited detector shots/events and keeps edits (`Shot.detected_enabled`; legacy round-2 overlap-disabled validated-elimination heuristic; a round-2 user-disabled validated elimination overlapping another enabled old-tag shot is indistinguishable and replaced).
- **Audio PTS gaps are filled, not collapsed** - the real clip `03.43.48.13` has a 45.1 ms source audio PTS gap at 2.774 s; the per-shot chain `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0` fills gaps ≥ 15 ms with silence at the same timeline position; music keeps `async=0`; the song-mix limiter uses `alimiter=limit=0.95:level=disabled:latency=1` (`latency=1` removes the +239-sample / +4.98 ms lookahead delay on every song-mixed render). `scripts/verify_render_sync.py <project.json> <montage.mp4> [--all-cuts] [--out report.txt]` checks real montages for A/V offsets (cross-correlation) and video time mapping (PSNR on 60 fps slots) against a PTS-faithful per-cut reference (raw mono 48 kHz PCM + audio packet PTS, expected buffer anchored at `T = start_frame * 800`, absolute hard-gap resync at 720 samples; legacy full-source reference fallback only for exotic sources where `len(raw) != len(pts) * 1024`). Default cuts: first cut, last cut, all VFR `03.43.48.13` cuts and both sides of every chunk boundary for all production chunk sizes `(2, 3, 4, 6)`, in project order (all 124 cuts on the 124-cut project); `--all-cuts` measures every included cut.
- **Tuned chunks, probe-selected NVDEC, software fallback** - `RENDER_CHUNK_CUTS = 6` is the maximum chunk size; single pass when cuts <= the tuning chunk size, otherwise sequential chunks. Per-tuning chunk cuts H/V and decode threads: NVENC+CUDA 6/4, threads 4; NVENC+software 4/3, threads 8; x264+CUDA 3/2, threads 4, output threads `min(12, logical CPUs)`; x264+software 2/2, threads 4, output threads `min(8, logical CPUs)`; NVENC has no output `-threads` flag. NVDEC is used only when the real probe succeeds (1-frame libx264 encode + NVDEC decode, 15 s timeout per step, cached per FFmpeg path); `BORNCUT_CUDA_DECODE=1|0` overrides, and fallback keeps GPU frames off. GPU cut inputs use `-hwaccel cuda -hwaccel_output_format cuda` and `hwdownload,format=nv12,`; scale/pad are skipped when source matches output; vertical crop is `crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920`. Chunks are PCM-in-MOV (video encoded once), then `ffconcat` mux with `-c:v copy` and a single AAC encode; Discord retries re-encode chunks and NVENC falls back to x264. Below-normal FFmpeg calls (`hidden_command_below_normal`) are analysis video/audio scans, media/song probes (`probe_media`/`probe_audio_duration`), render chunk/mux (`run_plan`) and output verification (metadata probe + full decode); normal-priority `hidden_command` calls are only the NVENC probe, CUDA decode probe, HUD RGB frame extraction and thumbnail/preview JPEG extraction. Historical reason for chunking: 124 simultaneous 1080p h264 decoders took ~6.4 GB RSS and failed OOM even at `-threads 2`.
- **Hardware default vs software memory/speed tradeoff** - default hardware (NVENC+NVDEC) meets working set < 1 GB (667.7–697.3 MB) and ≥ 2x realtime (final 3-run mean 2.168x short / 2.040x long; earlier optimized 2.390x / 2.423x) but misses ≤ 1 GB private/commit (1925.9–2189.3 MB) and reserves ~1.24–1.52 GB GPU delta; CUDA context/frame pools add ~1.1–1.4 GB private. `BORNCUT_CUDA_DECODE=0` keeps private near 1 GB (1029.9–1039.8 MB decimal, slightly over 1.000 GB) and GPU delta ~0.11 GB, but final loaded runs were 1.891x short / 1.843x long (below 2x; 2.26x long idle earlier). Benchmark `attempts_total` is the sum over outputs: dual-output YouTube+Vertical `attempts_total` 2 with `attempts_max` 1 is two outputs × 1 attempt each, not a retry; single-output is 1.
- **Preview is independent of rendering** - the shot editor preview uses the native montage engine when included clips exist, and Windows `MediaPlayer` on the source clip otherwise (the VFR clip `03.43.48.13` plays smoothly); FFmpeg stills are only the fallback when the player or audio device is unavailable. Montage playback on the timeline uses a cached 480x270 60 fps H.264/AAC proxy (per-shot segments, audio mixed through the render graph) on the same `Player` surface; edits invalidate it, and it is never final-quality output.
- **Timeline branch is unmerged; `dist/` and `main` are untouched** - current branch `timeline`; code/release commit `e13b847` (Fix: keep timeline zoom steady while trimming in Fit mode) plus docs commit(s), base `main` `b965498`. The timeline release candidate was reassembled into `dist-timeline/` (39 files, 212,636,114 bytes / 202.8 MiB; same relative file set as `dist/`, 36 identical and 3 differing files; ignored by `.gitignore`), not `dist/`; no MSI was built or run for the timeline branch. Exact hashes and sizes are in the Current state section and [[docs/build/build-and-release]].
- **Brand mark is the upright three-tier triangle** - never revert to a right-facing play triangle (`d4c1b40` was wrong; `474df29` corrected it). `BornCut.exe` RT_ICON 9 payloads match `assets/brand/borncut.ico`; `installer/assets/hero.bmp` is still placeholder installer art.
- **Timeline known limits** - end-to-end scenario results are in `test-output/timeline/RESULTS.md`; no physical mouse drag was performed in the final run (synthetic motion injection failed with `ERROR_INVALID_PARAMETER` 87; a temporary handler-level pointer bridge exercised drag paths and was removed before `e13b847`, not in release; buttons used UIA `InvokePattern`); high contrast and DPI 125/150% are untested; `scripts/verify_render_sync.py` models game audio only, so music-bearing renders can flag audio correlation windows while offsets stay 0.00 ms and video PSNR stays clean; beat markers are visual guides only (no automatic beat detection, beat-synced retiming or effects); rustfmt is clean on timeline-changed files only (pre-existing diff in `native/crates/gui/examples/playback_probe.rs`).
- **Valorant detection (`valorant@feed1`)** finds the player's own kills from the kill feed. Single kills and multi-kill fights enter the Knock view; their event times already use the 60 fps grid. Old unanalyzed Valorant files are eligible on open; existing manual shots stay. Apex banner refinement is only for Apex clips.
- **Timeline import in Premiere/VEGAS/Resolve is UNTESTED** - only DaVinci Resolve 20.3 is installed on the dev machine (never launched; no Resolve settings changed); the XML is verified structurally by `scripts/verify_timeline.py` and against the `pexpex.xml` reference. Resolve results use "Resolve 20.3 Free"; no faster-than-Resolve claims until measured (kit in `docs/integrations/resolve-benchmark-kit.md`).
- **The MSI is built on main only and never run** - `installer/build-msi.ps1` only builds `installer/out/BornCut-Setup.msi` from `dist\` (main's 70.5 MB MSI is built but never installed or executed); no MSI exists for the timeline branch.
- **Closing the window or cancelling stops FFmpeg** - `Drop for App` cancels and joins workers; `JobGuard` sets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so children also die if the process is killed.
- **No overwrites** - `free_output_path` picks `_2`, `_3`, ...; a picked song file is never replaced (`safe_media_stem` + existing video id reused).
- **Cache never fails analysis** - `DetectCache::store` ignores write errors; a mismatched/corrupt/raw-less entry (or an old round-2 `profile_version` entry) is a miss.
- **yt-dlp / QuickJS are never bundled** - downloaded on click from official GitHub releases with SHA-256 verification into `%LOCALAPPDATA%\BornCut\`; not in the repo or `dist\`.

---

## Definition of Done

- [ ] Change implemented with minimal scope
- [ ] Related docs updated when behavior changed ([[docs/reference/ui-strings]], [[docs/reference/constants]] if affected)
- [ ] `cargo clippy --workspace --all-targets --manifest-path native\Cargo.toml -- -D warnings` and `cargo test --workspace --manifest-path native\Cargo.toml` pass (281 tests at `e13b847`); format changed files (full-repo `cargo fmt --all -- --check` currently reports one pre-existing unrelated diff in `native/crates/gui/examples/playback_probe.rs`)
- [ ] Commit is scoped to one change set (never push in Draft 1)
- [ ] `decisions.md` updated for lasting design choices
- [ ] `AGENTS.md` and `CLAUDE.md` updated to match current project state

---

## Related

- [[docs/_index]] - documentation navigation
- [[README]] - user-facing intro
- [[decisions]] - design decisions log
- [[docs/third-party]] - licences
