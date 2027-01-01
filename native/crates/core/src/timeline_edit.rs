//! Pure timeline editing model shared by the GUI timeline: frame-exact clip layout, viewport
//! mapping, hit testing, and non-destructive edit operations on the [`Project`].
//!
//! Everything here is UI-independent. Edit functions mutate the project directly and return
//! whether anything changed; undo/redo snapshots are the caller's responsibility.

use crate::model::{MIN_SHOT_SECONDS, MusicRef, Project, Shot, clamp_range};
use crate::render::shot_frame_range;
use crate::{FPS_NUM, seconds_to_frames};

/// Duration of one output frame in seconds (1/60 s).
pub const FRAME_SECONDS: f64 = 1.0 / FPS_NUM as f64;
/// Shortest clip the timeline editor allows, in frames (`MIN_SHOT_SECONDS` at 60 fps = 0.10 s).
pub const MIN_SHOT_FRAMES: i64 = 6;
/// Smallest zoom accepted by [`TimelineView`] so pixel/time mapping stays invertible.
pub const MIN_PX_PER_SEC: f64 = 1e-6;
/// Zoom used by [`TimelineView`] when an invalid zoom is supplied.
const DEFAULT_PX_PER_SEC: f64 = 1.0;
/// Two song beat markers closer than this (in song source seconds) are duplicates.
const SONG_MARKER_TOLERANCE: f64 = 1.0 / 240.0;
/// Slack for comparisons at exactly one tolerance (neighbor-clamped markers survive
/// normalization despite floating-point rounding).
const SONG_MARKER_EPSILON: f64 = 1e-12;

/// Snaps `t` (seconds) to the nearest 1/60 s frame boundary; non-finite input becomes 0.
pub fn snap_seconds(t: f64) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    let frames = (t * f64::from(FPS_NUM)).round();
    let snapped = frames / f64::from(FPS_NUM);
    if snapped == 0.0 { 0.0 } else { snapped }
}

/// One included shot placed on the output timeline, in 60 fps frames.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineClip {
    pub shot_id: String,
    /// Index of the shot in `project.shots`.
    pub shot_index: usize,
    /// First timeline frame of the clip (inclusive).
    pub start_frame: i64,
    /// Clip length in frames, at least 1.
    pub frames: i64,
    /// One past the last timeline frame of the clip (`start_frame + frames`).
    pub end_frame: i64,
    /// First source frame (the same `shot_frame_range` mapping the renderer and XML export use).
    pub source_in_frame: i64,
    /// One past the last source frame (`source_in_frame + frames`).
    pub source_out_frame: i64,
}

impl TimelineClip {
    pub fn start_time(&self) -> f64 {
        TimelineLayout::frame_to_time(self.start_frame)
    }

    pub fn end_time(&self) -> f64 {
        TimelineLayout::frame_to_time(self.end_frame)
    }

    pub fn duration_time(&self) -> f64 {
        self.frames as f64 / f64::from(FPS_NUM)
    }

    /// Source time (seconds) at `frame_in_clip` frames from the clip's start. The offset is
    /// clamped to `0..=frames`.
    pub fn source_time_at(&self, frame_in_clip: i64) -> f64 {
        let offset = frame_in_clip.clamp(0, self.frames);
        TimelineLayout::frame_to_time(self.source_in_frame + offset)
    }
}

/// Frame-exact layout of the project's included shots, packed back to back in project order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimelineLayout {
    pub clips: Vec<TimelineClip>,
    pub total_frames: i64,
}

impl TimelineLayout {
    /// Builds the layout from the project's included shots (the same selection as
    /// [`Project::included_shots`]) using [`shot_frame_range`] frame counts, so it matches the
    /// renderer and the NLE timeline frame for frame.
    pub fn from_project(project: &Project) -> Self {
        let mut clips = Vec::new();
        let mut cursor = 0i64;
        for (shot_index, shot) in project.shots.iter().enumerate() {
            if !project.shot_included(shot) {
                continue;
            }
            let (source_in_frame, frames) = shot_frame_range(shot.start, shot.end);
            let frames = frames.max(1);
            let start_frame = cursor;
            let end_frame = start_frame + frames;
            clips.push(TimelineClip {
                shot_id: shot.id.clone(),
                shot_index,
                start_frame,
                frames,
                end_frame,
                source_in_frame,
                source_out_frame: source_in_frame + frames,
            });
            cursor = end_frame;
        }
        Self {
            clips,
            total_frames: cursor,
        }
    }

    /// Alias for [`TimelineLayout::from_project`].
    pub fn new(project: &Project) -> Self {
        Self::from_project(project)
    }

    /// Total timeline length in seconds.
    pub fn duration(&self) -> f64 {
        Self::frame_to_time(self.total_frames)
    }

    /// Shared 60 fps time-to-frame mapping (same as the renderer and XML export).
    pub fn time_to_frame(time: f64) -> i64 {
        seconds_to_frames(time)
    }

    /// Shared frame-to-time mapping: `frame / 60`.
    pub fn frame_to_time(frame: i64) -> f64 {
        frame as f64 / f64::from(FPS_NUM)
    }

    /// Clip containing timeline `frame` and the frame offset inside that clip. Clips are
    /// half-open `[start_frame, end_frame)`, so the exact total is outside every clip.
    pub fn clip_at_timeline_frame(&self, frame: i64) -> Option<(usize, i64)> {
        self.clips.iter().enumerate().find_map(|(index, clip)| {
            (frame >= clip.start_frame && frame < clip.end_frame)
                .then_some((index, frame - clip.start_frame))
        })
    }

    /// Clip at `time` seconds (converted through [`Self::time_to_frame`]). Negative or
    /// non-finite times are outside the timeline.
    pub fn clip_at_time(&self, time: f64) -> Option<(usize, i64)> {
        if !time.is_finite() || time < 0.0 {
            return None;
        }
        self.clip_at_timeline_frame(Self::time_to_frame(time))
    }
}

/// Horizontal viewport over the timeline: which time sits at the left edge, zoom, pixel width
/// and the total timeline duration (used for clamping).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineView {
    pub view_start: f64,
    pub px_per_sec: f64,
    pub width: f64,
    pub total_duration: f64,
}

impl TimelineView {
    /// Builds a clamped view: finite non-negative width and total duration, a positive finite
    /// zoom, and `view_start` inside the scrollable range.
    pub fn new(view_start: f64, px_per_sec: f64, width: f64, total_duration: f64) -> Self {
        let total_duration = if total_duration.is_finite() {
            total_duration.max(0.0)
        } else {
            0.0
        };
        let width = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let px_per_sec = if px_per_sec.is_finite() && px_per_sec > 0.0 {
            px_per_sec.max(MIN_PX_PER_SEC)
        } else {
            DEFAULT_PX_PER_SEC
        };
        let mut view = Self {
            view_start: 0.0,
            px_per_sec,
            width,
            total_duration,
        };
        view.view_start = view.clamp_view_start(view_start);
        view
    }

    /// Fits the whole timeline into `width` with `pad` pixels on each side.
    pub fn fit(total_duration: f64, width: f64, pad: f64) -> Self {
        let total_duration = if total_duration.is_finite() {
            total_duration.max(0.0)
        } else {
            0.0
        };
        let width = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let pad = if pad.is_finite() {
            pad.clamp(0.0, width / 2.0)
        } else {
            0.0
        };
        let usable = (width - 2.0 * pad).max(0.0);
        let px_per_sec = if total_duration > 0.0 && usable > 0.0 {
            usable / total_duration
        } else {
            DEFAULT_PX_PER_SEC
        };
        Self::new(0.0, px_per_sec, width, total_duration)
    }

    /// Seconds visible across the viewport at the current zoom.
    pub fn visible_span(&self) -> f64 {
        self.width / self.px_per_sec
    }

    /// Time at the left edge of the viewport.
    pub fn visible_start(&self) -> f64 {
        self.view_start
    }

    /// Time at the right edge of the viewport, clamped to the timeline end.
    pub fn visible_end(&self) -> f64 {
        (self.view_start + self.visible_span()).min(self.total_duration)
    }

    /// Largest allowed `view_start`: the timeline end minus one viewport span, never negative.
    pub fn max_view_start(&self) -> f64 {
        (self.total_duration - self.visible_span()).max(0.0)
    }

    /// Clamps `view_start` into `0..=max_view_start`; NaN becomes 0.
    pub fn clamp_view_start(&self, view_start: f64) -> f64 {
        if view_start.is_nan() {
            return 0.0;
        }
        view_start.clamp(0.0, self.max_view_start())
    }

    /// Pixel x for a timeline time in seconds.
    pub fn x(&self, time: f64) -> f64 {
        (time - self.view_start) * self.px_per_sec
    }

    /// Timeline time in seconds for a pixel x.
    pub fn time(&self, x: f64) -> f64 {
        self.view_start + x / self.px_per_sec
    }

    /// Zooms to `new_px_per_sec`, keeping `anchor_time` under pixel `anchor_x` (unless the
    /// resulting view would scroll past either timeline edge, in which case `view_start` is
    /// clamped). Invalid zoom or anchor inputs leave the view unchanged.
    pub fn zoom_around(&mut self, anchor_time: f64, anchor_x: f64, new_px_per_sec: f64) {
        if !anchor_time.is_finite() || !anchor_x.is_finite() {
            return;
        }
        if !new_px_per_sec.is_finite() || new_px_per_sec <= 0.0 {
            return;
        }
        self.px_per_sec = new_px_per_sec.max(MIN_PX_PER_SEC);
        let wanted = anchor_time - anchor_x / self.px_per_sec;
        self.view_start = self.clamp_view_start(wanted);
    }
}

/// What lies under a pointer in the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineHit {
    Ruler,
    TrimStart { clip_index: usize },
    TrimEnd { clip_index: usize },
    /// The centre of the cut after `clip_index`: moves it between the two clips.
    Roll { clip_index: usize },
    Clip { clip_index: usize },
    Song,
    Empty,
}

/// Vertical band layout and trim-handle width supplied by the GUI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineGeometry {
    /// Height of the time ruler at the top (y in `0..ruler_h`).
    pub ruler_h: f64,
    /// Top of the video/clip band.
    pub video_top: f64,
    pub video_h: f64,
    /// Top of the song band.
    pub song_top: f64,
    pub song_h: f64,
    /// Index of the selected clip, whose handles reach outwards when it is narrow.
    pub selected: Option<usize>,
}

/// Reach of a trim zone from its cut into a clip: 10 px of trim plus half of the roll zone.
pub const TRIM_REACH_PX: f64 = 14.0;
/// Half width of the roll zone centred on a cut.
pub const ROLL_HALF_PX: f64 = 4.0;

/// Which edit a zone, a drag or a nudge performs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// The end of a clip; later clips ripple.
    End,
    /// The start of a clip; later clips ripple.
    Start,
    /// The cut between a clip and the next one; the total length stays.
    Roll,
}

/// An edit point: the clip (a roll: the one left of the cut) and what moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditPoint {
    pub clip: usize,
    pub kind: EditKind,
}

/// A grabbable span of the video track, in track pixels. For a roll, `clip_index` is the clip
/// left of the cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditZone {
    pub left: f64,
    pub right: f64,
    pub clip_index: usize,
    pub kind: EditKind,
}

/// The one place that decides what a horizontal position in the video track grabs: the cursor,
/// the highlight and the drag all come from it. Zones never overlap. Each takes at most a third
/// of a clip, so its middle can always be selected and dragged; a narrow selected clip instead
/// reaches [`TRIM_REACH_PX`] outwards over its neighbours.
pub fn edit_zones(
    layout: &TimelineLayout,
    view: &TimelineView,
    selected: Option<usize>,
) -> Vec<EditZone> {
    let clips = &layout.clips;
    let reach = |index: usize| {
        let clip = &clips[index];
        let width = view.x(clip.end_time()) - view.x(clip.start_time());
        (width / 3.0).clamp(0.0, TRIM_REACH_PX)
    };
    let zone = |left: f64, right: f64, clip_index: usize, kind: EditKind| EditZone {
        left,
        right,
        clip_index,
        kind,
    };
    // `mine` are the outward handles of a narrow selected clip; they win over the others.
    let mut mine: Vec<EditZone> = Vec::new();
    let mut zones: Vec<EditZone> = Vec::new();
    for cut in 0..=clips.len() {
        let before = cut.checked_sub(1);
        let after = (cut < clips.len()).then_some(cut);
        let Some(x) = before
            .map(|index| view.x(clips[index].end_time()))
            .or_else(|| after.map(|index| view.x(clips[index].start_time())))
        else {
            continue;
        };
        if x < -2.0 * TRIM_REACH_PX || x > view.width + 2.0 * TRIM_REACH_PX {
            continue;
        }
        let narrow = |index: Option<usize>| {
            index.filter(|index| Some(*index) == selected && reach(*index) < TRIM_REACH_PX)
        };
        if let Some(index) = narrow(after) {
            mine.push(zone(x - TRIM_REACH_PX, x + reach(index), index, EditKind::Start));
        } else if let Some(index) = narrow(before) {
            mine.push(zone(x - reach(index), x + TRIM_REACH_PX, index, EditKind::End));
        } else {
            match (before, after) {
                (Some(left), Some(right)) => {
                    let (a, b) = (reach(left), reach(right));
                    let half = ROLL_HALF_PX.min(0.4 * a.min(b));
                    zones.push(zone(x - a, x - half, left, EditKind::End));
                    zones.push(zone(x - half, x + half, left, EditKind::Roll));
                    zones.push(zone(x + half, x + b, right, EditKind::Start));
                }
                (None, Some(right)) => {
                    zones.push(zone(x, x + reach(right), right, EditKind::Start));
                }
                // Nothing to protect past the last clip.
                (Some(left), None) => zones.push(zone(
                    x - reach(left),
                    x + TRIM_REACH_PX - ROLL_HALF_PX,
                    left,
                    EditKind::End,
                )),
                (None, None) => {}
            }
        }
    }
    for own in &mine {
        for other in &mut zones {
            if other.left < own.left {
                other.right = other.right.min(own.left);
            } else {
                other.left = other.left.max(own.right);
            }
        }
    }
    zones.extend(mine);
    zones.retain(|zone| zone.right > zone.left);
    zones.sort_by(|a, b| a.left.total_cmp(&b.left));
    zones
}
/// Hit-tests a pointer at pixel `(x, y)` against the ruler, video clips and song bands.
///
/// Ruler and song bands win by region. In the video band [`edit_zones`] takes priority over clip
/// bodies. Points outside the viewport or past the last zone return [`TimelineHit::Empty`].
pub fn hit_test(
    layout: &TimelineLayout,
    view: &TimelineView,
    geom: &TimelineGeometry,
    x: f64,
    y: f64,
) -> TimelineHit {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || x >= view.width || y < 0.0 {
        return TimelineHit::Empty;
    }
    if y < geom.ruler_h {
        return TimelineHit::Ruler;
    }
    if y >= geom.song_top && y < geom.song_top + geom.song_h {
        return TimelineHit::Song;
    }
    if y < geom.video_top || y >= geom.video_top + geom.video_h {
        return TimelineHit::Empty;
    }
    let zones = edit_zones(layout, view, geom.selected);
    if let Some(zone) = zones.iter().find(|zone| x >= zone.left && x < zone.right) {
        let clip_index = zone.clip_index;
        return match zone.kind {
            EditKind::End => TimelineHit::TrimEnd { clip_index },
            EditKind::Start => TimelineHit::TrimStart { clip_index },
            EditKind::Roll => TimelineHit::Roll { clip_index },
        };
    }
    for (index, clip) in layout.clips.iter().enumerate() {
        let x_start = view.x(clip.start_time());
        let x_end = view.x(clip.end_time());
        if x >= x_start && x < x_end {
            return TimelineHit::Clip { clip_index: index };
        }
    }
    TimelineHit::Empty
}

/// Which edge of a shot [`trim_shot`] changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimEdge {
    Start,
    End,
}

/// Trims one edge of `shot_id` to `target_source_time` (snapped to the nearest 1/60 s).
///
/// Only the chosen edge moves. The start keeps the shot's end and the end keeps the start;
/// the result stays inside `0..=source duration` and keeps at least `MIN_SHOT_SECONDS`
/// (`clamp_range` semantics). `detected_in`/`detected_out` are never touched, so a later reset
/// can restore the detector range. Later included clips ripple automatically because
/// [`TimelineLayout`] packs them in project order. Returns `false` when nothing changed, the
/// target is non-finite, or the shot/source is unknown.
pub fn trim_shot(
    project: &mut Project,
    shot_id: &str,
    edge: TrimEdge,
    target_source_time: f64,
) -> bool {
    if !target_source_time.is_finite() {
        return false;
    }
    let Some(index) = project.shots.iter().position(|shot| shot.id == shot_id) else {
        return false;
    };
    let Some(source_duration) = project
        .file(&project.shots[index].source)
        .map(|file| file.duration)
        .filter(|duration| duration.is_finite() && *duration > 0.0)
    else {
        return false;
    };
    let shot = &mut project.shots[index];
    let target = snap_seconds(target_source_time);
    let min_span = MIN_SHOT_SECONDS.min(source_duration);
    match edge {
        TrimEdge::Start => {
            // `clamp_range` clamps the start against the source; additionally keep it at least
            // `min_span` before the existing end (otherwise clamp_range would move the end,
            // which must stay untouched here).
            let (start, _) = clamp_range(target, shot.end, source_duration);
            let start = start.min((shot.end - min_span).max(0.0));
            if start == shot.start {
                return false;
            }
            shot.start = start;
        }
        TrimEdge::End => {
            let (_, end) = clamp_range(shot.start, target, source_duration);
            if end == shot.end {
                return false;
            }
            shot.end = end;
        }
    }
    true
}

/// The included shot after `shot_id` on the timeline.
pub fn next_included(project: &Project, shot_id: &str) -> Option<String> {
    let layout = TimelineLayout::from_project(project);
    let mut clips = layout.clips.iter().skip_while(|clip| clip.shot_id != shot_id);
    clips.next()?;
    clips.next().map(|clip| clip.shot_id.clone())
}

/// How far an edit can move, in output frames, as `(lowest, highest)`. Positive is rightwards:
/// the end grows, or the start (or the rolled cut) moves later in its source.
pub fn edit_limits(project: &Project, shot_id: &str, kind: EditKind) -> Option<(i64, i64)> {
    let frames = |seconds: f64| (seconds * 60.0).round() as i64;
    let bounds = |id: &str| {
        let shot = project.shot(id)?;
        let duration = project.file(&shot.source)?.duration;
        let length = frames(shot.end) - frames(shot.start);
        let spare = (length - MIN_SHOT_FRAMES).max(0);
        let tail = (((duration * 60.0) + 1e-6).floor() as i64 - frames(shot.end)).max(0);
        Some((frames(shot.start).max(0), spare, tail))
    };
    let (head, spare, tail) = bounds(shot_id)?;
    Some(match kind {
        EditKind::End => (-spare, tail),
        EditKind::Start => (-head, spare),
        EditKind::Roll => {
            let (next_head, next_spare, _) = bounds(&next_included(project, shot_id)?)?;
            (-spare.min(next_head), tail.min(next_spare))
        }
    })
}

/// Moves an edit by whole output frames, as far as [`edit_limits`] allows, and returns the
/// frames applied. A roll keeps the total length exactly.
pub fn apply_edit(project: &mut Project, shot_id: &str, kind: EditKind, frames: i64) -> i64 {
    let Some((low, high)) = edit_limits(project, shot_id, kind) else {
        return 0;
    };
    let frames = frames.clamp(low.min(0), high.max(0));
    if frames == 0 {
        return 0;
    }
    let right = (kind == EditKind::Roll).then(|| next_included(project, shot_id)).flatten();
    let delta = frames as f64 / 60.0;
    let mut shift = |id: &str, start: bool| {
        if let Some(shot) = project.shots.iter_mut().find(|shot| shot.id == id) {
            let edge = if start { &mut shot.start } else { &mut shot.end };
            *edge = snap_seconds(*edge + delta).max(0.0);
        }
    };
    match kind {
        EditKind::End => shift(shot_id, false),
        EditKind::Start => shift(shot_id, true),
        EditKind::Roll => {
            shift(shot_id, false);
            if let Some(right) = right {
                shift(&right, true);
            }
        }
    }
    frames
}
/// Splits the included clip of `shot_id` at output-timeline frame `timeline_frame`.
///
/// The left half keeps the shot id and moves its end to the split source time
/// (`(source_in_frame + offset) / 60`); a new shot id (from `Project::alloc_id("s")`) is
/// inserted immediately after it for the right half, which keeps the original end. Both halves
/// must be at least [`MIN_SHOT_FRAMES`] frames long; because source ranges need not sit on the
/// 60 fps grid, each half must also keep at least `MIN_SHOT_SECONDS` of actual source time so it
/// stays included. A playhead on a clip boundary, a disabled/unknown/too-short shot, or a clip
/// too short to split returns `None`.
///
/// Detected ranges are intersected with each half; when an intersection is shorter than
/// `MIN_SHOT_SECONDS`, that half uses its own `[start, end]` as its detected range. Source,
/// kind, reason, score, enabled, detected_enabled and manual are copied to the right half.
/// Both halves get `profile = None` (like other user edits) so re-analysis under a newer
/// detector tag keeps the split instead of replacing it.
pub fn split_shot(project: &mut Project, shot_id: &str, timeline_frame: i64) -> Option<String> {
    let layout = TimelineLayout::from_project(project);
    let clip = layout.clips.iter().find(|clip| clip.shot_id == shot_id)?;
    let offset = timeline_frame - clip.start_frame;
    if offset < MIN_SHOT_FRAMES || clip.frames - offset < MIN_SHOT_FRAMES {
        return None;
    }
    let index = clip.shot_index;
    if project
        .shots
        .get(index)
        .is_none_or(|shot| shot.id != shot_id)
    {
        return None;
    }
    let original = project.shots[index].clone();
    let split_time = clip.source_time_at(offset);
    let minimum = MIN_SHOT_SECONDS - 1e-9;
    if split_time - original.start < minimum || original.end - split_time < minimum {
        return None;
    }
    let detected_range = |start: f64, end: f64| -> (f64, f64) {
        let low = start.max(original.detected_in);
        let high = end.min(original.detected_out);
        if high - low + 1e-9 < MIN_SHOT_SECONDS {
            (start, end)
        } else {
            (low, high)
        }
    };
    let (left_in, left_out) = detected_range(original.start, split_time);
    let (right_in, right_out) = detected_range(split_time, original.end);
    let right_id = project.alloc_id("s");
    let left = &mut project.shots[index];
    left.end = split_time;
    left.bar_sync_range = None;
    left.detected_in = left_in;
    left.detected_out = left_out;
    left.profile = None;
    let right = Shot {
        id: right_id.clone(),
        source: original.source,
        start: split_time,
        end: original.end,
        detected_in: right_in,
        detected_out: right_out,
        kind: original.kind,
        reason: original.reason,
        score: original.score,
        enabled: original.enabled,
        detected_enabled: original.detected_enabled,
        manual: original.manual,
        profile: None,
        timing: None,
        starred: false,
        pick_unticked: false,
        bar_sync_range: None,
        audio: original.audio,
    };
    project.shots.insert(index + 1, right);
    Some(right_id)
}

/// Removes a shot from the timeline by switching it off (`enabled = false`); the shot stays in
/// the project's list. Returns `false` for an unknown or already disabled shot.
pub fn remove_from_timeline(project: &mut Project, shot_id: &str) -> bool {
    let Some(shot) = project.shots.iter_mut().find(|shot| shot.id == shot_id) else {
        return false;
    };
    if !shot.enabled {
        return false;
    }
    shot.enabled = false;
    true
}

/// Moves `shot_id` to `target_included_index` among the project's included shots (clamped to
/// `0..included.len()-1`).
///
/// Only the list slots of included shots are refilled with the new included order; every
/// non-included shot (disabled/removed, too short, group off, unknown source) stays in its
/// existing slot in `project.shots`. Returns `false` when the shot is not included or already
/// sits at the target included index.
pub fn reorder_included_shot(
    project: &mut Project,
    shot_id: &str,
    target_included_index: usize,
) -> bool {
    let included_slots: Vec<usize> = project
        .shots
        .iter()
        .enumerate()
        .filter(|(_, shot)| project.shot_included(shot))
        .map(|(index, _)| index)
        .collect();
    let Some(from) = included_slots
        .iter()
        .position(|&slot| project.shots[slot].id == shot_id)
    else {
        return false;
    };
    let target = target_included_index.min(included_slots.len() - 1);
    if target == from {
        return false;
    }
    let mut ordered: Vec<String> = included_slots
        .iter()
        .map(|&slot| project.shots[slot].id.clone())
        .collect();
    let moved = ordered.remove(from);
    ordered.insert(target, moved);

    let mut is_included = vec![false; project.shots.len()];
    for &slot in &included_slots {
        is_included[slot] = true;
    }
    let mut next_included = ordered.into_iter();
    let full_order: Vec<String> = project
        .shots
        .iter()
        .enumerate()
        .map(|(index, shot)| {
            if is_included[index] {
                next_included.next().unwrap_or_else(|| shot.id.clone())
            } else {
                shot.id.clone()
            }
        })
        .collect();
    project.reorder_shots_by_ids(&full_order)
}

/// Places the selected block `group_ids` at `target_included_index` among the remaining
/// included shots without changing the relative order inside the block or among the rest.
///
/// The block keeps the order the group has in `order` (not the order in `group_ids`), and
/// `target_included_index` is clamped to the number of remaining shots (the end is allowed).
pub fn move_included_block(
    order: &[String],
    group_ids: &[String],
    target_included_index: usize,
) -> Vec<String> {
    let block: Vec<String> = order
        .iter()
        .filter(|id| group_ids.iter().any(|group| group == *id))
        .cloned()
        .collect();
    if block.is_empty() {
        return order.to_vec();
    }
    let mut remaining: Vec<String> = order
        .iter()
        .filter(|id| !group_ids.iter().any(|group| group == *id))
        .cloned()
        .collect();
    let target = target_included_index.min(remaining.len());
    remaining.splice(target..target, block);
    remaining
}

/// Moves several selected shots as one block among the project's included shots, keeping
/// their order inside the block (same slot policy as [`reorder_included_shot`]). Returns
/// `false` when none of the ids is included or the included order would not change.
pub fn reorder_included_block(
    project: &mut Project,
    shot_ids: &[String],
    target_included_index: usize,
) -> bool {
    let included_slots: Vec<usize> = project
        .shots
        .iter()
        .enumerate()
        .filter(|(_, shot)| project.shot_included(shot))
        .map(|(index, _)| index)
        .collect();
    let order: Vec<String> = included_slots
        .iter()
        .map(|&slot| project.shots[slot].id.clone())
        .collect();
    if !order.iter().any(|id| shot_ids.contains(id)) {
        return false;
    }
    let moved = move_included_block(&order, shot_ids, target_included_index);
    if moved == order {
        return false;
    }
    let mut is_included = vec![false; project.shots.len()];
    for &slot in &included_slots {
        is_included[slot] = true;
    }
    let mut next_included = moved.into_iter();
    let full_order: Vec<String> = project
        .shots
        .iter()
        .enumerate()
        .map(|(index, shot)| {
            if is_included[index] {
                next_included.next().unwrap_or_else(|| shot.id.clone())
            } else {
                shot.id.clone()
            }
        })
        .collect();
    project.reorder_shots_by_ids(&full_order)
}

/// Current song offset in seconds, clamped to the song duration (0 when no song is chosen).
pub fn song_offset(project: &Project) -> f64 {
    project
        .music
        .as_ref()
        .map_or(0.0, MusicRef::effective_offset)
}

/// Shortest part of a song that trimming can leave, in seconds.
pub const MIN_SONG_SECONDS: f64 = 1.0;

/// Slips the song: sets the offset, clamped to `0..=song duration` (`0` for non-finite input or
/// when no song is chosen), and returns the value stored. A trimmed song keeps its length.
pub fn set_song_offset(project: &mut Project, offset: f64) -> f64 {
    let Some(music) = project.music.as_mut() else {
        return 0.0;
    };
    let kept = music
        .end
        .map(|_| music.effective_end(music.duration) - music.effective_offset());
    music.offset = offset;
    music.offset = music.effective_offset();
    if let Some(kept) = kept {
        music.offset = music.offset.min((music.duration - kept).max(0.0));
        music.end = Some(music.offset + kept);
    }
    music.offset
}

/// Trims the head: moves the start and leaves the end where it is. Returns the start.
pub fn set_song_start(project: &mut Project, start: f64) -> f64 {
    let Some(music) = project.music.as_mut() else {
        return 0.0;
    };
    if start.is_finite() {
        let end = music.effective_end(music.duration);
        music.offset = start.clamp(0.0, (end - MIN_SONG_SECONDS).max(0.0));
    }
    music.effective_offset()
}

/// Trims the tail: moves the end. At the end of the song the trim is gone. Returns the end.
pub fn set_song_end(project: &mut Project, end: f64) -> f64 {
    let Some(music) = project.music.as_mut() else {
        return 0.0;
    };
    let length = music.effective_end(f64::MAX).max(music.duration.max(0.0));
    let length = if music.duration > 0.0 {
        music.duration
    } else {
        length
    };
    if end.is_finite() {
        let lowest = (music.effective_offset() + MIN_SONG_SECONDS).min(length);
        let end = end.clamp(lowest, length);
        music.end = (end < length - 1e-3).then_some(end);
    }
    music.effective_end(length)
}

/// Trims one edge of `shot_id` to the playhead at `timeline_frame` ("Start here" for
/// [`TrimEdge::Start`], "End here" for [`TrimEdge::End`]).
///
/// The playhead must sit strictly inside the included clip of `shot_id`, leaving at least
/// [`MIN_SHOT_FRAMES`] on both sides. The source target is the playhead's source time in that
/// clip, then [`trim_shot`] moves only the chosen edge (later clips ripple closed via the
/// layout). Returns `false` at or outside clip boundaries, for excluded/unknown shots, or when
/// the trim changes nothing.
pub fn trim_edge_at_frame(
    project: &mut Project,
    shot_id: &str,
    edge: TrimEdge,
    timeline_frame: i64,
) -> bool {
    let layout = TimelineLayout::from_project(project);
    let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == shot_id) else {
        return false;
    };
    let Some(offset) = timeline_frame.checked_sub(clip.start_frame) else {
        return false;
    };
    if offset < MIN_SHOT_FRAMES || clip.frames - offset < MIN_SHOT_FRAMES {
        return false;
    }
    let target = clip.source_time_at(offset);
    if !target.is_finite() {
        return false;
    }
    trim_shot(project, shot_id, edge, target)
}

/// Detected range for a trimmed/split/duplicated piece `[start, end]`: the intersection with
/// the original detected range, or the piece's own range when the intersection is shorter than
/// [`MIN_SHOT_SECONDS`] (same policy as [`split_shot`]).
fn detected_intersection(original: &Shot, start: f64, end: f64) -> (f64, f64) {
    let low = start.max(original.detected_in);
    let high = end.min(original.detected_out);
    if high - low + 1e-9 < MIN_SHOT_SECONDS {
        (start, end)
    } else {
        (low, high)
    }
}

/// Duplicates the included clip of `shot_id` and inserts the copy immediately after the
/// original shot in the project list, so it plays right after the original on the timeline.
///
/// The copy gets a fresh id (`Project::alloc_id("s")`), is enabled and gets `profile = None`
/// (a user edit survives re-analysis); source, range, kind, reason, score, `detected_enabled`
/// and `manual` are copied. Its detected range is the intersection of the original detected
/// range with the duplicate range, falling back to `[start, end]` when that intersection is
/// shorter than [`MIN_SHOT_SECONDS`]. Returns the new shot id, or `None` when `shot_id` is not
/// an included clip.
pub fn duplicate_included_shot(project: &mut Project, shot_id: &str) -> Option<String> {
    let layout = TimelineLayout::from_project(project);
    let clip = layout.clips.iter().find(|clip| clip.shot_id == shot_id)?;
    let original = project.shots.get(clip.shot_index)?.clone();
    if original.id != shot_id {
        return None;
    }
    let (detected_in, detected_out) =
        detected_intersection(&original, original.start, original.end);
    let new_id = project.alloc_id("s");
    let duplicate = Shot {
        id: new_id.clone(),
        source: original.source,
        start: original.start,
        end: original.end,
        detected_in,
        detected_out,
        kind: original.kind,
        reason: original.reason,
        score: original.score,
        enabled: true,
        detected_enabled: original.detected_enabled,
        manual: original.manual,
        profile: None,
        timing: None,
        starred: false,
        pick_unticked: false,
        bar_sync_range: None,
        audio: original.audio,
    };
    project.shots.insert(clip.shot_index + 1, duplicate);
    Some(new_id)
}

/// Applies a trim of the shot at `index` to `[new_start, new_end]`: intersects its detected
/// range with the new range and clears `profile` (user edit).
fn apply_trimmed_shot(
    project: &mut Project,
    index: usize,
    original: &Shot,
    new_start: f64,
    new_end: f64,
) {
    let (detected_in, detected_out) = detected_intersection(original, new_start, new_end);
    if let Some(shot) = project.shots.get_mut(index) {
        shot.start = new_start;
        shot.end = new_end;
        shot.detected_in = detected_in;
        shot.detected_out = detected_out;
        shot.profile = None;
    }
}

/// Removes the half-open montage timeline frame range `[start_frame, end_frame)` from the
/// included clips in one call, closing the gap automatically (the layout repacks the rest).
///
/// The range is clamped to `0..=total_frames`; an empty timeline, an empty range or a range
/// outside the timeline returns `false`. Per included clip:
/// - no overlap: untouched;
/// - fully covered: the shot is disabled (`enabled = false`, other fields unchanged) so it
///   stays in the project list and can be re-enabled;
/// - head covered: the left part is dropped, keeping the right source range; too-short results
///   disable the shot instead;
/// - tail covered: the right part is dropped, keeping the left source range; too-short results
///   disable the shot instead;
/// - strictly inside: splits into two adjacent shots when both sides survive, otherwise trims
///   the too-short side away or disables the shot when neither side survives.
///
/// Trimmed and split pieces get `profile = None` and detected ranges intersected with their new
/// range (falling back to the piece's own range when the intersection is too short). Excluded
/// shots and the song are never touched. Returns `true` when any shot changed, split or was
/// disabled.
pub fn remove_timeline_range(project: &mut Project, start_frame: i64, end_frame: i64) -> bool {
    let layout = TimelineLayout::from_project(project);
    let total = layout.total_frames;
    if total <= 0 {
        return false;
    }
    let range_start = start_frame.clamp(0, total);
    let range_end = end_frame.clamp(0, total);
    if range_end <= range_start {
        return false;
    }
    let minimum = MIN_SHOT_SECONDS - 1e-9;
    let mut splits: Vec<(usize, Shot)> = Vec::new();
    let mut touched = false;
    for clip in &layout.clips {
        let clip_start = clip.start_frame;
        let clip_end = clip.start_frame + clip.frames;
        if range_start >= clip_end || range_end <= clip_start {
            continue;
        }
        let index = clip.shot_index;
        let Some(original) = project.shots.get(index).cloned() else {
            continue;
        };
        if original.id != clip.shot_id {
            continue;
        }
        let source_start = original.start;
        let source_end = original.end;
        if range_start <= clip_start && range_end >= clip_end {
            // Fully covered: disable the shot and keep its fields for recovery.
            if let Some(shot) = project.shots.get_mut(index) {
                shot.enabled = false;
            }
            touched = true;
        } else if range_start <= clip_start {
            // Head covered: keep the right part [range_end, clip_end).
            let right_frames = clip_end - range_end;
            let new_start = clip.source_time_at(range_end - clip_start);
            if right_frames < MIN_SHOT_FRAMES || source_end - new_start < minimum {
                if let Some(shot) = project.shots.get_mut(index) {
                    shot.enabled = false;
                }
            } else {
                apply_trimmed_shot(project, index, &original, new_start, source_end);
            }
            touched = true;
        } else if range_end >= clip_end {
            // Tail covered: keep the left part [clip_start, range_start).
            let left_frames = range_start - clip_start;
            let new_end = clip.source_time_at(left_frames);
            if left_frames < MIN_SHOT_FRAMES || new_end - source_start < minimum {
                if let Some(shot) = project.shots.get_mut(index) {
                    shot.enabled = false;
                }
            } else {
                apply_trimmed_shot(project, index, &original, source_start, new_end);
            }
            touched = true;
        } else {
            // Strictly inside the clip.
            let left_frames = range_start - clip_start;
            let right_frames = clip_end - range_end;
            let left_end = clip.source_time_at(left_frames);
            let right_start = clip.source_time_at(range_end - clip_start);
            let left_valid = left_frames >= MIN_SHOT_FRAMES && left_end - source_start >= minimum;
            let right_valid =
                right_frames >= MIN_SHOT_FRAMES && source_end - right_start >= minimum;
            match (left_valid, right_valid) {
                (true, true) => {
                    let new_id = project.alloc_id("s");
                    let (left_in, left_out) =
                        detected_intersection(&original, source_start, left_end);
                    let (right_in, right_out) =
                        detected_intersection(&original, right_start, source_end);
                    if let Some(left) = project.shots.get_mut(index) {
                        left.end = left_end;
                        left.bar_sync_range = None;
                        left.detected_in = left_in;
                        left.detected_out = left_out;
                        left.profile = None;
                    }
                    let right = Shot {
                        id: new_id,
                        source: original.source.clone(),
                        start: right_start,
                        end: source_end,
                        detected_in: right_in,
                        detected_out: right_out,
                        kind: original.kind,
                        reason: original.reason.clone(),
                        score: original.score,
                        enabled: true,
                        detected_enabled: original.detected_enabled,
                        manual: original.manual,
                        profile: None,
                        timing: None,
                        starred: false,
                        pick_unticked: false,
                        bar_sync_range: None,
                        audio: original.audio,
                    };
                    splits.push((index, right));
                }
                (true, false) => {
                    apply_trimmed_shot(project, index, &original, source_start, left_end);
                }
                (false, true) => {
                    apply_trimmed_shot(project, index, &original, right_start, source_end);
                }
                (false, false) => {
                    if let Some(shot) = project.shots.get_mut(index) {
                        shot.enabled = false;
                    }
                }
            }
            touched = true;
        }
    }
    for (index, shot) in splits.into_iter().rev() {
        project.shots.insert(index + 1, shot);
    }
    touched
}

/// Upper bound for song beat markers in song source seconds (0 when the duration is invalid).
fn song_marker_limit(music: &MusicRef) -> f64 {
    if music.duration.is_finite() && music.duration > 0.0 {
        music.duration
    } else {
        0.0
    }
}

/// Normalizes manual song beat markers (song source seconds): drops non-finite values, clamps
/// each marker to `0..=duration` (0 when the duration is not positive), sorts ascending and
/// drops duplicates within `1/240` s (keeping the earliest of each cluster).
pub fn normalize_song_markers(music: &mut MusicRef) {
    let limit = song_marker_limit(music);
    let mut markers: Vec<f64> = music
        .beat_markers
        .iter()
        .copied()
        .filter(|time| time.is_finite())
        .map(|time| time.clamp(0.0, limit))
        .collect();
    markers.sort_by(f64::total_cmp);
    let mut normalized: Vec<f64> = Vec::with_capacity(markers.len());
    for marker in markers {
        if normalized
            .last()
            .is_none_or(|last| marker - last >= SONG_MARKER_TOLERANCE - SONG_MARKER_EPSILON)
        {
            normalized.push(marker);
        }
    }
    music.beat_markers = normalized;
}

/// Adds a manual beat marker at `montage_time` seconds on the timeline. Requires a song and a
/// non-empty timeline; `montage_time` must be finite and inside `0..=timeline duration`.
/// The marker is stored in song source seconds (`effective_offset + montage_time`, clamped to
/// the song length) and inserted in sorted order. Returns the new marker index, or `None` for
/// invalid input, no song/timeline, or when an existing marker is within `1/240` s.
pub fn add_song_marker(project: &mut Project, montage_time: f64) -> Option<usize> {
    if !montage_time.is_finite() {
        return None;
    }
    let layout = TimelineLayout::from_project(project);
    if layout.total_frames <= 0 {
        return None;
    }
    let montage_duration = layout.duration();
    if montage_time < 0.0 || montage_time > montage_duration {
        return None;
    }
    let music = project.music.as_mut()?;
    normalize_song_markers(music);
    let limit = song_marker_limit(music);
    let marker = (music.effective_offset() + montage_time).clamp(0.0, limit);
    if music
        .beat_markers
        .iter()
        .any(|existing| (existing - marker).abs() < SONG_MARKER_TOLERANCE - SONG_MARKER_EPSILON)
    {
        return None;
    }
    let index = music
        .beat_markers
        .partition_point(|existing| *existing < marker);
    music.beat_markers.insert(index, marker);
    Some(index)
}

/// Moves marker `index` to `source_time` (song source seconds), clamped to the song bounds and
/// strictly between its neighbors (`prev + 1/240`, `next - 1/240` where applicable) so the
/// index stays stable. Returns `false` for invalid input, unknown music/index, an impossible
/// interval, or when the clamped value equals the current one.
pub fn move_song_marker(project: &mut Project, index: usize, source_time: f64) -> bool {
    if !source_time.is_finite() {
        return false;
    }
    let Some(music) = project.music.as_mut() else {
        return false;
    };
    if index >= music.beat_markers.len() {
        return false;
    }
    let limit = song_marker_limit(music);
    let lower = if index > 0 {
        music.beat_markers[index - 1] + SONG_MARKER_TOLERANCE
    } else {
        0.0
    };
    let upper = if index + 1 < music.beat_markers.len() {
        music.beat_markers[index + 1] - SONG_MARKER_TOLERANCE
    } else {
        limit
    };
    let lower = lower.max(0.0);
    let upper = upper.min(limit);
    if lower > upper {
        return false;
    }
    let target = source_time.clamp(lower, upper);
    if target == music.beat_markers[index] {
        return false;
    }
    music.beat_markers[index] = target;
    true
}

/// Removes marker `index`; `false` when there is no song or the index is out of range.
pub fn remove_song_marker(project: &mut Project, index: usize) -> bool {
    let Some(music) = project.music.as_mut() else {
        return false;
    };
    if index >= music.beat_markers.len() {
        return false;
    }
    music.beat_markers.remove(index);
    true
}

/// Changes the song offset so marker `index` lands at `target_montage_time` on the timeline:
/// `offset = marker_source_time - target_montage_time`, clamped to `0..=duration` through
/// [`set_song_offset`]. The marker's source time never changes. Returns the resulting offset,
/// or `None` for non-finite targets, missing music or an invalid index.
pub fn slip_song_marker_to(
    project: &mut Project,
    index: usize,
    target_montage_time: f64,
) -> Option<f64> {
    if !target_montage_time.is_finite() {
        return None;
    }
    let marker_time = *project.music.as_ref()?.beat_markers.get(index)?;
    Some(set_song_offset(project, marker_time - target_montage_time))
}

/// Timeline position of marker `index`: its source time minus the effective song offset.
pub fn song_marker_montage_time(project: &Project, index: usize) -> Option<f64> {
    let music = project.music.as_ref()?;
    let marker = *music.beat_markers.get(index)?;
    Some(marker - music.effective_offset())
}

/// Index of the marker whose timeline position is nearest to `montage_time`, when its distance
/// is at most `max_distance` (both must be finite and `max_distance >= 0`). Ties pick the lower
/// index.
pub fn nearest_song_marker(
    project: &Project,
    montage_time: f64,
    max_distance: f64,
) -> Option<usize> {
    if !montage_time.is_finite() || !max_distance.is_finite() || max_distance < 0.0 {
        return None;
    }
    let music = project.music.as_ref()?;
    let offset = music.effective_offset();
    let mut best: Option<(usize, f64)> = None;
    for (index, marker) in music.beat_markers.iter().enumerate() {
        let distance = (marker - offset - montage_time).abs();
        if !distance.is_finite() || distance > max_distance {
            continue;
        }
        if best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((index, distance));
        }
    }
    best.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_trim_keeps_both_ends_and_slipping_keeps_the_length() {
        let mut project = Project {
            music: Some(song_music(100.0, 10.0, &[])),
            ..Project::default()
        };
        let music = |project: &Project| project.music.clone().unwrap();
        // Old projects have no end: to the end of the song.
        assert_eq!(music(&project).effective_end(100.0), 100.0);

        assert_eq!(set_song_end(&mut project, 40.0), 40.0);
        assert_eq!(set_song_start(&mut project, 20.0), 20.0);
        assert_eq!(music(&project).end, Some(40.0), "the head leaves the tail alone");
        assert_eq!(set_song_start(&mut project, 90.0), 39.0);
        assert_eq!(set_song_end(&mut project, 0.0), 40.0);

        set_song_start(&mut project, 20.0);
        assert_eq!(set_song_offset(&mut project, 50.0), 50.0);
        assert_eq!(music(&project).end, Some(70.0));
        assert_eq!(set_song_offset(&mut project, 500.0), 80.0);
        assert_eq!(music(&project).end, Some(100.0));

        assert_eq!(set_song_end(&mut project, 1000.0), 100.0);
        assert_eq!(music(&project).end, None);
    }
    use crate::model::{GameId, GameSource, MediaFile, ShotKind};
    use std::path::PathBuf;

    fn add_source(project: &mut Project, id: &str, duration: f64) {
        project.files.push(MediaFile {
            id: id.into(),
            path: PathBuf::from(format!("C:/does/not/exist/{id}.mp4")),
            name: format!("{id}.mp4"),
            duration,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: GameId::Apex,
            game_source: GameSource::Filename,
            analyzed_by: None,
        });
    }

    fn add_shot(project: &mut Project, id: &str, source: &str, start: f64, end: f64) -> usize {
        project.shots.push(Shot {
            id: id.into(),
            source: source.into(),
            start,
            end,
            detected_in: start,
            detected_out: end,
            kind: ShotKind::KnockedDown,
            reason: format!("Reason {id}"),
            score: 0.9,
            enabled: true,
            detected_enabled: Some(true),
            manual: false,
            profile: Some("test@1".into()),
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: Default::default(),
        });
        project.shots.len() - 1
    }

    /// Timeline: s1 2.0..5.0 (120..300 = 180 frames), then s3 1.0..2.5 (60..150 = 90 frames).
    /// s2 is disabled, s4 is shorter than the minimum shot, s5 has no MediaFile source.
    fn sample_project() -> Project {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_source(&mut project, "f2", 10.0);
        add_shot(&mut project, "s1", "f1", 2.0, 5.0);
        let disabled = add_shot(&mut project, "s2", "f1", 6.0, 7.0);
        project.shots[disabled].enabled = false;
        add_shot(&mut project, "s3", "f2", 1.0, 2.5);
        add_shot(&mut project, "s4", "f1", 0.0, 0.05);
        add_shot(&mut project, "s5", "missing", 0.0, 4.0);
        project
    }

    fn hit_fixture() -> (TimelineLayout, TimelineView, TimelineGeometry) {
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        // Three 1 s clips: 60 frames each -> timeline 0..3 s.
        add_shot(&mut project, "a", "f1", 0.0, 1.0);
        add_shot(&mut project, "b", "f1", 2.0, 3.0);
        add_shot(&mut project, "c", "f1", 4.0, 5.0);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!((layout.total_frames, layout.clips.len()), (180, 3));
        // 100 px/s: clip pixel spans are 0..100, 100..200, 200..300 inside a 600 px viewport.
        let view = TimelineView::new(0.0, 100.0, 600.0, 3.0);
        let geom = TimelineGeometry {
            ruler_h: 24.0,
            video_top: 24.0,
            video_h: 100.0,
            song_top: 124.0,
            song_h: 40.0,
            selected: None,
        };
        (layout, view, geom)
    }

    #[test]
    fn snap_seconds_rounds_to_nearest_frame_and_is_finite_safe() {
        assert_eq!(FRAME_SECONDS, 1.0 / 60.0);
        assert_eq!(MIN_SHOT_FRAMES, 6);
        assert_eq!(snap_seconds(0.0), 0.0);
        assert_eq!(snap_seconds(2.0), 2.0);
        assert_eq!(snap_seconds(1.0 / 60.0), 1.0 / 60.0);
        // 0.02 s = 1.2 frames -> 1 frame; 0.03 s = 1.8 frames -> 2 frames.
        assert_eq!(snap_seconds(0.02), 1.0 / 60.0);
        assert_eq!(snap_seconds(0.03), 2.0 / 60.0);
        // Half a frame rounds away from zero: 0.025 s = 1.5 frames -> 2 frames.
        assert_eq!(snap_seconds(0.025), 2.0 / 60.0);
        assert_eq!(snap_seconds(-0.025), -2.0 / 60.0);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(snap_seconds(bad), 0.0);
        }
    }

    #[test]
    fn layout_maps_included_shots_to_frame_exact_clips() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips.len(), 2);
        assert_eq!(layout.total_frames, 270);
        assert_eq!(layout.duration(), 4.5);
        let first = &layout.clips[0];
        assert_eq!(first.shot_id, "s1");
        assert_eq!(first.shot_index, 0);
        assert_eq!(
            (first.start_frame, first.frames, first.end_frame),
            (0, 180, 180)
        );
        assert_eq!((first.source_in_frame, first.source_out_frame), (120, 300));
        assert_eq!(first.start_time(), 0.0);
        assert_eq!(first.end_time(), 3.0);
        assert_eq!(first.duration_time(), 3.0);
        assert_eq!(first.source_time_at(0), 2.0);
        assert_eq!(first.source_time_at(60), 3.0);
        assert_eq!(first.source_time_at(180), 5.0);
        // Out-of-clip offsets clamp to the clip's source range.
        assert_eq!(first.source_time_at(-5), 2.0);
        assert_eq!(first.source_time_at(10_000), 5.0);

        let second = &layout.clips[1];
        assert_eq!(second.shot_id, "s3");
        assert_eq!(second.shot_index, 2);
        assert_eq!(
            (second.start_frame, second.frames, second.end_frame),
            (180, 90, 270)
        );
        assert_eq!((second.source_in_frame, second.source_out_frame), (60, 150));
        assert_eq!((second.start_time(), second.end_time()), (3.0, 4.5));

        assert_eq!(layout.clip_at_timeline_frame(0), Some((0, 0)));
        assert_eq!(layout.clip_at_timeline_frame(179), Some((0, 179)));
        assert_eq!(layout.clip_at_timeline_frame(180), Some((1, 0)));
        assert_eq!(layout.clip_at_timeline_frame(269), Some((1, 89)));
        // Half-open clips: the exact total is not inside any clip.
        assert_eq!(layout.clip_at_timeline_frame(270), None);
        assert_eq!(layout.clip_at_timeline_frame(-1), None);
        assert_eq!(layout.clip_at_time(2.0), Some((0, 120)));
        assert_eq!(layout.clip_at_time(3.0), Some((1, 0)));
        assert_eq!(layout.clip_at_time(4.5), None);
        assert_eq!(layout.clip_at_time(-1.0), None);
        assert_eq!(layout.clip_at_time(f64::NAN), None);
        assert_eq!(TimelineLayout::time_to_frame(2.0), 120);
        assert_eq!(TimelineLayout::frame_to_time(180), 3.0);
        assert_eq!(TimelineLayout::time_to_frame(3.0), 180);
    }

    #[test]
    fn layout_uses_shot_frame_range_for_unaligned_ranges() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        // 2.004 s -> frame 120 (120.24 rounds down); 5.0 s -> frame 300.
        add_shot(&mut project, "u", "f1", 2.004, 5.0);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips.len(), 1);
        let clip = &layout.clips[0];
        assert_eq!((clip.source_in_frame, clip.frames), (120, 180));
        assert_eq!((clip.source_out_frame, clip.end_frame), (300, 180));
    }

    #[test]
    fn view_constructor_clamps_and_maps_time_to_x() {
        let view = TimelineView::new(1.5, 50.0, 600.0, 20.0);
        assert_eq!(view.view_start, 1.5);
        assert_eq!(view.px_per_sec, 50.0);
        // Visible span 12 s, so the latest start is 20 - 12 = 8 s.
        assert_eq!(view.visible_start(), 1.5);
        assert_eq!(view.visible_end(), 13.5);
        assert_eq!(view.clamp_view_start(100.0), 8.0);
        assert_eq!(view.clamp_view_start(-3.0), 0.0);
        assert_eq!(view.clamp_view_start(f64::NAN), 0.0);
        assert_eq!(TimelineView::new(-5.0, 50.0, 600.0, 20.0).view_start, 0.0);
        assert_eq!(TimelineView::new(99.0, 50.0, 600.0, 20.0).view_start, 8.0);
        // Timeline shorter than the viewport: always starts at 0 and ends at the timeline end.
        assert_eq!(TimelineView::new(3.0, 100.0, 800.0, 4.0).view_start, 0.0);
        assert_eq!(TimelineView::new(0.0, 100.0, 800.0, 4.0).visible_end(), 4.0);
        // Infinite view_start clamps to the end of the scrollable range.
        assert_eq!(
            TimelineView::new(f64::INFINITY, 10.0, 500.0, 100.0).view_start,
            50.0
        );
        // Invalid zoom/width/total fall back safely.
        assert_eq!(
            TimelineView::new(0.0, f64::NAN, 500.0, 10.0).px_per_sec,
            DEFAULT_PX_PER_SEC
        );
        assert_eq!(
            TimelineView::new(0.0, 0.0, 500.0, 10.0).px_per_sec,
            DEFAULT_PX_PER_SEC
        );
        assert_eq!(
            TimelineView::new(0.0, -5.0, 500.0, 10.0).px_per_sec,
            DEFAULT_PX_PER_SEC
        );
        let bad_dims = TimelineView::new(0.0, 10.0, f64::NAN, f64::INFINITY);
        assert_eq!((bad_dims.width, bad_dims.total_duration), (0.0, 0.0));
        // Tiny zoom clamps to MIN_PX_PER_SEC.
        let tiny = TimelineView::new(0.0, 1e-12, 500.0, 10.0);
        assert_eq!(tiny.px_per_sec, MIN_PX_PER_SEC);

        let view = TimelineView::new(1.0, 50.0, 600.0, 20.0);
        assert_eq!(view.x(1.0), 0.0);
        assert_eq!(view.x(3.0), 100.0);
        assert_eq!(view.time(100.0), 3.0);
        for time in [0.0, 1.0, 2.345, 10.0, 20.0] {
            assert!((view.time(view.x(time)) - time).abs() < 1e-9);
        }
    }

    #[test]
    fn view_fit_shows_whole_timeline_with_padding() {
        let view = TimelineView::fit(20.0, 840.0, 20.0);
        assert_eq!(view.view_start, 0.0);
        assert_eq!(view.total_duration, 20.0);
        assert!((view.px_per_sec - 40.0).abs() < 1e-9);
        assert!((view.x(0.0) - 0.0).abs() < 1e-9);
        assert!((view.x(20.0) - 800.0).abs() < 1e-9);
        assert!((view.visible_end() - 20.0).abs() < 1e-9);
        // Padding larger than half the viewport leaves no room: safe fallback zoom.
        let tiny = TimelineView::fit(20.0, 30.0, 20.0);
        assert_eq!(tiny.px_per_sec, DEFAULT_PX_PER_SEC);
        assert_eq!(tiny.view_start, 0.0);
        // Empty timeline.
        let empty = TimelineView::fit(0.0, 800.0, 10.0);
        assert_eq!(empty.px_per_sec, DEFAULT_PX_PER_SEC);
        assert_eq!(empty.visible_end(), 0.0);
        // Negative pad is treated as 0.
        let no_pad = TimelineView::fit(10.0, 500.0, -20.0);
        assert!((no_pad.px_per_sec - 50.0).abs() < 1e-9);
    }

    #[test]
    fn view_zoom_keeps_anchor_time_under_anchor_x_and_clamps_edges() {
        let mut view = TimelineView::new(4.0, 50.0, 800.0, 100.0);
        let anchor_time = 10.0;
        let anchor_x = view.x(anchor_time); // (10 - 4) * 50 = 300
        assert_eq!(anchor_x, 300.0);
        view.zoom_around(anchor_time, anchor_x, 100.0);
        assert_eq!(view.px_per_sec, 100.0);
        assert!((view.time(anchor_x) - anchor_time).abs() < 1e-9);
        assert!((view.view_start - 7.0).abs() < 1e-9);
        // Still anchored after zooming out without hitting the start clamp.
        let anchor_x = view.x(anchor_time);
        view.zoom_around(anchor_time, anchor_x, 80.0);
        assert!((view.time(anchor_x) - anchor_time).abs() < 1e-9);
        assert!((view.view_start - 6.25).abs() < 1e-9);
        // Zooming out around an anchor near the start clamps view_start to 0.
        let mut edge = TimelineView::new(0.0, 50.0, 800.0, 100.0);
        edge.zoom_around(2.0, edge.x(2.0), 10.0);
        assert_eq!(edge.px_per_sec, 10.0);
        assert_eq!(edge.view_start, 0.0);
        // Zooming in near the end clamps to max_view_start.
        let mut end_view = TimelineView::new(0.0, 50.0, 800.0, 10.0);
        let anchor_x = end_view.x(10.0);
        end_view.zoom_around(10.0, anchor_x, 500.0);
        assert_eq!(end_view.view_start, end_view.max_view_start());
        assert!((end_view.view_start - 8.4).abs() < 1e-9);
        // Invalid zoom or anchor inputs leave the view unchanged.
        let before = end_view;
        end_view.zoom_around(10.0, anchor_x, 0.0);
        end_view.zoom_around(10.0, anchor_x, -3.0);
        end_view.zoom_around(10.0, anchor_x, f64::NAN);
        end_view.zoom_around(f64::NAN, anchor_x, 100.0);
        end_view.zoom_around(10.0, f64::INFINITY, 100.0);
        assert_eq!(end_view, before);
    }

    #[test]
    fn hit_test_regions_and_clip_bodies() {
        let (layout, view, geom) = hit_fixture();
        let hit = |x, y| hit_test(&layout, &view, &geom, x, y);
        // Ruler and song own their whole horizontal bands.
        assert_eq!(hit(0.0, 0.0), TimelineHit::Ruler);
        assert_eq!(hit(150.0, 23.9), TimelineHit::Ruler);
        assert_eq!(hit(250.0, 130.0), TimelineHit::Song);
        assert_eq!(hit(250.0, 163.9), TimelineHit::Song);
        // Clip bodies (away from the 6 px handle zones).
        assert_eq!(hit(50.0, 70.0), TimelineHit::Clip { clip_index: 0 });
        assert_eq!(hit(150.0, 70.0), TimelineHit::Clip { clip_index: 1 });
        assert_eq!(hit(250.0, 70.0), TimelineHit::Clip { clip_index: 2 });
        // Empty regions: below the song, outside the timeline, outside the viewport, wrong y.
        assert_eq!(hit(250.0, 170.0), TimelineHit::Empty);
        assert_eq!(hit(320.0, 70.0), TimelineHit::Empty);
        assert_eq!(hit(590.0, 70.0), TimelineHit::Empty);
        assert_eq!(hit(-1.0, 70.0), TimelineHit::Empty);
        assert_eq!(hit(600.0, 70.0), TimelineHit::Empty);
        assert_eq!(hit(150.0, -1.0), TimelineHit::Empty);
        assert_eq!(hit(f64::NAN, 70.0), TimelineHit::Empty);
        // No clips at all: the video band is empty but ruler/song still report their zones.
        let empty = TimelineLayout::default();
        assert_eq!(
            hit_test(&empty, &view, &geom, 50.0, 70.0),
            TimelineHit::Empty
        );
        assert_eq!(
            hit_test(&empty, &view, &geom, 50.0, 10.0),
            TimelineHit::Ruler
        );
        assert_eq!(
            hit_test(&empty, &view, &geom, 50.0, 130.0),
            TimelineHit::Song
        );
    }

    #[test]
    fn hit_test_trim_handles_at_edges_and_shared_cuts() {
        let (layout, view, geom) = hit_fixture();
        let hit = |x| hit_test(&layout, &view, &geom, x, 70.0);
        let start = |clip_index| TimelineHit::TrimStart { clip_index };
        let end = |clip_index| TimelineHit::TrimEnd { clip_index };
        let roll = |clip_index| TimelineHit::Roll { clip_index };
        let body = |clip_index| TimelineHit::Clip { clip_index };
        assert_eq!(hit(0.0), start(0));
        assert_eq!(hit(13.9), start(0));
        assert_eq!(hit(14.1), body(0));
        // At a shared cut: 10 px of the left end, 8 px of roll, 10 px of the right start.
        assert_eq!(hit(85.9), body(0));
        assert_eq!(hit(86.0), end(0));
        assert_eq!(hit(95.9), end(0));
        assert_eq!(hit(96.0), roll(0));
        assert_eq!(hit(103.9), roll(0));
        assert_eq!(hit(104.0), start(1));
        assert_eq!(hit(113.9), start(1));
        assert_eq!(hit(114.0), body(1));
        assert_eq!(hit(200.0), roll(1));
        // The last clip's end reaches 10 px past the timeline.
        assert_eq!(hit(297.0), end(2));
        assert_eq!(hit(309.9), end(2));
        assert_eq!(hit(310.5), TimelineHit::Empty);
    }

    /// Clips of `frames` output frames each, at 60 px per second (1 px per frame).
    fn strip(frames: &[i64]) -> (TimelineLayout, TimelineView) {
        let mut project = Project::default();
        add_source(&mut project, "f1", 600.0);
        let mut at = 1.0;
        for (index, frames) in frames.iter().enumerate() {
            let end = at + *frames as f64 / 60.0;
            add_shot(&mut project, &format!("c{index}"), "f1", at, end);
            at = end + 1.0;
        }
        let total: i64 = frames.iter().sum();
        let view = TimelineView::new(0.0, 60.0, 2000.0, total as f64 / 60.0);
        (TimelineLayout::from_project(&project), view)
    }

    #[test]
    fn zones_leave_every_middle_free_and_never_overlap() {
        for width in (6..=60).chain([120, 600]) {
            let (layout, view) = strip(&[width, width, width]);
            for selected in [None, Some(0), Some(1), Some(2)] {
                let zones = edit_zones(&layout, &view, selected);
                for pair in zones.windows(2) {
                    assert!(pair[0].right <= pair[1].left + 1e-9, "{width} {selected:?}");
                }
                let w = width as f64;
                // The middle of the selected clip stays free; with nothing selected, of all.
                for index in 0..3 {
                    if selected.is_some_and(|selected| selected != index) {
                        continue;
                    }
                    let middle = (index as f64 + 0.5) * w;
                    assert!(
                        !zones.iter().any(|z| z.left <= middle && middle < z.right),
                        "{width} {selected:?} {index}"
                    );
                }
                let kinds = |index, kind| {
                    zones
                        .iter()
                        .find(|z| z.clip_index == index && z.kind == kind)
                        .map(|z| z.right - z.left)
                };
                if let Some(index) = selected {
                    // A selected clip can always be grabbed by 10 px or more on both sides,
                    // except at the two ends of the timeline, where there is no room outside.
                    if index > 0 {
                        assert!(kinds(index, EditKind::Start).unwrap() >= 10.0, "{width}");
                    }
                    assert!(kinds(index, EditKind::End).unwrap() >= 10.0, "{width}");
                } else {
                    assert!(kinds(0, EditKind::Start).is_some(), "{width}");
                    assert!(kinds(2, EditKind::End).is_some(), "{width}");
                    assert!(kinds(0, EditKind::Roll).is_some(), "{width}");
                }
            }
        }
    }

    #[test]
    fn zones_of_one_pixel_clips_stay_ordered() {
        let (layout, mut view) = strip(&[6, 6, 6]);
        view.px_per_sec = 10.0; // 1 px per clip
        for selected in [None, Some(1)] {
            let zones = edit_zones(&layout, &view, selected);
            for pair in zones.windows(2) {
                assert!(pair[0].right <= pair[1].left + 1e-9, "{selected:?}");
            }
        }
    }

    #[test]
    fn roll_keeps_the_total_and_stops_at_the_footage() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 10.0);
        // a: 60 frames with 30 spare after it; b: 120 frames with 45 before it.
        add_shot(&mut project, "a", "f1", 8.5, 9.5);
        add_shot(&mut project, "b", "f1", 0.75, 2.75);
        let total = |project: &Project| TimelineLayout::from_project(project).total_frames;
        assert_eq!(edit_limits(&project, "a", EditKind::Roll), Some((-45, 30)));
        assert_eq!(edit_limits(&project, "a", EditKind::End), Some((-54, 30)));
        assert_eq!(edit_limits(&project, "b", EditKind::Start), Some((-45, 114)));
        assert_eq!(edit_limits(&project, "b", EditKind::Roll), None);
        let before = total(&project);
        assert_eq!(apply_edit(&mut project, "a", EditKind::Roll, 500), 30);
        assert_eq!(total(&project), before);
        assert_eq!(project.shot("a").unwrap().end, 10.0);
        assert!((project.shot("b").unwrap().start - 1.25).abs() < 1e-9);
        assert_eq!(apply_edit(&mut project, "a", EditKind::Roll, -500), -75);
        assert_eq!(total(&project), before);
        assert_eq!(project.shot("b").unwrap().start, 0.0);
        // Ripple changes the total by exactly what was applied.
        assert_eq!(apply_edit(&mut project, "a", EditKind::End, 7), 7);
        assert_eq!(total(&project), before + 7);
        assert_eq!(apply_edit(&mut project, "b", EditKind::Start, 9), 9);
        assert_eq!(total(&project), before - 2);
        assert_eq!(apply_edit(&mut project, "nope", EditKind::End, 1), 0);
    }

    #[test]
    fn a_clip_rolled_or_trimmed_to_the_minimum_stays_on_the_timeline() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 100.0);
        add_shot(&mut project, "a", "f1", 1.0, 3.0);
        add_shot(&mut project, "b", "f1", 45.7, 47.3);
        apply_edit(&mut project, "a", EditKind::Roll, 500);
        assert_eq!(TimelineLayout::from_project(&project).clips.len(), 2);
        apply_edit(&mut project, "a", EditKind::End, -500);
        apply_edit(&mut project, "b", EditKind::Start, -30);
        assert_eq!(TimelineLayout::from_project(&project).clips.len(), 2);
    }

    #[test]
    fn roll_keeps_the_total_for_ranges_off_the_frame_grid() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 100.0);
        add_shot(&mut project, "a", "f1", 1.0071, 3.0142);
        add_shot(&mut project, "b", "f1", 10.0093, 12.5039);
        let total = |project: &Project| TimelineLayout::from_project(project).total_frames;
        let before = total(&project);
        for frames in [1, -3, 17, -29, 5] {
            assert_eq!(apply_edit(&mut project, "a", EditKind::Roll, frames), frames);
            assert_eq!(total(&project), before);
        }
    }

    #[test]
    fn hit_test_respects_scrolled_view() {
        let (layout, mut view, geom) = hit_fixture();
        // Scroll so timeline 0.5 s sits at x = 0: clip 0 (0..1 s) spans x -50..50, the shared
        // cut with clip 1 is at x = 50, and clip 1 (1..2 s) spans x 50..150.
        view.view_start = 0.5;
        let hit = |x| hit_test(&layout, &view, &geom, x, 70.0);
        assert_eq!(view.x(0.5), 0.0);
        assert_eq!(hit(25.0), TimelineHit::Clip { clip_index: 0 });
        assert_eq!(hit(42.0), TimelineHit::TrimEnd { clip_index: 0 });
        assert_eq!(hit(50.0), TimelineHit::Roll { clip_index: 0 });
        assert_eq!(hit(60.0), TimelineHit::TrimStart { clip_index: 1 });
        assert_eq!(hit(100.0), TimelineHit::Clip { clip_index: 1 });
    }
    #[test]
    fn trim_shot_moves_one_edge_snaps_clamps_and_ripples_later_clips() {
        let mut project = sample_project();
        // Initial layout: s1 0..180, s3 180..270.
        assert!(trim_shot(&mut project, "s1", TrimEdge::Start, 1.5));
        let s1 = project.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (1.5, 5.0));
        // Detected range is untouched.
        assert_eq!((s1.detected_in, s1.detected_out), (2.0, 5.0));
        let layout = TimelineLayout::from_project(&project);
        // 1.5..5.0 = 210 frames; s3 now starts at 210 and ends at 300.
        assert_eq!(
            (
                layout.clips[0].start_frame,
                layout.clips[0].frames,
                layout.clips[0].end_frame
            ),
            (0, 210, 210)
        );
        assert_eq!(
            (layout.clips[1].start_frame, layout.clips[1].end_frame),
            (210, 300)
        );
        assert_eq!(
            project.shot("s3").unwrap().start,
            1.0,
            "later shot range is unchanged"
        );
        // No-op returns false.
        assert!(!trim_shot(&mut project, "s1", TrimEdge::Start, 1.5));

        // End edge: snap 3.3333 to frame 200, keep the start and ripple s3 again.
        assert!(trim_shot(&mut project, "s1", TrimEdge::End, 3.3333));
        let s1 = project.shot("s1").unwrap();
        assert_eq!(s1.start, 1.5);
        assert_eq!((s1.end * 60.0).round(), 200.0);
        assert_eq!((s1.detected_in, s1.detected_out), (2.0, 5.0));
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips[0].frames, 200 - 90);
        assert_eq!(layout.clips[1].start_frame, 110);
        assert_eq!(layout.clips[1].end_frame, 200);

        // Extending past the detected range is allowed up to the source limits.
        assert!(trim_shot(&mut project, "s1", TrimEdge::Start, -4.0));
        assert_eq!(project.shot("s1").unwrap().start, 0.0);
        assert!(trim_shot(&mut project, "s1", TrimEdge::End, 99.0));
        let s1 = project.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (0.0, 20.0));
        assert_eq!((s1.detected_in, s1.detected_out), (2.0, 5.0));
        assert!(!s1.is_detected_range());

        // Minimum length 0.10 s: the end cannot pass start + 0.1.
        assert!(trim_shot(&mut project, "s1", TrimEdge::Start, 2.0));
        assert!(trim_shot(&mut project, "s1", TrimEdge::End, 2.0));
        let s1 = project.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (2.0, 2.1));
        assert!(!trim_shot(&mut project, "s1", TrimEdge::End, 1.0));
        assert_eq!(
            (
                project.shot("s1").unwrap().start,
                project.shot("s1").unwrap().end
            ),
            (2.0, 2.1)
        );
        // ...and the start cannot pass end - 0.1.
        assert!(trim_shot(&mut project, "s1", TrimEdge::End, 4.0));
        assert!(trim_shot(&mut project, "s1", TrimEdge::Start, 4.0));
        let s1 = project.shot("s1").unwrap();
        assert!((s1.start - 3.9).abs() < 1e-9);
        assert_eq!(s1.end, 4.0);
        assert!(!trim_shot(&mut project, "s1", TrimEdge::Start, 9.0));

        // Unknown shot, shot without a source file record, and non-finite targets are no-ops.
        assert!(!trim_shot(&mut project, "nope", TrimEdge::Start, 1.0));
        assert!(!trim_shot(&mut project, "s5", TrimEdge::Start, 1.0));
        assert!(!trim_shot(&mut project, "s1", TrimEdge::Start, f64::NAN));
        assert!(!trim_shot(&mut project, "s1", TrimEdge::End, f64::INFINITY));
    }

    #[test]
    fn trim_shot_uses_each_shots_own_source_duration() {
        let mut project = sample_project();
        // s3 uses f2, whose duration is 10 s (not f1's 20 s).
        assert!(trim_shot(&mut project, "s3", TrimEdge::End, 99.0));
        assert_eq!(project.shot("s3").unwrap().end, 10.0);
        assert!(trim_shot(&mut project, "s3", TrimEdge::Start, -5.0));
        assert_eq!(project.shot("s3").unwrap().start, 0.0);
        // A missing MediaFile record leaves the shot untouched.
        let before = project.shot("s5").unwrap().clone();
        assert!(!trim_shot(&mut project, "s5", TrimEdge::End, 2.0));
        assert_eq!(project.shot("s5").unwrap(), &before);
    }

    #[test]
    fn split_shot_splits_included_clip_and_copies_fields() {
        let mut project = sample_project();
        project.shot_mut("s1").unwrap().audio = crate::model::ShotAudio { level: 135, muted: true };
        // Conditions that cannot split: boundary/too-close playheads, disabled, too short,
        // unknown source, unknown id.
        for frame in [-10, 0, 5, 175, 180, 270, 1000] {
            assert_eq!(split_shot(&mut project, "s1", frame), None, "frame {frame}");
        }
        assert_eq!(split_shot(&mut project, "s2", 10), None, "disabled shot");
        assert_eq!(split_shot(&mut project, "s4", 1), None, "shot too short");
        assert_eq!(split_shot(&mut project, "s5", 10), None, "unknown source");
        assert_eq!(split_shot(&mut project, "nope", 60), None);
        assert_eq!(project.shots.len(), 5, "failed splits change nothing");

        // Split s1 (timeline 0..180, source 120..300) 60 frames in.
        let right_id = split_shot(&mut project, "s1", 60).expect("split at frame 60");
        assert_eq!(right_id, "s100");
        let ids: Vec<&str> = project.shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s1", "s100", "s2", "s3", "s4", "s5"]);

        let left = project.shot("s1").unwrap();
        assert_eq!((left.start, left.end), (2.0, 3.0));
        assert_eq!((left.detected_in, left.detected_out), (2.0, 3.0));
        assert_eq!(left.profile, None);
        assert_eq!(left.kind, ShotKind::KnockedDown);
        assert_eq!(left.reason, "Reason s1");
        assert_eq!(left.score, 0.9);
        assert!(left.enabled);
        assert_eq!(left.detected_enabled, Some(true));
        assert!(!left.manual);

        let right = project.shot(&right_id).unwrap();
        assert_eq!(right.audio, left.audio);
        assert_eq!(right.audio.level, 135);
        assert_eq!(right.source, "f1");
        assert_eq!((right.start, right.end), (3.0, 5.0));
        assert_eq!((right.detected_in, right.detected_out), (3.0, 5.0));
        assert_eq!(right.profile, None);
        assert_eq!(right.kind, left.kind);
        assert_eq!(right.reason, left.reason);
        assert_eq!(right.score, left.score);
        assert_eq!(right.enabled, left.enabled);
        assert_eq!(right.detected_enabled, left.detected_enabled);
        assert_eq!(right.manual, left.manual);

        // Layout: 60 + 120 frames, same total, s3 keeps its timeline position 180..270.
        let layout = TimelineLayout::from_project(&project);
        let clips: Vec<(&str, i64, i64)> = layout
            .clips
            .iter()
            .map(|clip| (clip.shot_id.as_str(), clip.start_frame, clip.frames))
            .collect();
        assert_eq!(
            clips,
            vec![("s1", 0, 60), ("s100", 60, 120), ("s3", 180, 90)]
        );
        assert_eq!(layout.total_frames, 270);
        let right_clip = &layout.clips[1];
        assert_eq!(
            (right_clip.source_in_frame, right_clip.source_out_frame),
            (180, 300)
        );
        assert_eq!(right_clip.shot_index, 1);

        // The right half can be split again: 3.0..5.0 split at timeline frame 120 -> 4.0.
        let tail_id = split_shot(&mut project, &right_id, 120).expect("split right half");
        assert_eq!(tail_id, "s101");
        let mid = project.shot(&right_id).unwrap();
        assert_eq!((mid.start, mid.end), (3.0, 4.0));
        let tail = project.shot(&tail_id).unwrap();
        assert_eq!((tail.start, tail.end), (4.0, 5.0));
        assert_eq!(mid.profile, None);
        assert_eq!(tail.profile, None);
        let layout = TimelineLayout::from_project(&project);
        let frames: Vec<i64> = layout.clips.iter().map(|clip| clip.frames).collect();
        assert_eq!(frames, vec![60, 60, 60, 90]);
        assert_eq!(layout.total_frames, 270);
    }

    #[test]
    fn split_shot_bounds_detected_ranges_to_each_half() {
        // Detected range crosses the split: left keeps the real intersection, while the tiny
        // right intersection (0.05 s < MIN_SHOT_SECONDS) falls back to the right half's range.
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        let idx = add_shot(&mut project, "x", "f1", 2.0, 5.0);
        project.shots[idx].detected_in = 2.0;
        project.shots[idx].detected_out = 3.05;
        let right_id = split_shot(&mut project, "x", 60).expect("split");
        let left = project.shot("x").unwrap();
        assert_eq!((left.start, left.end), (2.0, 3.0));
        assert_eq!((left.detected_in, left.detected_out), (2.0, 3.0));
        let right = project.shot(&right_id).unwrap();
        assert_eq!((right.start, right.end), (3.0, 5.0));
        assert_eq!((right.detected_in, right.detected_out), (3.0, 5.0));

        // Detected range only in the right half: the left intersection is empty and falls back
        // to the left half's own range; the right keeps the detected intersection.
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        let idx = add_shot(&mut project, "y", "f1", 2.0, 5.0);
        project.shots[idx].detected_in = 4.5;
        project.shots[idx].detected_out = 5.0;
        let right_id = split_shot(&mut project, "y", 60).expect("split");
        let left = project.shot("y").unwrap();
        assert_eq!((left.detected_in, left.detected_out), (2.0, 3.0));
        let right = project.shot(&right_id).unwrap();
        assert_eq!((right.detected_in, right.detected_out), (4.5, 5.0));
    }

    #[test]
    fn split_shot_requires_both_halves_to_remain_included_for_unaligned_ranges() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        // Source range starts off the 60 fps grid: 2.004 s -> source frame 120.
        add_shot(&mut project, "u", "f1", 2.004, 5.0);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips[0].source_in_frame, 120);
        assert_eq!(layout.clips[0].frames, 180);

        // 6 frames in, the split time is frame 126 = 2.1 s, leaving only 0.096 s on the left,
        // which would drop below MIN_SHOT_SECONDS and vanish from the timeline: refused.
        assert_eq!(split_shot(&mut project, "u", 6), None);
        // 7 frames in (2.116666... s) keeps both halves at least 0.1 s and included.
        let right_id = split_shot(&mut project, "u", 7).expect("split at 7 frames");
        let left = project.shot("u").unwrap();
        let right = project.shot(&right_id).unwrap();
        assert!((left.start - 2.004).abs() < 1e-12);
        assert!((left.end - 127.0 / 60.0).abs() < 1e-12);
        assert!((right.start - 127.0 / 60.0).abs() < 1e-12);
        assert_eq!(right.end, 5.0);
        let layout = TimelineLayout::from_project(&project);
        let frames: Vec<i64> = layout.clips.iter().map(|clip| clip.frames).collect();
        assert_eq!(frames, vec![7, 173]);
        assert_eq!(layout.total_frames, 180);
        let sources: Vec<(i64, i64)> = layout
            .clips
            .iter()
            .map(|clip| (clip.source_in_frame, clip.source_out_frame))
            .collect();
        assert_eq!(sources, vec![(120, 127), (127, 300)]);
    }

    #[test]
    fn remove_from_timeline_disables_shot_and_keeps_it_in_list() {
        let mut project = sample_project();
        assert_eq!(TimelineLayout::from_project(&project).clips.len(), 2);
        assert!(remove_from_timeline(&mut project, "s1"));
        assert!(!project.shot("s1").unwrap().enabled);
        assert!(project.shot("s1").is_some());
        assert_eq!(project.shots.len(), 5);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips.len(), 1);
        assert_eq!(layout.clips[0].shot_id, "s3");
        assert_eq!(layout.clips[0].start_frame, 0);
        assert_eq!(layout.total_frames, 90);
        // Already disabled or unknown shots report false.
        assert!(!remove_from_timeline(&mut project, "s1"));
        assert!(!remove_from_timeline(&mut project, "s2"));
        assert!(!remove_from_timeline(&mut project, "nope"));
        // Re-enabling brings it back at its project-list position.
        project.shot_mut("s1").unwrap().enabled = true;
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips.len(), 2);
        assert_eq!(layout.clips[0].shot_id, "s1");
        assert_eq!(layout.clips[0].frames, 180);
        assert_eq!(layout.clips[1].start_frame, 180);
    }

    #[test]
    fn reorder_included_shot_moves_between_included_slots_and_keeps_other_slots() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "a", "f1", 0.0, 1.0);
        let d1 = add_shot(&mut project, "d1", "f1", 1.0, 2.0);
        project.shots[d1].enabled = false;
        add_shot(&mut project, "b", "f1", 2.0, 3.0);
        add_shot(&mut project, "c", "f1", 3.0, 4.0);
        let d2 = add_shot(&mut project, "d2", "f1", 4.0, 5.0);
        project.shots[d2].enabled = false;
        let ids = |project: &Project| -> Vec<String> {
            project.shots.iter().map(|shot| shot.id.clone()).collect()
        };
        let included = |project: &Project| -> Vec<String> {
            project
                .included_shots()
                .iter()
                .map(|shot| shot.id.clone())
                .collect()
        };
        assert_eq!(ids(&project), vec!["a", "d1", "b", "c", "d2"]);
        assert_eq!(included(&project), vec!["a", "b", "c"]);

        // Move the first included shot to the last included index (clamped to 2).
        assert!(reorder_included_shot(&mut project, "a", 99));
        assert_eq!(ids(&project), vec!["b", "d1", "c", "a", "d2"]);
        assert_eq!(included(&project), vec!["b", "c", "a"]);
        let layout = TimelineLayout::from_project(&project);
        let order: Vec<&str> = layout.clips.iter().map(|c| c.shot_id.as_str()).collect();
        assert_eq!(order, vec!["b", "c", "a"]);
        // The disabled shots kept their exact list slots (indices 1 and 4).
        assert_eq!(project.shots[1].id, "d1");
        assert_eq!(project.shots[4].id, "d2");

        // Move the last included shot (a) into the middle (target index 1).
        assert!(reorder_included_shot(&mut project, "a", 1));
        assert_eq!(ids(&project), vec!["b", "d1", "a", "c", "d2"]);
        assert_eq!(included(&project), vec!["b", "a", "c"]);

        // Move the first included shot (b) to target 2.
        assert!(reorder_included_shot(&mut project, "b", 2));
        assert_eq!(ids(&project), vec!["a", "d1", "c", "b", "d2"]);
        assert_eq!(included(&project), vec!["a", "c", "b"]);

        // No-op when already at the target index (also after clamping), or not included/unknown.
        assert!(!reorder_included_shot(&mut project, "a", 0));
        assert!(!reorder_included_shot(&mut project, "b", 2));
        assert!(!reorder_included_shot(&mut project, "b", 99));
        assert!(!reorder_included_shot(&mut project, "d1", 0));
        assert!(!reorder_included_shot(&mut project, "nope", 0));
        assert_eq!(ids(&project), vec!["a", "d1", "c", "b", "d2"]);
    }

    #[test]
    fn reorder_included_shot_skips_other_non_included_shots() {
        let mut project = sample_project();
        // Included: s1 (slot 0), s3 (slot 2). s2 disabled, s4 too short, s5 unknown source.
        let ids = |project: &Project| -> Vec<String> {
            project.shots.iter().map(|shot| shot.id.clone()).collect()
        };
        assert!(reorder_included_shot(&mut project, "s1", 1));
        assert_eq!(ids(&project), vec!["s3", "s2", "s1", "s4", "s5"]);
        assert_eq!(
            project
                .included_shots()
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s3", "s1"]
        );
        assert_eq!(project.shots[1].id, "s2");
        assert_eq!(project.shots[3].id, "s4");
        assert_eq!(project.shots[4].id, "s5");
        // Moving a too-short or unknown-source shot is refused.
        assert!(!reorder_included_shot(&mut project, "s4", 0));
        assert!(!reorder_included_shot(&mut project, "s5", 0));
        assert!(!reorder_included_shot(&mut project, "nope", 0));
    }

    #[test]
    fn song_offset_helpers_clamp_negative_and_non_finite_values() {
        let mut project = Project::default();
        assert_eq!(song_offset(&project), 0.0);
        assert_eq!(set_song_offset(&mut project, 5.0), 0.0);
        assert!(project.music.is_none());

        project.music = Some(MusicRef {
            path: PathBuf::from("song.mp3"),
            title: "Song".into(),
            duration: 12.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        assert_eq!(song_offset(&project), 0.0);
        assert_eq!(set_song_offset(&mut project, 4.5), 4.5);
        assert_eq!(song_offset(&project), 4.5);
        assert_eq!(project.music.as_ref().unwrap().offset, 4.5);
        // Above the song duration clamps to the duration.
        assert_eq!(set_song_offset(&mut project, 99.0), 12.0);
        assert_eq!(project.music.as_ref().unwrap().offset, 12.0);
        // Negative, NaN, and infinities clamp to 0.
        for bad in [-3.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            project.music.as_mut().unwrap().offset = 6.0;
            assert_eq!(set_song_offset(&mut project, bad), 0.0, "{bad}");
            assert_eq!(song_offset(&project), 0.0);
        }
        // A raw offset written elsewhere is still reported clamped.
        project.music.as_mut().unwrap().offset = 50.0;
        assert_eq!(song_offset(&project), 12.0);
        project.music.as_mut().unwrap().offset = f64::NAN;
        assert_eq!(song_offset(&project), 0.0);
    }

    fn three_clip_project() -> Project {
        // Three included 2 s clips (120 frames each) from 0..2, 2..4, 4..6 of f1, plus a
        // disabled fourth shot.
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "a", "f1", 0.0, 2.0);
        add_shot(&mut project, "b", "f1", 2.0, 4.0);
        add_shot(&mut project, "c", "f1", 4.0, 6.0);
        let disabled = add_shot(&mut project, "d", "f1", 6.0, 8.0);
        project.shots[disabled].enabled = false;
        project.shots[0].detected_in = 0.5;
        project.shots[0].detected_out = 2.0;
        project.shots[1].detected_in = 2.0;
        project.shots[1].detected_out = 4.0;
        project.shots[2].detected_in = 4.0;
        project.shots[2].detected_out = 5.5;
        project
    }

    fn song_music(duration: f64, offset: f64, markers: &[f64]) -> MusicRef {
        MusicRef {
            path: PathBuf::from("C:/does/not/exist/song.mp3"),
            title: "Song".into(),
            duration,
            offset,
            end: None,
            beat_markers: markers.to_vec(),
            source_url: None,
        }
    }

    fn marker_project(total_seconds: f64) -> Project {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 30.0);
        add_shot(&mut project, "s1", "f1", 0.0, total_seconds);
        project.music = Some(song_music(10.0, 2.0, &[]));
        project
    }

    #[test]
    fn trim_edge_at_frame_trims_to_interior_playhead_and_rejects_boundaries() {
        // sample_project: s1 0..180 (source 2.0..5.0), s3 180..270 (source 1.0..2.5).
        let mut project = sample_project();
        // Start here at timeline frame 60 of s1 -> source 3.0; end stays 5.0; s3 ripples left.
        assert!(trim_edge_at_frame(&mut project, "s1", TrimEdge::Start, 60));
        let s1 = project.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (3.0, 5.0));
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.total_frames, 210);
        assert_eq!(layout.clips[0].frames, 120);
        assert_eq!(layout.clips[1].start_frame, 120);
        assert_eq!(layout.clips[1].frames, 90);

        // End here at timeline frame 30 of s1 (now 0..120) -> source 3.5; start stays 3.0.
        assert!(trim_edge_at_frame(&mut project, "s1", TrimEdge::End, 30));
        let s1 = project.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (3.0, 3.5));
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips[0].frames, 30);
        assert_eq!(layout.clips[1].start_frame, 30);
        assert_eq!(layout.total_frames, 120);

        // Boundaries, frames within MIN_SHOT_FRAMES of an edge, frames in another clip and
        // out-of-range frames are rejected without changing anything.
        let mut fresh = sample_project();
        let before = fresh.clone();
        for frame in [
            i64::MIN,
            -10,
            0,
            5,
            175,
            179,
            180,
            181,
            269,
            270,
            999,
            i64::MAX,
        ] {
            assert!(
                !trim_edge_at_frame(&mut fresh, "s1", TrimEdge::Start, frame),
                "start {frame}"
            );
            assert!(
                !trim_edge_at_frame(&mut fresh, "s1", TrimEdge::End, frame),
                "end {frame}"
            );
        }
        // Disabled (s2), too-short (s4), unknown source (s5) and unknown ids are not clips.
        assert!(!trim_edge_at_frame(&mut fresh, "s2", TrimEdge::Start, 180));
        assert!(!trim_edge_at_frame(&mut fresh, "s4", TrimEdge::Start, 0));
        assert!(!trim_edge_at_frame(&mut fresh, "s5", TrimEdge::Start, 6));
        assert!(!trim_edge_at_frame(&mut fresh, "nope", TrimEdge::End, 60));
        assert_eq!(fresh.shots, before.shots);

        // The closest valid interior frames (exactly MIN_SHOT_FRAMES from the edge) work.
        assert!(trim_edge_at_frame(
            &mut fresh,
            "s1",
            TrimEdge::Start,
            MIN_SHOT_FRAMES
        ));
        let s1 = fresh.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (2.1, 5.0));

        let mut fresh_end = sample_project();
        assert!(trim_edge_at_frame(
            &mut fresh_end,
            "s1",
            TrimEdge::End,
            180 - MIN_SHOT_FRAMES
        ));
        let s1 = fresh_end.shot("s1").unwrap();
        assert_eq!((s1.start, s1.end), (2.0, 4.9));

        // Start here on the second clip (s3 starts at timeline frame 180): source 1.1.
        let mut fresh_s3 = sample_project();
        assert!(trim_edge_at_frame(
            &mut fresh_s3,
            "s3",
            TrimEdge::Start,
            180 + MIN_SHOT_FRAMES
        ));
        let s3 = fresh_s3.shot("s3").unwrap();
        assert_eq!((s3.start, s3.end), (1.1, 2.5));
        let original_s1 = sample_project().shots[0].clone();
        assert_eq!(fresh_s3.shots[0], original_s1);
    }

    #[test]
    fn duplicate_included_shot_inserts_adjacent_copy_with_user_edit_fields() {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "a", "f1", 0.0, 1.0);
        let d1 = add_shot(&mut project, "d1", "f1", 1.0, 2.0);
        project.shots[d1].enabled = false;
        let b = add_shot(&mut project, "b", "f1", 2.0, 3.0);
        project.shots[b].detected_in = 2.2;
        project.shots[b].detected_out = 2.8;
        project.shots[b].manual = true;
        project.shots[b].detected_enabled = Some(false);
        project.shots[b].kind = ShotKind::Manual;
        project.shots[b].reason = "Manual clip".into();
        project.shots[b].score = 0.5;
        project.shots[b].audio.level = 42;
        add_shot(&mut project, "c", "f1", 3.0, 4.0);

        // b is included and sits after the disabled d1 in the project list.
        let new_id = duplicate_included_shot(&mut project, "b").expect("duplicate b");
        assert_eq!(new_id, "s100");
        let ids: Vec<&str> = project.shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "d1", "b", "s100", "c"]);
        let copy = project.shot(&new_id).unwrap();
        let original = project.shot("b").unwrap();
        assert_eq!(copy.audio, original.audio);
        assert_eq!(copy.source, original.source);
        assert_eq!((copy.start, copy.end), (2.0, 3.0));
        assert_eq!((copy.detected_in, copy.detected_out), (2.2, 2.8));
        assert_eq!(copy.kind, ShotKind::Manual);
        assert_eq!(copy.reason, "Manual clip");
        assert_eq!(copy.score, 0.5);
        assert!(copy.enabled);
        assert_eq!(copy.detected_enabled, Some(false));
        assert!(copy.manual);
        assert_eq!(copy.profile, None);
        // Original keeps its own profile and detected_enabled.
        assert_eq!(original.profile.as_deref(), Some("test@1"));
        assert_eq!(original.detected_enabled, Some(false));

        let layout = TimelineLayout::from_project(&project);
        assert_eq!(
            layout
                .clips
                .iter()
                .map(|clip| clip.shot_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "s100", "c"]
        );
        assert_eq!(
            layout
                .clips
                .iter()
                .map(|clip| (clip.start_frame, clip.end_frame))
                .collect::<Vec<_>>(),
            vec![(0, 60), (60, 120), (120, 180), (180, 240)]
        );
        assert_eq!(layout.total_frames, 240);

        // Detected range outside the duplicate's own range falls back to the range itself.
        project.shot_mut("a").unwrap().detected_in = 5.0;
        project.shot_mut("a").unwrap().detected_out = 5.05;
        let copy_a = duplicate_included_shot(&mut project, "a").expect("duplicate a");
        let copy = project.shot(&copy_a).unwrap();
        assert_eq!((copy.start, copy.end), (0.0, 1.0));
        assert_eq!((copy.detected_in, copy.detected_out), (0.0, 1.0));
        assert_eq!(copy.profile, None);

        // Excluded/unknown shots cannot be duplicated.
        assert_eq!(duplicate_included_shot(&mut project, "d1"), None);
        assert_eq!(duplicate_included_shot(&mut project, "nope"), None);
        let mut short = sample_project();
        assert_eq!(duplicate_included_shot(&mut short, "s4"), None);
        assert_eq!(duplicate_included_shot(&mut short, "s5"), None);
    }

    #[test]
    fn remove_timeline_range_trims_head_tail_and_disables_full_clips() {
        let mut project = three_clip_project();
        let before_b = project.shot("b").unwrap().clone();
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 360);
        // Remove timeline frames [60, 300): tail of a, all of b, head of c.
        assert!(remove_timeline_range(&mut project, 60, 300));
        let a = project.shot("a").unwrap();
        let b = project.shot("b").unwrap();
        let c = project.shot("c").unwrap();
        assert_eq!((a.start, a.end), (0.0, 1.0));
        assert_eq!((a.detected_in, a.detected_out), (0.5, 1.0));
        assert_eq!(a.profile, None);
        assert!(!b.enabled);
        assert_eq!((b.start, b.end), (before_b.start, before_b.end));
        assert_eq!(
            (b.detected_in, b.detected_out),
            (before_b.detected_in, before_b.detected_out)
        );
        assert_eq!(b.detected_enabled, Some(true));
        assert_eq!(b.profile, before_b.profile);
        assert_eq!(b.kind, before_b.kind);
        assert_eq!(b.reason, before_b.reason);
        assert_eq!(b.source, before_b.source);
        assert_eq!((c.start, c.end), (5.0, 6.0));
        assert_eq!((c.detected_in, c.detected_out), (5.0, 5.5));
        assert_eq!(c.profile, None);
        // Disabled shot d is excluded and untouched.
        let d = project.shot("d").unwrap();
        assert!(!d.enabled);
        assert_eq!((d.start, d.end), (6.0, 8.0));
        assert_eq!(d.profile.as_deref(), Some("test@1"));

        let layout = TimelineLayout::from_project(&project);
        assert_eq!(
            layout
                .clips
                .iter()
                .map(|clip| clip.shot_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "c"]
        );
        assert_eq!(
            layout
                .clips
                .iter()
                .map(|clip| (clip.start_frame, clip.source_in_frame, clip.frames))
                .collect::<Vec<_>>(),
            vec![(0, 0, 60), (60, 300, 60)]
        );
        assert_eq!(layout.total_frames, 120);
        assert_eq!(layout.total_frames, 360 - 240);

        // Empty or out-of-range selections are no-ops.
        let snapshot = project.clone();
        assert!(!remove_timeline_range(&mut project, 50, 50));
        assert!(!remove_timeline_range(&mut project, 50, 10));
        assert!(!remove_timeline_range(&mut project, 120, 200));
        assert!(!remove_timeline_range(&mut project, -50, 0));
        assert_eq!(project, snapshot);
    }

    #[test]
    fn remove_timeline_range_inside_one_clip_splits_into_contiguous_halves() {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        let index = add_shot(&mut project, "s", "f1", 0.0, 6.0);
        project.shots[index].detected_in = 0.5;
        project.shots[index].detected_out = 5.5;
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 360);

        // Remove timeline 2.0..4.0 s (frames 120..240) strictly inside the 6 s clip.
        assert!(remove_timeline_range(&mut project, 120, 240));
        let ids: Vec<&str> = project.shots.iter().map(|shot| shot.id.as_str()).collect();
        assert_eq!(ids, vec!["s", "s100"]);
        let left = project.shot("s").unwrap();
        let right = project.shot("s100").unwrap();
        assert_eq!((left.start, left.end), (0.0, 2.0));
        assert_eq!((left.detected_in, left.detected_out), (0.5, 2.0));
        assert_eq!(left.profile, None);
        assert!(left.enabled);
        assert_eq!((right.start, right.end), (4.0, 6.0));
        assert_eq!((right.detected_in, right.detected_out), (4.0, 5.5));
        assert_eq!(right.profile, None);
        assert!(right.enabled);
        assert_eq!(right.source, "f1");
        assert_eq!(right.kind, left.kind);
        assert_eq!(right.reason, left.reason);
        assert_eq!(right.score, left.score);
        assert_eq!(right.detected_enabled, left.detected_enabled);
        assert_eq!(right.manual, left.manual);

        let layout = TimelineLayout::from_project(&project);
        assert_eq!(layout.clips.len(), 2);
        assert_eq!(
            (layout.clips[0].start_frame, layout.clips[0].end_frame),
            (0, 120)
        );
        assert_eq!(
            (layout.clips[1].start_frame, layout.clips[1].end_frame),
            (120, 240)
        );
        assert_eq!(
            layout.clips[0].end_frame, layout.clips[1].start_frame,
            "split halves are contiguous with no gap"
        );
        assert_eq!(
            (
                layout.clips[0].source_in_frame,
                layout.clips[0].source_out_frame
            ),
            (0, 120)
        );
        assert_eq!(
            (
                layout.clips[1].source_in_frame,
                layout.clips[1].source_out_frame
            ),
            (240, 360)
        );
        assert_eq!(layout.total_frames, 240);
        assert_eq!(layout.total_frames, 360 - 120);

        // Detected intersection empty on a side falls back to that side's own range.
        let mut fallback = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut fallback, "f1", 20.0);
        let index = add_shot(&mut fallback, "s", "f1", 0.0, 6.0);
        fallback.shots[index].detected_in = 2.2;
        fallback.shots[index].detected_out = 2.8;
        assert!(remove_timeline_range(&mut fallback, 120, 240));
        let left = fallback.shot("s").unwrap();
        let right = fallback.shot("s100").unwrap();
        assert_eq!((left.detected_in, left.detected_out), (0.0, 2.0));
        assert_eq!((right.detected_in, right.detected_out), (4.0, 6.0));
    }

    #[test]
    fn remove_timeline_range_collapses_tiny_sides_to_trim_or_disable() {
        // Only the right side survives: left_keep 5 < MIN_SHOT_FRAMES -> head trim at frame 120.
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s", "f1", 0.0, 6.0);
        assert!(remove_timeline_range(&mut project, 5, 120));
        assert_eq!(
            project.shots.len(),
            1,
            "no split when the left side is too short"
        );
        let shot = project.shot("s").unwrap();
        assert_eq!((shot.start, shot.end), (2.0, 6.0));
        assert_eq!((shot.detected_in, shot.detected_out), (2.0, 6.0));
        assert_eq!(shot.profile, None);
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 240);

        // Only the left side survives: right_keep 5 < MIN_SHOT_FRAMES -> tail trim at frame 240.
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s", "f1", 0.0, 6.0);
        assert!(remove_timeline_range(&mut project, 240, 355));
        assert_eq!(project.shots.len(), 1);
        let shot = project.shot("s").unwrap();
        assert_eq!((shot.start, shot.end), (0.0, 4.0));
        assert_eq!(shot.profile, None);
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 240);

        // Neither side survives on a 12-frame clip (left 3 frames, right 3 frames) -> disable.
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s", "f1", 0.0, 0.2);
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 12);
        assert!(remove_timeline_range(&mut project, 3, 9));
        assert!(!project.shot("s").unwrap().enabled);
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 0);

        // Head covered with a too-short right side disables the whole shot (fields untouched).
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s", "f1", 0.0, 2.0);
        assert!(remove_timeline_range(&mut project, 0, 118));
        let shot = project.shot("s").unwrap();
        assert!(!shot.enabled);
        assert_eq!((shot.start, shot.end), (0.0, 2.0));
        assert_eq!(shot.profile.as_deref(), Some("test@1"));

        // Tail covered with a too-short left side disables the whole shot.
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s", "f1", 0.0, 2.0);
        assert!(remove_timeline_range(&mut project, 5, 120));
        let shot = project.shot("s").unwrap();
        assert!(!shot.enabled);
        assert_eq!((shot.start, shot.end), (0.0, 2.0));
    }

    #[test]
    fn remove_timeline_range_checks_source_duration_for_unaligned_clips() {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        // Starts off the 60 fps grid: source frame 120 (2.0 s), 60 frames (2.004..3.004).
        add_shot(&mut project, "u", "f1", 2.004, 3.004);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(
            (layout.clips[0].source_in_frame, layout.clips[0].frames),
            (120, 60)
        );
        // Removing frames [6, 30): left_keep = 6 frames passes the frame check, but its real
        // source span [2.004, 2.1] is 0.096 s < MIN_SHOT_SECONDS, so only the right side
        // survives -> head trim to source frame 150/60 = 2.5.
        assert!(remove_timeline_range(&mut project, 6, 30));
        assert_eq!(project.shots.len(), 1, "left side too short in source time");
        let shot = project.shot("u").unwrap();
        assert!((shot.start - 2.5).abs() < 1e-12, "{}", shot.start);
        assert!((shot.end - 3.004).abs() < 1e-12, "{}", shot.end);
        assert_eq!(shot.profile, None);
        let layout = TimelineLayout::from_project(&project);
        assert_eq!(
            (layout.clips[0].source_in_frame, layout.clips[0].frames),
            (150, 30)
        );
    }

    #[test]
    fn remove_timeline_range_full_span_disables_included_and_keeps_excluded() {
        let mut project = sample_project();
        let before = project.clone();
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 270);
        // Out-of-bounds ranges clamp to the whole timeline.
        assert!(remove_timeline_range(&mut project, -100, 9999));
        for id in ["s1", "s3"] {
            let shot = project.shot(id).unwrap();
            assert!(!shot.enabled, "{id}");
            let old = before.shot(id).unwrap();
            assert_eq!(shot.start, old.start);
            assert_eq!(shot.end, old.end);
            assert_eq!(shot.detected_in, old.detected_in);
            assert_eq!(shot.detected_out, old.detected_out);
            assert_eq!(shot.detected_enabled, old.detected_enabled);
            assert_eq!(shot.profile, old.profile);
        }
        // Excluded shots are untouched: disabled s2, too-short s4, unknown-source s5.
        for id in ["s2", "s4", "s5"] {
            assert_eq!(project.shot(id).unwrap(), before.shot(id).unwrap(), "{id}");
        }
        let ids: Vec<&str> = project.shots.iter().map(|s| s.id.as_str()).collect();
        let old_ids: Vec<&str> = before.shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, old_ids);
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 0);
        assert!(!remove_timeline_range(&mut project, 0, 10));

        // Re-enabling recovers the original clips and ranges.
        for shot in &mut project.shots {
            if matches!(shot.id.as_str(), "s1" | "s3") {
                shot.enabled = true;
            }
        }
        assert_eq!(TimelineLayout::from_project(&project).total_frames, 270);
        assert_eq!(project.shot("s1").unwrap(), before.shot("s1").unwrap());
        assert_eq!(project.shot("s3").unwrap(), before.shot("s3").unwrap());

        // Range covering only the first clip disables it and the rest packs from frame 0.
        let mut partial = sample_project();
        assert!(remove_timeline_range(&mut partial, 0, 180));
        assert!(!partial.shot("s1").unwrap().enabled);
        assert!(partial.shot("s3").unwrap().enabled);
        let layout = TimelineLayout::from_project(&partial);
        assert_eq!(layout.clips.len(), 1);
        assert_eq!(layout.clips[0].shot_id, "s3");
        assert_eq!((layout.clips[0].start_frame, layout.total_frames), (0, 90));
    }

    #[test]
    fn normalize_song_markers_clamps_sorts_filters_and_dedups() {
        let mut music = song_music(
            10.0,
            0.0,
            &[
                f64::NAN,
                5.0,
                -1.0,
                2.0,
                2.0 + 0.001,
                f64::INFINITY,
                20.0,
                2.0 + 0.01,
                0.0,
                f64::NEG_INFINITY,
                2.004,
            ],
        );
        normalize_song_markers(&mut music);
        assert_eq!(music.beat_markers, vec![0.0, 2.0, 2.0 + 0.01, 5.0, 10.0]);

        // Non-positive/non-finite duration clamps every marker to 0 and dedups to one.
        for duration in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let mut invalid = song_music(duration, 0.0, &[1.0, -2.0, 3.0, f64::NAN]);
            normalize_song_markers(&mut invalid);
            assert_eq!(invalid.beat_markers, vec![0.0], "duration {duration}");
        }
        let mut empty = song_music(10.0, 0.0, &[f64::NAN, f64::INFINITY]);
        normalize_song_markers(&mut empty);
        assert!(empty.beat_markers.is_empty());
        // Already normalized markers are unchanged.
        let mut stable = song_music(10.0, 0.0, &[1.0, 2.5, 9.0]);
        normalize_song_markers(&mut stable);
        assert_eq!(stable.beat_markers, vec![1.0, 2.5, 9.0]);
    }

    #[test]
    fn add_song_marker_maps_montage_time_sorts_and_rejects_duplicates() {
        // No music: nothing is added.
        let mut no_music = marker_project(4.5);
        no_music.music = None;
        assert_eq!(add_song_marker(&mut no_music, 1.0), None);

        // Empty timeline: nothing is added even with a song.
        let mut empty = Project {
            music: Some(song_music(10.0, 0.0, &[])),
            ..Project::default()
        };
        assert_eq!(add_song_marker(&mut empty, 0.0), None);

        // marker_project(4.5): offset 2.0, song duration 10.0, montage 0..=4.5 s.
        let mut project = marker_project(4.5);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001, 4.5001] {
            assert_eq!(add_song_marker(&mut project, bad), None, "{bad}");
        }
        assert!(project.music.as_ref().unwrap().beat_markers.is_empty());

        // 1.0 s on the timeline -> source 3.0.
        assert_eq!(add_song_marker(&mut project, 1.0), Some(0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers, vec![3.0]);
        // 0.5 s -> source 2.5, inserted before.
        assert_eq!(add_song_marker(&mut project, 0.5), Some(0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers, vec![2.5, 3.0]);
        // 3.0 s -> source 5.0, appended.
        assert_eq!(add_song_marker(&mut project, 3.0), Some(2));
        // Boundary times 0 and 4.5 are accepted -> source 2.0 (first) and 6.5 (last).
        assert_eq!(add_song_marker(&mut project, 0.0), Some(0));
        assert_eq!(add_song_marker(&mut project, 4.5), Some(4));
        assert_eq!(
            project.music.as_ref().unwrap().beat_markers,
            vec![2.0, 2.5, 3.0, 5.0, 6.5]
        );

        // Duplicates within 1/240 s return None and leave the list unchanged.
        let snapshot = project.music.clone();
        assert_eq!(add_song_marker(&mut project, 1.0 + 0.002), None);
        assert_eq!(add_song_marker(&mut project, 0.5 - 0.003), None);
        assert_eq!(project.music, snapshot);

        // Just outside the tolerance inserts a new marker.
        let inserted = add_song_marker(&mut project, 1.0 + 0.005).expect("new marker");
        let markers = &project.music.as_ref().unwrap().beat_markers;
        assert_eq!(inserted, 3);
        assert_eq!(markers[inserted], 3.005);
        assert_eq!(*markers, vec![2.0, 2.5, 3.0, 3.005, 5.0, 6.5]);

        // Unsorted/invalid stored markers are normalized before inserting.
        let mut messy = marker_project(4.5);
        messy.music = Some(song_music(10.0, 2.0, &[6.0, 2.0, f64::NAN]));
        assert_eq!(add_song_marker(&mut messy, 2.0), Some(1)); // source 4.0
        assert_eq!(
            messy.music.as_ref().unwrap().beat_markers,
            vec![2.0, 4.0, 6.0]
        );

        // Source time clamps to the song bounds: a short song ends before the montage does.
        let mut short_song = marker_project(4.5);
        short_song.music = Some(song_music(3.0, 2.0, &[]));
        // offset 2.0 + montage 4.0 = 6.0 clamped to song duration 3.0.
        assert_eq!(add_song_marker(&mut short_song, 4.0), Some(0));
        assert_eq!(short_song.music.as_ref().unwrap().beat_markers, vec![3.0]);
        // offset 2.0 + montage 1.0 = 3.0 is a duplicate of the clamped marker.
        assert_eq!(add_song_marker(&mut short_song, 1.0), None);
        // Earlier montage time inserts before: 0.5 -> 2.5.
        assert_eq!(add_song_marker(&mut short_song, 0.5), Some(0));
        assert_eq!(
            short_song.music.as_ref().unwrap().beat_markers,
            vec![2.5, 3.0]
        );

        // Song duration 0 (unknown) clamps every marker to 0.
        let mut zero_duration = marker_project(4.5);
        zero_duration.music = Some(song_music(0.0, 0.0, &[]));
        assert_eq!(add_song_marker(&mut zero_duration, 1.0), Some(0));
        assert_eq!(
            zero_duration.music.as_ref().unwrap().beat_markers,
            vec![0.0]
        );
        assert_eq!(add_song_marker(&mut zero_duration, 2.0), None);
    }

    #[test]
    fn move_and_remove_song_markers_clamp_and_keep_order() {
        let tol = 1.0 / 240.0;
        let mut project = marker_project(4.5);
        project.music = Some(song_music(10.0, 0.0, &[2.0, 4.0, 6.0]));

        // Move inside the free interval; index stays stable.
        assert!(move_song_marker(&mut project, 1, 5.0));
        assert_eq!(
            project.music.as_ref().unwrap().beat_markers,
            vec![2.0, 5.0, 6.0]
        );
        // Same value -> false.
        assert!(!move_song_marker(&mut project, 1, 5.0));
        // Clamped to neighbors: prev + 1/240 and next - 1/240.
        assert!(move_song_marker(&mut project, 1, 0.0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers[1], 2.0 + tol);
        assert!(move_song_marker(&mut project, 1, 99.0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers[1], 6.0 - tol);
        // First and last markers clamp to [0, duration] instead.
        assert!(move_song_marker(&mut project, 0, -5.0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers[0], 0.0);
        assert!(move_song_marker(&mut project, 2, 99.0));
        assert_eq!(project.music.as_ref().unwrap().beat_markers[2], 10.0);
        assert_eq!(project.music.as_ref().unwrap().beat_markers[1], 6.0 - tol);
        // Clamping to the current value changes nothing.
        assert!(!move_song_marker(&mut project, 2, 50.0));
        assert!(!move_song_marker(&mut project, 0, -50.0));

        // Invalid inputs.
        assert!(!move_song_marker(&mut project, 0, f64::NAN));
        assert!(!move_song_marker(&mut project, 0, f64::INFINITY));
        assert!(!move_song_marker(&mut project, 3, 5.0));
        let mut no_music = marker_project(4.5);
        no_music.music = None;
        assert!(!move_song_marker(&mut no_music, 0, 1.0));

        // Normalized markers move normally and markers clamped to a neighbor stay present.
        let mut messy = marker_project(4.5);
        messy.music = Some(song_music(10.0, 0.0, &[6.0, 2.0, 12.0]));
        normalize_song_markers(messy.music.as_mut().unwrap());
        assert_eq!(
            messy.music.as_ref().unwrap().beat_markers,
            vec![2.0, 6.0, 10.0]
        );
        assert!(move_song_marker(&mut messy, 1, 4.0));
        assert_eq!(
            messy.music.as_ref().unwrap().beat_markers,
            vec![2.0, 4.0, 10.0]
        );
        // Neighbor-clamped markers survive a later normalize pass.
        assert!(move_song_marker(&mut messy, 1, 99.0));
        normalize_song_markers(messy.music.as_mut().unwrap());
        assert_eq!(
            messy.music.as_ref().unwrap().beat_markers,
            vec![2.0, 10.0 - tol, 10.0]
        );

        // Remove keeps the remaining order and index stability.
        let mut marks = marker_project(4.5);
        marks.music = Some(song_music(10.0, 0.0, &[1.0, 2.0, 3.0]));
        assert!(remove_song_marker(&mut marks, 1));
        assert_eq!(marks.music.as_ref().unwrap().beat_markers, vec![1.0, 3.0]);
        assert!(!remove_song_marker(&mut marks, 2));
        assert!(remove_song_marker(&mut marks, 0));
        assert_eq!(marks.music.as_ref().unwrap().beat_markers, vec![3.0]);
        let mut no_music = marker_project(4.5);
        no_music.music = None;
        assert!(!remove_song_marker(&mut no_music, 0));
    }

    #[test]
    fn song_marker_montage_time_slip_and_nearest() {
        let mut project = marker_project(4.5);
        project.music = Some(song_music(10.0, 2.0, &[2.5, 5.0, 5.5]));
        // Montage times = marker source - effective offset(2.0) = 0.5, 3.0, 3.5.
        assert_eq!(song_marker_montage_time(&project, 0), Some(0.5));
        assert_eq!(song_marker_montage_time(&project, 1), Some(3.0));
        assert_eq!(song_marker_montage_time(&project, 2), Some(3.5));
        assert_eq!(song_marker_montage_time(&project, 3), None);
        let mut no_music = marker_project(4.5);
        no_music.music = None;
        assert_eq!(song_marker_montage_time(&no_music, 0), None);

        // Nearest: inclusive max distance, ties pick the lower index.
        assert_eq!(nearest_song_marker(&project, 0.5, 0.0), Some(0));
        assert_eq!(nearest_song_marker(&project, 1.7, 1.2), Some(0));
        assert_eq!(nearest_song_marker(&project, 1.7, 1.199), None);
        // Exact tie between index 0 (0.5) and index 1 (3.0) at 1.75 -> lower index.
        assert_eq!(nearest_song_marker(&project, 1.75, 1.25), Some(0));
        // Exact tie between index 1 (3.0) and index 2 (3.5) at 3.25 -> lower index 1.
        assert_eq!(nearest_song_marker(&project, 3.25, 0.25), Some(1));
        assert_eq!(nearest_song_marker(&project, 2.6, 0.5), Some(1));
        assert_eq!(nearest_song_marker(&project, 99.0, 5.0), None);
        assert_eq!(nearest_song_marker(&project, f64::NAN, 1.0), None);
        assert_eq!(nearest_song_marker(&project, 0.5, -0.1), None);
        assert_eq!(nearest_song_marker(&project, 0.5, f64::INFINITY), None);
        assert_eq!(nearest_song_marker(&no_music, 0.5, 1.0), None);
        let mut empty_markers = marker_project(4.5);
        empty_markers.music = Some(song_music(10.0, 2.0, &[]));
        assert_eq!(nearest_song_marker(&empty_markers, 1.0, 5.0), None);

        // Slip moves only the song offset so the marker lands at the target montage time.
        assert_eq!(slip_song_marker_to(&mut project, 1, 1.0), Some(4.0)); // 5.0 - 1.0
        assert_eq!(project.music.as_ref().unwrap().offset, 4.0);
        assert_eq!(
            project.music.as_ref().unwrap().beat_markers,
            vec![2.5, 5.0, 5.5],
            "slip never modifies marker source times"
        );
        assert_eq!(song_marker_montage_time(&project, 1), Some(1.0)); // 5.0 - 4.0
        // Offset clamps at 0 (target after the marker) and at the song duration.
        assert_eq!(slip_song_marker_to(&mut project, 1, 8.0), Some(0.0));
        assert_eq!(project.music.as_ref().unwrap().offset, 0.0);
        assert_eq!(song_marker_montage_time(&project, 1), Some(5.0));
        assert_eq!(slip_song_marker_to(&mut project, 1, -20.0), Some(10.0));
        assert_eq!(project.music.as_ref().unwrap().offset, 10.0);
        assert_eq!(song_marker_montage_time(&project, 1), Some(-5.0));
        assert_eq!(
            project.music.as_ref().unwrap().beat_markers,
            vec![2.5, 5.0, 5.5]
        );
        // Invalid inputs leave the offset untouched.
        assert_eq!(slip_song_marker_to(&mut project, 1, f64::NAN), None);
        assert_eq!(slip_song_marker_to(&mut project, 3, 1.0), None);
        assert_eq!(project.music.as_ref().unwrap().offset, 10.0);
        assert_eq!(slip_song_marker_to(&mut no_music, 0, 1.0), None);
        assert_eq!(slip_song_marker_to(&mut empty_markers, 0, 1.0), None);
    }

    #[test]
    fn block_move_keeps_every_shot_and_the_group_order() {
        // Deterministic property loop: any order, group and target keep all ids, keep the
        // group together in its original order, and keep the rest in its original order.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..500 {
            let n = 1 + (next() % 12) as usize;
            let mut order: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
            for i in (1..n).rev() {
                let j = (next() as usize) % (i + 1);
                order.swap(i, j);
            }
            let group: Vec<String> = order
                .iter()
                .filter(|_| next() % 3 == 0)
                .cloned()
                .collect();
            if group.is_empty() {
                assert_eq!(move_included_block(&order, &group, 0), order);
                continue;
            }
            let remaining = n - group.len();
            let target = (next() as usize) % (remaining + 1);
            let moved = move_included_block(&order, &group, target);
            assert_eq!(moved.len(), n, "case {case}: no shot lost or duplicated");
            let mut sorted = moved.clone();
            sorted.sort();
            let mut expected = order.clone();
            expected.sort();
            assert_eq!(sorted, expected, "case {case}: same shots");
            let block_before: Vec<&String> =
                order.iter().filter(|id| group.contains(id)).collect();
            let moved_block: Vec<&String> =
                moved.iter().filter(|id| group.contains(id)).collect();
            assert_eq!(
                moved_block, block_before,
                "case {case}: order inside the group unchanged"
            );
            let rest_before: Vec<&String> =
                order.iter().filter(|id| !group.contains(id)).collect();
            let rest_after: Vec<&String> =
                moved.iter().filter(|id| !group.contains(id)).collect();
            assert_eq!(
                rest_after, rest_before,
                "case {case}: order outside the group unchanged"
            );
            let start = moved
                .iter()
                .position(|id| group.contains(id))
                .unwrap();
            assert!(
                moved[start..start + group.len()]
                    .iter()
                    .all(|id| group.contains(id)),
                "case {case}: the group is one block"
            );
            assert!(
                start == target || (target == remaining && start == remaining),
                "case {case}: placed at target"
            );
        }
    }

    #[test]
    fn reorder_included_block_keeps_disabled_slots_and_moves_selected_together() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 60.0);
        for id in ["a", "b", "c", "d", "e"] {
            add_shot(&mut project, id, "f1", 0.0, 1.0);
        }
        project.shots[1].enabled = false; // b is not on the timeline
        let layout = TimelineLayout::from_project(&project);
        let included: Vec<&str> = layout.clips.iter().map(|c| c.shot_id.as_str()).collect();
        assert_eq!(included, vec!["a", "c", "d", "e"]);
        // Move the block [d, a] (timeline order is a, d) to target 2: c, e, a, d.
        let group = vec!["d".to_string(), "a".to_string()];
        assert!(reorder_included_block(&mut project, &group, 2));
        let ids: Vec<&str> = project.shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["c", "b", "e", "a", "d"]);
        // Moving to the same place changes nothing.
        assert!(!reorder_included_block(&mut project, &group, 2));
        assert!(!reorder_included_block(&mut project, &["b".to_string()], 0));
    }
}
