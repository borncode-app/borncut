# Editor timeline export

Beside video renders, BornCut writes an editing timeline for Premiere Pro, VEGAS Pro and DaVinci Resolve. The Export tab has an `Editor timeline` checkbox with a `Timeline app` picker (`Premiere Pro`, `VEGAS Pro`, `DaVinci Resolve`) and `Copy media beside XML`; the CLI has `export-timeline --app premiere|vegas|resolve` and `render --timeline <app>`. The XML is built from the same project shots, song and levels as the renderer, so edits made on the Shots timeline (trim, edge drag, `Start here`/`End here`, split, duplicate, reorder, range removal) and the song strip (`MusicRef.offset`) are what gets exported.

## Format

The timeline is Final Cut Pro 7 XML (`xmeml` version 5), a format all three editors import:

| App | Import path | Source |
| --- | --- | --- |
| Premiere Pro | File > Import | Adobe, "Importing XML project files from Final Cut Pro 7" (helpx.adobe.com/premiere-pro/using/importing-xml-project-files-final.html) |
| VEGAS Pro | File > Import > Final Cut Pro 7/DaVinci Resolve (*.xml) | VEGAS Pro help, "Importing and exporting projects" (cdn.borisfx.com/borisfx/Documentation/vegas/2026/en/content/topics/3-projects/importing_and_exporting_projects.htm) |
| DaVinci Resolve | File > Import > Timeline | DaVinci Resolve reference manual, "Import and Export DaVinci Resolve Timelines" |

The same XML is written for all three apps: none of the three vendors documents a different FCP7 XML dialect for this content, so the app picker only selects the note printed in the CLI and shown in the UI. No `.prproj`, `.veg` or `.drp` files are written.

**Import into the real editors was not tested** (by instruction the editors were detected only, never launched). Detection on this machine: **DaVinci Resolve 20.3** is installed (`C:\Program Files\Blackmagic Design\DaVinci Resolve`, registry `DaVinci Resolve 20.3.10006`); **Adobe Premiere Pro is not installed**; **VEGAS Pro is not installed**. So the Resolve XML is export- and structure-verified only, and the Premiere/VEGAS XMLs are verified against the schema, the reference export and vendor documentation only. A ready 124-cut Resolve timeline (`samples\resolve_benchmark\apex54_resolve.xml`, 13,581 frames / 226.35 s, plus the 16-cut `short_resolve.xml`) and the step-by-step Resolve 20.3 Free render comparison kit are in `docs/integrations/resolve-benchmark-kit.md`.

### Structure

- `<sequence>` 1920x1080, `<rate><timebase>60</timebase><ntsc>FALSE</ntsc></rate>`, timecode 00:00:00:00 NDF, duration in frames. This matches what the app renders (60/1), not the 60000/1001 NTSC rate used by the VEGAS reference `pexpex.xml`. The exporter never changes rate per app.
- **Video track** (one track): one `<clipitem>` per included shot in project/review order (the same order the renderer uses), full source `<duration>` in 60 fps frames, `<start>/<end>` on the timeline, `<in>/<out>` in the source. The clip name is `<reason/shot name> - <game>`. Cuts reference the original full clips — never a rendered or intermediate file. Included clips are packed back-to-back, so trimmed/split/removed ranges have no gaps.
- **Game audio**: two mono audio tracks (source channel 1 and channel 2) with linked clipitems at the same in/out, `<file id="..."/>` referencing the video's file element, `sourcetrack` audio trackindex 1/2, and an `Audio Levels` filter carrying `game_level` (0-100 mapped to 0.0-1.0), or 0 when the game audio is muted.
- **Song** (when the project has one): its own two mono audio tracks `clipitem-m1` / `clipitem-m2`, source `<duration>` equal to the full song length, `<start> 0`, `<in>` = `round(offset x 60)` frames into the song (clamped so at least one source frame remains), `<out>` = `<in>` + clip frames, and `<end>` = clip frames = `min(remaining source frames after the in-point, sequence frames)`. `Audio Levels` carries `music_level`, or 0 when the song is muted; when the fade is at least 3 frames, two keyframes set the level at `<out> - fade_frames` and `0` at `<out>`, where `fade_frames = round(min(2 s, remaining song after the in-point / 2) x 60)` capped to the clip frames. A long song is visibly trimmed, a shorter song simply ends, and a non-zero offset starts later in the song; it is never looped.
- **Markers**: one `<marker>` per included shot at its timeline position (`<in>` = first timeline frame, `<out>` = -1) named `<reason> - <game>` with `<comment>Game: ...; Kind: ...; Source: ...; In: ... s; Out: ... s</comment>`. Sequence markers come only from shots: manual song beat markers (`MusicRef.beat_markers`) and detected knock ticks are timeline guides and are **not** written to the XML.
- **Disabled shots** (unchecked shots, assists left off, disabled groups, removed clips, shots removed by range removal) are not written. Turning a group off removes its shots from the timeline.
- `<link>` groups tie the video clipitem and its two audio clipitems together (`groupindex`).

### How timeline edits appear in the XML

| Edit on the Shots timeline | Effect in the XML |
| --- | --- |
| Edge drag trim, `Start here` / `End here` (Q / W) | Clip `<in>/<out>` and `<start>/<end>` change to the new source/timeline range; clip name and sequence marker follow; later clips move earlier. |
| Reorder (drag / Move up / Move down) | Included clipitems and their sequence markers appear in the new order. |
| Split at playhead (`Split` / `S`) | Two adjacent clipitems from the same source (the new right half gets a new shot id) and two sequence markers. |
| Duplicate clip | Extra clipitem with a new shot id immediately after the original, plus its own sequence marker. |
| Remove clip (`Remove` / `Delete`) | Shot is disabled and omitted; the following clips close the gap on the timeline. |
| Remove range | Head/tail clips are trimmed, an interior range yields two clipitems, fully covered or too-short pieces are disabled/omitted; remaining clips repack. |
| Drag the song strip | Song `<in>/<out>` move into the source by the offset and the fade keyframes move with them; `<start>` stays 0. |
| Track mute toggles (`Mute game audio` / `Mute music`) | The muted track keeps its clips and is written with `Audio Levels` 0. |
| Manual song beat markers / knock ticks | No XML change (not exported). |

Split, duplicate and range-removal pieces get `profile = None`, so re-analysis under a newer detector tag keeps the XML layout stable until the user edits it again.

### File URLs

`<pathurl>` is `file://localhost/` + the absolute path with `/` separators, each path segment percent-encoded as UTF-8 (RFC 3986 unreserved characters `A-Z a-z 0-9 - . _ ~` stay literal; everything else becomes `%XX`). This covers spaces (`%20`), `#` (`%23`), `%` (`%25`), Thai and other non-ASCII text, and drive letters (`file://localhost/D:/...`). `&`, `'`, `(`, `)`, `+`, `,`, `;`, `=` are encoded too. The first clipitem for a source carries the full `<file>` element; later clips from the same source reference it by id (standard FCP7 XML, also how `pexpex.xml` is laid out for many clips).

### Missing sources

If any included shot references a missing file, the export stops before writing anything and returns "Source file is missing: <name>" with the path under Details. The GUI flags missing sources in the summary and blocks Export.

### Copy media beside the XML

With "Copy media beside XML" (CLI `--copy-media`) the used original clips and the song are copied into `<xml folder>/<xml stem>_media/`, and the XML points at the copies. The UI shows the size first (`Copy size: …`) and the core checks free space (needed bytes + 20 MB) before copying, reporting the required and available space when it does not fit. Copies stream in chunks, report progress and cancel, are verified for size, and are removed on failure or cancel. The originals are never modified. Copying real DVRs copies the full original files (e.g. 0.9 GB each), because the XML always references full-length sources.

### Reference comparison: `pexpex.xml`

`pexpex.xml` (VEGAS Pro export, read-only reference) has 2 video tracks with stacked alternative takes (56 raw Apex video items for 53 unique slots), 6 audio tracks, `60000/1001` with `ntsc TRUE`, extensive app-specific `<appspecificdata>`, and 328 clips each with a full `<file>` block. BornCut's output is deliberately simpler: one video track of selected shots, two mono game audio tracks + two mono song tracks, `60/1` `ntsc FALSE`, one `<file>` per used source, markers. It keeps the parts all three editors consume (`xmeml v5`, `sequence/media/video|audio/track/clipitem/file/link`, `Audio Levels`) and drops transitions, labels and VEGAS-specific data.

## Time mapping and variable frame rate

Frames are `round(seconds * 60)` everywhere: the same seconds→frame mapping used by render cutting, thumbnails, preview and trim. A cut at 103.45 s becomes frame 6207 on a 60 fps source and round-trips to 103.450 s (0 ms error in the sample exports).

ShadowPlay clips are variable frame rate. Measured on six Apex DVRs with `ffprobe` (development tool only):

| Clip | r_frame_rate | avg_frame_rate | frames | duration | duration×60 − frames |
| --- | --- | --- | --- | --- | --- |
| 2026.12.22 - 01.19.35.02 | 60/1 | 59.9998 | 7222 | 120.361 s | −0.32 frames (5 ms) |
| 2026.12.22 - 04.03.54.13 | 60/1 | 59.9990 | 7217 | 120.278 s | −0.33 frames (5 ms) |
| 2026.12.22 - 23.25.03.24 | 60/1 | 59.9994 | 7205 | 120.078 s | −0.32 frames (5 ms) |
| 2026.12.22 - 23.54.35.26 | 60/1 | 60.0005 | 7202 | 120.032 s | −0.07 frames (1 ms) |
| 2026.12.22 - 23.56.14.27 | 60/1 | 59.8327 | 5941 | 99.312 s | +17.75 frames (296 ms) |
| 2026.12.23 - 00.04.05.28 | 60/1 | 59.9999 | 7220 | 120.332 s | −0.10 frames (2 ms) |
| 2026.12.27 - 03.43.48.13 | 240/1 | 52.735 | 2178 | 41.282 s span | gap up to 0.4907 s |

- The first four and the sixth are effectively constant 60 fps (≤ 6 ms drift over two minutes): frame-index cuts are safe there.
- `23.56.14.27` averages 59.83 fps (5941 frames over 99.31 s). At 60 s a frame-index cut using the average rate differs from a time cut by about 0.17 s (10 frames); BornCut's FFmpeg time-based cut, preview, thumbnails and trim all use seconds, so they stay accurate, and the timeline export reports the clip as not 60 fps.
- `03.43.48.13` has 75 frame gaps over 20 ms, 12 over 100 ms and a largest gap of 0.4907 s (see `docs/integrations/ffmpeg.md`). Frame-count cuts would drop 0.49 s of real time and desynchronise audio; BornCut never does that.

`TimelineReport.vfr_clips` lists every used clip whose measured average fps differs from 60 by more than 0.05 (read from `ffmpeg -i` and stored on the file when scanned), and the CLI prints "Note: <clip> is not 60 fps; cuts may need checking in the editor." Editors decide how to conform VFR sources; if one maps declared-60 fps frame numbers through the clip's average rate instead of timestamps, cuts on such a clip can land later by up to the percentages above. This is reported, not hidden; no pre-rendered or conformed intermediates are written because cuts must reference the originals.

Timeline-branch VFR check: `test-output\timeline\work\vfr.json` (three shots over `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4`) exported a Resolve XML at `test-output\timeline\old-format-check\vfr\borncut_timeline.xml` with 3 clips (`clipitem-v-s1..s3`), 1757 sequence frames, 3 sequence markers and max frame round-trip error 4.67 ms. The same check loads a project file without the newer optional fields (`beat_markers`, `game_muted`, `music_muted`) using their serde defaults.

## Sample exports (real clips)

Three ready timelines built from real Apex DVRs and one Valorant DVR (`test-output\round3\final\final.json`, the round-3 project: 16 included shots, 1947 frames / 32.45 s, the fetched song included; regenerated on 2026-12-30):

| Sample | Path | Shots | Sequence | Notes |
| --- | --- | --- | --- | --- |
| Mixed games, Premiere Pro | `samples\mixed_premiere\borncut_timeline.xml` | 16 (15 Apex + 1 Valorant manual) | 1947 frames (32.45 s) | 7 source clips (16 clipitems), song included with fade, 16 markers, VFR note for `23.56.14.27` (59.82 fps) |
| Apex only, VEGAS Pro | `samples\apex_vegas\apex-legends_timeline.xml` | 15 | 1707 frames (28.45 s) | song included, 15 markers |
| Valorant only, DaVinci Resolve | `samples\valorant_resolve\valorant_timeline.xml` | 1 | 240 frames (4.00 s) | song included, 1 marker |

All three pass `scripts/verify_timeline.py` with max frame round-trip error 0.00 ms; the 6 Apex files' POC round-3 cuts (18 rows, 15 enabled) match the 1707 frames. Per-game mode was exercised on the earlier round-2 project (`test-output\final\pergame\`: `apex-legends_timeline.xml` 13 clips / 2049 frames, `valorant_timeline.xml` 1 clip / 240 frames). `scripts/verify_timeline.py <xml> <project.json> [--mode ...] [--game ...]` re-checks every clip's frame round-trip, source URL, linked audio, markers, sequence length and the song fade; all three round-3 samples and the earlier per-game files pass ("max frame round-trip error 0.00 ms"). Copy-media was verified separately (`test-output\ui-export\music-out2`): XML points into `borncut_timeline_media\`, originals and the song are byte-identical copies and the URL for `test song #1 (tone).mp3` is encoded `%20`, `%23` and all.

## Known limitations

- Actual import into Premiere Pro, VEGAS Pro and DaVinci Resolve is untested.
- The FCP7 XML importer in each editor may apply its own audio downmix/level interpretation of the two mono tracks; the levels written are the same `Audio Levels` values used by the reference export (`Audio Levels`, parameter `Level`, 0.0–1.0 scale for game track; music level as a keyframed value).
- A muted track is written at level 0, so the slider level behind the mute is not carried into the editor.
- Manual song beat markers and detected knock ticks are timeline guides only: no markers, retiming or audio/video effects are derived from them, and they are not exported. Manual beat markers survive save/load in the project JSON (`MusicRef.beat_markers`).
- Only cuts are exported: no transitions, titles, colour, speed changes or overlays, and only one video track (game audio + song on their own two-channel tracks); this aligns with the montage renderer, which only cuts.
- VFR clips rely on the editor's conform (see above).
