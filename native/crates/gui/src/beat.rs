//! "Sync to beat": analyses the song off the UI thread, then moves the cuts in one undo step.

use borncut_core::apex::refine::{knock_times, wanted_knocks};
use borncut_core::beat_sync::{Downbeat, KnockTimes, choose_downbeat, sync_and_store, synced_grid};
use borncut_core::beats::{BeatMap, song_beats};
use borncut_core::timeline_edit::TimelineLayout;
use borncut_core::{CancelFlag, MediaCache, Project};
use windows_reactor::ComponentContext;

use crate::{App, Message, Notice, UiError, spawn_worker};

/// The running analysis, if any.
#[derive(Default)]
pub(crate) struct BeatSync {
    generation: u64,
    cancel: Option<CancelFlag>,
    /// Song and project the analysis is for.
    wanted: Option<(std::path::PathBuf, String)>,
    pending: Option<(u64, Result<(BeatMap, KnockTimes), String>)>,
    lookups: std::collections::HashSet<(String, std::path::PathBuf, u64)>,
}

impl BeatSync {
    pub(crate) fn running(&self) -> bool {
        self.cancel.is_some()
    }

    /// Stops a running analysis; its result is ignored.
    pub(crate) fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.wanted = None;
        self.pending = None;
        self.lookups.clear();
    }
}

/// Whether the action applies: there is a song and something to cut.
pub(crate) fn can_sync(project: &Project, layout: &TimelineLayout) -> bool {
    !layout.clips.is_empty() && project.music.as_ref().is_some_and(|music| music.exists())
}

impl App {
    pub(crate) fn start_beat_sync(&mut self, context: &ComponentContext<Self>) {
        if self.beat_sync.running() {
            self.cancel_beat_sync(context);
            return;
        }
        let (Some(ffmpeg), Some(music)) = (self.ffmpeg.clone(), self.project.music.clone()) else {
            return;
        };
        self.beat_sync.cancel();
        self.pause_prep();
        self.pause_scrub_backfill();
        if let Some(worker) = self.warm.stop() {
            worker.procs.terminate();
        }
        self.notice = None;
        let cancel = CancelFlag::new();
        self.beat_sync.cancel = Some(cancel.clone());
        self.beat_sync.wanted = Some((music.path.clone(), self.project.project_id.clone()));
        self.beat_sync.lookups = lookup_keys(&self.project).collect();
        let generation = self.beat_sync.generation;
        self.trace
            .log("beat_sync_start", format!("generation={generation}"));
        let completion = context.completion();
        let project = self.project.clone();
        self.beat_worker = Some(spawn_worker(move || {
            let result = song_beats(&ffmpeg, &music.path, &cancel)
                .map(|map| {
                    let knocks = knock_times(&ffmpeg, &MediaCache::from_env(), &project, &cancel);
                    (map, knocks)
                })
                .map_err(|error| error.to_string());
            let _ = completion.complete(Message::BeatsReady { generation, result });
        }));
    }

    pub(crate) fn cancel_beat_sync(&mut self, context: &ComponentContext<Self>) {
        self.beat_sync.cancel();
        if let Some(worker) = self.beat_worker.take() {
            worker.procs.terminate();
        }
        self.fill_prep_in_background(context);
    }

    pub(crate) fn apply_pending_beat_sync(&mut self, context: &ComponentContext<Self>) {
        if let Some((generation, result)) = self.beat_sync.pending.take() {
            self.on_beats_ready(generation, result, context);
        }
    }

    pub(crate) fn on_beats_ready(
        &mut self,
        generation: u64,
        result: Result<(BeatMap, KnockTimes), String>,
        context: &ComponentContext<Self>,
    ) {
        if generation != self.beat_sync.generation {
            return;
        }
        if self.timeline.drag.is_some() || self.scrubbing.is_some() {
            self.beat_sync.pending = Some((generation, result));
            return;
        }
        self.beat_sync.cancel = None;
        self.beat_worker.take();
        let wanted = self.beat_sync.wanted.take();
        // The song or project may have changed meanwhile.
        let current = self
            .project
            .music
            .as_ref()
            .map(|music| (music.path.clone(), self.project.project_id.clone()));
        if wanted != current {
            self.fill_prep_in_background(context);
            return;
        }
        if result.is_ok()
            && lookup_keys(&self.project).any(|key| !self.beat_sync.lookups.contains(&key))
        {
            self.start_beat_sync(context);
            return;
        }
        self.fill_prep_in_background(context);
        let (map, knocks) = match result {
            Ok(found) => found,
            Err(error) => {
                self.error = Some(UiError::new("Couldn't read the song", "", error));
                return;
            }
        };
        // Markers the user placed are beats even where no tempo is found.
        if map.beats.is_empty()
            && self
                .project
                .music
                .as_ref()
                .is_none_or(|song| song.beat_markers.is_empty())
        {
            self.notice = Some(Notice::warning("No clear beat in this song", ""));
            return;
        }
        let bpm = map.bpm;
        let before = self.edit_snapshot();
        let choices =
            synced_grid(&self.project).map_or_else(Vec::new, |grid| grid.downbeats.clone());
        let report = sync_and_store(&mut self.project, map, knocks, choices);
        self.trace.log(
            "beat_sync",
            format!(
                "bpm={:.1} strong={}/{} changed={} frames={}→{}",
                bpm,
                report.strong_cuts,
                report.cuts,
                report.changed,
                report.frames_before,
                report.frames_after,
            ),
        );
        if before != self.edit_snapshot() {
            self.record_history(before);
            self.after_shots_replaced(context);
        }
    }

    pub(crate) fn correct_downbeat(
        &mut self,
        choice: Downbeat,
        replace: Option<usize>,
        context: &ComponentContext<Self>,
    ) {
        let Some(grid) = synced_grid(&self.project).cloned() else {
            return;
        };
        let mut choices = grid.downbeats;
        choices.retain(|anchor| Some(anchor.beat) != replace);
        choose_downbeat(&mut choices, choice);
        let before = self.edit_snapshot();
        let started = std::time::Instant::now();
        sync_and_store(&mut self.project, grid.map, grid.knocks, choices);
        self.trace.log(
            "downbeat_sync",
            format!("elapsed_ms={:.3}", started.elapsed().as_secs_f64() * 1000.0),
        );
        if before != self.edit_snapshot() {
            self.record_history(before);
            self.after_shots_replaced(context);
        }
    }
}

fn lookup_keys(project: &Project) -> impl Iterator<Item = (String, std::path::PathBuf, u64)> {
    wanted_knocks(project)
        .into_iter()
        .map(|(event, file)| (event.id.clone(), file.path.clone(), event.start.to_bits()))
}
