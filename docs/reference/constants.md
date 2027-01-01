# Constants Reference

> Tunable values and where they live. Source of truth is the code; this table mirrors it.

---

## Output and encoding (`core/src/lib.rs`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `FPS_NUM` / `FPS_DEN` | `60` / `1` | Output frame rate (also the timeline timebase) |
| `OUTPUT_WIDTH` × `OUTPUT_HEIGHT` | `1920 × 1080` | YouTube and Discord frame |
| `VERTICAL_WIDTH` × `VERTICAL_HEIGHT` | `1080 × 1920` | Vertical frame (centre crop) |
| `DEFAULT_BITRATE_MBPS` | `12.0` | Default video bitrate |
| `MIN_BITRATE_MBPS` / `MAX_BITRATE_MBPS` | `5.0` / `50.0` | Allowed video bitrate range |
| `AUDIO_BITRATE_KBPS` | `192` | YouTube / Vertical audio |
| `DISCORD_AUDIO_BITRATE_KBPS` | `128` | Discord audio |
| `DEFAULT_BITRATE_MBPS` output scale | `1 Mbps = 1000 kbps` | Passed to `-b:v` as `<kbps>k`; `maxrate = 1.5 ×`, `bufsize = 2 ×` |
| `SONG_FADE_SECONDS` | `2.0` | End fade of the song (half the montage if the montage is shorter than 4 s) |
| `PRE_ROLL_FRAMES` (render) | `60` | Up to 1 s decoded before each cut so the 60 fps grid starts before the cut and a start inside a VFR gap holds the previous frame |
| `RENDER_CHUNK_CUTS` (render) | `6` | Maximum cuts per FFmpeg invocation (NVENC + NVDEC horizontal tuning). Each encoder/decode tuning has its own chunk size (also its single-pass threshold): NVENC+NVDEC H 6 / V 4, NVENC+software H 4 / V 3, x264+NVDEC H 3 / V 2, x264+software H 2 / V 2. Montages larger than the tuning size render sequentially in chunks of at most that size, then a concat mux copies video (`-c:v copy`) and does one AAC encode/mix |
| Decode selection (render, analysis) | `detect_cuda_decode(ffmpeg)` | Real NVDEC probe: tiny 1-frame libx264 encode, then NVDEC decode with `-hwaccel cuda -hwaccel_output_format cuda -threads 4` and `hwdownload,format=nv12` to null; `CUDA_PROBE_TIMEOUT` 15 s per step; cached per FFmpeg path. Probe success → NVDEC + GPU frames downloaded by filter prefix `hwdownload,format=nv12,`; failure → bounded software decode. `BORNCUT_CUDA_DECODE=1\|0` overrides (1 forces NVDEC, 0 forces software; bypasses probe/cache) |
| Input decode `-threads` (render) | NVENC+NVDEC `4`, NVENC+software `8`, x264+NVDEC `4`, x264+software `4` | `-threads <n>` on every cut input before `-ss`/`-i` (single pass and chunks); silent `lavfi` and music inputs keep default threading |
| x264 output `-threads` (render) | NVDEC `min(12, logical CPUs)`, software `min(8, logical CPUs)` | `-threads <n>` after the x264 flags; NVENC has no output thread cap |
| Normalisation (render) | skip if source matches output | Scale/pad or crop/scale skipped when source dimensions equal the output dimensions. Horizontal: `scale=W:H:force_original_aspect_ratio=decrease,pad=W:H:(ow-iw)/2:(oh-ih)/2:color=black`. Vertical (crop-first): `crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920` (`exact=1` avoids even-pixel crop rounding) |
| Audio gap compensation (render) | `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0` | Source audio packet PTS gaps ≥ 15 ms become silence at the same timeline position; `max_soft_comp=0` and `first_pts=0` anchor/stabilize; music uses `async=0` |
| Render/verify priority | `hidden_command_below_normal` | `CREATE_NO_WINDOW \| BELOW_NORMAL_PRIORITY_CLASS` for render chunk/mux invocations (`run_plan`), output verification (metadata probe + full decode), and media/song probes (`probe_media`, `probe_audio_duration`); only the NVENC probe, CUDA decode probe, HUD RGB frame extraction (`extract_rgb_frame`) and thumbnail/preview JPEG extraction (`extract_frame`) use normal-priority `hidden_command` |
| `VIDEO_EXTENSIONS` | 15 | `mp4 mkv avi mov webm m4v wmv flv ts mts m2ts mpg mpeg 3gp ogv` |
| `AUDIO_EXTENSIONS` | 10 | `mp3 m4a aac wav flac ogg opus wma m4b aiff` |
| `MAX_TAIL_BYTES` | `8 KiB` | FFmpeg stderr tail kept for `Details` |

Encoders (`render.rs`): NVENC `-preset p1 -rc vbr -tune hq -multipass fullres -profile:v high`; x264
`-preset faster -profile:v high` plus the tuning's bounded output `-threads`; both `-b:v`, `-maxrate 1.5x`, `-bufsize 2x`; `-pix_fmt yuv420p -r 60
-fps_mode cfr`; audio AAC `-ar 48000 -ac 2`; `-movflags +faststart`. Cut inputs add `-hwaccel cuda -hwaccel_output_format cuda` before `-threads`/`-ss`/`-i` and the `hwdownload,format=nv12,` filter prefix when NVDEC is selected; otherwise they use bounded software decode. NVENC probe: one 256x144 frame through `h264_nvenc` with a 15 s timeout; a Discord retry from NVENC to x264 recomputes the x264 tuning (chunk size, decode threads, output thread cap).

## Discord target (`core/src/lib.rs`, `render.rs`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `DISCORD_DEFAULT_TARGET_MB` | `19.0` | Default target size |
| `DISCORD_MIN_TARGET_MB` / `DISCORD_MAX_TARGET_MB` | `2.0` / `2000.0` | Allowed range |
| `DISCORD_HEADROOM_MB` | `1.5` | Fixed headroom below the target |
| `DISCORD_HEADROOM_FRACTION` | `0.08` | Headroom is `min(1.5 MB, 8% of target)` |
| `MIN_VIDEO_BITRATE_KBPS` | `64.0` | Below this the job is rejected as too long |
| `MAX_DISCORD_ATTEMPTS` | `4` | Re-encode attempts |
| `RETRY_MARGIN` | `0.95` | Bitrate multiplier after an oversize attempt |
| Byte cap | `floor(target_mb × 1_000_000)` | Hard limit checked against the output size |
| MB unit | `1 MB = 1,000,000 bytes` | Used by `format_bytes` too |

Bitrate target: `(target_mb − headroom) × 8 × 1024 / duration − audio_kbps` (kbps), with headroom
`min(1.5, target_mb × 0.08)`. At 19 MB the budget is 17.5 MB. After an over-cap result the next attempt
uses `target × 0.95` and switches NVENC to x264 first.

## Project model (`core/src/model.rs`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `PROJECT_SCHEMA` | `1` | Project file `schema` field; other values are rejected (unchanged by `detected_enabled`) |
| `MIN_SHOT_SECONDS` | `0.10` | Shortest exportable shot; detected results are clamped up to it (POC 0.05 s rows become 0.10 s) |
| `DEFAULT_MANUAL_SHOT_SECONDS` | `3.0` | Length of the `Add shot` manual shot (clamped to the source) |
| `Shot.detected_enabled` | `Option<bool>` | Serde `default`, skipped when `None`; stores the detector's proposed `enabled` state for detected shots (manual/legacy shots: `None`) |
| `MusicRef.offset` | `0.0` (serde default) | Start position in the song in seconds; `effective_offset()` clamps to `0..=max(0, duration)` and maps non-finite to `0` |
| `MusicRef.beat_markers` | `[]` (serde default) | Manual song beat markers in song source seconds; normalized to finite values clamped `0..=duration`, sorted ascending, duplicates within `1/240 s` dropped |
| `ExportSettings` defaults | montage `all`, single game `apex`, bitrate `12.0` Mbps, YouTube `true`, Vertical `true`, Discord `false`, Discord target `19.0` MB, Editor timeline `false`, timeline app `Premiere`, copy media `false`, game level `100`, music level `80`, game/music muted `false`, output folder `None` | `ExportSettings::default()`; the same values are the serde defaults for older project files (YouTube/Vertical default true, new mute flags default false) |
| Effective audio levels | `0` when muted, else stored level | `ExportSettings::effective_game_level()` / `effective_music_level()`: `game_muted` / `music_muted` force 0 in single-pass render, chunked mux, and timeline preview; `render.rs` clamps levels to `min(level, 200) / 100`; FCP7 XML uses the stored `game_level` / `music_level` directly (`/ 100`) and ignores the mute flags |

## Classification (`core/src/classify.rs`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `HUD_WIDTH` × `HUD_HEIGHT` | `640 × 360` | RGB frame size for HUD checks |
| `HUD_SAMPLE_FRACTIONS` | `0.30, 0.50, 0.70` | Sample times as fractions of the clip |

## Apex detector round 3 (`core/src/apex/`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `PROFILE_VERSION` | `"round3"` | Row/selection-rule version → analyzed tag `apex@round3` (`ApexProfile::version`) |
| `RAW_VERSION` | `"raw1"` | Raw-scan identity (`ApexProfile::raw_version()`, cache key, cache JSON `raw_version`, `RawDetection.version`) |
| `profile.json` | POC `poc-4` | Embedded profile is the POC `poc-4` profile exactly |
| `HALF_W` × `HALF_H` | `960 × 540` | Gray frames at 4 fps for template matching (`sample_fps` 4.0) |
| Audio scan | 8000 Hz mono s16le | Gunfire/allies classification (`audio_diff_db` -27.0, 20 ms RMS hops → `gunfire: Vec<u16>`) |
| `kd_threshold` / `elim_threshold` / `assist_threshold` / `assist_kd_gate` | `0.70` / `0.72` / `0.62` / `0.35` | Template score thresholds |
| `ammo_threshold` / `damage_threshold` | `230` / `235` | HUD mask thresholds (event deltas `ammo_event_delta` 45, `damage_event_delta` 500) |
| `merge_gap_sec` / `fight_gap_sec` | `0.55` / `5.25` | Duplicate/banner merge gap and maximum gap between knocks in one fight |
| `duplicate_gap_sec` / `duplicate_x_tol` | `2.5` / `2` px | Duplicate-banner dedupe |
| `continuity_quiet_sec` / `activity_gap_sec` | `1.5` / `2.0` | Quiet-gap merge split threshold / activity chain gap for the engagement start |
| `fight_lookback_sec` / `pre_margin_sec` | `7.5` / `1.4` | Adaptive engagement lookback bound (also bounded by the previous own cut) / pre-roll margin subtracted from the engagement start |
| `pre_iso_sec` / `post_iso_sec` | `1.55` / `0.05` | Isolated single-knock and assist window |
| `post_multi_sec` | `0.7` | End after the last knock's onset of a multi-knock engagement |
| `min_shot_sec` | `0.8` | Minimum row length inside the detector (48 frames; `extend_to_min_length`, otherwise `too_short`) |
| `elim_collapse_sec` / `elim_validate_window_sec` | `6.5` / `2.5` | Elimination attachment window / standalone elimination validation window |
| `gunfire_events_min` | `2` | Gunfire events needed to validate a standalone elimination (with ammo ≥ 1) |
| Templates | `knocked_down_half.pgm`, `eliminated_half.pgm`, `assist_prefix_half.pgm` | Half-res templates from the round-3 `poc-4` profile |
| Shot kinds | `knocked_down`, `fight`, `assist`, `eliminated`, `manual` | `assist` is disabled by default; unsupported elimination is disabled too |
| Row mapping | knock count ≥ 2 → Fight (`Fight (N knocks)`, `+ elimination`), 1 → Knocked down, assist → Assist, validated elimination → Eliminated, unsupported → Eliminated (unsupported, off) | Lives in `apex/rows.rs` |
| Raw cache payload | `RawDetection { version, duration, events, samples, gunfire }` | Stored in `DetectOutput.raw` (cache only, never in projects) |

## Scan, classify and detection cache (`core/src/scan.rs`, `classify.rs`, `cache.rs`, `analyze.rs`)

| Value | Meaning |
| --- | --- |
| Cache folder | `<local data>\cache\detect` (`%LOCALAPPDATA%\BornCut\cache\detect`) |
| Cache key | absolute path + file size + mtime_ns (100 ns ticks) + profile id + `raw_version` (`raw1` for Apex) |
| Cache file | `<profile_id>-<first 32 hex of sha256(key)>.json`; entry fields `path, size, mtime_ns, profile_id, raw_version, output`; top-level `raw_version: "raw1"` and `output.raw`; mismatches, raw-less or old round-2 entries (`profile_version`, no raw payload) are misses |
| Cache hit | `profile.derive_cached(output)`: Apex runs `apex::build_detection(&raw)` to rebuild shots/events under the current `rows.rs` rules without rescanning |
| Parallel jobs | `default_analyze_jobs()`: `2` when at least 3 logical CPUs are available, otherwise `1`; used by CLI `analyze` without `--jobs` and GUI `analyze_worker`; explicit `--jobs <n>` overrides (`1` forces sequential); never more workers than pending files |
| Hybrid scan worker plan | `plan_scan_workers(jobs, cuda)` (`analyze.rs`): for profiles with `supports_hw_decode()` (Apex true; Valorant/Test false), NVDEC is probed once per analyze run (cached per FFmpeg path); if the probe succeeds and `jobs >= 2`: 1 CUDA worker + `min(jobs - 1, 2)` software workers (**max 3 active workers**); otherwise `jobs` software workers. A single stream (`jobs == 1`) stays software. A CUDA worker failure retries that file once in software (not when cancelled) |
| Analysis FFmpeg priority | `hidden_command_below_normal` = `CREATE_NO_WINDOW \| BELOW_NORMAL_PRIORITY_CLASS` for both Apex scan spawns (video + audio); the NVDEC video scan adds `-hwaccel cuda -hwaccel_output_format cuda -threads 4` before `-i` and prefixes the filter with `hwdownload,format=nv12,` |

## Music, tools (`core/src/music.rs`, `tools.rs`)

| Constant | Value | Meaning |
| --- | --- | --- |
| `MAX_SONG_SECONDS` | `1200.0` | Longest accepted YouTube video |
| `MAX_SONG_BYTES` | `300 × 1024 × 1024` | yt-dlp `--max-filesize 300M` |
| `YOUTUBE_HOSTS` | `youtube.com`, `www.youtube.com`, `m.youtube.com`, `music.youtube.com`, `youtu.be` | Accepted hosts (https only) |
| `YTDLP_REPO` / `QUICKJS_REPO` | `yt-dlp/yt-dlp` / `quickjs-ng/quickjs` | GitHub release sources |
| `YTDLP_ASSET` / `QUICKJS_ASSET` | `yt-dlp.exe` / `qjs-windows-x86_64.exe` | Asset names |
| `LOCAL_YTDLP_NAME` / `LOCAL_QUICKJS_NAME` | `yt-dlp.exe` / `qjs.exe` | Saved names in `%LOCALAPPDATA%\BornCut` |
| `MIN_QUICKJS_VERSION` | `0.12.0` | Rejected below this |

## Timeline editor (`core/src/timeline_edit.rs`, `gui/src/timeline.rs`)

Core editing (`core/src/timeline_edit.rs`):

| Constant | Value | Meaning |
| --- | --- | --- |
| `FRAME_SECONDS` | `1 / 60` s | Frame grid for layout, splits, `Start here`/`End here`, ranges, trims |
| `MIN_SHOT_FRAMES` | `6` frames | Minimum frames per surviving side for split, `Start here`/`End here` and range pieces (source duration also needs `MIN_SHOT_SECONDS = 0.10` s) |
| `MIN_PX_PER_SEC` | `1e-6` | Smallest accepted zoom |
| `DEFAULT_PX_PER_SEC` | `1.0` | Fallback zoom |
| `TIE_EPSILON_PX` | `1e-9` px | Edge tie epsilon in hit testing |
| `SONG_MARKER_TOLERANCE` | `1/240` s | Minimum spacing / duplicate distance between beat markers |
| `SONG_MARKER_EPSILON` | `1e-12` | Numeric tolerance for marker clamping/dedupe |

GUI layout (`gui/src/timeline.rs`):

| Constant | Value | Meaning |
| --- | --- | --- |
| `HEADER_W` | `164.0` px | Fixed track-header column inside canvas and overview |
| `CARD_H` | `224.0` px | Full timeline card height (8 px padding + 32 toolbar + 24 overview + 136 canvas + 2 × 8 row gaps) |
| `CARD_PAD` / `CARD_ROW_GAP` | `8.0` / `8.0` px | Card padding / gap between toolbar, overview and canvas |
| `TOOLBAR_H` / `OVERVIEW_H` | `32.0` / `24.0` px | Toolbar and overview strip heights |
| `CANVAS_H` | `136.0` px | Editing canvas height |
| `RULER_H` | `28.0` px | Ruler band (`y` 0-28) |
| `RANGE_LANE_H` / `RANGE_LANE_TOP` | `8.0` / `20.0` px | Range-selection lane at the bottom of the ruler (`y` 20-28) |
| `VIDEO_TOP` / `VIDEO_H` | `28.0` / `62.0` px | Video track band (`y` 28-90) |
| `SONG_TOP` / `SONG_H` | `94.0` / `32.0` px | Song track band (`y` 94-126) |
| `SCROLL_TOP` / `SCROLL_H` | `130.0` / `6.0` px | Scrollbar band (`y` 130-136) |
| `HANDLE_PX` | `6.0` px | Trim hit radius around each clip edge |
| `FIT_PAD` | `8.0` px | Side padding used by fit zoom |
| `MAX_ZOOM` | `600.0` px/s | Maximum zoom (short timelines may have a larger fit zoom, which then is also the max) |
| `CANVAS_CHROME` / `MIN_CANVAS_W` | `56.0` / `200.0` px | Canvas width = client width − 40 main padding − 16 card padding, minimum 200 |
| `WHEEL_SCROLL_PX` | `80.0` px | Horizontal scroll per wheel notch |
| `THUMB_H` / `WAVE_H` | `48.0` / `14.0` px | Reserved filmstrip / waveform band heights |
| `REORDER_THRESHOLD_PX` | `4.0` px | Horizontal body drag before reorder starts |
| `SONG_DRAG_THRESHOLD_PX` | `3.0` px | Song-strip drag before the offset changes |
| `RANGE_DRAG_THRESHOLD_PX` | `2.0` px | Range-lane drag before a range is selected (below = click, clears) |
| `SNAP_PX` | `8.0` px | Snap magnet reach for trims, ranges and song markers |
| `SONG_MARKER_HIT_PX` | `5.0` px | Hit radius around a beat marker in the song row |
| `SONG_DOUBLE_CLICK_WINDOW` / `SONG_DOUBLE_CLICK_PX` | `400` ms / `6.0` px | Double-click limits for adding a beat marker on the song row |
| `KNOCK_EPSILON` / `KNOCK_DEDUPE_SECONDS` | `1e-9` / `1e-6` s | Knock marker bounds epsilon / duplicate suppression |
| `KNOCK_EDGE_INSET_PX` | `6.0` px | Knock ticks are hidden within 6 px of a clip's visible edges (still snap targets) |
| `LEVEL_COALESCE_WINDOW` | `600` ms | Same-control level/mute history changes strictly inside this window merge into one undo entry |
| Zoom steps | Ctrl+wheel `1.25^n` (n = wheel delta / 120); toolbar buttons and `=` / `-` keys `1.5×` | Wheel zooms around the pointer; buttons zoom around the viewport centre; `=` / `-` zoom around the playhead |
| `PLAY_TICK` / `RESUME_TICK` | `33` ms / `15` ms | Playback update timer / resume poll interval |
| `SEEK_WAIT` / `SEEK_POLL` | `1500` ms / `5` ms | Wait/poll when opening the proxy player at a seek position |
| `TILE_W` × `TILE_H` | `85` × `48` px | Filmstrip tile size (`TILE_PX = 85.0`, `MEDIA_FPS = 60.0`) |
| `TINY_CLIP_PX` | `20.0` px | Clips narrower than this skip media tiles |
| `WAVE_BIN_PX` / `MIN_WAVE_PX` / `MAX_MEDIA_WAVE_BINS` | `3.0` / `12.0` / `2048` | Waveform bar bin width, minimum wave width, max bins requested by the GUI |
| `WAVE_BAND_H` / `SONG_WAVE_H` | `12.0` / `22.0` px | Clip waveform band height / song waveform height |
| `MEDIA_DEBOUNCE` | `100` ms | Debounce before refreshing visible filmstrips/waveforms |
| `MIN_WINDOW_THUMB` / `MIN_OVERVIEW_WINDOW` | `24.0` / `3.0` px | Minimum scrollbar thumb / overview viewport window width |
| `OVERVIEW_BLOCK_GAP` / `OVERVIEW_BLOCK_MIN_W` / `OVERVIEW_BLOCK_H` / `OVERVIEW_BLOCK_TOP` | `2.0` / `2.0` / `16.0` / `4.0` px | Overview clip block geometry |
| `MIN_LABEL_SPACING_PX` / `MIN_LABEL_SPACING_DECIMAL_PX` / `LABEL_CHAR_WIDTH` | `64.0` / `76.0` / `5.8` px | Ruler label spacing targets and label width estimate |
| `TICK_STEPS` | `0.1, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1200, 1800, 3600` s | Adaptive ruler step choices |
| `SONG_CHIP_X_INSET` / `SONG_CHIP_H` / `SONG_CHIP_PAD_X` / `SONG_CHIP_MAX_TEXT_W` / `SONG_CHIP_CHAR_W` | `6.0` / `20.0` / `8.0` / `200.0` / `6.2` px | Song-chip geometry and text estimate |
| Knock colour | `rgb(242, 179, 66)` (amber) | 2 px tick + 5 px pennant head; snapped tick widens to 3 px with a 1 px guide |
| Overview colours | Apex `rgb(214, 83, 63)`, Valorant `rgb(20, 150, 145)`, Unknown theme `PrimaryText` | Clip block colours; selected clip is outlined |
| Timeline preview | 480×270, 60 fps, H.264 ultrafast CRF 30, AAC 96 kbps; `WINDOW_FRAMES` 120, `PREVIEW_AHEAD` 3 | At most two seconds per cached window. The player prefetches up to three more windows. Game and song audio are mixed using effective levels, montage-relative offset and fade, and limiting. |

## Timeline XML export (`core/src/timeline.rs`)

| Value | Meaning |
| --- | --- |
| Sequence | 1920x1080, `timebase 60`, `ntsc FALSE`, NDF starting at 0; one video track, two mono game-audio tracks, two mono song tracks |
| Frame index | `round(seconds × 60)` (same function as render/preview/layout) |
| Song in-point | `in_frame = round(offset × 60)` clamped to `source_frames - 1`; `<out>` = `<in>` + `clip_frames`, `clip_frames = min(source_frames - in_frame, max(total_frames, 1))` |
| Song fade | `fade_frames = round(min(2.0 s, (song_seconds - offset).max(0) / 2) × 60)` capped to `clip_frames`; keyframes at `<out> - fade_frames` (stored level) and `<out>` (0) when `fade_frames >= 3` |
| Levels in XML | Stored `game_level` / `music_level` normalized `/ 100` (min 200); mute flags are not applied in XML |
| Sequence markers | One `<marker>` per included shot; manual beat markers (`MusicRef.beat_markers`) and knock ticks are not exported |
| `vfr_clips` threshold | average fps differs from 60 by more than `0.05` |
| Copy media free-space check | needed bytes + `20,000,000` headroom |
| Media folder | `<xml folder>/<xml stem>_media/` |

## GUI timings and layout (`gui/src/main.rs`, `preview.rs`, `shots.rs`, `timeline.rs`)

| Value | Meaning |
| --- | --- |
| `THUMB_FILTER` | `scale=320:180:force_original_aspect_ratio=decrease` (JPEG `-q:v 4` via `extract_frame`) |
| `PREVIEW_FILTER` / `PREVIEW_DEBOUNCE` | `scale=1280:720:force_original_aspect_ratio=decrease` / `60` ms debounce for the fallback preview still |
| `AUTOSAVE_DELAY` | `600` ms debounce after a project change |
| `DEFAULT_CLIENT_WIDTH` × `DEFAULT_CLIENT_HEIGHT` | `1180 × 780` (minimum window `920 × 620`) |
| Shots tab layout | Shot list column 440 px; top area + timeline card (`CARD_H` 224 px) with 10 px row gap |
| Shot row | 96 × 54 thumbnail (4 px radius), title, include checkbox min width 0; fixed 104 px right block (game, duration, `Missing`), never ellipsized |
| Clips group toggle | `ToggleSwitch` min width 0 |
| History | `History::new(100)` Undo depth 100; one record per drag/reset/command; level/mute changes coalesce within 600 ms |
| Timeline card rows | 32 px toolbar + 24 px overview + 136 px canvas + 8 px gaps inside 8 px padding |
| Export tab | Left column order Montage, Outputs, Song, Levels, Output folder; Summary card 300 px; copy-size line shown when Editor timeline + Copy media are on |

---

Related: [[docs/features/export]] | [[docs/integrations/ffmpeg]] | [[docs/integrations/youtube-music]] | [[docs/integrations/timeline-export]]
