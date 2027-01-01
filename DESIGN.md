# BornCut: Design System

This document records the UI design of **BornCut** (v0.1.0), a native WinUI 3 app for Windows 10 and 11.
It follows BornCompress (`discord-video-compressor/DESIGN.md`): the same Fluent look, Mica surface,
system Accent button and system light/dark theme.

Source of truth in code:

| What | Where |
| --- | --- |
| Main window, toolbar, tabs, Exporting/Done screens, InfoBars | `native/crates/gui/src/main.rs` |
| Clips tab (groups, file rows, empty state, busy panel) | `native/crates/gui/src/clips.rs` |
| Shots tab (vertical layout: shot list + editor, timeline card, shot editor) | `native/crates/gui/src/shots.rs` |
| Montage timeline (toolbar, overview strip, range lane, track canvas, knock/beat markers, trim/reorder/song offset, lazy media, proxy playback transport, trace) | `native/crates/gui/src/timeline.rs` |
| Compact preview surface, source/proxy player state, preparation status overlay | `native/crates/gui/src/preview.rs` |
| WMF frame-server preview player (single source at a time; cached proxy for montage playback) | `native/crates/gui/src/player.rs` |
| Export tab (montage, outputs, levels, song, output folder, summary) | `native/crates/gui/src/export.rs` |
| App icon / window icon | `assets/brand/borncut.ico` (monochrome silver/graphite brand mark, see `assets/brand/README.md`), embedded by `native/crates/gui/build.rs` |
| Installer screens | `installer/Ui.wxs`; artwork `installer/assets/hero.bmp` (placeholder, 370x142) |

---

## Brand

`assets/brand/` is the BornCut brand kit: an upright three-tier monochrome silver/graphite
triangle mark (apex triangle on top, middle and base trapezoids below, split by two transparent
cuts sloping slightly down to the right, slim contrasting rims) and a two-tone `BornCut` vector
lockup (original Born outlines and `C`, custom matching `u` and `t`). `borncut.ico` is the
embedded app/window icon; `borncut-logo` is for dark backgrounds, `borncut-light` for light
backgrounds. `assets/brand/README.md` documents the files, palette and construction.
`installer/assets/hero.bmp` is still generated placeholder art (dark navy to band blue, white
cut marks, "BornCut" wordmark) and is separate from the app icon.

---

## 1. Direction

A small desktop utility that looks like it shipped with Windows: one window, Fluent controls, Mica
surface, system light/dark theme.

Rules that keep it out of the "generated template" look:

- No painted card surrogates around every group; cards appear only where a region needs a boundary
  (Clips group cards, the busy panel, the shot editor, the timeline card, Export settings cards, Done
  result cards):
  `CardBackground` fill, `CardStroke` border, 8 px radius, 12 px padding (timeline card padding 8).
- One Accent button per screen section for the primary action (`Add files`, `Analyze shots`, `Export`,
  `Fetch`, `Open folder`).
- No taglines, helper paragraphs, subtitles or descriptions repeating the control labels.
- No decorative icons, status dots, badges, onboarding or entrance animations.
- Every state lives in the same window; Exporting and Done replace the tabs in place.
- Real product data only (file counts, durations, sizes, levels, percents, song title).

---

## 2. Colour and Theme

| Role | Token / mechanism |
| --- | --- |
| Window surface | `WindowVisuals::backdrop(SystemBackdrop::Mica)` |
| Drag-over feedback | Clips body `ThemeBrush::CardBackground` while a file drag is over the window |
| Primary text | `ThemeBrush::PrimaryText` (WinUI default foreground) |
| Secondary text (counts, meta, durations) | Primary text at `opacity(0.72)` |
| Disabled group body | `opacity(0.55)` |
| Empty states / placeholders | `opacity(0.6)` to `0.72` |
| Primary action | `ButtonStyle::Accent` |
| Secondary action | Default WinUI `Button` |
| Quiet action (`Add shot`, `Analyze shots`, `Move up`, `Move down`, `Remove`, `Add song`, timeline text buttons `Split` / `Remove` / `Undo` / `Redo` / `Remove range`, timeline icon buttons, shot editor `Play` / `Pause` and cut/frame step buttons) | `ButtonStyle::Subtle` |
| Missing source / failure | `ThemeBrush::SystemCritical` on the meta line; InfoBar `InfoBarSeverity::Error` |
| Errors / notices | WinUI `InfoBar` (Error, Warning, Success, Informational) with a collapsed `Details` Expander for raw output |
| Progress | WinUI `ProgressBar` (determinate from real percent; indeterminate while an encoder probe or step has no percent) and `ProgressRing` while the montage preview prepares |
| Timeline card | `CardBackground` + `CardStroke`, 8 px radius, padding 8, fixed 224 px height |
| Timeline toolbar | Subtle text buttons (28 px high, 12 px label) and 32x32 Subtle icon buttons (`FontIcon` 16 px); enabled label/icon `PrimaryText` 1.0, disabled `PrimaryText` 0.42 over the same Subtle shape; dividers 1x18 px `CardStroke` with 4 px margins; centre time Consolas 12 px `PrimaryText` 0.9; `Snap` is a WinUI `ToggleButton` (magnet glyph `E8B0` + `Snap`, default WinUI checked state = accent); `More` overflow and canvas right-click open the native `Menu` with system disabled-item styling |
| Timeline overview | container `PrimaryText` 0.07, radius 4 (time area only); blocks 16 px high at y 4, radius 3: Apex `rgb(214,83,63)`, Valorant `rgb(20,150,145)`, Unknown `PrimaryText` gray; opacity unselected 0.68 / 0.72 / 0.38, selected 0.92 / 0.94 / 0.64 + 1 px `PrimaryText` outline (0.95); 2 px trailing gap when room, minimum 2 px width; window frame `Accent` fill 0.10 + 1.5 px `Accent` border, radius 4, minimum 3 px wide; playhead 2 px `PrimaryText` 0.95 |
| Timeline tracks | track bands `PrimaryText` 0.055, radius 3; clip fills `Accent` 0.22 / 0.30 alternating, radius 2; unselected outline 1 px `CardStroke` (radius 2), selected outline 2 px `Accent` (radius 3), trim handles 3 px `PrimaryText` 0.90; hover outline 1 px `PrimaryText` 0.35, hovered trim edge 3 px `Accent` 0.90; clip waveform bars `PrimaryText` 0.65; song fill `Accent` 0.35 (radius 3) with hover outline 1 px `PrimaryText` 0.35; song waveform bars `PrimaryText` 0.70; song name chip `CardBackground` + 1 px `CardStroke`, radius 4, text `PrimaryText` 0.95; reorder preview gap `Accent` 0.18 + 3 px `Accent` insertion bar; empty `No shots` label 13 px `PrimaryText` 0.6 |
| Timeline range lane + ruler | range lane `PrimaryText` 0.07, hover `Accent` 0.18, selection `Accent` 0.42 + 1 px `Accent` edges; selected range across video and song tracks `Accent` 0.16 + 1 px `Accent` edges; ruler ticks `PrimaryText` 0.35, labels 10 px `PrimaryText` 0.8; playhead 2 px `PrimaryText` 0.95 |
| Timeline knock + beat markers | knock ticks `rgb(242,179,66)`: 2 px line at 0.94 across the video row + 5x5 px head at its top; snapped knock 3 px at 1.0 (plus 1 px `rgb(242,179,66)` guide at 0.9 across video and song); beat markers: unselected 2 px `PrimaryText` 0.90 line over 4 px `CardBackground` 0.90 halo + 8 px `◆` head `PrimaryText` 0.95; selected 3 px `Accent` line over 5 px `Accent` 0.35 halo + `Accent` `◆` |
| Timeline header column | opaque `CardBackground` + `PrimaryText` 0.035 tint (radius 3); labels 11 px `PrimaryText` 0.72; level percent 9 px `PrimaryText` 0.72; mute `ToggleButton` 24x24 (default WinUI checked state; glyph `E74F` volume / `E767` muted, 12 px `PrimaryText`); level `Slider` 52 px wide; divider 1 px `CardStroke` |
| Timeline scrollbar | track `PrimaryText` 0.12, thumb `PrimaryText` 0.5, 6 px tall, radius 3 |

`BORNCUT_THEME=light|dark` is a hidden QA override for screenshots (same idea as `BORNCOMPRESS_THEME`);
normal runs follow the Windows theme (`WindowTheme::System`).

---

## 3. Typography

| Role | Style |
| --- | --- |
| UI text | System font (Segoe UI Variable) |
| Exporting / Done headings | 20 px semibold; exporting percent 30 px semibold |
| Tab/count line, toolbar buttons | 14 px |
| Card titles (`Apex Legends`, shot title) | 16 px semibold |
| Shot list title | 14 px semibold, character ellipsis |
| Meta lines (`6 files, 17 shots`, `0:41.31 \| 264.0 MB`) | 12 px, 72% opacity, character ellipsis |
| Buttons and labels | Default control size |
| Details | 12 px, 72% opacity, wrapped, selectable |
| Timeline toolbar | Text buttons 12 px; centre time `m:ss.cc / m:ss.cc` in Consolas 12 px, 0.9 opacity; `Snap` label 12 px |
| Timeline labels | Ruler labels 10 px (0.8); track header labels and song chip 11 px; level percent 9 px (0.72); overlay status and shot editor transport time 12 px |

Times are `m:ss.cc` (`format_clock_precise`); durations in summaries `m:ss.cc`; sizes use decimal
units (`1.0 MB` = 1,000,000 bytes, matching BornCompress).

---

## 4. Layout and States

- **Timeline audio:** Game carries pictures and knock ticks. Game sound and Song have separate
  headers and waveforms. Waveform heights follow the mix level, and a muted waveform is a dim
  baseline. Game sound rises from the bottom toward each block's adjustable level line;
  Song remains centered. Song downbeats are
  short accent ticks; other detected beats use shorter, faint ticks.

- **Loading:** center the horizontal BornCut lockup in the body. Use the dark or light
  artwork to match the background, including the system background in high contrast.
  The media loading stack reserves a 72 px banner slot above the existing progress controls.

- **Window**: `1180 x 780`, minimum `920 x 620`, resizable. Mica backdrop, app icon and title `BornCut`
  in the title bar. No custom title bar chrome.
- **Toolbar** (Main screen only): project name (`Untitled project` until saved), `New`, `Open`, `Save`
  as text buttons.
- **InfoBars** above the content: errors (red) first, then a notice (success / info / warning) with its
  optional action button (`Details` expander when there is raw output).
- **Footer**: version `v0.1.0` at the bottom left, 12 px, 60% opacity.
- **Clips tab**
  - A pinned count and action row with `Add files` (Accent), `Add folder`, and `Analyze shots`,
    followed by the Song card above the scrolling clip list. The empty list displays `Drop videos here`.
  - **Song**: `Choose file` (or `Change file`), `YouTube link` and `Fetch`; title and duration,
    `Remove`, and fetch progress and `Cancel` as applicable. Export shows the same summary with `Change song`.
  - A busy panel card while scanning or analyzing: label + percent text
    (`Analyzing 3 of 6: name`) + `ProgressBar` + `Cancel scan` / `Cancel analysis`.
    Game cards in order **Apex Legends**, **Valorant**, **Unknown**, rendered only when the group has
    files: zero-minimum-width `ToggleSwitch` + game name, then meta `{files}, {shots}` in singular or
    plural (`1 file, 1 shot`, `2 files, 2 shots`; plus `, 1 missing` and ` | No shot detector yet` when
    they apply). Inside, one row per file: name (full path tooltip) + meta (`0:41.31 | 264.0 MB`,
    `| Missing` in red), a game `ComboBox`, and a Subtle `Add shot` button. A disabled group dims its
    file rows. There are no empty-group cards or empty-group message.
  - Unknown files are not rejected; game can always be changed per file.
- **Shots tab**: vertical grid — top row `[440 px list | star editor]` (14 px gap), 10 px gap, then the
  full-width timeline card. Must fit the 920x620 minimum window (the top row shrinks; the preview stays
  visible).
  - Left header: `18 shots, 14 included, 0:38.15` summary (13 px, 72% opacity) and `Analyze shots` on
    the right. Below, the `ListView` of rows: 96x54 thumbnail (rounded 4 px, neutral placeholder until
    extracted), title (shot name, or kind label when the reason is empty; 14 px semibold, character
    ellipsis), compact include checkbox (minimum width 0, accessible name `Include {title}`), and a
    fixed 104 px right block stacking game name, precise duration (`0:01.60`) and `Missing` in red
    when the source is missing (12 px, 72% opacity). Game and duration are never ellipsized; the kind
    is not repeated as a separate line. Rows drag-reorder; the ListView is single-selection.
  - Empty: card `No shots yet` / `Add shots from Clips or run Analyze shots.` (the only instructional
    line in the app, shown only when the list is empty).
  - Right: the shot editor card. Header: shot title (16 px semibold), `Game | source file`, and
    `Move up` / `Move down` on the right (keyboard/button alternative to dragging). Body: preview surface
    (16:9, letterboxed black) and a transport row: Subtle `Play` / `Pause` button with icon + 12 px
    label, 28 px high (accessible `Play montage` / `Pause montage`; enabled when FFmpeg is present and
    the timeline has clips; toggles playback or cancels pending preparation), 28x28 Subtle `Previous
    cut` (`E892`), `−1` (`Previous frame`), `+1` (`Next frame`) and `Next cut` (`E893`) buttons, then
    the precise `m:ss.cc / m:ss.cc` time label (12 px, 72% opacity). While preparing, a centred overlay
    shows a `ProgressRing` + 12 px status text (`Preparing preview…`, `Preparing preview 3/16`, `Mixing
    audio`, `Opening preview`). No per-shot trim bar, zoom row, detected range row or Move controls other
    than the header. With no selection: `Select a shot` centered.
- **Timeline card** (`timeline.rs`): full-width card below the Shots top row; padding 8, radius 8, fixed
  224 px height = `8 + 32 toolbar + 8 + 24 overview + 8 + 136 canvas + 8`. Inner `Grid` rows: toolbar 32
  (row 0), overview 24 (row 1), canvas 136 (row 2); each in its own row, row spacing 8.
  - Toolbar: `Grid` columns `[1*, Auto, 1*]`. Left group (4 px spacing): Subtle text buttons `Split`,
    `Remove`, `Undo`, `Redo`, a 1x18 px `CardStroke` divider, `Remove range` (28 px high, 12 px labels).
    Centre: `m:ss.cc / m:ss.cc` (Consolas 12 px, `PrimaryText` 0.9). Right group: `Snap` toggle
    (`ToggleButton`: magnet glyph `E8B0` + `Snap`, 28 px high; default on, session-only, not saved in
    the project), divider, 32x32 Subtle icon buttons Zoom out (`E71F`), Zoom in (`E8A3`), Fit all
    (`E9A6`) and More (`E712`, More timeline actions). Disabled buttons are real disabled buttons with
    labels/glyphs at 0.42 opacity over the same Subtle shape. Enabled: `Split` when the playhead splits
    an included clip (at least 6 frames and 0.10 s of source on each side); `Remove` when the selected
    shot is included; `Undo` / `Redo` with history; `Remove range` when a range is selected; Zoom out /
    Zoom in inside the zoom limits (minimum = fit all, maximum = max(fit all, 600 px/s); each press
    ×1.5 / ÷1.5 around the canvas centre); Fit all when not at fit; `Snap` and `More` always. Icon
    buttons carry their names as tooltips.
  - Menus (`More` and canvas right-click): `Duplicate clip`, `Start here`, `End here`, `Reset to
    detected range`, separator, `Split at playhead`, `Remove from timeline`, separator, beat markers,
    separator, `Clear range`. `More` labels the marker items `Add beat marker at playhead` / `Remove
    selected beat marker`; the context menu uses `Add beat marker` / `Remove beat marker` at the
    right-clicked time or marker. Items are enabled individually: Duplicate, Start here, End here,
    Reset and Remove follow the right-clicked clip (else the selected clip) and the right-clicked time
    (for `More`: the playhead); Start here / End here need the point strictly inside that clip with
    room on both sides; Split follows the playhead; marker-add needs a song and a point inside the
    timeline; marker-remove needs a selected marker (or a right-click within 5 px of one); Clear range
    needs a range. Right-clicking a clip selects it; the menu opens at the pointer.
  - Actions: `Split` cuts the clip under the playhead in two (left half keeps the id and selection, the
    right half is inserted after it, playhead stays); both halves need 6 frames and 0.10 s of source.
    `Remove` / `Remove from timeline` unchecks the shot (excluded, stays in the list; selection stays
    and the preview moves to its source). `Duplicate clip` inserts an enabled copy right after the
    original with a fresh id. `Start here` / `End here` (also `Q` / `W` on the selected clip at the
    playhead) move only that clip edge to the point, keep the detected range for Reset, and ripple
    later clips closed. `Reset to detected range` restores the shot's detected range. `Remove range`
    removes the selected frame range from included clips in one undo step: covered shots are excluded,
    heads and tails trimmed, an interior span splits the clip, pieces under 0.10 s are excluded, gaps
    close automatically, and the song and already-excluded shots are untouched. Edge trims, Start here
    and End here keep `detected_in` / `detected_out` untouched (so Reset can restore them) and leave
    `enabled` as it was; a split copies `enabled` and `detected_enabled` to the new half; the duplicate
    copy is always enabled and keeps `detected_enabled`; range removal only ever excludes and never
    re-enables. Split, duplicate and range-removal pieces intersect the detected range with the piece
    (falling back to the piece when under 0.10 s) and clear the detector profile so re-analysis keeps
    the edit. Each action is one undo entry.
  - Overview strip: 24 px high, own row, on the time axis after the 164 px header offset (header part
    empty and inert). One rounded block per included shot (16 px high at y 4, radius 3, 2 px trailing
    gap when there is room, minimum 2 px width), game colours, selected block outline; `Accent` visible
    window frame (minimum 3 px wide) and 2 px playhead. Press inside the frame and drag to pan; press
    outside jumps the view so that time sits mid-window, moves the playhead there, previews it, then
    drags.
  - Canvas: 136 px high; fixed 164 px track header column + time area of width `canvas - 164`. Bands
    (canvas y): ruler 0..28 (labels and ticks 0..20, range lane 20..28), video 28..90, song 94..126,
    scrollbar 130..136 (time area only). One continuous playhead (2 px `PrimaryText` 0.95) from y 0 to
    y 126, across the ruler, video and song tracks, drawn on top. An empty timeline shows `No shots`
    (13 px, 60% opacity) centred in the time area.
    - Ruler (0..20): adaptive nice step from `0.1, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600,
      1200, 1800, 3600` s, the smallest whose pixel spacing is at least 64 px (steps >= 1 s) or 76 px
      (decimal steps). Labels `m:ss` for step >= 1 s, `m:ss.d` for 0.1 s <= step < 1 s, `m:ss.dd` for
      step < 0.1 s; 10 px, top 2 px, placed 2 px right of the tick and clamped inside
      `[time_left + 2, right - width - 2]`. Tick 1x4 px at the exact time, sitting directly above the
      range lane (y 16..20).
    - Range lane (y 20..28): click-drag selects a timeline frame range; both ends snap to cuts or the
      playhead within 8 px when Snap is on; a click without drag clears it. A selected range draws as
      an `Accent` 0.42 bar with 1 px edges in the lane and `Accent` 0.16 shading with 1 px edges across
      the video and song tracks.
    - Video track (top 28, height 62): filmstrip 85x48 JPEG tiles in the top 48 px, loaded lazily for
      the visible range only, clipped to the visible time area and the clip span (last tile clipped at
      clip end; tiles never enter the header), skipped when the clip is under 20 px wide. Game-audio
      waveform in a 12 px band centred on y 84, requested for the visible span with 1 bar per ~3 px
      (`bins = ceil(visible_px / 3)`, max 2048), skipped under 12 px. Clip fills, outlines, trim
      handles (3 px `PrimaryText` 0.90 at visible edges), hover outline and hovered-edge bar as above;
      the hovered trim edge is shown as a 3 px `Accent` 0.90 bar. Reorder preview: `Accent` 0.18 gap of
      the dragged clip's width at the insertion point plus a 3 px `Accent` bar across the video track.
    - Knock markers: detected `KnockedDown` events of the shot's source that fall inside the clip's
      displayed source range, placed through the clip layout (excluded shots have none). Each is a
      warm amber (`rgb(242,179,66)`) 2 px tick across the video track with a 5x5 px head at its top.
      Ticks within 6 px of the clip's visible edges are hidden (the cut already marks it), but every
      knock stays a snap target for beat markers. While a dragged beat marker is snapped to a knock,
      the tick widens to 3 px at full opacity and a 1 px amber guide runs across video and song at the
      snap point.
    - Song track (top 94, height 32): with a song, the remaining song from the current offset (limited
      to the timeline) filled `Accent` 0.35; 22 px waveform band centred on y 110, bars skipping the
      chip reservation (chip left - 2 px .. chip right + 4 px). Chip inside the track at
      `x = time_left + 6`, vertically centred (20 px high), radius 4, `CardBackground` + 1 px
      `CardStroke`, text `<file stem> · <offset m:ss.cc>` (11 px, `PrimaryText` 0.95, stem ellipsized
      at ~200 px, falling back to the song title or `Song`). With no song, a Subtle `Add song` button
      (24 px high, 12 px) sits at the left of the time area and opens the local audio file picker (same
      picker as Export `Choose file`; tooltip `Choose a local audio file`); adding a song resets the
      offset to 0, with no markers, as one undo step.
    - Manual song beat markers: stored in song source seconds and drawn at `marker - offset`:
      unselected 2 px `PrimaryText` 0.90 line over a 4 px `CardBackground` 0.90 halo, selected 3 px
      `Accent` line over a 5 px `Accent` 0.35 halo; both have an 8 px `◆` head 2 px above the song row
      top (`PrimaryText` 0.95 / `Accent`). Double-click on the song row (<= 400 ms, <= 6 px) adds one at
      that time; dragging a marker (5 px hit radius in the song row) moves it and slips the song offset
      so the marker's song source time stays put (offset clamped to `0..=song duration`), so the whole
      song strip moves with it; with Snap on, the target locks to the nearest detected knock within
      8 px. Click selects; `Delete` removes the selected marker before any clip; `Esc` clears a marker
      selection when no gesture is active. Markers are guides only: they never change the rendered
      audio or video, and there is no automatic beat detection or retiming.
    - Header column (164 px wide, y 0..126, drawn over clips and tiles, radius 3): opaque
      `CardBackground` + `PrimaryText` 0.035 tint, 1 px `CardStroke` vertical divider across the full
      canvas height. Video and Song rows (top 28 / 94, 6 px left inset): 11 px label (72%), 24x24 mute
      `ToggleButton` (glyph `E74F` volume / `E767` muted), 52 px level `Slider` (0..100, step 1) and
      9 px `{level}%` text. These controls write the shared export settings (`game_level`,
      `music_level`, `game_muted`, `music_muted`), so the Export tab `Levels` sliders and `Mute`
      checkboxes stay in sync; muting zeroes the effective level without changing the slider value.
      Level and mute changes merge into one undo step while consecutive changes to the same control
      stay under 600 ms apart. Only the controls are interactive; the header does not scrub or trim.
    - Scrollbar (y 130..136, time area only): 6 px track and thumb, thumb width = visible/total with a
      24 px minimum. Press on the track centres the view at the pointer, then drags; drag the thumb to
      scroll; at fit the thumb fills the track. `Ctrl+wheel` zooms ×1.25 per notch around the pointer
      (clamped to fit..max(fit, 600 px/s); zooming out to fit snaps back to fit mode); wheel scrolls
      horizontally 80 px per notch when zoomed.
  - Mouse and pointers: pointer over the ruler is a hand; press/drag on the ruler or click on empty
    canvas scrubs the playhead and previews (the proxy is seeked while it is active). Press on
    a clip body selects it (playhead does not move) with a hand cursor; dragging past 4 px starts a
    reorder with the insertion preview and release applies it (`Esc` cancels); excluded shots keep
    their list slots. Edges within 6 px of a clip edge trim the source in/out (`SizeWestEast` cursor):
    press selects the clip, stops proxy playback for the source preview and parks the playhead on that
    edge; dragging moves only that edge (0.10 s minimum shot, clamped to the source), keeps the
    playhead on the moving edge, previews the source frame at that edge, ripples later clips and, with
    Snap on, snaps the moving clip end to cuts or the playhead within 8 px; release records one undo
    step. A trim that starts in Fit mode locks the zoom and view at the press-time fit view for the
    duration of the drag, so the edge follows the pointer 1:1 even though the total duration changes;
    on release the timeline returns to Fit mode and shows the whole updated timeline again, and `Esc`
    restores the pre-gesture Fit view. Trims that start zoomed keep their zoom. At a shared cut the
    pointer side picks the facing edge (left trims the earlier clip's end, at/right trims the later
    clip's start). Press-drag on the song strip past 3 px slips the song
    offset (dragging right plays an earlier part), clamped to `0..=song duration`; hover shows the 1 px
    `PrimaryText` 0.35 outline. Range lane uses a crosshair; hover tints the lane `Accent` 0.18. `Esc`
    during any pointer gesture restores the pre-gesture snapshot (shots, song, markers, levels/mutes,
    range, playhead, view) and restores the preview; with no gesture it clears the selected beat
    marker. Right-click opens the context menu at the pointer and selects a right-clicked clip.
  - Keyboard (Shots tab only, ignored while typing in a text input): `Space` play / pause / cancel
    pending; `Left` / `Right` step one frame (1/60 s, auto-repeat); `Up` / `Down` previous / next cut;
    `Q` / `W` trim the selected clip's start / end to the playhead (same rules as Start here / End
    here); `S` split at the playhead; `Delete` removes the selected beat marker, else excludes the
    selected clip from the timeline (stays in the shot list); `Esc` cancels the active pointer gesture
    or clears the selected beat marker; `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` undo / redo every timeline
    edit (trim, ripple, reorder, split, duplicate, remove, range removal, Start/End here, reset, song
    offset, beat markers, add/remove song, levels/mute, enable and group changes). Space, S, Delete,
    Q, W and Esc ignore key repeat.
  - Data and media: filmstrip/waveform cache keys and the proxy live in the bounded media cache
    (`BORNCUT_TIMELINE_CACHE_MB`, default 256 MiB, LRU eviction). Media work is debounced 100 ms,
    cancellable, and stale results are ignored; tiny clips skip media. Waveform bars are
    display-normalised per visible span (scale by `max(max_peak, 0.05)`, `powf 0.65`, max bar = band
    height, any non-zero bin at least 1 px); the normalised heights are visual only and never feed
    audio.
  - Playback: the player starts with a cached 480x270 60 fps H.264/AAC preview window at
    the playhead and queues subsequent windows; audio follows the montage clock. The overlay says
    `Preparing preview…`; Play or Space cancels pending startup. The playhead and selected shot
    follow playback, and Play at the end restarts at 0. Editing stops playback and returns
    to the source preview. Failures show `Couldn't prepare preview` with details.
- **Export tab**: two columns, a scrollable stack of cards on the left and a fixed 300 px Summary card
  on the right. Left column order: Montage, Outputs, Song, Levels, Output folder. At the default
  window the whole Song card is visible without scrolling; Levels follows below.
  - **Montage**: row `Mode` + ComboBox (`All games in one montage`, `One game`, `One file per game`),
    row `Game` + ComboBox (`Apex Legends`, `Valorant`, `Unknown`) only when One game is selected, row
    `Video bitrate` + Slider (5-50, step 1, default 12) with the value `12 Mbps` beside it.
  - **Outputs**: `YouTube 1920x1080` / `Vertical 1080x1920` checkboxes, `Discord` checkbox + target MB
    NumberBox (default 19) + `MB`, `Editor timeline` checkbox + app ComboBox (`Premiere Pro`,
    `VEGAS Pro`, `DaVinci Resolve`) + `Copy media beside XML` checkbox with `Copy size: X | Y free`
    (red when it does not fit).
  - **Song**: title and duration (or `No song`), missing-file status, and a `Change song` link to Clips.
  - **Levels**: `Game audio` and `Music` rows, each with a Slider (0-100, step 5, 240 px), `{value}%`,
    and a `Mute` checkbox (`Mute game audio` / `Mute music`); defaults 100 / 80, unmuted. Shared with
    the timeline track headers and the proxy/export mix; muting zeroes the effective level without
    changing the slider value.
  - **Output folder**: card title, current folder path + `Change` (Subtle).
  - **Summary** (right): one line per montage (`BornCut montage: 14 shots, 0:38.15`), `Outputs:
    YouTube, Vertical, Discord 19 MB, Premiere Pro timeline`, a red line `{n} shots have missing
    sources` when any, `{n} tasks` (or `No shots to export`), then a full-width Accent `Export` button.
- **Exporting screen**: heading `Exporting 2 of 4` (20 px semibold), task name, percent (30 px
  semibold), `ProgressBar`, right-aligned `Cancel export` button (changes to `Cancelling.`).
- **Done screen**: heading `Export complete` (or `Export finished with errors` / `Export cancelled`,
  20 px semibold), one result card (file name 14 px semibold + meta `57.2 MB | NVENC, 1 attempt` or
  `timeline | 14 clips`, with a Subtle `Open` button per row), error InfoBars with `Details` for
  failures, then `Back to editor` (Accent) and `Open folder` on the left with the folder path (12 px,
  72% opacity) under them.
- **Song fetch / tool download**: shown in the Song card (progress + `Cancel`); success is an InfoBar
  `Song ready` with the title and duration, or `yt-dlp ready` with the versions.

### Installer

Every page is the dark hero (`installer/assets/hero.bmp`) with one title and its buttons; it follows
BornCompress `Ui.wxs` (Welcome, Install, Progress, Done, Maintenance, Removed, Cancelled, Failed, In
Use, Confirm Cancel) with `BornCut` names. The MSI is built but was not executed as part of Draft 1.

---

## 5. Copy Rules (No Botsplaining)

- Labels name controls or actions; no subtitles repeating them.
- No idle status line, no success dialogs. Notices are one short line + optional action; raw output
  lives under `Details`.
- No explanation of internals the user did not ask for (bitrate formulas, how detection works, cache,
  codecs, search paths). One exception: errors state what happened and one next step (`FFmpeg is
  missing` / `Place ffmpeg.exe next to BornCut.exe or on PATH.`).
- Errors are short titles + one-line next step; FFmpeg stderr and OS errors are under `Details`.
- The only sentence that explains a control is the empty Shots hint `Add shots from Clips or run
  Analyze shots.`, which says where shots come from when there are none.
- No middle-dot punctuation in lists; list separators are `, ` or ` | `. The only middle-dot is the song
  chip separator (` · ` between song name and offset).
- No helper text on the timeline. Labels are literal: `Split`, `Remove`, `Undo`, `Redo`, `Remove
  range`, `Snap`, `Add song`, `No shots`, `Video`, `Song`. Menu labels: `Duplicate clip`, `Start here`,
  `End here`, `Reset to detected range`, `Split at playhead`, `Remove from timeline`, `Add beat marker`
  / `Remove beat marker` (canvas) or `Add beat marker at playhead` / `Remove selected beat marker`
  (`More`), `Clear range`. The `Add song` tooltip is `Choose a local audio file`.
- `yt-dlp` and `QuickJS` keep their real names (they are the tools the user is asked to download in
  `Get yt-dlp`).

Full table: `docs/reference/ui-strings.md`.

---

## 6. Motion and Accessibility

- Motion is limited to ProgressBar/ProgressRing and XAML control states.
- Keyboard: Tab reaches every control in visual order. Timeline shortcuts are attached to the Shots
  tab only and are ignored while a text input is focused, so typing and native text undo/redo keep
  working: `Space` (play / pause / cancel pending), `Left` / `Right` (step one frame, 1/60 s), `Up` /
  `Down` (previous / next cut), `Q` / `W` (trim the selected clip's start / end to the playhead),
  `S` (split at the playhead), `Delete` (remove the selected beat marker, else exclude the selected
  clip from the timeline), `Esc` (cancel the active pointer gesture or clear the selected beat
  marker) and `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` (undo / redo every timeline edit: trim, ripple,
  reorder, split, duplicate, remove, range removal, Start/End here, reset, song offset, beat markers,
  add/remove song, levels/mute, enable/group changes; also order and include changes from the shot
  list). Arrow keys auto-repeat; Space, S, Delete, Q, W and Esc ignore key repeat. Tab buttons are
  ordinary buttons, so arrow keys switch tabs.
- Accessible names: controls with implicit or repeated text carry distinct automation names (`Add files`,
  `Add folder`, `Analyze shots`, `Add shot to <file>`, `Game for <file>`, `<game> group enabled`,
  `Include <shot>`, `Move shot up`, `Move shot down`, `Shots`, `Play montage`/`Pause montage`,
  `Previous cut`, `Previous frame`, `Next frame`, `Next cut`, `Split clip at playhead`, `Remove clip
  from timeline`, `Undo`, `Redo`, `Remove selected range`, `Snap to playhead and cuts`, `Zoom out
  timeline`, `Zoom in timeline`, `Fit timeline to window`, `More timeline actions`, `Mute game audio`,
  `Mute music`, `Game audio level`, `Music level`, `Add song`, `Timeline overview`, `Montage
  timeline`, `Cancel scan`, `Cancel analysis`, `Cancel song fetch`, `Cancel yt-dlp download`, `Choose
  song file`, `Fetch song`, `Fetch song again`, `Remove song`, `Change output folder`, `Start export`,
  `Cancel export`, `Open export folder`, `Back to editor`, `New project`, `Open project`, `Save
  project`). Menu items and beat-marker commands use their visible labels. Sliders are `Game audio
  level` / `Music level`; file names carry full-path tooltips.
- Drop is never the only path: `Add files` and `Add folder` are always available.
- Light and dark both use WinUI theme brushes; high contrast follows the System theme (theme brushes,
  not explicitly tested). Apex/Valorant block hues stay mid-tone and distinguishable.
- Disabled states are real `IsEnabled=false`: timeline toolbar `Split` / `Remove` / `Undo` / `Redo` /
  `Remove range` / Zoom out / Zoom in / Fit all and the `More` / context-menu items per their rules
  above; shot editor `Play`/`Pause` without FFmpeg or timeline clips; `Fetch` with an empty link;
  Export without FFmpeg; `Editor timeline` sub-controls while it is off; Discord target size while
  Discord is off; Analyze with no clips or while busy; Cancel song fetch while already cancelling.

---

## 7. Screenshots

Screenshots taken from the real app are in `screenshots/` at the repo root (git-ignored, not shipped):

| State | File |
| --- | --- |
| Empty Clips tab | `screenshots/01-empty.png` |
| Scanning | `screenshots/02-scanning.png` |
| Clips with groups and files | `screenshots/03-clips.png` |
| Shots with thumbnails and editor | `screenshots/04-shots.png` |
| Extending the end handle past the detected range | `screenshots/05-trim-extended.png` |
| Export tab | `screenshots/06-export.png` |
| Export settings (Discord, timeline, copy media) | `screenshots/07-export-settings.png` |
| Exporting | `screenshots/08-export-progress.png` |
| Export done | `screenshots/09-export-done.png` |
| 220-shot list loading and loaded | `screenshots/10-shots-220-loading.png`, `screenshots/11-shots-220.png` |
| Light theme | `screenshots/12-light-clips.png`, `screenshots/13-light-shots.png` |
| Small window 946x633 | `screenshots/14-small-shots.png`, `screenshots/15-small-export.png` |
| Missing source on Clips, error and notice bar | `screenshots/16-missing-source-clips.png`, `screenshots/17-error-missing-source.png` |
| Real clips scanned by the GUI | `screenshots/18-clips-real.png` |
| Song fetching and ready | `screenshots/19-song-fetching.png`, `screenshots/20-song-ready.png` |
| Song card and output folder | `screenshots/21-export-song-card.png` |
| Final real project (22, 23) | `screenshots/22-final-clips.png`, `screenshots/23-final-shots.png` |
| Final real project with rebuilt app | `screenshots/24-final-clips.png`, `screenshots/25-final-shots.png`, `screenshots/26-final-export.png` |
| Analyzing and cache hit | `screenshots/27-gui-analyzing.png`, `screenshots/27b-gui-analyzing-shots.png`, `screenshots/28-gui-analyzed.png`, `screenshots/29-gui-cache-hit.png` |
| GUI export done | `screenshots/30-gui-export-done.png` |
| Default trim view with zoom controls | `screenshots/31-shots-default-zoom.png` |
| End extended past the detected range (default view) | `screenshots/32-shots-extended.png` |
| Whole source view | `screenshots/33-shots-whole-source.png` |
| Small window 946x633 (Shots, zoom row visible) | `screenshots/34-shots-small-window.png` |
| Light theme Shots tab with zoom row | `screenshots/35-shots-light.png` |
| Export tab, Song card above Levels | `screenshots/36-export.png` |
| Clips tab, empty groups hidden, compact toggle | `screenshots/37-clips.png` |
| Edge scrolling: end handle held at the source end | `screenshots/38-edge-scroll-end.png` |

Timeline (Shots tab) — final files (copied into `screenshots/` later, git-ignored):

| State | File |
| --- | --- |
| Real 20-shot project, 16 included, with song (dark) | `screenshots/timeline-01-default.png` |
| Zoomed 4x, decimal ruler | `screenshots/timeline-02-zoom-4x-decimal.png` |
| Trimming a clip edge (hover/active pointer) | `screenshots/timeline-03-trim.png` |
| Range selected on range lane | `screenshots/timeline-03b-range.png` |
| 124 cuts | `screenshots/timeline-04-124-cuts.png` |
| 220 cuts, zoomed and Fit all | `screenshots/timeline-05-220-cuts.png`, `screenshots/timeline-05b-220-cuts-fit.png` |
| One shot | `screenshots/timeline-06-one-shot.png` |
| No song with Add song | `screenshots/timeline-07-no-song.png` |
| Small window 920x620 | `screenshots/timeline-08-small-920x620.png` |
| Light theme | `screenshots/timeline-09-light.png` |
| Knock ticks + manual song beat markers | `screenshots/timeline-10-markers.png` |
| Playing (proxy transport) | `screenshots/timeline-11-playing.png` |
| Export tab and mute/levels | `screenshots/timeline-12-export.png`, `screenshots/timeline-12b-export-levels.png` |
| Old project format reopened | `screenshots/timeline-13-old-project.png` |
| Release build with 3-shot scenario | `screenshots/timeline-14-release-3-shots.png` |

High-contrast and DPI-scaling captures were not taken (not tested). Before-redesign comparison files
remain in `test-output/timeline/shots-out/`: `02-default-filmstrip.png` (before),
`10-redesign-default.png` (after) and `11-cmp.png` (before/after layout comparison).

`docs/demo/` holds the tracked README/demo copies of these images: `clips.png` (from 37),
`shots.png` (from 31), `trim.png` (from 32), `export.png` (from 36).

Design QA: no painted decoration beyond the four card types above, no icon tiles, no tracked caps, no
middle-dot meta, no filler captions, no status dots. One accent action per section.
