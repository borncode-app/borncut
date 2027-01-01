# BornCut next7 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make Clips selection and Shots review a single guided workflow, then prepare the editor, add project Home, and validate the release in separately approved phases.

**Architecture:** Core owns persistent project selection and typed event decisions. The GUI owns wizard navigation, filters, task completion, and edit history; preparation and playback stay behind worker and player boundaries.

**Tech Stack:** Rust, WinUI 3 via windows-reactor, existing FFmpeg/cache and native playback crates.

**Spec:** [Approved next7 design](../specs/2026-12-30-next7-design.md)

## Global Constraints

English UI labels only, with no helper text. Phase 1 is the only implementation in this turn. Keep `BORNCUT_DATA_DIR` isolated under `test-output` for verification. Do not touch the dirty playback probe, existing distributions, user files, autosave, settings, or original media. No focus-stealing GUI launches, global input, screen capture, installs, pushes, or fetching music. Commit only relevant changes locally per stage; do not stage a build in Phase 1.

## Review Focus

- Excluded sources with edited shots are hidden from all montage outputs and restore on recheck.
- Existing saves without the new fields retain their effective inclusion.
- Cache reuse and Next re-entry preserve the project-specific choices.
- An assist-knock never qualifies by itself, even in a Fight.
- Selection and filter changes do not overwrite each other; failed or cancelled work does not advance.

## Phase 1: Clips and Shots

- [ ] Write regression tests in core `model.rs` and `analyze.rs` for exclusion and restoration, old saves, cached or unchanged re-entry, multi-knock and knock-plus-elimination, elimination only, assist-knock, and other games; run them before implementation and confirm expected failures.
- [ ] In core `model.rs`, make source inclusion persistent and apply it wherever the timeline or export derives effective shots. Keep source membership independent of each shot's own choice.
- [ ] In core `analyze.rs`, filter the candidate scan by source inclusion while preserving cache and edit behavior. Apply typed own-knock policy at new Apex shot creation.
- [ ] Test GUI workflow in `gui/src/main.rs`: empty selection, repeated Next, success vs. error/cancel, filtered bulk selection, and undo. Wire `clips.rs` and `shots.rs` to those messages and preserve view state across ordinary re-entry.
- [ ] Update the Clips, Shots, UI strings and decisions docs. Run workspace tests and scoped Clippy, check the staged diff and commit Phase 1 locally. Record headless verification gaps.

## Phase 2: Editor preparation and titles

- [ ] Test cold/warm preparation, cancellation, missing or broken input, short and long clips, multiple zoom levels, and cache eviction. Gate Clips-to-Shots completion in `gui/src/main.rs`; reuse the existing media worker in `gui/src/timeline.rs` and `core/src/{timeline_media,media_cache}.rs`.
- [ ] Test cached multilingual metadata and missing metadata fallback in `core/src/music.rs`; refresh the displayed title from metadata without replacing media or invoking a download.
- [ ] Verify failure and restart behavior, measure cold/warm readiness, and commit Phase 2 locally.

## Phase 3: Home and drafts

- [ ] Test startup, missing recent media or projects, old autosave migration, failed Save, and all dirty-prompt outcomes. Add Home and a persistent recent-project index with thumbnail, title, duration and modified date. Key drafts by project and route close/new/open/Home through the same dirty guard.
- [ ] Verify recovery and Save/Don't Save/Cancel for each destination, then commit Phase 3 locally.

## Phase 4: Playback and release

- [ ] Measure reader lifecycle in the native playback crate; retain two readers on Play, prioritize explicit seeks, and test resumability after idle/pressure eviction.
- [ ] Record before/after evidence for the 197 ms stall, playhead refresh, hover invalidation, playback during analysis and export, audio output and slider, physical trim and reorder, both DPI values, Thai shortcuts, Auto Beat Sync, and Resolve. Consider GPUI only when evidence shows a native UI limit; document any blocked measurements.
- [ ] Compare package size, build and verify the MSI without installation, and commit the scoped playback and release changes locally.
