# Review and trim

The Shots tab is the editing workspace: the shot list on the left (440 px), the selected shot's preview and transport on the right, and a full-width timeline card (224 px tall) below them. The timeline card is the trim editor; there is no separate trim panel. Tutorial-to-feature mapping and validation status live in `docs/features/timeline-workflows.md`.

## Shot list

- Header: `{shots} shots, {included} included, {m:ss.cc}` (included shots and their summed duration) , a `Select all visible shots` checkbox, and the source and event filters. Filters are view-only and never change inclusion. Shots from unchecked clips are hidden.
- One row per shot, in montage order: 96x54 thumbnail, title (`reason`, or the kind label when the reason is empty), a compact include checkbox (`Include {title}`), and facts beside it: the game name only when the project has several games, the precise duration (`0:01.60`, `format_clock_precise`, never shortened), `Missing` in red when the source is missing, and the source clip label (`| {source}`) in small dim text. The game shown is the current game of the source file (changing a file's game on Clips updates it).
- **Source label**: ShadowPlay names (`... YYYY.MM.DD - HH.MM.SS.xx.mp4`) show `MM.DD HH:MM` (for example `12.22 01:19`); other names show the file stem. The label is ellipsized on a narrow panel and the full file name is its tooltip.
- **Selection and batch actions**: click selects one shot and keeps it as the primary shot driving preview and timeline; `Ctrl`+click toggles; `Shift`+click selects the run from the anchor in the visible list order; `Ctrl+Shift`+click adds that run; `Ctrl+A` selects all rows of the list used last; `Esc` or a click on empty list space clears. Selected rows have an accent outline and a light accent fill. The checkbox and Star apply to every selected shot in one undo step when the clicked row is selected, otherwise only to that row. Right-clicking a row keeps a selection that contains it and opens a menu with `Include` / `Exclude`, `Star` / `Unstar`, `Remove from timeline` (the same as Delete) and `Move up` / `Move down` (disabled with several selected); right-clicking an unselected row selects only that row first. `Delete` removes the selected included shots from the timeline as today's single action, in one undo step, unless a beat marker is selected; it never acts on a hidden selection. Reorder drag, filters and playback-follow keep working. The timeline shares this one selection: selecting clips on the timeline highlights the same shots in the list, and the primary shot drives the preview.
- Thumbnails are extracted in the background (one worker, JPEG frames at the middle of the detected range, 320x180) and cached; a neutral placeholder is shown until the frame is ready. The list does not wait for them.
- **Reorder**: drag rows in the list, drag clips on the timeline, or use `Move up` / `Move down` in the editor header. Each drop records one undo step; order is free across games.
- **Include**: the checkbox toggles `enabled`. Assists start off. A shot shorter than 0.10 s, from a disabled game group, or disabled is not included. After re-analyzing an older project, kept user-disabled shots from the old detector stay in the list alongside new round-3 shots (see `docs/features/clips-and-analysis.md`).
- **Undo / Redo**: timeline toolbar `Undo` / `Redo`, or Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z; history depth 100 (trim, reorder, include toggles, split, remove, duplicate, range removal, Start/End here, reset, song offset, beat markers, levels and mutes). Opening, creating or scanning a project clears history.
- All edits autosave with the project 600 ms after the last change.

## Preview and transport

Selecting a shot in the list opens it in the editor and (for an included clip) moves the playhead to that clip's start; an excluded shot keeps the playhead and previews its source start. The preview uses the Windows `MediaPlayer` swap-chain surface on a worker thread, with an FFmpeg still (1280x720 debounced fallback) while the player loads or when it cannot open. While loading, a progress ring is shown.

- **Transport row**: `Play` / `Pause` (`Play montage` / `Pause montage`), `Previous cut`, `Previous frame` (−1), `Next frame` (+1), `Next cut`, and the time readout `{playhead} / {total}`. Clicking the preview surface also toggles play/pause. Play is disabled without FFmpeg or when the timeline has no included clips.
- **Timeline playback**: `Play` (or Space) decodes the original clips into the preview swap chain and prepares the next cuts while playing. The audio clock drives the playhead; the mix applies the game and song levels, offset and fade. The selected clip follows playback. Play at the end restarts from 0.
- Pausing keeps the last picture and swap chain. A paused seek prioritizes its target picture and defers lookahead until Play. A timeline edit reloads the montage plan; level sliders can update the mix during playback.
- Preview failures show `Couldn't prepare preview` / `Timeline preview couldn't start.` with details. Missing sources are flagged in the shot list and at export.

## Timeline card

The card is padded 8 px and stacks the 32 px toolbar, the 24 px overview strip and the 136 px canvas with 8 px row gaps (224 px total).

### Toolbar

- Left: `Split` (name `Split clip at playhead`), `Remove` (`Remove clip from timeline`), `Undo`, `Redo`, divider, `Remove range` (`Remove selected range`, enabled only with a selected range).
- Centre: `{playhead} / {total}`.
- Right: `Snap` toggle (name/tooltip `Snap to playhead and cuts`, on by default), divider, `Zoom out timeline`, `Zoom in timeline`, `Fit timeline to window`, and `More` (`More timeline actions`) overflow menu.

### Overview strip

Shows one block per included clip across the whole timeline, coloured by game (Apex warm red, Valorant teal, Unknown neutral theme colour), with the selected clip outlined, a translucent accent viewport window, and a 2 px playhead line. Drag the window to scroll; click outside it to recentre the view on that time and move the playhead/preview there.

### Canvas bands

The canvas has a fixed 164 px header column and a time area to its right. Canvas-local `y` bands (px):

| Band | Range (`y`) | Notes |
| --- | --- | --- |
| Ruler | 0-28 | Adaptive tick steps with labels kept about 64 px apart; the bottom 8 px (20-28) is the separate range-selection lane. |
| Video track | 28-90 | Clip fills (alternating accent opacity), filmstrip tiles, game-audio waveform band, knock ticks, selection outline and 3 px trim bars on the selected clip (6 px hit radius on every clip edge). |
| Song track | 94-126 | Song strip (from current offset to the earlier of song end/timeline end), song waveform, song chip (`stem · offset`), manual beat markers, hover outline, and the `Add song` button when no song is set. |
| Scrollbar | 130-136 | Track + thumb across the time area. |

- **Track headers**: `Video` and `Song` rows, each with a mute toggle (`Mute game audio` / `Mute music`), a 0-100 level slider (step 1, name `Game audio level` / `Music level`) and `{level}%`. These edit the same `project.export` fields as the Export tab's `Levels` card (`Mute` checkboxes + sliders); renders and timeline preview apply 0 when a track is muted (`effective_game_level` / `effective_music_level`). Repeated changes on the same control within 600 ms coalesce into one history entry. The FCP7 XML export writes the stored slider levels and does not apply the mute flags (see `docs/integrations/timeline-export.md`).
- **Empty song track**: an `Add song` button (tooltip `Choose a local audio file`) opens the local audio file picker (`Choose song`); Clips also offers a YouTube link with an explicit `Fetch` action.
- **Empty timeline**: shows `No shots` over the video row.

## Mouse and keyboard editing

### Seek, select, scrub

- Click or drag on the ruler (or empty canvas) to scrub the playhead; the preview follows. Clicking the ruler clears any selected beat marker.
- Click a clip body to select it; this does not move the playhead. Clicking a clip in the shot list selects it (included clips move the playhead to the clip start). The video row and the Game sound row use the same selection when clicking clips, including `Ctrl`+click to toggle, `Shift`+click for the range from the anchor in timeline order and `Ctrl+Shift`+click to add a range. A modified press that does not drag selects on release; a modified drag keeps its trim, roll or single-clip reorder meaning. Pressing an already selected clip keeps the group until release so it can be dragged; clicking it without dragging collapses to that clip; clicking empty timeline space collapses to the primary clip or none.
- All selected clips have an accent outline in the video row (one outline element per visible clip, so Fit with many narrow clips keeps the same element count). Dragging one of several selected clip bodies moves the whole selection as one block in its timeline order, clamped between the remaining clips; one Undo restores the order and selection and `Esc` cancels. Dragging the level line of a selected shot in the Game sound row changes all selected shots by the same amount (each clamped 0-200%) in one Undo step; double-clicking the line resets all selected shots to 100%. Trim, roll, Split, Start here and End here stay single-clip edits.
- Right-clicking a selected clip (or selecting an unselected one first) opens the timeline menu targeted at the whole selection: `Duplicate clip`, `Star` / `Unstar`, `Remove from timeline`, `Mute` / `Unmute` and `Reset volume` act on every selected shot in one Undo step, while `Start here`, `End here`, `Reset to detected range` and `Split at playhead` are disabled when several clips are selected. Opening the menu never drags, seeks or loses the selection. `Menu` / `Shift+F10` opens the same native menu while the timeline has focus.
- Click the overview outside the viewport window to recentre and seek there; drag the window or the scrollbar thumb to scroll.
- Scrollbar track click recentres on the pointer, then drags.

### Trim (edge drag)

- Press within 6 px of a clip edge in the video row (trim handles take priority over the body). At a shared cut the side of the pointer chooses the facing edge: left of the cut trims the earlier clip's end, at/right of it trims the later clip's start.
- Dragging changes only that edge in the source, frame-snapped to 1/60 s, clamped to the source duration and the 0.10 s minimum shot length. Included clips are packed back-to-back in project order, so later clips ripple closed automatically.
- The detected range (`detected_in`/`detected_out`) is not modified, so `Reset to detected range` can restore it. The shot gets `profile = None` (user edit) and survives re-analysis.
- With `Snap` on, the moving clip boundary snaps within 8 px to cut boundaries and the playhead (a snap that would violate the minimum length is ignored). The playhead follows the dragged edge and the preview shows the source frame at that edge.
- A trim that starts in Fit mode locks the press-time fit zoom and view for the whole drag, so the edge tracks the pointer 1:1 instead of the fit zoom rescaling on every move (previously a drag to 2.0 s overshot to 2.2167 s). On release the timeline refits to the new total; `Esc` restores the pre-gesture Fit view; trims that start zoomed keep their zoom. Regression test: `zoom_lock_freezes_fit_zoom_during_trim_and_refits_after`; end-to-end evidence: extending clip 1 from 1.6 to 2.0 s gives total 5.20 s exactly (`test-output/timeline/RESULTS.md`).
- Release records one history entry if anything changed; dragging never recentres the view.

### Start here / End here (Q / W)

- `Q` (`Start here`) trims the selected included clip's start to the playhead; `W` (`End here`) trims its end to the playhead. Both ripple later clips closed through the packed layout, record one undo step and keep the selection.
- Valid only when the playhead is strictly inside the clip leaving at least 6 frames and 0.10 s of source on both sides; at a boundary or too close to an edge the command does nothing.
- The overflow menu applies `Start here` / `End here` at the playhead; the canvas right-click menu applies them at the right-clicked time.

### Reorder

- Drag a selected clip body 4 px or more horizontally; a tinted gap placeholder of the dragged clip's width (the total width of the dragged selection for a group) and a 3 px accent insertion bar show the drop target (computed from the centres of the remaining included clips).
- Releasing over a new position moves the shot and records one undo step. Only included slots are refilled; disabled/removed shots keep their slots in the project list. Clips and knock ticks follow the new order; song beat markers stay anchored to the song.

### Split, remove, duplicate, reset

- **Split** (`Split` button, `S`, or `Split at playhead`): splits the included clip under the playhead. The left half keeps the shot id and selection; the right half gets a new id and is inserted right after it. Both halves must be at least 6 frames and 0.10 s of source; detected ranges intersect each half and both halves get `profile = None`.
- **Remove** (`Remove`, `Delete`, or `Remove from timeline`): the selected/targeted clip(s) are disabled (`enabled = false`), not deleted: they stay in the shot list and can be re-included with their checkboxes. The gap closes because included clips repack. The selection stays on the disabled shots; any active timeline proxy playback is dropped and the preview returns to the source. A multi-selection is removed in one undo step.
- **Duplicate clip** (overflow or canvas context menu, or `Ctrl+Shift+/`): inserts an enabled copy with a fresh id immediately after each original, selecting the copies (the last copy is primary); `profile = None`; one undo step.
- **Reset to detected range** (overflow or context menu): enabled when the shot's `start`/`end` differs from its stored detected range; sets `start = detected_in`, `end = detected_out` clamped to the source duration, one undo step. It does not re-enable disabled shots or undo splits.

### Remove range

- Drag in the 8 px range lane at the bottom of the ruler (`y` 20-28); drags under 2 px count as a click and clear the range. Endpoints snap to cuts/playhead within 8 px when `Snap` is on, on the 60 fps frame grid.
- The selected range is shown in the ruler lane and as a translucent accent overlay across the video and song rows with edge lines. `Remove range` (toolbar) is enabled while a range exists; `Clear range` in the menus clears it.
- Removal is one undo step and clears the range: each included clip inside the range is trimmed (head/tail overlap) or split (range strictly inside with both sides keeping at least 6 frames and 0.10 s of source), too-short results disable the shot, fully covered shots are disabled. Trimmed/split pieces get `profile = None` and intersected detected ranges; excluded shots and the song are untouched; the gap closes. The selection moves to a sensible clip at the playhead.

### Song strip, add song and beat markers

- **Add song**: when `project.music` is empty the song row shows `Add song`; it opens the local audio picker (`Choose song`). The file name, duration and audio waveform then appear in the song row; unreadable audio shows `Couldn't read this song` / `Choose an MP3, M4A, WAV or other audio file.`.
- **Slip song offset**: drag the song strip horizontally past 3 px. Moving it left starts later in the song (`offset` increases), moving right starts earlier; the offset clamps to `0..=duration`. The strip, waveform, chip and preview proxy update from the new offset; release records one undo step and invalidates the proxy. The offset is used by renders, timeline preview and FCP7 XML.
- **Detected knock ticks**: amber (`rgb(242,179,66)`) 2 px vertical ticks with a 5 px head at the top of the video row, one per `knocked_down` event inside an included clip's displayed source range (multiple per clip). They are recomputed from events + layout, never stored, and are hidden within 6 px of a clip's visible edges (so fit views of dense projects stay readable), but every knock remains a snap target.
- **Beat markers**: double-click the song row (two plain presses within 400 ms and 6 px) to add a manual marker at that time; overflow menu `Add beat marker at playhead`; right-click the canvas and choose `Add beat marker` at the clicked time. Markers are stored in song source seconds in `MusicRef.beat_markers` (sorted, clamped, deduplicated within 1/240 s, normalized on load/replace/song set), so they stay anchored to the song through edits. The selected marker is drawn in accent with a halo and diamond head.
- **Move marker (slip)**: click a marker in the song row (5 px hit radius) to select it, then drag it horizontally. The drag slips the song offset so the marker follows the pointer; with `Snap` on it locks to the nearest detected knock within 8 px (ties pick the earlier knock), showing a 1 px amber guide line across video and song rows. Release records one undo step; `Esc` during a drag restores the pre-gesture state.
- **Delete marker**: `Delete` removes a selected beat marker before it removes a selected clip; right-click a marker > `Remove beat marker`; overflow menu `Remove selected beat marker`. `Esc` with no active gesture clears the marker selection.
- Markers are guides only: they do not retime audio/video, move cuts, change renders/proxies, or appear in FCP7 XML.

### Zoom, scroll and fit

- Mouse wheel over the timeline card scrolls horizontally (80 px per notch, ignored in fit mode); Ctrl or Alt + wheel zooms around the pointer (1.25x per notch) over the overview, ruler and tracks, and around the view centre over the toolbar.
- Toolbar `Zoom in` / `Zoom out` step by 1.5x around the viewport centre; `Fit` fits the whole timeline with 8 px padding and re-engages fit mode.
- Zoom is clamped between the fit zoom and 600 px/s (for very short timelines the fit zoom may already exceed 600 px/s and is both limits); zooming out to the fit zoom snaps back to fit. Window resizes recompute the fit width. A trim gesture started in Fit mode locks the fit zoom/view until release and then refits (see Trim).

### Escape, undo and keyboard

- `Esc` cancels an active pointer gesture: restores the pre-gesture project snapshot (shots, music offset/markers, levels, mutes), range, playhead, viewport and selected marker; with no gesture it clears the list selection (Clips and Shots) and the loaded marker selection.
- Keyboard shortcuts on the Shots tab:

| Key | Action |
| --- | --- |
| `Space` | Play / pause timeline proxy (repeats ignored) |
| `Left` / `Right` | Step one frame (repeats allowed) |
| `Up` / `Down` | Previous / next cut (cut boundaries are 0 and every clip end; cuts within half a frame are skipped) |
| `S` | Split at playhead (repeats ignored) |
| `Delete` | Delete selected beat marker, else remove selected clip (repeats ignored) |
| `Q` / `W` | Start here / End here (repeats ignored) |
| `Esc` | Cancel gesture / clear marker selection (repeats ignored) |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` or `Ctrl+Shift+Z` | Redo |

While a text input is focused every shortcut is ignored, so typing and native TextBox undo/redo keep working.

## Re-analysis, recoverability and missing sources

- User edits (trim, split, duplicate, remove range) set `profile = None`; re-analysis under a newer detector tag keeps those shots as edited (see `docs/features/clips-and-analysis.md`). Manual shots are always kept.
- Removing a clip or a covered range only sets `enabled = false`; the shot keeps its fields in the project list and can be restored with its `Include` checkbox. `Reset to detected range` restores the stored detected range (clamped to the source) as an undoable edit.
- A shot whose source file no longer exists is still listed and marked `Missing` in red; its preview cannot open. Export refuses to start with the notice `A source file is missing` / `Restore the file or disable its shots.` and the affected paths under Details.

## Responsiveness with many shots

The timeline layout maps included shots to frame-exact clips once per layout change and draws only visible spans; filmstrip tiles and waveforms are requested only for visible clip portions with a 100 ms debounce and cached (`MediaCache`). Beat/knock ticks and labels are clamped to the visible time area. A 220-shot synthetic project (`test-output/timeline/work/stress220.json`) is kept for GUI checks; screenshots include `test-output/timeline/shots-out/16-220-shots.png` and `stage2-220-final.png`. Fit views hide knock ticks within 6 px of clip edges so dense cuts stay legible. The completed end-to-end scenario (trim 1.6→2.0 s to 5.20 s, range-lane removal 2.5–3.0 s, reorder + Undo/Redo, beat-marker snap to the first knock, defaults export, reopen and the narrow 920x620 client layout) is recorded in `test-output/timeline/RESULTS.md`. That run used a temporary debug-only handler-level pointer bridge plus UIA `InvokePattern` for buttons because synthetic mouse-motion injection was blocked (`SendInput` `MOUSEEVENTF_MOVE` → `ERROR_INVALID_PARAMETER` 87); no physical mouse drag was performed, so physical mouse and pointer-motion latency remain unverified end-to-end.

## Downbeats

After **Sync to beat**, strong ticks mark the planner’s downbeats on the song row. Zoom in to see the other beats. Drag a strong tick or right-click a beat and choose **Set as downbeat**. Turn **Snap** off or hold **Alt** to make a fine timing correction. The clips re-sync on release; **Esc** cancels and Undo restores the previous grid and clip ranges. The song stays in place. Manual markers remain local phase anchors in the same planner.

## Game sound

The **Game**, **Game sound**, and **Song** rows share the timeline. Click a sound block to select its shot. Drag its level line to adjust the shot from 0% to 200%; double-click the line to return to 100%. Zoom in to adjust a block under 12 px wide; such a block shows a short line only when its level is not 100% or it is muted. The trim handles at both ends of a block stay free of the level line. A muted block's line is dim. Right-click a block for **Mute**, **Unmute**, or **Reset volume**. A split or duplicate keeps the original shot's level and mute. Undo restores the entire drag in one step.

Game sound rises from the bottom of each block toward its level line. Song height is centered and follows the song slider and end fade. Muted waveforms remain a dim baseline. Preview, video export and FCP7 XML read the saved shot levels. BornCut 1.0.0 can open these projects but ignores downbeat and per-shot gain settings.

---

Related: [[docs/features/timeline-workflows]] | [[docs/features/export]] | [[docs/integrations/timeline-export]] | [[docs/reference/ui-strings]] | [[docs/reference/constants]]
