# App Architecture

> Rust workspace: a shared core library, a WinUI 3 GUI (`windows-reactor`), and a console CLI.

---

## Overview

Every rule lives in `crates/core` (`borncut-core`): the project model, scanning and classification, game profiles (the Apex detector in `apex/`), the detection cache, rendering, timeline export, the timeline edit model (`timeline_edit.rs`), the native playback crate (`native/crates/playback`, `borncut-playback`), timeline media helpers and the bounded media cache (`timeline_media.rs`, `media_cache.rs`), YouTube music, tool download and process handling. The GUI (`crates/gui`, binary `BornCut.exe`) is a thin windows-reactor app with three tabs (Clips, Shots, Export) and two full-window screens; the Shots tab owns the shot list, compact preview and montage timeline card (`timeline.rs`, `preview.rs`, `player.rs`). The CLI (`crates/cli`, binary `BornCut-cli.exe`) exposes the same core commands. The WinUI 3 runtime is staged self-contained beside the executables by `windows-reactor-setup` and copied into `dist\` by `native\package.ps1` (the `timeline` branch release candidate is assembled separately in `dist-timeline\`).

## Context Snapshot

- Workspace members: `borncut-core` (lib + `fake-ffmpeg` / `fake-ytdlp` test binaries), `borncut-gui`, `borncut-cli`
- Pinned crates: `windows-reactor = "=0.101.0"`, `windows-pickers = "=0.101.0"`, `windows = "=0.101.0"`, `windows-sys = "=0.101.0"` (GUI), `windows-sys = "=0.101.0"` (core: job objects, WinHTTP, file system)
- GUI: single window, pages `Clips` / `Shots` / `Export` reached by footer Back/Next; export runs behind `Screen::Main` with a status line (`export_job.rs`). Shots tab: shot list + compact preview above a full-width 224 px montage timeline card (toolbar 32 px, overview 24 px, canvas 136 px; fixed 164 px track headers; ruler 28 px with 8 px range lane; video row 62 px; song row 32 px; scrollbar 6 px; one continuous playhead)
- Worker threads send `Message` values through `ComponentCompletion`; UI state changes only in `update` on the UI thread
- `Drop for App` cancels every worker, joins the export, thumbnail and timeline media threads (FFmpeg is killed by the job object and `.part` files are removed), stops the montage engine and drops the preview player (releasing cache file locks) and deletes the per-process temp folder
- Local data: `%LOCALAPPDATA%\BornCut\` → `autosave.borncut.json`, `cache\detect\*.json` (raw1 raw-detection entries), `cache\timeline\` (bounded LRU timeline cache: filmstrip tiles, waveforms; default 256 MiB, `BORNCUT_TIMELINE_CACHE_MB`), `music\*.mp3`, `yt-dlp.exe`, `qjs.exe`
- Apex detector: round 3 (`PROFILE_VERSION` `round3` / `apex@round3`, POC `poc-4` profile, raw cache `RAW_VERSION` `raw1`); analysis: hybrid NVDEC + software scan workers (1 CUDA + up to 2 software, max 3 active, CUDA→software per-file retry); renderer: audio PTS-gap compensation, probe-selected NVDEC + software fallback, per-tuning chunk sizes up to `RENDER_CHUNK_CUTS = 6` (single pass at or below the tuning size), below-normal probes/render/verify
- Timeline (`timeline` branch): `timeline_edit.rs` frame-exact layout/viewport/hit-testing and pure edit APIs (trim/split/reorder/duplicate/remove/remove-range/Start here/End here/song offset/beat markers); edits set `profile = None` so re-analysis keeps them, and the GUI Reset to detected range restores `detected_in`/`detected_out`. `ExportSettings.game_muted` / `music_muted` (default false) zero only `effective_game_level()` / `effective_music_level()` in render and playback; XML export still uses the stored `game_level`/`music_level`. `MusicRef.offset` trims the song in render, playback, XML and `scripts/verify_timeline.py`; `MusicRef.beat_markers` are editor guides only. Optional trace (`BORNCUT_TIMELINE_TRACE=<path>`): `app_view_ms`, `media_request`/`media_done` (the native engine does not trace playback yet)
- Brand (`assets/brand/`): upright three-tier triangle mark (apex up, broad base, two parallel transparent cuts sloping down to the right), strict-neutral silver/graphite palette, `BornCut` lockups, 9-size `borncut.ico` embedded by `gui/build.rs` (compact upright variant for 16–32 px), `borncut-preview.png`; documented in `assets/brand/README.md`

## When to Read This

- Changing the app structure, threading, caching, rendering or CLI
- Locating a function before editing it

Read with:

- `docs/features/clips-and-analysis.md` [[docs/features/clips-and-analysis]]
- `docs/features/review-and-trim.md` [[docs/features/review-and-trim]]
- `docs/features/export.md` [[docs/features/export]]
- `docs/integrations/ffmpeg.md` [[docs/integrations/ffmpeg]]
- `DESIGN.md` [[DESIGN]]
- For timeline details this file and `DESIGN.md` are authoritative over feature docs still catching up

## Code Structure

```text
native/
├── Cargo.toml                        # workspace version 0.1.0, members: core, gui, cli
├── package.ps1                       # cargo build --release + lean dist\
└── crates/
    ├── core/                         # borncut-core
    │   ├── src/lib.rs                # constants, Encoder, ffmpeg discovery/probe, NVENC probe, formats, CancelFlag, free_output_path, local_data_dir, frame extraction (CUDA probe lives in render.rs)
    │   ├── src/model.rs              # Project (schema 1), MediaFile, Shot, MediaEvent, GameId, ShotKind, ExportSettings (incl. game_muted/music_muted + effective_*_level), MusicRef (offset, beat_markers), autosave helpers
    │   ├── src/scan.rs               # expand_inputs, scan_into (probe + classify), ScanSummary
    │   ├── src/classify.rs           # filename + HUD RGB frame classification
    │   ├── src/profile.rs            # GameProfile trait (version, raw_version, derive_cached), NewShot/NewEvent/DetectOutput (raw payload), ValorantProfile, ApexProfile, TestProfile, detector_for
    │   ├── src/apex/                 # Apex round-3 detector (POC poc-4 profile; RAW_VERSION raw1)
    │   │   ├── mod.rs                # ApexProfile impl (id "apex", version "round3", raw_version "raw1"), raw scan + build_detection, event/shot mapping, progress
    │   │   ├── config.rs             # embedded profile.json (poc-4) + PGM templates
    │   │   ├── template.rs           # half-res template matching
    │   │   ├── detect.rs             # banner matching + HUD ammo/damage deltas on 4 fps gray frames, ASSIST classification, raw event grouping
    │   │   ├── audio.rs              # 8 kHz mono gunfire/ally audio analysis
    │   │   ├── scan.rs               # FFmpeg video/audio scan pipes (below-normal priority, optional NVDEC video decode with hwdownload,format=nv12,, cancel, progress, ScanDecode)
    │   │   └── rows.rs               # ISOLATED round-3 selection/merge/length logic: build_rows, finalize_rows, apply_max_duration, window_counts, find_engagement_index(_bounded)
    │   ├── src/cache.rs              # DetectCache: key (profile id/raw_version, path, size, mtime_ns) → JSON entry with raw payload; derive_cached on load
    │   ├── src/analyze.rs            # analyze_files (sequential), analyze_project (cache + hybrid worker plan, in-order apply), plan_scan_workers, supports_hw_decode dispatch, CUDA→software per-file retry, apply_detection re-analysis policy (manual/split edits with profile=None survive), legacy_proposed_enabled, default_analyze_jobs
    │   ├── src/render.rs             # plan (montage modes, tasks; mute effective levels; song offset), bitrate/Discord sizing, detect_cuda_decode probe (cached per FFmpeg path, BORNCUT_CUDA_DECODE override), RenderTuning matrix (decode threads, chunk cuts max 6, x264 output threads), shared ShotGraph (pre-roll, NVDEC prefix, scale skip, crop-first vertical exact=1), single pass ≤ tuning size + chunked render, audio PTS-gap comp, song-mix fade/limiter latency=1, below-normal run/verify, Discord retry (tuning recomputed), publish/copy media
    │   ├── src/timeline.rs           # FCP7 XML writer (song offset in-point, fade keyframes, markers), frame mapping, vfr_clips, copy-media size/space/copy, TimelineJob/Report
    │   ├── src/timeline_edit.rs      # Frame-exact TimelineLayout/TimelineView (fit/zoom around anchor), hit testing, pure edit APIs: trim_shot, split_shot, reorder_included_shot, duplicate_included_shot, remove_from_timeline, remove_timeline_range, trim_edge_at_frame (Start/End here), song_offset/set_song_offset, marker normalize/add/move/remove/slip/nearest; edited/split/duplicated shots get profile=None
    │   ├── src/timeline_media.rs     # Lazy filmstrip thumbnails (85x48 tiles) and waveform peaks (4 kHz mono, bin cap MAX_WAVE_BINS 8192), cache keys from media identity + range/params, FFmpeg below-normal with cancel
    │   ├── src/media_cache.rs        # MediaCache: bounded LRU disk cache (%LOCALAPPDATA%\BornCut\cache\timeline), atomic inserts, eviction to max_bytes, DEFAULT_MEDIA_CACHE_BYTES 256 MiB, BORNCUT_TIMELINE_CACHE_MB, media_identity/cache_key
    │   ├── src/music.rs              # URL validation, yt-dlp args + run + output parse, safe file name, music folder, local song probe
    │   ├── src/tools.rs              # GitHub release lookup, asset digest check, WinHTTP download, SHA-256, install yt-dlp.exe + qjs.exe
    │   ├── src/proc.rs               # hidden_command (CREATE_NO_WINDOW), hidden_command_below_normal (below-normal priority; analysis scans, media/song probes, render chunk/mux, verification metadata + full decode), JobGuard (kill-on-close job object), CancelWatcher
    │   └── tests/                    # runner.rs (integration), cases.jsonl, bin/fake_ffmpeg.rs, bin/fake_ytdlp.rs
    ├── gui/                          # borncut-gui -> BornCut.exe
    │   ├── build.rs                  # self-contained runtime, delay-load, rc.exe icon + version resource
    │   └── src/
    │       ├── main.rs               # App, Message, Screen, tabs/toolbar/footer, InfoBars, workers, autosave, settings, startup
    │       ├── clips.rs              # Clips tab: empty state, non-empty game cards, file rows, busy panel
    │       ├── shots.rs              # Shots tab: summary, shot rows (thumbnail, title, checkbox, 104 px details), layout of list/preview/timeline
    │       ├── preview.rs            # PreviewState: compact preview surface (swap-chain panel, fallback still, status overlay), source player sessions for shots outside the montage, frame counter, seekable clamp
    │       ├── timeline.rs           # TimelineState/TimelineMedia/TimelinePlayback/TimelineTrace + view: 224 px card render (toolbar, overview, headers, ruler, range lane, video/song rows, playhead), pointer editing (scrub, trim, reorder, song drag, range select, markers, knock ticks), context/overflow menus, mute/level headers, lazy media worker, `TimelinePlayback` (native engine: plan, sync, seek, play tick), Fit-mode trim zoom lock, shortcuts helpers, wheel hook, trace; 39 unit tests
    │       ├── export.rs             # Export tab: montage, outputs, song card, levels (incl. Mute game audio / Mute music), output folder, summary
    │       └── player.rs             # Windows MediaPlayer (WMF) in frame-server mode on a swap-chain panel (source clip or montage engine), FFmpeg still fallback
    │   └── examples/playback_probe.rs # Dev probe comparing direct MediaPlaybackList vs single proxy (pre-existing fmt diff; not part of the app)
    └── cli/                          # borncut-cli -> BornCut-cli.exe
        └── src/main.rs               # scan, analyze, render, export-timeline, get-yt-dlp, help
```

## Core modules

| Module | Responsibility |
| --- | --- |
| `model.rs` | `Project` JSON (`schema: 1`, `name`, `files`, `events`, `shots`, `group_enabled`, `music`, `export`, `next_id`), `Shot` (`id`, `source`, `start`, `end`, `detected_in`, `detected_out`, `kind`, `reason`, `score`, `enabled`, `detected_enabled: Option<bool>`, `manual`, `profile`, `is_detected_range`), `MediaEvent`, `ExportSettings` (`montage_mode`, `single_game`, `bitrate_mbps`, `youtube`, `vertical`, `discord`, `discord_mb`, `timeline`, `timeline_app`, `copy_media`, `game_level`, `music_level`, `game_muted: bool` default false, `music_muted: bool` default false, `out_dir`; `effective_game_level()` / `effective_music_level()` return 0 when muted), `MusicRef` (`path`, `title`, `duration`, `offset` song start second, `beat_markers: Vec<f64>` manual song-source-second markers, `source_url`; `effective_offset()` clamps to duration), helpers (`included_shots`, `group_counts`, `files_in_game`, `clamp_range`, `Project::load`, `Project::save`). Unknown schema versions are rejected; legacy projects without offset/markers/mute flags load defaults. |
| `scan.rs` / `classify.rs` | `expand_inputs`, `scan_into` (probe with `ffmpeg -i`, classify by filename then HUD frames), `is_video_path`. |
| `profile.rs` | `GameProfile { id, game, version, raw_version, derive_cached, has_detector, supports_hw_decode, detect, detect_with_decode }` (Apex returns true for `supports_hw_decode`; Valorant and Test return false), `NewShot`, `NewEvent`, `DetectOutput { events, shots, raw: Option<Box<RawDetection>> }`, `DetectError`, `ValorantProfile`, `ApexProfile` (`version` `round3`, `raw_version` `raw1`, `derive_cached` runs `apex::build_detection`), `TestProfile`, `detector_for`. |
| `apex/` | Round-3 detector (`poc-4` profile). `scan.rs` spawns FFmpeg through `proc::hidden_command_below_normal` inside `JobGuard`, watches `CancelWatcher`; its `ScanDecode::{Software, Cuda}` backend adds `-hwaccel cuda -hwaccel_output_format cuda -threads 4` before `-i` and prefixes the video filter with `hwdownload,format=nv12,` (byte-identical gray frames); `detect.rs`/`audio.rs`/`rows.rs` are pure processing. `scan_detection` builds the raw `RawDetection` (events, frame scores, gunfire, duration); `build_detection` re-derives shots/events from raw + current rules; selection/merge/length rules are confined to `rows.rs`. |
| `cache.rs` / `analyze.rs` | `DetectCache::{new, load, store}`: key path + size + mtime_ns + profile id + `raw_version`, entry holds `raw_version` and `output` (including `output.raw`); `load` requires identity match then `profile.derive_cached` (Apex rejects raw-less entries). `analyze_files` / `analyze_project` (hybrid worker plan via `plan_scan_workers(jobs, cuda)`: with NVDEC probed once per run and `jobs >= 2`, 1 CUDA worker + `min(jobs - 1, 2)` software workers, max 3 active, otherwise `jobs` software workers; a single stream stays software; a CUDA worker retries a failed file once in software; deterministic in-order apply, progress on caller thread, cancellation); `apply_detection` replaces unedited old-tag detector shots/events and keeps user edits (`is_replaceable_old_shot`, `legacy_proposed_enabled`, `detected_enabled`); shots edited by timeline operations carry `profile = None` and survive re-analysis under a new tag (`split_shots_without_profile_survive_reanalysis_under_a_new_tag`); `default_analyze_jobs()` (2 when at least 3 logical CPUs are available, otherwise 1). |
| `render.rs` | `planned_jobs`, `detect_cuda_decode(ffmpeg)` (real 1-frame libx264 + NVDEC probe with `hwdownload,format=nv12`, 15 s timeout per step, cached per FFmpeg path, `BORNCUT_CUDA_DECODE=1\|0` override), `RenderTuning::for_encoder` (decode mode, input `-threads` 4/8/4/4, chunk cuts — NVENC+NVDEC H 6 / V 4, NVENC+software H 4 / V 3, x264+NVDEC H 3 / V 2, x264+software H 2 / V 2 — and x264 output `-threads` `min(12, CPUs)` / `min(8, CPUs)`), `RENDER_CHUNK_CUTS = 6` maximum; `build_render_plan(job, output)` → `RenderPlan` single pass of at most the tuning's chunk size; shared `ShotGraph` (pre-roll, `-hwaccel cuda -hwaccel_output_format cuda` + `-threads` before `-ss`, `hwdownload,format=nv12,` prefix, scale/pad skip when dimensions match, crop-first vertical `exact=1`, audio chain `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0`); above the tuning size `chunk_ranges`/`build_chunk_plan` render sequential PCM-in-MOV chunks listed in an ffconcat file, `build_mux_plan` concat demuxer + `-c:v copy` + single AAC and audio mix; `shot_frame_range`; `planned_jobs` and `build_render_plan` read `effective_game_level()` / `effective_music_level()` (mute flags zero the volume in the same mix graph) and trim/fade the song from `MusicRef.offset`; `render_output` (below-normal FFmpeg run with progress/cancel, Discord retry loop NVENC → x264 recomputing the tuning for the retry encoder); `verify_output` (below-normal metadata probe + full decode); publish via temp name + hard link. |
| `timeline.rs` | `export_timeline` (writes XML, copies media with free-space check), `build_xmeml` (FCP7 XML; non-zero song offset moves the song clip `<in>/<out>` into the source and fades the remaining tail), `place_shots`, `sequence_frames`, `vfr_clips`, `media_copy_bytes`. `scripts/verify_timeline.py` recomputes the same offset in/out and fade keyframes. |
| `timeline_edit.rs` | Pure, UI-independent timeline model (29 unit tests): frame-exact `TimelineLayout` (included shots packed back to back at 60 fps, `TimelineClip` source/timeline frames, `shot_frame_range` mapping), `TimelineView` (fit, zoom around pointer anchor clamped to timeline, pan/scroll), `TimelineGeometry`/`hit_test` (ruler, video, song, trim handles), `snap_seconds`; edit APIs mutate the project directly and return whether anything changed (undo/redo snapshots are the caller's job): `trim_shot`, `trim_edge_at_frame` (Start/End here), `split_shot`, `reorder_included_shot`, `duplicate_included_shot`, `remove_from_timeline`, `remove_timeline_range` (trims/splits/disables clips in a frame range), `song_offset`/`set_song_offset`, `normalize_song_markers`, `add_song_marker`, `move_song_marker`, `remove_song_marker`, `slip_song_marker_to`, `song_marker_montage_time`, `nearest_song_marker`. Edited/split/duplicated shots get `profile = None`; detected ranges are kept/clamped so Reset to detected and re-analysis recoverability hold. |
| `timeline_media.rs` / `media_cache.rs` | Lazy timeline visuals from the bounded cache: `wave_key`/`thumb_key` derive keys from `media_identity` (canonical path, size, mtime) + range/params; `load_or_render_waveform` (4 kHz mono PCM, `peaks_from_pcm`, up to `MAX_WAVE_BINS = 8192`, version 1) and `load_or_render_thumbnail` (JPEG, q 5) decode below-normal with cancel and job object; `MediaCache` stores `<key>.<ext>` under `%LOCALAPPDATA%\BornCut\cache\timeline`, atomic temp+rename inserts, LRU eviction to `max_bytes`, default 256 MiB, `BORNCUT_TIMELINE_CACHE_MB` override, stale temp cleanup (8 tests for media helpers, 12 for the cache). |
| `music.rs` | `validate_youtube_url`, `ytdlp_song_args`, `fetch_song` (yt-dlp run, progress, metadata, move to music folder, reuse existing), `safe_media_stem`, `song_duration`, `find_ytdlp` / `find_qjs`. |
| `tools.rs` | `install_tools`: latest stable releases via GitHub API, asset selection, `sha256:` digest required, download with progress, verify size + SHA-256, atomic rename; version check `>= 0.12.0`. |
| `proc.rs` | `hidden_command` (`CREATE_NO_WINDOW`), `hidden_command_below_normal` (`CREATE_NO_WINDOW \| BELOW_NORMAL_PRIORITY_CLASS`; used by the Apex analysis video/audio scans, media/song probes (`probe_media`, `probe_audio_duration`), render chunk/mux `run_plan`, and output verification metadata probe + full decode; only the NVENC probe, CUDA decode probe, HUD RGB frame extraction (`extract_rgb_frame`) and thumbnail/preview JPEG extraction (`extract_frame`) stay `hidden_command`), `JobGuard` (job object with `KILL_ON_JOB_CLOSE`), `CancelWatcher` (polls a `CancelFlag` and terminates the child). |

## GUI

### State

```text
Screen::Main (pages: Clips | Shots | Export, footer Back/Next)
   │ Export (all validation passes)
   ▼
ExportJobs (export_job.rs)   Running -> Exported | Failed (-> Retry)   (worker: export_worker)
   │ ExportEvent::Finished / Cancelled
   ▼
status line at the bottom of every screen; Dismiss clears it
```

`App` fields: `ffmpeg` (found at start; missing shows the `FFmpeg is missing` InfoBar), `project`, `project_path`, `tab`, `screen`, `error`/`notice` InfoBars, `history: History<EditSnapshot>` (Undo/Redo, depth 100; `EditSnapshot` = shots + music + game/music levels + mute flags; `history_coalesce_key`/`history_coalesce_at` coalesce repeated same-control edits within 600 ms), `selected_shot`, thumbnail worker (`thumb_tx`, `thumb_worker`, `thumb_cancel`, `epoch`, `thumbs`, `thumb_queued`), scan/analyze jobs (`BusyProgress` + `CancelFlag` + join handle), preview/timeline state: `preview: PreviewState`, `timeline: TimelineState`, `playback: TimelinePlayback`, `media: TimelineMedia`, `cache: MediaCache`, `trace: Arc<TimelineTrace>`, `timeline_canvas`, `context_menu: Option<TimelineContextTarget>`, `client_size`, `wheel_hook_installed`, `shortcuts: RoutedCallback<KeyEventInfo>` (typing guard via `typing_inputs` / `typing_flag`), song fetch state and notices, tools job, export worker/cancel/results, `temp_dir` (`%TEMP%\borncut-gui-<pid>`).

### Threads and messages

| Worker | Started by | Sends | Cancellation |
| --- | --- | --- | --- |
| Scan (`scan_worker`) | `Add files` / `Add folder` / drop / startup inputs | `ScanProgress`, `ScanDone { project, summary }` | `CancelFlag` → `Scan stopped` |
| Analyze (`analyze_worker`) | Next on Clips | `AnalyzeProgress`, `AnalyzeDone { project, summary, notes }` | `CancelFlag` → summary `cancelled` |
| Thumbnails (`thumb_worker`, one thread) | Shots tab / project changes (`sync_thumbs`) | `ThumbReady { epoch, shot_id, path }` | channel closed on drop; stale epochs ignored |
| Preview player open | Selecting a shot / timeline scrub | `PreviewPlayerReady { shot_id, session, player, ... }` | session counter discards stale results |
| Preview fallback stills | seek/preview when WMF player is absent | `PreviewFrameReady { shot_id, generation, path }` | generation counter |
| Timeline media (`media_request` → `media_done`) | Visible timeline range / zoom / scroll / project change, debounced 100 ms | `TimelineMediaRefresh`, `TimelineMediaItem { key, path, kind, ... }` | generation counter; new requests cancel stale work; `CancelFlag` |
| Timeline preview windows | Play / Space, seek outside current window, or prefetch | `TimelinePlaybackWindow { generation, result }` | generation counter + `CancelFlag`; edits call `invalidate_timeline_playback` |
| Song fetch | `Fetch` | `SongProgress`, `SongDone` | `CancelFlag` |
| Tools download | `Get yt-dlp` / `Update yt-dlp` | `ToolsProgress`, `ToolsDone` | `CancelFlag` |
| Export (`export_worker`) | `Export` | `ExportEvent::{Started, Progress, RenderDone, RenderFailed, TimelineDone, TimelineFailed, Cancelled, Finished}` | `CancelFlag` → kills FFmpeg, removes partials, reports `Cancelled` |

- `analyze_worker` runs `analyze_project` with `DetectCache::default()` and `default_analyze_jobs()` requested workers (2 when at least 3 logical CPUs are available, otherwise 1); with NVDEC available the hybrid plan runs 2 active workers at the default (`--jobs 2`: 1 CUDA + 1 software) and up to 3 active (1 CUDA + 2 software) at `--jobs 3+`, with a CUDA→software per-file retry; it forwards progress as `Message::AnalyzeProgress`, and the completion notice mentions cache hits (`{n} files from cache.`).
- `export_worker` builds the render plan and timeline jobs, probes the encoder once (`Encoder::Auto`), then runs render jobs one after another and copies media for timelines when requested; each render resolves `detect_cuda_decode` (cached per FFmpeg path) and derives its tuning for the encoder (recomputed on an NVENC→x264 Discord retry). Each task sends `Started`, progress updates and a result; the final `Finished` carries the collected results and failures.
- Thumbnails are extracted as JPEG frames (`scale=320:180`, q 4) at the middle of the shot's detected range into `temp_dir\thumbs\<shot id>.jpg`; missing or unreadable sources are skipped without an error.
- Preview: `PreviewState` owns the compact swap-chain surface. Selecting a shot or scrubbing the timeline previews the source clip at that time through `player::Player` (Windows `MediaPlayer` in frame-server mode copying frames into a D3D11 swap-chain panel); when the player cannot open the file or there is no audio device, debounced FFmpeg stills are drawn. While included clips exist, the montage engine owns the preview panel; source `Player`s are used only for shots outside the montage.
- Timeline card (`timeline.rs`): renders toolbar (Split, Remove, Undo, Redo, Remove range, time, Snap toggle, zoom out/in, Fit, More), overview strip with view window/drag, fixed 164 px headers with mute buttons + level sliders + Add song, ruler with range lane, video row (clips, filmstrip tiles, waveforms, trim handles, knock ticks, selection) and song row (waveform, song block, beat markers), scrollbar, and one continuous playhead across rows. Pointer handling covers scrub, trim, reorder, song offset drag, beat-marker add/move/delete and range-lane selection; all edits go through `History<EditSnapshot>` (coalesced for repeated slider/mute changes, one undo step per gesture). Filmstrips (85x48 tiles) and waveforms are requested only for the visible range and loaded by the media worker. Trace (`BORNCUT_TIMELINE_TRACE`) logs `app_view_ms`, media (`media_request`/`media_done`) and playback events.
- Playback: `TimelinePlayback` builds a `borncut_playback` plan from the project (included clips in montage order, song offset and fade, effective levels) and drives the native engine (`native/crates/playback`): original clips are decoded on the GPU, pictures are blitted to the preview swap chain, and audio is mixed and played through WASAPI, which is the clock. No preview file is encoded; edits re-plan the engine without a rebuild. Exports still render from the original clips.
- Keyboard (`main.rs::shortcut_message`, ignored while `typing_flag` is set): Ctrl+Z/Ctrl+Shift+Z/Ctrl+Y undo/redo; Space play/pause; Left/Right step one frame; Up/Down previous/next cut; S split; Delete remove (selected beat marker first, else selected clip); Q/W Start here/End here; Esc cancel gesture / clear selected marker. Space/S/Delete/Q/W/Esc ignore key repeats.

### Startup, settings, autosave

- `BornCut.exe [project] [files or folders...]`: a `.json` first argument opens that project; other arguments are added as inputs (a scan starts). With no arguments the last autosave (`%LOCALAPPDATA%\BornCut\autosave.borncut.json`) is restored if present.
- `%APPDATA%\BornCut\settings.json` remembers the last output folder and last export preferences (`output_dir`, `export`) plus the last picker folder (`last_dir`), written through `update_settings_at` so one setting never erases another. GUI only; the CLI uses the project's `out_dir`.
- Edits mark the project dirty; a 600 ms one-shot timer writes the autosave (`AUTOSAVE_DELAY`). `Save` writes the library's saved version (`projects/<id>.saved.json`, atomic temp + rename); `Ctrl+Z` / `Ctrl+Y` (also `Ctrl+Shift+Z`) undo/redo; `Ctrl+O` / `Ctrl+S` / `Ctrl+N` work from the toolbar accelerators where the framework delivers them.
- Window close: `Drop for App` cancels all background work, joins the export, thumbnail and timeline media workers, stops the montage engine and drops the preview player and removes `temp_dir`. Child FFmpeg processes are also killed by the job object when the process exits.

### Preview, timeline card and playback (`timeline.rs`, `preview.rs`, `player.rs`)

The Shots tab puts the shot list and compact preview on the top row with a full-width montage timeline card underneath (minimum window 920x620). The card is 224 px tall: 8 px padding top and bottom, 32 px toolbar, 8 px gap, 24 px overview, 8 px gap, 136 px canvas. The canvas has a fixed 164 px track-header column and a time area; from top to bottom it holds the 28 px ruler (with an 8 px range lane at its bottom), the 62 px video row at y 28, the 32 px song row at y 94 and the 6 px scrollbar at y 130. One playhead time is shared across ruler, rows and overview.

`TimelineState` owns the view (`TimelineView` from `timeline_edit.rs`: `view_start`, `px_per_sec`, fit, zoom around a pointer anchor, scroll; zoom limits are fit to `MAX_ZOOM = 600` px/s, except short timelines that are pinned to fit), playhead, snap toggle, selection, hover, range, drag state, optional `zoom_lock` and menu state. `TimelineDrag::{Scrub, Trim, ClipPress, Reorder, Song, SongMarker, Range, Scrollbar, OverviewWindow}` drives pointer gestures. A trim started while Fit mode is active records the press-time zoom in `zoom_lock` (`refit_on_release` on the `Trim` drag); `view_for` freezes `px_per_sec` and `view_start` for the drag, and release, cancel or project swaps call `clear_zoom_lock()` to return to Fit. This prevents the Fit zoom from rescaling on every pointer move while an edge changes the total duration (`e13b847`, covered by `zoom_lock_freezes_fit_zoom_during_trim_and_refits_after`). A gesture uses one pointer button (press-drag-release); `Esc` cancels an active gesture by restoring the pre-gesture `EditSnapshot`, playhead, range and view; with no gesture active it clears the selected beat marker. Trim and range snapping use `SNAP_PX = 8` against cut boundaries and the playhead when Snap is on; a dragged beat marker snaps to the nearest knock tick instead. Undo entries are one per completed gesture; repeated level and mute slider changes coalesce within 600 ms.

- **Trim**: drag a clip edge (`HANDLE_PX = 6`) to move one boundary; downstream clips ripple. A clip cannot go below `MIN_SHOT_FRAMES = 6` frames (0.10 s). A trim started in Fit mode holds the press-time Fit zoom steady until release, then refits to the new total length. `Start here` / `End here` (`Q` / `W`, or the menus) trim to the playhead or context point when it lies strictly inside a clip. `Reset to detected range` restores the stored detected bounds.
- **Reorder, duplicate, remove**: drag a clip body past `REORDER_THRESHOLD_PX = 4` to reorder included shots (excluded shots keep their list slots). `Duplicate clip` inserts an adjacent copy; `Remove` / `Delete` excludes a shot from the timeline while keeping it in the shot list.
- **Range lane**: drag in the ruler's bottom 8 px lane (`RANGE_DRAG_THRESHOLD_PX = 2`) to select a frame range. Toolbar `Remove range` deletes it; More/context menus hold `Clear range`. `remove_timeline_range` trims clips at the range ends, splits a clip when the range lies strictly inside it, and disables fully covered clips.
- **Song offset and beat markers**: drag the song block past `SONG_DRAG_THRESHOLD_PX = 3` to change `MusicRef.offset` (clamped 0 to song duration). Double-click the song row (400 ms / 6 px window), or use `Add beat marker` at the pointer/playhead, to add a manual beat marker in song source seconds. Drag a marker to slip the song so the marker follows the pointer (snapped to the nearest knock tick within 8 px); Delete removes a selected marker before considering clips; menus have `Remove beat marker`. Markers live in `MusicRef.beat_markers`, are normalized/deduped at 1/240 s and are guides only: render, playback audio and XML export do not read them.
- **Knock ticks**: `knock_markers(project)` maps `EventKind::KnockedDown` events of included shots onto the timeline. Amber ticks are drawn on the video row and hidden within `KNOCK_EDGE_INSET_PX = 6` px of a clip's visible edges.
- **Track headers**: Video and Song headers carry mute toggles (`Mute game audio` / `Mute music`) and 0-100% level sliders bound to `ExportSettings`; muting keeps the stored level and zeroes `effective_game_level()` / `effective_music_level()`. `Add song` opens the song picker when no song is set.
- **Zoom and scroll**: a window-procedure subclass forwards `WM_MOUSEWHEEL` while the pointer hovers the timeline. The wheel scrolls horizontally (`WHEEL_SCROLL_PX = 80` per notch); Ctrl+wheel or Alt+wheel zooms 1.25x per notch around the pointer time (overview, ruler and tracks; the view centre over the toolbar); `Message::TimelineZone` tracks which part of the card the pointer is in. Toolbar zoom out/in and Fit set the view; the overview window and scrollbar drag.
- **Timeline preview**: `ensure_preview_window` looks up the clip at the requested montage frame and prepares at most two seconds, using the bounded timeline disk cache. Each window carries mixed audio with the correct song position and global fade. The player queues up to three subsequent windows and releases played ones. Edits cancel the worker and invalidate the player. The export path does not use preview media.

Trace (`BORNCUT_TIMELINE_TRACE=<path>`) logs `app_view_ms`, pointer/hover events, `trim_move`, `media_request`/`media_done`, window build/open/cache hits (`preview_window`), request-to-first-frame (`first_frame_ms`), `preview_frame_gap`, `preview_buffer_wait`, `play_start`, `play_end`, `pause`, `invalidate`, and `seek_request`.

Keyboard (`main.rs::shortcut_message`, `None` while `typing_flag` is set): Ctrl+Z undo, Ctrl+Shift+Z / Ctrl+Y redo, Space play/pause, Left/Right step one frame, Up/Down previous/next cut, S split at playhead, Delete remove (selected beat marker first, else selected clip), Q/W Start here/End here, Esc cancel gesture or clear selected marker. Space/S/Delete/Q/W/Esc ignore key repeats (`status.was_down`); frame and cut steps allow repeats.

### Export tab (`export.rs`)

Binds the project's `ExportSettings` directly. Left column order: Montage, Outputs, Song (choose file, YouTube link + Fetch, fetch progress/cancel, Remove, Missing; with a song it shows only the title — fallback `Song` — and duration, no path), Levels (game level + `Mute game audio`, music level + `Mute music`; the sliders keep their stored level while muted and render and playback use `effective_*_level()` = 0), Output folder; a Summary card on the right lists the planned tasks (`build_montages`, `planned_jobs`) plus the missing-source count. `Export` validates (FFmpeg present, at least one output, included shots, no missing sources, song file present) and starts `export_worker`.

Clips tab (`clips.rs`) renders only game groups that have files; counts use `count_label` (`1 file`, `2 files`, `1 shot`, `2 shots`, `1 missing`, `2 missing`); the group `ToggleSwitch` has minimum width 0. Shot rows (`shots.rs`) are 96x54 thumbnail | title | compact include checkbox (minimum width 0) | fixed 104 px right block (game, `format_clock_precise(duration)`, red `Missing`). The old windowed trim bar (`trim.rs`) was removed in `116a67b` when the timeline card replaced it.

## CLI

`BornCut-cli.exe <command> [options]`:

| Command | Notes |
| --- | --- |
| `scan <files or folders...> --project <file>` | Loads the project if it exists, scans into it, saves. |
| `analyze <project> [--profile auto\|test] [--jobs <n>]` | `auto` runs the game's profile for every game with a detector; `test` uses `TestProfile` on all files. Uses `DetectCache::default()`. `--jobs` defaults to `default_analyze_jobs()` (2 on at least 3 logical CPUs, otherwise 1); `1` forces the sequential software path. With NVDEC available and `jobs >= 2`, `plan_scan_workers` runs 1 CUDA worker + `min(jobs - 1, 2)` software workers (max 3 active; `--jobs 3+` caps at 3 active), a single stream stays software, and a CUDA worker failure retries that file once in software. Prints `N from cache`. |
| `render <project> [--out <dir>] [--mode all\|one-game\|per-game] [--game <key>] [--youtube] [--vertical] [--discord <MB>] [--timeline <app>] [--bitrate <Mbps>] [--music <file\|URL>] [--copy-media] [--encoder auto\|nvenc\|x264]` | Flags override project settings for this run (and `--music` is stored on the project). Honors saved `game_muted` / `music_muted` (effective levels) and song `offset`; probes encoder once, renders each task, copies media, prints outputs and verification. |
| `export-timeline <project> --app premiere\|vegas\|resolve [--out <dir>] [--mode ...] [--game ...] [--copy-media]` | Writes FCP7 XML per montage (and copies media when asked); honors the saved song `offset` in the song clip in/out and fade keyframes; beat markers are not exported. |
| `get-yt-dlp` | Downloads/updates `yt-dlp.exe` + `qjs.exe` into `%LOCALAPPDATA%\BornCut\`. |

Exit codes: 0 success, 1 one or more items failed (or a runtime error), 2 usage error. `help` / `--help` prints usage; `--version` prints the version.

## Key Files

| File | Role |
| --- | --- |
| `native/crates/core/src/render.rs` | Render plan, time-based frame-exact chain with audio PTS-gap compensation, NVDEC probe and tuning matrix (decode threads, per-tuning chunks up to 6, x264 output threads), shared ShotGraph (NVDEC prefix, scale skip, crop-first vertical `exact=1`), chunked pipeline, below-normal run/verify (metadata probe + full decode), Discord retry (NVENC→x264 tuning recomputed), publish |
| `native/crates/core/src/timeline.rs` | FCP7 XML (markers, song offset in/out, fade keyframes), copy media |
| `native/crates/core/src/timeline_edit.rs` | Frame-exact layout/viewport/hit-testing, trim/split/reorder/duplicate/remove/range/Start-End/offset/beat-marker edit APIs (`profile = None` on edited shots) |
| `native/crates/core/src/timeline_media.rs`, `media_cache.rs` | Lazy filmstrip/waveform helpers, bounded LRU media cache. The 480x270 proxy encoder (`timeline_proxy.rs`) was removed in `30ee230`. |
| `native/crates/playback/` (`borncut-playback`) | Native montage playback: per-clip D3D11 decoders (Media Foundation), queued NV12 pictures, WASAPI mixer as the clock, GPU blit to a composition swap chain (`plan.rs`, `video.rs`, `audio.rs`, `surface.rs`, `lib.rs`); `examples/probe.rs` measurement harness |
| `native/crates/core/src/apex/rows.rs` | Round-3 selection/merge/length rules (isolated) |
| `native/crates/core/src/analyze.rs`, `cache.rs` | Raw detection cache, hybrid NVDEC+software parallel analysis (`plan_scan_workers`, max 3 active, CUDA→software retry), re-analysis policy (`detected_enabled`) |
| `scripts/verify_render_sync.py` | Real montage A/V sync offsets and video time-mapping verification (dev script); default cuts cover both sides of every chunk boundary for production chunk sizes `(2, 3, 4, 6)`, `--all-cuts` for all; `scripts/test_verify_render_sync.py` 22 tests |
| `scripts/benchmark_render.py`, `scripts/benchmark_process.ps1` | Fixed BornCut render benchmark (CLI + FFmpeg tree) and single-process sampler for the Resolve comparison kit |
| `native/crates/gui/src/main.rs` | App shell, state, workers, shortcuts + typing guard, notices, autosave |
| `native/crates/gui/src/timeline.rs`, `preview.rs`, `player.rs` | Timeline card render + pointer/context/overflow interactions, media and playback workers, trace; compact preview and WMF player |
| `assets/brand/` | Brand kit: upright three-tier icon SVG/PNG, dark/light lockups, `borncut.ico` (9 sizes), `borncut-preview.png`, README |
| `scripts/verify_timeline.py` | Structural FCP7 XML verification against the project (clips, frames, markers, song offset in/out, fade keyframes) |
| `native/crates/cli/src/main.rs` | CLI commands |
| `native/package.ps1`, `installer/build-msi.ps1` | Packaging and MSI |

---

Related: [[docs/features/clips-and-analysis]] | [[docs/features/review-and-trim]] | [[docs/features/export]] | [[docs/integrations/ffmpeg]] | [[DESIGN]]
