//! "Sync to beat": places cuts on the bar grid and tries to put the last knock before each cut.
//! Clip order stays; video is never looped, stretched or retimed.

use std::collections::HashMap;

use crate::FPS_NUM;
use crate::beats::BeatMap;
use crate::model::{BarSyncRange, EventKind, Project, Shot};
use crate::render::shot_frame_range;
use crate::timeline_edit::TimelineLayout;

/// Shortest clip the sync makes, unless the clip was shorter already.
const MIN_FRAMES: i64 = 30;
/// Footage kept before and after a knock, unless the clip had less already.
const KNOCK_LEAD: i64 = 18;
const KNOCK_TAIL: i64 = 12;
/// A cut moves by at most this much, or one beat if that is longer.
const MIN_REACH: i64 = 45;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Cuts (clip ends) inside the song.
    pub cuts: usize,
    /// Cuts within one frame of a beat, before and after.
    pub on_beat_before: usize,
    pub on_beat_after: usize,
    /// Clips inside the song that could not reach a beat and were left as they were.
    pub unfitted: usize,
    pub changed: usize,
    pub frames_before: i64,
    pub frames_after: i64,
    /// Clips inside the song with a knock, and those whose knock is within one frame of a beat,
    /// before and after.
    pub knocks: usize,
    pub knocks_on_before: usize,
    pub knocks_on_after: usize,
}

/// Where a knock is, to the frame, for those events it could be worked out for (event id to
/// source seconds). Others are taken at their stored time.
pub type KnockTimes = HashMap<String, f64>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Downbeat {
    pub beat: usize,
    pub shift: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SyncedBeatGrid {
    pub song: std::path::PathBuf,
    pub map: BeatMap,
    pub knocks: KnockTimes,
    pub downbeats: Vec<Downbeat>,
    pub offset: f64,
    pub beats: Vec<i64>,
    pub strong: Vec<i64>,
    ranges: std::collections::BTreeMap<String, (i64, i64)>,
}

impl SyncedBeatGrid {
    pub fn choice(&self, time: f64, snap: bool) -> Option<Downbeat> {
        let beats = &self.map.beats;
        let i = beats.partition_point(|&beat| beat < time);
        let beat = [i.checked_sub(1), (i < beats.len()).then_some(i)]
            .into_iter()
            .flatten()
            .min_by(|&a, &b| (beats[a] - time).abs().total_cmp(&(beats[b] - time).abs()))?;
        let half = (if self.map.bpm > 0.0 {
            30.0 / self.map.bpm
        } else {
            0.25
        })
        .min(0.5);
        Some(Downbeat {
            beat,
            shift: if snap {
                0.0
            } else {
                (time - beats[beat]).clamp(-half, half)
            },
        })
    }
}

pub fn synced_grid(project: &Project) -> Option<&SyncedBeatGrid> {
    let song = project.music.as_ref()?;
    project
        .beat_grid
        .as_deref()
        .filter(|grid| grid.song == song.path)
}

/// A correction replaces an anchor on the same beat; later anchors delimit its effect.
pub fn choose_downbeat(choices: &mut Vec<Downbeat>, choice: Downbeat) {
    for anchor in choices.iter_mut() {
        anchor.shift = choice.shift;
    }
    match choices.binary_search_by_key(&choice.beat, |anchor| anchor.beat) {
        Ok(i) => choices[i] = choice,
        Err(i) => choices.insert(i, choice),
    }
}

/// Applies the visible planner grid and saves its inputs and exact marks in the same edit.
pub fn sync_and_store(
    project: &mut Project,
    map: BeatMap,
    knocks: KnockTimes,
    downbeats: Vec<Downbeat>,
) -> BarSyncReport {
    let Some(song) = project.music.as_ref() else {
        return BarSyncReport::default();
    };
    let song_path = song.path.clone();
    let offset = song.effective_offset();
    let grid = grid_with_choices(project, &map, &downbeats);
    let locked = synced_grid(project)
        .map(|previous| {
            project
                .shots
                .iter()
                .filter(|shot| {
                    previous.ranges.get(&shot.id) != Some(&shot_frame_range(shot.start, shot.end))
                })
                .map(|shot| shot.id.clone())
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();
    let report = apply_bar_grid(project, &grid, &knocks, &locked);
    let ranges = project
        .shots
        .iter()
        .filter(|shot| !locked.contains(&shot.id))
        .map(|shot| (shot.id.clone(), shot_frame_range(shot.start, shot.end)))
        .collect();
    project.beat_grid = Some(std::sync::Arc::new(SyncedBeatGrid {
        song: song_path,
        map,
        knocks,
        downbeats,
        offset,
        beats: grid.beats,
        strong: grid.strong,
        ranges,
    }));
    report
}

fn frame(seconds: f64) -> i64 {
    (seconds * f64::from(FPS_NUM)).round() as i64
}

/// Detected beats plus the manual markers, in song seconds. A marker replaces any detected
/// beat within `0.4` of a beat of it.
pub fn merge_beats(detected: &[f64], markers: &[f64]) -> Vec<f64> {
    let mut intervals: Vec<f64> = detected.windows(2).map(|pair| pair[1] - pair[0]).collect();
    intervals.sort_by(f64::total_cmp);
    let near = 0.4 * intervals.get(intervals.len() / 2).copied().unwrap_or(0.5);
    let mut beats: Vec<f64> = detected
        .iter()
        .copied()
        .filter(|beat| markers.iter().all(|marker| (marker - beat).abs() > near))
        .chain(markers.iter().copied())
        .collect();
    beats.sort_by(f64::total_cmp);
    beats
}

/// Beat positions on the timeline, in frames: the song starts at its offset.
fn timeline_beats(project: &Project, beats: &[f64]) -> (Vec<i64>, i64) {
    let Some(music) = project.music.as_ref() else {
        return (Vec::new(), 0);
    };
    let offset = music.effective_offset();
    let end = frame((music.effective_end(music.duration) - offset).max(0.0));
    let mut frames: Vec<i64> = beats
        .iter()
        .map(|beat| frame(beat - offset))
        .filter(|&f| f > 0 && f <= end)
        .collect();
    frames.sort_unstable();
    frames.dedup();
    (frames, end)
}

fn on_beat(beats: &[i64], cut: i64) -> bool {
    let at = beats.partition_point(|&b| b < cut - 1);
    beats.get(at).is_some_and(|&b| b <= cut + 1)
}

/// Cuts inside the song, and how many of them are within one frame of a beat.
fn count(project: &Project, beats: &[i64], end: i64) -> (usize, usize) {
    let layout = TimelineLayout::from_project(project);
    let cuts: Vec<i64> = layout
        .clips
        .iter()
        .map(|clip| clip.end_frame)
        .filter(|&cut| cut <= end)
        .collect();
    let on = cuts.iter().filter(|&&cut| on_beat(beats, cut)).count();
    (cuts.len(), on)
}

/// The new source range `[in, out)` of a clip that should be `length` frames long. The end
/// moves first, so a start the user chose stays where possible.
struct Room {
    start: i64,
    end: i64,
    /// Latest allowed start and earliest allowed end (knocks).
    latest_start: i64,
    earliest_end: i64,
    /// The first and last source frames not used by a neighbour.
    from: i64,
    source: i64,
}

impl Room {
    fn fit(&self, length: i64) -> (i64, i64) {
        let end = (self.start + length).clamp(self.earliest_end, self.source);
        let start = (end - length).clamp(self.from, self.latest_start.max(self.from));
        (start, start + length)
    }

    fn shortest(&self, current: i64) -> i64 {
        (self.earliest_end - self.latest_start)
            .max(MIN_FRAMES.min(current))
            .max(1)
    }
}

/// The source frame of the clip's last own knock: what goes on the beat.
fn anchor(
    project: &Project,
    source: &str,
    start: i64,
    end: i64,
    times: &KnockTimes,
) -> Option<i64> {
    project
        .events
        .iter()
        .filter(|event| event.source == source && event.kind == EventKind::KnockedDown)
        // Which knocks belong to the clip goes by the stored time, so that it does not change.
        .filter(|event| (start..=end).contains(&frame(event.start)))
        .map(|event| frame(times.get(&event.id).copied().unwrap_or(event.start)))
        .max()
}

/// Knocks inside the song, and how many of them are within one frame of a beat.
fn count_knocks(project: &Project, beats: &[i64], end: i64, times: &KnockTimes) -> (usize, usize) {
    let (mut knocks, mut on) = (0, 0);
    for clip in &TimelineLayout::from_project(project).clips {
        let shot = &project.shots[clip.shot_index];
        let (start, length) = shot_frame_range(shot.start, shot.end);
        let Some(knock) = anchor(project, &shot.source, start, start + length, times) else {
            continue;
        };
        let at = clip.end_frame - length + knock - start;
        if at >= 0 && at <= end {
            knocks += 1;
            on += usize::from(on_beat(beats, at));
        }
    }
    (knocks, on)
}

/// Source frames a clip may use without repeating its neighbours' footage from the same file.
fn bounds(project: &Project, layout: &TimelineLayout, at: usize, source: i64) -> (i64, i64) {
    let shot = &project.shots[layout.clips[at].shot_index];
    let (start, length) = shot_frame_range(shot.start, shot.end);
    let (mut from, mut to) = (0, source);
    for other in [at.checked_sub(1), Some(at + 1)].into_iter().flatten() {
        let Some(clip) = layout.clips.get(other) else {
            continue;
        };
        let other = &project.shots[clip.shot_index];
        if other.source != shot.source {
            continue;
        }
        let (other_start, other_length) = shot_frame_range(other.start, other.end);
        // Footage the two already share stays shared; it must only not grow.
        if other_start + other_length <= start + length / 2 {
            from = from.max((other_start + other_length).min(start));
        } else if other_start >= start + length / 2 {
            to = to.min(other_start.max(start + length));
        }
    }
    (from, to)
}

#[derive(Debug, Default)]
pub struct BarSyncReport {
    pub cuts: usize,
    pub strong_cuts: usize,
    pub last_beat_knocks: usize,
    pub earlier_beat_knocks: usize,
    pub off_beat_knocks: usize,
    pub short_fallbacks: usize,
    pub other_fallbacks: usize,
    pub changed: usize,
    pub frames_before: i64,
    pub frames_after: i64,
    pub plan: Vec<BarPlacement>,
}

#[derive(Debug)]
pub struct BarPlacement {
    pub shot_index: usize,
    pub bars: i64,
    pub cut: i64,
    pub strong: bool,
    pub knock_from_cut: Option<usize>,
    pub knock_frames: Option<(i64, i64)>,
    pub knock_unmoved: bool,
    pub in_song: bool,
    pub rule: &'static str,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct BarPhase {
    pub first_beat: usize,
    pub phase: usize,
    pub confidence: f64,
}

/// Select a phase over local stretches, switching only after consecutive strong evidence.
pub fn bar_phases(accents: &[f64], meter: usize) -> Vec<BarPhase> {
    assert!(matches!(meter, 2 | 4 | 8));
    let block = meter * 4;
    let mut current = 0;
    let mut pending = None;
    let mut result = Vec::new();
    for (index, stretch) in accents.chunks(block).enumerate() {
        let mut phase = current;
        let mut confidence = 0.0;
        if stretch.len() >= meter * 2 {
            let mut means: Vec<_> = (0..meter)
                .map(|phase| {
                    let samples = stretch.iter().skip(phase).step_by(meter);
                    let count = samples.clone().count();
                    (phase, samples.sum::<f64>() / count as f64)
                })
                .collect();
            means.sort_by(|a, b| b.1.total_cmp(&a.1));
            phase = means[0].0;
            confidence = (means[0].1 - means[1].1).max(0.0);
        }
        if confidence >= 0.16 {
            if index == 0 || pending == Some(phase) {
                current = phase;
            }
            pending = Some(phase);
        } else {
            pending = None;
        }
        result.push(BarPhase {
            first_beat: index * block,
            phase: current,
            confidence,
        });
    }
    result
}

pub fn bar_meter(period: f64, usual: f64) -> usize {
    [4, 2, 8]
        .into_iter()
        .min_by(|&a, &b| {
            let cost = |n| {
                let seconds = n as f64 * period;
                (
                    (seconds - seconds.clamp(1.25, 2.6)).abs(),
                    (seconds - usual).abs(),
                )
            };
            let (a, x) = cost(a);
            let (b, y) = cost(b);
            a.total_cmp(&b).then(x.total_cmp(&y))
        })
        .unwrap()
}

#[derive(Debug)]
pub struct BarGrid {
    pub meter: usize,
    pub beats: Vec<i64>,
    pub strong: Vec<i64>,
    pub phases: Vec<BarPhase>,
    pub song_end: i64,
    bar_frames: i64,
}

/// Frame grid derived from absolute song times, including manual phase anchors.
pub fn bar_grid(project: &Project, map: &BeatMap) -> BarGrid {
    grid_with_choices(
        project,
        map,
        synced_grid(project).map_or(&[], |grid| &grid.downbeats),
    )
}

pub fn grid_with_choices(project: &Project, map: &BeatMap, choices: &[Downbeat]) -> BarGrid {
    let beat_period = if map.bpm > 0.0 { 60.0 / map.bpm } else { 0.5 };
    let mut lengths: Vec<_> = project
        .included_shots()
        .into_iter()
        .map(|shot| base_range(shot).1 as f64 / f64::from(FPS_NUM))
        .collect();
    lengths.sort_by(f64::total_cmp);
    let meter = bar_meter(
        beat_period,
        lengths.get(lengths.len() / 2).copied().unwrap_or(2.0),
    );
    let phases = bar_phases(&map.accents, meter);
    let markers = project
        .music
        .as_ref()
        .map_or(&[][..], |song| song.beat_markers.as_slice());
    let phase_changes: Vec<_> = phases
        .windows(2)
        .filter(|pair| pair[0].phase != pair[1].phase)
        .map(|pair| pair[1].first_beat)
        .collect();
    let correction = |index| {
        let region = phase_changes.partition_point(|&first| first <= index);
        let from = region.checked_sub(1).map_or(0, |i| phase_changes[i]);
        let to = phase_changes.get(region).copied().unwrap_or(usize::MAX);
        let choices = &choices
            [choices.partition_point(|c| c.beat < from)..choices.partition_point(|c| c.beat < to)];
        choices.get(
            choices
                .partition_point(|c| c.beat <= index)
                .saturating_sub(1),
        )
    };
    let shift = choices.first().map_or(0.0, |anchor| anchor.shift);
    let shifted: Vec<_> = map.beats.iter().map(|&beat| beat + shift).collect();
    let merged = merge_beats(&shifted, markers);
    let anchors: Vec<_> = merged
        .iter()
        .enumerate()
        .filter_map(|(index, beat)| markers.contains(beat).then_some(index))
        .collect();
    let mut phase_index = 0;
    let strong: Vec<_> = merged
        .iter()
        .enumerate()
        .filter_map(|(i, &beat)| {
            let original = shifted.partition_point(|&candidate| candidate < beat);
            while phases
                .get(phase_index + 1)
                .is_some_and(|p| p.first_beat <= original)
            {
                phase_index += 1;
            }
            if let Some(&anchor) = anchors
                .iter()
                .min_by_key(|&&anchor| i.abs_diff(anchor))
                .filter(|&&anchor| i.abs_diff(anchor) <= meter * 2)
            {
                return (i % meter == anchor % meter).then_some(beat);
            }
            if let Some(anchor) = correction(original) {
                return (original % meter == anchor.beat % meter).then_some(beat);
            }
            (original % meter == phases.get(phase_index).map_or(0, |p| p.phase)).then_some(beat)
        })
        .collect();
    let (beats, song_end) = timeline_beats(project, &merged);
    let (strong, _) = timeline_beats(project, &strong);
    BarGrid {
        meter,
        beats,
        strong,
        phases,
        song_end,
        bar_frames: frame(beat_period * meter as f64).max(1),
    }
}

struct BarClip {
    shot_index: usize,
    room: Room,
    knocks: Vec<(i64, i64)>,
}

pub(crate) fn base_range(shot: &Shot) -> (i64, i64) {
    let current = shot_frame_range(shot.start, shot.end);
    shot.bar_sync_range
        .filter(|range| range.synced == current)
        .map_or(current, |range| range.original)
}

/// The same immutable range is used by the planner and the knock-refinement worker.
pub(crate) fn bar_knock_in_range(shot: &Shot, seconds: f64) -> bool {
    let (start, span) = base_range(shot);
    (start..=start + span).contains(&frame(seconds))
}

/// Mostly the same footage twice: a repeat the user made, which Sync must not pull apart.
fn repeats(a: &Room, b: &Room) -> bool {
    2 * (a.end.min(b.end) - a.start.max(b.start)) > (a.end - a.start).min(b.end - b.start)
}

fn describe_clips(project: &Project, layout: &TimelineLayout, times: &KnockTimes) -> Vec<BarClip> {
    let mut sources: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut clips: Vec<_> = layout
        .clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            let shot = &project.shots[clip.shot_index];
            let (start, length) = base_range(shot);
            let source = project.file(&shot.source).map_or(start + length, |f| {
                (f.duration * f64::from(FPS_NUM)).floor() as i64
            });
            sources.entry(&shot.source).or_default().push(index);
            BarClip {
                shot_index: clip.shot_index,
                room: Room {
                    start,
                    end: start + length,
                    latest_start: source,
                    earliest_end: 0,
                    from: 0,
                    source,
                },
                knocks: Vec::new(),
            }
        })
        .collect();
    for event in project
        .events
        .iter()
        .filter(|event| event.kind == EventKind::KnockedDown)
    {
        let Some(indices) = sources.get(event.source.as_str()) else {
            continue;
        };
        let stored = frame(event.start);
        let owner = indices
            .iter()
            .copied()
            .filter(|&index| {
                bar_knock_in_range(&project.shots[clips[index].shot_index], event.start)
            })
            .min_by_key(|&index| {
                let clip = &clips[index];
                let timing = project.shots[clip.shot_index].timing;
                let outside =
                    timing.is_some_and(|t| !(frame(t.first)..=frame(t.last)).contains(&stored));
                (
                    outside,
                    // At the very end of a range the knock belongs to a clip that shows it.
                    stored >= clip.room.end,
                    (clip.room.start + clip.room.end - 2 * stored).abs(),
                    clip.shot_index,
                )
            });
        if let Some(index) = owner {
            let last_frame = (clips[index].room.source - 1).max(0);
            if (0..=last_frame).contains(&stored) {
                let refined = frame(times.get(&event.id).copied().unwrap_or(event.start))
                    .clamp(0, last_frame);
                let copies: Vec<usize> = indices
                    .iter()
                    .copied()
                    .filter(|&other| {
                        let shot = &project.shots[clips[other].shot_index];
                        other == index
                            || (repeats(&clips[other].room, &clips[index].room)
                                && bar_knock_in_range(shot, event.start))
                    })
                    .collect();
                for other in copies {
                    clips[other].knocks.push((stored, refined));
                }
            }
        }
    }
    for indices in sources.values_mut() {
        let anchor = |clip: &BarClip| {
            clip.knocks
                .iter()
                .map(|&(stored, _)| stored)
                .min()
                .unwrap_or((clip.room.start + clip.room.end) / 2)
        };
        indices.sort_by_key(|&index| (anchor(&clips[index]), clips[index].shot_index));
        for &index in indices.iter() {
            let clip = &mut clips[index];
            if let Some(first) = clip.knocks.iter().map(|&(a, b)| a.min(b)).min() {
                clip.room.latest_start = (first - 12).max(0);
                let last = clip.knocks.iter().map(|&(a, b)| a.max(b)).max().unwrap();
                clip.room.earliest_end = (last + 9).min(clip.room.source);
            }
        }
        // Repeats share one piece of the file; the others divide it between them.
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for &index in indices.iter() {
            match groups.last_mut() {
                Some(group)
                    if group
                        .iter()
                        .any(|&other| repeats(&clips[other].room, &clips[index].room)) =>
                {
                    group.push(index)
                }
                _ => groups.push(vec![index]),
            }
        }
        for pair in groups.windows(2) {
            let (left, right) = (&pair[0], &pair[1]);
            let after = left
                .iter()
                .map(|&i| {
                    if clips[i].knocks.is_empty() {
                        anchor(&clips[i]) + 1
                    } else {
                        clips[i].room.earliest_end
                    }
                })
                .max()
                .unwrap();
            let before = right
                .iter()
                .map(|&i| {
                    if clips[i].knocks.is_empty() {
                        anchor(&clips[i])
                    } else {
                        clips[i].room.latest_start
                    }
                })
                .min()
                .unwrap();
            let mut split = (after + before) / 2;
            // Where the two do not touch, neither loses any of its own range.
            let end = left.iter().map(|&i| clips[i].room.end).max().unwrap();
            let start = right.iter().map(|&i| clips[i].room.start).min().unwrap();
            if end <= start {
                split = split.clamp(end, start);
            }
            for &i in left {
                clips[i].room.source = split;
            }
            for &i in right {
                clips[i].room.from = split;
            }
        }
    }
    clips
}

impl BarClip {
    fn fit(&self, cursor: i64, cut: i64, beats: &[i64]) -> Option<(i64, Option<usize>)> {
        let room = &self.room;
        let span = cut - cursor;
        let low = room.from.max(room.earliest_end - span);
        let high = room.latest_start.min(room.source - span);
        if low > high || span < MIN_FRAMES.min(room.end - room.start) || span <= 0 {
            return None;
        }
        if let Some(last) = self.knocks.iter().map(|&(_, actual)| actual).max() {
            for (from_cut, beat) in beats.iter().rev().enumerate() {
                let start = last - (beat - cursor);
                if (low..=high).contains(&start) {
                    return Some((start, Some(from_cut + 1)));
                }
            }
        }
        Some((room.start.clamp(low, high), None))
    }
}

#[derive(Clone, Copy)]
struct BarChoice {
    cut: i64,
    start: i64,
    knock: Option<usize>,
    bars: i64,
    rule: &'static str,
    reason: &'static str,
}

fn bar_choices(grid: &BarGrid, clip: &BarClip, cursor: i64, first_clip: bool) -> Vec<BarChoice> {
    let room = &clip.room;
    let length = room.end - room.start;
    let bar = grid.bar_frames;
    let required = (room.earliest_end - room.latest_start).max(0);
    let bars = ((length + bar / 2) / bar)
        .max(1)
        .max((required + bar - 1) / bar);
    if cursor >= grid.song_end
        || (cursor + length > grid.song_end && cursor + bar / 2 > grid.song_end)
    {
        return Vec::new();
    }
    let first = grid.beats.partition_point(|&beat| beat <= cursor);
    let strong_start = grid.strong.partition_point(|&beat| beat <= cursor);
    let target = cursor + bars * bar;
    let cap = (bars as usize + usize::from(first_clip || bars > 1)) * grid.meter;
    let fit = |cut: i64, rule, reason| {
        let end = grid.beats.partition_point(|&beat| beat < cut);
        let (start, knock) = clip.fit(cursor, cut, &grid.beats[first..end])?;
        let rule = if rule != "strong" {
            rule
        } else {
            match (clip.knocks.is_empty(), knock) {
                (true, _) => "strong-no-knock",
                (_, Some(1)) => "strong-last-beat",
                (_, Some(_)) => "strong-earlier-beat",
                (_, None) => "strong-off-beat-knock",
            }
        };
        Some(BarChoice {
            cut,
            start,
            knock,
            bars,
            rule,
            reason,
        })
    };
    let sort = |choices: &mut Vec<BarChoice>| {
        choices.sort_by_key(|choice| ((choice.cut - target).abs(), choice.cut));
    };
    let mut choices: Vec<_> = grid.strong[strong_start..]
        .iter()
        .copied()
        .take_while(|&cut| cut <= target + bar)
        .filter(|&cut| {
            grid.beats.partition_point(|&beat| beat <= cut) - first <= cap
                && (!first_clip || cut - cursor < (bars + 1) * bar)
        })
        .filter_map(|cut| fit(cut, "strong", ""))
        .collect();
    sort(&mut choices);
    let half = grid.beats.get(first + grid.meter / 2 - 1).copied();
    if let Some(choice) =
        half.and_then(|cut| fit(cut, "half-bar", "source territory or bar-phase transition"))
        && !choices.iter().any(|other| other.cut == choice.cut)
    {
        choices.push(choice);
    }
    let mut nearby: Vec<_> = grid.beats[first..]
        .iter()
        .copied()
        .take(cap)
        .filter(|&cut| {
            (cut - target).abs() <= bar / 2 && !choices.iter().any(|other| other.cut == cut)
        })
        .filter_map(|cut| {
            fit(
                cut,
                "nearest-beat",
                "no strong cut or half-bar at this position",
            )
        })
        .collect();
    sort(&mut nearby);
    choices.extend(nearby);
    if choices.is_empty() {
        let minimum = required.max(MIN_FRAMES.min(length));
        let maximum = (room.source - room.from).min((bars + i64::from(bars > 1)) * bar);
        let source_fit = (minimum <= maximum)
            .then(|| length.clamp(minimum, maximum))
            .and_then(|span| {
                clip.fit(cursor, cursor + span, &[])
                    .map(|(start, _)| (start, span))
            });
        let (start, span) = source_fit.unwrap_or((room.start, length));
        if cursor + span <= grid.song_end {
            choices.push(BarChoice {
                cut: cursor + span,
                start,
                knock: None,
                bars,
                rule: "no-grid-fit",
                reason: if first == grid.beats.len() {
                    "after the last detected beat"
                } else if source_fit.is_none() {
                    "required footage exceeds source territory"
                } else {
                    "no reachable beat with the required footage"
                },
            });
        }
    }
    choices
}

fn bar_cost(grid: &BarGrid, clip: &BarClip, cursor: i64, choice: BarChoice) -> [i64; 5] {
    let deviation = (choice.cut - cursor - choice.bars * grid.bar_frames).abs();
    [
        i64::from(!on_beat(&grid.strong, choice.cut)),
        (deviation - grid.bar_frames / 2).max(0),
        i64::from(!clip.knocks.is_empty() && choice.knock != Some(1)),
        i64::from(!clip.knocks.is_empty() && choice.knock.is_none()),
        deviation,
    ]
}

/// Recover around an off-grid cut without changing the end of the phrase or the downstream plan.
/// Each layer keeps only the cheapest way to reach the same absolute frame.
fn repair_bar_plan(grid: &BarGrid, clips: &[BarClip], plan: &mut [BarChoice]) {
    use std::collections::BTreeMap;

    let mut index = 0;
    while index < plan.len() {
        if on_beat(&grid.strong, plan[index].cut) {
            index += 1;
            continue;
        }
        let begin = index.saturating_sub(1);
        let end = (index + 4).min(plan.len());
        let cursor = begin.checked_sub(1).map_or(0, |i| plan[i].cut);
        let finish = plan[end - 1].cut;
        let mut cost = [0; 5];
        let mut previous = cursor;
        for i in begin..end {
            let step = bar_cost(grid, &clips[i], previous, plan[i]);
            cost = std::array::from_fn(|j| cost[j] + step[j]);
            previous = plan[i].cut;
        }
        let mut layer = BTreeMap::from([(cursor, ([0; 5], Vec::new()))]);
        for (i, clip) in clips.iter().enumerate().take(end).skip(begin) {
            let mut next = BTreeMap::new();
            for (cursor, (cost, path)) in layer {
                for choice in bar_choices(grid, clip, cursor, i == 0) {
                    if choice.cut > finish || (i + 1 == end && choice.cut != finish) {
                        continue;
                    }
                    let step = bar_cost(grid, clip, cursor, choice);
                    let total: [i64; 5] = std::array::from_fn(|j| cost[j] + step[j]);
                    let entry = next
                        .entry(choice.cut)
                        .or_insert_with(|| (total, Vec::new()));
                    if entry.1.is_empty() || total < entry.0 {
                        *entry = (total, path.iter().copied().chain([choice]).collect());
                    }
                }
            }
            layer = next;
        }
        if let Some((better, path)) = layer.remove(&finish)
            && better[0] < cost[0]
        {
            plan[begin..end].copy_from_slice(&path);
            index = end;
            continue;
        }
        index += 1;
    }
}

/// Retimes shot bounds to the song's bar grid without moving the song or the shot order.
pub fn sync_to_bars(project: &mut Project, map: &BeatMap, times: &KnockTimes) -> BarSyncReport {
    let grid = bar_grid(project, map);
    apply_bar_grid(project, &grid, times, &std::collections::HashSet::new())
}

fn apply_bar_grid(
    project: &mut Project,
    grid: &BarGrid,
    times: &KnockTimes,
    locked: &std::collections::HashSet<String>,
) -> BarSyncReport {
    let layout = TimelineLayout::from_project(project);
    let mut report = BarSyncReport {
        frames_before: layout.total_frames,
        ..Default::default()
    };
    let mut cursor = 0;
    if grid.beats.is_empty() {
        report.frames_after = report.frames_before;
        return report;
    }
    let clips = describe_clips(project, &layout, times);
    let mut plan = Vec::new();
    let mut original_cursor = 0;
    for (index, clip) in clips.iter().enumerate() {
        if original_cursor >= grid.song_end {
            break;
        }
        let shot = &project.shots[clip.shot_index];
        if locked.contains(&shot.id) {
            let (start, length) = shot_frame_range(shot.start, shot.end);
            cursor += length;
            original_cursor += length;
            plan.push(BarChoice {
                cut: cursor,
                start,
                knock: None,
                bars: 0,
                rule: "unchanged",
                reason: "later edit",
            });
            continue;
        }
        let Some(choice) = bar_choices(grid, clip, cursor, index == 0).first().copied() else {
            break;
        };
        cursor = choice.cut;
        original_cursor += clip.room.end - clip.room.start;
        plan.push(choice);
    }
    if locked.is_empty() {
        repair_bar_plan(grid, &clips, &mut plan);
    }
    cursor = 0;
    let fitted = plan.len();
    for (index, (clip, choice)) in clips.iter().zip(plan).enumerate() {
        let BarChoice {
            cut,
            start,
            knock,
            bars,
            rule,
            reason,
        } = choice;
        let room = &clip.room;
        let length = room.end - room.start;
        let shot = &project.shots[clip.shot_index];
        let (old_start, old_length) = shot_frame_range(shot.start, shot.end);
        let strong = on_beat(&grid.strong, cut);
        report.cuts += 1;
        report.strong_cuts += usize::from(strong);
        report.short_fallbacks += usize::from(rule == "half-bar");
        report.other_fallbacks += usize::from(matches!(rule, "nearest-beat" | "no-grid-fit"));
        if !clip.knocks.is_empty() {
            report.last_beat_knocks += usize::from(knock == Some(1));
            report.earlier_beat_knocks += usize::from(knock.is_some_and(|n| n > 1));
            report.off_beat_knocks += usize::from(knock.is_none());
        }
        let span = cut - cursor;
        report.plan.push(BarPlacement {
            shot_index: clip.shot_index,
            bars,
            cut,
            strong,
            knock_from_cut: knock,
            knock_frames: clip
                .knocks
                .iter()
                .map(|&(_, actual)| actual)
                .max()
                .map(|actual| (actual, cursor + actual - start)),
            knock_unmoved: !clip.knocks.is_empty()
                && cursor - start == layout.clips[index].start_frame - old_start,
            in_song: true,
            rule,
            reason,
        });
        if (start, span) != (old_start, old_length) {
            let shot = &mut project.shots[clip.shot_index];
            shot.bar_sync_range = Some(BarSyncRange {
                original: (room.start, length),
                synced: (start, span),
            });
            shot.start = start as f64 / f64::from(FPS_NUM);
            shot.end = (start + span) as f64 / f64::from(FPS_NUM);
            report.changed += 1;
        } else if shot
            .bar_sync_range
            .is_some_and(|range| range.synced != (old_start, old_length))
        {
            // The user's own range is what stays: what an earlier Sync did is over.
            project.shots[clip.shot_index].bar_sync_range = None;
        }
        cursor = cut;
    }
    for clip in &clips[fitted..] {
        let shot = &project.shots[clip.shot_index];
        let (start, span) = shot_frame_range(shot.start, shot.end);
        let cut = cursor + span;
        let in_song = cut <= grid.song_end;
        let strong = in_song && on_beat(&grid.strong, cut);
        let knock_frames = clip
            .knocks
            .iter()
            .map(|&(_, actual)| actual)
            .max()
            .map(|actual| (actual, cursor + actual - start));
        report.cuts += usize::from(in_song);
        report.strong_cuts += usize::from(strong);
        report.other_fallbacks += usize::from(in_song);
        report.off_beat_knocks += usize::from(in_song && knock_frames.is_some());
        report.plan.push(BarPlacement {
            shot_index: clip.shot_index,
            bars: 0,
            cut,
            strong,
            knock_from_cut: None,
            knock_frames,
            knock_unmoved: knock_frames.is_some(),
            in_song,
            rule: "unchanged",
            reason: if in_song {
                "kept after the last possible in-song placement"
            } else {
                "cut beyond the kept song"
            },
        });
        cursor = cut;
    }
    report.frames_after = TimelineLayout::from_project(project).total_frames;
    report
}

/// Moves the cuts and knocks of `project` onto `beats` (song seconds). Deterministic, and
/// applying it twice changes nothing the second time.
pub fn sync_to_beats(project: &mut Project, beats: &[f64], times: &KnockTimes) -> SyncReport {
    let original: Vec<(f64, f64)> = project.shots.iter().map(|s| (s.start, s.end)).collect();
    let mut report = sync_once(project, beats, times);
    // A clip that moved can bring a beat within reach of another: settle before returning.
    for _ in 0..3 {
        let next = sync_once(project, beats, times);
        if next.changed == 0 {
            break;
        }
        report = SyncReport {
            on_beat_before: report.on_beat_before,
            knocks_on_before: report.knocks_on_before,
            frames_before: report.frames_before,
            ..next
        };
    }
    report.changed = project
        .shots
        .iter()
        .zip(original)
        .filter(|(shot, was)| (shot.start, shot.end) != *was)
        .count();
    report
}

fn sync_once(project: &mut Project, beats: &[f64], times: &KnockTimes) -> SyncReport {
    let (beats, song_end) = timeline_beats(project, beats);
    let layout = TimelineLayout::from_project(project);
    let mut report = SyncReport {
        frames_before: layout.total_frames,
        ..SyncReport::default()
    };
    report.on_beat_before = count(project, &beats, song_end).1;
    report.knocks_on_before = count_knocks(project, &beats, song_end, times).1;
    let reach = beats
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .nth(beats.len() / 2)
        .unwrap_or(0)
        .max(MIN_REACH);
    let mut cursor = 0;
    // Where this cut was before, to keep the whole montage about as long.
    let mut was = 0;
    for (index, clip) in layout.clips.iter().enumerate() {
        let shot = &project.shots[clip.shot_index];
        let (start, current) = shot_frame_range(shot.start, shot.end);
        let cut = cursor + current;
        was += current;
        let knock = anchor(project, &shot.source, start, start + current, times);
        // Cuts after the song's end stay, unless the clip's knock is still inside the song.
        if beats.is_empty()
            || (cut > song_end && knock.is_none_or(|k| cursor + k - start > song_end))
        {
            cursor = cut;
            continue;
        }
        let Some(duration) = project
            .file(&shot.source)
            .map(|file| file.duration)
            .filter(|d| d.is_finite() && *d > 0.0)
        else {
            report.unfitted += usize::from(!on_beat(&beats, cut));
            cursor = cut;
            continue;
        };
        let end = start + current;
        let source = ((duration * f64::from(FPS_NUM)).floor() as i64).max(end);
        let (from, to) = bounds(
            project,
            &TimelineLayout::from_project(project),
            index,
            source,
        );
        let shot = &project.shots[clip.shot_index];
        let knocks: Vec<i64> = project
            .events
            .iter()
            .filter(|event| event.source == shot.source)
            .filter(|event| (start..=end).contains(&frame(event.start)))
            .map(|event| {
                frame(times.get(&event.id).copied().unwrap_or(event.start)).clamp(start, end)
            })
            .collect();
        let (latest_start, earliest_end) = match (knocks.iter().min(), knocks.iter().max()) {
            (Some(&first), Some(&last)) => (
                first - KNOCK_LEAD.min(first - start),
                last + KNOCK_TAIL.min(end - last),
            ),
            _ => (source, 0),
        };
        let room = Room {
            start,
            end,
            latest_start: latest_start.min(source),
            earliest_end,
            from,
            source: to,
        };
        // Without knocks the latest start only has to leave room for the clip.
        let shortest = if knocks.is_empty() {
            MIN_FRAMES.min(current).max(1)
        } else {
            room.shortest(current)
        };
        let beat_length = |beat: i64| beat - cursor;
        let cut_lengths = || {
            beats
                .iter()
                .map(|&beat| beat_length(beat))
                .filter(|&length| {
                    length >= shortest
                        && length <= room.source - room.from
                        && (length - current).abs() <= reach
                })
        };
        // A knock on a beat: the start follows from the beat, the length from a second beat or,
        // failing that, stays as near as it was.
        let knock_fit = knock.and_then(|knock| {
            let knock = knock.clamp(start, end);
            beats
                .iter()
                .filter_map(|&beat| {
                    let new_start = knock - (beat - cursor);
                    let allowed = new_start >= room.from
                        && new_start <= room.latest_start
                        && (new_start - start).abs() <= reach;
                    if beat < cursor || !allowed {
                        return None;
                    }
                    let low = shortest.max(room.earliest_end - new_start);
                    let high = room.source - new_start;
                    if low > high {
                        return None;
                    }
                    let on_cut = cut_lengths()
                        .filter(|&length| (low..=high).contains(&length))
                        .min_by_key(|&length| ((cursor + length - was).abs(), -length));
                    let length = on_cut.unwrap_or(current.clamp(low, high));
                    // Time gained or lost so far counts in full, moving the start by half.
                    let cost = 2 * (cursor + length - was).abs() + (new_start - start).abs();
                    Some(((on_cut.is_none(), cost, -length), new_start, length))
                })
                .min_by_key(|fit| fit.0)
                .map(|(_, new_start, length)| (new_start, length))
        });
        let fitted = knock_fit.or_else(|| {
            cut_lengths()
                // Nearest to the present length; the longer one of two equally near.
                .min_by_key(|&length| ((length - current).abs(), -length))
                .map(|length| {
                    let (new_start, _) = Room {
                        latest_start: room.latest_start.min(room.source - length),
                        ..room
                    }
                    .fit(length);
                    (new_start, length)
                })
        });
        let Some((new_start, length)) = fitted else {
            report.unfitted += usize::from(!on_beat(&beats, cut));
            cursor = cut;
            continue;
        };
        if (new_start, length) != (start, current) {
            debug_assert!(new_start >= 0 && new_start + length <= source && room.end == end);
            let shot = &mut project.shots[clip.shot_index];
            shot.start = new_start as f64 / f64::from(FPS_NUM);
            shot.end = (new_start + length) as f64 / f64::from(FPS_NUM);
            report.changed += 1;
        }
        cursor += length;
    }
    let (cuts, on) = count(project, &beats, song_end);
    report.cuts = cuts;
    report.on_beat_after = on;
    (report.knocks, report.knocks_on_after) = count_knocks(project, &beats, song_end, times);
    report.frames_after = TimelineLayout::from_project(project).total_frames;
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EventKind, GameId, MediaEvent, MusicRef, Shot, ShotKind};
    use crate::{GameSource, MediaInfo};

    fn project(clips: &[(f64, f64)]) -> Project {
        let mut project = Project::default();
        let info = MediaInfo {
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
            GameId::Apex,
            GameSource::Filename,
        );
        for (i, &(start, end)) in clips.iter().enumerate() {
            project.shots.push(Shot {
                id: format!("s{i}"),
                source: file.clone(),
                start,
                end,
                detected_in: start,
                detected_out: end,
                kind: ShotKind::KnockedDown,
                reason: String::new(),
                score: 1.0,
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
        }
        project.music = Some(MusicRef {
            path: "song.mp3".into(),
            title: "song".into(),
            duration: 120.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        project
    }

    fn knock(project: &mut Project, at: f64) {
        let source = project.files[0].id.clone();
        project.events.push(MediaEvent {
            id: format!("e{at}"),
            source,
            kind: EventKind::KnockedDown,
            start: at,
            end: at + 2.0,
            label: String::new(),
            score: 1.0,
        });
    }

    /// Beats every half second (120 BPM).
    fn half_seconds(until: f64) -> Vec<f64> {
        (0..)
            .map(|i| f64::from(i) * 0.5)
            .take_while(|&t| t <= until)
            .collect()
    }

    fn cuts(project: &Project) -> Vec<i64> {
        TimelineLayout::from_project(project)
            .clips
            .iter()
            .map(|clip| clip.end_frame)
            .collect()
    }

    fn grid_120() -> BeatMap {
        let beats = half_seconds(120.0);
        BeatMap {
            bpm: 120.0,
            clarity: 1.0,
            accents: (0..beats.len()).map(|i| f64::from(i % 4 == 0)).collect(),
            beats,
        }
    }

    #[test]
    fn chosen_phases_are_stable_with_offset_and_later_trims() {
        for beat in 0..4 {
            let mut p = project(&[(10.0, 14.0), (30.0, 34.0)]);
            p.music.as_mut().unwrap().offset = 0.25;
            let map = grid_120();
            let choices = vec![Downbeat { beat, shift: 0.05 }];
            sync_and_store(&mut p, map.clone(), KnockTimes::new(), choices.clone());
            let first = p.clone();
            let grid = synced_grid(&p).unwrap();
            assert!(
                grid.strong
                    .iter()
                    .all(|frame| (frame + 12) % 120 == beat as i64 * 30)
            );
            assert_eq!(p.music.as_ref().unwrap().offset, 0.25);
            assert_eq!(
                sync_and_store(&mut p, map.clone(), KnockTimes::new(), choices).changed,
                0
            );
            assert_eq!(p.beat_grid, first.beat_grid);
            let json = serde_json::to_string(&p).unwrap();
            assert_eq!(
                serde_json::from_str::<Project>(&json).unwrap().beat_grid,
                p.beat_grid
            );
            p.shots[0].start += 0.25;
            let edited = (p.shots[0].start, p.shots[0].end);
            sync_and_store(
                &mut p,
                map,
                KnockTimes::new(),
                vec![Downbeat {
                    beat: (beat + 1) % 4,
                    shift: 0.0,
                }],
            );
            assert_eq!((p.shots[0].start, p.shots[0].end), edited);
        }
    }

    #[test]
    #[ignore = "uses the local OMG/ETA planner fixtures"]
    fn vocals_fixture_downbeats() {
        use std::{fs, path::PathBuf, time::Instant};
        let root = PathBuf::from(std::env::var_os("BORNCUT_VOCALS_FIXTURE").unwrap());
        let original = Project::load(&root.join("montage-full-copy.json")).unwrap();
        assert_eq!(original.shots.len(), 124);
        for song in ["omg", "eta"] {
            let beats: Vec<f64> =
                serde_json::from_slice(&fs::read(root.join(song).join("beats.json")).unwrap())
                    .unwrap();
            let mut gaps: Vec<_> = beats.windows(2).map(|pair| pair[1] - pair[0]).collect();
            gaps.sort_by(f64::total_cmp);
            let map = BeatMap {
                bpm: 60.0 / gaps[gaps.len() / 2],
                beats,
                ..BeatMap::default()
            };
            let mut worst = std::time::Duration::ZERO;
            for beat in 0..8 {
                let mut project = original.clone();
                let offset = project.music.as_ref().unwrap().offset;
                let chosen = vec![Downbeat { beat, shift: 0.0 }];
                let start = Instant::now();
                let report =
                    sync_and_store(&mut project, map.clone(), KnockTimes::new(), chosen.clone());
                worst = worst.max(start.elapsed());
                assert!(report.cuts > 0);
                assert_eq!(project.music.as_ref().unwrap().offset, offset);
                assert_eq!(
                    sync_and_store(&mut project, map.clone(), KnockTimes::new(), chosen).changed,
                    0
                );
            }
            eprintln!(
                "{song}: 124 shots, eight phases, worst planner {:.3} ms",
                worst.as_secs_f64() * 1000.0
            );
        }
    }

    fn frames(p: &Project, index: usize) -> (i64, i64) {
        let (start, span) = shot_frame_range(p.shots[index].start, p.shots[index].end);
        (start, start + span)
    }

    #[test]
    fn a_knock_the_user_trimmed_away_stays_away() {
        let mut p = project(&[(10.0, 14.0), (30.0, 32.0)]);
        knock(&mut p, 10.5);
        p.shots[0].timing = Some(crate::padding::ShotTiming {
            first: 10.5,
            last: 10.5,
            base_start: 10.0,
            base_end: 14.0,
        });
        sync_to_bars(&mut p, &grid_120(), &KnockTimes::default());
        p.shots[0].start = 11.0;
        p.shots[0].end = 13.0;
        sync_to_bars(&mut p, &grid_120(), &KnockTimes::default());
        assert_eq!(frames(&p, 0), (660, 780));
    }

    #[test]
    fn a_length_the_user_chose_is_not_cut_back_by_a_neighbour() {
        // The neighbour's knock is far into it: half way between the two is inside the first.
        let mut p = project(&[(10.0, 20.0), (20.5, 22.5)]);
        knock(&mut p, 20.75);
        sync_to_bars(&mut p, &grid_120(), &KnockTimes::default());
        let (start, end) = frames(&p, 0);
        assert_eq!(end - start, 600);
        // And it still ends on a strong beat.
        assert_eq!(cuts(&p)[0] % 120, 0, "{:?}", cuts(&p));
    }

    #[test]
    fn a_duplicated_clip_keeps_repeating_the_same_footage() {
        for knocked in [false, true] {
            let mut p = project(&[(10.0, 12.0), (30.0, 32.0)]);
            if knocked {
                knock(&mut p, 11.4);
            }
            crate::timeline_edit::duplicate_included_shot(&mut p, "s0").unwrap();
            sync_to_bars(&mut p, &grid_120(), &KnockTimes::default());
            for index in [0, 1] {
                let (start, end) = frames(&p, index);
                assert!(start < 720 && end > 600, "{knocked} {index} {start} {end}");
                if knocked {
                    assert!(start <= 672 && end >= 693, "{index} {start} {end}");
                }
            }
        }
    }

    #[test]
    fn a_split_forgets_what_sync_had_done() {
        let mut p = project(&[(10.0, 13.1), (30.0, 32.0)]);
        sync_to_bars(&mut p, &grid_120(), &KnockTimes::default());
        assert!(p.shots[0].bar_sync_range.is_some());
        let id = p.shots[0].id.clone();
        crate::timeline_edit::split_shot(&mut p, &id, 60).unwrap();
        assert!(p.shots.iter().take(2).all(|s| s.bar_sync_range.is_none()));
    }

    #[test]
    fn markers_alone_make_a_grid() {
        let mut p = project(&[(10.0, 11.7), (30.0, 32.0)]);
        p.music.as_mut().unwrap().beat_markers = half_seconds(60.0);
        let map = BeatMap::default();
        sync_to_bars(&mut p, &map, &KnockTimes::default());
        assert!(cuts(&p).iter().all(|cut| cut % 30 == 0), "{:?}", cuts(&p));
        assert_eq!(
            sync_to_bars(&mut p, &map, &KnockTimes::default()).changed,
            0
        );
    }

    #[test]
    fn bar_sync_does_not_extend_a_short_clip_to_reach_a_distant_knock_beat() {
        let mut p = project(&[(0.0, 1.6), (10.0, 11.6), (20.0, 21.6)]);
        for at in [0.25, 10.9, 20.9] {
            knock(&mut p, at);
        }
        let beats = half_seconds(120.0);
        let map = BeatMap {
            bpm: 120.0,
            clarity: 1.0,
            accents: (0..beats.len()).map(|i| f64::from(i % 4 == 0)).collect(),
            beats,
        };
        sync_to_bars(&mut p, &map, &KnockTimes::default());
        assert_eq!(cuts(&p), [120, 240, 360]);
        let mut reloaded: Project =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(
            sync_to_bars(&mut reloaded, &map, &KnockTimes::default()).changed,
            0
        );
    }

    #[test]
    fn bar_phase_holds_through_weak_and_isolated_evidence() {
        let accents: Vec<_> = (0..112)
            .map(|i| {
                let phase = match i / 16 {
                    0 => 1,
                    1 | 3 | 4 => 3,
                    _ => 4,
                };
                f64::from(i % 4 == phase)
            })
            .collect();
        let phases = bar_phases(&accents, 4);
        assert_eq!(
            phases.iter().map(|p| p.phase).collect::<Vec<_>>(),
            [1, 1, 1, 1, 3, 3, 3]
        );
        assert_eq!(bar_meter(0.22, 1.7), 8);
        assert_eq!(bar_meter(0.88, 1.7), 2);
    }

    #[test]
    fn generated_bar_plans_preserve_knocks_territories_and_the_saved_plan() {
        let mut state = 2027_u32;
        for trial in 0..96 {
            let ranges: Vec<_> = (0..12)
                .map(|i| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let start = 1.0 + i as f64 * 4.5;
                    (start, start + 1.5 + f64::from(state % 29) / 60.0)
                })
                .collect();
            let mut p = project(&ranges);
            let offset = f64::from(trial % 27) / 60.0;
            p.music.as_mut().unwrap().offset = offset;
            for &(start, end) in &ranges {
                knock(&mut p, end - 0.47 + (start as i64 % 5) as f64 / 60.0);
            }
            let beats = half_seconds(120.0);
            let map = BeatMap {
                bpm: 120.0,
                clarity: 1.0,
                accents: (0..beats.len()).map(|i| f64::from(i % 4 == 0)).collect(),
                beats,
            };
            let report = sync_to_bars(&mut p, &map, &KnockTimes::default());
            assert_eq!(report.strong_cuts, ranges.len());
            assert!((report.frames_after - 12 * 120).abs() <= 120);
            assert_eq!(p.music.as_ref().unwrap().offset, offset);
            for (index, (shot, event)) in p.shots.iter().zip(&p.events).enumerate() {
                let (start, span) = shot_frame_range(shot.start, shot.end);
                assert!(start <= frame(event.start) - 12);
                assert!(start + span >= frame(event.start) + 9);
                assert!(span <= 120 + if index == 0 { 119 } else { 0 });
                if index > 0 {
                    assert!(shot.start >= p.shots[index - 1].end);
                }
            }
            let mut reloaded: Project =
                serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
            assert_eq!(
                sync_to_bars(&mut reloaded, &map, &KnockTimes::default()).changed,
                0
            );
            assert_eq!(cuts(&p), cuts(&reloaded));
            assert!(p.shots.iter().zip(&reloaded.shots).all(|(a, b)| {
                shot_frame_range(a.start, a.end) == shot_frame_range(b.start, b.end)
            }));
        }
    }

    #[test]
    fn every_cut_lands_on_a_beat_with_the_smallest_change() {
        let mut p = project(&[(10.0, 11.6), (20.0, 20.9), (30.0, 32.0)]);
        let report = sync_to_beats(&mut p, &half_seconds(60.0), &KnockTimes::default());
        assert_eq!(cuts(&p), [90, 150, 270]);
        assert_eq!(
            (report.cuts, report.on_beat_after, report.unfitted),
            (3, 3, 0)
        );
        // Ends moved, chosen starts stayed.
        let starts: Vec<f64> = p.shots.iter().map(|s| s.start).collect();
        assert_eq!(starts, [10.0, 20.0, 30.0]);
        let again = sync_to_beats(&mut p, &half_seconds(60.0), &KnockTimes::default());
        assert_eq!((again.changed, again.on_beat_before), (0, 3));
    }

    #[test]
    fn the_knock_stays_inside_with_room_before_and_after() {
        // The knock goes on the beat at 1.5 s and the clip still ends on the next one.
        let mut p = project(&[(10.0, 11.6)]);
        knock(&mut p, 11.55);
        sync_to_beats(&mut p, &[1.5, 2.0], &KnockTimes::default());
        let shot = &p.shots[0];
        assert!(shot.end >= 11.55 + 3.0 / 60.0 - 1e-9 && shot.start <= 11.55 - 0.3);
        assert_eq!(cuts(&p), [120]);
        assert!((shot.start - 10.05).abs() < 1e-9 && (shot.end - 12.05).abs() < 1e-9);
    }

    #[test]
    fn knock_and_cut_both_land_on_beats() {
        // A knock 1.3 s into a 2 s clip: the start moves 0.2 s earlier, the cut to a beat.
        let mut p = project(&[(10.0, 12.0)]);
        knock(&mut p, 11.3);
        let report = sync_to_beats(&mut p, &half_seconds(60.0), &KnockTimes::default());
        let shot = &p.shots[0];
        assert!((11.3 - shot.start - 1.5).abs() < 1e-9, "{}", shot.start);
        assert_eq!(cuts(&p), [120]);
        assert_eq!(
            (
                report.knocks,
                report.knocks_on_before,
                report.knocks_on_after
            ),
            (1, 0, 1)
        );
        let again = sync_to_beats(&mut p, &half_seconds(60.0), &KnockTimes::default());
        assert_eq!(again.changed, 0);
    }

    #[test]
    fn the_knock_wins_over_the_cut() {
        // Only one beat: the knock takes it and the cut is left between beats.
        let mut p = project(&[(10.0, 12.0)]);
        knock(&mut p, 11.3);
        let report = sync_to_beats(&mut p, &[1.5], &KnockTimes::default());
        assert!((11.3 - p.shots[0].start - 1.5).abs() < 1e-9);
        assert_eq!(cuts(&p), [120]);
        assert_eq!((report.knocks_on_after, report.on_beat_after), (1, 0));
    }

    #[test]
    fn the_last_knock_is_the_anchor_and_refined_times_are_used() {
        let mut p = project(&[(10.0, 13.0)]);
        knock(&mut p, 11.0);
        knock(&mut p, 12.2);
        let refined = KnockTimes::from([("e12.2".to_string(), 12.1)]);
        sync_to_beats(&mut p, &half_seconds(60.0), &refined);
        let shot = &p.shots[0];
        let lead = 12.1 - shot.start;
        assert!((lead * 2.0 - (lead * 2.0).round()).abs() < 1e-9, "{lead}");
        assert!(shot.start <= 11.0 - 0.3 + 1e-9);
    }

    #[test]
    fn neighbours_from_one_file_never_share_footage() {
        let mut p = project(&[(10.0, 12.0), (12.0, 14.0)]);
        knock(&mut p, 11.3);
        knock(&mut p, 13.1);
        sync_to_beats(&mut p, &half_seconds(60.0), &KnockTimes::default());
        assert!(
            p.shots[1].start >= p.shots[0].end - 1e-9,
            "{:?}",
            (p.shots[0].end, p.shots[1].start)
        );
    }

    #[test]
    fn a_clip_extends_backwards_at_the_end_of_its_source() {
        let mut p = project(&[(58.8, 60.0)]);
        sync_to_beats(&mut p, &[1.5], &KnockTimes::default());
        assert!((p.shots[0].start - 58.5).abs() < 1e-9 && (p.shots[0].end - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_clip_that_cannot_reach_a_beat_stays_and_later_cuts_still_land() {
        // The whole 0.4 s source region is the clip; no beat is reachable for the first cut.
        let mut p = project(&[(0.0, 0.4), (10.0, 11.0)]);
        p.files[0].duration = 60.0;
        let report = sync_to_beats(&mut p, &[2.0, 2.5], &KnockTimes::default());
        assert_eq!(p.shots[0].end, 0.4);
        assert_eq!(report.unfitted, 1);
        assert_eq!(cuts(&p), [24, 120]);
    }

    #[test]
    fn offset_song_end_and_markers_are_respected() {
        let mut p = project(&[(10.0, 11.1), (20.0, 21.0), (30.0, 31.0)]);
        {
            let music = p.music.as_mut().unwrap();
            music.offset = 0.25;
            music.duration = 2.6;
        }
        let report = sync_to_beats(&mut p, &half_seconds(2.6), &KnockTimes::default());
        // Beats at 15, 45, 75, 105, 135 frames; the song ends at frame 141.
        assert_eq!(cuts(&p), [75, 135, 195]);
        assert_eq!(report.cuts, 2);
        assert_eq!(p.shots[2].end, 31.0);
        let merged = merge_beats(&half_seconds(3.0), &[1.1]);
        assert!(merged.contains(&1.1) && !merged.contains(&1.0) && merged.contains(&1.5));
    }

    #[test]
    fn no_beats_change_nothing() {
        let mut p = project(&[(10.0, 11.1)]);
        let before = p.clone();
        let report = sync_to_beats(&mut p, &[], &KnockTimes::default());
        assert_eq!(p, before);
        assert_eq!(report.changed, 0);
    }
}
