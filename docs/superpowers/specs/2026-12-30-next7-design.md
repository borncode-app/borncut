# BornCut next7 design

## 1. Clips and Shots

Clips start checked. Each file has a left checkbox. A global and a per-game Select all checkbox show checked, unchecked, or mixed state. Inclusion is separate from row selection and Remove. Unchecking a source suppresses its shots in the timeline and exports without removing any edits or shot choices. Rechecking restores them. Inclusion is saved and undoable; older projects retain their effective choices.

Next is pinned below the Clips list. It is disabled with no checked source and cannot start duplicate jobs. It analyzes only checked sources using the existing detection cache, skips unchanged inputs, and preserves edited shots. Show progress; cancellation or failure leaves Clips active. Remove the separate Analyze shots buttons.

Shots has compact source and event filters. Newly analyzed Apex starts in Knock view with All available. Filtering is only a view operation. Select all affects only visible rows and is undoable. Under option A, newly detected Apex shots start included only when they contain the player's own knock, including multi-knock Fight and knock-plus-elimination shots. Elimination-only and assist-only shots start excluded, including assist-knocks. Use typed events and stable metadata. Existing projects, edits, cached choices on re-entry, and manual workflows for other games continue to work.

## 2. Editor preparation and cached song titles

Show a spinner before Shots opens. Prepare all thumbnails, a filmstrip spanning the full timeline, and multiresolution game and song waveforms before revealing the editor. Bound disk usage; handle cancellation and errors and reuse warm caches. Repair stale multilingual titles from cached song metadata, retaining the audio file without downloading it again.

## 3. Project Home

Start on a CapCut-inspired Home with Create project, Open project, and Recent projects showing thumbnails, title, duration, and modified date. Keep per-project drafts and recover legacy autosave. Prompt Save, Don't Save, or Cancel on dirty close, new, open, or Home.

## 4. Playback and release

Keep two readers during playback, prioritize the current seek, and release inactive cache after idle and under memory pressure if measurements support it. Review the twelve release items: 197 ms UI stall; refresh-synced playhead; hover redraw; playback during analysis and during export; output audio and slider; physical trimming and reordering; 125% and 150% DPI; Thai shortcuts; Auto Beat Sync; a real Resolve comparison; and package-size reduction with an MSI build. Consider GPUI only if measured limits justify it. Record honest gaps and do not install the MSI.

## Constraints

English UI labels only, with no helper text. Phase 1 is the only implementation in this turn. Keep `BORNCUT_DATA_DIR` isolated under `test-output` for verification. Do not touch the dirty playback probe, existing distributions, user files, autosave, settings, or original media. No focus-stealing GUI launches, global input, screen capture, installs, pushes, or fetching music. Commit only relevant changes locally per stage; do not stage a build in Phase 1.
