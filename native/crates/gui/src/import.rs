//! Adding clips: reading them, analysing them and merging the results into the project as it is
//! by then. The first import of a project waits on the loading screen; later ones run behind the
//! editor, with progress on their rows.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use borncut_core::arrival::{Arrival, State};
use borncut_core::model::Project;
use borncut_core::scan::ScanSummary;
use borncut_core::{AnalyzeSummary, CancelFlag, detector_for, seconds_to_frames};
use windows_reactor::*;

use crate::{App, BusyProgress, Notice, Screen, Tab, analyze_worker, shots, spawn_worker};

/// The share of the loading screen's bar that analysis takes; preparing media takes the rest.
pub(crate) const ANALYSIS_SHARE: f64 = 70.0;

/// A finished worker's result, waiting to be merged.
pub(crate) enum Landed {
    Scan(Project, ScanSummary),
    Analysis {
        before: Project,
        done: Project,
        summary: AnalyzeSummary,
    },
}

#[derive(Default)]
pub(crate) struct ImportState {
    /// The loading screen is up for this import.
    pub gate: bool,
    /// Videos added while a scan was already running.
    pub queue: Vec<PathBuf>,
    /// The clips the running analysis holds, as the worker got them.
    pub job: Option<Project>,
    /// Whole percent done of the job's files, by file name.
    pub progress: HashMap<String, u32>,
    /// Clips that failed, by id, with why. Not tried again until Retry.
    pub failed: HashMap<String, String>,
    /// Clips whose import was cancelled. Not tried again until Retry or the next opening.
    pub skipped: HashSet<String>,
    pub landed: Vec<Landed>,
}

/// Where a clip stands, for its row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ClipStatus {
    Ready,
    Waiting,
    Analyzing(u32),
    Failed(String),
    Skipped,
}

/// Clips that still need analysing: never analysed, with a detector for their game, included,
/// and neither failed nor cancelled. Analysed clips are never taken again.
pub(crate) fn pending(
    project: &Project,
    failed: &HashMap<String, String>,
    skipped: &HashSet<String>,
) -> Vec<String> {
    project
        .files
        .iter()
        .filter(|file| {
            file.analyzed_by.is_none()
                && detector_for(file.game).is_some()
                && project.clip_checked(file)
                && !failed.contains_key(&file.id)
                && !skipped.contains(&file.id)
        })
        .map(|file| file.id.clone())
        .collect()
}

/// The part of `project` a worker analyses: only the clips in `ids`.
fn job_for(project: &Project, ids: &[String]) -> Project {
    let mut job = project.clone();
    job.files.retain(|file| ids.contains(&file.id));
    job.shots.retain(|shot| ids.contains(&shot.source));
    job.events.retain(|event| ids.contains(&event.source));
    job
}

/// Brings an undo or redo state up to date with what an import brought.
pub(crate) fn arrive(arrival: &Arrival, snapshot: &mut crate::timeline::EditSnapshot) {
    arrival.apply(State {
        files: &mut snapshot.files,
        analyzed_sources: &mut snapshot.analyzed_sources,
        events: &mut snapshot.events,
        shots: &mut snapshot.shots,
    });
}

impl App {
    pub(crate) fn pending_analysis(&self) -> Vec<String> {
        pending(&self.project, &self.import.failed, &self.import.skipped)
    }

    pub(crate) fn clip_status(&self, id: &str) -> ClipStatus {
        let Some(file) = self.project.file(id) else {
            return ClipStatus::Ready;
        };
        if file.analyzed_by.is_some() || detector_for(file.game).is_none() {
            return ClipStatus::Ready;
        }
        if let Some(why) = self.import.failed.get(id) {
            return ClipStatus::Failed(why.clone());
        }
        if self.import.skipped.contains(id) {
            return ClipStatus::Skipped;
        }
        match self.import.job.as_ref().and_then(|job| job.file(id)) {
            Some(file) => self
                .import
                .progress
                .get(&file.name)
                .map_or(ClipStatus::Waiting, |percent| {
                    ClipStatus::Analyzing(*percent)
                }),
            None if self.project.clip_checked(file) => ClipStatus::Waiting,
            None => ClipStatus::Ready,
        }
    }

    /// Whether a project with nothing analysed yet should wait on the loading screen.
    fn gate_for_first_import(&mut self) {
        if self.import.gate
            || self.tab != Tab::Editor
            || !matches!(self.screen, Screen::Main)
            || !self.project.shots.is_empty()
            || self
                .project
                .files
                .iter()
                .any(|file| file.analyzed_by.is_some())
        {
            return;
        }
        self.leave_shots();
        self.import.gate = true;
        self.screen = Screen::Preparing { percent: None };
    }

    pub(crate) fn begin_scan(&mut self, inputs: Vec<PathBuf>, context: &ComponentContext<Self>) {
        if self.scan.is_some() {
            self.import.queue.extend(inputs);
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.ffmpeg_missing();
            return;
        };
        let cancel = CancelFlag::new();
        self.scan_cancel = Some(cancel.clone());
        self.scan = Some(BusyProgress {
            label: "Reading files".to_string(),
            percent: None,
        });
        self.error = None;
        self.gate_for_first_import();
        self.scan_mark = self.history.mark();
        self.scan_run += 1;
        let run = self.scan_run;
        let project = self.project.clone();
        let completion = context.completion();
        self.scan_worker = Some(spawn_worker(move || {
            crate::scan_worker(run, project, ffmpeg, inputs, cancel, completion);
        }));
    }

    /// Starts analysing what is waiting, unless an analysis is already running.
    pub(crate) fn start_analysis(&mut self, context: &ComponentContext<Self>) {
        if self.import.job.is_some() || matches!(self.screen, Screen::Home) {
            return;
        }
        let ids = self.pending_analysis();
        if ids.is_empty() {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.ffmpeg_missing();
            return;
        };
        self.gate_for_first_import();
        let job = job_for(&self.project, &ids);
        let cancel = CancelFlag::new();
        self.analyze_cancel = Some(cancel.clone());
        self.analyze = Some(BusyProgress {
            label: format!(
                "Analyzing {} {}",
                ids.len(),
                if ids.len() == 1 { "clip" } else { "clips" }
            ),
            percent: Some(0.0),
        });
        self.import.progress.clear();
        self.import.job = Some(job.clone());
        self.analyze_run += 1;
        let run = self.analyze_run;
        let ahead = self.import.gate;
        let completion = context.completion();
        self.analyze_worker = Some(spawn_worker(move || {
            analyze_worker(run, job, ffmpeg, cancel, ahead, completion);
        }));
    }

    pub(crate) fn on_analyze_progress(&mut self, name: String, percent: f64) {
        let Some(job) = &self.import.job else {
            return;
        };
        let count = job.files.len().max(1) as f64;
        self.import
            .progress
            .insert(name, percent.clamp(0.0, 100.0) as u32);
        let done: u32 = self.import.progress.values().sum();
        let overall = (f64::from(done) / count).min(100.0).floor();
        if let Some(analyze) = &mut self.analyze {
            analyze.percent = Some(overall);
        }
        if self.import.gate
            && let Screen::Preparing { percent } = &mut self.screen
        {
            *percent = Some(overall * ANALYSIS_SHARE / 100.0);
        }
    }

    /// Merges whatever has finished. A drag holds the project as it was at the press, so results
    /// wait for the release (the tick tries again).
    pub(crate) fn land(&mut self, context: &ComponentContext<Self>) {
        if self.import.landed.is_empty() || self.timeline.drag.is_some() || self.song_dragging() {
            return;
        }
        for landed in std::mem::take(&mut self.import.landed) {
            match landed {
                Landed::Scan(scanned, summary) => self.land_scan(scanned, summary, context),
                Landed::Analysis {
                    before,
                    done,
                    summary,
                } => self.land_analysis(before, done, summary, context),
            }
        }
        if !self.import.queue.is_empty() && self.scan.is_none() {
            let inputs = std::mem::take(&mut self.import.queue);
            self.begin_scan(inputs, context);
        }
        self.start_analysis(context);
        self.finish_gate(context);
    }

    fn land_scan(
        &mut self,
        scanned: Project,
        summary: ScanSummary,
        context: &ComponentContext<Self>,
    ) {
        let without = self.edit_snapshot();
        let arrival = Arrival::from_scan(&scanned, &mut self.project);
        if summary.cancelled {
            let added = self.pending_analysis();
            self.import.skipped.extend(added);
        }
        // Adding clips is a step of its own, placed where they were added: undoing a later edit
        // keeps them, undoing this takes them and their shots out again.
        if arrival.files_added() > 0 {
            self.reset_history_coalesce();
            self.history
                .insert_step(self.scan_mark, &without, |snapshot| {
                    arrive(&arrival, snapshot);
                });
        }
        self.adopted(&arrival, context);
        if !summary.failed.is_empty() {
            let details = summary
                .failed
                .iter()
                .map(|(name, message)| format!("{name}: {message}"))
                .collect::<Vec<_>>()
                .join("\n");
            self.notice = Some(Notice::error(
                "Some files were skipped",
                format!("{} could not be read.", summary.failed.len()),
                details,
            ));
        } else if summary.unsupported > 0 && arrival.files_added() == 0 {
            self.notice = Some(Notice::warning("No videos found", ""));
        }
    }

    fn land_analysis(
        &mut self,
        before: Project,
        done: Project,
        summary: AnalyzeSummary,
        context: &ComponentContext<Self>,
    ) {
        let mut done = done;
        self.timing.pad_new(&before, &mut done);
        let arrival = Arrival::from_analysis(&before, &done, &mut self.project);
        for file in &before.files {
            let unfinished = done
                .file(&file.id)
                .is_some_and(|after| after.analyzed_by.is_none())
                && detector_for(file.game).is_some();
            if !unfinished {
                continue;
            }
            match summary.failed.iter().find(|(name, _)| *name == file.name) {
                Some((_, why)) => {
                    self.import.failed.insert(file.id.clone(), why.clone());
                }
                None => {
                    self.import.skipped.insert(file.id.clone());
                }
            }
        }
        // A first import of detected clips opens the shot list on the Knock view.
        if self.import.gate
            && done
                .files
                .iter()
                .any(|file| detector_for(file.game).is_some() && file.analyzed_by.is_some())
        {
            self.shot_event_filter = shots::EventFilter::Knock;
        }
        self.adopt(&arrival, context);
    }

    /// The merged project takes effect. Selection, playhead, zoom and playback stay; the undo
    /// states get the same arrival.
    fn adopt(&mut self, arrival: &Arrival, context: &ComponentContext<Self>) {
        if arrival.is_empty() {
            return;
        }
        self.history
            .for_each_mut(|snapshot| arrive(arrival, snapshot));
        self.adopted(arrival, context);
    }

    fn adopted(&mut self, arrival: &Arrival, context: &ComponentContext<Self>) {
        if arrival.is_empty() {
            return;
        }
        self.timeline_clamp_playhead();
        if self.playback.playing {
            self.update_montage();
        } else if self.selected_shot.is_some() {
            self.sync_montage(seconds_to_frames(self.timeline.playhead));
        }
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Shows the editor as soon as analysis has supplied the shots.
    pub(crate) fn finish_gate(&mut self, context: &ComponentContext<Self>) {
        if !self.import.gate
            || self.scan.is_some()
            || self.import.job.is_some()
            || !self.import.landed.is_empty()
        {
            return;
        }
        self.screen = Screen::Main;
        self.import.gate = false;
        self.enter_tab(Tab::Editor, context);
    }

    /// Stops reading and analysing. What already finished is still merged.
    pub(crate) fn cancel_import(&mut self) {
        if let Some(cancel) = &self.scan_cancel {
            cancel.cancel();
        }
        if let Some(cancel) = &self.analyze_cancel {
            cancel.cancel();
        }
        self.import.queue.clear();
        let waiting = self.pending_analysis();
        self.import.skipped.extend(waiting);
    }

    pub(crate) fn retry_clip(&mut self, id: &str, context: &ComponentContext<Self>) {
        self.import.failed.remove(id);
        self.import.skipped.remove(id);
        self.start_analysis(context);
    }

    pub(crate) fn show_clip_details(&mut self, id: &str) {
        if let (Some(file), Some(why)) = (self.project.file(id), self.import.failed.get(id)) {
            self.notice = Some(Notice::error("Couldn't analyze", file.name.clone(), why.clone()));
        }
    }

    pub(crate) fn ffmpeg_missing(&mut self) {
        self.error = Some(crate::UiError::new(
            "FFmpeg is missing",
            "Place ffmpeg.exe next to BornCut.exe or on PATH.",
            String::new(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use borncut_core::GameId;
    use super::*;
    use borncut_core::model::GameSource;

    #[test]
    fn only_new_included_clips_are_analysed() {
        let mut project = Project::default();
        let info = borncut_core::MediaInfo {
            duration: 20.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        };
        let mut ids = Vec::new();
        for name in ["done", "failed", "cancelled", "off", "new", "other"] {
            let game = match name {
                "other" => GameId::Unknown,
                "new" => GameId::Valorant,
                _ => GameId::Apex,
            };
            let (id, _) = project.add_file(
                std::path::Path::new(name),
                &info,
                game,
                GameSource::Filename,
            );
            ids.push(id);
        }
        project.files[0].analyzed_by = Some("old@1".into());
        project.set_clips_checked(&ids[3..4], false);
        let failed = HashMap::from([(ids[1].clone(), "broken".to_string())]);
        let skipped = HashSet::from([ids[2].clone()]);
        assert_eq!(pending(&project, &failed, &skipped), [ids[4].clone()]);
        assert!(project.add_manual_shot(&ids[4]).is_some());
        assert_eq!(pending(&project, &failed, &skipped), [ids[4].clone()]);
        let job = job_for(&project, &ids[4..5]);
        assert_eq!(job.files.len(), 1);
    }
}
