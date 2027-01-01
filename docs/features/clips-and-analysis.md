# Clips and Analysis

The Clips tab is where files enter a project: add them, see what game BornCut thinks each one is, and optionally run the game's shot detector. All rules live in `borncut-core` (`scan.rs`, `classify.rs`, `analyze.rs`, `cache.rs`, `apex/`); the GUI and CLI only call them.

## Adding files

- **GUI**: `Add files` (multi-select video picker), `Add folder` (folder picker, non-recursive), or drop files/folders on the window. Files are added to the Clips tab; unsupported files selected explicitly are reported as skipped, as are unreadable videos. A busy panel shows `Scanning {i} of {n}: {name}` with progress and `Cancel scan`.
- **CLI**: `BornCut-cli scan <files or folders...> --project <file>`.
- `expand_inputs` (core) expands folders one level (their own files sorted by name), keeps the 15 video extensions (`mp4 mkv avi mov webm m4v wmv flv ts mts m2ts mpg mpeg 3gp ogv`), reports explicit non-video paths and missing paths. Duplicates within the selection are added once; files already in the project are left untouched.
- Each new video is probed with `ffmpeg -hide_banner -i` (duration, resolution, fps, audio presence; no ffprobe) and classified (below). The `MediaFile` stores id, absolute path, name, duration, size, width, height, measured fps, `has_audio`, `game`, `game_source`, `analyzed_by`.

## Clips tab

- `Add files`, `Add folder`, and the Song card stay above the scrolling file list. Each clip has a checkbox (checked by default); `Select all` is global and per game, with a mixed state for partial selections. Unchecked clips are excluded from analysis, timeline, preview and export, and their shots and edits are kept. Next at the bottom runs analysis for checked clips only, then opens Shots; it is disabled when nothing is checked. With no files, the list area shows `Drop videos here`.
- **Selection and batch actions**: click selects one clip; `Ctrl`+click toggles a clip; `Shift`+click selects the run from the anchor in the visible list order; `Ctrl+Shift`+click adds that run. `Ctrl+A` selects all rows of the list used last, and `Esc` or a click on empty list space clears the selection. Selected rows have an accent outline and a light accent fill. The include checkbox, the `...` menu's `Remove`, and the game choice apply to every selected clip in one undo step when the clicked row is selected; on an unselected row they affect only that row. Right-clicking a selected row keeps the selection and opens a menu with `Include` / `Exclude`, `Game`, `Add shot` (single clip only, disabled with several selected) and `Remove`, acting on the whole selection; right-clicking an unselected row selects only that row first. `Delete` removes the selected clips (one undo step restores the files, their shots and the selection), and never acts on a selection hidden in the other panel or on the Export page.
- Set the project song before or after importing videos. Use `Choose file` or enter an authorized YouTube link and press `Fetch`. Pasting a link and opening a project do not fetch it. The card shows the title and duration, `Change file`, `Remove`, fetch progress and cancellation. Export shows the same song and its `Change song` link returns to Clips. Import and analysis keep the current song.
- Counts use singular and plural: header and group meta `1 file, 1 shot` / `2 files, 2 shots`; a group's missing count reads `1 missing` / `2 missing`.
- The group `ToggleSwitch` has minimum width 0, so the game name sits directly after the switch (about 10 px). Group meta appends ` | No shot detector yet` for games without a detector and `, {n} missing` when files are missing.

## Classification

`classify_file`:

1. **Filename**: a lower-cased file name containing `apex legends` → Apex Legends; containing `valorant` → Valorant (`game_source = filename`).
2. **HUD sample** when the filename gives no answer: up to three RGB frames at 640x360 at 30 %, 50 % and 70 % of the clip time (`ffmpeg -ss <t> -frames:v 1 -vf scale=640:360 -f rawvideo -pix_fmt rgb24`), `classify_frame_rgb` looks at conservative colour regions measured on real Apex/Valorant DVRs (420/600/900/1030 px wide HUD bands etc., in `classify.rs`). Any hit sets `game_source = hud`.
3. Otherwise **Unknown** (`game_source = none`). Unknown files are kept and can be re-assigned per file.

Changing a file's game in the GUI (`Game for <file>` ComboBox) updates `file.game` (`game_source = manual`) and moves it to that group; existing shots and events stay. Group switches (`GameId::ALL` = Apex Legends, Valorant, Unknown) disable a whole group for analysis and export; disabled groups are dimmed.

## Analysis (`GameProfile`)

Each game resolves to a `GameProfile` (`detector_for(game)`):

| Game | Profile | Version | Analysis |
| --- | --- | --- | --- |
| Apex Legends | `ApexProfile` | `round3` → tag `apex@round3` (raw scan `raw1`) | HUD banner + ammo/damage detection, audio, round-3 row builder |
| Valorant | `ValorantProfile` | `feed1`, tag `valorant@feed1` | own kills from the kill feed (below) |
| Unknown | none | — | manual shots only |

`GameProfile` exposes `id()`, `game()`, `version()` (the analyzed tag suffix), `raw_version()` (cache identity of the raw scan; defaults to `version()`), `derive_cached(cached)` (re-derives output from a cached detection; `None` treats the entry as a miss) and `detect(file, ffmpeg, cancel, progress)`. For Apex, `detect` returns `DetectOutput { events, shots, raw }` where `raw: Option<Box<RawDetection>>` (`version`, `duration`, `events`, `samples: Vec<FrameScore>`, `gunfire: Vec<u16>`) is the cache-only raw scan payload (never stored in project files). `NewShot` carries `start`, `end`, `kind`, `reason`, `score`, `enabled`; `NewEvent` carries `kind` (`KnockedDown`, `Assist`, `Eliminated`), `start`, `end`, `label` (the concise kind label), `score`. `DetectError::cancelled()` marks cancellation.

`analyze_project` considers the files of the matching game in enabled groups that are not yet tagged with the profile's current version tag (`pending_files` returns the same list). Files tagged with an older tag are pending: opening a project never runs detection, and `analyze_project` only processes files when explicitly asked to analyze. Fresh files get new events and shots appended in file order; an older-tag file goes through the re-analysis policy below. A file is tagged `analyzed_by = "apex@round3"` only after a successful run; failures are listed by file name, and cancelling keeps finished files and marks the summary `cancelled`.

Analysis FFmpeg scans spawn through `proc::hidden_command_below_normal` (`CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS`) for both the Apex video scan and the audio scan, so a running analysis yields to foreground work (real child processes verified `PriorityClass=BelowNormal`). The default worker count is 2 files at a time when at least 3 logical CPUs are available, otherwise 1 (see below). With NVDEC available, a parallel run uses a hybrid worker plan (1 CUDA worker + up to 2 software workers, max 3 active) and a CUDA worker that fails on a file retries that file once in software.

### Apex Legends detector (round 3)

Source: `BornCut-poc` round 3 (`profile.json` `poc-4`, half-res PGM templates). `core/src/apex/profile.json` is the POC `poc-4` profile exactly (all thresholds and geometry, e.g. `post_multi_sec` 0.7, `continuity_quiet_sec` 1.5, `min_shot_sec` 0.8, `fight_lookback_sec` 7.5, `activity_gap_sec` 2.0, `merge_gap_sec` 0.55, `fight_gap_sec` 5.25, `pre_margin_sec` 1.4, `elim_collapse_sec` 6.5, `elim_validate_window_sec` 2.5). `PROFILE_VERSION = "round3"` and `ApexProfile::version()` is `round3` (analyzed tag `apex@round3`); `RAW_VERSION = "raw1"` and `ApexProfile::raw_version()` is `raw1`. The selection/merge/length rules are isolated in `core/src/apex/rows.rs` (`build_rows`, `finalize_rows`, `apply_max_duration`, `window_counts`, `find_engagement_index`, `find_engagement_index_bounded`, `longest_quiet_run`, `has_quiet_stretch`).

1. **Video scan** (`apex/scan.rs`): `ffmpeg -hide_banner -loglevel error -nostdin -i <file> -an -sn -vf fps=4,scale=960:540:flags=area,format=gray -f rawvideo -pix_fmt gray pipe:1` — 4 frames per second at 960x540 gray. The NVDEC backend adds `-hwaccel cuda -hwaccel_output_format cuda -threads 4` before `-i` and prefixes the filter with `hwdownload,format=nv12,`; both backends produce byte-identical 960x540 gray frames. Each frame is scored with NCC template matching for the `KNOCKED DOWN` banner, the `ELIMINATED` banner and the adjacency-gated `ASSIST` prefix over the HUD strip, plus ammo/damage HUD mask deltas in the configured ROIs (`ammo_threshold` 230, `damage_threshold` 235, event deltas 45 / 500). Progress 0 → 0.9 is `frames_processed / (duration × 4)`.
2. **Audio scan**: `ffmpeg -i <file> -vn -sn -ac 1 -ar 8000 -f s16le pipe:1` — 20 ms RMS first-difference hops become per-sample gunfire counts (`audio_diff_db` -27.0). An audio scan failure is treated as zero gunfire (video results still count). Progress 0.9 → 0.999.
3. **Raw events** (`apex/detect.rs`): above-threshold samples are grouped into raw knocked-down / assist / eliminated events with onset, end, peak scores and HUD x/y, and stored with the frame scores and gunfire array in `RawDetection` (version `raw1`). This raw layer does not depend on the row/selection rules.
4. **Row building** (`apex/rows.rs`, round-3 rules):
   - Duplicate-banner dedupe (same HUD x within `duplicate_gap_sec` 2.5 s, `duplicate_x_tol` 2 px) and elimination attachment to the latest kept own knock within `elim_collapse_sec` 6.5 s; unmatched eliminations become standalone candidates.
   - **Fight clustering**: consecutive kept own knocks merge only while the gap is within `fight_gap_sec` 5.25 s **and** no quiet stretch of at least `continuity_quiet_sec` 1.5 s (samples with no ammo event, damage event or gunfire) lies strictly between their sample indices — the quiet-gap merge split. Merged knocks form one multi-knock row.
   - **Windows**: an isolated single knock uses the short window `pre_iso_sec` 1.55 s before to `post_iso_sec` 0.05 s after onset. A multi-knock row starts at the adaptive engagement start found by `find_engagement_index_bounded` (activity within `activity_gap_sec` 2.0 s chained back at most `fight_lookback_sec` 7.5 s, then minus `pre_margin_sec` 1.4 s), **bounded** so the lookback never reaches into the previous own row (`prev_own_out / 60 + pre_margin_sec`), and ends `post_multi_sec` 0.7 s after the last knock's onset. Rows clamp to the source duration and never start before the previous own row's output frame.
   - **Minimum length**: own and validated-elimination rows shorter than `min_shot_sec` 0.8 s (48 frames at 60 fps) are extended via `extend_to_min_length`; rows that still cannot reach it are disabled (`too_short`).
   - **Assists**: separate `assist_knock` rows, disabled by default (`Assist`).
   - **Standalone eliminations**: validated when the window `[onset − elim_validate_window_sec, onset + 0.25 s]` has at least one ammo event and (at least two ammo events, or gunfire events ≥ `gunfire_events_min` 2, or at least one damage event); validated rows are enabled (`Eliminated`) unless too short, others are disabled (`Eliminated (unsupported)`).
   - **Scores**: own row `round2(1.0 + 0.5 × (knocks − 1) + 0.25 if elimination attached + 0.10 × support signals)`; validated elimination `round2(0.75 + 0.10 × support signals)`; disabled/too-short rows score 0.
   - **Overlap guard**: a validated elimination overlapping an enabled own fight is disabled, and in a chronological pass an elimination overlapping any earlier kept span is disabled (`overlap_dedup`); own fights stay enabled.
   - `finalize_rows` sorts rows by source/time and assigns 1-based `cut_id`; `apply_max_duration` can cap enabled rows chronologically (not applied by the current detector flow).
5. **Mapping to BornCut** (`map_output`): frame indices at `fps` (60) convert to seconds (`in_frame / 60`, `out_frame / 60`) and all timestamps clamp to the source duration. Kinds/labels: own fight with ≥ 2 knocks → `Fight` (`Fight (N knocks)`, with ` + elimination` when an elimination is attached) or 1 knock → `KnockedDown` (`Knocked down`, ` + elimination`); assist → `Assist` (`Assist`); elimination → `Eliminated` (`Eliminated` or `Eliminated (unsupported)`). Raw events map to `events` with `knocked_down` / `assist` / `eliminated` labels and their POC scores.

New shots are stored with `detected_in = detected_out = start/end`, `profile = "apex@round3"` and `detected_enabled = Some(enabled)` (the detector's proposed state). `MIN_SHOT_SECONDS` stays 0.10 s at the project layer: a POC row shorter than that is stored at 0.10 s (`clamp_range` keeps the minimum span). The POC's `trim=end_frame=N,setpts=N*...` render chain was **not** ported (see `docs/integrations/ffmpeg.md`); BornCut always cuts by time.

Differences from the POC output that are expected: 3 event ends clamped to the file duration, 3 POC rows of 3 frames (0.05 s, `assist_knock`, disabled) become 6 frames (0.10 s) via `MIN_SHOT_SECONDS`, and POC reason/notes strings become the concise labels above while raw events keep the POC scores. The full 54-clip comparison against `BornCut-poc\output\round3_full\events.csv` + `cuts.csv` is in `docs/testing/testing-strategy.md` (round 3): 194 shots / 124 enabled / 226 events, 0 mismatches, `COMPARE RESULT: OK (only expected differences)`.

### Valorant detector (`feed1`)

Existing included Valorant clips without an analysis tag are analyzed when the project next opens.
Manual shots are kept. In the Knock view, a single kill is **Kill** and a multi-kill shot is
**Fight**. Their timeline ticks and beat alignment use the stored frame times without the Apex
banner search. The short fight padding defaults to 1.4 s before and 0.7 s after; explicit
Shot timing values can shorten or extend a fight in either game.

`core/src/valorant/`. The game marks the feed rows that involve the recording player with a solid yellow end cap on the player's side: killer left, victim right. An own kill is a row with a left cap and no right one, own-team green after the cap and enemy red at the victim end. A death has only the right cap and a self-revive has both. Assists, teammates' kills, deaths and revives make no shots. No text, emblem, skin or sound is compared.

1. **Scan**: 4 fps, the top-right crop (`ih*8/15` x `ih*2/5`, `ih/15` from the top) scaled to 576x432, its size at 1080p. NVDEC is used like the Apex scan.
2. **One kill once**: rows are followed between samples by their white pixels (rows only move up), or by place when unreadable for at most 1 s. A row must hold 3 samples unless the clip ends first.
3. **Moment**: each row is decoded again at 60 fps; the kill time is the first frame of the row's run minus 4 frames of slide-in. A row already up on the first frame of the clip is dropped.
4. **Shots**: every kill is a `KnockedDown` event labelled `Kill` (ticks, Pick best and Sync to beat read it). Kills at most 3.0 s apart are one shot. One kill: 1.55 s before to 0.05 s after, `Kill`. Several: 1.4 s before the first to 0.7 s after the last, `Fight (N kills)`. At least 0.8 s. All start ticked.

Unlike Apex, grouping is by time alone (no gunfire or HUD activity check).

**Limits**: measured on two clips of one player at 1920x1080 (and 720p/1440p copies of them). Not covered: other aspect ratios than 16:9, colour-blind enemy colours, HDR, a changed HUD, feed hidden by settings, ability or spike kills, Deathmatch.

### Raw detection cache (`RAW_VERSION = "raw1"`)

- `DetectCache` (`core/src/cache.rs`) stores one JSON file per detected file in `%LOCALAPPDATA%\BornCut\cache\detect\<profile_id>-<hash>.json` (hash = first 32 hex characters of SHA-256 over the key). Entry fields: `path`, `size`, `mtime_ns`, `profile_id`, `raw_version`, `output`. The key is path + size + mtime in nanoseconds + profile id + `raw_version` (`raw1` for Apex). A cache JSON has top-level `raw_version: "raw1"` and `output.raw` (the `RawDetection` payload: `version`, `duration`, `events`, `samples`, `gunfire`); `output.raw` is absent from project files (`serde` default, skipped when `None`). Old round-2 entries carried `profile_version` and no raw payload, so they never match and are always misses.
- `load` re-checks every identity field against the current profile's `raw_version()` and file metadata, then calls `profile.derive_cached(output)`. For Apex that is `apex::build_detection(&raw)`, which rejects a raw payload whose `version` is not `raw1` and otherwise rebuilds shots and events from the cached raw events/support samples/gunfire using the **current** rules in `rows.rs`. So raw detection (scan + event grouping) is unchanged by selection rules: a rule-only change in `rows.rs` bumps `PROFILE_VERSION` and does not force a rescan as long as `RAW_VERSION` stays `raw1`. Changing the detector, templates, scan rates, thresholds used by the raw scan or raw event grouping requires bumping `RAW_VERSION`.
- `store` writes a temp file and renames it atomically; write errors are ignored (the cache only speeds things up), and deleting `%LOCALAPPDATA%\BornCut\cache` is always safe. Missing, unreadable, corrupt, raw-less or mismatched entries are misses.
- `analyze_project(project, ffmpeg, profile, cancel, progress, cache: Option<&DetectCache>, jobs)`:
  - `jobs == 1`: sequential; software decode.
  - `jobs > 1`: `plan_scan_workers(jobs, cuda)` chooses the worker mix. For profiles with `supports_hw_decode()` (Apex; `ValorantProfile` and `TestProfile` return false), NVDEC is probed once per analyze run (cached per FFmpeg path; `BORNCUT_CUDA_DECODE=1|0` overrides). When the probe succeeds and `jobs >= 2`: **1 CUDA video-scan worker + `min(jobs - 1, 2)` software workers (max 3 active workers)**; otherwise `jobs` software workers as before. A single stream (`jobs == 1`) always stays software because one NVDEC stream is no faster than one software stream and adds download overhead. Results are applied on the calling thread **in file order**, so ids and list order match a sequential run regardless of completion order; progress callbacks arrive on the calling thread.
  - If a CUDA worker fails on a file (and the run was not cancelled), it retries that file once in software, so NVDEC-rejected clips (e.g. 10-bit/4:2:2) still analyze with the same selection results. A cancelled CUDA failure is not retried.
  - Cache hits skip FFmpeg (they are re-derived from the raw payload) and count in `AnalyzeSummary.cache_hits`; they are also counted in `analyzed`, `shots_added`, `events_added` because their results are applied to the project.
  - Cancelling stops launching new files, waits for in-flight workers (they see the same `CancelFlag`), marks `cancelled` and keeps completed results.
- Default parallelism is `default_analyze_jobs()`: 2 files at a time when at least 3 logical CPUs are available, otherwise 1. CLI `analyze <project> [--profile auto|test] [--jobs <n>]` and GUI `analyze_worker` both use it; an explicit `--jobs <n>` overrides the count and `--jobs 1` forces the sequential path. With NVDEC available, `--jobs 2` (the default on 3+ CPUs) runs 1 CUDA + 1 software worker and `--jobs 3+` runs 1 CUDA + 2 software workers (3 active max); without NVDEC the requested `jobs` software workers run. `analyze_project` never starts more workers than there are pending files. CLI help line: `--jobs <n>  Files analyzed in parallel (default 2)`.
- Measured: the 54-DVR cold run wrote 54 `raw1` entries; a fresh scan of the same 54 files (`test-output\round3\apex54-warm.json`) analyzed in 0.168 s with `analyzed 54, added 194 shots and 226 events, 54 from cache` and identical `files`, `events`, `shots`, `group_enabled`; the fresh project `apex54-final.json` analyzed in 0.09 s from cache with 194 round-3 shots (124 `detected_enabled: true`, 70 false) and compare OK.
- Hybrid analysis measured (2026-12-30, final build): cold 54-DVR analysis took **490.85 s** vs **634.68 s** before (1.29x faster), with 194 shots / 226 events / 0 missing and 54 cache files. Compared with `test-output\round3\apex54-final.json`: 226 event signatures and 194 shots (including `enabled` and `detected_enabled`, 124 enabled) are identical, and `files`, `group_enabled`, `music`, `name`, `export` and `schema` match. JSON ids and `next_id` differ (fresh ids start at `s477`/`e475`, `next_id` 895 vs 475) because the cold project kept its `next_id`; equivalence is semantic and order-only. 2-file A/B: old jobs=2 27.19 s vs hybrid jobs=2 18.37 s and hybrid jobs=6 17.81 s.

### Re-analyzing existing projects

Opening a project never runs detection; files analyzed with an older tag (for example `apex@round2`) are simply pending until the user presses Next on Clips (or runs `BornCut-cli analyze`). When a file with an older `analyzed_by` tag is analyzed:

- **Events**: old events for that file are removed and the new events are appended.
- **Shots replaced**: only old non-manual shots from that file with `profile == old_tag`, an untouched detected range (`is_detected_range()`, i.e. `start == detected_in` and `end == detected_out` within 1e-4) and `enabled` still equal to the detector's proposed state are replaced by the new round-3 shots.
- **Shots kept**: manual shots, trimmed/extended shots, user-toggled shots, legacy/other-tag shots (no or different `profile`) and the relative order of all kept shots are preserved. A kept shot that overlaps a new detector shot is left alongside it (no reconciliation).
- **Placement**: new shots are inserted where the first removed shot was; if no old shot was removed they go after the last remaining shot of that file; fresh files append at the end as before.
- **Proposed state**: new shots store `Shot.detected_enabled: Option<bool>` (serde default, skipped when `None`; project schema stays 1) with the detector's proposed enabled state (`Some(enabled)`; manual shots have `None`). A stored value lets re-analysis tell a user toggle from the detector's default. For legacy round-2 shots without it, `legacy_proposed_enabled` computes the proposed state: `Assist` false, `Eliminated` with `unsupported` in the reason false, everything else true; plus the round-2 overlap-guard heuristic — a legacy **disabled validated elimination** whose range overlaps another enabled old-tag shot of the same file is treated as detector-disabled and replaced. An isolated user-disabled validated elimination is treated as edited and kept. **Ambiguity**: a round-2 user-disabled validated elimination that overlaps another enabled old-tag shot looks identical to the round-2 overlap guard and is replaced; round-2 projects do not record the difference.

Measured on the 54-DVR round-2 project (`test-output\apex-54\apex54.json`, copy `test-output\round3\apex54-from-round2.json`): re-analysis with the round-3 build was served from the raw cache in 0.093 s and yielded exactly 194 shots / 124 enabled, `compare_apex_events.py` OK, with shot and event signatures equal to a fresh round-3 run. In the real final project migration (`test-output\round3\final\final.json`) one user-disabled round-2 shot was kept, producing 20 shots (19 Apex including that kept old shot + 1 manual Valorant), 16 enabled, 1947 frames / 32.45 s.

## Manual shots

`Add shot` on a file row adds a manual shot of `DEFAULT_MANUAL_SHOT_SECONDS` (3.0 s, clamped to the source and to `MIN_SHOT_SECONDS`), kind `Manual`, reason `Manual shot`, enabled, `manual = true`, `profile = None`, `detected_enabled = None`. Manual shots are never touched by analysis. Unknown projects get all their shots this way; the trim editor then sets the real range.

## Removing clips

`Remove` on a file row drops that clip from the project, together with its shots and events. Ctrl+click and Shift+click select several clips; Delete removes the selection. Removal never touches the file on disk, and the other shots keep their order, trims and enabled state. One Ctrl+Z restores the clips, shots, order, trims and selection. Re-adding a file gives it a new id and no shots from before.
