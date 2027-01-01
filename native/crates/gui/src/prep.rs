//! Editor media preparation: the loading screen before Shots, the background fill for ranges a
//! project gains later, and the shot-list thumbnails.
//!
//! The work runs in `borncut_core::media_prep` on worker threads. The UI keeps the prepared
//! sources of the current run; a run that was cancelled or replaced drops its late results.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use borncut_core::{CancelFlag, detector_for};
use borncut_core::media_prep::{
    PrepCache, PrepJob, PrepKind, PrepOutcome, RANGE_MARGIN_SECONDS, prepare_ranked_jobs,
};
use borncut_core::model::{MediaFile, Project};
use borncut_core::profile::NewShot;
use windows_reactor::*;

use crate::timeline::PreparedMap;
use crate::{App, Message, Screen};

/// Preparation workers. Measured on the 54-file project: 3 workers 58.6 s, 4 workers 51.6 s,
/// 6 workers 48.0 s cold; 4 keeps the margin under the 60 s target without the extra memory of 6.
pub(crate) const PREP_WORKERS: usize = 4;

/// The preparation run in progress.
pub(crate) struct PrepRun {
    pub generation: u64,
    pub cancel: CancelFlag,
    pub worker: crate::Worker,
    priorities: Priorities,
}

type Priorities = Arc<Mutex<std::collections::HashMap<String, usize>>>;

/// Whether a message from run `message_generation` still belongs to the current run. Results of
/// a cancelled or replaced run fail this check and are dropped.
pub(crate) fn belongs_to_run(current: Option<u64>, message_generation: u64) -> bool {
    current == Some(message_generation)
}

/// Jobs for every clip with shots and for the song: each shot plus a margin, clamped to the
/// source. Files that are not on disk are left out; they show no media.
pub(crate) fn prep_jobs(project: &Project) -> Vec<PrepJob> {
    let mut jobs = Vec::new();
    for file in &project.files {
        let seconds: Vec<(f64, f64)> = project
            .shots
            .iter()
            .filter(|shot| shot.source == file.id)
            .map(|shot| {
                (
                    (shot.start - RANGE_MARGIN_SECONDS).max(0.0),
                    (shot.end + RANGE_MARGIN_SECONDS).min(file.duration),
                )
            })
            .filter(|(start, end)| end > start)
            .collect();
        let mut seconds = seconds;
        // A clip without shots still needs a picture for its row.
        if seconds.is_empty() && (file.analyzed_by.is_some() || detector_for(file.game).is_none()) {
            let middle = file.duration / 2.0;
            seconds.push((middle, (middle + 0.5).min(file.duration)));
        }
        if seconds.is_empty() {
            continue;
        }
        jobs.push(PrepJob {
            id: file.path.display().to_string(),
            name: file.name.clone(),
            kind: PrepKind::Clip,
            source: file.path.clone(),
            duration: file.duration,
            seconds,
        });
    }
    if let Some(music) = &project.music {
        jobs.push(PrepJob {
            id: music.path.display().to_string(),
            name: music.title.clone(),
            kind: PrepKind::Song,
            source: music.path.clone(),
            duration: music.duration,
            seconds: Vec::new(),
        });
    }
    jobs
}

/// What the editor will want of one analysed clip, from the shots the detector found.
pub(crate) fn job_ahead(file: &MediaFile, shots: &[NewShot]) -> PrepJob {
    let mut seconds: Vec<(f64, f64)> = shots
        .iter()
        .map(|shot| {
            (
                (shot.start - RANGE_MARGIN_SECONDS).max(0.0),
                (shot.end + RANGE_MARGIN_SECONDS).min(file.duration),
            )
        })
        .filter(|(start, end)| end > start)
        .collect();
    if seconds.is_empty() {
        let middle = file.duration / 2.0;
        seconds.push((middle, (middle + 0.5).min(file.duration)));
    }
    PrepJob {
        id: file.path.display().to_string(),
        name: file.name.clone(),
        kind: PrepKind::Clip,
        source: file.path.clone(),
        duration: file.duration,
        seconds,
    }
}

/// Whether some job still lacks prepared data. Sources that failed are not retried until the
/// project changes, so one corrupt clip cannot keep the loading screen coming back.
fn priorities(project: &Project, timeline: &crate::timeline::TimelineState) -> std::collections::HashMap<String, usize> {
    use borncut_core::timeline_edit::TimelineLayout;
    let layout = TimelineLayout::from_project(project);
    let view = timeline.view_for(layout.duration());
    let mut distance = std::collections::HashMap::new();
    for clip in &layout.clips {
        let Some(file) = project.file(&project.shots[clip.shot_index].source) else { continue };
        let away = (clip.start_time() - timeline.playhead)
            .max(timeline.playhead - clip.end_time()).max(0.0);
        let visible = clip.end_time() >= view.view_start && clip.start_time() <= view.time(view.width);
        let score = if visible || away < 5.0 { away } else { 10_000.0 + away };
        distance.entry(&file.path).and_modify(|old: &mut f64| *old = old.min(score)).or_insert(score);
    }
    let mut ranked: Vec<_> = distance.into_iter().collect();
    ranked.sort_by(|(left, a), (right, b)| a.total_cmp(b).then_with(|| left.cmp(right)));
    ranked.into_iter().enumerate().map(|(rank, (path, _))| (path.display().to_string(), rank)).collect()
}

fn job_missing(job: &PrepJob, prepared: &PreparedMap) -> bool {
    match prepared.get(&job.source) {
        None => true,
        Some(entry) => match job.kind {
            PrepKind::Song => false,
            PrepKind::Clip => job
                .seconds
                .iter()
                .any(|(start, end)| !entry.covers_range(*start, *end)),
        },
    }
}

/// Background thread: prepares every job, reports progress and each outcome, then evicts
/// entries the project no longer uses and reports the end.
fn run_prep(
    generation: u64,
    ffmpeg: PathBuf,
    jobs: Vec<PrepJob>,
    keep: Vec<(PrepKind, PathBuf)>,
    cancel: CancelFlag,
    priorities: Priorities,
    completion: ComponentCompletion<Message>,
) {
    let (jobs, gone): (Vec<PrepJob>, Vec<PrepJob>) =
        jobs.into_iter().partition(|job| job.source.is_file());
    if !gone.is_empty() {
        let gone = gone.into_iter().map(|job| job.source).collect();
        let _ = completion.clone().complete(Message::PrepMissing(generation, gone));
    }
    let cache = PrepCache::from_env();
    // Everything the project uses stays cached, not only what this run prepares.
    let pinned: HashSet<String> = keep
        .iter()
        .filter_map(|(kind, source)| cache.key_for(*kind, source))
        .collect();
    let mut batch = Vec::new();
    let mut first = true;
    let song_id = jobs.iter().find(|job| job.kind == PrepKind::Song).map(|job| job.id.clone());
    let cancelled = prepare_ranked_jobs(
        &cache,
        &ffmpeg,
        jobs,
        PREP_WORKERS,
        &cancel,
        |job| {
            if job.kind == PrepKind::Song {
                return 0;
            }
            priorities.lock().unwrap_or_else(|error| error.into_inner())
                .get(&job.id).copied().unwrap_or(usize::MAX).saturating_add(1)
        },
        |_| {},
        |outcome| {
            let song = song_id.as_ref() == Some(&outcome.id);
            batch.push(outcome);
            if first || song || batch.len() >= PREP_WORKERS {
                first = false;
                let _ = completion.clone().complete(Message::PrepBatch {
                    generation, outcomes: std::mem::take(&mut batch),
                });
            }
        },
    );
    if !batch.is_empty() {
        let _ = completion.clone().complete(Message::PrepBatch { generation, outcomes: batch });
    }
    if !cancelled {
        cache.evict(&pinned);
    }
    let _ = completion.complete(Message::PrepFinished {
        generation,
        cancelled,
    });
}

impl App {
    pub(crate) fn prioritize_scrub_source(&self, source: &std::path::Path) {
        if let Some(run) = &self.prep {
            let mut ranks = run.priorities.lock().unwrap_or_else(|error| error.into_inner());
            for rank in ranks.values_mut() {
                *rank = rank.saturating_add(1);
            }
            ranks.insert(source.display().to_string(), 0);
        }
    }

    pub(crate) fn reprioritize_prep(&self) {
        if let Some(run) = &self.prep {
            *run.priorities.lock().unwrap_or_else(|error| error.into_inner()) =
                priorities(&self.project, &self.timeline);
        }
    }

    pub(crate) fn pause_scrub_backfill(&self) {
        if let Some((cancel, _)) = &self.scrub_backfill {
            cancel.cancel();
        }
    }

    pub(crate) fn fill_scrub_in_background(&mut self) {
        if self.playback.playing || self.prep.is_some() || self.prepared.is_empty() {
            return;
        }
        if self.scrub_backfill.as_ref().is_some_and(|(_, worker)| !worker.handle.is_finished()) {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else { return };
        let entries: Vec<_> = prep_jobs(&self.project).into_iter()
            .filter(|job| job.kind == PrepKind::Clip)
            .filter_map(|job| self.prepared.get(&job.source).cloned().map(|entry| (job.source, entry)))
            .collect();
        let cancel = CancelFlag::new();
        let stop = cancel.clone();
        self.scrub_backfill = Some((cancel, crate::spawn_worker(move || {
            for (source, entry) in entries {
                if stop.is_cancelled() {
                    break;
                }
                let _ = entry.fill_scrub(&ffmpeg, &source, &stop);
            }
        })));
    }

    /// Starts a preparation run, cancelling any run in progress. Returns `false` when there is
    /// nothing to prepare or FFmpeg is missing.
    fn start_prep_run(&mut self, context: &ComponentContext<Self>) -> bool {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return false;
        };
        let all = prep_jobs(&self.project);
        let keep = all
            .iter()
            .map(|job| (job.kind, job.source.clone()))
            .collect();
        // Only what is missing: a result per file already prepared would redraw the window for
        // each, long enough to freeze it for half a second on a large project.
        let jobs: Vec<PrepJob> = all
            .into_iter()
            .filter(|job| {
                !self.prep_failed.contains(&job.source) && job_missing(job, &self.prepared)
            })
            .collect();
        if jobs.is_empty() {
            return false;
        }
        let priorities = Arc::new(Mutex::new(priorities(&self.project, &self.timeline)));
        self.prep_generation = self.prep_generation.wrapping_add(1);
        let generation = self.prep_generation;
        let cancel = CancelFlag::new();
        let completion = context.completion();
        let stop = cancel.clone();
        let ranking = Arc::clone(&priorities);
        self.trace.log("prep_start", format!("generation={generation} jobs={}", jobs.len()));
        let worker = crate::spawn_worker(move || run_prep(generation, ffmpeg, jobs, keep, stop, ranking, completion));
        self.prep = Some(PrepRun { generation, cancel, worker, priorities });
        true
    }

    /// Starts a background fill when some range is still missing and no run is active.
    pub(crate) fn fill_prep_in_background(&mut self, context: &ComponentContext<Self>) {
        if self.prep.is_some() || self.playback.playing || self.beat_sync.running() || self.timeline.drag.is_some()
            || self.scrubbing.is_some() || !matches!(self.screen, Screen::Main)
            || self.tab != crate::Tab::Editor
        {
            return;
        }
        self.start_prep_run(context);
    }

    pub(crate) fn pause_prep(&self) {
        if let Some(run) = &self.prep {
            run.cancel.cancel();
        }
    }

    pub(crate) fn on_prep_batch(
        &mut self,
        generation: u64,
        outcomes: Vec<PrepOutcome>,
        context: &ComponentContext<Self>,
    ) {
        if !belongs_to_run(self.prep.as_ref().map(|run| run.generation), generation) {
            return;
        }
        let mut changed = false;
        for outcome in outcomes {
            let source = PathBuf::from(outcome.id);
            match outcome.result {
                Ok(prepared) => {
                    self.prepared.insert(source, prepared);
                    changed = true;
                }
                Err(borncut_core::media_prep::PrepError::Cancelled) => {}
                Err(_) => { self.prep_failed.insert(source); }
            }
        }
        if changed {
            self.prepared_revision = self.prepared_revision.wrapping_add(1);
            self.fill_shot_thumbs();
            self.schedule_media_refresh(context);
        }
    }

    pub(crate) fn on_prep_finished(
        &mut self,
        generation: u64,
        cancelled: bool,
        context: &ComponentContext<Self>,
    ) {
        if !belongs_to_run(self.prep.as_ref().map(|run| run.generation), generation) {
            return;
        }
        self.prep.take();
        self.trace.log("prep_finished", format!("generation={generation} cancelled={cancelled}"));
        // Clips that arrived while this run was working.
        self.fill_prep_in_background(context);
        self.fill_scrub_in_background();
    }

    /// Cancel on the loading screen: back to Clips at once. The run's late results are dropped;
    /// whatever finished stays on disk, so the next attempt resumes from it.
    pub(crate) fn cancel_prep_gate(&mut self) {
        if let Some(run) = self.prep.take() {
            run.cancel.cancel();
        }
        self.cancel_import();
        self.import.gate = false;
        self.screen = Screen::Main;
    }

    /// Shot-list thumbnails: the grid tile at each shot's middle, once its source is prepared.
    pub(crate) fn fill_shot_thumbs(&mut self) {
        for shot in &self.project.shots {
            if self.thumbs.contains_key(&shot.id) {
                continue;
            }
            let Some(file) = self.project.file(&shot.source) else {
                continue;
            };
            let Some(prepared) = self.prepared.get(&file.path) else {
                continue;
            };
            let time = ((shot.detected_in + shot.detected_out) / 2.0)
                .clamp(0.0, (file.duration - 0.05).max(0.0));
            if let Some(path) = prepared.tile_path(time) {
                self.thumbs.insert(shot.id.clone(), path);
            }
        }
    }

    /// The loading screen: BornCut lockup, spinner, one phase label with the real percent, the
    /// bar and Cancel. Nothing else is shown.
    pub(crate) fn preparing_view(
        &self,
        percent: Option<f64>,
        context: &mut ViewContext<Self>,
    ) -> View {
        let phase = if self.scan.is_some() {
            "Reading files"
        } else if self.import.job.is_some() {
            "Analyzing"
        } else {
            "Preparing timeline"
        };
        let label = match percent {
            Some(value) => format!("{phase} {value:.0}%"),
            None => phase.to_string(),
        };
        let mark = self.loading_banner();
        let spinner = ProgressRing::new()
            .is_active(true)
            .width(28.0)
            .height(28.0)
            .horizontal_alignment(HorizontalAlignment::Center);
        let phase = TextBlock::new()
            .text(label)
            .font_size(16.0)
            .opacity(0.72)
            .horizontal_alignment(HorizontalAlignment::Center);
        let bar = ProgressBar::new()
            .minimum(0.0)
            .maximum(100.0)
            .value(percent.unwrap_or(0.0).clamp(0.0, 100.0))
            .is_indeterminate(percent.is_none())
            .width(320.0)
            .horizontal_alignment(HorizontalAlignment::Center);
        let cancel = Button::new()
            .content("Cancel")
            .automation_name("Cancel preparing")
            .horizontal_alignment(HorizontalAlignment::Center)
            .on_click(context.callback(|()| Message::PrepCancel));
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((mark, spinner, phase, bar, cancel))
            .into()
    }

    pub(crate) fn loading_banner(&self) -> View {
        match crate::asset_path(loading_lockup(self.dark))
            .and_then(|path| Image::new().source_file(path).ok())
        {
            Some(image) => image
                .width(234.0)
                .height(72.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .into(),
            None => Border::new()
                .height(72.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(
                    TextBlock::new()
                        .text("BornCut")
                        .font_size(28.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .vertical_alignment(VerticalAlignment::Center),
                )
                .into(),
        }
    }
}

fn loading_lockup(dark: bool) -> &'static str {
    use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, GetSysColor};
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};

    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    let found = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            std::ptr::from_mut(&mut contrast).cast(),
            0,
        )
    };
    let dark = if found != 0 && contrast.dwFlags & HCF_HIGHCONTRASTON != 0 {
        let background = unsafe { GetSysColor(COLOR_WINDOW) };
        let red = background & 255;
        let green = (background >> 8) & 255;
        let blue = (background >> 16) & 255;
        299 * red + 587 * green + 114 * blue < 128_000
    } else {
        dark
    };
    if dark { "borncut-logo.png" } else { "borncut-light.png" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_current_run_is_accepted() {
        assert!(belongs_to_run(Some(3), 3));
        assert!(!belongs_to_run(Some(4), 3), "a replaced run is dropped");
        assert!(!belongs_to_run(None, 3), "a cancelled run (no current run) is dropped");
        assert!(!belongs_to_run(None, 3), "a cancelled run is dropped");
    }
}
