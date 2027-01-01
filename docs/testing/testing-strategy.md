# Testing Strategy

> How BornCut is verified: deterministic cargo tests with fake binaries, real-media script checks against the release build, and manual GUI runs. Evidence lives in `test-output/` and `screenshots/` (both git-ignored).

---

## 1. Cargo tests

Run from `native\` (or pass `--manifest-path native\Cargo.toml` from the repo root):

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p borncut-core timeline_proxy::tests::real_proxy_smoke -- --ignored   # optional, real FFmpeg
```

Code/release state on the `timeline` branch — `e13b847` (docs commits follow): **281 passed, 1 ignored, 0 failed** — borncut-core
unit **222 passed + 1 ignored** real-FFmpeg proxy smoke (`timeline_proxy::tests::real_proxy_smoke`,
"real FFmpeg smoke"), runner integration **13**, borncut-gui unit **46**. `cargo clippy
--workspace --all-targets -- -D warnings` is clean. Rustfmt is clean on the timeline-changed
files, but full-repo `cargo fmt --all -- --check` currently reports one pre-existing, unrelated
diff at `native/crates/gui/examples/playback_probe.rs:978` — do not claim full-repo fmt clean.
Python verifier unit tests: `scripts/test_verify_render_sync.py` **22 tests**, all pass. Earlier
milestones: `main` `b965498` 150 / 13 / 28 (191 total) with 22 Python tests; audio-offset
follow-up 139 / 13 / 28 (180 total) with 17 Python tests; 2026-12-30 polish round 116 / 13 / 28
(157 total); before the polish round 114 / 13 / 7 (134 total).

### Core unit tests (`crates/core/src/**`, 223 attributes: 222 passing + 1 ignored)

| Area | What is covered |
| --- | --- |
| `lib.rs` | `probe_media` parsing from `ffmpeg -i` output (video + audio-only songs, missing file), NVENC probe outcome handling, bitrate validation, `format_bytes` (decimal), `format_clock(_precise)`, `seconds_to_frames` rounding, `free_output_path` numbering, `clamp_range`, encoder parsing |
| `model.rs` (17) | Project JSON round-trip, schema rejection, defaults, `included_shots` (disabled shots, disabled groups, minimum length, order), `group_counts`, `files_in_game`, missing files, shot clamping, id allocation, optional `Shot.detected_enabled` (`shot_detected_enabled_is_optional_in_project_json`, schema stays 1), `game_muted`/`music_muted` defaults and `effective_*_level()`, `MusicRef.offset`/`effective_offset()` and `beat_markers` round-trip/defaults |
| `scan.rs` / `classify.rs` | Extension filter, folder expansion (non-recursive, sorted), skip counting, filename rules for ShadowPlay names (`Apex Legends …`, `Valorant …`), HUD colour regions for Apex/Valorant (synthetic 640x360 canvases), HUD sampling with fake FFmpeg |
| `profile.rs` | `ValorantProfile` registered as `feed1`, `TestProfile` deterministic notes/shots, `detector_for` mapping, analyzed tags, `ApexProfile` registered as round 3 (`version` `round3`, `raw_version()` `raw1`) |
| `apex/` (`template`, `detect`, `audio`, `rows`, `scan`, `config`, `mod`) | template matching on synthetic frames, event grouping (onset/end/assist classification), gunfire audio bins, the 25 ported POC round-3 rows tests (dedupe, elimination attachment, continuity-gated clustering with quiet-gap split, bounded adaptive engagement lookback, 0.7 s multi-knock end, 0.8 s minimum-shot extension / `too_short`, assist/standalone elimination validation, scoring, overlap guard, ordering and max duration), raw re-derivation under changed rules (`raw_detection_rederives_shots_when_only_rules_change`), mapping to `NewShot`/`NewEvent` with clamping, scan pipes with fake FFmpeg (`GRAY_FRAMES`, `GRAY_FAIL`, `GRAY_TRUNCATE`, `GRAY_STALL`, `PCM_BYTES`, `PCM_LOUD`, `AUDIO_PIPE_FAIL`, `PCM_STALL`), cancellation, missing ffmpeg error, audio failure → zero gunfire, progress range 0→0.9→0.999→1.0 |
| `cache.rs` | hit after store, miss on size/mtime/path/raw-version change, corrupt JSON is a miss, write errors ignored, default root under local data; Apex raw cache re-derives shots from the cached raw payload and rejects raw-less entries (`apex_cache_rederives_shots_from_raw_and_rejects_raw_less_entries`) |
| `analyze.rs` (20) | sequential and parallel runs produce identical ids/order, cache hits counted and not re-detected, parallel workers use `jobs`, cancel keeps finished files, failures leave the file pending, custom profile versions, `default_analyze_jobs` is 2 with at least 3 logical CPUs and 1 otherwise; hybrid scan worker plan (`scan_worker_plan_mixes_one_cuda_and_up_to_two_software_workers`), CUDA worker failure retried once in software (`analyze_worker_retries_cuda_failure_once_in_software`) and not retried when cancelled (`analyze_worker_does_not_retry_cuda_failure_when_cancelled`); older-tag projects untouched until re-analyzed (`older_version_project_is_untouched_until_reanalyzed`), proposed-enabled replacement and unsupported eliminations (`proposed_enabled_and_unsupported_elimination_replacement`), legacy overlap-disabled vs isolated user-disabled elimination (`legacy_overlap_disabled_elimination_is_replaced_while_isolated_disabled_is_kept`), stored `detected_enabled` marks user toggles as edited (`stored_detected_enabled_marks_user_toggles_as_edited`); timeline edits (`profile = None`) survive re-analysis under a new detector tag (`split_shots_without_profile_survive_reanalysis_under_a_new_tag`) |
| `render.rs` (30) | montage modes (`all`, `one-game`, `per-game` keys/labels), time-based filter chain text including the PTS-gap `aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0` chain (`audio_shots_fill_source_pts_gaps_with_hard_compensation`), effective muted levels and song offset, per-tuning decode threads on cut inputs (`cut_inputs_cap_decoder_threads`), pre-roll `-ss/-t`, frame trim indices, audio `atrim=start:duration` + `end_sample`, silent-shot lavfi input, music chain (fade, level, `alimiter=limit=0.95:level=disabled:latency=1`, `async=0`), exact output duration args (`-frames:v K`, `-t` microsecond rounding), Discord bitrate/cap math + retry/fallback logic, output naming, verification parsing, copy media space check; vertical crop-first exact=1 chain and NVENC rate-control flags (`vertical_plan_center_crops_and_nvenc_uses_borncompress_flags`); render tuning table (chunk cuts, decode threads, x264 output thread caps, no NVENC output threads; `render_tuning_matches_measured_chunk_and_thread_budgets`), bounded x264 output threads for both decode modes (`x264_plans_add_bounded_output_threads_for_both_decode_modes`), CUDA hwaccel/download/filter prefix and scale skip (`cuda_plans_use_hwaccel_download_and_skip_only_matching_scale`), CUDA probe fallback with fake FFmpeg (`cuda_decode_probe_falls_back_for_missing_and_failing_ffmpeg`) and real-FFmpeg probe caching (`cuda_decode_probe_smoke_with_real_ffmpeg_is_cached`); real-FFmpeg `audio_pts_gap_is_filled_and_keeps_av_sync` on a synthetic +45 ms audio PTS gap fixture (skips cleanly when no real ffmpeg is available); real-FFmpeg `many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked` (NUT fixture with 1024-sample audio packets whose PTS carry an initial 510-sample / 10.625 ms / < 15 ms gap; 12-cut single pass decoded 230400 = expected 230400, worst lag 0, corr 0.9999; 25-cut chunked path decoded 480256 vs expected 480000, worst lag 0, cuts 12\|13 and 24\|25 lag 0; ~15 s; needs real ffmpeg); chunked pipeline: `chunk_ranges_batch_large_montages_in_six_cut_chunks` (`RENDER_CHUNK_CUTS = 6`), `chunk_plan_bounds_inputs_and_keeps_gap_fill_and_rate_flags`, `mux_plan_copies_video_and_mixes_audio_once`, `ffconcat_quote_escapes_single_quotes_and_backslashes`, `thirteen_shot_montage_renders_through_chunk_pipeline`, `thirteen_shot_montage_with_music_mixes_audio_in_final_mux` |
| `timeline.rs` (13) | frame mapping round-trips (0 ms), FCP7 XML structure (sequence 60/1 ntsc FALSE, clips, links, markers, song tracks with fade keyframes, levels), song offset in-point/out-point and shortened tail fade, percent-encoding (spaces, `#`, `%`, non-ASCII, drive letters), disabled shots/groups excluded, missing source error, `vfr_clips` threshold, copy-media size/space/copy, all three apps write the same XML |
| `timeline_edit.rs` (29) | Pure timeline model: `TimelineLayout` frame packing/clips/`shot_frame_range`, `TimelineView` fit/zoom/clamping/scroll, `TimelineGeometry`/`hit_test`, snap functions, `trim_shot`, `trim_edge_at_frame` (Start/End here), `split_shot`, `reorder_included_shot`, `duplicate_included_shot`, `remove_from_timeline`, `remove_timeline_range`, `song_offset`/`set_song_offset`, song-marker normalize/add/move/remove/slip/nearest/mapping, non-destructive `profile = None` and detected-range handling |
| `timeline_proxy.rs` (13, 1 ignored) | `plan_proxy` layout/segment keys/key changes on edits and source identity, levels/mute/offset/song normalization, segment and assembly filter/args shape, concat quoting, `ensure_proxy` full-cache-hit/cancel/segment reuse/progress/failure cleanup; `real_proxy_smoke` is ignored by default (needs real FFmpeg) |
| `timeline_media.rs` (8) / `media_cache.rs` (12) | Waveform/thumbnail key identity and parameters, strict waveform JSON validation, `peaks_from_pcm` edge cases, validation/cancel/cache-hit skip-FFmpeg, fake-FFmpeg waveform/thumbnail render + cache + temp cleanup; bounded LRU cache insert/get/evict/atomic/namespace/stale-temp behavior and `BORNCUT_TIMELINE_CACHE_MB` parsing |
| `music.rs` | URL validation (https only, hosts, single video, playlists/live/ports/userinfo rejected), yt-dlp arg construction (`--ignore-config`, `--no-playlist`, `--no-js-runtimes`, `--js-runtimes quickjs:<path>`, `--ffmpeg-location`, `--match-filter`, `--max-filesize`, `--` before URL), progress/meta parsing, safe file stem (reserved names, characters, length), existing file reuse |
| `tools.rs` | release JSON parsing (drafts/prereleases skipped, asset selection, missing digest fails), QuickJS version floor 0.12.0, SHA-256 verification, atomic install, progress |
| `proc.rs` | `hidden_command`, `hidden_command_below_normal` (spawns `ping.exe` and checks `GetPriorityClass` = `BELOW_NORMAL_PRIORITY_CLASS`), `JobGuard`, `CancelWatcher` helpers |

### Core integration tests (`crates/core/tests/runner.rs`, 13)

End-to-end core flows using the fake binaries built from `tests/bin/fake_ffmpeg.rs` and `tests/bin/fake_ytdlp.rs`
(env `CARGO_BIN_EXE_fake-ffmpeg`, `CARGO_BIN_EXE_fake-ytdlp`) and temp folders:

1. `scan_classifies_by_name_then_hud_and_counts_groups`
2. `analyze_test_profile_and_keep_manual_edits`
3. `renders_youtube_vertical_and_discord_outputs_from_originals`
4. `discord_retries_over_cap_and_falls_back_from_nvenc_to_x264`
5. `cancel_and_render_failures_leave_no_partial_files`
6. `timeline_exports_for_all_three_apps_round_trip_and_copy_media`
7. `music_fetch_passes_isolated_args_writes_safe_file_and_reuses_video`
8. `music_fetch_reports_failures_and_cancel_cleans_up`
9. `audio_probe_reads_songs_without_video_streams`
10. `export_settings_defaults_are_stable_for_new_projects`
11. `apex_profile_runs_offline_with_fake_ffmpeg_and_audio_failure_is_soft`
12. `apex_profile_cancels_stalled_ffmpeg_pipes`
13. `apex_profile_reports_ffmpeg_failures_and_bad_output`

The fake FFmpeg writes small deterministic files for render/probe requests, answers the NVENC probe
according to `NVENC=ok|fail`, emits 960x540 gray frames for `-f rawvideo -pix_fmt gray` (driven by
`GRAY_FRAMES`, `GRAY_FAIL`, `GRAY_TRUNCATE`, `GRAY_STALL`) and s16le PCM for `-f s16le`
(`PCM_BYTES`, `PCM_LOUD`, `AUDIO_PIPE_FAIL`, `PCM_STALL`). Its raw-HUD branch returns after
`hud_frame(&args)` (it no longer falls through to the thumbnail writer, whose
`fs::write("pipe:1", ...)` created the stray `native/crates/core/pipe` file; see the final
optimization section). The fake yt-dlp records its argv and simulates success, failures, rate
limits and cancellation. No test touches the network.

### GUI unit tests (`crates/gui`, 46)

- `main.rs` (4): startup argument parsing (`startup_reads_project_and_inputs`), plain percent
  formatting, shortcut mapping and key-repeat guard
  (`shortcuts_map_timeline_commands_and_ignore_key_repeats`), typing guard
  (`shortcuts_ignore_all_keys_while_typing`).
- `timeline.rs` (39): `TimelineState` view/fit/zoom-around-pointer/anchor/clamp/reset, Fit-mode trim zoom lock (`zoom_lock_freezes_fit_zoom_during_trim_and_refits_after`: press-time zoom/view stays frozen while duration changes, release refits, no-lock paths unchanged), scrollbar
  and overview windows, adaptive ruler ticks/labels, layout rows/canvas bands, overview blocks,
  song chip label, tiny-clip visibility, reorder/split targets, cut navigation, cursor mapping,
  `EditSnapshot` equality/restore and coalesced history, range lane mapping and enablement,
  trim/range snap helpers, knock marker layout/6 px inset/visibility, song-marker pixel mapping,
  hit testing, drag snap and slip, delete priority and beat-marker menu state, proxy seek clamp,
  trace file logging, playback idle state, and lazy media plan geometry (visibility, tile width,
  waveform normalization/bars, song offset).
- `clips.rs` (1): singular/plural count labels. `player.rs` (1): letterbox/pillarbox fit.
  `preview.rs` (1): seekable source-time clamp.

---

## 2. Real-media checks (prior rounds: VFR and round 2)

Run with `native\target\release\BornCut-cli.exe` and real FFmpeg (9.1 lean build) on this machine. Originals
are never modified; test clips are hardlinks under `test-output\`.

### Synthetic variable-frame-rate check — `scripts/make_vfr_fixture.py`, `scripts/verify_vfr_render.py`

`make_vfr_fixture.py` builds `test-output\vfr-synth\vfr.mp4` (320x180, 60 fps nominal, H.264 without
B-frames, regular keyframes, `-fps_mode passthrough`): 360 frames with gaps inserted before frames
76, 151, 221, 261, 301, 331 (+0.30, +0.30, +0.30, +0.50, +0.15, +0.25 s), span 7.80 s, average 46.15
fps; six full-white flash frames at 0.500, 1.967, 3.600, 4.900, 6.067, 6.883 s; seven 880 Hz beeps
at those times plus one audio-only beep at 1.000 s. FFmpeg timestamps match the plan exactly.

`verify_vfr_render.py synth` renders five shots `[(0.25,1.25), (1.5,2.6), (3.2,5.4), (5.6,6.3),
(6.6,7.8)]` = 372 frames (6.2 s) — shot 2 starts inside the 1.25–1.567 s gap and ends inside the
2.5–2.8 s gap, shot 4 starts inside the 5.4–5.75 s gap — then decodes the whole output and checks
every flash frame index and every beep onset against the time mapping `round((t − shot_start) × 60)`.

Result (`test-output\vfr-synth\result.txt`): **PASS**

- output: 1920x1080, 60/1 fps, 372 frames, 6.200 s; audio AAC 48 kHz stereo 6.200 s
- flash frames found `[15, 88, 150, 228, 286, 317]` = expected `[15, 88, 150, 228, 286, 317]` (0 ms error on every flash, including the two that follow a start inside a gap)
- beep onsets within **3.3 ms** of the expected times (7 beeps); audio+flash A/V offsets +0.0, −1.7, +0.0, +0.0, −1.7, −3.3 ms

Why the fixture disables B-frames: with PTS jumps a B-frame reorder leaves DTS continuous while PTS
jumps around, which corrupts the MP4 index used by seeking (frames after the first gap were indexed
wrongly). `-bf 0` keeps DTS = PTS so seeking and timestamps agree, like real DVR clips.

### Real ShadowPlay VFR clip — `scripts/verify_vfr_render.py real`

Source: `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4` (hardlink in `test-output\vfr-clips\`):
1920x1080, 41.30 s, 2178 frames, `r_frame_rate=240/1`, `avg_frame_rate=3564000/67579` = 52.74 fps,
75 frame gaps > 20 ms, 12 > 100 ms, largest 490.7 ms.

Shots `[(5.0,15.0), (20.0,34.0), (36.0,41.288)]` = 1757 frames (29.283 s) rendered with x264:

- output: 1757 frames, duration 29.283333 s, 60/1; audio 48 kHz stereo 29.283 s; full decode exit 0
- seven sampled output times compared against the source at the time-mapped position and at the
  frame-count-mapped position (`s + offset × 60/52.74`): MAD 0.23–17.58 vs 29.3–65.5 → every sample
  is **time-mapped** (`test-output\vfr-real\result.txt`): **PASS**

### Real VFR gap edge check — `scripts/verify_vfr_gap.py`

Shots `A = [32.20, 33.20)` (starts 0.114 s into the 0.4907 s gap between frames 1673 @ 32.086 and
1674 @ 32.577) and `B = [31.50, 32.30)` (ends 0.214 s into the same gap), 108 frames total
(`test-output\vfr-gap-result.txt`):

| Output frame | Expected content | MAD | Result |
| --- | --- | --- | --- |
| A frame 0 (shot start inside the gap) | frame 1673 (before the gap) | 0.13 | ok |
| A frame 22 (last held frame) | frame 1673 | 0.14 | ok |
| A frame 23 (first real frame after the gap) | frame 1674 | 0.23 | ok |
| A frame 29 (0.1 s later, follows time) | source at 32.6767 | 0.22 | ok |
| B frame 35 (last real frame before the gap) | frame 1673 | 0.10 | ok |
| B frame 40, 47 (tail inside the gap holds the last frame) | frame 1673 | 0.10 | ok |

**PASS**. This check caught the need for the pre-roll: without frames decoded before the cut, a
shot starting inside a gap held the *next* frame instead of the previous one.

### Apex Legends: all 54 DVRs vs POC round 2 (prior round, round-2 output)

Historical round-2 evidence; the current round-3 comparison is in section 3 below.

All 54 `*.DVR.mp4` files from the source folder (Apex Legends, 120 s class; `pexpexx.mp4` is excluded by the `*.DVR.mp4` filter) scanned into `test-output\apex-54\apex54.json`: 54 files, all classified Apex Legends, 0 missing, 7.7 s (`test-output\apex-54\scan.log`).

Cold run: `BornCut-cli analyze apex54.json --jobs 4` (release build) — 7 files from cache (earlier experiments), 47 analyzed cold; **758 s** wall (12 min 38 s, `test-output\apex-54\run2-time.txt`), 191 shots + 226 events:

```text
Apex Legends: analyzed 54, added 191 shots and 226 events, 7 from cache
```

Comparison with `BornCut-poc\output\round2_full\events.csv` and `cuts.csv` (`python scripts\compare_apex_events.py test-output\apex-54\apex54.json <events.csv> <cuts.csv>`, output `test-output\apex-54\compare.txt`):

| Check | POC round 2 | BornCut | Mismatches |
| --- | --- | --- | --- |
| Events | 226 (123 knocked_down, 69 assist, 34 eliminated) | 226 (same kinds) | 0 |
| Shots (cuts) | 191 | 191 | 0 |
| Enabled shots | 121 | 121 | 0 |
| Shot kinds | - | 102 knocked_down, 7 fight, 67 assist (off), 12 eliminated, 3 eliminated unsupported (off) | 0 |

Expected differences only (all accounted for in the script, `COMPARE RESULT: OK (only expected differences)`):

- **3 event ends clamped to the file duration**: knock/assist windows that the POC CSV ends at 120.500 s / 120.250 s (past the end of the clip) are clamped to the FFmpeg-reported duration in BornCut: `2026.12.24 - 01.35.54.05` knocked_down 120.500 -> 120.480, `2026.12.25 - 05.40.21.27` knocked_down 120.500 -> 120.390, `2026.12.26 - 03.28.59.04` assist_knocked_down (POC name) -> assist 120.250 -> 120.180.
- **4 shot rows of 0.05 s become 0.10 s** (`MIN_SHOT_SECONDS`, 6 frames at 60 fps); all other shot boundaries match the POC `in_frame` exactly.
- Labels/notes: POC `reason` strings map to `Knocked down` / `Fight (N knocks)` (+ ` + elimination`) / `Assist` / `Eliminated` / `Eliminated (unsupported)`; POC event kind `assist_knocked_down` becomes `assist`; scores equal within 0.0006; POC notes are kept on raw events.

Timing vs POC round 2: the POC took **691 s with 2 jobs**; BornCut took **758 s with 4 jobs** including 7 cache hits (about 16.1 s per cold file effective vs 12.8 s per file for the POC). The detector output matches; performance was not tuned further for Draft 1.

Warm cache (`%LOCALAPPDATA%\BornCut\cache\detect`, 54 entries):

| Run | Command | Wall time | Output |
| --- | --- | --- | --- |
| Same project again | `analyze apex54.json` | 0.25 s | `analyzed 0, added 0 shots and 0 events, 54 already analyzed` |
| Fresh project, scan 54 files | `scan <54 files> --project apex54-warm.json` | 12.24 s | 54 files added |
| Fresh project, analyze | `analyze apex54-warm.json` | **0.18 s** | `analyzed 54, added 191 shots and 226 events, 54 from cache` |

`files`, `events`, `shots` and `group_enabled` in `apex54-warm.json` are identical to the cold project (`apex54.json`).

### Timeline XML verification — `scripts/verify_timeline.py`

`python scripts/verify_timeline.py <xml> <project.json> [--mode all|one-game|per-game] [--game key] [--copy-media]`
recomputes the expected clip list, frame indices, timeline positions, source URL encoding, linked
audio file ids, markers and the song track (offset-shifted `<in>/<out>`, trim to sequence end,
level, fade keyframes at `seq − 120` and `seq`) from the project and compares them with the XML.
The song-offset fields are covered by Rust tests and the VFR check in section 4.

Checked files (round 3, current samples regenerated from `test-output\round3\final\final.json`):
`test-output\final\out\borncut_timeline.xml` (earlier round-2 all-games Premiere export),
`test-output\final\pergame\apex-legends_timeline.xml`, `test-output\final\pergame\valorant_timeline.xml`,
and the three samples in `samples\` (`mixed_premiere`, `apex_vegas`, `valorant_resolve`). All pass
with **max frame round-trip error 0.00 ms**: the round-3 samples are 16 clips / 1947 frames / 32.45 s
(mixed), 15 clips / 1707 frames / 28.45 s (Apex), 1 clip / 240 frames / 4.00 s (Valorant), song
included; the earlier round-2 exports were 14 clips / 2289 frames / 38.15 s (mixed) and 13 clips /
2049 frames / 34.15 s (Apex) with 1 clip / 240 frames / 4.00 s (Valorant) before regeneration.

Copy media was exercised on a small project (scratch folder removed after the check): the XML pointed into
`borncut_timeline_media\`, copies are byte-identical, and the URL for `test song #1 (tone).mp3`
encodes spaces as `%20` and `#` as `%23`. The free-space failure path (needed + 20 MB > free) is
covered by unit tests.

### YouTube music and tool download (live, 2026-12-30)

- `BornCut-cli get-yt-dlp`: 1.6 s; downloaded yt-dlp `2026.12.12` (23,676,803 bytes, SHA-256
  `4ecf269c…76b6`) and QuickJS-NG `v0.19.0` `qjs.exe` (1,979,896 bytes, SHA-256 `b1315b12…628c`);
  25,656,699 bytes added in `%LOCALAPPDATA%\BornCut\`.
- GUI song fetch of `https://www.youtube.com/watch?v=aqz-KE-bpKQ`: MP3 19,228,943 bytes, 634.656 s,
  242 kbps VBR 48 kHz stereo, decode exit 0, saved as
  `%LOCALAPPDATA%\BornCut\music\Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film [aqz-KE-bpKQ].mp3`.
- All fetch failure modes and the download verification use the fake yt-dlp and unit tests.

### Final real render, round 2 (CLI) and sample timelines (prior round)

Command: `BornCut-cli render test-output\final\final.json` (release build with the `KILL_ON_JOB_CLOSE` job fix), 3 renders + timeline, NVENC auto. Total wall time **91.2 s** (`test-output\final\render.log`), measured while the separate POC process on the same machine was running two FFmpeg scans (an earlier run without that background load took 47.9 s).

| Output | Size | Video | Audio | Frames | Decode |
| --- | --- | --- | --- | --- | --- |
| `borncut__youtube_1080p60_12Mbps.mp4` | 57,234,658 bytes (57.2 MB) | H.264 High 1920x1080 60/1, 11.80 Mbps | AAC 48 kHz stereo 197 kbps, 38.15 s | 2289 | exit 0 |
| `borncut__vertical_1080x1920_60fps_12Mbps.mp4` | 57,424,893 bytes (57.4 MB) | H.264 High 1080x1920 60/1, 11.84 Mbps | AAC 48 kHz stereo 197 kbps, 38.15 s | 2289 | exit 0 |
| `borncut__discord_19MB.mp4` | 17,773,071 bytes (17.8 MB, under the 19,000,000 cap) | H.264 High 1920x1080 60/1, 3.59 Mbps | AAC 48 kHz stereo 131 kbps, 38.15 s | 2289 | exit 0 |
| `borncut_timeline.xml` | 106,090 bytes | FCP7 XML, 14 clips, 2289 frames, 14 markers | song fade keyframes | - | `verify_timeline.py` OK |

- All three renders: NVENC, 1 attempt each. Audio volume: mean -26.5 dB, max -2.7 dB (no clipping).
- GUI export of the same project (`test-output\final\gui\gui.json` -> `test-output\final\gui\out`): `Export complete` appeared 67.4 s after clicking `Start export` (3 s polling interval); the four outputs have the same byte sizes as the CLI run; each row shows `NVENC, 1 attempt`; the timeline row shows the VFR note for `23.56.14.27` (screenshot `30-gui-export-done.png`).
- Closing the GUI window during an export (`Exporting 1 of 4`): BornCut exited, the FFmpeg children it had started were gone (the two remaining ffmpeg processes belonged to the separate POC job), `.borncut-tmp-*` was removed and the output folder was empty.
- Four fresh Apex DVRs analyzed through the GUI: 60.2 s, notice `Analyzed 4 files and added 14 shots.` (screenshots 27, 27b, 28). After relaunch, analyzing the same four files was served from cache with notice `Analyzed 4 files and added 14 shots. 4 files from cache.` (screenshot 29). UI Automation calls were slower while 4 workers saturated the CPU (element list 12.3 s vs 2.1 s idle; tab switch + capture 18.1 s) but the window stayed operable (tab switch, progress, screenshot). That run predates the 2026-12-30 polish round (old 4-worker, normal-priority default); the polish-round measurements in `### Polish round (2026-12-30)` below are the current numbers (2 below-normal workers).
- Samples (`samples\mixed_premiere`, `samples\apex_vegas`, `samples\valorant_resolve`) were regenerated with the round-2 build and pass `verify_timeline.py` (14/13/1 clips, 2289/2049/240 frames, 0.00 ms, song included). `test-output\final\pergame\apex-legends_timeline.xml` and `valorant_timeline.xml` pass too. The samples were regenerated again from the round-3 project in section 3 (16/15/1 clips, 1947/1707/240 frames).

### Polish round (2026-12-30)

Historical: this round's windowed trim bar (`trim.rs`) was removed in `116a67b` and replaced by
the timeline card; current timeline evidence is in section 4.

Final state after the polish round: **157 tests pass** (borncut-core unit 116, borncut-core
integration 13, borncut-gui unit 28), 0 failed; fmt and clippy clean. The round added 2 core unit
tests (`proc.rs` priority, `analyze.rs` default jobs) and 21 GUI unit tests (18 trim geometry/scroll
tests, handle focus-flag semantics, focused-handle arrow gating, clips plural labels).

**Apex analysis responsiveness** — same 4 fresh Apex DVRs as hardlinks, cold cache; logs
`test-output\perf\before.log` and `test-output\perf\after.log`; 4 files -> 14 shots:

| Metric | Before (4 workers, Normal) | After (2 workers, BelowNormal) |
| --- | --- | --- |
| Idle UIA `list` | 0.89 s | 1.03 s |
| `list` during analysis | 9.88 s | 1.81 s |
| Invoke `Shots tab` during analysis | 9.03 s | 1.68 s |
| `list` right after tab switch | 8.79 s | 1.31 s |
| Total to `Analysis complete` | 47.96 s | 63.18 s |

Trade-off: UI Automation latency during analysis drops from ~9-10 s to ~1.3-1.8 s (near idle), while
total time rises 15.2 s (+32 %) for these 4 files with 2 workers instead of 4. Cache semantics are
unchanged.

**GUI verification (release GUI, fresh screenshots 31-38):**

- Default zoom and zoom buttons: 1.6 s shot shown with 5 s margins and the zoom row under the range
  readout (screenshot 31). Zoom in/out in the release GUI moved the handle positions 883/966 ->
  850/999 px and back; `Whole source` showed the full 2:00 source (screenshot 33).
- Extending and edge scroll: scripted end-handle drag (`scripts/ui.ps1 -Action dragm`) moved the end
  1:45.05 -> 1:47.45 (+2.4 s; selection 4.00 s, detected band still 1:43.45-1:45.05, Reset enabled,
  screenshot 32). Holding the end handle at the right edge auto-scrolled to 2:00.36 = source duration
  with selection 16.91 s; the view panned to the end, so the start handle, playhead and detected band
  are off-screen and hidden (screenshot 38). Note: `scripts/ui.ps1 -Action drag` uses `SetCursorPos`
  and did not produce pointer moves for the WinUI drag; `-Action dragm` (absolute `mouse_event`)
  works.
- Window/theme: small window 946x633 (screenshot 34: all trim controls and the shot right meta block
  visible) and `BORNCUT_THEME=light` (screenshot 35).
- Clips: final project shows only the Apex Legends and Valorant cards (Unknown hidden), toggle next
  to the game name, `1 file, 1 shot` for Valorant (screenshot 37).
- Export: Song card above Levels with the Big Buck Bunny title and `10:34.7`, no path, all Song
  controls visible without scrolling (screenshot 36).
- Keyboard and undo after the focus-flag fix (rebuilt release GUI): with `Shot end` focused, Right
  moved 1:45.05 -> 1:45.07 (+1/60 s) while the playhead stayed at 1:43.45; Shift+Left moved it to
  1:44.07 (-1 s); clicking Undo restored 1:45.07; with `Play` focused, Right moved the playhead
  1:43.45 -> 1:43.47 and the handles stayed put. Screenshots 31-38 were captured before this
  follow-up; it changes keyboard routing only, not layout.

---

## 3. Round 3 (2026-12-30)

Round 3 landed the full POC round-3 Apex rules (`poc-4` profile, `PROFILE_VERSION` `round3` /
`apex@round3`), the raw detection cache (`RAW_VERSION` `raw1`), the existing-project re-analysis
policy (`Shot.detected_enabled`), the renderer audio PTS-gap fix and the chunked large-montage
renderer. The audio-offset follow-up added the PTS-faithful per-cut verifier reference, the
song-mix limiter `latency=1` fix and regression tests. The final render/analysis optimization
(`### Final optimization pass (2026-12-30)` below) added probe-selected NVDEC decode default
with bounded software fallback, per-tuning chunk sizes up to 6 cuts, hybrid Apex scanning,
below-normal FFmpeg for scans, media/song probes and render/verification, and verifier default sampling for all production
chunk sizes `(2, 3, 4, 6)`. At `b965498` (main) the round-3 test state was: **191 tests pass**
(borncut-core unit 150, borncut-core integration 13, borncut-gui unit 28), 0 failed; fmt and
clippy clean; **22** Python verifier tests in `scripts/test_verify_render_sync.py` pass
(`py_compile` clean). The `timeline` branch state (281 tests) is in section 4.

> Historical note: the round-3 and audio-offset entries below are snapshots of those passes.
> Their `RENDER_CHUNK_CUTS = 12`, `-threads 2`, 180-test and 17-verifier-test lines were true
> then and are superseded by the final optimization section; measurements are left as recorded.

New tests in round 3 (names citable from code):

- 25 ported POC rows tests in `core/src/apex/rows.rs` (quiet-gap merge split, bounded engagement
  lookback, 0.7 s multi-knock end, 0.8 s minimum-shot extension, overlap guard, ordering, max
  duration).
- `apex::tests::raw_detection_rederives_shots_when_only_rules_change`,
  `profile::tests::apex_profile_is_registered_with_round3_detector`,
  `cache::tests::apex_cache_rederives_shots_from_raw_and_rejects_raw_less_entries`.
- `analyze::tests::older_version_project_is_untouched_until_reanalyzed`,
  `analyze::tests::proposed_enabled_and_unsupported_elimination_replacement`,
  `analyze::tests::legacy_overlap_disabled_elimination_is_replaced_while_isolated_disabled_is_kept`,
  `analyze::tests::stored_detected_enabled_marks_user_toggles_as_edited`,
  `model::tests::shot_detected_enabled_is_optional_in_project_json`.
- `render::tests::audio_shots_fill_source_pts_gaps_with_hard_compensation`,
  `render::tests::audio_pts_gap_is_filled_and_keeps_av_sync` (real FFmpeg, skips when absent),
  `render::tests::cut_inputs_cap_decoder_threads`.
- Chunked rendering (6 render tests): `chunk_ranges_batch_large_montages_in_twelve_cut_chunks`,
  `chunk_plan_bounds_inputs_and_keeps_gap_fill_and_rate_flags`,
  `mux_plan_copies_video_and_mixes_audio_once`,
  `ffconcat_quote_escapes_single_quotes_and_backslashes`,
  `thirteen_shot_montage_renders_through_chunk_pipeline`,
  `thirteen_shot_montage_with_music_mixes_audio_in_final_mux` (historical names; the first test is
  now `chunk_ranges_batch_large_montages_in_six_cut_chunks`).
- `render::tests::many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked`
  (audio-offset follow-up; real FFmpeg, ~15 s): NUT fixture with 1024-sample audio packets whose
  PTS carry an initial 510-sample (10.625 ms, < 15 ms) gap; verifies 12-cut single pass (decoded
  230400 samples = expected 230400, worst lag 0, corr 0.9999) and 25-cut chunked path (decoded
  480256 vs expected 480000, worst lag 0, cuts 12|13 and 24|25 lag 0).
- `scripts/test_verify_render_sync.py` (audio-offset follow-up): **17 tests**, all pass, covering
  the PTS-faithful per-cut reference (sub-15 ms initial gap, cut start inside a gap, 720-sample
  hard-gap pad/trim thresholds and absolute-PTS resync, accumulated positive/negative jitter
  drift, VFR multiple gaps, end zero-pad, empty/edge cases) and `select_default_cuts`
  (first/last, VFR cuts, both sides of 12-cut chunk boundaries, custom chunk size, empty/single
  cut, window sign convention); extended to **22 tests** with production chunk sizes
  `(2, 3, 4, 6)` in the final optimization section.

### Apex round 3: all 54 DVRs vs POC round 3

Scan: 54 Apex DVRs -> `test-output\round3\apex54.json` (7.24 s, all Apex Legends, 0 missing).

Cold analyze: `BornCut-cli analyze test-output\round3\apex54.json --jobs 6` -> **634.68 s**
(10 m 35 s), exit 0 (`test-output\round3\analyze-time.txt`), 54 analyzed, 0 from cache, added 194
shots and 226 events (`test-output\round3\analyze.log` ends
`Apex Legends: analyzed 54, added 194 shots and 226 events`; the cache counter prints only when
non-zero). This is faster than POC round 3's **670.58 s** with jobs=2.

Comparison against `BornCut-poc\output\round3_full\events.csv` and `cuts.csv`
(`python scripts\compare_apex_events.py test-output\round3\apex54.json <events.csv> <cuts.csv>`,
output `test-output\round3\compare.txt`):

| Check | POC round 3 | BornCut | Mismatches |
| --- | --- | --- | --- |
| Events | 226 (knocked_down 123, assist 69, eliminated 34) | 226 (same kinds) | 0 |
| Event ends | 3 rows extend to 120.500 / 120.250 s | clamped to file duration (see below) | expected 3 |
| Shots (cuts) | 194 | 194 | 0 |
| Short rows | 3 rows of 3 frames (0.05 s) | 6 frames (0.10 s) via `MIN_SHOT_SECONDS` | expected 3 |
| Enabled shots | 124 | 124 (112 own_fight/fight + 12 elimination) | 0 |
| Shot kinds | - | assist 67 off, eliminated 15 (12 on / 3 off), fight 4 on, knocked_down 108 on | 0 |

**`COMPARE RESULT: OK (only expected differences)`**. Row notes: 4 multi-knock rows, 1
`extended_min_length`, 0 `too_short`.

Expected differences (all explained):

- **3 event ends clamped to the file duration**:
  `2026.12.24 - 01.35.54.05` knocked_down POC 120.500 -> 120.480 (event 96);
  `2026.12.25 - 05.40.21.27` knocked_down 120.500 -> 120.390 (event 141);
  `2026.12.26 - 03.28.59.04` assist POC 120.250 -> 120.180 (event 148).
- **3 POC shot rows of 3 frames (0.05 s) become 0.10 s (6 frames)** via `MIN_SHOT_SECONDS`; all
  three are `assist_knock` disabled by default (POC cut ids 29, 63, 160; files
  `...01.12.33.32`, `...01.53.02.40`, `...02.23.30.02`).
- Labels/notes mapping is unchanged from the earlier round documentation (POC reason strings ->
  `Knocked down` / `Fight (N knocks)` (+ ` + elimination`) / `Assist` / `Eliminated` /
  `Eliminated (unsupported)`; POC event kind `assist_knocked_down` -> `assist`; POC notes kept on
  raw events; raw scores unchanged).

Warm cache and migration checks (`%LOCALAPPDATA%\BornCut\cache\detect` holds the 54 `raw1`
entries written by the cold run):

| Run | Command | Wall time | Output / result |
| --- | --- | --- | --- |
| Same project again | `analyze test-output\round3\apex54.json` | - | `Apex Legends: analyzed 0, added 0 shots and 0 events, 54 already analyzed` (`analyze-warm.log`) |
| Fresh project after scanning the same 54 files | `analyze test-output\round3\apex54-warm.json` | **0.168 s** | `analyzed 54, added 194 shots and 226 events, 54 from cache`; `files`, `events`, `shots`, `group_enabled` identical to the cold project |
| Fresh project after the migration-field build | `analyze test-output\round3\apex54-final.json` | **0.09 s** from cache | 54 from cache; 194 round-3 shots (124 `detected_enabled: true`, 70 false); `compare-final.txt` OK |
| Round-2 project copy migrated | `analyze test-output\round3\apex54-from-round2.json` | **0.093 s** from cache | 194 shots / 124 enabled; `compare-from-round2.txt` OK; shot and event signatures equal to the fresh round-3 output (after the legacy overlap-disabled elimination fix) |

The round-2 project itself (`test-output\apex-54\apex54.json`, 54 files tagged `apex@round2`, 191
shots) is untouched by opening it; only the explicit analyze of the copy above replaced unedited
round-2 shots. Old round-2 cache entries (carrying `profile_version`, no raw payload) are misses.

### Real final project migration and sample timelines

- `test-output\round3\final\final.json` (migrated from the earlier real project): 20 total shots =
  19 Apex shots + 1 manual Valorant shot. The 19 Apex shots are 18 round-3 detector shots plus one
  kept user-disabled round-2 `Knocked down` shot (`s17`, 0-0.1 s, `profile: apex@round2`, no
  `detected_enabled`); 16 shots enabled; 1947 frames / 32.45 s; 21 events; the fetched YouTube song
  kept at 80 %.
- Sample timelines regenerated from that project (see `samples\README.md`):

| Sample | Clips | Sequence | Markers | `verify_timeline.py` |
| --- | --- | --- | --- | --- |
| `samples\mixed_premiere\borncut_timeline.xml` (Premiere, all games) | 16 (15 Apex + 1 Valorant manual) | 1947 frames (32.45 s) | 16 | PASS, 0.00 ms frame round-trip, song included |
| `samples\apex_vegas\apex-legends_timeline.xml` (VEGAS, Apex only) | 15 | 1707 frames (28.45 s) | 15 | PASS, 0.00 ms, song included |
| `samples\valorant_resolve\valorant_timeline.xml` (Resolve, Valorant only) | 1 | 240 frames (4.00 s) | 1 | PASS, 0.00 ms, song included |

  The 6 Apex files' POC round-3 cuts: 18 rows, 15 enabled, 1707 frames (matches the Apex sample).

### Renderer audio PTS-gap fix and `scripts/verify_render_sync.py`

- Chain: `atrim=start=<lead>:duration=<shot>,asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=<N*800>,asetpts=PTS-STARTPTS`.
  Hard gap compensation ≥ 15 ms fills source audio packet PTS gaps with silence at the same
  timeline position instead of collapsing later audio earlier than video; `max_soft_comp=0` and
  `first_pts=0` anchor/stabilize. Silent lavfi and music branches unchanged (`music async=0`);
  the song-mix limiter is `alimiter=limit=0.95:level=disabled:latency=1` (see limiter fix below).
- Synthetic +45 ms gap fixture: continuous 60 fps video 2.6 s with a white flash at 1.40-1.41 s;
  48 kHz stereo PCM whose packet PTS jumps +2160 samples (+45 ms) from the packet at sample 24576.
  Pre-fix: beep measured at **0.700 s** vs expected **0.745 s** (gap 2160 samples at 10176, 76800
  samples total, 96 frames, flash at frame 66). Fixed: beep moves to **0.745 s**. Covered by
  `render::tests::audio_pts_gap_is_filled_and_keeps_av_sync` (real FFmpeg; skips cleanly when no
  real ffmpeg is found).
- Real VFR ShadowPlay clip `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4`: 45.1 ms source audio
  PTS gap at 2.774 s (in the cut #189 region of the 54-DVR montage). Fixed render passes the new
  `scripts\verify_render_sync.py`.
- **Verifier reference correction (audio-offset follow-up)**: the earlier full-source
  `aresample` reference used by the verifier was wrong, not the renderer production chain: it
  collapsed sub-15 ms initial AAC packet gaps and hopped at accumulated >= 15 ms drift. A fresh
  NVENC re-render of the 124-cut project is byte-identical to the user's original (`SHA-256
  3FAD90CC58BEAECC6E278139FE5539D125F998CC8F283C91694328D0AE5EB880`, 348,510,003 bytes),
  proving deterministic renderer output. New verifier reference: raw mono 48 kHz PCM + audio
  packet PTS; per-cut expected buffer anchored at `T = start_frame * 800`; ideal leading silence
  for any gap at cut start; sub-15 ms jitter otherwise contiguous; hard-gap resync at absolute
  packet PTS (`desired = P[m] - T`, `diff = desired - emitted_pos`): `diff >= 720` pads silence to
  `desired`, `diff <= -720` trims/skips head samples (full 1024 drops packet), `|diff| < 720`
  appends contiguous. Legacy full-source reference fallback retained for exotic sources where
  `len(raw) != len(pts) * 1024`. True renderer deviations are sub-5 ms packet-PTS start artifacts
  (lead gaps < 15 ms early, overlapping packet tail late), within the 10 ms thresholds.
- `scripts/verify_render_sync.py <project.json> <montage.mp4> [--all-cuts] [--out report.txt]`
  (dev script; Python 3 + numpy + ffmpeg/ffprobe on PATH; project must be `montage_mode == "all"`):
  mirrors shot inclusion/resolve/frame math (`enabled`, raw span ≥ 0.10 s, known source, group
  enabled, `clamp_range`, `start_frame = round(start*60)`, `end_frame = round(end*60)`,
  `frames = max(1, end_frame - start_frame)`); checks output metadata, decoded frame count vs
  `sum(frames)`, full decode (`-xerror -f null -`) and audio sample count (expected `sum(frames) *
  800`; tolerance ±2 ms = 96 samples plus AAC tail padding 0..1023 samples beyond that, allowed
  diff -96..+1119 samples). Measures audio offsets by normalized cross-correlation in 0.35 s
  windows at relative offsets 0.15 / 0.40 / 0.70 / 1.00 s (plus a near-end window on the last
  cut), lags ±60 ms at 48 kHz; sign convention positive = montage audio arrives later than source
  timeline/video; outlier if |offset| > 10 ms or corr < 0.85. Measures video time mapping by PSNR of
  ~5 frames per measured cut (160x90 gray) against the expected source frame on the 60 fps slot
  grid (failure below 30 dB). Default measured cuts (`select_default_cuts`, current behavior):
  first cut, last cut, all cuts from the VFR source (`03.43.48.13`) and both sides of every
  chunk boundary for all production chunk sizes `(2, 3, 4, 6)`, in project order (all 124 cuts
  on the 124-cut project); `--all-cuts` measures every included cut. At the time of this
  audio-offset follow-up the default covered only 12-cut boundaries with **17 tests**; the final
  optimization section below extended both (`scripts/test_verify_render_sync.py` now **22
  tests**, all pass; `py_compile` clean).
- **Verification evidence (124-cut project `test-output\round3\apex54-final.json`)**:
  - Fresh NVENC re-render `test-output\round3\nvenc-recheck\borncut__youtube_1080p60_12Mbps.mp4`
    (byte-identical SHA-256 above, 348,510,003 bytes),
    `python scripts\verify_render_sync.py test-output\round3\apex54-final.json <file> --all-cuts
    --out test-output\round3\nvenc-recheck\sync-allcuts.txt`: exit 0, **PASS**, elapsed **769.7 s**
    (`sync-allcuts-time.txt`). Output 13,581/13,581 frames decoded, full decode OK, audio
    10,865,664 samples vs expected 10,864,800 (+864 AAC tail padding). Audio **495 windows, 0
    outliers**, offsets **min -4.69 / median +0.00 / max +3.31 ms**, p95(|offset|) 0.35 ms, worst
    |offset| 4.69 ms at cut 12 rel 0.150 s; corr **min 0.9638 / p10 0.9902 / median 0.9949**.
    Video PSNR **620/620** samples, 0 below 30 dB, **min 44.0 / median 47.4 dB**, best offset +0
    620/620.
  - BEFORE (old verifier on user's original, byte-identical file): `--all-cuts` exit 1, **65
    failures** = 64 audio windows failing (cuts 17, 18, 20, 21, 22, 29, 30, 70, 71, 73, 74, 101,
    102, 103, 104, 105) + cut 31 rel 0.15 corr 0.7089. AFTER (new verifier on byte-identical fresh
    file): PASS, 495 windows, 0 outliers as above. PTS-faithful diagnostic on the original: 495
    windows, 0 outliers, offsets -4.69..+3.31 ms, corr min 0.9638.
  - Default selection on the fresh 124-cut file (report
    `test-output\round3\nvenc-recheck\sync-default.txt`): PASS,
    23 measured cuts, 93 windows, 0 outliers, offsets min -4.69 / median +0.00 / max +0.00 ms,
    corr min 0.9638, PSNR 115/115 min 45.1 dB.
- Self-test on the VFR clip render (`test-output\round3\vfr-export\`):
  - Old pre-fix VFR render still **fails**: cut 2 rel 1.000 s corr **0.6499** at the gap; PSNR
    min 48.7 dB.
  - Fresh fixed render **passes** (report `test-output\round3\vfr-export\sync-pts.txt`): **PASS**,
    13 windows, 0 outliers, offsets all **+0.00 ms**, corr min **0.9876**, PSNR 15/15 min
    **48.6 dB**; cut 2 rel 1.000 s (45.1 ms gap) corr **0.9996**, offset **+0.00 ms** (the
    pre-hard-gap-resync reference gave 0.8696 / -4.35 ms). Output
    `test-output\round3\vfr-export\borncut__youtube_1080p60_12Mbps.mp4` (43,349,590 bytes / 43.3 MB,
    x264, 1 attempt, 1757 frames / 29.283 s from the 3-cut project
    `test-output\vfr-real\real-vfr.json`).

### Song-mix limiter latency fix (`latency=1`)

- **Root cause**: FFmpeg `alimiter` 5 ms lookahead (`attack=5`, 240 samples at 48 kHz) with
  `latency` default false delayed every song-mixed render by **+239 samples (+4.98 ms)**.
- **Fix**: shared `audio_mix_filter` now uses `alimiter=limit=0.95:level=disabled:latency=1`;
  tests updated.
- **Fresh mixed song render** `test-output\round3\final-recheck-music\borncut__youtube_1080p60_12Mbps.mp4`:
  48,765,216 bytes, wall 32.9 s, NVENC 1 attempt, 16 cuts / 1947 frames / 32.45 s, song 80 % + 2 s
  fade, game 100 %.
- **Fresh no-song control** `test-output\round3\final-recheck-nosong\borncut__youtube_1080p60_12Mbps.mp4`:
  48,767,985 bytes, wall 35.07 s, NVENC 1 attempt. Verifier **PASS**: 17 windows, 0 outliers,
  offsets min -4.69 / median 0 / max 0 ms, corr min 0.9896, PSNR 20/20 min 47.1 / median 48.8 dB,
  1947 frames, full decode OK.
- **Mixed vs no-song after fix**: exact **lag 0 samples** (was +239 samples / +4.98 ms before the
  fix); video stream MD5 identical `MD5=ca1ff60604365fd55be42cd17f2b9b17`; both 1947 frames /
  1,558,528 decoded samples (+928 AAC tail); mixed total RMS -23.51 vs no-song -25.99 dBFS;
  residual (song) RMS -27.09 dBFS, corr 0.9845 with the MP3 after alignment and pre-fade gain
  median 0.7938 (~80 %), fade envelope decreases to ~0.10 in the final 0.5 s; tail 0.5 s mixed
  -25.03 vs no-song -25.05 dBFS (only song fades; game stays).
- Running the game-only verifier on the mixed file alone reports 8 correlation outliers (corr min
  0.2702) with offsets still within tolerance because the song is mixed in; offset is aligned
  (lag 0) as shown by the no-song control. Evidence in `test-output\round3\final-recheck-nosong\`
  and `test-output\round3\final-recheck-music\audio-compare.txt` (+ `sync.txt`).

### Preview playback check (GUI)

Preview playback in the GUI uses Windows `MediaPlayer` on the source clip and is independent of the
FFmpeg render chain. Live check with the VFR clip: playback was smooth; the playhead advanced
**0:05 -> 0:14.99** over ~10 s and then looped to **0:05.00**; Play/Pause toggled; the video frame
rendered.

### Large-montage render (chunked pipeline)

Historical round-3 pipeline measurements (12-cut chunks, `-threads 2` per cut input); the final
tuning uses probe-selected NVDEC and per-tuning chunk sizes up to 6 cuts, see the final
optimization section below.

- **Why**: the 54-DVR round-3 project `test-output\round3\apex54-final.json` has 124 enabled shots.
  The pre-chunk single-pass attempt (124 cut inputs with `-threads 2`) failed OOM: `exit=1`,
  elapsed **12.92 s** (19.0 s wall), 627 peak threads, 6,431.4 MB peak FFmpeg working set, 1 FFmpeg
  process (`Could not allocate memory`, `get_buffer() failed`, `thread_get_buffer() failed`).
- **Chunked run (final release build)**: `BornCut-cli render test-output\round3\apex54-final.json
  --out test-output\round3\export --youtube --encoder x264` -> exit 0, x264, 1 attempt, **253.58 s**
  wall (`test-output\round3\export-render-time.txt`, `export-render.log`,
  `export-render-stats.json`). 11 sequential chunks (10 × 12 cuts + 1 × 4 cuts) then the final mux;
  14 FFmpeg processes observed (11 chunk encodes + final mux + probe/full-decode verification); no
  temp chunks or folders left in the export folder.
- **Output** `test-output\round3\export\borncut__youtube_1080p60_12Mbps.mp4`: **342,888,098 bytes**
  (342.9 MB decimal / 327.0 MiB), SHA-256
  `4CCD1AB52FB19736D913942ADBCB861D167A661B73EA15D0532149F0C07D84AB`. ffprobe: H.264 High, yuv420p,
  1920x1080, 60/1, `nb_frames=13581`, `nb_read_frames=13581`, video duration 226.35 s, video bit
  rate 11,909,207 bps (~11.91 Mbps); AAC 48 kHz stereo 197,140 bps (~197 kbps), audio duration
  226.35 s. Full decode `ffmpeg -v error -xerror -nostdin -i ... -f null -` exit 0, 0 stderr bytes
  (`decode-full.err` 0 bytes), 11.3 s; 13581 frames decoded == expected; decoded audio 10,865,664
  samples vs expected 10,864,800 (13581 × 800), diff +864 samples (+18.00 ms), accepted as AAC
  tail padding (0..1023 samples beyond ±2 ms); 0 decode errors.
- **Resources**: peak single-process FFmpeg working set **2,758.2 MB** (down from 6,431.4 MB with
  124 inputs in one pass) and peak FFmpeg threads **103** (down from 627 at `-threads 2`, ~1991 at
  auto).
- **A/V sync and time mapping (audio-offset follow-up recheck)**: fresh NVENC re-render of
  `test-output\round3\apex54-final.json` -> `test-output\round3\nvenc-recheck\borncut__youtube_1080p60_12Mbps.mp4`
  is byte-identical to the user's original (`SHA-256
  3FAD90CC58BEAECC6E278139FE5539D125F998CC8F283C91694328D0AE5EB880`, 348,510,003 bytes), proving
  deterministic renderer output. `python scripts\verify_render_sync.py
  test-output\round3\apex54-final.json
  test-output\round3\nvenc-recheck\borncut__youtube_1080p60_12Mbps.mp4 --all-cuts --out
  test-output\round3\nvenc-recheck\sync-allcuts.txt` -> exit 0 / **`RESULT: PASS`**, elapsed
  **769.7 s** (`sync-allcuts-time.txt`): 13,581/13,581 frames decoded, full decode OK, audio
  10,865,664 samples vs expected 10,864,800 (+864 AAC tail padding); **495 audio windows, 0
  outliers**, offsets min -4.69 / median +0.00 / max +3.31 ms, p95(|offset|) 0.35 ms, worst
  |offset| 4.69 ms at cut 12 rel 0.150 s; corr min 0.9638 / p10 0.9902 / median 0.9949; video PSNR
  **620/620** samples, 0 below 30 dB, min 44.0 / median 47.4 dB, best offset +0 620/620.
  - BEFORE (old verifier on the user's original, byte-identical file): `--all-cuts` exit 1, **65
    failures** = 64 audio windows failing (cuts 17, 18, 20, 21, 22, 29, 30, 70, 71, 73, 74, 101,
    102, 103, 104, 105) + cut 31 rel 0.15 corr 0.7089. AFTER (new verifier on the byte-identical
    fresh file): PASS, 495 windows, 0 outliers. PTS-faithful diagnostic on the original: 495
    windows, 0 outliers, offsets -4.69..+3.31 ms, corr min 0.9638. True renderer deviations are
    sub-5 ms packet-PTS start artifacts (lead gaps < 15 ms early, overlapping packet tail late),
    within the 10 ms thresholds.
  - Default selection on the fresh 124-cut file (report
    `test-output\round3\nvenc-recheck\sync-default.txt`): PASS,
    23 measured cuts, 93 windows, 0 outliers, offsets min -4.69 / median +0.00 / max +0.00 ms,
    corr min 0.9638, PSNR 115/115 min 45.1 dB. Default cuts at this follow-up sampled first cut,
    last cut, all VFR `03.43.48.13` cuts and both sides of every 12-cut chunk boundary, not the
    earlier 5-cut set (later extended to every production chunk size `(2, 3, 4, 6)`, which
    selects all 124 cuts; see the final optimization section).
  - The earlier x264 run's report (`test-output\round3\sync.txt`, 5 default cuts, 21 windows) was
    produced with the old full-source verifier reference and is superseded by this recheck.
- Pipeline details (chunk sizes, `-threads 2`, PCM-in-MOV chunks, ffconcat final mux) are in
  `docs/features/export.md` and `docs/integrations/ffmpeg.md`.

### Final optimization pass (2026-12-30)

Final render/analysis optimization, code commit `6fcbbf0` plus test-only `ee7176e`
(`fake_ffmpeg.rs`, no app binary change). Version stays `0.1.0`.

Test state at `b965498` (main): **191 tests pass** (borncut-core unit 150, borncut-core integration
13, borncut-gui unit 28), 0 failed; `cargo fmt --all -- --check` clean and
`cargo clippy --workspace --all-targets -- -D warnings` clean;
`scripts/test_verify_render_sync.py` **22 tests** pass (`py_compile` clean).

Final behavior summarized:

- **Decode**: render cut inputs default to NVDEC (`-hwaccel cuda -hwaccel_output_format cuda
  -threads 4`) with frames downloaded as `hwdownload,format=nv12`; a real probe decides (1-frame
  libx264 encode + NVDEC decode, 15 s timeout per step, cached per FFmpeg path). On probe failure the
  renderer falls back to bounded software decode with GPU frames off. `BORNCUT_CUDA_DECODE=1|0`
  overrides; invalid values follow the probe.
- **Chunk/thread tuning** (`RENDER_CHUNK_CUTS = 6` maximum; single pass when cuts <= the tuning
  chunk size, otherwise sequential chunks):

  | Encoder + decode | Chunk cuts H / V | Decode threads per cut input | Output threads |
  | --- | --- | --- | --- |
  | NVENC + CUDA | 6 / 4 | 4 | none |
  | NVENC + software | 4 / 3 | 8 | none |
  | x264 + CUDA | 3 / 2 | 4 | `min(12, logical CPUs)` |
  | x264 + software | 2 / 2 | 4 | `min(8, logical CPUs)` |

  NVENC has no output `-threads` flag. Chunked path: PCM-in-MOV chunks (video encoded once),
  `ffconcat` final mux with `-c:v copy` and a single AAC encode; Discord retries re-encode
  chunks and fall back NVENC → x264.
- **Filters**: GPU path filter prefix `hwdownload,format=nv12,`; scale/pad skipped when source
  dimensions equal output; vertical crop-first
  `crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920`; horizontal
  nonmatching sources keep scale/pad.
- **Priority**: below-normal FFmpeg calls (`hidden_command_below_normal`) are analysis
  video/audio scans, media/song probes (`probe_media`/`probe_audio_duration`), render chunk/mux
  (`run_plan`) and output verification (metadata probe + full decode). Normal-priority
  `hidden_command` calls are only the NVENC probe, CUDA decode probe, HUD RGB frame extraction
  (`extract_rgb_frame`) and thumbnail/preview JPEG extraction (`extract_frame`).
- **Analysis hybrid scan**: `plan_scan_workers(jobs, cuda)` uses 1 CUDA worker +
  `min(jobs-1, 2)` software workers (max 3 active) when the profile `supports_hw_decode()` (Apex
  true), the NVDEC probe (once per analyze run) succeeds and `jobs >= 2`; otherwise `jobs`
  software workers unchanged. A single stream stays software; a CUDA worker failure retries that
  file once in software unless cancelled. `default_analyze_jobs()` stays 2 (1 on fewer than 3
  logical CPUs).

#### Render benchmarks (`scripts/benchmark_render.py`)

Units: MB decimal = 1,000,000 bytes; GPU MB = MiB × 1.048576. Means of 3 OK runs unless noted;
all runs attempts = 1 (`attempts_total = 1`, `attempts_max = 1`) except dual-output.
`attempts_total` is the sum over outputs: dual-output YouTube+Vertical shows `attempts_total = 2`
with `attempts_max = 1` = two outputs × 1 attempt each, not a retry. Projects: short =
`test-output\round3\final\final.json` (16 cuts, 32.45 s); long =
`test-output\round3\apex54-final.json` (124 cuts, 226.35 s). YouTube 1920x1080 60 fps NVENC,
single output unless noted. JSON/Markdown evidence: `test-output\bench\`.

| Build / config | Runs | Wall s | Speed x | WS MB | Priv MB | GPU peak / delta MB | CPU cores | Temp / write MB | Chunk / mux / verify s | Threads | Output bytes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Short NVENC baseline (pre-opt CLI) | 3 | 26.302 (median 26.138) | 1.234 (median 1.241) | 1681.9 | 1797.5 | 1389.0 / 112.2 | 2.41 | 103.0 / 107.3 | 23.39 / 0.95 / 1.86 | 94 | 48,765,216 |
| Short NVENC optimized (earlier opt) | 3 | 13.584 | 2.390 | 666.9 | 1924.9 | 2520.8 / 1240.5 | 2.49 | 106.8 / 103.6 | 10.10 / 0.95 / 2.20 | 148 | 50,663,113 |
| Short NVENC final hardware (`6fcbbf0` dist) | 3 | 15.042 (median 15.633) | 2.168 (median 2.076) | 667.7 | 1925.9 | 2137.7 / 1245.0 | 2.37 | 106.8 / 118.2 | 11.13 / 1.07 / 2.69 | 148 | 50,663,113 |
| Short NVENC final software (`BORNCUT_CUDA_DECODE=0`) | 3 | 17.190 | 1.891 | 913.5 | 1029.9 | 920.3 / 111.1 | 4.71 | 104.8 / 104.1 | 13.27 / 1.20 / 2.46 | 78 | 49,691,129 |
| Long NVENC baseline (pre-opt CLI) | 3 | 197.010 (median 196.152) | 1.149 (median 1.154) | 2463.4 | 2579.1 | 1401.9 / 110.8 | 2.39 | 734.9 / 914.4 | 179.01 / 5.24 / 12.53 | 94 | 348,510,003 |
| Long NVENC optimized (earlier opt) | 3 | 93.438 | 2.423 | 689.4 | 2185.7 | 2759.9 / 1479.5 | 2.52 | 751.7 / 827.0 | 75.16 / 5.40 / 12.63 | 148 | 356,873,098 |
| Long NVENC final hardware (`6fcbbf0` dist) | 3 | 110.999 (median 111.639) | 2.040 (median 2.028) | 697.3 | 2189.3 | 2370.8 / 1519.4 | 2.37 | 751.7 / 925.6 | 86.11 / 6.29 / 16.90 | 148 | 356,873,098 |
| Long NVENC final software (`BORNCUT_CUDA_DECODE=0`) | 3 | 122.812 | 1.843 | 924.0 | 1039.8 | 908.4 / 108.7 | 4.89 | 764.0 / 1038.1 | 96.45 / 6.66 / 16.94 | 78 | 363,034,825 |

- Final hardware run details: runs all OK. Short run walls 13.572 / 15.633 / 15.921 s (speeds
  2.038 / 2.076 / 2.391x), stages uncovered 0.15 s; long run walls 112.191 / 109.166 / 111.639 s
  (speeds 2.018 / 2.073 / 2.028x), 25 FFmpeg child processes, stages uncovered 1.71 s. The
  machine had variable desktop background load; both speed thresholds passed on mean and median.
- Earlier optimized rows are the same tuning as final, measured before the final build; output
  sizes are byte-stable across final runs (short 50,663,113 B, long 356,873,098 B).

Long project, 1 run each (dual output and x264):

| Config | Wall s | Speed x | WS MB | Priv MB | GPU peak / delta MB | CPU cores | Temp / write MB | Chunk / mux / verify s | Threads | Outputs bytes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Dual YouTube+Vertical NVENC baseline | 529.343 | 0.428 | 5191.9 | 5326.9 | 2998.9 / 712.0 | 2.47 | 736.8 / 2095.7 | 474.90 / 12.43 / 41.03 | 237 | Vertical 349,460,730 + YouTube 348,510,003 |
| Dual YouTube+Vertical NVENC optimized (opt2) | 226.786 | 0.998 | 964.7 | 2195.0 | 2966.4 / 1473.2 | 2.48 | 772.1 / 2165.1 | 178.19 / 12.56 / 34.45 | 148 | Vertical 367,069,917 + YouTube 356,873,098 |
| x264 baseline | 392.208 | 0.577 | 2906.7 | 3114.4 | 1489.0 / 18.9 | 5.09 | 723.7 / 988.6 | 363.54 / 5.78 / 22.72 | 108 | 342,893,774 |
| x264 optimized (earlier single run, CUDA decode + CPU encode) | 221.472 | 1.022 | 979.8 | 1909.8 | 2077.2 / 796.9 | 6.83 | 736.8 / 791.3 | 201.88 / 5.37 / 13.91 | 107 | 349,423,138 |
| x264 final build (`final-long-youtube-x264`, 1 run) | 331.065 | 0.684 | 968.9 | 1905.9 | 1830.8 / 900.7 | 5.16 | 736.8 / 867.6 | 302.83 / 6.82 / 20.86 | 107 | 349,426,843 |

- Final-build x264 (`test-output\bench\final-long-youtube-x264.json` / `.md`, 1 run OK,
  `--keep-outputs`, 1 attempt): same tuning as the earlier optimized row; the slower time is
  machine-load variance (measured under background desktop load with Chrome active; the earlier
  same-tuning run at 09:24 was 221.472 s / 1.022x under lighter load). Benchmark OK = BornCut
  internal metadata + full decode verification passed; output 349,426,843 bytes (349.4 MB),
  13,581 frames / 226.35 s, 1920x1080 60 fps H.264 High yuv420p, video 12,140 kb/s, AAC 48 kHz
  stereo 197 kb/s; total CPU 1709.5 s (CLI 0.578 + FFmpeg 1708.875), 46 FFmpeg child processes,
  stages uncovered 0.56 s. Output kept at
  `%TEMP%\borncut-bench\final-long-youtube-x264\runs\run-1\borncut__youtube_1080p60_12Mbps.mp4`
  (`C:\Users\user\AppData\Local\Temp\borncut-bench\final-long-youtube-x264\runs\run-1\`).
  No separate `verify_render_sync.py` run was made on this output; no 3-run x264 mean was
  measured.
- Speed for dual-output runs is project duration / wall (two outputs rendered). Both dual runs
  have `attempts_total = 2`, `attempts_max = 1` (two outputs × 1 attempt each, not a retry).
- Earlier dual-output run before the vertical fix: 253.016 s / WS 2755.0 MB / priv 4267.8 MB;
  opt2 is the current row.
- Earlier quieter idle software long run (1 run, `BORNCUT_CUDA_DECODE=0`): 100.158 s / 2.26x,
  WS 925.9 MB, priv 1039.6 MB, GPU peak 1379.9 / delta 102.8 MB, CPU 5.46 cores, stages
  81.41 / 5.60 / 12.67 s.
- Chunk-3 software experiment (not adopted): 115.194 s / 1.965x, WS 824.0 MB, priv 938.7 MB.

Budget verdict:

- Default hardware meets working set < 1 GB (667.7–697.3 MB) and ≥ 2x realtime (final 2.040–2.168x;
  earlier optimized 2.39–2.42x), but does **not** meet ≤ 1 GB private/commit (1925.9–2189.3 MB)
  and reserves ~1.24–1.52 GB GPU delta (CUDA context/frame pools add ~1.1–1.4 GB private).
- Software (`BORNCUT_CUDA_DECODE=0`) keeps private near 1 GB (1029.9–1039.8 MB decimal ≈
  0.99 GiB, slightly over 1.000 GB decimal; most of it is the FFmpeg render process) and GPU
  ~0.11 GB, but failed ≥ 2x in the final loaded runs (1.891x short / 1.843x long; 2.26x long
  when idle earlier).
- Peak WS/private stay flat with project length under bounded chunks: hardware WS +4.4% /
  private +13.7% short→long, software WS +1.1% / private +1.0%; baseline WS +46% / private +43%.

#### Verifier chunk-size sampling and final all-cuts sync

- `scripts/verify_render_sync.py` default cut selection (`DEFAULT_CHUNK_SIZES = (2, 3, 4, 6)`)
  covers first cut, last cut, all VFR-source cuts and both sides of every chunk boundary for
  every production renderer chunk size `(2, 3, 4, 6)` (6 = NVENC+CUDA horizontal, 4 =
  NVENC+CUDA vertical / NVENC+software horizontal, 3 = NVENC+software vertical / x264+CUDA
  horizontal, 2 = x264+CUDA vertical / x264+software horizontal), unioned in project order; for
  the 124-cut project this selects all 124 cuts. `--all-cuts` still measures every included cut.
- `scripts/test_verify_render_sync.py` now has **22 tests** (added production chunk-size
  defaults, both sides of every production boundary, default equals explicit production
  override and order).
- Final 124-cut render: `test-output\round3\render-final-check\borncut__youtube_1080p60_12Mbps.mp4`,
  **356,873,098 bytes**, SHA-256
  `778A36B3348B00A6AE852462CD4CCF9467359562022F2B8325449000E292FB9F` (identical to the earlier
  `render-opt-long`), 13,581 frames, 226.35 s, video 12,406 kb/s, audio 197 kb/s.
- `verify_render_sync.py test-output\round3\apex54-final.json <file> --all-cuts` (reports
  `sync-all.txt`, `sync-all-time.txt`): exit 0, **PASS**, elapsed **1051.3 s**; 13,581/13,581
  frames decoded, full decode OK; audio 10,865,664 samples vs expected 10,864,800 (+864 AAC tail
  padding allowed); **124/124 cuts measured**; 495 audio windows, **0 outliers**; offsets min
  -4.69 / median 0.00 / max +3.31 ms, p95(|offset|) 0.35 ms, worst 4.69 ms at cut 12 rel 0.150 s;
  corr min 0.9638 / p10 0.9902 / median 0.9949; video PSNR **620/620** samples, 0 below 30 dB,
  min 44.1 / median 47.5 dB, best offset +0 620/620.
- Before/after verifier fix summary: the renderer was deterministic; the early full-source
  verifier reference was wrong (details in the audio-offset section above). Old baseline output
  `test-output\round3\nvenc-recheck\borncut__youtube_1080p60_12Mbps.mp4` (SHA-256
  `3FAD90CC58BEAECC6E278139FE5539D125F998CC8F283C91694328D0AE5EB880`, 348,510,003 bytes): the
  old verifier gave **65 failures**; the PTS-faithful verifier gives 495 windows, 0 outliers,
  PSNR 620/620 min 44.0 / median 47.4 dB. The final build's 356,873,098-byte render passes
  `--all-cuts` as recorded above.

#### Equal-bitrate quality

- Render at `--bitrate 11.715`: `test-output\round3\render-eq-bitrate\borncut__youtube_1080p60_11.71Mbps.mp4`,
  342,495,996 bytes, 13,581 frames, total 12,105 kb/s = video 11,898 kb/s (old baseline
  12,111 kb/s; 1.8% lower) + audio 197 kb/s.
- New vs old baseline, full length: VMAF **96.086827**; SSIM All **0.973263** (Y 0.971859 /
  U 0.976399 / V 0.975744); PSNR average **38.954665 dB** (min 35.318504, Y 37.855718).
- New vs source, sampled 22 cuts / 110 frames (every 6th cut + last): 0 failed, PSNR min
  **44.668** / median **48.641 dB**, best offset +0 110/110.
- Conclusion: no quality loss at ~equal (1.8% lower) video bitrate.

#### Final VFR x264 and Discord checks

- VFR x264, final build (`test-output\round3\final-vfr-x264`): 3 cuts, 1757 frames, output
  `borncut__youtube_1080p60_12Mbps.mp4` 43,473,288 bytes, render 25.9 s, explicit x264, 1
  attempt. Verifier PASS: 1757 == expected frames, full decode OK, audio 1,405,952 vs expected
  1,405,600 (+352 tail allowed), 13 windows, 0 outliers, offsets all +0.00 ms, corr min 0.9876 /
  median 0.9980, PSNR 15/15 min 48.2 / median 50.2 dB.
- Discord 19 MB, final build (`test-output\round3\final-discord`, `--discord 19 --encoder auto`):
  `borncut__discord_19MB.mp4` 17,770,292 bytes < 19,000,000 cap, 1947 frames / 32.45 s, video
  4240 kb/s, audio 130 kb/s, full decode OK. The same export produced `borncut_timeline.xml`
  118,485 bytes, YouTube 50,663,113 bytes and Vertical 49,409,393 bytes. NVENC→x264 over-cap
  fallback is covered by Rust test
  `discord_retries_over_cap_and_falls_back_from_nvenc_to_x264` (no real over-cap run was
  performed).

#### Hybrid Apex analysis

- Cold 54-DVR run, isolated `LOCALAPPDATA`, `analyze apex54-cold.json --jobs 6`: exit 0,
  **490.85 s** (vs old 634.68 s; 1.29x faster / 22.7% less time), 54 analyzed, 194 shots, 226
  events, 0 missing, 54 cache files.
- Earlier 2-file A/B: old jobs=2 27.19 s vs hybrid jobs=2 18.37 s / jobs=6 17.81 s.
- Output equivalence vs `test-output\round3\apex54-final.json`: events 226/226 identical
  signatures; shots 194/194 identical including `enabled` and `detected_enabled`; enabled 124;
  files / group_enabled / music / name / export / schema same. JSON IDs and `next_id` differ
  (fresh cold project cleared shots/events but kept `next_id` 475, so new IDs start around
  s477/e475 and `next_id` = 895) — semantics and order identical, not byte-identical IDs.
  Against `apex54.json`, shots are equal ignoring the later `detected_enabled` flag.

#### UI latency, cancel and priority probes (final build)

UIAutomation / `SendMessageTimeout` `WM_NULL`; upper bounds include ~95–110 ms click
automation/polling.

| Probe | Result |
| --- | --- |
| Render idle ping | median 0.22 ms, p95 5.51 ms, max 5.51 ms |
| Render active ping (40 samples) | median 0.22 ms / p95 0.51 ms / max 0.64 ms; 0 > 100 ms |
| Export screen open | 159.0 ms |
| Cancel render | "Export cancelled" 230.7 ms after mouse-up; FFmpeg gone 155.6 ms; temp dir removed 198.1 ms; 0 FFmpeg / temp after |
| Analysis idle ping | median 0.23 ms, p95 7.05 ms, max 7.05 ms |
| Analyze screen open | 174.3 ms |
| Analysis active ping (40 samples) | median 0.31 ms / p95 0.69 ms / max 1.00 ms; 0 > 100 ms |
| Clips → Shots tab switch | 177.7 ms (includes click automation) |
| Cancel analysis | UI busy gone 169.6 ms; FFmpeg gone 174.4 ms |
| FFmpeg child priority | `BelowNormal` during render and analysis; CLI `Normal` |
| GUI cancel requirement | ≤ 1 s met |

#### Stray `native/crates/core/pipe` fix (test-only)

`native/crates/core/tests/bin/fake_ffmpeg.rs` raw-HUD branch now `return`s after
`hud_frame(&args)`; it previously fell through to the thumbnail writer where
`fs::write("pipe:1", ...)` created the stray `native/crates/core/pipe` (NTFS ADS). Test-only
commit `ee7176e`; no app binary change; test counts unchanged.

#### Final build, Resolve kit status

- Build: `dist\` **39 files, 211,924,607 bytes**; `BornCut.exe` 5,456,896 bytes SHA-256
  `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`; `BornCut-cli.exe`
  1,655,808 bytes SHA-256
  `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`; `ffmpeg.exe` 148,234,240
  bytes. MSI rebuilt with `installer\build-msi.ps1 -SkipPackage`: `installer\out\BornCut-Setup.msi`
  **70,508,544 bytes (70.5 MB)**, SHA-256
  `22EB4DC063F71078AB69A1A3823D8E430BA618B4B580EA4A158282116D91476F`, version 0.1.0, **built
  but never executed**. Full build record: `docs/build/build-and-release.md`.
- Resolve 20.3 Free comparison kit: `scripts\benchmark_process.ps1`,
  `docs\integrations\resolve-benchmark-kit.md`, `samples\resolve_benchmark\apex54_resolve.xml`
  and `short_resolve.xml` (both `verify_timeline.py` OK). Resolve 20.3 was **never launched** and
  no Resolve settings were changed; there are no Resolve timings; results are labelled
  "Resolve 20.3 Free" and no "faster than Resolve" claim is made until measured. BornCut was
  measured beside it (NVENC final 3-run mean 110.999 s / 2.040x; x264 final-build single run
  331.065 s / 0.684x under desktop load, earlier same-tuning 221.472 s / 1.022x).

---

## 4. Timeline branch (2026-12-30, code at `e13b847`)

Branch `timeline` (code/release commit `e13b847`, parent `474df29`; base `main` `b965498`; docs commits follow) adds the montage timeline
editor; it is not merged into `main`. Still `0.1.0`. Evidence is under `test-output\timeline\`
(gitignored); consolidated end-to-end results are in `test-output\timeline\RESULTS.md`.
`main` and `dist\` are untouched; the branch release candidate is `dist-timeline\` (39 files,
212,636,114 bytes, same relative file set as `dist\`; `/dist-timeline/` is ignored by `.gitignore`
next to `/dist/`). No MSI was built or run for the branch.

### Build, tests and static checks

- `e13b847` (`GUI: keep timeline zoom steady while trimming in Fit mode`; 2 files, 122
  insertions(+), 1 deletion(-)) fixes the Fit-mode trim zoom rescale found during validation.
- `cargo test --workspace`: **281 passed, 1 ignored, 0 failed** — borncut-core unit 222 passed +
  1 ignored (`timeline_proxy::tests::real_proxy_smoke`, needs real FFmpeg), runner integration 13,
  borncut-gui unit 46. Per-module counts are in section 1.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo fmt --all -- --check`: one pre-existing unrelated diff in
  `native/crates/gui/examples/playback_probe.rs:978`; timeline-changed files are clean. Do not
  claim full-repo fmt clean.
- `scripts\test_verify_render_sync.py`: 22 tests pass. `scripts\verify_timeline.py` updated for
  the song offset (in/out shift) and checked against the VFR project below.
- Release binaries: `native\target\release\BornCut.exe` **6,150,656 bytes**, SHA-256
  `99F1C13869C208702ECF82EAFE2E179C7FCB84FD79908A0E5AD61C64A31F8550`; `BornCut-cli.exe`
  **1,672,192 bytes**, SHA-256
  `C05AEAB9B11A83ACFCCB693DA68829E1F604D8C16251043F8C93B9F0CA5405A0` (unchanged). Both are
  copied into `dist-timeline\` along with the WinUI runtime, `dist\ffmpeg.exe` and
  `assets\brand\borncut.ico`.
- `dist-timeline\` was reassembled by `test-output\timeline\assemble_dist_timeline.ps1`:
  **39 files, 212,636,114 bytes (202.8 MiB)**, same relative file set as `dist\`; 36 files are
  identical and 3 differ: `BornCut.exe` (6,150,656 B), `BornCut-cli.exe` (1,672,192 B) and
  `assets/brand/borncut.ico` (18,427 B). Icon verification **PASS**: 9 `RT_ICON` payloads in
  `dist-timeline\BornCut.exe` match `assets\brand\borncut.ico`, `RT_GROUP_ICON` has 9 entries,
  planes normalized 0→1. Release smoke: `dist-timeline\BornCut.exe work/scenario3.json` opened
  in the background and showed `3 shots, 3 included, 0:04.80` (`shots-out/release-scenario3.png`);
  `BornCut-cli --help` exits 0. Full build record: `docs\build\build-and-release.md`.
- `dist\` is untouched (`dist\BornCut.exe` SHA-256
  `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`, CLI
  `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`); `main` stays at
  `b965498`.

### Fit-mode trim zoom lock (`e13b847`)

- **Bug found during validation**: in Fit mode the fit zoom is derived from the current timeline
  duration. Extending a clip during a trim grew the duration and rescaled the fit zoom on every
  pointer move, so the dragged edge ran away: dragging to 2.0 s overshot to **2.2167 s** instead
  of 2.0 s (`px_per_sec` 196.667 → 182.122).
- **Fix**: a trim started in Fit mode records the press-time zoom in `TimelineState::zoom_lock`
  and `TimelineDrag::Trim` carries `refit_on_release`. `view_for` freezes `px_per_sec` and
  `view_start` for the gesture; release, cancel (`Esc`) and project swaps call
  `clear_zoom_lock()` to restore Fit. Trims started in a manually zoomed view are unchanged.
- **Test**: `cargo test` GUI unit test `zoom_lock_freezes_fit_zoom_during_trim_and_refits_after`
  (plus existing cancel/restore coverage). After the fix the end-to-end trim reached exactly
  2.0 s / total 5.20 s (`s70` 7.45–9.45 s).

### Render and XML evidence

| Check | Evidence | Recorded result |
| --- | --- | --- |
| Scenario-3 CLI render (3 cuts) | `test-output\timeline\scenario-render\sync.txt` | Render 4.80 s; 3 cuts / 288 frames / 4.80 s; 13 audio windows, **0 outliers**, offsets 0.00 ms, corr min 0.9382; video PSNR 15/15, min 45.7 / median 48.2 dB; **PASS** (`verify_render_sync.py --all-cuts`) |
| Mute-state renders | `out-mute*` (`scenario3-mutegame.json`, `scenario3-mutemusic.json`, `scenario3-muteall.json`) | `volumedetect`: unmuted mean -27.2 / max -5.8 dB; game muted mean -46.3 / max -30.1 dB; music muted mean -27.2 / max -6.1 dB; all muted mean -91.0 / max -91.0 dB (`RESULTS.md` §4) |
| Song-offset tone renders | `out\offset-*` (`offset0.json`, `offset2.json`, `offset3.json`; `song-tone-6s.wav` = 440 / 880 / 220 Hz segments) | offset 0 → first 0.8 s is 440 Hz; offset 2 → first 0.8 s is 880 Hz; offset 3 → first 0.8 s 880 Hz and at 1.3 s 220 Hz |
| Beat-marker render | `out-scenario-markers\sync.txt` (`scenario3-markers.json`: 3 cuts, song offset 12 s, 4 markers) | All measured offsets **0.00 ms**; PSNR 15/15, min 45.6 / median 48.4 dB; **7 music-bearing audio windows flagged** (corr 0.62–0.82 < 0.85) because `verify_render_sync.py` correlates against game audio only and has no music model. The renderer does not read markers, so this is a verifier limitation, not an A/V shift |
| VFR FCP7 XML check | `old-format-check\vfr\borncut_timeline.xml` + `vfr-timeline.json` (`work\vfr.json`) | `verify_timeline.py`: **OK** — 3 clips, sequence 1757 frames (29.29 s), 3 markers, max frame round-trip error 4.67 ms, no song |
| Old project opens | `work\ui-project.json` → `shots-out\old-project.png` | Opens in the GUI: 24 shots, 16 included, 4:46.12, missing sources shown in red |

XML export uses the stored `game_level` / `music_level` for fade math (mute flags are not applied
to XML output) and shifts the song clip `<in>/<out>` for a non-zero song offset. Manual beat
markers are never written to the XML and are not read by render or proxy audio.

### Proxy playback, media cache and runtime trace evidence

- `test-output\timeline\trace-scenario3-muteall.log`: `proxy_built build_ms=224 rendered=0
  reused=3 full_hit=false`, `proxy_open_ms 168`, `play_start pos=0.000`, `first_frame_ms 72`
  (first play) then `34` (replay), `play_end pos=4.804` then `4.800`. A fresh assembled proxy
  reused three cached per-shot segments; `shots-out/stage2-playing2.png` shows Pause at
  0:04.05 / 0:04.80.
- Debug-build runtime measurements: 220 shots — WS 280.1 MB, private 254.5 MB, `app_view_ms`
  n=40 median 38 / p95 57 / max 70 ms; 124 cuts — WS 316.7–321.7 MB, private ~299 MB,
  `app_view_ms` n=49 median 36 / p95 52 / max 59 ms. Media loads: zoomed 220-shot timeline 42
  media items (22 tile groups, 20 wave groups) in 28.45 s cold debug (`trace-stress220.log`:
  `media_done gen=8 ms=28450 tiles=22 waves=20 failed=0`); Fit view 8 items in 686 ms
  (`trace-apex54.log`: `media_done gen=3 ms=686 tiles=4 waves=4 failed=0`); cache 188 files /
  16.9 MB (bounded by `BORNCUT_TIMELINE_CACHE_MB`, default 256 MiB).
- Trace is opt-in (`BORNCUT_TIMELINE_TRACE=<path>`) and logs `app_view_ms`, pointer/hover and
  `trim_move` events, `media_request`/`media_done`, `proxy_built`, `proxy_open_ms`,
  `first_frame_ms`, `play_start`, `play_end`, `pause`, `invalidate`, `seek_request` and progress.

### End-to-end scenario (`test-output\timeline\RESULTS.md` §5)

**Method and limitation**: this Windows session rejected synthetic mouse-motion injection
(`SendInput` with `MOUSEEVENTF_MOVE` returned 0 / `ERROR_INVALID_PARAMETER` (87); `SetCursorPos`
generated no WinUI `PointerMoved` stream). A temporary handler-level pointer bridge — removed
before commit and not present in the release build — called the same canvas handlers
(`on_timeline_canvas_press` / `on_timeline_pointer_moved` / `on_timeline_release`) with real
canvas-local coordinates through the real `App`/`Project` state. Toolbar/grid buttons (`Remove
selected range`, `Undo`, `Redo`, `Export tab`, `Start export`) were invoked in the background via
UIA `InvokePattern`. **No physical mouse drag was performed**, and the final run did not move the
cursor or change foreground focus; screenshots used `PrintWindow`. Work project:
`mouse-scenario.json` (3 shots, 7 files); autosave copy `mouse-scenario-edited.json`.

1. **Start**: summary `3 shots, 3 included, 0:04.80` (`mouse-01-start.png`).
2. **Trim first clip edge** (press within 6 px of clip 1 end at 1.6 s, drag to 2.0 s): after the
   `e13b847` fix `s70` is 7.45–9.45 s and total 5.20 s exactly (`mouse-02-trim-held.png`,
   `mouse-02b-extended.png`). Before the fix this overshot to 2.2167 s.
3. **Remove middle of second clip** (range-lane drag 2.5 → 3.0 s; `Remove selected range` via
   UIA): 4 included shots — `s70` 7.45–9.45, `s71` 99.95–100.45, `s99` 100.95–101.55, `s77`
   60.2–61.8; total **4.70 s / 282 frames**; interior split `s99` has `profile = null`; `s70`
   keeps its detected range 7.45–9.05 (`mouse-03-range-held.png`, `mouse-03a-range-selected.png`,
   `mouse-03b-range-removed.png`).
4. **Reorder `s77` first** (body drag ~3.9 s → ~0.4 s): order `[s77, s70, s71, s99]`, total
   4.70 s (`mouse-04-reorder-held.png`, `mouse-05-after-reorder.png`).
5. **Undo/Redo** (UIA toolbar): Undo → `[s70, s71, s99, s77]`; Redo → `[s77, s70, s71, s99]`
   (`mouse-05b-after-undo.png`, `mouse-05c-after-redo.png`).
6. **Beat marker + align song**: double-click song row at 2.6 s adds marker
   `2.5999862288135596` at offset 0.0; drag toward first knock at 1.55 s (pointer 1.583 s, within
   8 px snap) snaps to 1.55 s and slips offset to `1.0499862288135624` while marker source time
   stays `2.5999862288135596`; chip shows `0:01.05` (`mouse-06-marker-added.png`,
   `mouse-07-marker-snap-held.png`, `mouse-08-edited.png`).
7. **GUI Export with defaults** (4 shots, 0:04.70, outputs YouTube + Vertical): `Export complete`
   (`mouse-09-export-tab.png` → `mouse-10b-export-done.png`); outputs in
   `test-output\timeline\mouse-export-out\`:
   `borncut__youtube_1080p60_12Mbps.mp4` 8,416,071 B (8.4 MB) and
   `borncut__vertical_1080x1920_60fps_12Mbps.mp4` 8,458,860 B (8.5 MB), both NVENC 1 attempt,
   H.264 60/1 fps 282 frames (1920x1080 / 1080x1920), AAC 48 kHz stereo, container duration
   **4.700000 s**.
8. **Sync verification**: GUI-exported YouTube MP4 (`mouse-export-sync.txt`) — 4/4 cuts, 9 audio
   windows, offsets min/median/max +0.00 ms, PSNR 20/20 min 45.5 / median 47.6 dB, 1 outlier
   (corr 0.8483 < 0.85, music-model limitation). Music-muted CLI render of the same edited
   project (`work/mouse-scenario-edited-gameonly.json`, `mouse-sync-render/`,
   `mouse-sync-gameonly.txt`) — **PASS**: 4 cuts, 9 windows, 0 outliers, offsets 0.00 ms, corr
   min 0.9883, PSNR 20/20 min 44.6 / median 48.5 dB.
9. **Reopen** `mouse-scenario-edited.json`: 4 shots, 4 included, 0:04.70; order `s77, s70, s71,
   s99`; chip `0:01.05`; marker persisted (`mouse-11-reopened.png`).
10. **Narrow window**: outer 936x630 (client 920x620; capture 922x623) — toolbar spans x
    1996–2860, no horizontal overlap; editor transport row visible (`mouse-12-narrow-920x620.png`).

Earlier background UIA runtime checks on the same code (before the Fit fix): mute toggle + slider
persisted to autosave and Undo restored; Export mute checkboxes stayed in sync with track-header
toggles; Next cut + 24× Next frame enabled Split → split produced 4 enabled shots / 4.8 s → Undo
restored 3; Remove excluded `s71` → Undo restored; seeded beat markers survived Remove/Undo.

### GUI evidence and automation limits

Screenshots from the timeline build are in `test-output\timeline\shots-out\` (`timeline-*`,
`mouse-01-*` through `mouse-12-*`, `release-scenario3.png`, light-theme and 920x620 captures).
Trace logs for UI runs (`trace-ui-project.log`, `trace-mouse-scenario.log`, etc.) are in
`test-output\timeline\`. Keyboard shortcuts, real mouse clicks and hover/cursor states were not
exercised end-to-end in the final run; unit tests cover shortcut/key mapping and cursor lookup.
The end-to-end run used the temporary handler-level pointer bridge described above, so its drag
results are not a substitute for a physical-mouse pass.

### Timeline known gaps

- No physical mouse drag was performed in the final end-to-end run (synthetic motion injection
  failed with `ERROR_INVALID_PARAMETER` 87; the temporary handler-level pointer bridge was removed
  before `e13b847` and is not in the release; buttons were invoked via UIA `InvokePattern`).
- High-contrast theme and 125% / 150% DPI scaling were not tested; screenshots cover dark, light
  and 920x620 narrow layouts.
- `verify_render_sync.py` has no music model; music-bearing audio windows can show low
  correlation even with 0.00 ms offsets (1 outlier on the unmuted GUI export, 7 on the marker
  test); clean PASS was obtained with music muted.
- Beat markers and knock ticks are visual guides only: no automatic beat detection, retiming or
  effects; markers are not rendered and not exported to FCP7 XML.
- FCP7 XML writes stored slider levels and does not apply mute flags.
- No MSI was built or run for `timeline` (the release is the assembled `dist-timeline\` folder);
  `installer\assets\hero.bmp` remains placeholder installer art.
- Real editor import (Premiere Pro, VEGAS Pro, DaVinci Resolve) remains untested.
- The 480x270 60 fps proxy is preview-only; exports always render from the original clips.

---

## 5. Manual GUI checklist

Screenshots in `screenshots/` (not committed). All taken from the real `BornCut.exe`.
Rows from the earlier trim-bar editor (`trim.rs`, removed in `116a67b` when the timeline card
replaced it) — including the 31–38 windowed-bar rows — are historical; timeline-branch evidence
is in section 4 and `test-output/timeline/shots-out/`.

| State | Evidence | Result |
| --- | --- | --- |
| Empty Clips tab | `01-empty.png` | Drop zone, `Add files` (Accent), `Add folder`; version footer |
| Scanning with progress + Cancel | `02-scanning.png` | `Scanning i of n: name (x%)`, progress bar, `Cancel scan` |
| Clips tab with groups and files | `03-clips.png`, `18-clips-real.png`, `22-final-clips.png` | Three game cards, counts, file rows, game box, `Add shot`; Apex shows no "No shot detector yet", Valorant does |
| Shots tab with thumbnails and editor (pre-timeline) | `04-shots.png`, `23-final-shots.png`, `25-final-shots.png` | 440 px list, 96x54 thumbnails, include checkbox, summary line, old preview + windowed trim bar (replaced by the timeline card in `116a67b`; pre-polish rows show the old `Game \| Kind \| duration` line, current shot rows use the 104 px right block) |
| Extend trim past detected range | `05-trim-extended.png` | Dragged end handle 0:54.16 → 1:11.15; detected band stays; Reset and Undo enabled; playback + Space + arrow steps |
| Export tab | `06-export.png`, `07-export-settings.png`, `21-export-song-card.png` | Montage, outputs, song card, levels, output folder, summary (pre-polish screenshots; current layout in 36) |
| Export progress and done | `08-export-progress.png`, `09-export-done.png` | `Exporting 2 of 4`, percent, bar, Cancel; Done cards YouTube 12.0 MB, Vertical 12.7 MB, Discord 16.9 MB (NVENC 1 attempt), timeline, `Open` per row |
| 220 shots stress | `10-shots-220-loading.png`, `11-shots-220.png` | 220 shots, 183 included, working set ~245 MB; list interactive while thumbnails load |
| Light theme | `12-light-clips.png`, `13-light-shots.png` | `BORNCUT_THEME=light` |
| Small window 946x633 | `14-small-shots.png`, `15-small-export.png` | Layout holds at minimum and below |
| Missing source | `16-missing-source-clips.png`, `17-error-missing-source.png` | `Missing` in red, export error InfoBar `A source file is missing` / `Restore the file or disable its shots.`, summary `2 shots have missing sources` |
| Song fetch | `19-song-fetching.png`, `20-song-ready.png` | `Starting`, progress, Cancel → `Song ready` InfoBar with duration |
| Final real project | `22-final-clips.png`, `24-final-clips.png`, `25-final-shots.png`, `26-final-export.png` | 18 shots, 14 included, 0:38.15; song; 4 tasks |
| Analyzing 4 fresh real Apex DVRs | `27-gui-analyzing.png`, `27b-gui-analyzing-shots.png`, `28-gui-analyzed.png` | `Analyzing i of n: name (x%)`, Cancel; tabs still switch; `Analysis complete` / `Analyzed 4 files and added 14 shots.` in 60.2 s |
| Cache-hit re-analysis | `29-gui-cache-hit.png` | `Analyzed 4 files and added 14 shots. 4 files from cache.` |
| GUI export done (rebuilt app) | `30-gui-export-done.png` | `Export complete`, 3 outputs 57.2 / 57.4 / 17.8 MB NVENC 1 attempt, timeline row with 14 shots and VFR note |
| Default trim view and zoom row | `31-shots-default-zoom.png` | 1.6 s shot with 5 s margins, `Zoom out` / `Zoom in` / `Whole source` + `Reset to detected` (disabled), `Detected 1:43.45 to 1:45.05` |
| Extend past detected range (windowed bar) | `32-shots-extended.png` | End handle dragged 1:45.05 -> 1:47.45 (+2.4 s); selection 4.00 s; detected band still 1:43.45-1:45.05; Reset enabled |
| Whole source view | `33-shots-whole-source.png` | `Whole source`: 1:43.45-1:47.45 within the 2:00 source |
| Small window 946x633 (polish) | `34-shots-small-window.png` | All trim controls and the shot right meta block visible |
| Light theme (polish) | `35-shots-light.png` | `BORNCUT_THEME=light`; trim zoom row |
| Export tab (polish) | `36-export.png` | Left order Montage, Outputs, Song, Levels; Song card with Big Buck Bunny title, `10:34.7`, no path; Song controls visible without scrolling |
| Clips tab (polish) | `37-clips.png` | Final project: only Apex Legends and Valorant cards, Unknown hidden; toggle next to name; `1 file, 1 shot`; header `7 files, 18 shots` |
| Edge scroll to source end | `38-edge-scroll-end.png` | Held end handle at the right edge until 2:00.36 = source duration; view panned to end; start handle, playhead and detected band hidden off-screen; selection 16.91 s |

Additional real checks performed with the GUI (scripts `scripts/ui.ps1`, `scripts/capture-window.ps1`):

- Add files / add folder → scan; analyze 6 Apex + 1 Valorant real clips (17 shots, 21 events; Valorant note shown); add shot; reorder (drag + Move up/down); toggle include; trim drag; Reset; Undo/Redo; autosave restore; save/open project; export 3 outputs + timeline with real FFmpeg and NVENC; song fetch; missing source error; closing the window.
- Polish round (2026-12-30, release GUI): trim zoom in/out (handle positions 883/966 -> 850/999 px and back), `Whole source`, end-handle drag +2.4 s, edge-hold auto-scroll to the source end (2:00.36), small window 946x633, light theme, export tab, clips tab (screenshots 31-38). The handle-arrow keyboard/Undo check on the rebuilt release GUI is recorded above (after the focus-flag follow-up).
- Startup: window appears ~0.6 s after launch; idle empty-screen working set ~113 MB; 220-shot project ~245 MB.

### Not verified / known gaps

- **Real-editor import** (Premiere Pro, VEGAS Pro, DaVinci Resolve) is UNTESTED: Resolve 20.3 is
  installed on this machine (found by folder/registry detection only), Premiere and VEGAS are not;
  none was launched. The Resolve 20.3 Free comparison kit is prepared but was never run; no
  Resolve timing exists and no faster-than-Resolve claim is made.
- **MSI install/uninstall** was not run (the MSI is built only, for `main`; no MSI exists for
  the `timeline` branch).
- **Timeline branch limits**: `timeline` is not merged into `main`; end-to-end scenario results
  are in `test-output/timeline/RESULTS.md`, but no physical mouse drag was performed in the final
  run (temporary handler-level pointer bridge removed; buttons via UIA); high-contrast theme and
  125% / 150% DPI scaling are untested; `verify_render_sync.py` models game audio only; manual
  beat markers are guides only (no automatic beat detection, retiming or effects); the 480x270
  proxy is preview-only; see section 4.
- **Windows 10** startup via the delay-load path was not exercised on a Windows 10 machine.
- **YouTube fetch** was tested with two public videos; other videos, age-restricted or members-only
  content were not tested (no cookies by design).
- **Long gaps (> 1 s) before a cut** are outside the pre-roll guarantee.
- **Legacy round-2 overlap ambiguity**: a round-2 user-disabled validated elimination that overlaps
  another enabled old-tag shot is indistinguishable from the round-2 overlap guard and is replaced
  on re-analysis; an isolated user-disabled validated elimination is kept (see
  `docs/features/clips-and-analysis.md`).
- **Hardware encoders other than NVENC** are not used.

---

Related: [[docs/features/clips-and-analysis]] | [[docs/features/export]] | [[docs/integrations/ffmpeg]] | [[docs/build/build-and-release]]
