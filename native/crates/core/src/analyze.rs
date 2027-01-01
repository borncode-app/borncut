//! Runs a `GameProfile` over the project's files, stores events and shots, and applies the
//! re-analysis policy when a file analyzed by an older detector tag is processed again.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;

use crate::CancelFlag;
use crate::apex::ScanDecode;
use crate::cache::DetectCache;
use crate::model::{MediaEvent, MediaFile, Project, Shot, ShotKind, clamp_range};
use crate::profile::{DetectOutput, GameProfile};

/// Shortest shot detection may propose, in seconds. Own-knock windows are 1.6 s; a window the
/// file start clips shorter than this is dropped rather than offered as a shot.
pub const MIN_DETECTED_SHOT_SECONDS: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub struct AnalyzeProgress {
    /// 1-based index of the file being analyzed.
    pub file_index: usize,
    pub file_count: usize,
    /// 0..=1 within the current file.
    pub file_progress: f64,
    pub file_name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnalyzeSummary {
    pub cancelled: bool,
    pub analyzed: usize,
    pub shots_added: usize,
    pub events_added: usize,
    pub already_analyzed: usize,
    /// Files whose detection came from the cache without running the detector (also counted in
    /// `analyzed`, `shots_added` and `events_added` because their results were stored).
    pub cache_hits: usize,
    pub failed: Vec<(String, String)>,
}

/// `Some("profile@version")` marker stored on files the detector has processed.
pub fn analyzed_tag(profile: &dyn GameProfile) -> String {
    format!("{}@{}", profile.id(), profile.version())
}

/// Default worker count for analysis: 2 with at least 3 logical CPUs, otherwise 1.
pub fn default_analyze_jobs() -> usize {
    if std::thread::available_parallelism().is_ok_and(|count| count.get() >= 3) {
        2
    } else {
        1
    }
}

/// Decode backend mix for one parallel analysis run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanWorkerPlan {
    /// Workers decoding video with NVDEC.
    pub cuda_workers: usize,
    /// Workers decoding video in software on the CPU.
    pub software_workers: usize,
}

impl ScanWorkerPlan {
    pub fn total(&self) -> usize {
        self.cuda_workers + self.software_workers
    }
}

/// Chooses the scan worker mix for `jobs` requested workers.
///
/// Measured aggregate decode throughput: software H.264 workers saturate the CPU at ~10-11x
/// realtime, and NVDEC alone caps at ~9-10x. One NVDEC worker beside up to 2 software workers
/// (at most 3 active workers) mixes GPU and CPU decode for ~14.6-15.2x aggregate using ~8 CPU
/// cores; extra software workers beyond 2 only compete for the saturated CPU (5 software + 1
/// CUDA showed no gain over pure software). A single stream stays on software decode because
/// one NVDEC stream is no faster than one software stream and adds GPU download overhead.
/// Without CUDA decode the existing `jobs` software workers are kept unchanged.
pub fn plan_scan_workers(jobs: usize, cuda: bool) -> ScanWorkerPlan {
    let jobs = jobs.max(1);
    if cuda && jobs >= 2 {
        ScanWorkerPlan {
            cuda_workers: 1,
            software_workers: (jobs - 1).min(2),
        }
    } else {
        ScanWorkerPlan {
            cuda_workers: 0,
            software_workers: jobs,
        }
    }
}

/// Files that `analyze_files` would look at: in an enabled group, matching the profile's game,
/// and not yet analyzed by this profile version (files analyzed by an older tag are pending
/// re-analysis; missing files stay listed and are reported when analysis runs).
pub fn pending_files(project: &Project, profile: &dyn GameProfile) -> Vec<String> {
    let tag = analyzed_tag(profile);
    project
        .files
        .iter()
        .filter(|file| file.game == profile.game())
        .filter(|file| project.clip_checked(file))
        .filter(|file| source_needs_analysis(project, file, &tag))
        .map(|file| file.id.clone())
        .collect()
}

fn source_needs_analysis(project: &Project, file: &MediaFile, tag: &str) -> bool {
    file.analyzed_by.as_deref() != Some(tag)
        || project
            .analyzed_sources
            .get(&file.id)
            .is_some_and(|previous| {
                crate::media_cache::media_identity(&file.path).as_ref() != Some(previous)
            })
}

/// Analyzes files in project order. Fresh files append events and shots at the end in file
/// order; files previously analyzed by an older profile tag follow the re-analysis policy
/// documented on `apply_detection` (unedited detector output is replaced in place, user edits
/// are kept). Progress is reported through `progress`; `cancel` stops after the current step.
pub fn analyze_files(
    project: &mut Project,
    ffmpeg: &Path,
    profile: &dyn GameProfile,
    cancel: &CancelFlag,
    mut progress: impl FnMut(&AnalyzeProgress),
) -> AnalyzeSummary {
    analyze_project(project, ffmpeg, profile, cancel, &mut progress, None, 1)
}

/// Like `analyze_files`, with an optional persistent detection cache and up to `jobs` worker
/// threads.
///
/// Files are selected in project order exactly like `analyze_files`. Cache hits reuse the stored
/// raw detection re-derived under the current rules (counted in `cache_hits`) and misses run
/// `profile.detect` and store the result when successful. Detections run in parallel, but results
/// are applied in file order so event/shot ids, re-analysis replacements and list order are
/// identical to the sequential run regardless of completion order. Progress callbacks are always
/// invoked on the calling thread (workers marshal through a channel). Cancelling stops launching
/// new files, waits for in-flight workers, marks `cancelled` and keeps results that already
/// completed.
pub fn analyze_project(
    project: &mut Project,
    ffmpeg: &Path,
    profile: &dyn GameProfile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(&AnalyzeProgress),
    cache: Option<&DetectCache>,
    jobs: usize,
) -> AnalyzeSummary {
    let mut summary = AnalyzeSummary::default();
    if !profile.has_detector() {
        return summary;
    }
    let tag = analyzed_tag(profile);
    let candidates: Vec<String> = project
        .files
        .iter()
        .filter(|file| file.game == profile.game())
        .filter(|file| project.clip_checked(file))
        .map(|file| file.id.clone())
        .collect();
    let todo: Vec<String> = candidates
        .iter()
        .filter(|id| {
            project
                .file(id)
                .is_some_and(|file| source_needs_analysis(project, file, &tag))
        })
        .cloned()
        .collect();
    summary.already_analyzed = candidates.len() - todo.len();
    if todo.is_empty() {
        return summary;
    }
    let jobs = jobs.clamp(1, todo.len());
    if jobs <= 1 {
        analyze_sequential(
            project,
            ffmpeg,
            profile,
            cancel,
            progress,
            cache,
            &todo,
            &tag,
            &mut summary,
        );
    } else {
        analyze_parallel(
            project,
            ffmpeg,
            profile,
            cancel,
            progress,
            cache,
            &todo,
            &tag,
            jobs,
            &mut summary,
        );
    }
    summary
}

/// Whether the detector proposes this shot to start enabled. Assists and unsupported
/// standalone eliminations start off; everything else starts on.
fn proposed_enabled(kind: ShotKind, reason: &str) -> bool {
    match kind {
        ShotKind::Assist => false,
        ShotKind::Eliminated if reason.to_ascii_lowercase().contains("unsupported") => false,
        _ => true,
    }
}

/// Whether a legacy shot (written before `Shot::detected_enabled` existed) appeared to start
/// enabled. Uses the kind/reason rule plus the round-2 overlap guard: a disabled validated
/// elimination that overlaps another enabled shot from the same file with the same old tag was
/// disabled by the detector, not the user. A user who disabled a validated elimination that
/// overlaps nothing is still treated as edited.
fn legacy_proposed_enabled(shot: &Shot, all_shots: &[Shot], old_tag: &str) -> bool {
    let base = proposed_enabled(shot.kind, &shot.reason);
    if base
        && shot.kind == ShotKind::Eliminated
        && !shot.enabled
        && !shot.reason.to_ascii_lowercase().contains("unsupported")
    {
        let overlaps_enabled_old = all_shots.iter().any(|other| {
            other.id != shot.id
                && other.source == shot.source
                && other.profile.as_deref() == Some(old_tag)
                && other.enabled
                && shot.start < other.end
                && other.start < shot.end
        });
        if overlaps_enabled_old {
            return false;
        }
    }
    base
}

/// A previously detected shot that may be replaced when its file is re-analyzed under a newer
/// detector tag: non-manual, carrying the file's old profile tag, still at its detected range
/// and still at the detector's proposed enabled state. New-style shots compare against their
/// stored `detected_enabled`; legacy shots use `legacy_proposed_enabled`. Anything the user
/// changed is kept.
fn is_replaceable_old_shot(shot: &Shot, all_shots: &[Shot], file_id: &str, old_tag: &str) -> bool {
    shot.source == file_id
        && !shot.manual
        && shot.profile.as_deref() == Some(old_tag)
        && shot.is_detected_range()
        && shot.detected_enabled.map_or_else(
            || shot.enabled == legacy_proposed_enabled(shot, all_shots, old_tag),
            |proposed| shot.enabled == proposed,
        )
}

/// Two ranges of one kind describe the same event when they overlap by at least half of the
/// shorter one. Adjacent or barely touching ranges are different events.
fn same_event(a_start: f64, a_end: f64, b_start: f64, b_end: f64) -> bool {
    let overlap = a_end.min(b_end) - a_start.max(b_start);
    let shorter = (a_end - a_start).min(b_end - b_start);
    overlap > 0.0 && overlap >= 0.5 * shorter
}

/// Applies one file's detected events and shots and marks it analyzed by `tag`. Returns
/// `(events_added, shots_added)`, counting only the new events/shots.
///
/// Fresh files (`analyzed_by` is `None` or already `tag`) append events and shots at the end in
/// file order. When a file was previously analyzed by an older tag (`old_tag != tag`), the
/// re-analysis policy replaces detector output without discarding user work:
/// - Events with `source == file_id` are removed (detector output, not user-editable) and the
///   new events are appended.
/// - Old non-manual shots with `source == file_id`, `profile == Some(old_tag)`, the untouched
///   detected range (`Shot::is_detected_range`) and the detector's proposed enabled state are
///   replaced by the new shots. Manual shots, trims/extensions, toggled enabled state, and shots
///   with no/other profile tag are kept untouched. A kept shot that overlaps a new detector shot
///   is left alongside it (no reconciliation).
/// - New detector shots record the detector's proposed enabled state in
///   `Shot::detected_enabled`. New-style old shots compare `enabled` against that stored
///   proposal. Legacy shots (`detected_enabled == None`) fall back to the kind/reason rule plus
///   the round-2 overlap-guard heuristic (`legacy_proposed_enabled`): a disabled validated
///   elimination overlapping another enabled old-tag shot of the same file is replaced.
///   Narrow legacy ambiguity: a round-2 user-disabled validated elimination that overlaps
///   another enabled old-tag shot is indistinguishable from the detector's overlap guard and is
///   replaced; nothing in round-2 projects distinguishes the two.
/// - The new shots are inserted where the first replaced old shot was. If nothing was replaced
///   they go immediately after the last remaining shot of this file (or at the end). Kept shots
///   keep their relative order.
fn apply_detection(
    project: &mut Project,
    tag: &str,
    file_id: &str,
    file_duration: f64,
    output: DetectOutput,
) -> (usize, usize) {
    let old_tag = project
        .file(file_id)
        .and_then(|file| file.analyzed_by.clone());

    let mut events_added = 0;
    // Events are detector output for this file whatever tag they came from, so they are replaced.
    project.events.retain(|event| event.source != file_id);
    for event in output.events {
        let id = project.alloc_id("e");
        project.events.push(MediaEvent {
            id,
            source: file_id.to_string(),
            kind: event.kind,
            start: event.start.max(0.0),
            end: event.end.max(event.start.max(0.0)),
            label: event.label,
            score: event.score,
        });
        events_added += 1;
    }

    // Which old shots this detection replaces. Everything else of this file stays, and a new
    // detection of an event that a kept shot already covers is not added beside it.
    let replaceable: Vec<bool> = match &old_tag {
        Some(old) => {
            let all_shots = &project.shots;
            all_shots
                .iter()
                .map(|shot| is_replaceable_old_shot(shot, all_shots, file_id, old))
                .collect()
        }
        None => vec![false; project.shots.len()],
    };
    let kept_same_file: Vec<Shot> = project
        .shots
        .iter()
        .zip(&replaceable)
        .filter(|(shot, replace)| !**replace && shot.source == file_id)
        .map(|(shot, _)| shot.clone())
        .collect();

    let mut new_shots: Vec<Shot> = Vec::new();
    for new_shot in output.shots {
        let (start, end) = clamp_range(new_shot.start, new_shot.end, file_duration);
        // Detection never proposes a shot shorter than this. The editor's 0.10 s floor is for
        // trims; a clipped detector window at the start of a file used to become a 6-frame shot.
        if end - start < MIN_DETECTED_SHOT_SECONDS {
            continue;
        }
        let covered = kept_same_file
            .iter()
            .chain(new_shots.iter())
            .any(|shot| {
                let (from, to) = shot
                    .timing
                    .map_or((shot.start, shot.end), |t| (t.base_start, t.base_end));
                shot.kind == new_shot.kind && same_event(from, to, start, end)
            });
        if covered {
            continue;
        }
        let id = project.alloc_id("s");
        // Apex option A: only own-knock shots start included. Other games keep the
        // detector's proposal, with assists and unsupported eliminations off.
        let apex = project
            .file(file_id)
            .is_some_and(|file| file.game == crate::model::GameId::Apex);
        let enabled = if apex {
            new_shot.enabled && new_shot.kind.has_own_knock()
        } else {
            new_shot.enabled && new_shot.kind.default_enabled()
        };
        new_shots.push(Shot {
            id,
            source: file_id.to_string(),
            start,
            end,
            detected_in: start,
            detected_out: end,
            kind: new_shot.kind,
            reason: new_shot.reason,
            score: new_shot.score,
            enabled,
            detected_enabled: Some(enabled),
            manual: false,
            profile: Some(tag.to_string()),
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: Default::default(),
        });
    }

    // Replaced shots go; new shots take the first replaced slot, or follow this file's last shot.
    let first_removed = replaceable.iter().position(|&replace| replace);
    let mut kept = Vec::with_capacity(project.shots.len());
    for (shot, replace) in project.shots.drain(..).zip(replaceable) {
        if !replace {
            kept.push(shot);
        }
    }
    let insert_at = match first_removed {
        Some(index) => index,
        None => kept
            .iter()
            .rposition(|shot| shot.source == file_id)
            .map_or(kept.len(), |index| index + 1),
    };
    let shots_added = new_shots.len();
    kept.splice(insert_at..insert_at, new_shots);
    project.shots = kept;

    if let Some(stored) = project.file_mut(file_id) {
        stored.analyzed_by = Some(tag.to_string());
        let path = stored.path.clone();
        if let Some(identity) = crate::media_cache::media_identity(&path) {
            project
                .analyzed_sources
                .insert(file_id.to_string(), identity);
        }
    }
    (events_added, shots_added)
}

#[allow(clippy::too_many_arguments)]
fn analyze_sequential(
    project: &mut Project,
    ffmpeg: &Path,
    profile: &dyn GameProfile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(&AnalyzeProgress),
    cache: Option<&DetectCache>,
    todo: &[String],
    tag: &str,
    summary: &mut AnalyzeSummary,
) {
    let file_count = todo.len();
    for (index, file_id) in todo.iter().enumerate() {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        let Some(file) = project.file(file_id).cloned() else {
            continue;
        };
        let report = AnalyzeProgress {
            file_index: index + 1,
            file_count,
            file_progress: 0.0,
            file_name: file.name.clone(),
        };
        progress(&report);
        if !file.exists() {
            summary
                .failed
                .push((file.name.clone(), "Source file is missing.".to_string()));
            continue;
        }
        if let Some(output) = cache.and_then(|cache| cache.load(profile, &file)) {
            let (events_added, shots_added) =
                apply_detection(project, tag, file_id, file.duration, output);
            summary.analyzed += 1;
            summary.events_added += events_added;
            summary.shots_added += shots_added;
            summary.cache_hits += 1;
            continue;
        }
        let mut last_reported = -1i32;
        let result = profile.detect(ffmpeg, &file, cancel, &mut |fraction| {
            let stepped = (fraction.clamp(0.0, 1.0) * 100.0) as i32;
            if stepped != last_reported {
                last_reported = stepped;
                progress(&AnalyzeProgress {
                    file_index: index + 1,
                    file_count,
                    file_progress: fraction.clamp(0.0, 1.0),
                    file_name: file.name.clone(),
                });
            }
        });
        match result {
            Ok(output) => {
                if let Some(cache) = cache {
                    cache.store(profile, &file, &output);
                }
                let (events_added, shots_added) =
                    apply_detection(project, tag, file_id, file.duration, output);
                summary.analyzed += 1;
                summary.events_added += events_added;
                summary.shots_added += shots_added;
            }
            Err(error) => {
                if cancel.is_cancelled() || error.message == "Cancelled" {
                    summary.cancelled = true;
                    break;
                }
                summary.failed.push((file.name.clone(), error.message));
            }
        }
    }
}

enum WorkerEvent {
    Progress(AnalyzeProgress),
    Finished(Vec<(usize, FileOutcome)>),
}

struct FileOutcome {
    file_id: String,
    file_name: String,
    file_duration: f64,
    kind: OutcomeKind,
}

enum OutcomeKind {
    Missing,
    Completed { output: DetectOutput, cached: bool },
    Cancelled,
    Failed { message: String },
}

#[allow(clippy::too_many_arguments)]
fn analyze_worker(
    ffmpeg: &Path,
    profile: &dyn GameProfile,
    cancel: &CancelFlag,
    cache: Option<&DetectCache>,
    files: &[(String, MediaFile)],
    next_index: &AtomicUsize,
    tx: &Sender<WorkerEvent>,
    decode: ScanDecode,
) {
    let mut outcomes = Vec::new();
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let index = next_index.fetch_add(1, Ordering::SeqCst);
        let Some((file_id, file)) = files.get(index) else {
            break;
        };
        let report = |fraction: f64| {
            let _ = tx.send(WorkerEvent::Progress(AnalyzeProgress {
                file_index: index + 1,
                file_count: files.len(),
                file_progress: fraction,
                file_name: file.name.clone(),
            }));
        };
        report(0.0);
        let kind = if !file.exists() {
            OutcomeKind::Missing
        } else if let Some(output) = cache.and_then(|cache| cache.load(profile, file)) {
            report(1.0);
            OutcomeKind::Completed {
                output,
                cached: true,
            }
        } else {
            let mut last_reported = -1i32;
            let mut detect_with = |decode: ScanDecode| {
                last_reported = -1;
                profile.detect_with_decode(
                    ffmpeg,
                    file,
                    cancel,
                    &mut |fraction| {
                        let stepped = (fraction.clamp(0.0, 1.0) * 100.0) as i32;
                        if stepped != last_reported {
                            last_reported = stepped;
                            report(fraction.clamp(0.0, 1.0));
                        }
                    },
                    decode,
                )
            };
            let mut result = detect_with(decode);
            if decode == ScanDecode::Cuda
                && !cancel.is_cancelled()
                && matches!(&result, Err(error) if error.message != "Cancelled")
            {
                // NVDEC rejects some clips (e.g. 10-bit/4:2:2); retry once in software so the
                // same file still analyzes with identical selection results.
                result = detect_with(ScanDecode::Software);
            }
            match result {
                Ok(output) => {
                    if let Some(cache) = cache {
                        cache.store(profile, file, &output);
                    }
                    OutcomeKind::Completed {
                        output,
                        cached: false,
                    }
                }
                Err(error) => {
                    if cancel.is_cancelled() || error.message == "Cancelled" {
                        OutcomeKind::Cancelled
                    } else {
                        OutcomeKind::Failed {
                            message: error.message,
                        }
                    }
                }
            }
        };
        outcomes.push((
            index,
            FileOutcome {
                file_id: file_id.clone(),
                file_name: file.name.clone(),
                file_duration: file.duration,
                kind,
            },
        ));
    }
    let _ = tx.send(WorkerEvent::Finished(outcomes));
}

#[allow(clippy::too_many_arguments)]
fn analyze_parallel(
    project: &mut Project,
    ffmpeg: &Path,
    profile: &dyn GameProfile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(&AnalyzeProgress),
    cache: Option<&DetectCache>,
    todo: &[String],
    tag: &str,
    jobs: usize,
    summary: &mut AnalyzeSummary,
) {
    let files: Vec<(String, MediaFile)> = todo
        .iter()
        .filter_map(|file_id| {
            project
                .file(file_id)
                .map(|file| (file_id.clone(), file.clone()))
        })
        .collect();
    let file_count = files.len();
    // Probe NVDEC once per analyze run for profiles with a hardware-decode path: with CUDA
    // decode available, parallel analysis runs 1 CUDA worker + min(jobs - 1, 2) software workers
    // (at most 3 active workers) so GPU and CPU decode overlap; without it (or for profiles
    // without hardware decode), the existing `jobs` software workers are used.
    let cuda = profile.supports_hw_decode() && crate::render::detect_cuda_decode(ffmpeg);
    let plan = plan_scan_workers(jobs, cuda);
    let worker_count = plan.total().clamp(1, file_count.max(1));
    let next_index = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<WorkerEvent>();
    let mut outcomes: Vec<Option<FileOutcome>> = (0..file_count).map(|_| None).collect();
    let job_scope = crate::proc::current_scope();
    thread::scope(|scope| {
        for worker_index in 0..worker_count {
            let decode = if worker_index < plan.cuda_workers {
                ScanDecode::Cuda
            } else {
                ScanDecode::Software
            };
            let tx = tx.clone();
            let files = &files;
            let next_index = &next_index;
            let job_scope = job_scope.clone();
            scope.spawn(move || {
                // FFmpeg started here belongs to the same background job as its caller.
                let _scope = job_scope.as_ref().map(crate::proc::ProcScope::enter);
                analyze_worker(
                    ffmpeg, profile, cancel, cache, files, next_index, &tx, decode,
                );
            });
        }
        drop(tx);
        let mut finished = 0usize;
        while finished < worker_count {
            match rx.recv() {
                Ok(WorkerEvent::Progress(report)) => progress(&report),
                Ok(WorkerEvent::Finished(worker_outcomes)) => {
                    finished += 1;
                    for (index, outcome) in worker_outcomes {
                        if let Some(slot) = outcomes.get_mut(index) {
                            *slot = Some(outcome);
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Apply in file order so ids and list order match the sequential run exactly.
    for slot in &mut outcomes {
        let Some(outcome) = slot.take() else {
            if cancel.is_cancelled() {
                summary.cancelled = true;
            }
            continue;
        };
        match outcome.kind {
            OutcomeKind::Missing => summary
                .failed
                .push((outcome.file_name, "Source file is missing.".to_string())),
            OutcomeKind::Cancelled => {
                summary.cancelled = true;
            }
            OutcomeKind::Failed { message } => {
                summary.failed.push((outcome.file_name, message));
            }
            OutcomeKind::Completed { output, cached } => {
                let (events_added, shots_added) = apply_detection(
                    project,
                    tag,
                    &outcome.file_id,
                    outcome.file_duration,
                    output,
                );
                summary.analyzed += 1;
                summary.events_added += events_added;
                summary.shots_added += shots_added;
                if cached {
                    summary.cache_hits += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaInfo;
    use crate::model::{EventKind, GameId, GameSource, Project, ShotKind};
    use crate::profile::{DetectError, GameProfile, NewEvent, NewShot, TestProfile};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn project_with_files(dir: &Path, count: usize) -> Project {
        let mut project = Project::default();
        for index in 0..count {
            let path = dir.join(format!("Apex Legends clip {index}.mp4"));
            std::fs::write(&path, b"x").unwrap();
            let info = MediaInfo {
                duration: 40.0,
                size: 1,
                width: 1920,
                height: 1080,
                fps: 60.0,
                has_audio: true,
            };
            project.add_file(&path, &info, GameId::Apex, GameSource::Filename);
        }
        project
    }

    /// A fresh project pointing at the same files (same list order, `analyzed_by = None`).
    fn fresh_project_using(source: &Project) -> Project {
        let mut fresh = Project::default();
        for file in &source.files {
            let info = MediaInfo {
                duration: file.duration,
                size: file.size,
                width: file.width,
                height: file.height,
                fps: file.fps,
                has_audio: file.has_audio,
            };
            fresh.add_file(&file.path, &info, file.game, file.game_source);
        }
        fresh
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("borncut-analyze-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct VersionedTestProfile {
        version: &'static str,
    }

    impl GameProfile for VersionedTestProfile {
        fn id(&self) -> &'static str {
            "test"
        }

        fn game(&self) -> GameId {
            GameId::Apex
        }

        fn version(&self) -> &'static str {
            self.version
        }

        fn detect(
            &self,
            ffmpeg: &Path,
            file: &MediaFile,
            cancel: &CancelFlag,
            progress: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, DetectError> {
            TestProfile { delay_ms: 0 }.detect(ffmpeg, file, cancel, progress)
        }
    }

    /// Files whose name contains `slow` wait for cancellation; the rest return one shot/event.
    struct GatedProfile;

    impl GameProfile for GatedProfile {
        fn id(&self) -> &'static str {
            "gated"
        }

        fn game(&self) -> GameId {
            GameId::Apex
        }

        fn version(&self) -> &'static str {
            "1"
        }

        fn detect(
            &self,
            _ffmpeg: &Path,
            file: &MediaFile,
            cancel: &CancelFlag,
            progress: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, DetectError> {
            if file.name.contains("fail") {
                progress(0.0);
                return Err(DetectError::new("Gated failure", ""));
            }
            if file.name.contains("slow") {
                progress(0.0);
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                return Err(DetectError::cancelled());
            }
            progress(0.0);
            progress(1.0);
            Ok(DetectOutput {
                events: vec![NewEvent {
                    kind: EventKind::Fight,
                    start: 1.0,
                    end: 3.0,
                    label: "Fast fight".into(),
                    score: 0.9,
                }],
                shots: vec![NewShot {
                    start: 1.0,
                    end: 3.0,
                    kind: ShotKind::Fight,
                    reason: "Fast fight".into(),
                    score: 0.9,
                    enabled: true,
                }],
                raw: None,
            })
        }
    }

    /// A distinct newer detector for the same game (`test@2`): one fight and one assist.
    struct NextTestProfile;

    impl GameProfile for NextTestProfile {
        fn id(&self) -> &'static str {
            "test"
        }

        fn game(&self) -> GameId {
            GameId::Apex
        }

        fn version(&self) -> &'static str {
            "2"
        }

        fn detect(
            &self,
            _ffmpeg: &Path,
            _file: &MediaFile,
            _cancel: &CancelFlag,
            progress: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, DetectError> {
            progress(1.0);
            Ok(DetectOutput {
                events: vec![NewEvent {
                    kind: EventKind::Fight,
                    start: 5.0,
                    end: 7.0,
                    label: "Next fight".into(),
                    score: 0.9,
                }],
                shots: vec![
                    NewShot {
                        start: 5.0,
                        end: 7.0,
                        kind: ShotKind::Fight,
                        reason: "Next fight".into(),
                        score: 0.9,
                        enabled: true,
                    },
                    NewShot {
                        start: 30.0,
                        end: 32.0,
                        kind: ShotKind::Assist,
                        reason: "Next assist".into(),
                        score: 0.7,
                        enabled: false,
                    },
                ],
                raw: None,
            })
        }
    }

    /// Fails on CUDA decode (optionally cancelling first) and succeeds in software; records
    /// every decode backend attempt.
    struct DecodeRecordingProfile {
        attempts: std::sync::Mutex<Vec<ScanDecode>>,
        cancel_on_cuda: bool,
    }

    impl GameProfile for DecodeRecordingProfile {
        fn id(&self) -> &'static str {
            "decode-recording"
        }

        fn game(&self) -> GameId {
            GameId::Apex
        }

        fn version(&self) -> &'static str {
            "1"
        }

        fn detect(
            &self,
            _ffmpeg: &Path,
            _file: &MediaFile,
            _cancel: &CancelFlag,
            _progress: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, DetectError> {
            unreachable!("worker analysis calls detect_with_decode")
        }

        fn detect_with_decode(
            &self,
            _ffmpeg: &Path,
            _file: &MediaFile,
            cancel: &CancelFlag,
            progress: &mut dyn FnMut(f64),
            decode: ScanDecode,
        ) -> Result<DetectOutput, DetectError> {
            self.attempts.lock().unwrap().push(decode);
            progress(0.5);
            match decode {
                ScanDecode::Cuda => {
                    if self.cancel_on_cuda {
                        cancel.cancel();
                    }
                    Err(DetectError::new("CUDA decode failed", ""))
                }
                ScanDecode::Software => Ok(DetectOutput::default()),
            }
        }
    }

    fn run_worker_with_profile(
        profile: &DecodeRecordingProfile,
        cancel: &CancelFlag,
        dir_name: &str,
    ) -> (Vec<ScanDecode>, Option<OutcomeKind>) {
        let dir = temp_dir(dir_name);
        let project = project_with_files(&dir, 1);
        let file = project.files[0].clone();
        let files = vec![(file.id.clone(), file)];
        let (tx, rx) = mpsc::channel();
        analyze_worker(
            Path::new("ffmpeg"),
            profile,
            cancel,
            None,
            &files,
            &AtomicUsize::new(0),
            &tx,
            ScanDecode::Cuda,
        );
        drop(tx);
        let mut kind = None;
        for event in rx {
            if let WorkerEvent::Finished(outcomes) = event {
                assert_eq!(outcomes.len(), 1);
                kind = Some(outcomes.into_iter().next().unwrap().1.kind);
            }
        }
        let attempts = profile.attempts.lock().unwrap().clone();
        let _ = std::fs::remove_dir_all(&dir);
        (attempts, kind)
    }

    #[test]
    fn analyze_worker_retries_cuda_failure_once_in_software() {
        let profile = DecodeRecordingProfile {
            attempts: std::sync::Mutex::new(Vec::new()),
            cancel_on_cuda: false,
        };
        let (attempts, kind) =
            run_worker_with_profile(&profile, &CancelFlag::new(), "decode-retry");
        assert_eq!(attempts, vec![ScanDecode::Cuda, ScanDecode::Software]);
        assert!(matches!(
            kind,
            Some(OutcomeKind::Completed { cached: false, .. })
        ));
    }

    #[test]
    fn analyze_worker_does_not_retry_cuda_failure_when_cancelled() {
        let profile = DecodeRecordingProfile {
            attempts: std::sync::Mutex::new(Vec::new()),
            cancel_on_cuda: true,
        };
        let cancel = CancelFlag::new();
        let (attempts, kind) = run_worker_with_profile(&profile, &cancel, "decode-retry-cancel");
        assert_eq!(attempts, vec![ScanDecode::Cuda]);
        assert!(matches!(kind, Some(OutcomeKind::Cancelled)));
    }

    #[test]
    fn default_analyze_jobs_stays_between_one_and_two() {
        let jobs = default_analyze_jobs();
        assert!((1..=2).contains(&jobs));
        let logical = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1);
        let expected = if logical >= 3 { 2 } else { 1 };
        assert_eq!(jobs, expected);
    }

    #[test]
    fn scan_worker_plan_mixes_one_cuda_and_up_to_two_software_workers() {
        let plan = |jobs, cuda| {
            let plan = plan_scan_workers(jobs, cuda);
            (plan.cuda_workers, plan.software_workers, plan.total())
        };
        // CUDA available: a single stream stays on software; parallel runs mix
        // 1 CUDA worker with at most 2 software workers (3 active workers max).
        assert_eq!(plan(1, true), (0, 1, 1));
        assert_eq!(plan(2, true), (1, 1, 2));
        assert_eq!(plan(3, true), (1, 2, 3));
        assert_eq!(plan(6, true), (1, 2, 3));
        // Without CUDA the requested software worker count is kept.
        assert_eq!(plan(1, false), (0, 1, 1));
        assert_eq!(plan(2, false), (0, 2, 2));
        assert_eq!(plan(3, false), (0, 3, 3));
        assert_eq!(plan(6, false), (0, 6, 6));
        // Degenerate input is clamped to one software worker.
        assert_eq!(plan(0, true), (0, 1, 1));
        assert_eq!(plan(0, false), (0, 1, 1));
    }

    #[test]
    fn analyze_adds_shots_in_file_order_and_keeps_assists_off() {
        let dir = temp_dir("order");
        let mut project = project_with_files(&dir, 2);
        let profile = TestProfile { delay_ms: 0 };
        let mut updates = 0;
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |p| {
                assert!(p.file_index >= 1 && p.file_index <= p.file_count);
                assert!(p.file_progress >= 0.0 && p.file_progress <= 1.0);
                updates += 1;
            },
        );
        assert_eq!(summary.analyzed, 2);
        assert_eq!(summary.shots_added, 6);
        assert_eq!(summary.events_added, 6);
        assert_eq!(summary.cache_hits, 0);
        assert!(summary.failed.is_empty());
        assert!(updates >= 2);
        let first = &project.files[0].id;
        let second = &project.files[1].id;
        assert_eq!(project.shots[0].source, *first);
        assert_eq!(project.shots[2].source, *first);
        assert_eq!(project.shots[3].source, *second);
        assert_eq!(project.shots[2].kind, ShotKind::Assist);
        assert!(!project.shots[2].enabled);
        assert!(project.shots[0].enabled);
        assert_eq!(project.shots[0].detected_in, project.shots[0].start);
        assert_eq!(project.shots[0].detected_out, project.shots[0].end);
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_apex_inclusion_uses_typed_own_knock() {
        let dir = temp_dir("knock-only");
        let mut project = project_with_files(&dir, 1);
        let file = project.files[0].id.clone();
        let output = DetectOutput {
            shots: [
                ShotKind::Fight,
                ShotKind::KnockedDown,
                ShotKind::Eliminated,
                ShotKind::Assist,
            ]
            .into_iter()
            .map(|kind| NewShot {
                start: 1.0,
                end: 2.0,
                kind,
                reason: "Knock + elimination".into(),
                score: 1.0,
                enabled: true,
            })
            .collect(),
            ..DetectOutput::default()
        };
        apply_detection(&mut project, "apex@round3", &file, 40.0, output);
        assert_eq!(
            project
                .shots
                .iter()
                .map(|shot| shot.enabled)
                .collect::<Vec<_>>(),
            [true, true, false, false]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detection_drops_clipped_slivers_but_keeps_short_real_shots() {
        let dir = temp_dir("sliver");
        let mut project = project_with_files(&dir, 1);
        let file = project.files[0].id.clone();
        let shot = |start: f64, end: f64| NewShot {
            start,
            end,
            kind: ShotKind::KnockedDown,
            reason: "Knock".into(),
            score: 1.0,
            enabled: true,
        };
        let output = DetectOutput {
            shots: vec![shot(0.0, 0.10), shot(0.0, 0.80), shot(5.0, 5.4)],
            ..DetectOutput::default()
        };
        apply_detection(&mut project, "apex@round3", &file, 40.0, output);
        let kept: Vec<(f64, f64)> = project
            .shots
            .iter()
            .map(|shot| (shot.start, shot.end))
            .collect();
        assert_eq!(
            kept,
            vec![(0.0, 0.8)],
            "0.10 s and 0.40 s slivers are not produced"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reentry_analyzes_changed_checked_sources_and_preserves_edits() {
        let dir = temp_dir("checked-reentry");
        let mut project = project_with_files(&dir, 2);
        let first = project.files[0].id.clone();
        let second = project.files[1].id.clone();
        let profile = TestProfile { delay_ms: 0 };
        let cache = DetectCache::new(dir.join("cache"));
        let run = |project: &mut Project| {
            analyze_project(
                project,
                Path::new("ffmpeg"),
                &profile,
                &CancelFlag::new(),
                &mut |_| {},
                Some(&cache),
                2,
            )
        };
        project.set_clips_checked(std::slice::from_ref(&second), false);
        assert_eq!(run(&mut project).analyzed, 1);
        assert!(project.shots.iter().all(|shot| shot.source == first));
        assert_eq!(run(&mut project).already_analyzed, 1);
        let edited = &mut project.shots[0];
        edited.enabled = !edited.enabled;
        let edited = edited.clone();
        std::fs::write(&project.files[0].path, "different contents and size").unwrap();
        assert_eq!(run(&mut project).analyzed, 1);
        assert_eq!(project.shot(&edited.id), Some(&edited));
        project.set_clips_checked(&[second], true);
        assert_eq!(run(&mut project).analyzed, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_run_skips_analyzed_files_and_keeps_edits() {
        let dir = temp_dir("rerun");
        let mut project = project_with_files(&dir, 1);
        let profile = TestProfile { delay_ms: 0 };
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        project.shots[0].set_range(1.0, 8.0, 40.0);
        let before = project.shots.len();
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary.analyzed, 0);
        assert_eq!(summary.already_analyzed, 1);
        assert_eq!(summary.cache_hits, 0);
        assert_eq!(project.shots.len(), before);
        assert_eq!((project.shots[0].start, project.shots[0].end), (1.0, 8.0));
        assert!(pending_files(&project, &profile).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_groups_and_missing_files_are_handled() {
        let dir = temp_dir("groups");
        let mut project = project_with_files(&dir, 2);
        let profile = TestProfile { delay_ms: 0 };
        project.group_enabled.set(GameId::Apex, false);
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary.analyzed, 0);
        assert!(project.shots.is_empty());
        project.group_enabled.set(GameId::Apex, true);
        let missing = project.files[1].path.clone();
        std::fs::remove_file(&missing).unwrap();
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary.analyzed, 1);
        assert_eq!(summary.failed.len(), 1);
        assert_eq!(summary.failed[0].1, "Source file is missing.");
        // The missing file stays pending so it is analyzed once the drive is back.
        assert_eq!(pending_files(&project, &profile).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_stops_between_files() {
        let dir = temp_dir("cancel");
        let mut project = project_with_files(&dir, 3);
        let profile = TestProfile { delay_ms: 0 };
        let cancel = CancelFlag::new();
        let summary = analyze_files(&mut project, Path::new("ffmpeg"), &profile, &cancel, |p| {
            if p.file_index == 2 {
                cancel.cancel();
            }
        });
        assert!(summary.cancelled);
        assert_eq!(summary.analyzed, 1);
        assert_eq!(project.shots.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct NoDetector;

    impl GameProfile for NoDetector {
        fn id(&self) -> &'static str {
            "none"
        }

        fn game(&self) -> crate::model::GameId {
            crate::model::GameId::Apex
        }

        fn version(&self) -> &'static str {
            "none"
        }

        fn has_detector(&self) -> bool {
            false
        }

        fn detect(
            &self,
            _: &Path,
            _: &MediaFile,
            _: &CancelFlag,
            _: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, crate::DetectError> {
            unreachable!("a profile without a detector is never run")
        }
    }

    #[test]
    fn profile_without_detector_does_nothing() {
        let dir = temp_dir("nodetector");
        let mut project = project_with_files(&dir, 1);
        let profile = NoDetector;
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary, AnalyzeSummary::default());
        assert!(project.shots.is_empty());
        // The parallel driver with a cache is a no-op too.
        let cache = DetectCache::new(dir.join("cache"));
        let summary = analyze_project(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            4,
        );
        assert_eq!(summary, AnalyzeSummary::default());
        assert!(project.shots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_matches_sequential_and_keeps_file_order() {
        let dir = temp_dir("parallel");
        let mut sequential = project_with_files(&dir, 3);
        let mut parallel = fresh_project_using(&sequential);
        let profile = TestProfile { delay_ms: 1 };
        let mut sequential_progress = Vec::new();
        let sequential_summary = analyze_files(
            &mut sequential,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |p| sequential_progress.push(p.clone()),
        );
        let mut parallel_progress = Vec::new();
        let parallel_summary = analyze_project(
            &mut parallel,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |p| {
                assert!(p.file_index >= 1 && p.file_index <= p.file_count);
                assert!((0.0..=1.0).contains(&p.file_progress));
                parallel_progress.push(p.clone());
            },
            None,
            2,
        );
        assert_eq!(parallel_summary, sequential_summary);
        assert_eq!(parallel_summary.analyzed, 3);
        assert_eq!(parallel_summary.shots_added, 9);
        assert_eq!(parallel_summary.events_added, 9);
        assert_eq!(parallel_summary.cache_hits, 0);
        assert_eq!(parallel.shots, sequential.shots);
        assert_eq!(parallel.events, sequential.events);
        assert_eq!(
            parallel.to_json().unwrap(),
            sequential.to_json().unwrap(),
            "ids, order and ranges must match the sequential run"
        );
        // Every file's shots stay grouped in file order after parallel completion.
        for (index, file) in parallel.files.iter().enumerate() {
            for shot in &parallel.shots[index * 3..index * 3 + 3] {
                assert_eq!(shot.source, file.id);
            }
        }
        assert!(parallel_progress.len() >= 3);
        assert!(
            parallel_progress
                .iter()
                .any(|p| p.file_index == 3 && p.file_progress == 1.0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_hits_on_a_fresh_project_with_parallel_and_sequential_jobs() {
        let dir = temp_dir("cache-hit");
        let cache = DetectCache::new(dir.join("cache"));
        let profile = TestProfile { delay_ms: 0 };
        let mut first = project_with_files(&dir, 3);
        let first_summary = analyze_project(
            &mut first,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(first_summary.analyzed, 3);
        assert_eq!(first_summary.shots_added, 9);
        assert_eq!(first_summary.events_added, 9);
        assert_eq!(first_summary.cache_hits, 0, "first run fills the cache");
        assert!(first_summary.failed.is_empty());

        // Fresh project over the same files: detection is skipped, results come from cache.
        let mut second = fresh_project_using(&first);
        let second_summary = analyze_project(
            &mut second,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(second_summary.analyzed, 3);
        assert_eq!(second_summary.cache_hits, 3);
        assert_eq!(second_summary.already_analyzed, 0);
        assert_eq!(second_summary.shots_added, first_summary.shots_added);
        assert_eq!(second_summary.events_added, first_summary.events_added);
        assert!(second_summary.failed.is_empty());
        assert_eq!(second.shots, first.shots);
        assert_eq!(second.events, first.events);
        assert_eq!(second.to_json().unwrap(), first.to_json().unwrap());
        assert_eq!(second.files[0].analyzed_by.as_deref(), Some("test@1"));

        // The same project analyzed again has nothing pending.
        let again = analyze_project(
            &mut second,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(again.analyzed, 0);
        assert_eq!(again.already_analyzed, 3);
        assert_eq!(again.cache_hits, 0);

        // jobs = 1 (sequential cache path) hits the same entries and produces the same project.
        let mut third = fresh_project_using(&first);
        let third_summary = analyze_project(
            &mut third,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            1,
        );
        assert_eq!(third_summary.cache_hits, 3);
        assert_eq!(third.to_json().unwrap(), first.to_json().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_file_or_detector_version_misses_cache() {
        let dir = temp_dir("cache-miss");
        let cache = DetectCache::new(dir.join("cache"));
        let profile = TestProfile { delay_ms: 0 };
        let mut project = project_with_files(&dir, 1);
        let first = analyze_project(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!((first.analyzed, first.cache_hits), (1, 0));

        let mut hit = fresh_project_using(&project);
        let hit_summary = analyze_project(
            &mut hit,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!((hit_summary.analyzed, hit_summary.cache_hits), (1, 1));

        // Rewrite the file with new content/mtime -> the cached detection is not reused.
        let path = project.files[0].path.clone();
        fs::write(&path, b"y").unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&path).unwrap();
        handle
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        drop(handle);
        let mut after_change = fresh_project_using(&project);
        let changed = analyze_project(
            &mut after_change,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(changed.analyzed, 1);
        assert_eq!(changed.cache_hits, 0, "changed mtime must miss the cache");

        // The new file identity was stored, so the next fresh project hits again.
        let mut hit_again = fresh_project_using(&project);
        let hit_again_summary = analyze_project(
            &mut hit_again,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(hit_again_summary.cache_hits, 1);

        // A different detector version must miss and store under its own version.
        let newer = VersionedTestProfile { version: "2" };
        let mut after_version = fresh_project_using(&project);
        let versioned = analyze_project(
            &mut after_version,
            Path::new("ffmpeg"),
            &newer,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(versioned.analyzed, 1);
        assert_eq!(versioned.cache_hits, 0, "new detector version misses");
        assert_eq!(
            after_version.files[0].analyzed_by.as_deref(),
            Some("test@2")
        );
        // The old version's entry for the current file identity still hits for the old profile.
        let mut old_again = fresh_project_using(&project);
        let old_summary = analyze_project(
            &mut old_again,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(old_summary.cache_hits, 1);
        // Same for the new version on a fresh project.
        let mut new_again = fresh_project_using(&project);
        let new_summary = analyze_project(
            &mut new_again,
            Path::new("ffmpeg"),
            &newer,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(new_summary.cache_hits, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_cache_json_is_ignored_and_replaced() {
        let dir = temp_dir("cache-corrupt");
        let cache = DetectCache::new(dir.join("cache"));
        let profile = TestProfile { delay_ms: 0 };
        let mut project = project_with_files(&dir, 2);
        analyze_project(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        let entries: Vec<PathBuf> = fs::read_dir(cache.root())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 2, "one cache entry per file");
        for entry in &entries {
            fs::write(entry, b"{ not valid json").unwrap();
        }
        let mut after_corrupt = fresh_project_using(&project);
        let summary = analyze_project(
            &mut after_corrupt,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(summary.analyzed, 2);
        assert_eq!(summary.cache_hits, 0, "corrupt entries are misses");
        assert_eq!(after_corrupt.shots, project.shots);
        assert_eq!(after_corrupt.events, project.events);
        // The misses rewrote valid entries, so a fresh project hits again.
        let mut repaired = fresh_project_using(&project);
        let repaired_summary = analyze_project(
            &mut repaired,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            &mut |_| {},
            Some(&cache),
            2,
        );
        assert_eq!(repaired_summary.cache_hits, 2);
        assert_eq!(repaired.to_json().unwrap(), project.to_json().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_cancel_keeps_completed_files_and_stops_launching() {
        let dir = temp_dir("parallel-cancel");
        let mut project = project_with_files(&dir, 3);
        project.files[1].name = "Apex Legends slow 1.mp4".into();
        project.files[2].name = "Apex Legends slow 2.mp4".into();
        let cancel = CancelFlag::new();
        let summary = analyze_project(
            &mut project,
            Path::new("ffmpeg"),
            &GatedProfile,
            &cancel,
            &mut |p| {
                if p.file_index == 1 && p.file_progress >= 1.0 {
                    cancel.cancel();
                }
            },
            None,
            2,
        );
        assert!(summary.cancelled);
        assert_eq!(summary.analyzed, 1, "the finished file keeps its result");
        assert_eq!(summary.shots_added, 1);
        assert_eq!(summary.events_added, 1);
        assert!(summary.failed.is_empty(), "{:?}", summary.failed);
        assert_eq!(project.shots.len(), 1);
        assert_eq!(project.shots[0].source, project.files[0].id);
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("gated@1"));
        assert_eq!(project.files[1].analyzed_by, None);
        assert_eq!(project.files[2].analyzed_by, None);
        assert_eq!(pending_files(&project, &GatedProfile).len(), 2);

        // Already cancelled before starting: nothing is launched.
        let dir2 = temp_dir("parallel-cancel-early");
        let mut fresh = project_with_files(&dir2, 3);
        let cancel = CancelFlag::new();
        cancel.cancel();
        let summary = analyze_project(
            &mut fresh,
            Path::new("ffmpeg"),
            &GatedProfile,
            &cancel,
            &mut |_| panic!("no progress when cancelled before start"),
            None,
            2,
        );
        assert!(summary.cancelled);
        assert_eq!(summary.analyzed, 0);
        assert!(fresh.shots.is_empty());
        assert_eq!(pending_files(&fresh, &GatedProfile).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn parallel_failures_and_missing_files_are_reported_in_file_order_and_stay_pending() {
        let dir = temp_dir("parallel-fail");
        let mut project = project_with_files(&dir, 4);
        // File 2 is missing on disk; file 3's detector fails; files 1 and 4 succeed.
        fs::remove_file(&project.files[1].path).unwrap();
        project.files[2].name = "Apex Legends fail 2.mp4".into();
        let mut failed_progress = 0usize;
        let summary = analyze_project(
            &mut project,
            Path::new("ffmpeg"),
            &GatedProfile,
            &CancelFlag::new(),
            &mut |p| {
                if p.file_name.contains("fail") {
                    failed_progress += 1;
                }
            },
            None,
            3,
        );
        assert!(!summary.cancelled);
        assert_eq!(summary.analyzed, 2);
        assert_eq!(summary.shots_added, 2);
        assert_eq!(summary.events_added, 2);
        assert!(failed_progress > 0);
        assert_eq!(summary.failed.len(), 2);
        assert_eq!(
            summary.failed[0],
            (
                project.files[1].name.clone(),
                "Source file is missing.".to_string()
            )
        );
        assert_eq!(
            summary.failed[1],
            (
                "Apex Legends fail 2.mp4".to_string(),
                "Gated failure".to_string()
            )
        );
        let analyzed: Vec<Option<&str>> = project
            .files
            .iter()
            .map(|file| file.analyzed_by.as_deref())
            .collect();
        assert_eq!(analyzed, vec![Some("gated@1"), None, None, Some("gated@1")]);
        // Results were still applied in file order: file 1's shot first, file 4's shot last.
        assert_eq!(project.shots.len(), 2);
        assert_eq!(project.shots[0].source, project.files[0].id);
        assert_eq!(project.shots[1].source, project.files[3].id);
        assert_eq!(pending_files(&project, &GatedProfile).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn older_version_project_is_untouched_until_reanalyzed() {
        let dir = temp_dir("older-version");
        let mut project = project_with_files(&dir, 2);
        let file0 = project.files[0].id.clone();
        let file1 = project.files[1].id.clone();
        let old_profile = VersionedTestProfile { version: "1" };
        let first = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &old_profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(first.analyzed, 2);
        assert_eq!(first.shots_added, 6);
        assert_eq!(first.events_added, 6);
        assert_eq!(project.shots.len(), 6);
        assert_eq!(project.events.len(), 6);
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@1"));
        assert_eq!(project.files[1].analyzed_by.as_deref(), Some("test@1"));

        // Edit file 0: trim its fight, enable its assist and add a manual shot moved to the front.
        assert_eq!(project.shots[0].source, file0);
        assert_eq!(project.shots[0].kind, ShotKind::Fight);
        project.shots[0].set_range(11.0, 17.0, 40.0);
        assert_eq!(project.shots[2].source, file0);
        assert_eq!(project.shots[2].kind, ShotKind::Assist);
        project.shots[2].enabled = true;
        let manual_id = project.add_manual_shot(&file0).unwrap();
        let manual_index = project
            .shots
            .iter()
            .position(|shot| shot.id == manual_id)
            .unwrap();
        assert!(project.move_shot(manual_index, 0));
        assert_eq!(project.shots[0].id, manual_id);

        // Opening/loading the saved project never changes edits or triggers detection.
        let json = project.to_json().unwrap();
        let mut loaded = Project::from_json(&json).unwrap();
        assert_eq!(loaded, project);
        assert_eq!(loaded.files[0].analyzed_by.as_deref(), Some("test@1"));
        assert_eq!(loaded.shots.len(), 7);
        assert!(loaded.shots[0].manual);
        assert_eq!((loaded.shots[1].start, loaded.shots[1].end), (11.0, 17.0));
        let new_profile = NextTestProfile;
        assert_eq!(
            pending_files(&loaded, &new_profile),
            vec![file0.clone(), file1.clone()]
        );

        let reanalysis = analyze_files(
            &mut loaded,
            Path::new("ffmpeg"),
            &new_profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(reanalysis.analyzed, 2);
        assert_eq!(reanalysis.shots_added, 4);
        assert_eq!(reanalysis.events_added, 2);
        assert_eq!(reanalysis.already_analyzed, 0);
        assert_eq!(reanalysis.cache_hits, 0);
        assert!(reanalysis.failed.is_empty(), "{:?}", reanalysis.failed);
        assert!(!reanalysis.cancelled);

        // Untouched file: all three old shots are replaced in place by the two new ones.
        let untouched: Vec<&Shot> = loaded
            .shots
            .iter()
            .filter(|shot| shot.source == file1)
            .collect();
        assert_eq!(untouched.len(), 2, "{untouched:#?}");
        assert_eq!(
            untouched.iter().map(|shot| shot.kind).collect::<Vec<_>>(),
            vec![ShotKind::Fight, ShotKind::Assist]
        );
        assert!(
            untouched
                .iter()
                .all(|shot| shot.profile.as_deref() == Some("test@2"))
        );
        assert!(
            !untouched
                .iter()
                .any(|shot| shot.profile.as_deref() == Some("test@1"))
        );
        assert_eq!((untouched[0].start, untouched[0].end), (5.0, 7.0));
        assert!(untouched[0].enabled);
        assert_eq!((untouched[1].start, untouched[1].end), (30.0, 32.0));
        assert!(!untouched[1].enabled);

        // Edited file: manual shot stays first, trimmed fight and toggled assist keep their
        // edits, and the unedited knock-down is replaced by the new shots in its place.
        let edited: Vec<&Shot> = loaded
            .shots
            .iter()
            .filter(|shot| shot.source == file0)
            .collect();
        assert_eq!(edited.len(), 5, "{edited:#?}");
        assert_eq!(edited[0].id, manual_id);
        assert!(edited[0].manual);
        assert_eq!(edited[0].kind, ShotKind::Manual);
        assert_eq!(edited[0].profile, None);
        assert_eq!((edited[0].start, edited[0].end), (0.0, 3.0));

        assert_eq!(edited[1].kind, ShotKind::Fight);
        assert_eq!(edited[1].profile.as_deref(), Some("test@1"));
        assert_eq!((edited[1].start, edited[1].end), (11.0, 17.0));
        assert!(!edited[1].is_detected_range());
        assert!(edited[1].enabled);

        assert_eq!(edited[2].kind, ShotKind::Fight);
        assert_eq!(edited[2].profile.as_deref(), Some("test@2"));
        assert_eq!((edited[2].start, edited[2].end), (5.0, 7.0));
        assert!(edited[2].enabled);
        assert_eq!(edited[3].kind, ShotKind::Assist);
        assert_eq!(edited[3].profile.as_deref(), Some("test@2"));
        assert_eq!((edited[3].start, edited[3].end), (30.0, 32.0));
        assert!(!edited[3].enabled);

        assert_eq!(edited[4].kind, ShotKind::Assist);
        assert_eq!(edited[4].profile.as_deref(), Some("test@1"));
        assert_eq!(edited[4].start, 32.0);
        assert!((edited[4].end - 35.2).abs() < 1e-9);
        assert!(edited[4].enabled, "user-enabled assist keeps its toggle");
        assert!(
            !loaded
                .shots
                .iter()
                .any(|shot| shot.kind == ShotKind::KnockedDown)
        );

        // Old events are gone; only the two new detector events remain, in file order.
        assert_eq!(loaded.events.len(), 2, "{:#?}", loaded.events);
        assert_eq!(loaded.events[0].source, file0);
        assert_eq!(loaded.events[1].source, file1);
        assert!(
            loaded
                .events
                .iter()
                .all(|event| event.kind == EventKind::Fight)
        );
        assert_eq!(loaded.files[0].analyzed_by.as_deref(), Some("test@2"));
        assert_eq!(loaded.files[1].analyzed_by.as_deref(), Some("test@2"));
        assert!(pending_files(&loaded, &new_profile).is_empty());

        // Running the same profile again is a no-op.
        let after_first = loaded.to_json().unwrap();
        let again = analyze_files(
            &mut loaded,
            Path::new("ffmpeg"),
            &new_profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(again.analyzed, 0);
        assert_eq!(again.already_analyzed, 2);
        assert_eq!(again.shots_added, 0);
        assert_eq!(again.events_added, 0);
        assert_eq!(loaded.to_json().unwrap(), after_first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Legacy-style detected shot (`detected_enabled: None`), at its detected range.
    fn detected_shot(id: &str, kind: ShotKind, reason: &str, enabled: bool) -> Shot {
        Shot {
            id: id.into(),
            source: "f1".into(),
            start: 1.0,
            end: 2.0,
            detected_in: 1.0,
            detected_out: 2.0,
            kind,
            reason: reason.into(),
            score: 1.0,
            enabled,
            detected_enabled: None,
            manual: false,
            profile: Some("test@1".into()),
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: Default::default(),
        }
    }

    #[test]
    fn proposed_enabled_and_unsupported_elimination_replacement() {
        assert!(proposed_enabled(ShotKind::Fight, "Fight (2 knocks)"));
        assert!(proposed_enabled(ShotKind::KnockedDown, "Knocked down"));
        assert!(!proposed_enabled(ShotKind::Assist, "Assist"));
        assert!(proposed_enabled(ShotKind::Eliminated, "Eliminated"));
        assert!(!proposed_enabled(
            ShotKind::Eliminated,
            "Eliminated (unsupported)"
        ));
        assert!(!proposed_enabled(
            ShotKind::Eliminated,
            "elim_unsupported; support=ammo:0"
        ));

        let disabled_untouched = detected_shot(
            "old-disabled",
            ShotKind::Eliminated,
            "Eliminated (unsupported)",
            false,
        );
        let enabled_by_user = detected_shot(
            "old-enabled",
            ShotKind::Eliminated,
            "Eliminated (unsupported)",
            true,
        );
        let all = vec![disabled_untouched.clone(), enabled_by_user.clone()];
        assert!(is_replaceable_old_shot(
            &disabled_untouched,
            &all,
            "f1",
            "test@1"
        ));
        assert!(!is_replaceable_old_shot(
            &enabled_by_user,
            &all,
            "f1",
            "test@1"
        ));
        // Trimmed, manual, other-profile and other-file shots are never replaced.
        let mut trimmed = disabled_untouched.clone();
        trimmed.start = 0.5;
        assert!(!is_replaceable_old_shot(&trimmed, &all, "f1", "test@1"));
        let mut manual = disabled_untouched.clone();
        manual.manual = true;
        assert!(!is_replaceable_old_shot(&manual, &all, "f1", "test@1"));
        let mut other_profile = disabled_untouched.clone();
        other_profile.profile = Some("test@0".into());
        assert!(!is_replaceable_old_shot(
            &other_profile,
            &all,
            "f1",
            "test@1"
        ));
        assert!(!is_replaceable_old_shot(
            &disabled_untouched,
            &all,
            "f2",
            "test@1"
        ));

        // Through apply_detection: the untouched disabled elimination is replaced while the
        // user-enabled one is kept (and the new shot lands in the replaced slot).
        let dir = temp_dir("unsupported-elim");
        let mut project = project_with_files(&dir, 1);
        let file_id = project.files[0].id.clone();
        project.files[0].analyzed_by = Some("test@1".into());
        let mut kept_enabled = enabled_by_user;
        kept_enabled.source = file_id.clone();
        let mut replace_disabled = disabled_untouched;
        replace_disabled.source = file_id.clone();
        project.shots = vec![replace_disabled, kept_enabled];
        project.events = vec![MediaEvent {
            id: "e1".into(),
            source: file_id.clone(),
            kind: EventKind::Fight,
            start: 0.0,
            end: 1.0,
            label: "Old".into(),
            score: 0.5,
        }];
        let output = DetectOutput {
            events: vec![NewEvent {
                kind: EventKind::Fight,
                start: 5.0,
                end: 7.0,
                label: "New".into(),
                score: 0.9,
            }],
            shots: vec![NewShot {
                start: 5.0,
                end: 7.0,
                kind: ShotKind::Fight,
                reason: "New".into(),
                score: 0.9,
                enabled: true,
            }],
            raw: None,
        };
        let (events_added, shots_added) =
            apply_detection(&mut project, "test@2", &file_id, 40.0, output);
        assert_eq!((events_added, shots_added), (1, 1));
        assert_eq!(project.shots.len(), 2);
        assert_eq!(project.shots[0].kind, ShotKind::Fight);
        assert_eq!(project.shots[0].profile.as_deref(), Some("test@2"));
        assert_eq!(project.shots[1].id, "old-enabled");
        assert!(project.shots[1].enabled);
        assert_eq!(project.shots[1].profile.as_deref(), Some("test@1"));
        assert_eq!(project.events.len(), 1);
        assert_eq!(project.events[0].label, "New");
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_overlap_disabled_elimination_is_replaced_while_isolated_disabled_is_kept() {
        let mut enabled_elim =
            detected_shot("old-enabled-elim", ShotKind::Eliminated, "Eliminated", true);
        enabled_elim.start = 1.0;
        enabled_elim.end = 2.5;
        enabled_elim.detected_in = 1.0;
        enabled_elim.detected_out = 2.5;
        let mut overlap_disabled = detected_shot(
            "old-overlap-disabled",
            ShotKind::Eliminated,
            "Eliminated",
            false,
        );
        overlap_disabled.start = 1.5;
        overlap_disabled.end = 2.5;
        overlap_disabled.detected_in = 1.5;
        overlap_disabled.detected_out = 2.5;
        let mut isolated_disabled = detected_shot(
            "old-isolated-disabled",
            ShotKind::Eliminated,
            "Eliminated",
            false,
        );
        isolated_disabled.start = 10.0;
        isolated_disabled.end = 11.0;
        isolated_disabled.detected_in = 10.0;
        isolated_disabled.detected_out = 11.0;
        for shot in [&enabled_elim, &overlap_disabled, &isolated_disabled] {
            assert_eq!(shot.detected_enabled, None);
            assert!(shot.is_detected_range());
            assert_eq!(shot.profile.as_deref(), Some("test@1"));
        }

        let all = vec![
            enabled_elim.clone(),
            overlap_disabled.clone(),
            isolated_disabled.clone(),
        ];
        assert!(!legacy_proposed_enabled(&overlap_disabled, &all, "test@1"));
        assert!(legacy_proposed_enabled(&isolated_disabled, &all, "test@1"));
        assert!(is_replaceable_old_shot(
            &overlap_disabled,
            &all,
            "f1",
            "test@1"
        ));
        assert!(!is_replaceable_old_shot(
            &isolated_disabled,
            &all,
            "f1",
            "test@1"
        ));

        let dir = temp_dir("legacy-overlap");
        let mut project = project_with_files(&dir, 1);
        let file_id = project.files[0].id.clone();
        project.files[0].analyzed_by = Some("test@1".into());
        for mut shot in [enabled_elim, overlap_disabled, isolated_disabled] {
            shot.source = file_id.clone();
            project.shots.push(shot);
        }
        let output = DetectOutput {
            events: vec![],
            shots: vec![NewShot {
                start: 5.0,
                end: 7.0,
                kind: ShotKind::Fight,
                reason: "New fight".into(),
                score: 0.9,
                enabled: true,
            }],
            raw: None,
        };
        let (events_added, shots_added) =
            apply_detection(&mut project, "test@2", &file_id, 40.0, output);
        assert_eq!((events_added, shots_added), (0, 1));
        assert_eq!(
            project
                .shots
                .iter()
                .map(|shot| shot.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s2", "old-isolated-disabled"]
        );
        assert!(
            !project
                .shots
                .iter()
                .any(|shot| shot.id == "old-enabled-elim" || shot.id == "old-overlap-disabled")
        );
        let new_shot = &project.shots[0];
        assert_eq!(new_shot.profile.as_deref(), Some("test@2"));
        assert_eq!(new_shot.detected_enabled, Some(true));
        assert!(new_shot.enabled);
        let kept = &project.shots[1];
        assert_eq!(kept.profile.as_deref(), Some("test@1"));
        assert_eq!(kept.detected_enabled, None);
        assert!(!kept.enabled);
        assert_eq!((kept.start, kept.end), (10.0, 11.0));
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stored_detected_enabled_marks_user_toggles_as_edited() {
        let mut user_enabled = detected_shot("new-user-enabled", ShotKind::Assist, "Assist", true);
        user_enabled.detected_enabled = Some(false);
        let mut user_disabled = detected_shot(
            "new-user-disabled",
            ShotKind::Eliminated,
            "Eliminated",
            false,
        );
        user_disabled.detected_enabled = Some(true);
        let mut untouched_disabled = detected_shot(
            "new-untouched-disabled",
            ShotKind::Eliminated,
            "Eliminated",
            false,
        );
        untouched_disabled.detected_enabled = Some(false);
        let mut untouched_enabled =
            detected_shot("new-untouched-enabled", ShotKind::Fight, "Fight", true);
        untouched_enabled.detected_enabled = Some(true);

        let all = vec![
            user_enabled.clone(),
            user_disabled.clone(),
            untouched_disabled.clone(),
            untouched_enabled.clone(),
        ];
        assert!(!is_replaceable_old_shot(
            &user_enabled,
            &all,
            "f1",
            "test@1"
        ));
        assert!(!is_replaceable_old_shot(
            &user_disabled,
            &all,
            "f1",
            "test@1"
        ));
        assert!(is_replaceable_old_shot(
            &untouched_disabled,
            &all,
            "f1",
            "test@1"
        ));
        assert!(is_replaceable_old_shot(
            &untouched_enabled,
            &all,
            "f1",
            "test@1"
        ));

        // Both user-toggled shots survive re-analysis; the unedited ones are replaced.
        let dir = temp_dir("stored-enabled");
        let mut project = project_with_files(&dir, 1);
        let file_id = project.files[0].id.clone();
        project.files[0].analyzed_by = Some("test@1".into());
        project.shots = vec![user_enabled.clone(), user_disabled.clone()];
        let output = DetectOutput {
            events: vec![],
            shots: vec![NewShot {
                start: 5.0,
                end: 7.0,
                kind: ShotKind::Fight,
                reason: "New fight".into(),
                score: 0.9,
                enabled: true,
            }],
            raw: None,
        };
        let (events_added, shots_added) =
            apply_detection(&mut project, "test@2", &file_id, 40.0, output);
        assert_eq!((events_added, shots_added), (0, 1));
        assert_eq!(project.shots.len(), 3);
        assert_eq!(project.shots[0].id, "new-user-enabled");
        assert!(project.shots[0].enabled);
        assert_eq!(project.shots[0].detected_enabled, Some(false));
        assert_eq!(project.shots[1].id, "new-user-disabled");
        assert!(!project.shots[1].enabled);
        assert_eq!(project.shots[1].detected_enabled, Some(true));
        assert_eq!(project.shots[2].kind, ShotKind::Fight);
        assert_eq!(project.shots[2].profile.as_deref(), Some("test@2"));
        assert_eq!(project.shots[2].detected_enabled, Some(true));

        let mut project = project_with_files(&dir, 1);
        let file_id = project.files[0].id.clone();
        project.files[0].analyzed_by = Some("test@1".into());
        let mut a = untouched_disabled;
        a.source = file_id.clone();
        let mut b = untouched_enabled;
        b.source = file_id.clone();
        project.shots = vec![a, b];
        let output = DetectOutput {
            events: vec![],
            shots: vec![NewShot {
                start: 5.0,
                end: 7.0,
                kind: ShotKind::Fight,
                reason: "New fight".into(),
                score: 0.9,
                enabled: true,
            }],
            raw: None,
        };
        let (_, shots_added) = apply_detection(&mut project, "test@2", &file_id, 40.0, output);
        assert_eq!(shots_added, 1);
        assert_eq!(project.shots.len(), 1);
        assert_eq!(project.shots[0].profile.as_deref(), Some("test@2"));
        assert_eq!(project.shots[0].detected_enabled, Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_shots_without_profile_survive_reanalysis_under_a_new_tag() {
        let dir = temp_dir("split-kept");
        let mut project = project_with_files(&dir, 1);
        let old_profile = VersionedTestProfile { version: "1" };
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &old_profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(project.shots.len(), 3);
        let fight = project.shots[0].clone();
        assert_eq!(fight.kind, ShotKind::Fight);
        assert_eq!((fight.start, fight.end), (10.0, 18.0));
        assert_eq!(fight.profile.as_deref(), Some("test@1"));

        // The fight clip is 480 frames on the timeline; split it 3 s (180 frames) in.
        let right_id = crate::timeline_edit::split_shot(&mut project, &fight.id, 180)
            .expect("split fight shot");
        assert_eq!(project.shots.len(), 4);
        let left = project.shot(&fight.id).unwrap();
        assert_eq!((left.start, left.end), (10.0, 13.0));
        assert_eq!(left.profile, None);
        let right = project.shot(&right_id).unwrap();
        assert_eq!((right.start, right.end), (13.0, 18.0));
        assert_eq!(right.profile, None);

        // Re-analysis under a newer detector tag replaces the untouched old knock/assist shots
        // but keeps both halves of the user's split (a split shot is not replaceable).
        let new_profile = NextTestProfile;
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &new_profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary.analyzed, 1);
        assert_eq!(summary.shots_added, 2);
        assert_eq!(project.shots.len(), 4);
        let kept: Vec<&Shot> = project
            .shots
            .iter()
            .filter(|shot| shot.id == fight.id || shot.id == right_id)
            .collect();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].id, fight.id);
        assert_eq!((kept[0].start, kept[0].end), (10.0, 13.0));
        assert_eq!(kept[0].profile, None);
        assert_eq!((kept[0].detected_in, kept[0].detected_out), (10.0, 13.0));
        assert_eq!(kept[1].id, right_id);
        assert_eq!((kept[1].start, kept[1].end), (13.0, 18.0));
        assert_eq!(kept[1].profile, None);
        assert_eq!((kept[1].detected_in, kept[1].detected_out), (13.0, 18.0));
        let ids: Vec<&str> = project.shots.iter().map(|shot| shot.id.as_str()).collect();
        let left_at = ids.iter().position(|id| *id == fight.id).unwrap();
        assert_eq!(ids[left_at + 1], right_id, "halves stay adjacent");
        assert_eq!(
            project
                .shots
                .iter()
                .filter(|shot| shot.profile.as_deref() == Some("test@2"))
                .count(),
            2
        );
        assert!(
            !project
                .shots
                .iter()
                .any(|shot| shot.profile.as_deref() == Some("test@1")),
            "untouched old-tag shots were replaced"
        );
        assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn no_duplicate_events(project: &Project) {
        for (i, a) in project.shots.iter().enumerate() {
            for b in project.shots.iter().skip(i + 1) {
                assert!(
                    !(a.source == b.source
                        && a.kind == b.kind
                        && super::same_event(a.start, a.end, b.start, b.end)),
                    "duplicate shots: {a:?} / {b:?}"
                );
            }
        }
    }

    #[test]
    fn same_event_needs_real_overlap_of_the_shorter_range() {
        assert!(super::same_event(10.0, 18.0, 10.0, 18.0));
        assert!(super::same_event(10.0, 18.0, 12.0, 14.0)); // inside: full overlap of shorter
        assert!(super::same_event(10.0, 18.0, 14.0, 22.0)); // 4 s of 8 s: half of the shorter
        assert!(!super::same_event(10.0, 18.0, 16.0, 24.0)); // 2 s of 8 s: a different event
        assert!(!super::same_event(10.0, 13.0, 13.0, 18.0)); // touching halves are two events
        assert!(!super::same_event(10.0, 18.0, 20.0, 22.0));
    }

    #[test]
    fn untagged_shots_are_not_duplicated_by_reanalysis() {
        let dir = temp_dir("untagged-dupes");
        let mut project = project_with_files(&dir, 1);
        let profile = VersionedTestProfile { version: "1" };
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        let first_count = project.shots.len();
        assert!(first_count > 0);
        // Legacy project: shots without a profile tag, file without an analysis tag.
        for shot in &mut project.shots {
            shot.profile = None;
        }
        project.files[0].analyzed_by = None;
        let summary = analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(summary.analyzed, 1);
        assert_eq!(
            summary.shots_added, 0,
            "every detection is already a kept shot"
        );
        assert_eq!(project.shots.len(), first_count);
        no_duplicate_events(&project);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_detector_rerun_keeps_one_copy_of_each_shot() {
        let dir = temp_dir("same-tag-rerun");
        let mut project = project_with_files(&dir, 1);
        let profile = VersionedTestProfile { version: "1" };
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        let first_count = project.shots.len();
        project.files[0].analyzed_by = None;
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(project.shots.len(), first_count);
        no_duplicate_events(&project);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detector_version_bump_replaces_unedited_shots_without_duplicates() {
        let dir = temp_dir("version-bump-dupes");
        let mut project = project_with_files(&dir, 1);
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &VersionedTestProfile { version: "1" },
            &CancelFlag::new(),
            |_| {},
        );
        let first_count = project.shots.len();
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &VersionedTestProfile { version: "2" },
            &CancelFlag::new(),
            |_| {},
        );
        assert_eq!(project.shots.len(), first_count);
        assert!(
            project
                .shots
                .iter()
                .all(|shot| shot.profile.as_deref() == Some("test@2"))
        );
        no_duplicate_events(&project);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_file_keeps_an_edited_shot_and_does_not_add_its_event_again() {
        let dir = temp_dir("changed-file-edit");
        let mut project = project_with_files(&dir, 1);
        let profile = VersionedTestProfile { version: "1" };
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        let first_count = project.shots.len();
        let edited = project.shots[0].id.clone();
        project.shots[0].enabled = !project.shots[0].enabled;
        // The file changed on disk: its analysis is stale and runs again under the same tag.
        std::fs::write(&project.files[0].path, "different contents and size").unwrap();
        analyze_files(
            &mut project,
            Path::new("ffmpeg"),
            &profile,
            &CancelFlag::new(),
            |_| {},
        );
        assert!(project.shot(&edited).is_some(), "the user's edit stays");
        assert_eq!(project.shots.len(), first_count);
        no_duplicate_events(&project);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
