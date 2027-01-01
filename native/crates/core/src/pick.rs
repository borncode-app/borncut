//! "Pick best": ticks the strongest shots up to a target length, or up to what fits the song
//! after "Sync to beat", and puts the best one last. Shots are only ticked, unticked and
//! reordered, so trims and splits stay as they are. Planning changes nothing.

use std::collections::{HashMap, HashSet};

use crate::FPS_NUM;
use crate::beat_sync::{KnockTimes, bar_grid, base_range, sync_to_bars};
use crate::beats::BeatMap;
use crate::model::{EventKind, Project, Shot};
use crate::render::shot_frame_range;
use crate::timeline_edit::TimelineLayout;

/// What "Pick best" would do.
#[derive(Clone, Debug, PartialEq)]
pub struct PickPlan {
    /// Shot ids to keep, strongest first.
    pub keep: Vec<String>,
    /// How many shots it chooses from.
    pub of: usize,
    /// The montage's length now.
    pub frames_now: i64,
    /// Its length once picked: after "Sync to beat" where the song has beats.
    pub frames_after: i64,
}

/// The shot's range before any "Sync to beat", in seconds: what picking goes by.
fn base_seconds(shot: &Shot) -> (f64, f64) {
    let (start, span) = base_range(shot);
    let seconds = |frame: i64| frame as f64 / f64::from(FPS_NUM);
    (seconds(start), seconds(start + span))
}

/// How strong a shot is. Larger is better; fields are compared in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Strength {
    starred: bool,
    knocks: usize,
    /// 2: knocks and eliminates, 1: knocks, 0: neither.
    class: u8,
}

fn strength(project: &Project, shot: &Shot) -> Strength {
    let (start, end) = base_seconds(shot);
    let count = |kind: EventKind| {
        project
            .events
            .iter()
            .filter(|event| event.source == shot.source && event.kind == kind)
            .filter(|event| event.start >= start - 0.02 && event.start <= end + 0.001)
            .count()
    };
    let mut knocks = count(EventKind::KnockedDown);
    // Detectors without events still say what the shot is.
    if knocks == 0 && !project.events.iter().any(|e| e.source == shot.source) {
        knocks = usize::from(shot.kind.has_own_knock());
    }
    let class = match (knocks > 0, count(EventKind::Eliminated) > 0) {
        (true, true) => 2,
        (true, false) => 1,
        _ => 0,
    };
    Strength {
        starred: shot.starred,
        knocks,
        class,
    }
}

struct Ranked {
    /// Indices of the shots to choose from, strongest first and spread over the source clips.
    order: Vec<usize>,
    strengths: Vec<Strength>,
    place: Vec<(usize, f64)>,
}

impl Ranked {
    /// Among the shots now in the montage, the starred ones and those an earlier run left out.
    fn new(project: &Project) -> Self {
        let strengths: Vec<Strength> = project
            .shots
            .iter()
            .map(|shot| strength(project, shot))
            .collect();
        // Ties go by the clip and the time in it, not by the list position a run may change.
        let place: Vec<(usize, f64)> = project
            .shots
            .iter()
            .map(|shot| {
                let file = project.files.iter().position(|file| file.id == shot.source);
                (file.unwrap_or(usize::MAX), base_seconds(shot).0)
            })
            .collect();
        let mut ranked = Self {
            order: Vec::new(),
            strengths,
            place,
        };
        let mut left: Vec<usize> = (0..project.shots.len())
            .filter(|&i| {
                let shot = &project.shots[i];
                (shot.enabled || shot.starred || shot.pick_unticked)
                    && project
                        .file(&shot.source)
                        .is_some_and(|file| project.clip_checked(file))
            })
            .collect();
        let mut used: HashMap<&str, usize> = HashMap::new();
        let shots = &project.shots;
        while let Some(best) = left.iter().copied().max_by(|&a, &b| {
            let from = |i: usize| used.get(shots[i].source.as_str()).copied().unwrap_or(0);
            ranked.strengths[a]
                .cmp(&ranked.strengths[b])
                // Equally strong: a source used less, then the detection score, then the
                // earlier shot.
                .then(from(b).cmp(&from(a)))
                .then(shots[a].score.total_cmp(&shots[b].score))
                .then_with(|| ranked.earlier(b, a))
        }) {
            left.retain(|&i| i != best);
            *used.entry(shots[best].source.as_str()).or_default() += 1;
            ranked.order.push(best);
        }
        ranked
    }

    fn earlier(&self, a: usize, b: usize) -> std::cmp::Ordering {
        self.place[a]
            .0
            .cmp(&self.place[b].0)
            .then(self.place[a].1.total_cmp(&self.place[b].1))
    }

    /// The order picked in is mostly strength, but spreading over sources can put a lower score
    /// ahead; the best for the ends is the strongest, then the higher score.
    fn ids(&self, project: &Project, mut picked: Vec<usize>) -> Vec<String> {
        picked.sort_by(|&a, &b| {
            self.strengths[b]
                .cmp(&self.strengths[a])
                .then(project.shots[b].score.total_cmp(&project.shots[a].score))
                .then_with(|| self.earlier(a, b))
        });
        picked
            .iter()
            .map(|&i| project.shots[i].id.clone())
            .collect()
    }

    /// The strongest shot alone, for a target no shot fits.
    fn strongest(&self) -> Option<usize> {
        self.order.iter().copied().max_by(|&a, &b| {
            self.strengths[a]
                .cmp(&self.strengths[b])
                .then_with(|| self.earlier(b, a))
        })
    }

    fn plan(&self, project: &Project, picked: Vec<usize>, frames_after: i64) -> PickPlan {
        PickPlan {
            keep: self.ids(project, picked),
            of: self.order.len(),
            frames_now: TimelineLayout::from_project(project).total_frames,
            frames_after,
        }
    }
}

fn frames(shot: &Shot) -> i64 {
    shot_frame_range(shot.start, shot.end).1
}

/// Picks for `target` seconds of the shots' own lengths. Starred shots are always kept.
pub fn plan_length(project: &Project, target: f64) -> Option<PickPlan> {
    let ranked = Ranked::new(project);
    let mut room = (target * f64::from(FPS_NUM)).round() as i64;
    let mut picked = Vec::new();
    for &i in &ranked.order {
        let shot = &project.shots[i];
        if shot.starred || frames(shot) <= room {
            room -= frames(shot);
            picked.push(i);
        }
    }
    if picked.is_empty() {
        picked.push(ranked.strongest()?);
    }
    let length = picked.iter().map(|&i| frames(&project.shots[i])).sum();
    Some(ranked.plan(project, picked, length))
}

/// Picks for the kept part of the song: the most shots that "Sync to beat" then ends by the
/// song's last strong beat. Starred shots are kept even past it. Without beats, by length.
pub fn plan_song(project: &Project, map: &BeatMap) -> Option<PickPlan> {
    let music = project.music.as_ref()?;
    let length = music.effective_end(music.duration) - music.effective_offset();
    if bar_grid(project, map).beats.is_empty() {
        return plan_length(project, length);
    }
    let ranked = Ranked::new(project);
    // The same clips whether or not the montage is synced at present.
    let mut plain = project.clone();
    for shot in &mut plain.shots {
        (shot.start, shot.end) = base_seconds(shot);
        shot.bar_sync_range = None;
    }
    // The synced length, and whether it ends in time.
    let synced = |picked: &[usize]| {
        let mut trial = plain.clone();
        apply_ids(&mut trial, &ranked.order, &ranked.ids(project, picked.to_vec()));
        let grid = bar_grid(&trial, map);
        let limit = grid.strong.last().copied().unwrap_or(grid.song_end);
        let total = sync_to_bars(&mut trial, map, &KnockTimes::default()).frames_after;
        (total, total <= limit)
    };
    let (starred, others): (Vec<usize>, Vec<usize>) = ranked
        .order
        .iter()
        .copied()
        .partition(|&i| project.shots[i].starred);
    let first = |n: usize| [&starred[..], &others[..n]].concat();
    let mut count = others.len();
    if !others.is_empty() && !synced(&first(count)).1 {
        // The largest number of the ranked shots that fits.
        let (mut low, mut high) = (0, others.len() - 1);
        while low < high {
            let middle = (low + high).div_ceil(2);
            if synced(&first(middle)).1 {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        count = low;
    }
    let mut picked = first(count);
    // Then any further shot, best first, that still fits.
    for &i in &others[count..] {
        picked.push(i);
        if !synced(&picked).1 {
            picked.pop();
        }
    }
    if picked.is_empty() {
        picked.push(ranked.strongest()?);
    }
    let total = synced(&picked).0;
    Some(ranked.plan(project, picked, total))
}

/// Ticks `keep` (strongest first) among `candidates` and puts the best at the ends.
fn apply_ids(project: &mut Project, candidates: &[usize], keep: &[String]) {
    let kept: HashSet<&str> = keep.iter().map(String::as_str).collect();
    for &i in candidates {
        let shot = &mut project.shots[i];
        shot.enabled = kept.contains(shot.id.as_str());
        shot.pick_unticked = !shot.enabled;
    }
    put_at_the_ends(&mut project.shots, keep);
}

/// Carries out a plan made for this project. Returns whether anything changed.
pub fn apply_plan(project: &mut Project, plan: &PickPlan) -> bool {
    let candidates = Ranked::new(project).order;
    if plan.keep.is_empty() {
        return false;
    }
    let before = project.shots.clone();
    apply_ids(project, &candidates, &plan.keep);
    project.shots != before
}

/// Plans for `target` seconds and carries it out. Returns whether anything changed.
pub fn pick_best(project: &mut Project, target: f64) -> bool {
    plan_length(project, target).is_some_and(|plan| apply_plan(project, &plan))
}

/// Moves the strongest of `picked` (best first) to the end of the picked shots and the second to
/// their start. No other shot changes its order, so another run starts from the user's own.
fn put_at_the_ends(shots: &mut Vec<Shot>, picked: &[String]) {
    let [best, opener, ..] = picked else {
        return;
    };
    let in_montage: Vec<&String> = shots
        .iter()
        .map(|shot| &shot.id)
        .filter(|id| picked.contains(id))
        .collect();
    if in_montage.first() == Some(&opener) && in_montage.last() == Some(&best) {
        return;
    }
    let slot = shots
        .iter()
        .position(|shot| picked.contains(&shot.id))
        .unwrap_or(0);
    let mut take = |id: &String| {
        let at = shots.iter().position(|shot| shot.id == *id);
        at.map(|at| shots.remove(at))
    };
    let (Some(best), Some(opener)) = (take(best), take(opener)) else {
        return;
    };
    let first = shots.iter().position(|shot| picked.contains(&shot.id));
    let last = shots.iter().rposition(|shot| picked.contains(&shot.id));
    match (first, last) {
        (Some(first), Some(last)) => {
            shots.insert(last + 1, best);
            shots.insert(first, opener);
        }
        _ => {
            let at = slot.min(shots.len());
            shots.insert(at, opener);
            shots.insert(at + 1, best);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GameId, MediaEvent, ShotKind};
    use crate::{GameSource, MediaInfo};

    /// Shots of 10 s each: (source file 0 or 1, knocks, eliminated, score).
    fn project(shots: &[(usize, usize, bool, f32)]) -> Project {
        let mut project = Project::default();
        let info = MediaInfo {
            duration: 600.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        };
        let files: Vec<String> = ["Apex Legends a.mp4", "Apex Legends b.mp4"]
            .iter()
            .map(|name| {
                project
                    .add_file(
                        std::path::Path::new(name),
                        &info,
                        GameId::Apex,
                        GameSource::Filename,
                    )
                    .0
            })
            .collect();
        for (i, &(file, knocks, eliminated, score)) in shots.iter().enumerate() {
            let start = 20.0 * i as f64;
            project.shots.push(Shot {
                id: format!("s{i}"),
                source: files[file].clone(),
                start,
                end: start + 10.0,
                detected_in: start,
                detected_out: start + 10.0,
                kind: ShotKind::Manual,
                reason: String::new(),
                score,
                enabled: true,
                detected_enabled: None,
                manual: false,
                profile: None,
                timing: None,
                starred: false,
                pick_unticked: false,
                bar_sync_range: None,
                audio: Default::default(),
            });
            let mut event = |kind, at: f64| {
                project.events.push(MediaEvent {
                    id: format!("e{i}-{at}"),
                    source: files[file].clone(),
                    kind,
                    start: at,
                    end: at + 1.0,
                    label: String::new(),
                    score: 1.0,
                });
            };
            for k in 0..knocks {
                event(EventKind::KnockedDown, start + 1.0 + k as f64);
            }
            if eliminated {
                event(EventKind::Eliminated, start + 8.0);
            }
        }
        project
    }

    fn montage(project: &Project) -> Vec<&str> {
        project
            .shots
            .iter()
            .filter(|shot| shot.enabled)
            .map(|shot| shot.id.as_str())
            .collect()
    }

    #[test]
    fn knocks_then_elimination_decide_and_the_best_goes_last() {
        let mut p = project(&[
            (0, 1, false, 1.0),
            (0, 3, false, 1.0),
            (0, 0, false, 9.0),
            (0, 1, true, 1.0),
            (0, 2, false, 1.0),
        ]);
        assert!(pick_best(&mut p, 30.0));
        // 3 knocks last, 2 knocks opens, then knock + eliminated in its place.
        assert_eq!(montage(&p), ["s4", "s3", "s1"]);
        assert_eq!(p.shots.len(), 5);
        assert!(!pick_best(&mut p, 30.0), "running it again changes nothing");
    }

    #[test]
    fn starred_shots_stay_even_over_the_target() {
        let mut p = project(&[(0, 3, false, 1.0), (0, 0, false, 1.0), (0, 1, false, 1.0)]);
        p.shots[1].starred = true;
        p.shots[1].enabled = false;
        p.shots[2].starred = true;
        assert!(pick_best(&mut p, 5.0));
        // Starred with most knocks goes last.
        assert_eq!(montage(&p), ["s1", "s2"]);
    }

    #[test]
    fn unticked_shots_are_not_candidates_and_too_few_shots_are_all_kept() {
        let mut p = project(&[(0, 1, false, 1.0), (0, 3, false, 1.0), (0, 2, false, 1.0)]);
        p.shots[1].enabled = false;
        pick_best(&mut p, 600.0);
        assert_eq!(montage(&p), ["s0", "s2"]);
        assert!(!p.shot("s1").unwrap().enabled);
        let mut none = project(&[]);
        assert!(!pick_best(&mut none, 60.0));
    }

    #[test]
    fn ties_spread_over_sources_then_go_by_score() {
        let mut p = project(&[
            (0, 1, false, 3.0),
            (0, 1, false, 2.0),
            (1, 1, false, 1.0),
            (1, 1, false, 0.5),
        ]);
        pick_best(&mut p, 20.0);
        assert_eq!(montage(&p), ["s2", "s0"]);
    }

    #[test]
    fn running_again_picks_as_from_the_original_and_leaves_hand_unticked_shots_out() {
        let shots: Vec<(usize, usize, bool, f32)> = (0..20)
            .map(|i| (i % 2, (i * 7) % 4, i % 5 == 0, ((i * 3) % 4) as f32))
            .collect();
        let mut original = project(&shots);
        let off = ["s3".to_string()];
        original.set_shots_enabled(&off, false);
        let mut again = original.clone();
        for target in [60.0, 120.0, 30.0, 600.0] {
            pick_best(&mut again, target);
            let mut direct = original.clone();
            pick_best(&mut direct, target);
            assert_eq!(montage(&again), montage(&direct), "{target}");
            assert!(!again.shot("s3").unwrap().enabled);
        }
        // Ticked and unticked by hand, a shot Pick best left out stays out.
        pick_best(&mut again, 30.0);
        let left_out = again
            .shots
            .iter()
            .find(|shot| shot.pick_unticked)
            .unwrap()
            .id
            .clone();
        let saved = serde_json::to_string(&again).unwrap();
        let mut again: Project = serde_json::from_str(&saved).unwrap();
        assert!(again.shot(&left_out).unwrap().pick_unticked, "saved");
        assert!(again.set_shots_enabled(std::slice::from_ref(&left_out), true));
        assert!(!again.shot(&left_out).unwrap().pick_unticked);
        assert!(again.set_shots_enabled(std::slice::from_ref(&left_out), false));
        pick_best(&mut again, 600.0);
        assert!(!again.shot(&left_out).unwrap().enabled);
    }

    #[test]
    fn a_target_shorter_than_any_shot_keeps_the_best() {
        let mut p = project(&[(0, 1, false, 1.0), (0, 2, false, 1.0)]);
        pick_best(&mut p, 3.0);
        assert_eq!(montage(&p), ["s1"]);
    }

    #[test]
    fn stars_are_saved_only_when_set_and_old_projects_have_none() {
        let mut p = project(&[(0, 1, false, 1.0)]);
        let plain = serde_json::to_string(&p).unwrap();
        assert!(!plain.contains("starred"));
        p.shots[0].starred = true;
        let starred = serde_json::to_string(&p).unwrap();
        let back: Project = serde_json::from_str(&starred).unwrap();
        assert!(back.shots[0].starred);
        let old: Project = serde_json::from_str(&plain).unwrap();
        assert!(!old.shots[0].starred);
    }

    /// `count` shots over four clips, each about a bar long with a knock inside, and a song.
    fn sung(count: usize, seed: u32, song: f64) -> (Project, BeatMap) {
        let mut project = project(&[]);
        let info = MediaInfo {
            duration: 3000.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        };
        for name in ["Apex Legends c.mp4", "Apex Legends d.mp4"] {
            project.add_file(
                std::path::Path::new(name),
                &info,
                GameId::Apex,
                GameSource::Filename,
            );
        }
        for file in &mut project.files {
            file.duration = 3000.0;
        }
        let files: Vec<String> = project.files.iter().map(|f| f.id.clone()).collect();
        let mut state = seed;
        let mut next = move |n: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % n
        };
        for i in 0..count {
            let file = files[i % 4].clone();
            let start = 10.0 + (i / 4) as f64 * 12.0;
            let end = start + 1.5 + f64::from(next(40)) / 60.0;
            project.shots.push(Shot {
                id: format!("s{i}"),
                source: file.clone(),
                start,
                end,
                detected_in: start,
                detected_out: end,
                kind: ShotKind::KnockedDown,
                reason: String::new(),
                score: next(1000) as f32 / 1000.0,
                enabled: true,
                detected_enabled: Some(true),
                manual: false,
                profile: None,
                timing: None,
                starred: false,
                pick_unticked: false,
                bar_sync_range: None,
                audio: Default::default(),
            });
            for knock in 0..1 + next(2) {
                let at = end - 0.5 - f64::from(knock) * 0.4;
                project.events.push(MediaEvent {
                    id: format!("e{i}-{knock}"),
                    source: file.clone(),
                    kind: EventKind::KnockedDown,
                    start: at,
                    end: at,
                    label: String::new(),
                    score: 1.0,
                });
            }
        }
        project.music = Some(crate::MusicRef {
            path: "song.mp3".into(),
            title: "song".into(),
            duration: song + 20.0,
            offset: f64::from(next(20)) / 7.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        project.music.as_mut().unwrap().end =
            Some(project.music.as_ref().unwrap().offset + song);
        let beats: Vec<f64> = (0..).map(|i| f64::from(i) * 0.5).take_while(|&t| t < song + 20.0).collect();
        let map = BeatMap {
            bpm: 120.0,
            clarity: 1.0,
            accents: (0..beats.len()).map(|i| f64::from(i % 4 == 0)).collect(),
            beats,
        };
        (project, map)
    }

    fn sorted(ids: &[String]) -> Vec<String> {
        let mut ids = ids.to_vec();
        ids.sort();
        ids
    }

    #[test]
    fn a_song_pick_ends_just_before_the_song_and_is_the_same_every_time() {
        let mut dropped = 0;
        for seed in 0..40 {
            let (mut p, map) = sung(20 + seed as usize % 30, seed, 20.0 + f64::from(seed % 7) * 6.0);
            for star in 0..seed % 3 {
                p.shots[star as usize * 5].starred = true;
            }
            let before = p.clone();
            let plan = plan_song(&p, &map).unwrap();
            assert_eq!(p, before, "planning changes nothing");
            assert!(p.shots.iter().filter(|s| s.starred).all(|s| plan.keep.contains(&s.id)));
            apply_plan(&mut p, &plan);
            let grid = bar_grid(&p, &map);
            let limit = *grid.strong.last().unwrap();
            let mut synced = p.clone();
            let end = sync_to_bars(&mut synced, &map, &KnockTimes::default()).frames_after;
            assert_eq!(end, plan.frames_after, "seed {seed}: Sync gives the length shown");
            assert!(end <= limit, "seed {seed}: {end} after {limit}");
            if plan.keep.len() < plan.of {
                dropped += 1;
                assert!(limit - end <= 2 * 120, "seed {seed}: {end} far before {limit}");
            }
            // After Pick, after Sync, and after Pick again on the synced montage.
            for project in [&p, &synced] {
                let again = plan_song(project, &map).unwrap();
                assert_eq!(again.keep, plan.keep, "seed {seed}");
                assert_eq!(again.of, plan.of);
                assert_eq!(again.frames_after, plan.frames_after);
            }
            assert!(!apply_plan(&mut p, &plan), "a second Pick changes nothing");
            // Synced without ever picking, then picked: the same set.
            let mut first = before.clone();
            sync_to_bars(&mut first, &map, &KnockTimes::default());
            assert_eq!(sorted(&plan_song(&first, &map).unwrap().keep), sorted(&plan.keep), "seed {seed}");
        }
        assert!(dropped > 20, "{dropped}");
    }

    #[test]
    fn everything_that_fits_is_kept() {
        let (p, map) = sung(8, 3, 200.0);
        let plan = plan_song(&p, &map).unwrap();
        assert_eq!((plan.keep.len(), plan.of), (8, 8));
    }

    #[test]
    fn starred_shots_stay_past_the_song_and_the_true_length_is_given() {
        let (mut p, map) = sung(12, 5, 8.0);
        for shot in &mut p.shots {
            shot.starred = true;
        }
        let plan = plan_song(&p, &map).unwrap();
        assert_eq!(plan.keep.len(), 12);
        assert!(plan.frames_after > 12 * 60, "{}", plan.frames_after);
    }

    #[test]
    fn a_song_without_a_tempo_is_picked_by_length() {
        let (p, _) = sung(20, 7, 12.0);
        let plan = plan_song(&p, &BeatMap::default()).unwrap();
        assert_eq!(plan, plan_length(&p, 12.0).unwrap());
        assert!(plan.frames_after <= 12 * 60 && plan.frames_after > 9 * 60);
    }

    #[test]
    fn no_shots_give_no_plan() {
        let (mut p, map) = sung(4, 1, 30.0);
        p.shots.clear();
        assert_eq!(plan_song(&p, &map), None);
    }
}
