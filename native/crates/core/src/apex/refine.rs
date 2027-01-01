//! The 60 fps frame on which a knock's text first appears. Detection samples four frames a second,
//! so a stored event time can be several frames late (or early); this looks at every frame around
//! it. Nothing here changes which events are detected or where shots begin and end.

use std::io::{BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::beat_sync::{KnockTimes, bar_knock_in_range};
use crate::media_cache::{MediaCache, cache_key, media_identity};
use crate::proc::{CancelWatcher, JobGuard, hidden_command_below_normal};
use crate::{CancelFlag, DetectError, EventKind, Project};

use super::config::Profile;
use super::detect::{Detector, HALF_H, HALF_W};
use super::template::best_match;

const RATE: f64 = 60.0;
/// How far around the stored time the text can first have appeared, in seconds.
const BEFORE: f64 = 0.75;
const AFTER: f64 = 0.25;

/// A score this far above the frames before it is the text arriving, not a slow drift.
const RISE: f32 = 0.15;

/// The text zooms in and the matcher only takes it near its final size: it is first visible this
/// many frames earlier (seen frame by frame on twelve knocks, give or take one).
const ZOOM_IN_FRAMES: usize = 8;

/// The index of the frame on which the matcher first takes the text, in `scores` around the stored time at
/// index `stored`. None when the frames do not show it arriving: it was up all along, or the
/// score only creeps over the threshold.
pub fn first_shown(scores: &[f32], stored: usize, threshold: f32) -> Option<usize> {
    // The sample behind the stored time showed the picture at that time or a few frames after.
    let mut at = (stored..scores.len()).find(|&i| scores[i] >= threshold)?;
    while at > 0 && scores[at - 1] >= threshold {
        at -= 1;
    }
    let before = *scores.get(at.checked_sub(3)?)?;
    if scores[at] - before < RISE || at > stored + 15 {
        return None;
    }
    // The frame in which the text is still fading in.
    if at >= 2 && scores[at - 1] - scores[at - 2] >= RISE {
        at -= 1;
    }
    Some(at)
}

/// The time the knock's text first shows, or None to keep the stored time.
pub fn knock_time(
    ffmpeg: &Path,
    path: &Path,
    stored: f64,
    cancel: &CancelFlag,
) -> Result<Option<f64>, DetectError> {
    let threshold = Profile::embedded()
        .map_err(|e| DetectError::new("Bad profile", e))?
        .kd_threshold;
    let (first, scores) = banner_scores(ffmpeg, path, stored, cancel)?;
    let index = ((stored - first) * RATE).round().max(0.0) as usize;
    Ok(first_shown(&scores, index, threshold)
        .map(|at| first + at.saturating_sub(ZOOM_IN_FRAMES) as f64 / RATE))
}

/// Refined times for the knocks inside the project's timeline clips. Each is worked out once and
/// kept in `cache`; a knock that cannot be refined is left out, and so keeps its stored time.
/// The project is only read.
pub fn knock_times(
    ffmpeg: &Path,
    cache: &MediaCache,
    project: &Project,
    cancel: &CancelFlag,
) -> KnockTimes {
    let wanted = wanted_knocks(project);
    let next = AtomicUsize::new(0);
    let found = Mutex::new(KnockTimes::new());
    let work = || {
        while let Some((event, file)) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
            if cancel.is_cancelled() {
                return;
            }
            if let Some(time) = cached_time(ffmpeg, cache, &file.path, event.start, cancel) {
                found
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(event.id.clone(), time);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(work);
        }
    });
    found.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Lookup inputs, so an editor can tell when edits introduced a new lookup during a sync.
pub fn wanted_knocks(
    project: &Project,
) -> Vec<(&crate::model::MediaEvent, &crate::model::MediaFile)> {
    project
        .events
        .iter()
        .filter(|event| event.kind == EventKind::KnockedDown)
        .filter(|event| {
            project.shots.iter().any(|shot| {
                shot.enabled && shot.source == event.source && bar_knock_in_range(shot, event.start)
            })
        })
        .filter_map(|event| Some((event, apex_source(project, &event.source)?)))
        .collect()
}

fn apex_source<'a>(project: &'a Project, source: &str) -> Option<&'a crate::model::MediaFile> {
    project.file(source).filter(|file| file.game == crate::GameId::Apex)
}

/// Works out ahead of time, one at a time, what [`knock_times`] would: every knock inside any shot,
/// ticked or not. Waits while `paused` is set. The project is only read; results go to `cache`.
pub fn warm_knock_times(
    ffmpeg: &Path,
    cache: &MediaCache,
    project: &Project,
    cancel: &CancelFlag,
    paused: &AtomicBool,
) {
    for event in &project.events {
        let inside = event.kind == EventKind::KnockedDown
            && project
                .shots
                .iter()
                .any(|shot| shot.source == event.source && bar_knock_in_range(shot, event.start));
        let Some(file) = apex_source(project, &event.source).filter(|_| inside) else {
            continue;
        };
        while paused.load(Ordering::Relaxed) && !cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if cancel.is_cancelled() {
            return;
        }
        cached_time(ffmpeg, cache, &file.path, event.start, cancel);
    }
}

fn cached_time(
    ffmpeg: &Path,
    cache: &MediaCache,
    path: &Path,
    stored: f64,
    cancel: &CancelFlag,
) -> Option<f64> {
    let (name, size, modified) = media_identity(path)?;
    let key = cache_key(
        "knock1",
        &[
            &name,
            &size.to_string(),
            &modified.to_string(),
            &format!("{stored:.4}"),
        ],
    );
    let text = match cache.get(&key, "txt") {
        Some(entry) => std::fs::read_to_string(entry).ok()?,
        None => {
            // Failures are not remembered: a file that is missing now may be back later.
            let time = knock_time(ffmpeg, path, stored, cancel).ok()?;
            let text = time.map_or_else(|| "none".to_string(), |t| format!("{t:.6}"));
            cache.put_bytes(&key, "txt", text.as_bytes());
            text
        }
    };
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{first_shown, warm_knock_times};

    #[test]
    fn a_paused_lookup_ends_at_once_when_cancelled() {
        use crate::{CancelFlag, EventKind, MediaCache, Project};
        use std::sync::atomic::AtomicBool;

        let mut project = Project::default();
        let info = crate::MediaInfo {
            duration: 60.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        };
        let (file, _) = project.add_file(
            std::path::Path::new("Apex Legends a.mp4"),
            &info,
            crate::GameId::Apex,
            crate::GameSource::Filename,
        );
        project.events.push(crate::model::MediaEvent {
            id: "e".into(),
            source: file.clone(),
            kind: EventKind::KnockedDown,
            start: 5.0,
            end: 6.0,
            label: String::new(),
            score: 1.0,
        });
        assert!(project.add_manual_shot(&file).is_some());
        project.shots[0].start = 4.0;
        project.shots[0].end = 8.0;
        assert_eq!(super::wanted_knocks(&project).len(), 1);
        let mut valorant = project.clone();
        valorant.files[0].game = crate::GameId::Valorant;
        assert!(super::wanted_knocks(&valorant).is_empty());
        let cancel = CancelFlag::new();
        let paused = AtomicBool::new(true);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                cancel.cancel();
            });
            warm_knock_times(
                std::path::Path::new("no-ffmpeg"),
                &MediaCache::from_env(),
                &project,
                &cancel,
                &paused,
            );
        });
    }

    #[test]
    fn finds_the_frame_the_text_arrives_on() {
        let mut s = vec![0.2f32; 20];
        s[12..].fill(0.9);
        assert_eq!(first_shown(&s, 15, 0.7), Some(12));
        s[11] = 0.5;
        assert_eq!(first_shown(&s, 15, 0.7), Some(11));
        // One banner replaced by the next: the dip between them bounds the run.
        let mut two = vec![0.9f32; 20];
        two[8..11].fill(0.5);
        assert_eq!(first_shown(&two, 15, 0.7), Some(11));
        // Up all along, or creeping over the threshold: keep the stored time.
        assert_eq!(first_shown(&[0.9; 20], 15, 0.7), None);
        let creep: Vec<f32> = (0..20).map(|i| 0.5 + i as f32 * 0.02).collect();
        assert_eq!(first_shown(&creep, 12, 0.7), None);
    }
}

/// The banner score of every frame from `BEFORE` the stored time to `AFTER` it, and the time of
/// the first one.
pub fn banner_scores(
    ffmpeg: &Path,
    path: &Path,
    stored: f64,
    cancel: &CancelFlag,
) -> Result<(f64, Vec<f32>), DetectError> {
    let profile = Profile::embedded().map_err(|e| DetectError::new("Bad profile", e))?;
    let detector =
        Detector::from_profile(&profile).map_err(|e| DetectError::new("Bad profile", e))?;
    // Whole frames, so that a decoded frame's time is known exactly.
    let first = ((stored - BEFORE).max(0.0) * RATE).floor() / RATE;
    let count = ((stored + AFTER - first) * RATE).ceil() as usize;
    let mut command = hidden_command_below_normal(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-ss"])
        // Half a frame early: seeking must not round past the wanted frame.
        .arg(format!("{:.6}", (first - 0.5 / RATE).max(0.0)))
        .arg("-i")
        .arg(path)
        .args(["-an", "-sn", "-vf"])
        .arg(format!("scale={HALF_W}:{HALF_H}:flags=area,format=gray"))
        .args(["-frames:v", &count.to_string()])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    let mut child = command
        .spawn()
        .map_err(|e| DetectError::new("Could not start FFmpeg", e.to_string()))?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let stdout = child.stdout.take();
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job, cancel.clone());
    let mut scores = Vec::with_capacity(count);
    if let Some(stdout) = stdout {
        let mut reader = BufReader::with_capacity(1 << 20, stdout);
        let mut frame = vec![0u8; HALF_W * HALF_H];
        while reader.read_exact(&mut frame).is_ok() {
            let found = best_match(&frame, HALF_W, HALF_H, detector.kd_strip, &detector.kd)
                .map_err(|e| DetectError::new("Frame scoring failed", e))?;
            scores.push(found.score);
        }
    }
    watcher.finish();
    let _ = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    Ok((first, scores))
}
