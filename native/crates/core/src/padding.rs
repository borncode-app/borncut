//! How much footage a shot keeps before its first event and after its last one. Detection is
//! untouched: it runs with its own profile padding, and these times move the edges afterwards.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::model::{EventKind, Project, Shot, ShotKind};

pub const DEFAULT_BEFORE: f64 = 1.55;
pub const DEFAULT_AFTER: f64 = 0.05;
pub const MAX_PADDING: f64 = 10.0;
pub const PADDING_STEP: f64 = 0.05;
/// The detector's tail on an isolated knock and after a fight.
const PROFILE_POST: f64 = 0.05;
const PROFILE_FIGHT_POST: f64 = 0.7;
const PROFILE_MIN_SHOT: f64 = 0.8;
/// Detected edges are whole 60 fps frames.
const NEAR: f64 = 0.03;

/// A value left at its default keeps the detector's own edge, so an untouched setting changes
/// nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub before: f64,
    pub after: f64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            before: DEFAULT_BEFORE,
            after: DEFAULT_AFTER,
        }
    }
}

impl Timing {
    /// Whole steps within range; anything unusable is the default.
    pub fn new(before: f64, after: f64) -> Self {
        let snap = |value: f64, fallback: f64| {
            if value.is_finite() {
                (value.clamp(0.0, MAX_PADDING) / PADDING_STEP).round() / (1.0 / PADDING_STEP)
            } else {
                fallback
            }
        };
        Self {
            before: snap(before, DEFAULT_BEFORE),
            after: snap(after, DEFAULT_AFTER),
        }
    }

    fn keeps_before(self) -> bool {
        (self.before - DEFAULT_BEFORE).abs() < 1e-6
    }

    fn keeps_after(self) -> bool {
        (self.after - DEFAULT_AFTER).abs() < 1e-6
    }
}

/// A detected shot's event times and the detector's own edges.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct ShotTiming {
    pub first: f64,
    pub last: f64,
    pub base_start: f64,
    pub base_end: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Retimed {
    /// Shots whose edges moved.
    pub changed: usize,
    /// Shots held back by a neighbour or by an end of the file.
    pub clamped: usize,
    /// Edited, manual, or without safely known event times.
    pub left: usize,
}

/// Unchanged by the user: trimming, splitting and rolling drop `profile`, Sync to beat moves the
/// edges off the detected range.
fn untouched(shot: &Shot) -> bool {
    !shot.manual && shot.profile.is_some() && shot.is_detected_range()
}

/// The stored times, or those worked out from the profile's padding and the shot's kind.
fn timing_of(project: &Project, shot: &Shot, duration: f64) -> Option<ShotTiming> {
    if let Some(timing) = shot.timing {
        return Some(timing);
    }
    let profile = shot.profile.as_deref()?;
    if !(profile.starts_with("apex") || profile.starts_with("valorant")) {
        return None;
    }
    let (kind, post) = match shot.kind {
        ShotKind::KnockedDown => (EventKind::KnockedDown, PROFILE_POST),
        ShotKind::Fight => (EventKind::KnockedDown, PROFILE_FIGHT_POST),
        ShotKind::Assist => (EventKind::Assist, PROFILE_POST),
        ShotKind::Eliminated => (EventKind::Eliminated, PROFILE_POST),
        _ => return None,
    };
    let mut times: Vec<f64> = project
        .events
        .iter()
        .filter(|event| event.source == shot.source && event.kind == kind)
        .map(|event| event.start)
        .filter(|&at| at >= shot.start - NEAR && at <= shot.end + NEAR)
        .collect();
    times.sort_by(f64::total_cmp);
    // The end is the last event plus padding, unless the file or the minimum length moved it.
    let moved = shot.end >= duration - NEAR || shot.end - shot.start <= PROFILE_MIN_SHOT + NEAR;
    let last = times
        .iter()
        .rev()
        .copied()
        .find(|at| (shot.end - post - at).abs() <= NEAR)
        .or_else(|| times.last().copied().filter(|_| moved))?;
    let first = match shot.kind {
        ShotKind::Fight => *times.first()?,
        _ => last,
    };
    Some(ShotTiming {
        first,
        last,
        base_start: shot.start,
        base_end: shot.end,
    })
}

/// The shot's edges for `timing`, and whether an end of the file cut them short.
fn edges(times: ShotTiming, timing: Timing, duration: f64) -> (f64, f64, bool) {
    let start = if timing.keeps_before() {
        times.base_start
    } else {
        times.first - timing.before
    };
    let end = if timing.keeps_after() {
        times.base_end
    } else {
        times.last + timing.after
    };
    let cut = start < -1e-9 || end > duration + 1e-9;
    let (mut start, mut end) = (start.max(0.0), end.min(duration));
    let changed = !timing.keeps_before() || !timing.keeps_after();
    if changed && end - start < PROFILE_MIN_SHOT {
        end = (start + PROFILE_MIN_SHOT).min(duration);
        start = (end - PROFILE_MIN_SHOT).max(0.0);
    }
    (start, end, cut)
}

struct Window {
    index: usize,
    first: f64,
    last: f64,
    start: f64,
    end: f64,
    moves: bool,
    clamped: bool,
}

/// Moves the edges of the untouched detected shots (only those in `only`, when given) to
/// `timing`. Neighbours from one file meet at the midpoint between their events.
pub fn retime(project: &mut Project, timing: Timing, only: Option<&HashSet<String>>) -> Retimed {
    let mut report = Retimed::default();
    let files: Vec<(String, f64)> = project
        .files
        .iter()
        .map(|file| (file.id.clone(), file.duration))
        .collect();
    for (file, duration) in files {
        if !(duration.is_finite() && duration > 0.0) {
            continue;
        }
        let mut windows = Vec::new();
        for (index, shot) in project.shots.iter().enumerate() {
            if shot.source != file {
                continue;
            }
            let wanted = only.is_none_or(|ids| ids.contains(&shot.id));
            let times = (wanted && untouched(shot))
                .then(|| timing_of(project, shot, duration))
                .flatten();
            match times {
                Some(times) => {
                    let (start, end, cut) = edges(times, timing, duration);
                    windows.push(Window {
                        index,
                        first: times.first,
                        last: times.last,
                        start,
                        end,
                        moves: true,
                        clamped: cut,
                    });
                }
                None => {
                    report.left += usize::from(wanted);
                    windows.push(Window {
                        index,
                        first: shot.start,
                        last: shot.end,
                        start: shot.start,
                        end: shot.end,
                        moves: false,
                        clamped: false,
                    });
                }
            }
        }
        // Only what plays can play twice.
        if timing != Timing::default() {
            let mut order: Vec<usize> = (0..windows.len())
                .filter(|&at| project.shots[windows[at].index].enabled)
                .collect();
            order.sort_by(|&a, &b| windows[a].first.total_cmp(&windows[b].first));
            for (position, &a) in order.iter().enumerate() {
                for &b in &order[position + 1..] {
                    let (one, two) = (&windows[a], &windows[b]);
                    // Events that interleave have no midpoint between them.
                    if one.end <= two.start || one.last > two.first {
                        continue;
                    }
                    let cut = match (one.moves, two.moves) {
                        (true, true) => ((one.last + two.first) / 2.0).clamp(two.start, one.end),
                        (true, false) => two.start,
                        (false, true) => one.end,
                        (false, false) => continue,
                    };
                    if one.moves {
                        windows[a].end = cut.max(windows[a].start);
                        windows[a].clamped = true;
                    }
                    if windows[b].moves {
                        windows[b].start = cut.min(windows[b].end);
                        windows[b].clamped = true;
                    }
                }
            }
        }
        for window in windows.iter().filter(|window| window.moves) {
            let times = timing_of(project, &project.shots[window.index], duration);
            let shot = &mut project.shots[window.index];
            if (shot.start - window.start).abs() > 1e-9 || (shot.end - window.end).abs() > 1e-9 {
                report.changed += 1;
            }
            report.clamped += usize::from(window.clamped);
            shot.timing = times;
            (shot.start, shot.end) = (window.start, window.end);
            (shot.detected_in, shot.detected_out) = (window.start, window.end);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaEvent, MediaFile};

    /// One file of `duration` seconds; each shot is (kind, start, end, its event onsets).
    fn project(duration: f64, shots: &[(ShotKind, f64, f64, &[f64])]) -> Project {
        let mut project = Project::default();
        project.files.push(MediaFile {
            id: "f".into(),
            duration,
            ..blank_file()
        });
        for (number, &(kind, start, end, events)) in shots.iter().enumerate() {
            let event = match kind {
                ShotKind::Assist => EventKind::Assist,
                ShotKind::Eliminated => EventKind::Eliminated,
                _ => EventKind::KnockedDown,
            };
            for &at in events {
                project.events.push(MediaEvent {
                    id: format!("e{}", project.events.len()),
                    source: "f".into(),
                    kind: event,
                    start: at,
                    end: at + 0.5,
                    label: String::new(),
                    score: 1.0,
                });
            }
            project.shots.push(Shot {
                id: format!("s{number}"),
                source: "f".into(),
                start,
                end,
                detected_in: start,
                detected_out: end,
                kind,
                reason: String::new(),
                score: 1.0,
                enabled: true,
                detected_enabled: Some(true),
                manual: false,
                profile: Some("apex@poc-4".into()),
                timing: None,
                starred: false,
                pick_unticked: false,
                bar_sync_range: None,
                audio: Default::default(),
            });
        }
        project
    }

    fn blank_file() -> MediaFile {
        serde_json::from_value(serde_json::json!({
            "id": "", "path": "a.mp4", "name": "a.mp4", "duration": 0.0, "size": 0,
            "width": 0, "height": 0, "fps": 60.0, "has_audio": true, "game": "apex"
        }))
        .expect("media file")
    }

    fn ranges(project: &Project) -> Vec<(f64, f64)> {
        let round = |value: f64| (value * 100.0).round() / 100.0;
        project
            .shots
            .iter()
            .map(|shot| (round(shot.start), round(shot.end)))
            .collect()
    }

    /// A knock, an engaged fight, a fallback fight, an assist and an elimination.
    fn every_kind() -> Project {
        project(
            120.0,
            &[
                (ShotKind::KnockedDown, 8.45, 10.05, &[10.0]),
                (ShotKind::Fight, 25.0, 33.7, &[30.0, 33.0]),
                (ShotKind::Fight, 48.45, 53.7, &[50.0, 53.0]),
                (ShotKind::Assist, 68.45, 70.05, &[70.0]),
                (ShotKind::Eliminated, 88.45, 90.05, &[90.0]),
            ],
        )
    }

    #[test]
    fn untouched_settings_keep_every_edge() {
        let mut project = every_kind();
        let before = ranges(&project);
        let report = retime(&mut project, Timing::default(), None);
        assert_eq!(ranges(&project), before);
        assert_eq!((report.changed, report.left), (0, 0));
    }

    #[test]
    fn each_value_applies_on_its_own_and_reset_returns_the_edges() {
        let mut project = every_kind();
        let original = ranges(&project);
        retime(&mut project, Timing::new(1.55, 1.0), None);
        assert_eq!(
            ranges(&project),
            [
                (8.45, 11.0),
                (25.0, 34.0),
                (48.45, 54.0),
                (68.45, 71.0),
                (88.45, 91.0)
            ]
        );
        retime(&mut project, Timing::new(3.0, 0.05), None);
        assert_eq!(
            ranges(&project),
            [
                (7.0, 10.05),
                (27.0, 33.7),
                (47.0, 53.7),
                (67.0, 70.05),
                (87.0, 90.05)
            ]
        );
        // Explicit timing applies even inside a fight's detected engagement.
        retime(&mut project, Timing::new(0.5, 0.05), None);
        assert_eq!(ranges(&project)[1], (29.5, 33.7));
        assert_eq!(ranges(&project)[2], (49.5, 53.7));
        retime(&mut project, Timing::default(), None);
        assert_eq!(ranges(&project), original);
    }

    #[test]
    fn neighbours_meet_between_their_events_and_the_file_bounds_hold() {
        let mut project = project(
            14.0,
            &[
                (ShotKind::KnockedDown, 0.0, 1.05, &[1.0]),
                (ShotKind::KnockedDown, 8.45, 10.05, &[10.0]),
                (ShotKind::KnockedDown, 11.45, 13.05, &[13.0]),
            ],
        );
        let report = retime(&mut project, Timing::new(4.0, 4.0), None);
        assert_eq!(ranges(&project), [(0.0, 5.0), (6.0, 11.5), (11.5, 14.0)]);
        assert_eq!(report.clamped, 3);
    }

    #[test]
    fn a_shorter_fight_lead_applies_in_both_games() {
        for (game, profile) in [
            (crate::GameId::Apex, "apex@round3"),
            (crate::GameId::Valorant, "valorant@feed1"),
        ] {
            let mut project = project(60.0, &[(ShotKind::Fight, 8.6, 13.7, &[10.0, 13.0])]);
            project.files[0].game = game;
            project.shots[0].profile = Some(profile.into());
            retime(&mut project, Timing::default(), None);
            assert_eq!(ranges(&project), [(8.6, 13.7)]);
            retime(&mut project, Timing::new(0.5, 0.3), None);
            assert_eq!(ranges(&project), [(9.5, 13.3)]);
        }
    }

    #[test]
    fn edited_shots_stay() {
        let mut project = every_kind();
        project.shots[0].start = 9.0; // Sync to beat moves an edge only.
        project.shots[2].profile = None; // Trim, split and roll.
        project.shots[3].manual = true;
        let before = ranges(&project);
        let report = retime(&mut project, Timing::new(3.0, 1.0), None);
        for index in [0, 2, 3] {
            assert_eq!(ranges(&project)[index], before[index]);
        }
        assert_eq!((report.changed, report.left), (2, 3));
    }

    #[test]
    fn only_the_given_shots_move_and_unknown_events_are_left() {
        let mut project = every_kind();
        let only = HashSet::from(["s0".to_string()]);
        retime(&mut project, Timing::new(1.55, 1.0), Some(&only));
        assert_eq!(ranges(&project)[0], (8.45, 11.0));
        assert_eq!(ranges(&project)[1], (25.0, 33.7));
        project.events.clear();
        let report = retime(&mut project, Timing::new(1.55, 2.0), None);
        // The knock already has its times stored; the rest can't be worked out.
        assert_eq!((report.changed, report.left), (1, 4));
        let saved = serde_json::to_string(&project).expect("json");
        let loaded: Project = serde_json::from_str(&saved).expect("project");
        assert_eq!(loaded.shots[0].timing, project.shots[0].timing);
        assert!(loaded.shots[1].timing.is_none());
    }

    #[test]
    fn a_shot_moved_by_the_minimum_length_or_the_file_end_still_finds_its_event() {
        let mut project = project(
            20.0,
            &[
                (ShotKind::KnockedDown, 0.0, 0.8, &[0.3]),
                (ShotKind::Fight, 14.0, 20.0, &[16.0, 19.8]),
            ],
        );
        retime(&mut project, Timing::new(1.55, 1.0), None);
        assert_eq!(ranges(&project), [(0.0, 1.3), (14.0, 20.0)]);
    }

    /// The 54-file benchmark project, when its copy is present.
    #[test]
    fn the_54_file_project_keeps_its_edges_and_reports_its_length() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../test-output/next11/sample/apex54.json");
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let original: Project = serde_json::from_str(&text).expect("project");
        let length = |project: &Project| -> f64 {
            let played = project.shots.iter().filter(|shot| shot.enabled);
            played.map(|shot| shot.end - shot.start).sum()
        };
        let edges = |project: &Project| -> Vec<(f64, f64)> {
            project.shots.iter().map(|s| (s.start, s.end)).collect()
        };
        let mut project = original.clone();
        retime(&mut project, Timing::default(), None);
        assert_eq!(edges(&project), edges(&original));
        for after in [0.05, 0.5, 1.0] {
            let mut project = original.clone();
            let report = retime(&mut project, Timing::new(DEFAULT_BEFORE, after), None);
            println!(
                "after {after}: {} shots, {} enabled, length {:.2} s -> {:.2} s, {report:?}",
                project.shots.len(),
                project.shots.iter().filter(|s| s.enabled).count(),
                length(&original),
                length(&project),
            );
            retime(&mut project, Timing::default(), None);
            assert_eq!(edges(&project), edges(&original), "reset after {after}");
        }
    }
}
