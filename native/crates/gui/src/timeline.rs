//! Montage timeline: pure viewport/hit geometry and state, timeline card rendering, pointer
//! editing (scrub, trim, reorder, song offset, scroll), toolbar actions, cached proxy playback,
//! optional trace instrumentation and the window wheel hook used for zoom/scroll over the canvas.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use borncut_core::format_clock_precise;
use borncut_core::model::{
    ExportSettings,     EventKind, MIN_SHOT_SECONDS, MediaEvent, MediaFile, MusicRef, Project, Shot,
    clamp_range,
};
use borncut_core::seconds_to_frames;
use borncut_core::timeline_edit::{
    self, FRAME_SECONDS, MIN_SHOT_FRAMES, TimelineGeometry, TimelineHit, TimelineLayout,
    TimelineView, TrimEdge, EditKind, EditPoint,
};
use borncut_core::CancelFlag;
use borncut_core::media_prep::PreparedSource;
use borncut_core::timeline_edit::TimelineClip;
use windows_reactor::*;

use crate::wheel::WheelAt;
use crate::playhead::{PlayheadLayout, page_start, tick_delay};
#[cfg(feature = "pointer-probe")]
use crate::pointer::PointerGate;
use crate::pointer::{EditLine, Scene};
use crate::selection;
use crate::rows::{self, canvas_h, card_h, game_h, game_top, song_h, song_top, thumb_h, video_h};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VK_LBUTTON, VK_RBUTTON, VK_SHIFT,
};

use crate::{App, Message, Notice, Screen, Tab};

/// Fixed track-header column inside the canvas and overview time axes.
pub(crate) const HEADER_W: f64 = 200.0;

// Canvas bands (canvas-local pixels, 136 px tall).
pub(crate) const RULER_H: f64 = 28.0;
/// Distinct range-selection lane at the bottom of the ruler, below labels and tick marks.
pub(crate) const RANGE_LANE_H: f64 = 8.0;
pub(crate) const RANGE_LANE_TOP: f64 = RULER_H - RANGE_LANE_H;
pub(crate) const VIDEO_TOP: f64 = 28.0;
/// A press on an edge moves nothing until the pointer has travelled this far.
const DEAD_ZONE_PX: f64 = 3.0;
/// With Shift held one output frame takes this many pixels of pointer travel.
const FINE_PX_PER_FRAME: f64 = 4.0;
/// A trim scrolls the view while the pointer is this close to either end of the track.
const EDGE_SCROLL_PX: f64 = 24.0;
const EDGE_SCROLL_PX_PER_SEC: f64 = 600.0;

// Timeline card and viewport limits.
const CARD_PAD: f64 = 8.0;
const TOOLBAR_H: f64 = 32.0;
const CARD_ROW_GAP: f64 = 8.0;
const FIT_PAD: f64 = 8.0;
const MAX_ZOOM: f64 = 600.0;
/// Main content padding (40) plus timeline card padding (16).
const CANVAS_CHROME: f64 = 56.0;
const MIN_CANVAS_W: f64 = 200.0;

/// The page's side and bottom padding around the editor, which the timeline card sits at the
/// bottom of.
pub(crate) const PAGE_SIDE: f64 = 20.0;
pub(crate) const PAGE_BOTTOM: f64 = 10.0;
/// The canvas's left edge in the window's content.
pub(crate) const CANVAS_LEFT: f64 = PAGE_SIDE + CARD_PAD;

/// The canvas's top below the card's top edge (its 1 px border, padding and toolbar).
pub(crate) fn canvas_top_in_card() -> f64 {
    1.0 + CARD_PAD + TOOLBAR_H + CARD_ROW_GAP
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelAction {
    Zoom,
    Scroll,
    Rows,
}

/// Ctrl, Shift or Alt zooms; Ctrl+Shift changes row heights; a plain or sideways wheel scrolls.
fn wheel_action(ctrl: bool, alt: bool, shift: bool, horizontal: bool) -> WheelAction {
    if horizontal {
        WheelAction::Scroll
    } else if ctrl && shift {
        WheelAction::Rows
    } else if ctrl || alt || shift {
        WheelAction::Zoom
    } else {
        WheelAction::Scroll
    }
}
const ROW_WHEEL_PX: f64 = 8.0;
const REORDER_THRESHOLD_PX: f64 = 4.0;
const SONG_DRAG_THRESHOLD_PX: f64 = 3.0;
const RANGE_DRAG_THRESHOLD_PX: f64 = 2.0;
const SNAP_PX: f64 = 8.0;
/// Hit radius around a manual song beat marker in the song row.
pub(crate) const SONG_MARKER_HIT_PX: f64 = 5.0;
const SONG_DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);
const SONG_DOUBLE_CLICK_PX: f64 = 6.0;
const KNOCK_EPSILON: f64 = 1e-9;
const KNOCK_DEDUPE_SECONDS: f64 = 1e-6;
/// Minimum inset from a clip's visible span edges before a knock tick is drawn (a knock near
/// the cut is already represented by the cut itself).
const KNOCK_EDGE_INSET_PX: f64 = 6.0;
const LEVEL_COALESCE_WINDOW: Duration = Duration::from_millis(600);
const MIN_LABEL_SPACING_PX: f64 = 64.0;
const MIN_LABEL_SPACING_DECIMAL_PX: f64 = 76.0;
const LABEL_CHAR_WIDTH: f64 = 7.0;
const TICK_STEPS: [f64; 16] = [
    0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0, 1800.0,
    3600.0,
];
/// Height of the title strip, and the lowest row that has room for it above a waveform.
const SONG_TITLE_H: f64 = 16.0;
const SONG_TITLE_ROW: f64 = 40.0;
const SONG_TITLE_PAD: f64 = 6.0;
const SONG_TITLE_MIN_W: f64 = 24.0;
/// The lowest bar of audible sound, clear of the 1 px silence line.
/// One 16-bit step.

const PLAY_TICK: Duration = Duration::from_millis(16);

/// Undo/redo snapshot: everything the timeline can edit in memory.
#[derive(Clone, PartialEq)]
pub struct EditSnapshot {
    /// Clips in the project. Removing a clip is undoable, so the list is part of the snapshot.
    pub files: Vec<MediaFile>,
    pub excluded_files: std::collections::BTreeSet<String>,
    pub analyzed_sources: std::collections::BTreeMap<String, (String, u64, u64)>,
    pub group_enabled: borncut_core::model::GameGroups,
    pub events: Vec<MediaEvent>,
    pub shots: Vec<Shot>,
    pub music: Option<MusicRef>,
    pub beat_grid: Option<Arc<borncut_core::beat_sync::SyncedBeatGrid>>,
    /// Every Export setting, levels and mute included.
    pub export: ExportSettings,
    pub name: String,
    /// Clip selection on the Clips page. Filled in by the app; restored with the file list.
    pub selected_files: Vec<String>,
    /// Shot selection on the Shots page. Filled in by the app; restored on undo.
    pub selected_shots: Vec<String>,
}

/// Timeline track under a right-click, remembered for context-menu actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimelineContextTrack {
    Ruler,
    Video,
    GameSound,
    Song,
    #[default]
    Other,
}

/// Right-clicked canvas position, clip and song marker captured before the native context menu
/// opens.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineContextTarget {
    pub x: f64,
    pub y: f64,
    pub time: f64,
    pub shot_id: Option<String>,
    pub marker_index: Option<usize>,
    pub track: TimelineContextTrack,
}

/// Detected knock event placed on the montage timeline through the clip layout.
#[derive(Clone, Debug, PartialEq)]
pub struct KnockMarker {
    pub shot_id: String,
    pub montage_time: f64,
    pub source_time: f64,
}

/// Which timeline menu items are enabled for the current selection/playhead/range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimelineMenuState {
    pub duplicate: bool,
    pub start_here: bool,
    pub end_here: bool,
    pub reset_range: bool,
    pub split: bool,
    pub remove: bool,
    pub clear_range: bool,
    /// Whether the target clip is starred; None without a target.
    pub starred: Option<bool>,
    pub add_beat_marker: bool,
    pub remove_beat_marker: bool,
}

/// Enablement of the two beat-marker menu commands for one menu surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BeatMarkerMenuState {
    pub add: bool,
    pub remove: bool,
}

/// What the Delete key should delete when a song marker is selected (takes priority over clips).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineDeleteTarget {
    SongMarker(usize),
    Clip,
}

/// Last plain song-row press, kept for double-click marker creation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SongPress {
    pub at: Instant,
    pub x: f64,
    pub y: f64,
}

/// What the pointer is hovering in the canvas (time-area local coordinates), used for cursor
/// and hover-highlight cues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineHover {
    None,
    RangeLane,
    Ruler,
    Clip(usize),
    TrimStart(usize),
    TrimEnd(usize),
    /// The cut after the clip.
    Roll(usize),
    Song,
    /// The head and tail handles of the song.
    SongStart,
    SongEnd,
}

/// Grab areas `(left, right)` of the song's two ends, in track pixels; `None` when off screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SongEdges {
    pub head: Option<(f64, f64)>,
    pub tail: Option<(f64, f64)>,
}

impl SongEdges {
    /// `Some(true)` over the tail, `Some(false)` over the head.
    pub(crate) fn at(&self, x: f64) -> Option<bool> {
        let inside = |zone: Option<(f64, f64)>| zone.is_some_and(|(l, r)| (l..=r).contains(&x));
        if inside(self.tail) {
            Some(true)
        } else if inside(self.head) {
            Some(false)
        } else {
            None
        }
    }
}

/// Seconds of song on the timeline: the kept part, cut off where the montage ends.
pub(crate) fn song_block_seconds(project: &Project, total: f64) -> f64 {
    project.music.as_ref().map_or(0.0, |music| {
        (music.effective_end(music.duration) - music.effective_offset())
            .min(total)
            .max(0.0)
    })
}

pub(crate) fn song_edges(project: &Project, total: f64, view: &TimelineView) -> SongEdges {
    let block = song_block_seconds(project, total);
    if block <= 0.0 {
        return SongEdges::default();
    }
    let (start, end) = (view.x(0.0), view.x(block));
    // Ten pixels inwards like a clip edge, never more than a third of the block each.
    let inward = 10.0_f64.min((end - start) / 3.0);
    let on_screen = |x: f64| (-0.5..=view.width + 0.5).contains(&x);
    SongEdges {
        head: on_screen(start).then_some((start - 4.0, start + inward)),
        tail: on_screen(end).then_some((end - inward, end + 4.0)),
    }
}

/// What is under track position `x`, canvas height `y`.
pub(crate) fn hover_target_at(
    x: f64,
    y: f64,
    layout: &TimelineLayout,
    view: &TimelineView,
    has_music: bool,
    selected: Option<usize>,
) -> TimelineHover {
    if y < 0.0
        || y >= canvas_h()
        || !x.is_finite()
        || x < 0.0
        || x > view.width
    {
        return TimelineHover::None;
    }
    if in_range_lane(y) {
        return TimelineHover::RangeLane;
    }
    match timeline_edit::hit_test(layout, view, &geometry(selected), x, y) {
        TimelineHit::Ruler => TimelineHover::Ruler,
        TimelineHit::TrimStart { clip_index } => TimelineHover::TrimStart(clip_index),
        TimelineHit::TrimEnd { clip_index } => TimelineHover::TrimEnd(clip_index),
        TimelineHit::Roll { clip_index } => TimelineHover::Roll(clip_index),
        TimelineHit::Clip { clip_index } => TimelineHover::Clip(clip_index),
        TimelineHit::Song if has_music => TimelineHover::Song,
        TimelineHit::Song | TimelineHit::Empty => TimelineHover::None,
    }
}

/// Where a block's level line can be grabbed, between the trim handles at its ends. Blocks under
/// 12 px have nothing to grab.
fn level_grab(left: f64, right: f64) -> Option<std::ops::Range<f64>> {
    let width = right - left;
    (width >= 12.0).then(|| {
        let inset = (width / 3.0).min(timeline_edit::TRIM_REACH_PX);
        left + inset..right - inset
    })
}

/// Transparent, static areas that give the canvas its cursor without a rebuild as the pointer
/// moves. They follow `hover_target_at`: range lane, ruler, song, clips, trim edges.
fn cursor_zones(
    project: &Project,
    layout: &TimelineLayout,
    view: &TimelineView,
    has_music: bool,
    selected: Option<usize>,
    song: SongEdges,
) -> Vec<View> {
    use InputSystemCursorShape::{Arrow, Cross, Hand, SizeWestEast};
    let width = view.width;
    let mut zones: Vec<View> = Vec::new();
    if width <= 0.0 {
        return zones;
    }
    let mut zone = |left: f64, right: f64, top: f64, height: f64, cursor| {
        if right > left {
            zones.push(
                Border::new()
                    .width(right - left)
                    .height(height)
                    .background(Color::transparent())
                    .pointer_cursor(cursor)
                    .canvas_left(HEADER_W + left)
                    .canvas_top(top)
                    .into(),
            );
        }
    };
    zone(0.0, width, 0.0, RANGE_LANE_TOP, Hand);
    zone(0.0, width, RANGE_LANE_TOP, RANGE_LANE_H, Cross);
    if has_music {
        zone(0.0, width, song_top(), song_h(), Hand);
        for (left, right) in [song.head, song.tail].into_iter().flatten() {
            zone(left.max(0.0), right.min(width), song_top(), song_h(), SizeWestEast);
        }
    }
    let Some(last) = layout.clips.last() else {
        return zones;
    };
    let clips = (view.x(0.0).max(0.0), view.x(last.end_time()).min(width));
    zone(clips.0, clips.1, VIDEO_TOP, video_h(), Arrow);
    for edit in timeline_edit::edit_zones(layout, view, selected) {
        let (left, right) = (edit.left.max(0.0), edit.right.min(width));
        // Trimming works on the game sound row too.
        zone(left, right, VIDEO_TOP, game_top() + game_h() - VIDEO_TOP, SizeWestEast);
    }
    for clip in &layout.clips {
        let left = view.x(clip.start_time()).max(0.0);
        let right = view.x(clip.end_time()).min(width);
        if let Some(grab) = level_grab(left, right) {
            let level = project.shots[clip.shot_index].audio.level;
            let y = shot_level_y(level);
            let top = (y - 5.0).max(game_top());
            let bottom = (y + 5.0).min(game_top() + game_h());
            zone(grab.start, grab.end, top, bottom - top,
                InputSystemCursorShape::SizeNorthSouth);
        }
    }
    zones
}

/// What the user just did, as far as the view following playback is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserAct {
    Play,
    Seek,
    /// Wheel.
    Scroll,
    /// A drag over the timeline, a trim or a reorder.
    Edit,
}

/// Whether the view pages along with playback after `act`: following stops while the user
/// scrolls, drags, trims or reorders, and resumes at the next Play or seek.
pub(crate) fn follows_after(act: UserAct) -> bool {
    matches!(act, UserAct::Play | UserAct::Seek)
}

/// Optional file trace driven by `BORNCUT_TIMELINE_TRACE=<path>`. Every method is a no-op when
/// tracing is disabled. File writes run on a separate thread so measuring the UI cannot block
/// its composition callback on disk I/O.
pub struct TimelineTrace {
    start: Instant,
    writer: Option<TraceWriter>,
    input: Mutex<Option<(&'static str, Instant)>>,
}

struct TraceWriter {
    lines: Option<SyncSender<String>>,
    dropped: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}

const TRACE_QUEUE_CAPACITY: usize = 4096;

impl TraceWriter {
    fn new(mut output: impl Write + Send + 'static, header: String) -> Self {
        let (lines, inbox) = mpsc::sync_channel::<String>(TRACE_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicUsize::new(0));
        let lost = Arc::clone(&dropped);
        let thread = thread::spawn(move || {
            let _ = output.write_all(header.as_bytes());
            for line in inbox {
                let _ = output.write_all(line.as_bytes());
            }
            let lost = lost.load(Ordering::Relaxed);
            if lost != 0 {
                let _ = writeln!(output, "trace_dropped count={lost}");
            }
            let _ = output.flush();
        });
        Self {
            lines: Some(lines),
            dropped,
            thread: Some(thread),
        }
    }

    fn log(&self, line: String) {
        if let Some(lines) = &self.lines
            && let Err(TrySendError::Full(_)) = lines.try_send(line)
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for TraceWriter {
    fn drop(&mut self) {
        self.lines.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Logs `<name> us=<elapsed>` when dropped. Only created while tracing is on, so an off trace
/// costs one `enabled()` check per call site.
pub struct Timed {
    trace: Arc<TimelineTrace>,
    name: &'static str,
    started: Instant,
}

impl Timed {
    pub fn start(trace: Arc<TimelineTrace>, name: &'static str) -> Self {
        Self {
            trace,
            name,
            started: Instant::now(),
        }
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        self.trace.log(
            self.name,
            format!("us={}", self.started.elapsed().as_micros()),
        );
    }
}

impl TimelineTrace {
    pub fn from_env() -> Arc<Self> {
        let file = std::env::var_os("BORNCUT_TIMELINE_TRACE")
            .filter(|value| !value.is_empty())
            .and_then(|value| {
                let path = PathBuf::from(value);
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = fs::create_dir_all(parent);
                }
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .ok()
            });
        Arc::new(Self::new(file))
    }

    fn new(file: Option<fs::File>) -> Self {
        let start = Instant::now();
        let writer = file.map(|file| {
            // Wall-clock time at t_us=0, to align the driver's timestamps with the trace.
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            TraceWriter::new(file, format!("trace_start t_us=0 unix_us={unix}\n"))
        });
        Self {
            start,
            writer,
            input: Mutex::new(None),
        }
    }

    pub fn enabled(&self) -> bool {
        self.writer.is_some()
    }

    pub fn log(&self, event: &str, detail: impl AsRef<str>) {
        let Some(writer) = &self.writer else {
            return;
        };
        let line = format!(
            "t_us={} {} {}\n",
            self.start.elapsed().as_micros(),
            event,
            detail.as_ref()
        );
        writer.log(line);
    }

    /// Records the arrival time of a pointer callback for queue-latency tracing.
    pub fn mark_input(&self, kind: &'static str) {
        if !self.enabled() {
            return;
        }
        if let Ok(mut input) = self.input.lock() {
            *input = Some((kind, Instant::now()));
        }
    }

    pub fn take_input(&self) -> Option<(&'static str, Instant)> {
        self.input.lock().ok().and_then(|mut input| input.take())
    }
}

/// Montage playback state. The native engine (`borncut_playback`) owns the decoders, the audio
/// clock and the swap chain; this keeps the UI flags and the plan last sent to the engine.
pub struct TimelinePlayback {
    pub playing: bool,
    /// Kept for the shot-list status line; the engine has no separate preparing phase.
    pub preparing: bool,
    pub progress: Option<String>,
    pub generation: u64,
    pub timer: Option<ComponentTimer>,
    pub play_started_at: Option<Instant>,
    /// Plan last sent to the engine; a change reloads its clips and levels.
    loaded: Option<borncut_playback::Plan>,
    /// The clip error already reported, so it is not said again on every tick.
    failed_clip: Option<String>,
    /// Playback turns the page to keep the playhead in view. The user scrolling turns this off
    /// until the next Play or seek.
    pub(crate) follow: bool,
}

impl TimelinePlayback {
    pub fn new() -> Self {
        Self {
            playing: false,
            preparing: false,
            progress: None,
            generation: 0,
            timer: None,
            play_started_at: None,
            loaded: None,
            failed_clip: None,
            follow: true,
        }
    }
}

impl Default for TimelinePlayback {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Timeline media: lazy filmstrip tiles and waveforms
// ---------------------------------------------------------------------------

/// Width of a 16:9 thumbnail at the current row height.
fn tile_px() -> f64 {
    (thumb_h() * 16.0 / 9.0).floor()
}
/// Clips narrower than this get no tile. Below it the block is a sliver; from here on the
/// one cached tile for the clip's middle frame is drawn, cropped to the clip width.
const TINY_CLIP_PX: f64 = 3.0;
const WAVE_BIN_PX: f64 = 3.0;
const MIN_WAVE_PX: f64 = 12.0;
/// Game sound keeps a waveform on narrow blocks, so that at Fit the row is not empty. The number of
/// bars follows the width of the row, not the number of shots.
const MIN_CLIP_WAVE_PX: f64 = TINY_CLIP_PX;
const MAX_MEDIA_WAVE_BINS: u16 = 2048;
/// Space above and below the song waveform together.
const SONG_WAVE_PAD: f64 = 10.0;
const MEDIA_FPS: f64 = 60.0;
const MEDIA_DEBOUNCE: Duration = Duration::from_millis(100);

/// A filmstrip tile file to load for the view. Waveforms are computed from prepared peaks
/// directly and never need a request.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaRequest {
    Tile { key: String, path: PathBuf },
}

impl MediaRequest {
    pub fn key(&self) -> &str {
        match self {
            Self::Tile { key, .. } => key,
        }
    }
}

/// Prepared sources by source path (clips and the song).
pub type PreparedMap = HashMap<PathBuf, PreparedSource>;

/// On-screen span of one filmstrip tile, in full canvas pixels (including `HEADER_W`).
#[derive(Clone, Debug, PartialEq)]
pub struct TileSpan {
    pub key: String,
    pub x: f64,
    pub width: f64,
}

/// On-screen span of one waveform (clip audio or song), in full canvas pixels (including
/// `HEADER_W`).
#[derive(Clone, Debug, PartialEq)]
pub struct WaveSpan {
    pub key: String,
    pub x0: f64,
    pub x1: f64,
    pub bins: u16,
    pub shot_index: Option<usize>,
}

/// Pure render geometry for the timeline media layers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaGeometry {
    pub tiles: Vec<TileSpan>,
    pub clip_waves: Vec<WaveSpan>,
    pub song_wave: Option<WaveSpan>,
}

/// Requests to load for the current view, the waveforms computed for it, and the geometry used
/// to draw them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaPlan {
    pub requests: Vec<MediaRequest>,
    /// Waveform bins per key, computed from prepared peaks.
    pub waves: Vec<(String, Vec<f32>)>,
    pub geometry: MediaGeometry,
}

impl MediaPlan {
    /// Unique tile and waveform keys in first-seen order.
    pub fn wanted_keys(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        for key in self
            .requests
            .iter()
            .map(MediaRequest::key)
            .chain(self.waves.iter().map(|(key, _)| key.as_str()))
        {
            if seen.insert(key) {
                keys.push(key.to_string());
            }
        }
        keys
    }
}

/// Cheap fingerprint of every pure input that affects [`plan_timeline_media`]: project
/// timeline clips/song metadata, the view geometry and the prepared-data revision. It avoids
/// recomputing source identities on every repaint when only the playhead or selection changed.
pub fn media_plan_key(
    project: &Project,
    layout: &TimelineLayout,
    view: &TimelineView,
    prepared_revision: u64,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    prepared_revision.hash(&mut hasher);
    (video_h() as u32, song_h() as u32).hash(&mut hasher);
    view.view_start.to_bits().hash(&mut hasher);
    view.px_per_sec.to_bits().hash(&mut hasher);
    view.width.to_bits().hash(&mut hasher);
    view.total_duration.to_bits().hash(&mut hasher);
    layout.total_frames.hash(&mut hasher);
    layout.clips.len().hash(&mut hasher);
    for clip in &layout.clips {
        clip.shot_id.hash(&mut hasher);
        clip.start_frame.hash(&mut hasher);
        clip.frames.hash(&mut hasher);
        clip.source_in_frame.hash(&mut hasher);
        clip.source_out_frame.hash(&mut hasher);
        match project.shot(&clip.shot_id) {
            Some(shot) => {
                1u8.hash(&mut hasher);
                shot.start.to_bits().hash(&mut hasher);
                shot.end.to_bits().hash(&mut hasher);
                match project.file(&shot.source) {
                    Some(file) => {
                        1u8.hash(&mut hasher);
                        file.path.hash(&mut hasher);
                    }
                    None => 0u8.hash(&mut hasher),
                }
            }
            None => 0u8.hash(&mut hasher),
        }
    }
    match &project.music {
        Some(music) => {
            1u8.hash(&mut hasher);
            music.path.hash(&mut hasher);
            music.path.is_file().hash(&mut hasher);
            music.duration.to_bits().hash(&mut hasher);
            music.end.map(f64::to_bits).hash(&mut hasher);
            timeline_edit::song_offset(project)
                .to_bits()
                .hash(&mut hasher);
        }
        None => 0u8.hash(&mut hasher),
    }
    hasher.finish()
}

/// /// Source-time seconds of a source frame at the timeline frame rate.
fn frame_seconds(frame: i64) -> f64 {
    frame as f64 / MEDIA_FPS
}

/// Pure geometry for the current view, drawn only from prepared ranges. A clip whose source is
/// not prepared yet is left out, and the background preparation fills it in.
pub fn plan_timeline_media(
    project: &Project,
    layout: &TimelineLayout,
    view: &TimelineView,
    prepared: &PreparedMap,
) -> MediaPlan {
    let mut plan = MediaPlan::default();
    let total = layout.duration();
    let width = view.width;
    if !width.is_finite() || width <= 0.0 || !view.px_per_sec.is_finite() || view.px_per_sec <= 0.0
    {
        return plan;
    }
    for clip in &layout.clips {
        let Some(shot) = project.shot(&clip.shot_id) else {
            continue;
        };
        let Some(file_path) = project.file(&shot.source).map(|file| file.path.clone()) else {
            continue;
        };
        let Some(prep) = prepared.get(&file_path) else {
            continue;
        };
        let frames = ((shot.end - shot.start) * MEDIA_FPS).round() as i64;
        if frames <= 0 {
            continue;
        }
        let x0 = view.x(clip.start_time());
        let x1 = view.x(clip.end_time());
        let clip_px = x1 - x0;
        if !clip_px.is_finite() || clip_px <= 0.0 {
            continue;
        }
        let src_in = clip.source_in_frame;

        if clip_px >= TINY_CLIP_PX {
            let count = (clip_px / tile_px()).ceil() as usize;
            if count > 0 {
                let start_i = ((-x0 / tile_px()).floor() as i64).max(0) as usize;
                let end_i = ((((width - x0) / tile_px()).ceil() as i64).max(0) as usize).min(count);
                for i in start_i.min(count)..end_i {
                    let tile_x = x0 + i as f64 * tile_px();
                    let tile_w = (clip_px - i as f64 * tile_px()).clamp(0.0, tile_px());
                    if tile_w <= 0.0 {
                        continue;
                    }
                    // Clamp drawn geometry to both the clip span and the visible time area so
                    // a partially offscreen tile never spills under the track header or past
                    // the right edge.
                    let vis_left = tile_x.max(0.0);
                    let vis_right = (tile_x + tile_w).min(width).min(x1.min(width));
                    if vis_right - vis_left < 1.0 {
                        continue;
                    }
                    let slice_start =
                        src_in + (i as f64 * frames as f64 / count as f64).round() as i64;
                    let slice_end =
                        src_in + ((i + 1) as f64 * frames as f64 / count as f64).round() as i64;
                    let slice_len = slice_end - slice_start;
                    let frame = (slice_start + slice_len / 2).clamp(src_in, src_in + frames - 1);
                    // The grid tile at or after this frame's time: the picture shown there.
                    let Some(path) = prep.tile_path(frame_seconds(frame)) else {
                        continue;
                    };
                    let key = path.to_string_lossy().into_owned();
                    plan.requests.push(MediaRequest::Tile {
                        key: key.clone(),
                        path,
                    });
                    plan.geometry.tiles.push(TileSpan {
                        key,
                        x: HEADER_W + vis_left,
                        width: vis_right - vis_left,
                    });
                }
            }
        }

        let vx0 = x0.max(0.0);
        let vx1 = x1.min(width);
        if vx1 - vx0 >= MIN_CLIP_WAVE_PX && vx1 > vx0 {
            let bins = (((vx1 - vx0) / WAVE_BIN_PX)
                .ceil()
                .clamp(1.0, MAX_MEDIA_WAVE_BINS as f64)) as u16;
            let frac0 = ((vx0 - x0) / clip_px).clamp(0.0, 1.0);
            let frac1 = ((vx1 - x0) / clip_px).clamp(0.0, 1.0);
            let start_frame = src_in + (frames as f64 * frac0).floor() as i64;
            let end_frame = (src_in + (frames as f64 * frac1).ceil() as i64)
                .min(src_in + frames)
                .max(start_frame + 1);
            let (from, to) = (frame_seconds(start_frame), frame_seconds(end_frame));
            let key = wave_key_for(&file_path, from, to, bins);
            if let Some(values) = prep.wave_bins(from, to, bins) {
                plan.waves.push((key.clone(), values));
                plan.geometry.clip_waves.push(WaveSpan {
                    key,
                    x0: HEADER_W + vx0,
                    x1: HEADER_W + vx1,
                    bins,
                    shot_index: Some(clip.shot_index),
                });
            }
        }
    }

    if let Some(music) = &project.music
        && total > 0.0
        && let Some(song) = prepared.get(&music.path)
    {
        let t0 = view.view_start.max(0.0);
        // Only the kept part of the song is drawn.
        let t1 = (view.view_start + width / view.px_per_sec).min(song_block_seconds(project, total));
        if t1 > t0 {
            let sx0 = view.x(t0).max(0.0);
            let sx1 = view.x(t1).min(width);
            if sx1 - sx0 >= MIN_WAVE_PX && sx1 > sx0 {
                let bins = (((sx1 - sx0) / WAVE_BIN_PX)
                    .ceil()
                    .clamp(1.0, MAX_MEDIA_WAVE_BINS as f64)) as u16;
                let offset = timeline_edit::song_offset(project);
                let (from, to) = (offset + t0, offset + t1);
                let key = wave_key_for(&music.path, from, to, bins);
                if let Some(values) = song.wave_bins(from, to, bins) {
                    plan.waves.push((key.clone(), values));
                    plan.geometry.song_wave = Some(WaveSpan {
                        key,
                        x0: HEADER_W + sx0,
                        x1: HEADER_W + sx1,
                        bins,
                        shot_index: None,
                    });
                }
            }
        }
    }
    plan
}

/// Cache key of one waveform: source path, source-time window and bin count.
fn wave_key_for(source: &std::path::Path, from: f64, to: f64, bins: u16) -> String {
    format!("wave|{}|{from:.4}|{to:.4}|{bins}", source.display())
}

/// Lazy media caches and scheduling state for the timeline canvas.
pub struct TimelineMedia {
    /// Loaded filmstrip thumbnails (`Image` builders cloned per visible tile).
    pub tiles: HashMap<String, Image>,
    pub waves: HashMap<String, Vec<f32>>,
    pub failed: HashSet<String>,
    pub cancel: Option<CancelFlag>,
    pub generation: u64,
    pub in_flight: HashSet<String>,
    pub last_wanted: Option<Vec<String>>,
    pub refresh_timer: Option<ComponentTimer>,
    pub debounced: bool,
    /// While the wheel moves the view, the view the cursor zones still show: rebuilding them on
    /// every step made zooming slow. Cleared when the wheel rests.
    pub zones_view: Option<TimelineView>,
    pub zones_timer: Option<ComponentTimer>,
    pub last_dispatched: Option<Vec<String>>,
    pub job_started: Option<Instant>,
    pub job_tiles: usize,
    pub job_waves: usize,
    pub job_failed: usize,
    /// Fingerprint of the inputs used for `cached_plan`.
    pub plan_key: Option<u64>,
    /// Latest pure media plan, reused by the canvas on repaints (e.g. playback ticks).
    pub cached_plan: Option<MediaPlan>,
}

impl TimelineMedia {
    pub fn new() -> Self {
        Self {
            tiles: HashMap::new(),
            waves: HashMap::new(),
            failed: HashSet::new(),
            cancel: None,
            generation: 0,
            in_flight: HashSet::new(),
            last_wanted: None,
            refresh_timer: None,
            debounced: false,
            zones_view: None,
            zones_timer: None,
            last_dispatched: None,
            job_started: None,
            job_tiles: 0,
            job_waves: 0,
            job_failed: 0,
            plan_key: None,
            cached_plan: None,
        }
    }
}

impl Default for TimelineMedia {
    fn default() -> Self {
        Self::new()
    }
}

/// A ripple or roll in progress. The target is locked at the press.
#[derive(Clone)]
pub struct TrimDrag {
    /// The edited clip; for a roll, the clip left of the cut.
    pub shot_id: String,
    pub kind: EditKind,
    pub press_x: f64,
    pub last_x: f64,
    /// Pointer travel so far, in output frames.
    pub travel: f64,
    /// The pointer has left the dead zone.
    pub active: bool,
    /// Frames applied to the edit.
    pub applied: i64,
    /// The pointer asks for more than the footage has.
    pub at_limit: bool,
    /// The clip under the pointer at the press, selected by a click that moves nothing.
    pub under: Option<String>,
    /// Source ranges before the drag: the edited clip and, for a roll, the next one.
    pub originals: Vec<(String, f64, f64)>,
    /// Where the moving boundary was on the timeline, for snapping.
    pub boundary: f64,
    pub snap_targets: Vec<f64>,
    pub scrolled_at: Option<Instant>,
    pub before: EditSnapshot,
    pub changed: bool,
    /// Whether the trim started in Fit mode and must restore Fit on release.
    pub refit_on_release: bool,
    /// A Ctrl/Shift press on a trim zone selects instead of editing unless it drags.
    pub pending_select: Option<(bool, bool)>,
    /// The clip under the pointer for that deferred selection.
    pub pending_shot: Option<String>,
}

/// Which way an edit's moving boundary goes on the timeline: removing frames from a clip's
/// start moves its end left.
fn boundary_direction(kind: EditKind) -> f64 {
    if kind == EditKind::Start { -1.0 } else { 1.0 }
}

/// Pointer travel in frames after moving step pixels; Shift slows it to frame steps.
pub(crate) fn drag_travel(travel: f64, step: f64, px_per_sec: f64, fine: bool) -> f64 {
    let normal = 60.0 / px_per_sec.max(1e-6);
    let rate = if fine {
        normal.min(1.0 / FINE_PX_PER_FRAME)
    } else {
        normal
    };
    travel + step * rate
}

/// The frames that put the moving boundary on a snap target within [SNAP_PX].
pub(crate) fn snap_edit_frames(
    kind: EditKind,
    boundary: f64,
    frames: i64,
    targets: &[f64],
    px_per_sec: f64,
) -> i64 {
    let direction = boundary_direction(kind);
    let moved = boundary + direction * frames as f64 * FRAME_SECONDS;
    match snap_to_targets(moved, targets, px_per_sec, SNAP_PX) {
        Some(target) => ((target - boundary) * 60.0 * direction).round() as i64,
        None => frames,
    }
}

/// What a height drag moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowEdge {
    /// The divider under the video row.
    Video,
    GameSound,
    /// The divider under the song row.
    Song,
    /// The top of the timeline card: both rows.
    Card,
}

#[derive(Clone)]
pub enum TimelineDrag {
    /// Middle button: the view follows the pointer in time.
    Pan {
        press_x: f64,
        start_view: f64,
    },
    Rows {
        edge: RowEdge,
        press_y: f64,
        start: rows::Rows,
    },
    SongTrim {
        tail: bool,
        press_x: f64,
        /// The dragged end's song second at the press, as it was on screen.
        from: f64,
        before: EditSnapshot,
        changed: bool,
    },
    Scrub,
    Trim(TrimDrag),
    ClipPress {
        shot_id: String,
        press_x: f64,
        before: EditSnapshot,
        /// Included clips moved together when this press becomes a drag.
        group: Vec<String>,
        /// Ctrl/Shift held: the selection action waits for release unless a drag starts.
        pending_select: Option<(bool, bool)>,
        /// Plain press on an already selected clip: keep the group while pressed, then
        /// collapse to this one clip when it turns out to be a click.
        collapse_on_release: bool,
    },
    Reorder {
        /// Included clips moved together, in timeline order.
        group: Vec<String>,
        target: usize,
        before: EditSnapshot,
    },
    Song {
        press_x: f64,
        start_offset: f64,
        before: EditSnapshot,
        changed: bool,
    },
    /// Dragging a manual song beat marker slips the song offset so the marker follows the
    /// pointer (with optional knock snapping).
    SongMarker {
        index: usize,
        before: EditSnapshot,
        start_offset: f64,
        changed: bool,
        snap_target: Option<f64>,
    },
    Downbeat {
        replace: Option<usize>,
        press_x: f64,
        choice: Option<borncut_core::beat_sync::Downbeat>,
        preview: Option<Arc<borncut_core::beat_sync::BarGrid>>,
    },
    ShotLevel {
        shot_id: String,
        press_y: f64,
        start_level: u8,
        /// Every selected shot's level when the drag began.
        start_levels: Vec<(String, u8)>,
        before: EditSnapshot,
    },
    Range {
        anchor_frame: i64,
        press_x: f64,
        moved: bool,
    },
}

/// Pre-gesture state restored when Escape cancels an active pointer gesture.
#[derive(Clone)]
struct GestureCancel {
    snapshot: EditSnapshot,
    range: Option<(i64, i64)>,
    playhead: f64,
    view_start: f64,
    px_per_sec: f64,
    fit_mode: bool,
    selected_song_marker: Option<usize>,
}

/// Viewport and pointer state of the montage timeline.
pub struct TimelineState {
    pub view_start: f64,
    pub px_per_sec: f64,
    pub fit_mode: bool,
    pub width: f64,
    pub playhead: f64,
    pub hover_x: f64,
    /// Pointer y inside the canvas; negative when the pointer is not over the canvas.
    pub hover_y: f64,
    /// Part of the timeline card under the pointer, for wheel zoom anchoring.
    /// Ctrl+Shift+wheel movement not yet worth a pixel of row height.
    pub row_wheel: f64,
    pub drag: Option<TimelineDrag>,
    pub focused: bool,
    pub snap: bool,
    /// Selected montage range in timeline frames `(start, end)` with `start < end`.
    pub range: Option<(i64, i64)>,
    /// Selected manual song beat marker (index into `project.music.beat_markers`).
    pub selected_song_marker: Option<usize>,
    /// The edit point last pressed: its clip (a roll: the left one) and kind.
    pub(crate) selected_edit: Option<(String, EditKind)>,
    /// Row heights the user chose.
    pub(crate) rows: rows::Rows,
    /// Zoom and scroll to return to from Fit.
    unfit: Option<(f64, f64)>,
    last_divider_press: Option<(RowEdge, Instant)>,
    /// Last plain song-row press for double-click marker creation.
    pub(crate) last_song_press: Option<SongPress>,
    last_level_press: Option<(Instant, String)>,
    /// Frozen zoom (px/s) while a trim that started in Fit mode is in progress.
    pub zoom_lock: Option<f64>,
    cancel_state: Option<GestureCancel>,
}

fn sanitize_total(total_duration: f64) -> f64 {
    if total_duration.is_finite() {
        total_duration.max(0.0)
    } else {
        0.0
    }
}

fn sanitize_width(width: f64) -> f64 {
    if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    }
}

/// Full inner canvas width for a client width: main padding 40 + timeline card padding 16.
pub(crate) fn timeline_canvas_width(client_width: f64) -> f64 {
    let width = if client_width.is_finite() {
        client_width
    } else {
        0.0
    };
    (width - CANVAS_CHROME).max(MIN_CANVAS_W)
}

/// Time-area width (full canvas width minus the fixed track header) used for every
/// [`TimelineView`] and timeline coordinate.
pub(crate) fn timeline_view_width(client_width: f64) -> f64 {
    (timeline_canvas_width(client_width) - HEADER_W).max(0.0)
}

/// Band layout for core hit testing.
pub(crate) fn geometry(selected: Option<usize>) -> TimelineGeometry {
    TimelineGeometry {
        ruler_h: RULER_H,
        video_top: VIDEO_TOP,
        video_h: video_h(),
        song_top: song_top(),
        song_h: song_h(),
        selected,
    }
}

impl TimelineState {
    pub fn new(width: f64) -> Self {
        let width = sanitize_width(width);
        let fit = TimelineView::fit(0.0, width, FIT_PAD);
        Self {
            view_start: 0.0,
            px_per_sec: fit.px_per_sec,
            fit_mode: true,
            width,
            playhead: 0.0,
            hover_x: 0.0,
            hover_y: -1.0,
            row_wheel: 0.0,
            drag: None,
            focused: false,
            snap: true,
            range: None,
            selected_song_marker: None,
            selected_edit: None,
            rows: rows::load(),
            unfit: None,
            last_divider_press: None,
            last_song_press: None,
            last_level_press: None,
            zoom_lock: None,
            cancel_state: None,
        }
    }

    /// Current view without mutating the state. In fit mode the zoom always follows the
    /// timeline length; otherwise zoom is clamped between fit zoom and `MAX_ZOOM` and
    /// `view_start` is clamped to the scrollable range. A zoom lock freezes the zoom and
    /// view_start for the duration of a trim that started in Fit mode.
    pub fn view_for(&self, total_duration: f64) -> TimelineView {
        let total = sanitize_total(total_duration);
        if let Some(locked) = self.zoom_lock
            && locked.is_finite()
            && locked > 0.0
        {
            return TimelineView::new(self.view_start, locked, self.width, total);
        }
        let fit = TimelineView::fit(total, self.width, FIT_PAD);
        if self.fit_mode || total <= 0.0 {
            return fit;
        }
        let (min_zoom, max_zoom) = self.zoom_limits(total);
        let zoom = if self.px_per_sec.is_finite() {
            self.px_per_sec.clamp(min_zoom, max_zoom)
        } else {
            min_zoom
        };
        TimelineView::new(self.view_start, zoom, self.width, total)
    }

    /// Normalizes the stored viewport for `total_duration` and returns it.
    pub fn sync_view(&mut self, total_duration: f64) -> TimelineView {
        let view = self.view_for(total_duration);
        self.px_per_sec = view.px_per_sec;
        self.view_start = view.view_start;
        view
    }

    /// Builds the current layout and normalizes the viewport for its duration.
    pub fn sync_layout(&mut self, project: &Project) -> (TimelineLayout, TimelineView) {
        let layout = TimelineLayout::from_project(project);
        let view = self.sync_view(layout.duration());
        (layout, view)
    }

    pub fn fit_all(&mut self, total_duration: f64) {
        let fit = TimelineView::fit(sanitize_total(total_duration), self.width, FIT_PAD);
        self.fit_mode = true;
        self.view_start = 0.0;
        self.px_per_sec = fit.px_per_sec;
    }

    /// `(fit zoom, maximum zoom)` in pixels per second. For very short timelines the fit zoom
    /// itself may exceed `MAX_ZOOM`, in which case it is both the minimum and the maximum.
    pub fn zoom_limits(&self, total_duration: f64) -> (f64, f64) {
        let min_zoom =
            TimelineView::fit(sanitize_total(total_duration), self.width, FIT_PAD).px_per_sec;
        (min_zoom, MAX_ZOOM.max(min_zoom))
    }

    pub fn is_at_fit(&self, total_duration: f64) -> bool {
        let total = sanitize_total(total_duration);
        let view = self.view_for(total);
        let fit = TimelineView::fit(total, self.width, FIT_PAD);
        (view.view_start - fit.view_start).abs() <= 1e-9
            && (view.px_per_sec - fit.px_per_sec).abs() <= 1e-9 * fit.px_per_sec.max(1.0)
    }

    /// Zooms by `factor` keeping the time under `anchor_x` in place. Zooming out to the fit
    /// zoom snaps back into fit mode. Returns whether the viewport changed.
    pub fn zoom_by(&mut self, factor: f64, anchor_x: f64, total_duration: f64) -> bool {
        let total = sanitize_total(total_duration);
        let anchor_x = if anchor_x.is_finite() {
            anchor_x.clamp(0.0, self.width.max(0.0))
        } else {
            self.width / 2.0
        };
        let anchor_time = self.sync_view(total).time(anchor_x);
        self.zoom_at(factor, anchor_time, anchor_x, total)
    }

    /// Zooms by `factor` keeping `anchor_time` at pixel `anchor_x` (track coordinates, which may
    /// lie outside the view). Returns whether the viewport changed.
    pub fn zoom_at(
        &mut self,
        factor: f64,
        anchor_time: f64,
        anchor_x: f64,
        total_duration: f64,
    ) -> bool {
        if !factor.is_finite() || factor <= 0.0 || !anchor_time.is_finite() || !anchor_x.is_finite()
        {
            return false;
        }
        let total = sanitize_total(total_duration);
        if total <= 0.0 {
            return false;
        }
        let before_fit = self.fit_mode;
        let before = self.sync_view(total);
        let (min_zoom, max_zoom) = self.zoom_limits(total);
        let target = (before.px_per_sec * factor).clamp(min_zoom, max_zoom);
        if target <= min_zoom + 1e-9 {
            self.fit_mode = true;
            self.view_start = 0.0;
            self.px_per_sec = min_zoom;
        } else {
            let mut view = before;
            view.zoom_around(anchor_time, anchor_x, target);
            self.fit_mode = false;
            self.view_start = view.view_start;
            self.px_per_sec = view.px_per_sec;
        }
        self.fit_mode != before_fit
            || (self.px_per_sec - before.px_per_sec).abs() > 1e-9
            || (self.view_start - before.view_start).abs() > 1e-9
    }

    /// Scrolls to `view_start` (clamped), leaving fit mode when the viewport actually moves.
    pub fn set_scroll(&mut self, view_start: f64, total_duration: f64) -> bool {
        if !view_start.is_finite() {
            return false;
        }
        let total = sanitize_total(total_duration);
        let before = self.sync_view(total);
        let target = before.clamp_view_start(view_start);
        if (target - before.view_start).abs() <= 1e-12 {
            return false;
        }
        self.fit_mode = false;
        self.view_start = target;
        self.px_per_sec = before.px_per_sec;
        true
    }

    /// Scrolls by a horizontal pixel delta (positive moves later in time).
    pub fn scroll_by_px(&mut self, dx: f64, total_duration: f64) -> bool {
        if !dx.is_finite() || dx == 0.0 {
            return false;
        }
        let total = sanitize_total(total_duration);
        let before = self.sync_view(total);
        if self.fit_mode {
            return false;
        }
        let target = before.view_start + dx / before.px_per_sec;
        self.set_scroll(target, total)
    }

    pub fn set_width(&mut self, width: f64) {
        self.width = sanitize_width(width);
    }

    pub fn reset_for_project(&mut self, total_duration: f64) {
        let fit = TimelineView::fit(sanitize_total(total_duration), self.width, FIT_PAD);
        self.fit_mode = true;
        self.view_start = 0.0;
        self.px_per_sec = fit.px_per_sec;
        self.playhead = 0.0;
        self.hover_x = 0.0;
        self.hover_y = -1.0;
        self.drag = None;
        self.focused = false;
        self.range = None;
        self.selected_song_marker = None;
        self.selected_edit = None;
        self.last_song_press = None;
        self.last_level_press = None;
        self.zoom_lock = None;
        self.cancel_state = None;
    }

    /// Drops a fit-trim zoom lock and restores Fit mode if one was active.
    pub fn clear_zoom_lock(&mut self) {
        if self.zoom_lock.take().is_some() {
            self.fit_mode = true;
            self.view_start = 0.0;
        }
    }

    pub fn has_range(&self) -> bool {
        selected_range_frames(self.range).is_some()
    }

    pub fn clear_range(&mut self) {
        self.range = None;
    }

    pub fn clear_cancel_state(&mut self) {
        self.cancel_state = None;
    }

    pub(crate) fn begin_gesture(&mut self, snapshot: EditSnapshot) {
        self.cancel_state = Some(GestureCancel {
            snapshot,
            range: self.range,
            playhead: self.playhead,
            view_start: self.view_start,
            px_per_sec: self.px_per_sec,
            fit_mode: self.fit_mode,
            selected_song_marker: self.selected_song_marker,
        });
    }

    pub fn playhead_clamped(&self, total_duration: f64) -> f64 {
        let total = sanitize_total(total_duration);
        if self.playhead.is_finite() {
            self.playhead.clamp(0.0, total)
        } else {
            0.0
        }
    }

    pub fn focus(&mut self) -> bool {
        !std::mem::replace(&mut self.focused, true)
    }

    /// What the pointer is hovering in the canvas (time-area local coordinates).
    pub fn hover_target(
        &self,
        layout: &TimelineLayout,
        view: &TimelineView,
        has_music: bool,
    ) -> TimelineHover {
        hover_target_at(self.hover_x, self.hover_y, layout, view, has_music, None)
    }

    /// Cursor for the canvas: crosshair over the range lane and range drags; resize cursor over
    /// trim edges; a hand over clip bodies, song strip and ruler;
    /// an arrow elsewhere.
    pub fn cursor_shape(
        &self,
        layout: &TimelineLayout,
        view: &TimelineView,
        has_music: bool,
    ) -> InputSystemCursorShape {
        if let Some(drag) = &self.drag {
            return match drag {
                TimelineDrag::Trim(_)
                | TimelineDrag::SongTrim { .. }
                => InputSystemCursorShape::SizeWestEast,
                TimelineDrag::ClipPress { .. }
                | TimelineDrag::Reorder { .. }
                | TimelineDrag::Song { .. }
                | TimelineDrag::SongMarker { .. }
                | TimelineDrag::Downbeat { .. }
                | TimelineDrag::Scrub => InputSystemCursorShape::Hand,
                TimelineDrag::Range { .. } => InputSystemCursorShape::Cross,
                TimelineDrag::Pan { .. } => InputSystemCursorShape::Hand,
                TimelineDrag::Rows { .. } => InputSystemCursorShape::SizeNorthSouth,
                TimelineDrag::ShotLevel { .. } => InputSystemCursorShape::SizeNorthSouth,
            };
        }
        match self.hover_target(layout, view, has_music) {
            TimelineHover::RangeLane => InputSystemCursorShape::Cross,
            TimelineHover::TrimStart(_)
            | TimelineHover::TrimEnd(_)
            | TimelineHover::Roll(_)
            | TimelineHover::SongStart
            | TimelineHover::SongEnd => {
                InputSystemCursorShape::SizeWestEast
            }
            TimelineHover::Ruler | TimelineHover::Song => InputSystemCursorShape::Hand,
            TimelineHover::Clip(_) | TimelineHover::None => InputSystemCursorShape::Arrow,
        }
    }
}

/// Ruler tick step in seconds so labels stay at least their label budget apart: ~64 px for
/// whole-second `m:ss` labels and ~76 px when a decimal is shown.
pub fn tick_step(px_per_sec: f64) -> f64 {
    let px = if px_per_sec.is_finite() && px_per_sec > 0.0 {
        px_per_sec
    } else {
        1.0
    };
    TICK_STEPS
        .iter()
        .copied()
        .find(|step| {
            let budget = if *step >= 1.0 {
                MIN_LABEL_SPACING_PX
            } else {
                MIN_LABEL_SPACING_DECIMAL_PX
            };
            step * px >= budget - 1e-9
        })
        .unwrap_or(TICK_STEPS[TICK_STEPS.len() - 1])
}

/// Ruler label text: `m:ss` for steps of at least one second, `m:ss.d` (or `m:ss.dd` for
/// sub-0.1 s steps) below one second.
pub fn format_tick_label(seconds: f64, step: f64) -> String {
    let seconds = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    let step = if step.is_finite() && step > 0.0 {
        step
    } else {
        1.0
    };
    if step >= 1.0 {
        let total = seconds.round() as u64;
        format!("{}:{:02}", total / 60, total % 60)
    } else if step < 0.1 {
        let hundredths = (seconds * 100.0).round() as u64;
        format!(
            "{}:{:02}.{:02}",
            hundredths / 6000,
            (hundredths % 6000) / 100,
            hundredths % 100
        )
    } else {
        let tenths = (seconds * 10.0).round() as u64;
        format!(
            "{}:{:02}.{}",
            tenths / 600,
            (tenths % 600) / 10,
            tenths % 10
        )
    }
}

/// Estimated rendered width of a ruler label at font size 10.
pub fn tick_label_width(label: &str) -> f64 {
    label.chars().count() as f64 * LABEL_CHAR_WIDTH + 2.0
}

/// Left edge for a tick label in full canvas coordinates. The tick mark stays at the exact
/// time; the label is inset by 2 px from the time-area edges and clamped so neither the first
/// nor the last label is clipped.
pub fn tick_label_left(
    tick_local_x: f64,
    label_width: f64,
    time_area_left: f64,
    time_area_right: f64,
) -> f64 {
    let min_left = time_area_left + 2.0;
    let max_left = (time_area_right - label_width - 2.0).max(min_left);
    let raw = if tick_local_x.is_finite() {
        time_area_left + tick_local_x + 2.0
    } else {
        min_left
    };
    raw.clamp(min_left, max_left)
}

/// The song strip's title, or `None` when there is no song or no room. The offset is shown
/// only while the song is being moved or trimmed.
pub fn song_title(project: &Project, width: f64, offset: bool) -> Option<String> {
    let music = project.music.as_ref()?;
    if width.is_nan() || width < SONG_TITLE_MIN_W {
        return None;
    }
    let fallback = music.path.file_stem().map(|stem| stem.to_string_lossy());
    let mut title = music.title.trim();
    if title.is_empty() {
        title = fallback.as_deref().unwrap_or_default().trim();
    }
    if title.is_empty() {
        title = "Song";
    }
    Some(if offset {
        let at = format_clock_precise(timeline_edit::song_offset(project));
        format!("{at} | {title}")
    } else {
        title.to_string()
    })
}

/// Whether canvas-local `y` lies in the range-selection lane at the bottom of the ruler.
pub fn in_range_lane(y: f64) -> bool {
    y.is_finite() && (RANGE_LANE_TOP..RULER_H).contains(&y)
}

/// Positive normalized timeline range in frames, or `None` when empty/invalid.
pub fn selected_range_frames(range: Option<(i64, i64)>) -> Option<(i64, i64)> {
    let (a, b) = range?;
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    (start >= 0 && end > start).then_some((start, end))
}

/// Snaps two dragged range frames into an ordered non-empty range.
pub fn range_from_frames(anchor: i64, current: i64) -> Option<(i64, i64)> {
    let (start, end) = if anchor <= current {
        (anchor, current)
    } else {
        (current, anchor)
    };
    (start >= 0 && end > start).then_some((start, end))
}

/// Montage time bounds of a selected frame range.
pub fn range_times(range: Option<(i64, i64)>) -> Option<(f64, f64)> {
    selected_range_frames(range)
        .map(|(start, end)| (start as f64 * FRAME_SECONDS, end as f64 * FRAME_SECONDS))
}

/// Clamps a montage time to the frame grid inside `0..=total_frames`.
pub fn time_to_frame_clamped(time: f64, total_frames: i64) -> i64 {
    let total = total_frames.max(0);
    if time.is_finite() {
        seconds_to_frames(time).clamp(0, total)
    } else {
        0
    }
}

/// Nearest snap target within `tolerance_px` of `time` (nearest wins; ties pick the earlier
/// target), or `None` when snap is off/out of range.
pub fn snap_to_targets(
    time: f64,
    targets: &[f64],
    px_per_sec: f64,
    tolerance_px: f64,
) -> Option<f64> {
    if !time.is_finite()
        || !px_per_sec.is_finite()
        || px_per_sec <= 0.0
        || !tolerance_px.is_finite()
        || tolerance_px <= 0.0
    {
        return None;
    }
    let tolerance = tolerance_px / px_per_sec;
    targets
        .iter()
        .copied()
        .filter(|target| target.is_finite())
        .map(|target| (target, (target - time).abs()))
        .filter(|(_, distance)| *distance <= tolerance + 1e-9)
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.total_cmp(&b.0)))
        .map(|(target, _)| target)
}

/// Snaps a montage time to the playhead or any cut boundary within [`SNAP_PX`] when snap is
/// enabled; returns `time` unchanged otherwise.
pub fn snap_time_to_edits(
    time: f64,
    layout: &TimelineLayout,
    playhead: f64,
    px_per_sec: f64,
    snap: bool,
) -> f64 {
    if !snap || !time.is_finite() {
        return time;
    }
    let mut targets = cut_boundaries(layout);
    if playhead.is_finite() {
        targets.push(playhead);
    }
    snap_to_targets(time, &targets, px_per_sec, SNAP_PX).unwrap_or(time)
}

/// Warm amber used for detected knock markers (readable on dark and light cards).
fn knock_marker_brush() -> Brush {
    Color::rgb(242, 179, 66).into()
}

/// Whether a knock tick at `local_x` lies at least `inset` pixels inside a clip's visible
/// span `clip_left..clip_right`. Ticks near cuts are suppressed (the cut already marks them)
/// and narrow clips shorter than `2 * inset` show no ticks. Invalid inputs return `false`.
pub fn knock_tick_visible(local_x: f64, clip_left: f64, clip_right: f64, inset: f64) -> bool {
    local_x.is_finite()
        && clip_left.is_finite()
        && clip_right.is_finite()
        && inset.is_finite()
        && inset >= 0.0
        && local_x >= clip_left + inset
        && local_x <= clip_right - inset
}

/// Detected knock events placed on the montage timeline via the current clip layout.
///
/// Derived from `project.events` (`EventKind::KnockedDown` matching the shot source) and never
/// persisted separately. Events are kept when they fall inside the clip's displayed source
/// range (with a tiny boundary epsilon), clamped to the clip and deduplicated when
/// near-identical. Excluded shots produce no markers.
pub fn knock_markers(project: &Project) -> Vec<KnockMarker> {
    let layout = TimelineLayout::from_project(project);
    let mut markers: Vec<KnockMarker> = Vec::new();
    for clip in &layout.clips {
        let Some(shot) = project
            .shots
            .get(clip.shot_index)
            .filter(|shot| shot.id == clip.shot_id)
        else {
            continue;
        };
        let source_start = TimelineLayout::frame_to_time(clip.source_in_frame);
        let source_end = TimelineLayout::frame_to_time(clip.source_out_frame);
        let clip_start = clip.start_time();
        let clip_end = clip.end_time();
        for event in &project.events {
            if event.kind != EventKind::KnockedDown
                || event.source != shot.source
                || !event.start.is_finite()
            {
                continue;
            }
            if event.start < source_start - KNOCK_EPSILON
                || event.start > source_end + KNOCK_EPSILON
            {
                continue;
            }
            let source_time = event.start.clamp(source_start, source_end);
            let montage_time =
                (clip_start + (source_time - source_start)).clamp(clip_start, clip_end);
            if markers.iter().any(|existing| {
                existing.shot_id == clip.shot_id
                    && (existing.montage_time - montage_time).abs() <= KNOCK_DEDUPE_SECONDS
            }) {
                continue;
            }
            markers.push(KnockMarker {
                shot_id: clip.shot_id.clone(),
                montage_time,
                source_time,
            });
        }
    }
    markers.sort_by(|a, b| a.montage_time.total_cmp(&b.montage_time));
    markers
}

/// Pixel x (time-area local) of manual song beat marker `index`, or `None` when there is no
/// such marker/song.
pub fn song_marker_px(project: &Project, view: &TimelineView, index: usize) -> Option<f64> {
    let montage = timeline_edit::song_marker_montage_time(project, index)?;
    montage.is_finite().then(|| view.x(montage))
}

fn planner_beat_at(project: &Project, view: &TimelineView, x: f64, strong: bool) -> Option<f64> {
    if !(0.0..=view.width).contains(&x) {
        return None;
    }
    let grid = borncut_core::beat_sync::synced_grid(project)?;
    let frames = if strong { &grid.strong } else { &grid.beats };
    let seconds = |frame: i64| frame as f64 / 60.0 + grid.offset;
    let offset = timeline_edit::song_offset(project);
    let source = view.time(x) + offset;
    let at = frames.partition_point(|&frame| seconds(frame) < source);
    [at.checked_sub(1), (at < frames.len()).then_some(at)]
        .into_iter().flatten().map(|i| seconds(frames[i]))
        .filter(|&time| time >= offset && (view.x(time - offset) - x).abs() <= 5.0)
        .min_by(|a, b| (a - source).abs().total_cmp(&(b - source).abs()))
}

/// Nearest manual song beat marker to pointer `(local_x, y)` within `threshold_px`, only in
/// the song row. Ties pick the lower marker index (core [`nearest_song_marker`]).
pub fn song_marker_at_pointer(
    project: &Project,
    view: &TimelineView,
    local_x: f64,
    y: f64,
    threshold_px: f64,
) -> Option<usize> {
    if !local_x.is_finite()
        || !y.is_finite()
        || !threshold_px.is_finite()
        || threshold_px < 0.0
        || local_x < 0.0
        || local_x > view.width
        || !(song_top()..song_top() + song_h()).contains(&y)
        || !view.px_per_sec.is_finite()
        || view.px_per_sec <= 0.0
    {
        return None;
    }
    let threshold = threshold_px / view.px_per_sec;
    let index = timeline_edit::nearest_song_marker(project, view.time(local_x), threshold)?;
    let montage = timeline_edit::song_marker_montage_time(project, index)?;
    let total = view.total_duration;
    if !montage.is_finite()
        || montage < -KNOCK_EPSILON
        || (total.is_finite() && montage > total + KNOCK_EPSILON)
    {
        return None;
    }
    Some(index)
}

/// Snaps a dragged song-marker target montage time to the nearest detected knock within
/// [`SNAP_PX`] when snap is enabled (ties pick the earlier knock). `None` keeps the raw target.
pub fn snap_marker_target(
    target: f64,
    knock_times: &[f64],
    px_per_sec: f64,
    snap: bool,
) -> Option<f64> {
    if !snap || !target.is_finite() {
        return None;
    }
    snap_to_targets(target, knock_times, px_per_sec, SNAP_PX)
}

/// Whether a new song-row press at `(x, y)` completes a double-click with the previous plain
/// song press: at most 400 ms and 6 px apart.
pub fn is_song_double_press(
    previous: Option<(Instant, f64, f64)>,
    now: Instant,
    x: f64,
    y: f64,
) -> bool {
    let Some((at, last_x, last_y)) = previous else {
        return false;
    };
    now.checked_duration_since(at)
        .is_some_and(|elapsed| elapsed <= SONG_DOUBLE_CLICK_WINDOW)
        && (x - last_x).abs() <= SONG_DOUBLE_CLICK_PX
        && (y - last_y).abs() <= SONG_DOUBLE_CLICK_PX
}

/// What Delete should remove: a valid selected song marker takes priority over the selected
/// clip; otherwise fall back to the clip when one is selected.
pub fn timeline_delete_target(
    selected_marker: Option<usize>,
    marker_count: usize,
    has_selected_clip: bool,
) -> Option<TimelineDeleteTarget> {
    if let Some(index) = selected_marker.filter(|&index| index < marker_count) {
        Some(TimelineDeleteTarget::SongMarker(index))
    } else if has_selected_clip {
        Some(TimelineDeleteTarget::Clip)
    } else {
        None
    }
}

/// Keeps a selected song marker only while it still points at an existing marker.
pub fn clamp_song_marker_selection(selected: Option<usize>, project: &Project) -> Option<usize> {
    let count = project
        .music
        .as_ref()
        .map_or(0, |music| music.beat_markers.len());
    selected.filter(|&index| index < count)
}

/// Enablement of the song beat marker commands in the overflow "More" menu: add at the
/// playhead (song exists and playhead inside the timeline) and remove the selected marker.
pub fn overflow_beat_marker_menu_state(
    project: &Project,
    layout: &TimelineLayout,
    playhead: f64,
    selected_marker: Option<usize>,
) -> BeatMarkerMenuState {
    let has_song = project.music.is_some();
    let duration = layout.duration();
    let add = has_song
        && layout.total_frames > 0
        && playhead.is_finite()
        && playhead >= -KNOCK_EPSILON
        && playhead <= duration + KNOCK_EPSILON;
    let marker_count = project
        .music
        .as_ref()
        .map_or(0, |music| music.beat_markers.len());
    let remove = has_song && selected_marker.is_some_and(|index| index < marker_count);
    BeatMarkerMenuState { add, remove }
}

/// Enablement of the canvas context-menu beat marker commands: add at the right-clicked
/// montage time (song exists and time within the timeline) and remove the marker under the
/// right-click.
pub fn context_beat_marker_menu_state(
    project: &Project,
    layout: &TimelineLayout,
    time: f64,
    marker_index: Option<usize>,
) -> BeatMarkerMenuState {
    let has_song = project.music.is_some();
    let duration = layout.duration();
    let add = has_song
        && layout.total_frames > 0
        && time.is_finite()
        && time >= -KNOCK_EPSILON
        && time <= duration + KNOCK_EPSILON;
    let marker_count = project
        .music
        .as_ref()
        .map_or(0, |music| music.beat_markers.len());
    let remove = has_song && marker_index.is_some_and(|index| index < marker_count);
    BeatMarkerMenuState { add, remove }
}

/// Track band under canvas `y`, used to remember where a right-click happened.
pub fn timeline_context_track(y: f64) -> TimelineContextTrack {
    if !y.is_finite() || y < 0.0 {
        return TimelineContextTrack::Other;
    }
    if y < RULER_H {
        TimelineContextTrack::Ruler
    } else if (VIDEO_TOP..VIDEO_TOP + video_h()).contains(&y) {
        TimelineContextTrack::Video
    } else if in_game_sound(y) {
        TimelineContextTrack::GameSound
    } else if (song_top()..song_top() + song_h()).contains(&y) {
        TimelineContextTrack::Song
    } else {
        TimelineContextTrack::Other
    }
}

fn in_game_sound(y: f64) -> bool {
    (game_top()..game_top() + game_h()).contains(&y)
}

pub(crate) fn shot_level_y(level: u8) -> f64 {
    let level = f64::from(level.min(200)) / 100.0;
    let fraction = (level + level.min(1.0)) / 3.0;
    game_top() + game_h() - 3.0 - fraction * (game_h() - 6.0)
}

fn shot_level_at_y(y: f64) -> u8 {
    let fraction = ((shot_level_y(0) - y) / (shot_level_y(0) - shot_level_y(200)))
        .clamp(0.0, 1.0);
    (150.0 * fraction + 150.0 * (fraction - 2.0 / 3.0).max(0.0)).round() as u8
}

/// The shot to show after going from `old` to `new`: one that is new or different, else the
/// first that moved, else the one that took a removed shot's place.
pub(crate) fn first_changed_shot(old: &[Shot], new: &[Shot]) -> Option<String> {
    let by_id: std::collections::HashMap<&str, &Shot> =
        old.iter().map(|shot| (shot.id.as_str(), shot)).collect();
    if let Some(shot) = new
        .iter()
        .find(|shot| by_id.get(shot.id.as_str()) != Some(shot))
    {
        return Some(shot.id.clone());
    }
    let at = (0..old.len()).find(|&i| new.get(i).map(|shot| &shot.id) != Some(&old[i].id))?;
    new.get(at.min(new.len().saturating_sub(1)))
        .map(|shot| shot.id.clone())
}

/// Whether a mouse button is down now.
pub(crate) fn pointer_held() -> bool {
    [VK_LBUTTON, VK_RBUTTON]
        .iter()
        .any(|&button| unsafe { GetAsyncKeyState(i32::from(button)) } < 0)
}

/// Whether a volume/mute change should merge into the previous history entry instead of
/// recording another one (same control and within the coalesce window).
pub fn coalesce_should_merge(
    last_key: Option<&str>,
    last_at: Option<Instant>,
    key: &str,
    now: Instant,
    window: Duration,
) -> bool {
    match (last_key, last_at) {
        (Some(previous), Some(at)) if previous == key => now
            .checked_duration_since(at)
            .is_some_and(|elapsed| elapsed < window),
        _ => false,
    }
}

/// The undo snapshot for `project`.
pub fn edit_snapshot_of(project: &Project) -> EditSnapshot {
    EditSnapshot {
        files: project.files.clone(),
        excluded_files: project.excluded_files.clone(),
        analyzed_sources: project.analyzed_sources.clone(),
        group_enabled: project.group_enabled,
        events: project.events.clone(),
        selected_files: Vec::new(),
        selected_shots: Vec::new(),
        shots: project.shots.clone(),
        music: project.music.clone(),
        beat_grid: project.beat_grid.clone(),
        export: project.export.clone(),
        name: project.name.clone(),
    }
}

/// Restores all snapshot-owned fields into `project`.
pub fn apply_snapshot(project: &mut Project, snapshot: &EditSnapshot) {
    project.files = snapshot.files.clone();
    project.excluded_files.clone_from(&snapshot.excluded_files);
    project
        .analyzed_sources
        .clone_from(&snapshot.analyzed_sources);
    project.group_enabled = snapshot.group_enabled;
    project.events = snapshot.events.clone();
    project.shots = snapshot.shots.clone();
    project.music = snapshot.music.clone();
    project.beat_grid.clone_from(&snapshot.beat_grid);
    project.export.clone_from(&snapshot.export);
    project.name.clone_from(&snapshot.name);
}

/// Whether Start here / End here is valid for `shot_id` at timeline `frame`: strictly inside
/// its included clip with at least 6 frames on each side and 0.10 s of source on both sides.
pub fn trim_edge_at_frame_valid(
    project: &Project,
    layout: &TimelineLayout,
    shot_id: &str,
    frame: i64,
) -> bool {
    let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == shot_id) else {
        return false;
    };
    let Some(shot) = project
        .shots
        .get(clip.shot_index)
        .filter(|shot| shot.id == shot_id)
    else {
        return false;
    };
    let offset = frame - clip.start_frame;
    if offset < MIN_SHOT_FRAMES || clip.frames - offset < MIN_SHOT_FRAMES {
        return false;
    }
    let source_time = clip.source_time_at(offset);
    let minimum = MIN_SHOT_SECONDS - 1e-9;
    source_time - shot.start >= minimum && shot.end - source_time >= minimum
}

/// Enabled/disabled state of the timeline context and overflow menu items.
pub fn timeline_menu_state(
    project: &Project,
    layout: &TimelineLayout,
    target_shot: Option<&str>,
    edge_frame: i64,
    playhead_frame: i64,
    range: Option<(i64, i64)>,
) -> TimelineMenuState {
    let target_clip = target_shot.and_then(|id| {
        layout
            .clips
            .iter()
            .find(|clip| clip.shot_id == id)
            .map(|_| id)
    });
    let included = target_clip.is_some();
    let trim_valid =
        target_clip.is_some_and(|id| trim_edge_at_frame_valid(project, layout, id, edge_frame));
    TimelineMenuState {
        duplicate: included,
        start_here: trim_valid,
        end_here: trim_valid,
        reset_range: target_shot
            .and_then(|id| project.shot(id))
            .is_some_and(|shot| !shot.is_detected_range()),
        split: split_target(project, layout, playhead_frame as f64 * FRAME_SECONDS).is_some(),
        remove: included,
        clear_range: selected_range_frames(range).is_some(),
        starred: target_shot
            .and_then(|id| project.shot(id))
            .map(|shot| shot.starred),
        add_beat_marker: false,
        remove_beat_marker: false,
    }
}

/// With several clips selected, the timeline menu keeps the batch actions and disables the
/// single-clip edits (start/end here, reset range, split).
pub fn timeline_menu_state_for_selection(
    mut state: TimelineMenuState,
    multiple_selected: bool,
) -> TimelineMenuState {
    if multiple_selected {
        state.start_here = false;
        state.end_here = false;
        state.reset_range = false;
        state.split = false;
    }
    state
}

/// Native menu items for the overflow button (`overflow = true`) and canvas right-click
/// context menu. Keys are prefixed so the action handler knows which target (menu
/// selection/playhead vs right-click point) to use.
fn timeline_menu_items(state: TimelineMenuState, prefix: &str, overflow: bool) -> Vec<MenuItem> {
    let item = |enabled: bool, action: &str, label: &str| {
        let key = format!("{prefix}{action}");
        if enabled {
            MenuItem::item(key, label)
        } else {
            MenuItem::disabled(key, label)
        }
    };
    let (add_label, remove_label) = if overflow {
        ("Add beat marker at playhead", "Remove selected beat marker")
    } else {
        ("Add beat marker", "Remove beat marker")
    };
    let mut items = vec![
        item(
            state.duplicate,
            "Duplicate clip",
            "Duplicate clip    Ctrl+Shift+/",
        ),
        if state.starred == Some(true) {
            item(true, "Unstar", "Unstar")
        } else {
            item(state.starred.is_some(), "Star", "Star")
        },
        item(state.start_here, "Start here", "Start here    Q"),
        item(state.end_here, "End here", "End here    W"),
        item(
            state.reset_range,
            "Reset to detected range",
            "Reset to detected range",
        ),
        MenuItem::separator(format!("{prefix}separator-1")),
        item(
            state.split,
            "Split at playhead",
            "Split at playhead    Ctrl+K",
        ),
        item(
            state.remove,
            "Remove from timeline",
            "Remove from timeline    Delete",
        ),
        MenuItem::separator(format!("{prefix}separator-2")),
        item(state.add_beat_marker, add_label, add_label),
        item(state.remove_beat_marker, remove_label, remove_label),
        MenuItem::separator(format!("{prefix}separator-3")),
        item(
            state.clear_range,
            "Clear range",
            "Clear range    Ctrl+Shift+X",
        ),
    ];
    if overflow {
        items.push(MenuItem::separator(format!("{prefix}separator-4")));
        items.push(MenuItem::item(
            format!("{prefix}Keyboard shortcuts"),
            "Keyboard shortcuts",
        ));
    }
    items
}

/// Clip under a pointer in the video track (time-area local `local_x`, canvas `y`).
pub fn clip_index_at_pointer(
    layout: &TimelineLayout,
    view: &TimelineView,
    local_x: f64,
    y: f64,
) -> Option<usize> {
    if !local_x.is_finite()
        || !y.is_finite()
        || local_x < 0.0
        || local_x >= view.width
        || (!(VIDEO_TOP..VIDEO_TOP + video_h()).contains(&y) && !in_game_sound(y))
    {
        return None;
    }
    let time = view.time(local_x);
    layout
        .clips
        .iter()
        .position(|clip| time >= clip.start_time() && time < clip.end_time())
}

/// Seek target for the proxy player at timeline `time`: clamped to the timeline and kept one
/// frame clear of the end so the player stays seekable.
pub fn playback_seek_time(time: f64, total_duration: f64) -> f64 {
    let total = sanitize_total(total_duration);
    let time = if time.is_finite() {
        time.clamp(0.0, total)
    } else {
        0.0
    };
    time.min((total - FRAME_SECONDS).max(0.0))
}

/// Clips a pixel span to `[0, width]`, keeping at least one pixel visible for tiny clips.
pub fn visible_px_span(x0: f64, x1: f64, width: f64) -> Option<(f64, f64)> {
    if width <= 0.0 || !x0.is_finite() || !x1.is_finite() || x1 <= x0 || x1 <= 0.0 || x0 >= width {
        return None;
    }
    let left = x0.max(0.0);
    let mut right = x1.min(width);
    if right - left < 1.0 {
        if left + 1.0 <= width {
            right = left + 1.0;
        } else {
            return Some(((width - 1.0).max(0.0), width));
        }
    }
    Some((left, right))
}

/// Reorder target for a drop at timeline `time`: number of included clips (excluding the
/// dragged one, packed without it) whose center lies before `time`.
pub fn reorder_target(layout: &TimelineLayout, dragged_id: &str, time: f64) -> usize {
    let mut elapsed = 0.0;
    let mut target = 0usize;
    for clip in &layout.clips {
        if clip.shot_id == dragged_id {
            continue;
        }
        let center = elapsed + clip.duration_time() / 2.0;
        if center < time {
            target += 1;
        }
        elapsed += clip.duration_time();
    }
    target.min(layout.clips.len().saturating_sub(1))
}

/// Timeline time of the insertion marker for `target` among the remaining clips.
pub fn reorder_marker_time(layout: &TimelineLayout, dragged_id: &str, target: usize) -> f64 {
    let mut elapsed = 0.0;
    let mut index = 0usize;
    for clip in &layout.clips {
        if clip.shot_id == dragged_id {
            continue;
        }
        if index == target {
            return elapsed;
        }
        elapsed += clip.duration_time();
        index += 1;
    }
    elapsed
}

/// Insertion index (0..=remaining count) for a block of selected clips dragged in the
/// timeline, counting the remaining clips whose centre lies before `time`.
pub fn reorder_block_target(layout: &TimelineLayout, group: &[String], time: f64) -> usize {
    let mut elapsed = 0.0;
    let mut target = 0usize;
    for clip in &layout.clips {
        if group.iter().any(|id| id == &clip.shot_id) {
            continue;
        }
        let center = elapsed + clip.duration_time() / 2.0;
        if center < time {
            target += 1;
        }
        elapsed += clip.duration_time();
    }
    target
}

/// Timeline time of the insertion marker for a block of selected clips at `target` among
/// the remaining clips.
pub fn reorder_block_marker_time(
    layout: &TimelineLayout,
    group: &[String],
    target: usize,
) -> f64 {
    let mut elapsed = 0.0;
    let mut index = 0usize;
    for clip in &layout.clips {
        if group.iter().any(|id| id == &clip.shot_id) {
            continue;
        }
        if index == target {
            return elapsed;
        }
        elapsed += clip.duration_time();
        index += 1;
    }
    elapsed
}

/// The level of one shot after dragging by `delta` steps, clamped to 0..=200.
pub(crate) fn level_after_delta(start: u8, delta: i32) -> u8 {
    (i32::from(start) + delta).clamp(0, 200) as u8
}

/// Clip index and absolute timeline frame when the playhead can split that clip, mirroring
/// the core split guard (at least `MIN_SHOT_FRAMES` on each side and `MIN_SHOT_SECONDS` of
/// source time for both halves).
pub fn split_target(
    project: &Project,
    layout: &TimelineLayout,
    playhead: f64,
) -> Option<(usize, i64)> {
    let frame = seconds_to_frames(playhead);
    let (index, offset) = layout.clip_at_timeline_frame(frame)?;
    let clip = layout.clips.get(index)?;
    if offset < MIN_SHOT_FRAMES || clip.frames - offset < MIN_SHOT_FRAMES {
        return None;
    }
    let shot = project.shots.get(clip.shot_index)?;
    if shot.id != clip.shot_id {
        return None;
    }
    let split_time = clip.source_time_at(offset);
    let minimum = MIN_SHOT_SECONDS - 1e-9;
    if split_time - shot.start < minimum || shot.end - split_time < minimum {
        return None;
    }
    Some((index, frame))
}

/// Cut boundaries in timeline seconds: `0`, then every clip end.
pub fn cut_boundaries(layout: &TimelineLayout) -> Vec<f64> {
    let mut boundaries = Vec::with_capacity(layout.clips.len() + 1);
    boundaries.push(0.0);
    boundaries.extend(layout.clips.iter().map(|clip| clip.end_time()));
    boundaries
}

/// Nearest cut strictly before the playhead by more than half a frame.
pub fn previous_cut(boundaries: &[f64], playhead: f64) -> Option<f64> {
    let guard = 0.5 * FRAME_SECONDS;
    boundaries
        .iter()
        .copied()
        .filter(|&time| time.is_finite() && time < playhead - guard)
        .fold(None, |acc: Option<f64>, time| {
            Some(acc.map_or(time, |current| current.max(time)))
        })
}

/// Nearest cut strictly after the playhead by more than half a frame.
pub fn next_cut(boundaries: &[f64], playhead: f64) -> Option<f64> {
    let guard = 0.5 * FRAME_SECONDS;
    boundaries
        .iter()
        .copied()
        .filter(|&time| time.is_finite() && time > playhead + guard)
        .min_by(f64::total_cmp)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl App {
    pub(crate) fn edit_snapshot(&self) -> EditSnapshot {
        let mut snapshot = edit_snapshot_of(&self.project);
        snapshot.selected_files = self.selected_files.clone();
        snapshot.selected_shots = self.selected_shots.clone();
        snapshot
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: EditSnapshot) {
        if self.project.music != snapshot.music {
            self.song_revision = self.song_revision.wrapping_add(1);
            self.cancel_song_fetch();
        }
        let files_changed = self.project.files != snapshot.files;
        let inclusion_changed = files_changed
            || self.project.excluded_files != snapshot.excluded_files
            || self.project.group_enabled != snapshot.group_enabled;
        apply_snapshot(&mut self.project, &snapshot);
        self.selected_shots = snapshot
            .selected_shots
            .iter()
            .filter(|id| self.project.shot(id).is_some())
            .cloned()
            .collect();
        self.shots_anchor = None;
        if files_changed {
            // Undoing a removal brings the clips back and selects them again, as they were
            // selected when the removal happened.
            self.selected_files = snapshot
                .selected_files
                .iter()
                .filter(|id| self.project.file(id).is_some())
                .cloned()
                .collect();
            self.files_anchor = None;
        }
        if inclusion_changed {
            // Clip checks change what the timeline and preview show, so the engine re-plans.
            self.stop_timeline_playback();
            self.preview.stop();
            self.reset_timeline_media();
        }
    }

    /// Restores an undo or redo state and shows what changed: the first shot that differs is
    /// selected and the timeline scrolled to it.
    pub(crate) fn restore_and_reveal(
        &mut self,
        snapshot: EditSnapshot,
        context: &ComponentContext<Self>,
    ) {
        let changed = first_changed_shot(&self.project.shots, &snapshot.shots);
        let restore_empty = snapshot.selected_shots.is_empty();
        self.restore_snapshot(snapshot);
        self.sync_preview_levels();
        if restore_empty {
            // The snapshot had nothing selected: keep it that way even though the preview
            // would otherwise pick a clip to show.
            self.after_shots_replaced(context);
            self.selected_shots.clear();
            self.shots_anchor = None;
            self.selected_shot = None;
            self.preview.stop();
            return;
        }
        // The snapshot restores the exact selection; the primary shot stays inside it, and
        // when nothing was selected the changed shot becomes the single selection.
        if self.selected_shots.is_empty()
            && let Some(id) = changed.clone()
            && self.project.shot(&id).is_some()
        {
            self.select_single_shot(&id);
        } else if let Some(id) = changed.clone()
            && self.selected_shots.contains(&id)
        {
            self.selected_shot = Some(id);
        }
        if self
            .selected_shot
            .as_ref()
            .is_none_or(|id| !self.selected_shots.contains(id))
        {
            self.selected_shot = self.selected_shots.last().cloned();
        }
        if self
            .shots_anchor
            .as_ref()
            .is_some_and(|id| !self.selected_shots.contains(id))
        {
            self.shots_anchor = self.selected_shot.clone();
        }
        self.after_shots_replaced(context);
        let Some(id) = self
            .selected_shot
            .clone()
            .filter(|id| self.selected_shots.contains(id))
            .or(changed)
        else {
            return;
        };
        let layout = TimelineLayout::from_project(&self.project);
        let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == id) else {
            return;
        };
        let (start, total) = (clip.start_time(), layout.duration());
        if self.tab == Tab::Editor {
            self.select_shot_for_timeline(&id, context);
        }
        let view = self.timeline.view_for(total);
        if let Some(to) = page_start(view.view_start, view.visible_span(), start) {
            self.timeline.set_scroll(to, total);
        }
    }

    pub(crate) fn reset_history_coalesce(&mut self) {
        self.history_coalesce_key = None;
        self.history_coalesce_at = None;
        self.history_coalesce_held = false;
    }

    pub(crate) fn record_history(&mut self, before: EditSnapshot) {
        self.reset_history_coalesce();
        self.history.record(before);
    }

    /// Records one history entry for the first change of a control and merges follow-up changes
    /// of the same control inside [`LEVEL_COALESCE_WINDOW`] into that entry.
    pub(crate) fn record_coalesced_history(&mut self, key: &'static str, before: EditSnapshot) {
        let now = Instant::now();
        let same_drag = self.history_coalesce_held && self.history_coalesce_key == Some(key);
        self.history_coalesce_held = pointer_held();
        if same_drag
            || coalesce_should_merge(
                self.history_coalesce_key,
                self.history_coalesce_at,
                key,
                now,
                LEVEL_COALESCE_WINDOW,
            )
        {
            self.history_coalesce_at = Some(now);
        } else {
            self.history.record(before);
            self.history_coalesce_key = Some(key);
            self.history_coalesce_at = Some(now);
        }
    }

    pub(crate) fn timeline_clamp_playhead(&mut self) {
        let total = TimelineLayout::from_project(&self.project).duration();
        self.timeline.playhead = self.timeline.playhead.clamp(0.0, total);
    }

    /// Ends timeline interaction and stops preview and playback (tab leave, export start,
    /// project swap). Does not reopen a source preview.
    pub(crate) fn leave_shots(&mut self) {
        self.pause_prep();
        self.pause_scrub_backfill();
        self.beat_sync.cancel();
        self.timeline.drag = None;
        self.timeline.clear_zoom_lock();
        self.timeline.cancel_state = None;
        self.timeline.focused = false;
        self.timeline.hover_y = -1.0;
        self.timeline.last_song_press = None;
        self.context_menu = None;
        self.stop_timeline_playback();
        self.pause_timeline_media();
        self.preview.stop();
        self.selected_shots.clear();
        self.shots_anchor = None;
        self.last_list = None;
    }

    /// Stops playback and keeps the last frame on screen. Returns whether playback was running.
    pub(crate) fn stop_timeline_playback(&mut self) -> bool {
        let was_playing = self.playback.playing;
        self.playback.generation = self.playback.generation.wrapping_add(1);
        self.playback.playing = false;
        self.playback.timer = None;
        self.playback.progress = None;
        self.preview.pause();
        if was_playing {
            self.trace.log("invalidate", "playing=true");
        }
        was_playing
    }

    /// Stops playback because an edit or project change altered the montage. The engine reloads
    /// the new plan at the playhead.
    pub(crate) fn invalidate_timeline_playback(&mut self, context: &ComponentContext<Self>) {
        self.stop_timeline_playback();
        let frame = seconds_to_frames(self.timeline.playhead);
        if self.sync_montage(frame).is_none() && self.tab == Tab::Editor {
            self.preview_selected_shot(context);
        }
    }

    /// Returns whether a plan was sent, or `None` if there is no montage to preview.
    pub(crate) fn sync_montage(&mut self, frame: i64) -> Option<bool> {
        let plan = borncut_playback::Plan::from_project(&self.project);
        if self.preview.drop_lost_montage() {
            self.playback.loaded = None;
        }
        if plan.clips.is_empty() || self.preview.ensure_montage().is_none() {
            return None;
        }
        if self.playback.loaded.as_ref() != Some(&plan) {
            let frame = frame.clamp(0, (plan.total - 1).max(0));
            if let Some(engine) = self.preview.montage() {
                engine.load(plan.clone(), frame);
            }
            self.playback.loaded = Some(plan);
            return Some(true);
        }
        Some(false)
    }

    /// Hands a playing montage its new plan without interrupting it (an import landed).
    pub(crate) fn update_montage(&mut self) {
        let plan = borncut_playback::Plan::from_project(&self.project);
        if self.playback.loaded.as_ref() != Some(&plan)
            && let Some(engine) = self.preview.montage()
        {
            engine.update(plan.clone());
            self.playback.loaded = Some(plan);
        }
    }

    pub(crate) fn sync_preview_levels(&mut self) {
        if let Some(plan) = self.playback.loaded.as_mut()
            && let Some(engine) = self.preview.montage()
        {
            let levels = borncut_playback::Levels::from_project(&self.project);
            if plan.levels != levels {
                engine.set_levels(levels, false);
                plan.levels = levels;
            }
        }
    }

    /// Shows montage `frame` exactly, keeping the current play state.
    pub(crate) fn preview_montage_frame(&mut self, frame: i64) -> bool {
        let Some(loaded) = self.sync_montage(frame) else {
            return false;
        };
        let editing_picture = std::mem::take(&mut self.preview.editing_picture);
        if !loaded
            && let Some(engine) = self.preview.montage()
            && (editing_picture || engine.status().frame != frame)
        {
            engine.seek(frame);
        }
        self.preview.show_montage();
        true
    }

    fn prepared_scrub_target(&mut self, clip: &TimelineClip, frame: i64) -> Option<borncut_playback::ScrubTarget> {
        let shot = self.project.shots.get(clip.shot_index)?;
        let path = self.project.file(&shot.source)?.path.clone();
        let time = clip.source_time_at(frame);
        let jump = self.preview.scrub_source.as_ref().is_none_or(|(last, previous)| {
            last != &path || (previous - time).abs() >= 0.45
        });
        self.preview.scrub_source = Some((path.clone(), time));
        if jump {
            self.prioritize_scrub_source(&path);
        }
        let directory = self.prepared.get(&path).map(|entry| entry.dir.clone());
        let thumbnail = self.thumbs.get(&shot.id).cloned().filter(|_| {
            self.project.file(&shot.source).is_some_and(|file| {
                file.width != 0 && file.height != 0 && file.width * 9 == file.height * 16
            })
        });
        (jump && !self.playback.playing && (directory.is_some() || thumbnail.is_some())).then(|| borncut_playback::ScrubTarget {
            directory,
            thumbnail,
            path,
            time,
            start: clip.source_time_at(0),
            end: clip.source_time_at(clip.frames),
        })
    }

    /// Montage frame that shows source time `source_time` of an included shot.
    pub(crate) fn montage_frame_for(&self, shot_id: &str, source_time: f64) -> Option<i64> {
        let layout = TimelineLayout::from_project(&self.project);
        let clip = layout.clips.iter().find(|clip| clip.shot_id == shot_id)?;
        let source = (source_time / FRAME_SECONDS).round() as i64;
        let source = source.clamp(clip.source_in_frame, clip.source_out_frame - 1);
        Some(clip.start_frame + (source - clip.source_in_frame))
    }

    /// Pauses playback and keeps the montage on the frame it stopped at.
    pub(crate) fn pause_timeline_playback(&mut self) {
        if !self.playback.playing {
            return;
        }
        let frame = self.preview.montage().map(|engine| engine.status().frame);
        self.stop_timeline_playback();
        if let Some(frame) = frame {
            self.timeline.playhead = TimelineLayout::frame_to_time(frame);
        }
        self.trace
            .log("pause", format!("pos={:.3}", self.timeline.playhead));
        self.fill_scrub_in_background();
    }

    fn timeline_playback_failed(&mut self, details: String) {
        self.stop_timeline_playback();
        self.notice = Some(Notice::error(
            "Couldn't prepare preview",
            "Timeline preview couldn't start.",
            details,
        ));
    }

    /// Full-width timeline card: toolbar, overview strip and the editing canvas.
    /// Playback ticks can be far apart while the playhead layer moves on its own, so a command
    /// that acts at the playhead first takes the engine's frame.
    pub(crate) fn refresh_playhead(&mut self) {
        if self.playback.playing
            && let Some(engine) = self.preview.montage()
        {
            let status = engine.status();
            if status.playing && !status.ended {
                self.timeline.playhead = TimelineLayout::frame_to_time(status.frame.max(0));
            }
        }
    }

    /// Runs the playhead's own layer exactly while the montage plays.
    pub(crate) fn sync_playhead(&mut self) {
        let frame = self.timeline.playhead * borncut_playback::FPS as f64;
        if !self.playback.playing {
            if self.playhead.running() {
                self.playhead.stop();
            }
        } else if self.playhead.running() {
            self.playhead.set_target(frame);
        } else if let Some(engine) = self.preview.montage() {
            let clock = engine.playhead_clock();
            self.playhead.start(self.preview.panel(), clock, frame);
        }
    }

    /// The playhead's own layer is showing it, so the timeline does not draw one.
    pub(crate) fn playhead_layer_live(&self) -> bool {
        self.playhead.running() && self.playhead.ready()
    }

    pub(crate) fn timeline_card(&self, context: &mut ViewContext<Self>) -> Border {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let view = self.timeline.view_for(total);
        let playhead = self.timeline.playhead_clamped(total);
        let toolbar = self.timeline_toolbar(&layout, &view, total, playhead, context);
        let canvas = self.timeline_canvas_view(&layout, &view, total, playhead, context);
        self.scroller.set_shown(
            crate::scroll::Shown {
                start: view.view_start,
                span: view.visible_span(),
                total,
                left: HEADER_W,
                width: view.width,
                height: canvas_h(),
                dark: self.dark,
            },
            context.callback(|message: Message| message),
            self.preview.panel(),
        );
        self.playhead.set_layout(PlayheadLayout {
            view_start: view.view_start,
            px_per_sec: view.px_per_sec,
            total,
            left: HEADER_W,
            width: view.width,
            bar: self.preview_width(),
            heights: [crate::transport::BAR_H, song_top() + song_h()],
            dark: self.dark,
        });
        // Over the tracks; pointer input passes through to them.
        let tracks_head: View = Grid::new()
            .element_ref(self.playhead.host(1))
            .grid_row(1)
            .width(1.0)
            .horizontal_alignment(HorizontalAlignment::Left)
            .is_hit_test_visible(false)
            .into();
        Border::new()
            .grid_row(1)
            .height(card_h())
            .padding(Thickness {
                left: CARD_PAD,
                top: 0.0,
                right: CARD_PAD,
                bottom: CARD_PAD,
            })
            .corner_radius(CornerRadius::uniform(8.0))
            .background(ThemeBrush::CardBackground)
            .border_brush(ThemeBrush::CardStroke)
            .border_thickness(Thickness::xy(0.0, 1.0))
            .on_pointer_entered({
                let warmer = self.preview.montage().map(|engine| engine.warmer());
                Callback::new(move |_: PointerEventInfo| {
                    if let Some(warmer) = &warmer {
                        warmer.warm();
                    }
                })
            })
            .content(Grid::new().children((
                Grid::new()
                    .margin(Thickness {
                        left: 0.0,
                        top: CARD_PAD,
                        right: 0.0,
                        bottom: 0.0,
                    })
                    .rows([
                        GridLength::Pixel(TOOLBAR_H),
                        GridLength::Pixel(canvas_h()),
                    ])
                    .row_spacing(CARD_ROW_GAP)
                    .children((
                        toolbar,
                        canvas,
                        self.hover_hosts(),
                        tracks_head,
                    )),
                self.row_grip(RowEdge::Card, context)
                    .vertical_alignment(VerticalAlignment::Top),
            )))
    }

    /// A strip that drags a row height: a hairline in the header, 8 px to grab.
    fn row_divider(&self, edge: RowEdge, top: f64, context: &mut ViewContext<Self>) -> View {
        let line = Rectangle::new()
            .fill(ThemeBrush::PrimaryText)
            .opacity(0.16)
            .height(1.0)
            .width(HEADER_W - 8.0);
        self.row_grip(edge, context)
            .width(HEADER_W - 2.0)
            .content(line)
            .canvas_top(top)
            .into()
    }

    fn row_grip(&self, edge: RowEdge, context: &mut ViewContext<Self>) -> Border {
        let send: Callback<Message> = context.callback(|message: Message| message);
        let (press, moved, release, lost) = (
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
        );
        Border::new()
            .height(8.0)
            .background(Color::transparent())
            .capture_pointer_on_press(true)
            .pointer_cursor(InputSystemCursorShape::SizeNorthSouth)
            .automation_name(match edge {
                RowEdge::Video => "Video track height",
                RowEdge::GameSound => "Game sound track height",
                RowEdge::Song => "Song track height",
                RowEdge::Card => "Timeline height",
            })
            .on_pointer_pressed(Callback::new(move |event: PointerEventInfo| {
                if event.is_left_button_pressed {
                    press.press_row(event.window_y);
                    send.call(Message::TimelineRowPress {
                        edge,
                        y: event.window_y,
                    });
                }
            }))
            .on_pointer_moved(Callback::new(move |event: PointerEventInfo| {
                moved.moved_row(event.window_y);
            }))
            .on_pointer_released(Callback::new(move |_: PointerEventInfo| release.release(None)))
            .on_pointer_capture_lost(Callback::new(move |()| lost.release(None)))
    }

    /// Where the hover highlight's composition visuals sit, over the canvas's top left.
    fn hover_hosts(&self) -> View {
        let hosts: Vec<View> = self
            .pointer
            .hosts()
            .chain(self.scroller.hosts())
            .map(|host| Grid::new().element_ref(host).into())
            .collect();
        Grid::new()
            .grid_row(1)
            .width(1.0)
            .horizontal_alignment(HorizontalAlignment::Left)
            .is_hit_test_visible(false)
            .children(hosts)
            .into()
    }

    fn timeline_toolbar(
        &self,
        layout: &TimelineLayout,
        view: &TimelineView,
        total: f64,
        playhead: f64,
        context: &mut ViewContext<Self>,
    ) -> View {
        let playhead_frame = seconds_to_frames(playhead);
        let mut menu_state = timeline_menu_state(
            &self.project,
            layout,
            self.selected_shot.as_deref(),
            playhead_frame,
            playhead_frame,
            self.timeline.range,
        );
        let marker_menu = overflow_beat_marker_menu_state(
            &self.project,
            layout,
            playhead,
            self.timeline.selected_song_marker,
        );
        menu_state.add_beat_marker = marker_menu.add;
        menu_state.remove_beat_marker = marker_menu.remove;
        let multiple_selected = self
            .selected_shot
            .as_ref()
            .is_some_and(|id| self.selected_shots.contains(id) && self.selected_shots.len() > 1);
        let menu_state = timeline_menu_state_for_selection(menu_state, multiple_selected);
        let can_split = menu_state.split;
        let can_remove = menu_state.remove;
        let can_remove_range = self.timeline.has_range();
        let (min_zoom, max_zoom) = self.timeline.zoom_limits(total);
        let can_zoom_in = total > 0.0 && view.px_per_sec < max_zoom - 1e-6;
        let can_zoom_out = total > 0.0 && view.px_per_sec > min_zoom + 1e-6;
        let can_fit = !self.timeline.is_at_fit(total);

        let text_button = |label: &'static str,
                           automation: &'static str,
                           enabled: bool,
                           message: fn() -> Message|
         -> View {
            let text = TextBlock::new()
                .text(label)
                .font_size(12.0)
                .foreground(ThemeBrush::PrimaryText)
                .opacity(if enabled { 1.0 } else { 0.42 });
            Button::new()
                .style(ButtonStyle::Subtle)
                .height(28.0)
                .min_height(28.0)
                .min_width(0.0)
                .padding(Thickness::xy(6.0, 4.0))
                .vertical_alignment(VerticalAlignment::Center)
                .opacity(1.0)
                .is_enabled(enabled)
                .content(text)
                .automation_name(automation)
                .on_click(context.callback(move |()| message()))
                .into()
        };
        let button = |glyph: &'static str,
                      label: &'static str,
                      enabled: bool,
                      message: fn() -> Message|
         -> View {
            let icon = FontIcon::new()
                .glyph(glyph)
                .font_size(16.0)
                .foreground(ThemeBrush::PrimaryText)
                .opacity(if enabled { 1.0 } else { 0.42 });
            Button::new()
                .style(ButtonStyle::Subtle)
                .width(32.0)
                .height(32.0)
                .min_width(32.0)
                .min_height(32.0)
                .padding(Thickness::uniform(0.0))
                .horizontal_content_alignment(HorizontalAlignment::Center)
                .vertical_content_alignment(VerticalAlignment::Center)
                .opacity(1.0)
                .is_enabled(enabled)
                .content(icon)
                .automation_name(label)
                .on_click(context.callback(move |()| message()))
                .tooltip(label)
        };
        let divider = || -> View {
            Border::new()
                .width(1.0)
                .height(18.0)
                .background(ThemeBrush::CardStroke)
                .vertical_alignment(VerticalAlignment::Center)
                .margin(Thickness::xy(4.0, 0.0))
                .is_hit_test_visible(false)
                .into()
        };
        let split = text_button("Split", "Split clip at playhead", can_split, || {
            Message::TimelineSplit
        });
        let remove = text_button("Remove", "Remove clip from timeline", can_remove, || {
            Message::TimelineRemove
        });
        let undo = text_button("Undo", "Undo", self.history.can_undo(), || Message::Undo);
        let redo = text_button("Redo", "Redo", self.history.can_redo(), || Message::Redo);
        let remove_range = text_button(
            "Remove range",
            "Remove selected range",
            can_remove_range,
            || Message::TimelineRemoveRange,
        );
        let sync = text_button(
            if self.beat_sync.running() {
                "Cancel sync"
            } else {
                "Sync to beat"
            },
            if self.beat_sync.running() { "Cancel sync" } else { "Sync to beat" },
            self.beat_sync.running() || crate::beat::can_sync(&self.project, layout),
            || Message::SyncToBeat,
        );
        let zoom_out = button("\u{E71F}", "Zoom out timeline", can_zoom_out, || {
            Message::TimelineZoomOut
        });
        let zoom_in = button("\u{E8A3}", "Zoom in timeline", can_zoom_in, || {
            Message::TimelineZoomIn
        });
        let fit = button("\u{E9A6}", "Fit timeline to window", can_fit, || {
            Message::TimelineFitAll
        });
        let snapping = self.timeline.snap;
        let snap = Button::new()
            .style(ButtonStyle::Subtle)
            .height(28.0)
            .min_height(28.0)
            .min_width(0.0)
            .padding(Thickness::xy(8.0, 0.0))
            .vertical_alignment(VerticalAlignment::Center)
            .automation_name(if snapping {
                "Snap to playhead and cuts, on"
            } else {
                "Snap to playhead and cuts"
            })
            .content(
                StackPanel::new().spacing(1.0).children((
                    StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(4.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        FontIcon::new()
                            .glyph("\u{E8B0}")
                            .font_size(14.0)
                            .foreground(ThemeBrush::PrimaryText),
                        TextBlock::new()
                            .text("Snap")
                            .font_size(12.0)
                            .vertical_alignment(VerticalAlignment::Center),
                    )),
                    Border::new()
                        .height(2.0)
                        .background(ThemeBrush::Accent)
                        .opacity(if snapping { 1.0 } else { 0.0 }),
                )),
            )
            .on_click(context.callback(move |()| Message::TimelineSnapToggled(!snapping)))
            .tooltip("Snap to playhead and cuts");
        let more_menu = Menu::new(
            timeline_menu_items(menu_state, "menu:", true),
            context.callback(|key: Key| {
                Message::TimelineMenuAction(key.as_str().unwrap_or_default().to_string())
            }),
        );
        let more = Button::new()
            .style(ButtonStyle::Subtle)
            .width(32.0)
            .height(32.0)
            .min_width(32.0)
            .min_height(32.0)
            .padding(Thickness::uniform(0.0))
            .horizontal_content_alignment(HorizontalAlignment::Center)
            .vertical_content_alignment(VerticalAlignment::Center)
            .content(
                FontIcon::new()
                    .glyph("\u{E712}")
                    .font_size(16.0)
                    .foreground(ThemeBrush::PrimaryText),
            )
            .automation_name("More timeline actions")
            .tooltip("More timeline actions")
            .menu(more_menu);
        let left = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Center)
            .horizontal_alignment(HorizontalAlignment::Left)
            .children(vec![
                split,
                remove,
                undo,
                redo,
                divider(),
                remove_range,
                sync,
            ]);
        let time = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                TextBlock::new()
                    .text(format_clock_precise(playhead))
                    .font_size(22.0)
                    .font_family("Consolas")
                    .foreground(ThemeBrush::PrimaryText),
                TextBlock::new()
                    .text(format!("/ {}", format_clock_precise(total)))
                    .font_size(12.0)
                    .font_family("Consolas")
                    .opacity(0.72)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .margin(Thickness::new(0.0, 0.0, 0.0, 3.0)),
            ));
        let right = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Center)
            .horizontal_alignment(HorizontalAlignment::Right)
            .grid_column(2)
            .children(vec![snap, divider(), zoom_out, zoom_in, fit, more]);
        Grid::new()
            .grid_row(0)
            .height(TOOLBAR_H)
            .columns([
                GridLength::Pixel(HEADER_W + 24.0),
                GridLength::STAR,
                GridLength::Auto,
            ])
            .children((time, Border::new().grid_column(1).content(left), right))
            .into()
    }

    /// Filmstrip tiles and game-audio waveform bars for visible clips (cloned cached tiles).
    fn clip_media_layers(&self, geometry: &MediaGeometry) -> Vec<View> {
        let mut layers = Vec::new();
        let mut waves = WavePaths::default();
        for tile in &geometry.tiles {
            let Some(image) = self.media.tiles.get(&tile.key) else {
                continue;
            };
            layers.push(
                image
                    .clone()
                    .width(tile.width)
                    .height(thumb_h())
                    .canvas_left(tile.x)
                    .canvas_top(VIDEO_TOP)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }
        for span in &geometry.clip_waves {
            let Some(peaks) = self.media.waves.get(&span.key) else {
                continue;
            };
            let Some(shot) = span.shot_index.and_then(|i| self.project.shots.get(i)) else {
                continue;
            };
            let bottom = shot_level_y(0);
            let band = bottom - shot_level_y(shot.audio.level);
            let gain = shot.audio.gain(self.project.export.effective_game_level());
            let scale = if shot.audio.level == 0 { 0.0 } else {
                gain * 100.0 / f64::from(shot.audio.level.min(200))
            };
            waves.add(span, peaks, band, bottom, true,
                if gain == 0.0 { 0.25 } else { 0.7 }, |_| scale);
        }
        layers.extend(waves.views());
        layers
    }

    /// Song waveform over the whole visible song. Silence is the flat line; anything audible
    /// stands above it, however quiet.
    fn song_wave_layers(&self, span: &WaveSpan, height: f64, view: &TimelineView, total: f64) -> Vec<View> {
        let Some(peaks) = self.media.waves.get(&span.key) else {
            return Vec::new();
        };
        let center = song_top() + height / 2.0;
        let gain = f64::from(self.project.export.effective_music_level().min(200)) / 100.0;
        let fade = self.project.music.as_ref().and_then(|music|
            borncut_core::render::song_fade(music.effective_end(music.duration) - music.effective_offset(), total));
        let mut waves = WavePaths::default();
        waves.add(span, peaks, height - SONG_WAVE_PAD, center, false,
            if gain == 0.0 { 0.25 } else { 0.8 },
            |pixel| {
                let time = view.time(pixel - HEADER_W);
                gain * fade.map_or(1.0, |(start, length)| (1.0 - (time - start) / length).clamp(0.0, 1.0))
            });
        waves.views()
    }

    fn timeline_canvas_view(
        &self,
        layout: &TimelineLayout,
        view: &TimelineView,
        total: f64,
        playhead: f64,
        context: &mut ViewContext<Self>,
    ) -> View {
        let width = view.width;
        let canvas_width = width + HEADER_W;
        let has_music = self.project.music.is_some();
        // At rest the cursor comes from the zones below; a drag keeps its own wherever it goes.
        let cursor = match self.timeline.drag {
            Some(_) => self.timeline.cursor_shape(layout, view, has_music),
            None => InputSystemCursorShape::Arrow,
        };
        let plan_key = media_plan_key(&self.project, layout, view, self.prepared_revision);
        let cached_plan = if self.media.plan_key == Some(plan_key) {
            self.media.cached_plan.as_ref()
        } else {
            None
        };
        let fallback_plan = cached_plan
            .is_none()
            .then(|| plan_timeline_media(&self.project, layout, view, &self.prepared));
        let empty_plan = MediaPlan::default();
        let media_plan = cached_plan
            .or(fallback_plan.as_ref())
            .unwrap_or(&empty_plan);
        let mut layers: Vec<View> = Vec::new();

        // Track bands start after the fixed header column.
        for (top, height) in [(VIDEO_TOP, video_h()), (game_top(), game_h()), (song_top(), song_h())] {
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::PrimaryText)
                    .opacity(0.055)
                    .width(width)
                    .height(height)
                    .radius_x(3.0)
                    .radius_y(3.0)
                    .canvas_left(HEADER_W)
                    .canvas_top(top)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        // Detected knock markers are recomputed every render from events + current layout.
        let knocks = knock_markers(&self.project);
        let snap_knock = match &self.timeline.drag {
            Some(TimelineDrag::SongMarker {
                snap_target: Some(target),
                ..
            }) => Some(*target),
            _ => None,
        };

        // Distinct range lane at the bottom of the ruler, separated from labels/ticks.
        if width > 0.0 {
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::PrimaryText)
                    .opacity(0.07)
                    .width(width)
                    .height(RANGE_LANE_H)
                    .radius_x(2.0)
                    .radius_y(2.0)
                    .canvas_left(HEADER_W)
                    .canvas_top(RANGE_LANE_TOP)
                    .is_hit_test_visible(false)
                    .into(),
            );
            if let Some((t0, t1)) = range_times(self.timeline.range)
                && let Some((left, right)) = visible_px_span(view.x(t0), view.x(t1), width)
            {
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::Accent)
                        .opacity(0.42)
                        .width(right - left)
                        .height(RANGE_LANE_H)
                        .radius_x(2.0)
                        .radius_y(2.0)
                        .canvas_left(HEADER_W + left)
                        .canvas_top(RANGE_LANE_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
                for edge in [view.x(t0), view.x(t1)] {
                    if (-0.5..=width + 0.5).contains(&edge) {
                        let edge = edge.clamp(0.0, (width - 1.0).max(0.0));
                        layers.push(
                            Rectangle::new()
                                .fill(ThemeBrush::Accent)
                                .width(1.0)
                                .height(RANGE_LANE_H)
                                .canvas_left(HEADER_W + edge)
                                .canvas_top(RANGE_LANE_TOP)
                                .is_hit_test_visible(false)
                                .into(),
                        );
                    }
                }
            }
        }

        // Ruler ticks at exact time positions and inset, clamped labels.
        let step = tick_step(view.px_per_sec);
        if total > 0.0 && step > 0.0 && width > 0.0 {
            let first_index = ((view.view_start.max(0.0)) / step - 1e-9).ceil().max(0.0) as i64;
            for k in 0..4096i64 {
                let tick_time = (first_index + k) as f64 * step;
                if tick_time > total + 1e-6 {
                    break;
                }
                let local_x = view.x(tick_time);
                if local_x > width + 0.5 {
                    break;
                }
                if local_x < -0.5 {
                    continue;
                }
                let tick_x = HEADER_W + local_x.clamp(0.0, (width - 1.0).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::PrimaryText)
                        .opacity(0.35)
                        .width(1.0)
                        .height(4.0)
                        .canvas_left(tick_x)
                        .canvas_top(RANGE_LANE_TOP - 4.0)
                        .is_hit_test_visible(false)
                        .into(),
                );
                let label = format_tick_label(tick_time, step);
                let label_width = tick_label_width(&label);
                let label_left = tick_label_left(local_x, label_width, HEADER_W, canvas_width);
                layers.push(
                    TextBlock::new()
                        .text(label)
                        .font_size(12.0)
                        .foreground(ThemeBrush::PrimaryText)
                        .opacity(0.8)
                        .canvas_left(label_left)
                        .canvas_top(2.0)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        // Clip fills (alternating accent opacity) clipped to the visible time pixels.
        let mut spans: Vec<Option<(f64, f64)>> = Vec::with_capacity(layout.clips.len());
        for (index, clip) in layout.clips.iter().enumerate() {
            let span = if total > 0.0 {
                visible_px_span(view.x(clip.start_time()), view.x(clip.end_time()), width)
            } else {
                None
            };
            spans.push(span);
            if let Some((left, right)) = span {
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::Accent)
                        .opacity(if index % 2 == 0 { 0.22 } else { 0.30 })
                        .width(right - left)
                        .height(video_h())
                        .radius_x(2.0)
                        .radius_y(2.0)
                        .canvas_left(HEADER_W + left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        for clip in &layout.clips {
            let left = view.x(clip.start_time()).max(0.0);
            let right = view.x(clip.end_time()).min(width);
            if right <= left { continue; }
            let shot = &self.project.shots[clip.shot_index];
            let selected = self.selected_shots.contains(&shot.id);
            let dragging = matches!(&self.timeline.drag,
                Some(TimelineDrag::ShotLevel { shot_id, .. }) if shot_id == &shot.id);
            let row_left = HEADER_W + left;
            let line = shot_level_y(shot.audio.level);
            let hovered = level_grab(left, right)
                .is_some_and(|grab| grab.contains(&self.timeline.hover_x))
                && (self.timeline.hover_y - line).abs() <= 5.0;
            layers.push(Rectangle::new()
                .fill(ThemeBrush::Accent)
                .opacity(if selected { 0.25 } else { 0.13 })
                .width((right - left - 1.0).max(0.0))
                .height(game_h())
                .canvas_left(row_left).canvas_top(game_top())
                .is_hit_test_visible(false).into());
            // A narrow block shows its line only when there is something to say.
            let wide = right - left >= 12.0;
            let changed = shot.audio.muted || shot.audio.level != 100;
            let inset = if wide { 3.0 } else { 0.5 };
            if wide || (changed && right - left >= TINY_CLIP_PX) {
                layers.push(Rectangle::new()
                    .fill(ThemeBrush::Accent)
                    .opacity(if hovered || dragging { 1.0 } else if shot.audio.muted { 0.3 } else { 0.72 })
                    .width(right - left - 2.0 * inset)
                    .height(if hovered || dragging { 2.0 } else { 1.0 })
                    .canvas_left(row_left + inset).canvas_top(line)
                    .is_hit_test_visible(false).into());
            }
            if dragging {
                layers.push(TextBlock::new().text(format!("{}%", shot.audio.level))
                    .foreground(ThemeBrush::PrimaryText).font_size(11.0)
                    .canvas_left(row_left + 4.0).canvas_top(game_top())
                    .is_hit_test_visible(false).into());
            }
        }
        // Filmstrips and game-audio waveforms sit under outlines and trim handles.
        layers.extend(self.clip_media_layers(&media_plan.geometry));

        // Visible span per clip, keyed by shot id, so knock ticks can be inset from cuts.
        let clip_spans: HashMap<&str, (f64, f64)> = layout
            .clips
            .iter()
            .enumerate()
            .filter_map(|(index, clip)| {
                spans[index].map(|(left, right)| (clip.shot_id.as_str(), (left, right)))
            })
            .collect();

        // Detected knock markers: warm amber 2 px ticks with a 5 px pennant head at the top of
        // the video row, above filmstrip content and below selection outlines. Ticks within
        // 6 px of a clip's visible edges are hidden (the cut already marks the boundary); all
        // detected knocks still stay available as snap targets.
        if total > 0.0 && width > 0.0 {
            for knock in &knocks {
                if !knock.montage_time.is_finite()
                    || knock.montage_time < 0.0
                    || knock.montage_time > total + KNOCK_EPSILON
                {
                    continue;
                }
                let local_x = view.x(knock.montage_time);
                if !(-0.5..=width + 0.5).contains(&local_x) {
                    continue;
                }
                let Some(&(clip_left, clip_right)) = clip_spans.get(knock.shot_id.as_str()) else {
                    continue;
                };
                if !knock_tick_visible(local_x, clip_left, clip_right, KNOCK_EDGE_INSET_PX) {
                    continue;
                }
                let is_snap = snap_knock.is_some_and(|target| {
                    (target - knock.montage_time).abs() <= KNOCK_DEDUPE_SECONDS
                });
                let x = local_x.clamp(0.0, width);
                let line_w = if is_snap { 3.0 } else { 2.0 };
                let line_left = (x - line_w / 2.0).clamp(0.0, (width - line_w).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(knock_marker_brush())
                        .opacity(if is_snap { 1.0 } else { 0.94 })
                        .width(line_w)
                        .height(video_h())
                        .canvas_left(HEADER_W + line_left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
                let head_w = 5.0_f64.min(width);
                let head_left = (x - head_w / 2.0).clamp(0.0, (width - head_w).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(knock_marker_brush())
                        .opacity(if is_snap { 1.0 } else { 0.94 })
                        .width(head_w)
                        .height(5.0)
                        .radius_x(1.0)
                        .radius_y(1.0)
                        .canvas_left(HEADER_W + head_left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        // One outline element per visible clip: selected clips get the accent outline in that
        // same element (no extra element per selected clip, so zoom and scroll stay as cheap
        // as before), then the primary clip's trim handles.
        let selected_id = self.selected_shot.as_deref();
        let mut primary_clip: Option<usize> = None;
        for (index, clip) in layout.clips.iter().enumerate() {
            let Some((left, right)) = spans[index] else {
                continue;
            };
            let selected = self.selected_shots.contains(&clip.shot_id);
            if selected && selected_id == Some(clip.shot_id.as_str()) {
                primary_clip = Some(index);
            }
            let (brush, thickness, radius) = if selected {
                (ThemeBrush::Accent, 2.0, 3.0)
            } else {
                (ThemeBrush::CardStroke, 1.0, 2.0)
            };
            layers.push(
                Border::new()
                    .width(right - left)
                    .height(video_h())
                    .corner_radius(CornerRadius::uniform(radius))
                    .border_brush(brush)
                    .border_thickness(Thickness::uniform(thickness))
                    .canvas_left(HEADER_W + left)
                    .canvas_top(VIDEO_TOP)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }
        if let Some(index) = primary_clip {
            let clip = &layout.clips[index];
            for edge_x in [view.x(clip.start_time()), view.x(clip.end_time())] {
                if edge_x >= 0.0 && edge_x <= width {
                    let bar_left = (edge_x - 1.5).clamp(0.0, (width - 3.0).max(0.0));
                    layers.push(
                        Rectangle::new()
                            .fill(ThemeBrush::PrimaryText)
                            .opacity(0.9)
                            .width(3.0)
                            .height(video_h())
                            .radius_x(1.5)
                            .radius_y(1.5)
                            .canvas_left(HEADER_W + bar_left)
                            .canvas_top(VIDEO_TOP)
                            .is_hit_test_visible(false)
                            .into(),
                    );
                }
            }
        }

        // Song strip: remaining song from the current offset, limited to the timeline.
        let song_strip = self.project.music.as_ref().and_then(|_| {
            let timeline_span = song_block_seconds(&self.project, total);
            if total > 0.0 && timeline_span > 0.0 {
                visible_px_span(view.x(0.0), view.x(timeline_span), width)
            } else {
                None
            }
        });
        if let Some((left, right)) = song_strip {
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::Accent)
                    .opacity(0.35)
                    .width(right - left)
                    .height(song_h())
                    .radius_x(3.0)
                    .radius_y(3.0)
                    .canvas_left(HEADER_W + left)
                    .canvas_top(song_top())
                    .is_hit_test_visible(false)
                    .into(),
            );
        }
        // The end being trimmed, bright green as on a clip.
        if let (Some(TimelineDrag::SongTrim { tail, .. }), Some((left, right))) =
            (&self.timeline.drag, song_strip)
        {
            layers.push(
                Rectangle::new()
                    .fill(Color::rgb(0x3d, 0xd6, 0x68))
                    .width(2.0)
                    .height(song_h())
                    .canvas_left(HEADER_W + if *tail { right - 2.0 } else { left })
                    .canvas_top(song_top())
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        self.pointer.set_scene(
            Scene {
                layout: layout.clone(),
                view: *view,
                has_music,
                song: song_strip,
                song_edges: song_edges(&self.project, total, view),
                dark: self.dark,
                selected: self.selected_clip(layout),
                edit: self.timeline.selected_edit.as_ref().and_then(|(id, kind)| {
                    let clip_index = layout.clips.iter().position(|clip| &clip.shot_id == id)?;
                    let drag = match &self.timeline.drag {
                        Some(TimelineDrag::Trim(drag)) => Some(drag),
                        _ => None,
                    };
                    Some(EditLine {
                        point: EditPoint {
                            clip: clip_index,
                            kind: *kind,
                        },
                        dragging: drag.is_some(),
                        at_limit: drag.is_some_and(|drag| drag.at_limit),
                    })
                }),
            },
            context.callback(|message: Message| message),
            self.preview.panel(),
        );
        #[cfg(feature = "pointer-probe")]
        self.attach_probe(layout, view, context);

        // Selected range highlight across the video and song tracks.
        if let Some((t0, t1)) = range_times(self.timeline.range)
            && let Some((left, right)) = visible_px_span(view.x(t0), view.x(t1), width)
        {
            let range_height = song_top() + song_h() - VIDEO_TOP;
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::Accent)
                    .opacity(0.16)
                    .width(right - left)
                    .height(range_height)
                    .radius_x(2.0)
                    .radius_y(2.0)
                    .canvas_left(HEADER_W + left)
                    .canvas_top(VIDEO_TOP)
                    .is_hit_test_visible(false)
                    .into(),
            );
            for edge in [view.x(t0), view.x(t1)] {
                if (-0.5..=width + 0.5).contains(&edge) {
                    let edge = edge.clamp(0.0, (width - 1.0).max(0.0));
                    layers.push(
                        Rectangle::new()
                            .fill(ThemeBrush::Accent)
                            .width(1.0)
                            .height(range_height)
                            .canvas_left(HEADER_W + edge)
                            .canvas_top(VIDEO_TOP)
                            .is_hit_test_visible(false)
                            .into(),
                    );
                }
            }
        }

        let titled = song_h() >= SONG_TITLE_ROW;
        let wave_h = song_h() - if titled { SONG_TITLE_H } else { 0.0 };
        if let Some(span) = &media_plan.geometry.song_wave {
            layers.extend(self.song_wave_layers(span, wave_h, view, total));
        }
        // The title stays at the left of the visible part of the song.
        let dragging_song = matches!(
            self.timeline.drag,
            Some(TimelineDrag::Song { .. } | TimelineDrag::SongTrim { .. })
        );
        let title_strip = song_strip.filter(|_| titled).and_then(|(left, right)| {
            let room = right - left - 2.0 * SONG_TITLE_PAD;
            song_title(&self.project, room, dragging_song).map(|text| (text, left, right, room))
        });
        if let Some((_, left, right, _)) = &title_strip {
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::CardBackground)
                    .width(right - left)
                    .height(SONG_TITLE_H)
                    .canvas_left(HEADER_W + left)
                    .canvas_top(song_top() + wave_h)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        if let Some(grid) = borncut_core::beat_sync::synced_grid(&self.project) {
            let offset = timeline_edit::song_offset(&self.project);
            let (beats, strong, shift) = match &self.timeline.drag {
                Some(TimelineDrag::Downbeat { preview: Some(preview), .. }) =>
                    (&preview.beats, &preview.strong, 0.0),
                _ => (&grid.beats, &grid.strong, grid.offset - offset),
            };
            for (frames, downbeat) in [(beats, false), (strong, true)] {
                let montage = |frame: i64| frame as f64 / 60.0 + shift;
                let first = frames.partition_point(|&frame| montage(frame) < view.time(0.0).max(0.0));
                for (i, &frame) in frames.iter().enumerate().skip(first) {
                    let time = montage(frame);
                    if time > total.min(view.time(width)).min(
                        self.project.music.as_ref().map_or(0.0, |song| song.effective_end(song.duration) - offset),
                    ) { break; }
                    if !downbeat && (strong.binary_search(&frame).is_ok()
                        || i.checked_sub(1).and_then(|i| frames.get(i)).is_some_and(|&previous|
                            (frame - previous) as f64 * view.px_per_sec / 60.0 < 8.0)
                        || frames.get(i + 1).is_some_and(|&next|
                            (next - frame) as f64 * view.px_per_sec / 60.0 < 8.0))
                    { continue; }
                    let dense = downbeat && [i.checked_sub(1), Some(i + 1)]
                        .into_iter().flatten().filter_map(|j| frames.get(j))
                        .any(|&other| (frame - other).abs() as f64 * view.px_per_sec / 60.0 < 8.0);
                    let tick_width = if downbeat && !dense { 1.5 } else { 1.0 };
                    layers.push(Rectangle::new()
                        .fill(if downbeat { ThemeBrush::Accent } else { ThemeBrush::PrimaryText })
                        .opacity(if dense { 0.48 } else if downbeat { 1.0 } else { 0.45 })
                        .width(tick_width)
                        .height(if dense { 7.0 } else if downbeat { 11.0 } else { 6.0 })
                        .canvas_left(HEADER_W + (view.x(time) - tick_width / 2.0).clamp(0.0, (width - tick_width).max(0.0)))
                        .canvas_top(song_top() + 1.0)
                        .is_hit_test_visible(false)
                        .into());
                }
            }
        }

        // Manual song beat markers: crisp vertical line with a halo/outline plus a small
        // diamond head. They may cross the chip background; chip text is drawn afterwards.
        let marker_count = self
            .project
            .music
            .as_ref()
            .map_or(0, |music| music.beat_markers.len());
        if total > 0.0 && width > 0.0 {
            for index in 0..marker_count {
                let Some(montage) = timeline_edit::song_marker_montage_time(&self.project, index)
                else {
                    continue;
                };
                if !montage.is_finite() || montage < 0.0 || montage > total + KNOCK_EPSILON {
                    continue;
                }
                let Some(px) = song_marker_px(&self.project, view, index) else {
                    continue;
                };
                if !(0.0..=width).contains(&px) {
                    continue;
                }
                let selected = self.timeline.selected_song_marker == Some(index);
                let (halo_w, line_w) = if selected { (5.0, 3.0) } else { (4.0, 2.0) };
                let halo_left = (px - halo_w / 2.0).clamp(0.0, (width - halo_w).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(if selected {
                            ThemeBrush::Accent
                        } else {
                            ThemeBrush::CardBackground
                        })
                        .opacity(if selected { 0.35 } else { 0.9 })
                        .width(halo_w)
                        .height(song_h())
                        .canvas_left(HEADER_W + halo_left)
                        .canvas_top(song_top())
                        .is_hit_test_visible(false)
                        .into(),
                );
                let line_left = (px - line_w / 2.0).clamp(0.0, (width - line_w).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(if selected {
                            ThemeBrush::Accent
                        } else {
                            ThemeBrush::PrimaryText
                        })
                        .opacity(if selected { 1.0 } else { 0.9 })
                        .width(line_w)
                        .height(song_h())
                        .canvas_left(HEADER_W + line_left)
                        .canvas_top(song_top())
                        .is_hit_test_visible(false)
                        .into(),
                );
                let head_left = (px - 5.0).clamp(0.0, (width - 10.0).max(0.0));
                layers.push(
                    TextBlock::new()
                        .text("◆")
                        .font_size(8.0)
                        .foreground(if selected {
                            ThemeBrush::Accent
                        } else {
                            ThemeBrush::PrimaryText
                        })
                        .opacity(if selected { 1.0 } else { 0.95 })
                        .width(10.0)
                        .text_alignment(TextAlignment::Center)
                        .canvas_left(HEADER_W + head_left)
                        .canvas_top(song_top() - 2.0)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        if let Some((text, left, _, room)) = &title_strip {
            layers.push(
                TextBlock::new()
                    .text(text.clone())
                    .font_size(12.0)
                    .foreground(ThemeBrush::PrimaryText)
                    .width(*room)
                    .text_wrapping(TextWrapping::NoWrap)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .canvas_left(HEADER_W + left + SONG_TITLE_PAD)
                    .canvas_top(song_top() + wave_h)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        // Reorder preview: tinted gap placeholder of the dragged clip's width at the insertion
        // point plus a strong 3 px Accent insertion bar spanning the video track.
        if let Some(TimelineDrag::Reorder { group, target, .. }) = &self.timeline.drag {
            let marker_time = reorder_block_marker_time(layout, group, *target);
            let marker_x = view.x(marker_time);
            let dragged_px = layout
                .clips
                .iter()
                .filter(|clip| group.contains(&clip.shot_id))
                .map(|clip| clip.duration_time())
                .sum::<f64>()
                * view.px_per_sec;
            let gap_left = marker_x.max(0.0);
            let gap_right = (marker_x + dragged_px).min(width);
            if gap_right - gap_left > 0.5 {
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::Accent)
                        .opacity(0.18)
                        .width(gap_right - gap_left)
                        .height(video_h())
                        .radius_x(2.0)
                        .radius_y(2.0)
                        .canvas_left(HEADER_W + gap_left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
            if (-3.0..=width + 3.0).contains(&marker_x) {
                let left = (marker_x - 1.5).clamp(0.0, (width - 3.0).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::Accent)
                        .width(3.0)
                        .height(video_h())
                        .radius_x(1.5)
                        .radius_y(1.5)
                        .canvas_left(HEADER_W + left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        if layout.clips.is_empty() {
            layers.push(
                TextBlock::new()
                    .text("No shots")
                    .font_size(13.0)
                    .foreground(ThemeBrush::PrimaryText)
                    .opacity(0.6)
                    .width(width)
                    .text_alignment(TextAlignment::Center)
                    .canvas_left(HEADER_W)
                    .canvas_top(42.0)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        // Snap cue for a dragged song marker locked to a detected knock: a 1 px guide line at
        // the snapped montage time across the video and song rows.
        if let Some(target) = snap_knock {
            let guide_x = view.x(target);
            if (-0.5..=width + 0.5).contains(&guide_x) {
                let left = HEADER_W + guide_x.clamp(0.0, (width - 1.0).max(0.0));
                layers.push(
                    Rectangle::new()
                        .fill(knock_marker_brush())
                        .opacity(0.9)
                        .width(1.0)
                        .height(song_top() + song_h() - VIDEO_TOP)
                        .canvas_left(left)
                        .canvas_top(VIDEO_TOP)
                        .is_hit_test_visible(false)
                        .into(),
                );
            }
        }

        // Opaque header column redrawn over any partially offscreen tile edge, with the divider.
        layers.push(
            Rectangle::new()
                .fill(ThemeBrush::CardBackground)
                .width(HEADER_W)
                .height(song_top() + song_h())
                .radius_x(3.0)
                .radius_y(3.0)
                .canvas_left(0.0)
                .canvas_top(0.0)
                .is_hit_test_visible(false)
                .into(),
        );
        layers.push(
            Rectangle::new()
                .fill(ThemeBrush::PrimaryText)
                .opacity(0.035)
                .width(HEADER_W)
                .height(song_top() + song_h())
                .radius_x(3.0)
                .radius_y(3.0)
                .canvas_left(0.0)
                .canvas_top(0.0)
                .is_hit_test_visible(false)
                .into(),
        );
        layers.push(
            Rectangle::new()
                .fill(ThemeBrush::CardStroke)
                .width(1.0)
                .height(canvas_h())
                .canvas_left(HEADER_W)
                .canvas_top(0.0)
                .is_hit_test_visible(false)
                .into(),
        );

        // Continuous playhead from the ruler through the song track, on top of all layers.
        let playhead_x = view.x(playhead);
        if !self.playhead_layer_live() && width > 0.0 && (-0.5..=width + 0.5).contains(&playhead_x)
        {
            let left = HEADER_W + playhead_x.clamp(0.0, (width - 2.0).max(0.0));
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::PrimaryText)
                    .opacity(0.95)
                    .width(2.0)
                    .height(song_top() + song_h())
                    .canvas_left(left)
                    .canvas_top(0.0)
                    .is_hit_test_visible(false)
                    .into(),
            );
        }

        // Context-menu enablement follows the pointer location (before right-click state arrives)
        // so right-clicking an unselected clip shows the right actions immediately.
        let playhead_frame = seconds_to_frames(playhead);
        let context_clip = if self.timeline.hover_x.is_finite()
            && self.timeline.hover_x >= 0.0
            && self.timeline.hover_x < width
        {
            clip_index_at_pointer(layout, view, self.timeline.hover_x, self.timeline.hover_y)
                .map(|index| layout.clips[index].shot_id.clone())
        } else {
            None
        };
        let context_shot = context_clip
            .or_else(|| {
                self.context_menu
                    .as_ref()
                    .and_then(|target| target.shot_id.clone())
            })
            .or_else(|| self.selected_shot.clone());
        let hover_in_canvas = self.timeline.hover_x.is_finite()
            && self.timeline.hover_x >= 0.0
            && self.timeline.hover_x <= width
            && self.timeline.hover_y >= 0.0
            && self.timeline.hover_y < canvas_h();
        let hover_time = view.time(self.timeline.hover_x.clamp(0.0, width.max(0.0)));
        let (context_frame, context_time) = if hover_in_canvas {
            (
                time_to_frame_clamped(hover_time, layout.total_frames),
                hover_time,
            )
        } else if let Some(target) = &self.context_menu {
            (
                time_to_frame_clamped(target.time, layout.total_frames),
                target.time,
            )
        } else {
            (playhead_frame, playhead)
        };
        let context_marker = if hover_in_canvas {
            if (song_top()..song_top() + song_h()).contains(&self.timeline.hover_y) {
                song_marker_at_pointer(
                    &self.project,
                    view,
                    self.timeline.hover_x.clamp(0.0, width.max(0.0)),
                    self.timeline.hover_y,
                    SONG_MARKER_HIT_PX,
                )
            } else {
                None
            }
        } else {
            self.context_menu
                .as_ref()
                .and_then(|target| target.marker_index)
        };
        let mut context_state = timeline_menu_state(
            &self.project,
            layout,
            context_shot.as_deref(),
            context_frame,
            playhead_frame,
            self.timeline.range,
        );
        let marker_menu =
            context_beat_marker_menu_state(&self.project, layout, context_time, context_marker);
        context_state.add_beat_marker = marker_menu.add;
        context_state.remove_beat_marker = marker_menu.remove;
        // Single-clip edits stay disabled while several clips are selected.
        let multiple_selected = context_shot.as_ref().is_some_and(|id| {
            self.selected_shots.contains(id) && self.selected_shots.len() > 1
        });
        let context_state = timeline_menu_state_for_selection(context_state, multiple_selected);
        let mut items = timeline_menu_items(context_state, "canvas:", false);
        if in_game_sound(self.timeline.hover_y)
            && let Some(shot) = context_shot.as_deref().and_then(|id| self.project.shot(id))
        {
            let label = if shot.audio.muted { "Unmute" } else { "Mute" };
            items.push(MenuItem::item(format!("canvas:{label}"), label));
            items.push(MenuItem::item("canvas:Reset volume", "Reset volume"));
        }
        if (song_top()..song_top() + song_h()).contains(&self.timeline.hover_y)
            && planner_beat_at(&self.project, view, self.timeline.hover_x, false).is_some()
        {
            items.push(MenuItem::item("canvas:Set as downbeat", "Set as downbeat"));
        }
        let context_menu = Menu::new(
            items,
            context.callback(|key: Key| {
                Message::TimelineMenuAction(key.as_str().unwrap_or_default().to_string())
            }),
        );

        let trace_press = Arc::clone(&self.trace);
        let trace_move = Arc::clone(&self.trace);
        let trace_release = Arc::clone(&self.trace);
        let trace_lost = Arc::clone(&self.trace);
        let trace_canceled = Arc::clone(&self.trace);
        let send: Callback<Message> = context.callback(|message: Message| message);
        let (press, moved, release, lost, canceled, entered, exited) = (
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
        );
        // The cursor zones are children of the input surface: WinUI takes the cursor from the
        // deepest element under the pointer, and pointer events bubble up to this handler.
        // They go away during a drag, which keeps its own cursor.
        let untitled = (song_h() < SONG_TITLE_ROW)
            .then(|| song_title(&self.project, f64::MAX, false).zip(song_strip))
            .flatten();
        let mut zones = if self.timeline.drag.is_none() {
            cursor_zones(
                &self.project,
                layout,
                self.media.zones_view.as_ref().unwrap_or(view),
                has_music,
                self.selected_clip(layout),
                song_edges(
                    &self.project,
                    layout.duration(),
                    self.media.zones_view.as_ref().unwrap_or(view),
                ),
            )
        } else {
            Vec::new()
        };
        if let Some((title, (left, right))) = untitled {
            zones.push(
                Border::new()
                    .width(right - left)
                    .height(song_h())
                    .background(Color::transparent())
                    .canvas_left(HEADER_W + left)
                    .canvas_top(song_top())
                    .tooltip(title),
            );
        }
        let input = Border::new()
            .width(canvas_width)
            .height(canvas_h())
            .background(Color::transparent())
            .element_ref(&self.timeline_canvas)
            .is_tab_stop(true)
            .capture_pointer_on_press(true)
            .automation_name("Montage timeline")
            .pointer_cursor(cursor)
            .on_got_focus(context.callback(|_: FocusEventInfo| Message::TimelineFocus(true)))
            .on_lost_focus(context.callback(|_: FocusEventInfo| Message::TimelineFocus(false)))
            .on_pointer_pressed(Callback::new(move |event: PointerEventInfo| {
                trace_press.mark_input("canvas_press");
                if event.is_right_button_pressed {
                    press.canvas_entered(event.x, event.y);
                    send.call(Message::TimelineCanvasRightPress {
                        x: event.x,
                        y: event.y,
                    });
                } else if event.is_left_button_pressed {
                    press.press(event.x, event.y);
                    let (ctrl, shift) = selection::press_modifiers(
                        event.modifiers,
                        selection::key_modifiers(),
                    );
                    send.call(Message::TimelineCanvasPress {
                        x: event.x,
                        y: event.y,
                        ctrl,
                        shift,
                    });
                } else if event.is_middle_button_pressed {
                    press.press(event.x, event.y);
                    send.call(Message::TimelineCanvasPanPress { x: event.x });
                } else {
                    send.call(Message::TimelineCanvasRelease);
                }
            }))
            .on_pointer_moved(Callback::new(move |event: PointerEventInfo| {
                trace_move.mark_input("canvas_move");
                moved.moved(event.x, event.y.max(0.0));
            }))
            .on_pointer_released(Callback::new(move |event: PointerEventInfo| {
                trace_release.mark_input("canvas_release");
                release.release(Some((event.x, event.y.max(0.0))));
            }))
            .on_pointer_capture_lost(Callback::new(move |()| {
                trace_lost.mark_input("canvas_release");
                lost.release(None);
            }))
            .on_pointer_canceled(Callback::new(move |()| {
                trace_canceled.mark_input("canvas_release");
                canceled.release(None);
            }))
            .on_pointer_entered(Callback::new(move |event: PointerEventInfo| {
                entered.canvas_entered(event.x, event.y);
            }))
            .on_pointer_exited(Callback::new(move |event: PointerEventInfo| {
                exited.canvas_exited(event.x, event.y);
            }))
            .content(Canvas::new().width(canvas_width).height(canvas_h()).children(zones))
            .menu(context_menu);

        if let Some(TimelineDrag::Trim(drag)) = &self.timeline.drag
            && drag.active
            && let Some(clip) = layout.clips.iter().position(|clip| clip.shot_id == drag.shot_id)
        {
            let time = match drag.kind {
                EditKind::Start => layout.clips[clip].start_time(),
                EditKind::End | EditKind::Roll => layout.clips[clip].end_time(),
            };
            // The change, and the new length of the clip being changed (a roll: the incoming).
            let clip = layout
                .clips
                .get(clip + usize::from(drag.kind == EditKind::Roll))
                .unwrap_or(&layout.clips[clip]);
            let change = boundary_direction(drag.kind) * drag.applied as f64 * FRAME_SECONDS;
            let text = format!("{change:+.2} s  {:.2} s", clip.duration_time());
            let left = (view.x(time) + 8.0).clamp(0.0, (width - 100.0).max(0.0));
            layers.push(
                Border::new()
                    // Solid: it lies over thumbnails.
                    .background(Color::rgb(24, 24, 24))
                    .width(96.0)
                    .height(18.0)
                    .content(
                        TextBlock::new()
                            .text(text)
                            .font_size(12.0)
                            .foreground(Color::rgb(255, 255, 255))
                            .horizontal_alignment(HorizontalAlignment::Center)
                            .vertical_alignment(VerticalAlignment::Center),
                    )
                    .canvas_left(HEADER_W + left)
                    .canvas_top(VIDEO_TOP)
                    .into(),
            );
        }

        self.trace.log("timeline_elements", format!("visuals={}", layers.len()));
        let visuals = Canvas::new()
            .width(canvas_width)
            .height(canvas_h())
            .is_hit_test_visible(false)
            .children(layers);

        // Interactive controls overlay (topmost): track header mute/volume controls and the
        // empty-song-track Add song button. These are siblings of the canvas input surface so
        // they operate normally and never turn into canvas scrubs/trims.
        let mut controls: Vec<View> = Vec::new();
        let header_row = |label: &'static str,
                          top: f64,
                          height: f64,
                          level: u8,
                          muted: bool,
                          mute_automation: &'static str,
                          level_automation: &'static str,
                          mute_message: fn(bool) -> Message,
                          level_message: fn(f64) -> Message,
                          context: &mut ViewContext<Self>|
         -> View {
            let slider_width = if label == "Game sound" { 58.0 } else { 90.0 };
            let label = TextBlock::new()
                .text(label)
                .font_size(12.0)
                .foreground(ThemeBrush::PrimaryText)
                .opacity(0.72)
                .vertical_alignment(VerticalAlignment::Center);
            let mute = crate::export::mute_button(muted, mute_automation, mute_message, context);
            let slider = Slider::new()
                .minimum(0.0)
                .maximum(100.0)
                .step_frequency(1.0)
                .value(f64::from(level))
                .width(slider_width)
                .min_width(slider_width)
                .vertical_alignment(VerticalAlignment::Center)
                .automation_name(level_automation)
                .on_value_changed(context.callback(level_message))
                .tooltip(level_automation);
            let slider = Border::new()
                .on_got_focus(context.callback(|_: FocusEventInfo| Message::SliderFocus(true)))
                .on_lost_focus(context.callback(|_: FocusEventInfo| Message::SliderFocus(false)))
                .content(slider);
            let percent = TextBlock::new()
                .text(format!("{level}%"))
                .font_size(12.0)
                .foreground(ThemeBrush::PrimaryText)
                .opacity(0.72)
                .vertical_alignment(VerticalAlignment::Center);
            let children: Vec<View> = vec![label.into(), mute, slider.into(), percent.into()];
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(2.0)
                .vertical_alignment(VerticalAlignment::Center)
                .width(HEADER_W - 8.0)
                .height(height)
                .canvas_left(6.0)
                .canvas_top(top)
                .children(children)
                .into()
        };
        controls.push(TextBlock::new()
            .text("Game").font_size(12.0).foreground(ThemeBrush::PrimaryText)
            .canvas_left(6.0).canvas_top(VIDEO_TOP + (video_h() - 16.0) / 2.0)
            .is_hit_test_visible(false).into());
        controls.push(header_row(
            "Game sound",
            game_top(),
            game_h(),
            self.project.export.game_level,
            self.project.export.game_muted,
            "Mute game audio",
            "Game audio level",
            Message::GameMutedChanged,
            Message::GameLevelChanged,
            context,
        ));
        controls.push(header_row(
            "Song",
            song_top(),
            song_h(),
            self.project.export.music_level,
            self.project.export.music_muted,
            "Mute song",
            "Song level",
            Message::MusicMutedChanged,
            Message::MusicLevelChanged,
            context,
        ));
        controls.push(self.row_divider(RowEdge::Video, VIDEO_TOP + video_h() - 2.0, context));
        controls.push(self.row_divider(RowEdge::GameSound, game_top() + game_h() - 2.0, context));
        controls.push(self.row_divider(RowEdge::Song, song_top() + song_h() - 2.0, context));
        let status = self.song_status_row(context);
        let empty = self.project.music.is_none() && status.is_none();
        let row = status.or_else(|| empty.then(|| self.add_media_button(context)));
        if let Some(row) = row {
            controls.push(
                Border::new()
                    .height(song_h())
                    .canvas_left(HEADER_W + 8.0)
                    .canvas_top(song_top())
                    .content(
                        Border::new()
                            .vertical_alignment(VerticalAlignment::Center)
                            .content(row),
                    )
                    .into(),
            );
        }
        let controls_canvas = Canvas::new()
            .width(canvas_width)
            .height(canvas_h())
            .children(controls);

        Grid::new()
            .grid_row(1)
            .width(canvas_width)
            .height(canvas_h())
            .children((input, visuals, controls_canvas))
            .into()
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

impl App {
    fn timeline_active(&self) -> bool {
        self.tab == Tab::Editor && matches!(self.screen, Screen::Main)
    }

    /// The window height the editor has: the export status line takes its own.
    fn editor_height(&self) -> f64 {
        if self.export.visible() {
            self.client_size.1 - crate::export_job::STATUS_HEIGHT
        } else {
            self.client_size.1
        }
    }

    pub(crate) fn on_window_resized(
        &mut self,
        width: f64,
        height: f64) {
        if width.is_finite() && width > 0.0 {
            self.client_size.0 = width;
        }
        if height.is_finite() && height > 0.0 {
            self.client_size.1 = height;
        }
        self.timeline
            .set_width(timeline_view_width(self.client_size.0));
    }

    /// Wheel with Ctrl or Alt zooms around the pointer: the time under it stays put. Over the
    /// overview the anchor is the time the overview point stands for; over the toolbar it is the
    /// view centre; over the ruler and tracks it is the track point. Shift changes row heights
    /// and other wheel input scrolls.
    pub(crate) fn on_timeline_wheel(
        &mut self,
        delta: i32,
        ctrl: bool,
        alt: bool,
        shift: bool,
        horizontal: bool,
        at: WheelAt,
    ) {
        if !self.timeline_active() || delta == 0 {
            return;
        }
        let total = TimelineLayout::from_project(&self.project).duration();
        let before = self.timeline.view_for(total);
        let action = wheel_action(ctrl, alt, shift, horizontal);
        match action {
            WheelAction::Rows => self.wheel_rows(delta, at),
            WheelAction::Zoom => {
                let factor = 1.25f64.powf(f64::from(delta) / 120.0);
                // The time under the pointer stays put; the toolbar and headers have none.
                let width = self.timeline.width.max(0.0);
                let anchor = if at.y >= 0.0 && at.x >= 0.0 {
                    at.x.min(width)
                } else {
                    width / 2.0
                };
                self.timeline.zoom_by(factor, anchor, total);
            }
            WheelAction::Scroll => {
                // A wheel turned towards the user, or tilted right, moves later in time.
                let sign = if horizontal { 1.0 } else { -1.0 };
                self.wheel_scroll(sign * f64::from(delta) / 120.0, total);
            }
        }
        if action != WheelAction::Scroll {
            self.stop_glide();
        }
        let after = self.timeline.view_for(total);
        crate::keys::trace(format_args!(
            "wheel action={action:?} zoom={:.3}->{:.3} start={:.4}->{:.4}",
            before.px_per_sec, after.px_per_sec, before.view_start, after.view_start,
        ));
    }

    pub(crate) fn on_timeline_focus(&mut self, focused: bool) {
        self.timeline.focused = focused;
    }

    fn focus_timeline_canvas(&mut self) {
        self.timeline.focus();
        if !self.timeline_canvas.request_focus() {
            self.focus_canvas.set(true);
        }
    }

    pub(crate) fn on_timeline_canvas_press(
        &mut self,
        x: f64,
        y: f64,
        context: &ComponentContext<Self>,
    ) {
        self.on_timeline_canvas_press_with_modifiers(x, y, false, false, context);
    }

    pub(crate) fn on_timeline_canvas_press_with_modifiers(
        &mut self,
        x: f64,
        y: f64,
        ctrl: bool,
        shift: bool,
        context: &ComponentContext<Self>,
    ) {
        if !self.timeline_active() || !x.is_finite() || !y.is_finite() {
            return;
        }
        self.pause_prep();
        self.focus_timeline_canvas();
        self.timeline.drag = None;
        self.timeline.clear_zoom_lock();
        self.timeline.cancel_state = None;
        self.timeline.selected_edit = None;
        self.context_menu = None;
        let (layout, view) = self.timeline.sync_layout(&self.project);
        let total = layout.duration();
        let local_x = x - HEADER_W;
        self.timeline.hover_x = local_x;
        self.timeline.hover_y = y;
        if view.width <= 0.0 || local_x < 0.0 || local_x > view.width {
            self.timeline.last_song_press = None;
            return;
        }
        let x = local_x.clamp(0.0, view.width);
        let before = self.edit_snapshot();
        let mut narrow_audio_clip = None;
        let y = if in_game_sound(y) {
            if let Some(index) = clip_index_at_pointer(&layout, &view, x, y) {
                let clip = &layout.clips[index];
                let left = view.x(clip.start_time()).max(0.0);
                let right = view.x(clip.end_time()).min(view.width);
                let shot = &self.project.shots[clip.shot_index];
                if right - left < 12.0 {
                    narrow_audio_clip = Some(index);
                } else if level_grab(left, right).is_some_and(|grab| grab.contains(&x))
                    && (y - shot_level_y(shot.audio.level)).abs() <= 5.0 {
                    let id = shot.id.clone();
                    let level = shot.audio.level.min(200);
                    let now = Instant::now();
                    // Pressing an unselected level line selects only that shot; pressing a
                    // selected one keeps the group so the drag changes every selected shot.
                    if !self.selected_shots.contains(&id) {
                        self.selected_shots = vec![id.clone()];
                        self.shots_anchor = Some(id.clone());
                    }
                    self.selected_shot = Some(id.clone());
                    let start_levels: Vec<(String, u8)> = self
                        .selected_shots
                        .iter()
                        .filter_map(|selected| {
                            self.project
                                .shot(selected)
                                .map(|shot| (selected.clone(), shot.audio.level.min(200)))
                        })
                        .collect();
                    if self.timeline.last_level_press.take().is_some_and(|(at, last)| {
                        last == id && now.duration_since(at) <= Duration::from_millis(350)
                    }) {
                        let ids: Vec<String> =
                            start_levels.iter().map(|(id, _)| id.clone()).collect();
                        self.set_shots_audio(&ids, |audio| audio.level = 100, context);
                        return;
                    }
                    self.timeline.last_level_press = Some((now, id.clone()));
                    let gesture_before = self.edit_snapshot();
                    self.timeline.begin_gesture(gesture_before.clone());
                    self.timeline.drag = Some(TimelineDrag::ShotLevel {
                        shot_id: id,
                        press_y: y,
                        start_level: level,
                        start_levels,
                        before: gesture_before,
                    });
                    return;
                }
            }
            VIDEO_TOP + video_h() / 2.0
        } else { y };
        self.timeline.last_level_press = None;

        // Distinct range lane wins over ruler scrub.
        if in_range_lane(y) {
            self.timeline.last_song_press = None;
            self.timeline.selected_song_marker = None;
            self.timeline.begin_gesture(before);
            let raw = view.time(x).clamp(0.0, total);
            let snapped = snap_time_to_edits(
                raw,
                &layout,
                self.timeline.playhead,
                view.px_per_sec,
                self.timeline.snap,
            );
            let anchor_frame = time_to_frame_clamped(snapped, layout.total_frames);
            self.timeline.drag = Some(TimelineDrag::Range {
                anchor_frame,
                press_x: x,
                moved: false,
            });
            return;
        }

        let selected = self.selected_clip(&layout);
        let hit = narrow_audio_clip.map_or_else(
            || timeline_edit::hit_test(&layout, &view, &geometry(selected), x, y),
            |clip_index| TimelineHit::Clip { clip_index },
        );
        match hit {
            TimelineHit::Ruler | TimelineHit::Empty => {
                self.collapse_timeline_selection();
                self.timeline.last_song_press = None;
                self.timeline.selected_song_marker = None;
                self.timeline.begin_gesture(before);
                self.timeline.drag = Some(TimelineDrag::Scrub);
                self.timeline.playhead = view.time(x).clamp(0.0, total);
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
            TimelineHit::Song => {
                if self.project.music.is_none() {
                    self.timeline.last_song_press = None;
                    self.timeline.selected_song_marker = None;
                    return;
                }
                if let Some(index) =
                    song_marker_at_pointer(&self.project, &view, x, y, SONG_MARKER_HIT_PX)
                {
                    if self.playback.playing {
                        self.pause_timeline_playback();
                    }
                    self.timeline.last_song_press = None;
                    self.timeline.begin_gesture(before.clone());
                    self.timeline.selected_song_marker = Some(index);
                    let start_offset = timeline_edit::song_offset(&self.project);
                    self.timeline.drag = Some(TimelineDrag::SongMarker {
                        index,
                        before,
                        start_offset,
                        changed: false,
                        snap_target: None,
                    });
                    return;
                }
                if let Some(source) = planner_beat_at(&self.project, &view, x, true)
                    && let Some(grid) = borncut_core::beat_sync::synced_grid(&self.project)
                {
                    let replace = grid.choice(source, true)
                        .filter(|choice| grid.downbeats.iter().any(|anchor| anchor.beat == choice.beat))
                        .map(|choice| choice.beat);
                    self.timeline.last_song_press = None;
                    self.timeline.drag = Some(TimelineDrag::Downbeat {
                        replace, press_x: x, choice: None, preview: None,
                    });
                    self.timeline.begin_gesture(before);
                    return;
                }
                let total = layout.duration();
                if let Some(tail) = song_edges(&self.project, total, &view).at(x) {
                    let from = timeline_edit::song_offset(&self.project)
                        + if tail {
                            song_block_seconds(&self.project, total)
                        } else {
                            0.0
                        };
                    if self.playback.playing {
                        self.pause_timeline_playback();
                    }
                    self.timeline.last_song_press = None;
                    self.timeline.selected_song_marker = None;
                    self.timeline.begin_gesture(before.clone());
                    self.timeline.drag = Some(TimelineDrag::SongTrim {
                        tail,
                        press_x: x,
                        from,
                        before,
                        changed: false,
                    });
                    return;
                }
                let now = Instant::now();
                let previous = self
                    .timeline
                    .last_song_press
                    .map(|press| (press.at, press.x, press.y));
                if is_song_double_press(previous, now, x, y) {
                    self.timeline.last_song_press = None;
                    self.timeline.selected_song_marker = None;
                    if let Some(index) =
                        timeline_edit::add_song_marker(&mut self.project, view.time(x))
                    {
                        self.record_history(before);
                        self.timeline.selected_song_marker = Some(index);
                        self.schedule_media_refresh(context);
                        self.after_project_change(context);
                    }
                    return;
                }
                self.timeline.last_song_press = Some(SongPress { at: now, x, y });
                self.timeline.selected_song_marker = None;
                if self.playback.playing {
                    self.pause_timeline_playback();
                }
                self.timeline.begin_gesture(before.clone());
                let start_offset = timeline_edit::song_offset(&self.project);
                self.timeline.drag = Some(TimelineDrag::Song {
                    press_x: x,
                    start_offset,
                    before,
                    changed: false,
                });
            }
            TimelineHit::TrimStart { clip_index } => {
                self.begin_trim(
                    &layout, &view, clip_index, EditKind::Start, x, before, ctrl, shift, context,
                );
            }
            TimelineHit::TrimEnd { clip_index } => {
                self.begin_trim(
                    &layout, &view, clip_index, EditKind::End, x, before, ctrl, shift, context,
                );
            }
            TimelineHit::Roll { clip_index } => {
                self.begin_trim(
                    &layout, &view, clip_index, EditKind::Roll, x, before, ctrl, shift, context,
                );
            }
            TimelineHit::Clip { clip_index } => {
                self.timeline.last_song_press = None;
                self.timeline.selected_song_marker = None;
                if let Some(clip) = layout.clips.get(clip_index).cloned() {
                    // A modified press that does not drag selects on release; a plain press
                    // selects now so the press can start a group drag. Either way the playhead
                    // does not move and reordering starts after the drag threshold.
                    let modified = ctrl || shift;
                    let was_selected = self.selected_shots.contains(&clip.shot_id);
                    let mut pending_select = None;
                    let mut collapse_on_release = false;
                    let group: Vec<String> = if modified {
                        pending_select = Some((ctrl, shift));
                        vec![clip.shot_id.clone()]
                    } else if was_selected {
                        collapse_on_release = true;
                        self.selected_shot = Some(clip.shot_id.clone());
                        layout
                            .clips
                            .iter()
                            .filter(|clip| self.selected_shots.contains(&clip.shot_id))
                            .map(|clip| clip.shot_id.clone())
                            .collect()
                    } else {
                        self.selected_shots = vec![clip.shot_id.clone()];
                        self.shots_anchor = Some(clip.shot_id.clone());
                        self.selected_shot = Some(clip.shot_id.clone());
                        vec![clip.shot_id.clone()]
                    };
                    let press_before = self.edit_snapshot();
                    self.timeline.begin_gesture(press_before.clone());
                    self.timeline.drag = Some(TimelineDrag::ClipPress {
                        shot_id: clip.shot_id.clone(),
                        press_x: x,
                        before: press_before,
                        group,
                        pending_select,
                        collapse_on_release,
                    });
                }
            }
        }
    }

    /// One selected clip (a trim, split or single-clip edit): selection follows the edit.
    pub(crate) fn select_single_shot(&mut self, id: &str) {
        self.selected_shot = Some(id.to_string());
        self.selected_shots = vec![id.to_string()];
        self.shots_anchor = Some(id.to_string());
    }

    /// Applies a timeline click's selection rule in timeline order, sharing the selection
    /// with the Shots list. The primary shot drives the preview.
    pub(crate) fn apply_timeline_selection(&mut self, shot_id: &str, ctrl: bool, shift: bool) {
        let layout = TimelineLayout::from_project(&self.project);
        let order: Vec<String> = layout.clips.iter().map(|clip| clip.shot_id.clone()).collect();
        if !order.iter().any(|id| id == shot_id) {
            return;
        }
        selection::apply_press(
            &mut self.selected_shots,
            &mut self.shots_anchor,
            &order,
            shot_id,
            ctrl,
            shift,
        );
        self.selected_shot =
            selection::primary_after(&self.selected_shots, self.selected_shot.as_deref(), shot_id);
    }

    /// A click on empty timeline space drops a multi-selection to the primary clip (or none).
    fn collapse_timeline_selection(&mut self) {
        if self.selected_shots.len() <= 1 {
            return;
        }
        let primary = self
            .selected_shot
            .clone()
            .filter(|id| self.selected_shots.contains(id));
        self.selected_shots = primary.clone().into_iter().collect();
        self.shots_anchor = primary;
    }

    /// Edits the audio of several shots in one undo step.
    pub(crate) fn set_shots_audio(
        &mut self,
        ids: &[String],
        edit: impl Fn(&mut borncut_core::model::ShotAudio),
        context: &ComponentContext<Self>,
    ) {
        let before = self.edit_snapshot();
        let mut changed = false;
        for id in ids {
            if let Some(shot) = self.project.shot_mut(id) {
                let previous = shot.audio;
                edit(&mut shot.audio);
                changed |= shot.audio != previous;
            }
        }
        if changed {
            self.record_history(before);
            self.invalidate_timeline_playback(context);
            self.after_project_change(context);
        }
    }

    /// The selected clip's place on the timeline.
    pub(crate) fn selected_clip(&self, layout: &TimelineLayout) -> Option<usize> {
        let id = self.selected_shot.as_deref()?;
        layout.clips.iter().position(|clip| clip.shot_id == id)
    }

    /// Source frame to preview for an edit: the last kept frame of an end, the first of a
    /// start, and for a roll the incoming clip's first.
    fn preview_edit(&mut self, shot_id: &str, kind: EditKind, context: &ComponentContext<Self>) {
        let id = match kind {
            EditKind::Roll => timeline_edit::next_included(&self.project, shot_id),
            _ => Some(shot_id.to_string()),
        };
        let Some((id, start, end)) = id.and_then(|id| {
            self.project
                .shot(&id)
                .map(|shot| (id.clone(), shot.start, shot.end))
        }) else {
            return;
        };
        let time = match kind {
            EditKind::End => (end - FRAME_SECONDS).max(start),
            EditKind::Start | EditKind::Roll => start,
        };
        self.ensure_source_preview(&id, time, context);
    }

    fn preview_dragged_edge(&mut self, layout: &TimelineLayout, shot_id: &str, kind: EditKind, nearby: bool) {
        let Some(index) = layout.clips.iter().position(|clip| clip.shot_id == shot_id) else {
            return;
        };
        let Some(clip) = layout.clips.get(index + usize::from(kind == EditKind::Roll)) else {
            return;
        };
        let Some(shot) = self.project.shots.get(clip.shot_index) else { return };
        let Some(file) = self.project.file(&shot.source) else { return };
        let source = borncut_playback::Clip {
            audio: Default::default(),
            path: file.path.clone(),
            start: 0,
            frames: seconds_to_frames(file.duration).max(clip.source_out_frame),
            source_in: 0,
            has_audio: false,
        };
        let offset = if kind == EditKind::End { clip.frames - 1 } else { 0 };
        let prepared = self.prepared_scrub_target(clip, offset);
        if let Some(engine) = self.preview.ensure_montage() {
            engine.edit_picture(source, clip.source_in_frame + offset, prepared, nearby);
            self.preview.editing_picture = true;
            self.preview.show_montage();
        }
    }

    /// Where the edge or cut of an edit stands on the timeline.
    fn edit_time(&self, shot_id: &str, kind: EditKind) -> Option<f64> {
        let layout = TimelineLayout::from_project(&self.project);
        let clip = layout.clips.iter().find(|clip| clip.shot_id == shot_id)?;
        Some(match kind {
            EditKind::Start => clip.start_time(),
            EditKind::End | EditKind::Roll => clip.end_time(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_trim(
        &mut self,
        layout: &TimelineLayout,
        view: &TimelineView,
        clip_index: usize,
        kind: EditKind,
        x: f64,
        _before: EditSnapshot,
        ctrl: bool,
        shift: bool,
        context: &ComponentContext<Self>,
    ) {
        self.timeline.last_song_press = None;
        self.timeline.selected_song_marker = None;
        let Some(clip) = layout.clips.get(clip_index).cloned() else {
            return;
        };
        let under = layout
            .clips
            .iter()
            .find(|other| view.time(x) >= other.start_time() && view.time(x) < other.end_time())
            .map(|clip| clip.shot_id.clone());
        let next = layout.clips.get(clip_index + 1);
        let originals = std::iter::once(&clip)
            .chain(next.filter(|_| kind == EditKind::Roll))
            .filter_map(|clip| {
                let shot = self.project.shot(&clip.shot_id)?;
                Some((shot.id.clone(), shot.start, shot.end))
            })
            .collect();
        let total = layout.duration();
        let refit_on_release = self.timeline.fit_mode;
        self.stop_timeline_playback();
        self.playback.follow = follows_after(UserAct::Edit);
        // A modified press that does not drag selects on release (the clip under the
        // pointer); a modified drag still trims/rolls and then follows the edited clip.
        let pending_select = (ctrl || shift).then_some((ctrl, shift));
        let pending_shot = pending_select
            .map(|_| under.clone().unwrap_or_else(|| clip.shot_id.clone()));
        if pending_select.is_none() {
            // Trim and roll always work on a single clip; selection follows that clip.
            self.select_single_shot(&clip.shot_id);
        }
        let before = self.edit_snapshot();
        self.timeline.begin_gesture(before.clone());
        if refit_on_release {
            self.timeline.fit_mode = false;
            self.timeline.zoom_lock = Some(view.px_per_sec);
        }
        self.timeline.selected_edit = Some((clip.shot_id.clone(), kind));
        let boundary = match kind {
            EditKind::Start | EditKind::End => clip.end_time(),
            EditKind::Roll => clip.end_time(),
        };
        let edge = match kind {
            EditKind::Start => clip.start_time(),
            EditKind::End | EditKind::Roll => clip.end_time(),
        };
        let mut snap_targets = cut_boundaries(layout);
        snap_targets.push(self.timeline.playhead_clamped(total));
        snap_targets.retain(|target| (target - boundary).abs() > FRAME_SECONDS);
        self.timeline.playhead = edge.clamp(0.0, total);
        self.timeline.drag = Some(TimelineDrag::Trim(TrimDrag {
            shot_id: clip.shot_id.clone(),
            kind,
            press_x: x,
            last_x: x,
            travel: 0.0,
            active: false,
            applied: 0,
            at_limit: false,
            under,
            originals,
            boundary,
            snap_targets,
            scrolled_at: None,
            before,
            changed: false,
            refit_on_release,
            pending_select,
            pending_shot,
        }));
        self.preview_edit(&clip.shot_id, kind, context);
    }

    /// x is the pointer in track pixels, beyond the track's ends too.
    fn move_trim(&mut self, mut drag: TrimDrag, x: f64, _context: &ComponentContext<Self>) {
        let (_, mut view) = self.timeline.sync_layout(&self.project);
        if !drag.active {
            if (x - drag.press_x).abs() <= DEAD_ZONE_PX {
                return;
            }
            // Count from the edge of the dead zone, so the edge does not jump.
            drag.active = true;
            drag.last_x = drag.press_x + DEAD_ZONE_PX.copysign(x - drag.press_x);
            if drag.pending_select.take().is_some() {
                // The modified press became a drag: the edit is single-clip and its
                // history snapshot follows that single clip.
                self.select_single_shot(&drag.shot_id);
                drag.before = self.edit_snapshot();
                drag.pending_shot = None;
            }
        }
        let fine = unsafe { (GetKeyState(VK_SHIFT as i32) as u16) & 0x8000 != 0 };
        drag.travel = drag_travel(drag.travel, x - drag.last_x, view.px_per_sec, fine);
        drag.last_x = x;

        // Scroll while the pointer is at either end of the track.
        let direction = if x > view.width - EDGE_SCROLL_PX {
            1.0
        } else if x < EDGE_SCROLL_PX {
            -1.0
        } else {
            0.0
        };
        let mut scrolling = false;
        if direction != 0.0 {
            let now = Instant::now();
            let elapsed = drag
                .scrolled_at
                .map_or(0.0, |at| now.duration_since(at).as_secs_f64().min(0.05));
            let wanted =
                view.view_start + direction * elapsed * EDGE_SCROLL_PX_PER_SEC / view.px_per_sec;
            let next = view.clamp_view_start(wanted);
            let moved = next - view.view_start;
            scrolling = view.clamp_view_start(view.view_start + direction) != view.view_start;
            drag.travel += moved * 60.0;
            drag.scrolled_at = Some(now);
            self.timeline.view_start = next;
            view.view_start = next;
        } else {
            drag.scrolled_at = None;
        }
        self.pointer.set_repeat(scrolling);

        let mut frames = drag.travel.round() as i64;
        if self.timeline.snap && !fine {
            frames = snap_edit_frames(
                drag.kind,
                drag.boundary,
                frames,
                &drag.snap_targets,
                view.px_per_sec,
            );
        }
        for (id, start, end) in &drag.originals {
            if let Some(shot) = self.project.shots.iter_mut().find(|shot| &shot.id == id) {
                (shot.start, shot.end) = (*start, *end);
            }
        }
        let applied = timeline_edit::apply_edit(&mut self.project, &drag.shot_id, drag.kind, frames);
        drag.at_limit = applied != frames;
        let moved = applied != drag.applied;
        drag.applied = applied;
        drag.changed = applied != 0;
        let layout = TimelineLayout::from_project(&self.project);
        if let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == drag.shot_id) {
            self.timeline.playhead = match drag.kind {
                EditKind::Start => clip.start_time(),
                EditKind::End | EditKind::Roll => clip.end_time(),
            };
        }
        if moved {
            self.preview_dragged_edge(&layout, &drag.shot_id, drag.kind, view.px_per_sec >= 24.0);
        }
        self.timeline.drag = Some(TimelineDrag::Trim(drag));
    }

    fn release_trim(&mut self, drag: TrimDrag, context: &ComponentContext<Self>) {
        self.pointer.set_repeat(false);
        self.timeline.zoom_lock = None;
        if drag.refit_on_release {
            self.timeline.fit_mode = true;
            self.timeline.view_start = 0.0;
            let total = TimelineLayout::from_project(&self.project).duration();
            self.timeline.sync_view(total);
        }
        if drag.changed {
            self.record_history(drag.before);
            self.timeline_clamp_playhead();
            self.stop_timeline_playback();
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        } else if drag.refit_on_release {
            self.schedule_media_refresh(context);
        }
        // A modified press that did not drag is a selection, applied with Ctrl/Shift rules.
        if !drag.active && let Some((ctrl, shift)) = drag.pending_select {
            self.timeline.selected_edit = None;
            if let Some(id) = drag.pending_shot.as_deref() {
                self.apply_timeline_selection(id, ctrl, shift);
            }
            return;
        }
        // A click never edits. Where a selected clip's handle lies over a neighbour, a click
        // selects the neighbour instead.
        let owns = |id: &str| drag.originals.iter().any(|(own, ..)| own == id);
        if !drag.active
            && let Some(under) = drag.under.as_deref()
            && !owns(under)
        {
            self.timeline.selected_edit = None;
            self.select_shot_for_timeline(under, context);
            self.select_single_shot(under);
            return;
        }
        self.selected_shot = Some(drag.shot_id.clone());
        self.preview_edit(&drag.shot_id, drag.kind, context);
    }

    /// `,` and `.`: moves the selected edit point by whole frames, one Undo step each.
    pub(crate) fn timeline_nudge(&mut self, frames: i64, context: &ComponentContext<Self>) {
        if self.timeline.drag.is_some() || !self.timeline_active() {
            return;
        }
        let Some((shot_id, kind)) = self.timeline.selected_edit.clone() else {
            return;
        };
        let before = self.edit_snapshot();
        if timeline_edit::apply_edit(&mut self.project, &shot_id, kind, frames) == 0 {
            return;
        }
        self.record_coalesced_history("nudge", before);
        self.stop_timeline_playback();
        let total = TimelineLayout::from_project(&self.project).duration();
        if let Some(time) = self.edit_time(&shot_id, kind) {
            self.timeline.playhead = time.clamp(0.0, total);
        }
        self.invalidate_timeline_playback(context);
        self.preview_edit(&shot_id, kind, context);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    pub(crate) fn on_timeline_pan_press(&mut self, x: f64) {
        if !self.timeline_active() || self.timeline.drag.is_some() || !x.is_finite() {
            return;
        }
        let (_, view) = self.timeline.sync_layout(&self.project);
        self.timeline.drag = Some(TimelineDrag::Pan {
            press_x: x - HEADER_W,
            start_view: view.view_start,
        });
    }

    /// Makes the drawing and hit testing use the chosen rows, shrunk if the window is small.
    pub(crate) fn apply_rows(&self) {
        rows::set_shown(self.timeline.rows.fitted(self.editor_height()));
    }

    /// A press on a row divider or the card top; a second press at once resets it.
    pub(crate) fn on_row_press(&mut self, edge: RowEdge, window_y: f64) {
        if !self.timeline_active() || !window_y.is_finite() {
            return;
        }
        let now = Instant::now();
        let again = self
            .timeline
            .last_divider_press
            .replace((edge, now))
            .is_some_and(|(last, at)| {
                last == edge && now.duration_since(at) <= SONG_DOUBLE_CLICK_WINDOW
            });
        if again {
            self.timeline.last_divider_press = None;
            let default = rows::Rows::default();
            match edge {
                RowEdge::Video => self.timeline.rows.video = default.video,
                RowEdge::GameSound => self.timeline.rows.game = default.game,
                RowEdge::Song => self.timeline.rows.song = default.song,
                RowEdge::Card => self.timeline.rows = default,
            }
            rows::save(self.timeline.rows);
            self.apply_rows();
        }
        self.timeline.drag = Some(TimelineDrag::Rows {
            edge,
            press_y: window_y,
            start: self.timeline.rows,
        });
    }

    pub(crate) fn on_row_moved(&mut self, window_y: f64) {
        let Some(TimelineDrag::Rows {
            edge,
            press_y,
            start,
        }) = self.timeline.drag
        else {
            return;
        };
        let delta = (window_y - press_y).round();
        if delta == 0.0 {
            return;
        }
        // Drag from the rows on screen: in a small window they are less than the chosen ones.
        let shown = start.fitted(self.editor_height());
        self.timeline.rows = match edge {
            RowEdge::Video => rows::Rows::new(shown.video + delta, shown.song).with_game(shown.game),
            RowEdge::GameSound => shown.with_game(shown.game + delta),
            RowEdge::Song => rows::Rows::new(shown.video, shown.song + delta).with_game(shown.game),
            // Upwards makes the timeline taller.
            RowEdge::Card => shown.grown(-delta),
        };
        self.apply_rows();
    }

    /// `notches` later in time (negative earlier). Whole notches glide; parts of one move at
    /// once, as a touchpad sends them already smooth.
    fn wheel_scroll(&mut self, notches: f64, total: f64) {
        let view = self.timeline.view_for(total);
        if view.max_view_start() <= 1e-9 {
            return;
        }
        self.playback.follow = follows_after(UserAct::Scroll);
        let step = notches * crate::scroll::NOTCH * view.visible_span();
        let now = std::time::Instant::now();
        // A glide nothing else has interrupted carries on from where it was heading.
        let heading = self
            .glide
            .filter(|glide| (glide.set - view.view_start).abs() < 1e-9);
        if notches.abs() < 1.0 {
            self.stop_glide();
            self.timeline.scroll_by_px(step * view.px_per_sec, total);
            return;
        }
        let from = view.view_start;
        let to = view.clamp_view_start(heading.map_or(from, |glide| glide.to) + step);
        if (to - from).abs() < 1e-9 {
            self.stop_glide();
            return;
        }
        self.glide = Some(crate::scroll::Glide::new(from, to, now));
        self.scroller.glide(true);
    }

    fn stop_glide(&mut self) {
        self.glide = None;
        self.scroller.glide(false);
    }

    /// The next step of the glide, one per display frame.
    pub(crate) fn on_scroll_frame(&mut self, context: &ComponentContext<Self>) {
        self.scroller.handled();
        let Some(mut glide) = self.glide else {
            return;
        };
        let total = TimelineLayout::from_project(&self.project).duration();
        let view = self.timeline.view_for(total);
        // Zooming, dragging or following moved the view meanwhile: that wins.
        if !self.timeline_active() || (view.view_start - glide.set).abs() > 1e-9 {
            self.stop_glide();
            return;
        }
        let (start, done) = glide.at(std::time::Instant::now());
        self.timeline.set_scroll(start, total);
        glide.set = self.timeline.view_for(total).view_start;
        crate::keys::trace(format_args!("scroll_frame start={:.4} done={done}", glide.set));
        self.glide = Some(glide);
        if done {
            self.stop_glide();
            self.schedule_media_refresh(context);
        }
    }

    /// Ctrl+Shift+wheel: the row under the pointer, both over the ruler and toolbar.
    fn wheel_rows(&mut self, delta: i32, at: WheelAt) {
        // Precision devices send parts of a notch: keep what is under a pixel for the next one.
        let exact = f64::from(delta) / 120.0 * ROW_WHEEL_PX + self.timeline.row_wheel;
        let step = exact.trunc();
        self.timeline.row_wheel = exact - step;
        if step == 0.0 {
            return;
        }
        let shown = self.timeline.rows.fitted(self.editor_height());
        self.timeline.rows = if (VIDEO_TOP..game_top()).contains(&at.y) {
            rows::Rows::new(shown.video + step, shown.song).with_game(shown.game)
        } else if (game_top()..song_top()).contains(&at.y) {
            shown.with_game(shown.game + step)
        } else if (song_top()..canvas_h()).contains(&at.y) {
            rows::Rows::new(shown.video, shown.song + step).with_game(shown.game)
        } else {
            shown.grown(3.0 * step)
        };
        rows::save(self.timeline.rows);
        self.apply_rows();
    }

    /// Shift+Z: Fit, and back to the zoom before it.
    pub(crate) fn timeline_toggle_fit(&mut self) {
        let total = TimelineLayout::from_project(&self.project).duration();
        match self.timeline.unfit.take() {
            Some((px_per_sec, view_start)) if self.timeline.fit_mode => {
                self.timeline.fit_mode = false;
                self.timeline.px_per_sec = px_per_sec;
                self.timeline.view_start = view_start;
                self.timeline.sync_view(total);
            }
            stored => {
                self.timeline.unfit = if self.timeline.fit_mode {
                    stored
                } else {
                    Some((self.timeline.px_per_sec, self.timeline.view_start))
                };
                self.timeline.fit_all(total);
            }
        }
    }

    pub(crate) fn on_timeline_canvas_right_press(
        &mut self,
        x: f64,
        y: f64,
        _context: &ComponentContext<Self>,
    ) {
        if !self.timeline_active() || !x.is_finite() || !y.is_finite() {
            return;
        }
        if self.timeline.drag.is_some() {
            return;
        }
        let (layout, view) = self.timeline.sync_layout(&self.project);
        let total = layout.duration();
        let local_x = x - HEADER_W;
        let time = view
            .time(local_x.clamp(0.0, view.width.max(0.0)))
            .clamp(0.0, total);
        let clip = if view.width > 0.0 && local_x >= 0.0 && local_x <= view.width {
            clip_index_at_pointer(&layout, &view, local_x, y)
                .map(|index| layout.clips[index].shot_id.clone())
        } else {
            None
        };
        let track = timeline_context_track(y);
        let marker_index = if track == TimelineContextTrack::Song
            && view.width > 0.0
            && local_x >= 0.0
            && local_x <= view.width
        {
            song_marker_at_pointer(&self.project, &view, local_x, y, SONG_MARKER_HIT_PX)
        } else {
            None
        };
        if let Some(shot_id) = &clip {
            // Right-click keeps a selection that already contains the clip and acts on all
            // of it; on an unselected clip it first selects only that clip.
            if !self.selected_shots.contains(shot_id) {
                self.selected_shots = vec![shot_id.clone()];
                self.shots_anchor = Some(shot_id.clone());
                self.selected_shot = Some(shot_id.clone());
            }
            self.timeline.selected_song_marker = None;
        }
        self.timeline.last_song_press = None;
        self.timeline.hover_x = local_x.clamp(-HEADER_W, view.width.max(0.0));
        self.timeline.hover_y = y;
        self.context_menu = Some(TimelineContextTarget {
            x,
            y,
            time,
            shot_id: clip,
            marker_index,
            track,
        });
    }

    pub(crate) fn on_timeline_pointer_moved(
        &mut self,
        x: f64,
        y: f64,
        context: &ComponentContext<Self>,
    ) {
        if !self.timeline_active() || !x.is_finite() {
            return;
        }
        let local_x = x - HEADER_W;
        let clamped = local_x.clamp(0.0, self.timeline.width.max(0.0));
        let hover_x = local_x.clamp(-HEADER_W, self.timeline.width.max(0.0));
        let next_hover_y = if y.is_finite() && y >= 0.0 {
            y
        } else {
            self.timeline.hover_y
        };
        if self.timeline.drag.is_none()
            && (hover_x - self.timeline.hover_x).abs() <= 1e-9
            && next_hover_y == self.timeline.hover_y
        {
            return;
        }
        self.timeline.hover_x = hover_x;
        self.timeline.hover_y = next_hover_y;
        let Some(drag) = self.timeline.drag.clone() else {
            return;
        };
        let (layout, view) = self.timeline.sync_layout(&self.project);
        let total = layout.duration();
        // A press that has not moved far enough to drag anything only selects.
        if !matches!(drag, TimelineDrag::Scrub | TimelineDrag::ClipPress { .. }) {
            self.playback.follow = follows_after(UserAct::Edit);
        }
        match drag {
            TimelineDrag::Pan {
                press_x,
                start_view,
            } => {
                let wanted = view.clamp_view_start(start_view - (local_x - press_x) / view.px_per_sec);
                if (wanted - view.view_start).abs() > 1e-9 {
                    self.timeline.fit_mode = false;
                    self.timeline.view_start = wanted;
                    self.timeline.px_per_sec = view.px_per_sec;
                    self.playback.follow = follows_after(UserAct::Scroll);
                    self.schedule_media_refresh(context);
                }
            }
            // Height drags arrive as their own message.
            TimelineDrag::Rows { .. } => {}
            TimelineDrag::Scrub => {
                self.timeline.playhead = view.time(clamped).clamp(0.0, total);
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
            TimelineDrag::Trim(drag) => self.move_trim(drag, local_x, context),
            TimelineDrag::ClipPress {
                press_x,
                before,
                group,
                ..
            } => {
                if (clamped - press_x).abs() > REORDER_THRESHOLD_PX {
                    self.playback.follow = follows_after(UserAct::Edit);
                    let target = reorder_block_target(&layout, &group, view.time(clamped));
                    self.timeline.drag = Some(TimelineDrag::Reorder {
                        group,
                        target,
                        before,
                    });
                }
            }
            TimelineDrag::Reorder {
                group,
                before,
                ..
            } => {
                let target = reorder_block_target(&layout, &group, view.time(clamped));
                self.timeline.drag = Some(TimelineDrag::Reorder {
                    group,
                    target,
                    before,
                });
            }
            TimelineDrag::SongTrim {
                tail,
                press_x,
                from,
                before,
                changed,
            } => {
                let dx = clamped - press_x;
                if !changed && dx.abs() <= SONG_DRAG_THRESHOLD_PX {
                    return;
                }
                let wanted = from + dx / view.px_per_sec;
                if tail {
                    timeline_edit::set_song_end(&mut self.project, wanted);
                } else {
                    timeline_edit::set_song_start(&mut self.project, wanted);
                }
                let changed = self.project.music != before.music;
                self.timeline.drag = Some(TimelineDrag::SongTrim {
                    tail,
                    press_x,
                    from,
                    before,
                    changed,
                });
                self.schedule_media_refresh(context);
            }
            TimelineDrag::Song {
                press_x,
                start_offset,
                before,
                changed,
            } => {
                let dx = clamped - press_x;
                if !changed && dx.abs() <= SONG_DRAG_THRESHOLD_PX {
                    return;
                }
                if dx.abs() > SONG_DRAG_THRESHOLD_PX {
                    self.timeline.last_song_press = None;
                }
                let duration = self
                    .project
                    .music
                    .as_ref()
                    .map_or(0.0, |music| music.duration);
                let max_offset = if duration.is_finite() {
                    duration.max(0.0)
                } else {
                    0.0
                };
                let wanted = (start_offset - dx / view.px_per_sec).clamp(0.0, max_offset);
                let applied = timeline_edit::set_song_offset(&mut self.project, wanted);
                let changed = (applied - start_offset).abs() > 1e-9;
                self.timeline.drag = Some(TimelineDrag::Song {
                    press_x,
                    start_offset,
                    before,
                    changed,
                });
                self.schedule_media_refresh(context);
            }
            TimelineDrag::SongMarker {
                index,
                before,
                start_offset,
                changed,
                ..
            } => {
                let target = view.time(clamped).clamp(0.0, total);
                let knock_times: Vec<f64> = knock_markers(&self.project)
                    .into_iter()
                    .map(|knock| knock.montage_time)
                    .collect();
                let snapped =
                    snap_marker_target(target, &knock_times, view.px_per_sec, self.timeline.snap);
                let final_target = snapped.unwrap_or(target);
                let applied =
                    timeline_edit::slip_song_marker_to(&mut self.project, index, final_target);
                let changed =
                    applied.map_or(changed, |offset| (offset - start_offset).abs() > 1e-9);
                let snap_target = if applied.is_some() { snapped } else { None };
                self.timeline.drag = Some(TimelineDrag::SongMarker {
                    index,
                    before,
                    start_offset,
                    changed,
                    snap_target,
                });
                self.schedule_media_refresh(context);
            }
            TimelineDrag::Downbeat { replace, press_x, choice: old_choice, .. } => {
                use borncut_core::beat_sync::{choose_downbeat, grid_with_choices, synced_grid};
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
                if (clamped - press_x).abs() < 2.0 && old_choice.is_none() { return; }
                let Some(grid) = synced_grid(&self.project) else { return };
                let target = view.time(clamped) + timeline_edit::song_offset(&self.project);
                let snap = self.timeline.snap && unsafe { GetAsyncKeyState(i32::from(VK_MENU)) } >= 0;
                let choice = grid.choice(target, snap);
                if choice == old_choice { return; }
                let preview = choice.map(|choice| {
                    let mut choices = grid.downbeats.clone();
                    choices.retain(|anchor| Some(anchor.beat) != replace);
                    choose_downbeat(&mut choices, choice);
                    Arc::new(grid_with_choices(&self.project, &grid.map, &choices))
                });
                self.timeline.drag = Some(TimelineDrag::Downbeat { replace, press_x, choice, preview });
            }
            TimelineDrag::ShotLevel {
                press_y,
                start_level,
                start_levels,
                ..
            } => {
                if !y.is_finite() || y < 0.0 {
                    return;
                }
                let level = shot_level_at_y(shot_level_y(start_level) + y - press_y);
                let delta = i32::from(level) - i32::from(start_level);
                let mut changed = false;
                for (id, start) in &start_levels {
                    let level = level_after_delta(*start, delta);
                    if let Some(shot) = self.project.shot_mut(id)
                        && shot.audio.level != level
                    {
                        shot.audio.level = level;
                        changed = true;
                    }
                }
                if changed {
                    self.timeline.last_level_press = None;
                }
            }
            TimelineDrag::Range {
                anchor_frame,
                press_x,
                moved,
            } => {
                if !moved && (clamped - press_x).abs() < RANGE_DRAG_THRESHOLD_PX {
                    return;
                }
                let raw = view.time(clamped).clamp(0.0, total);
                let snapped = snap_time_to_edits(
                    raw,
                    &layout,
                    self.timeline.playhead,
                    view.px_per_sec,
                    self.timeline.snap,
                );
                let current_frame = time_to_frame_clamped(snapped, layout.total_frames);
                self.timeline.range = range_from_frames(anchor_frame, current_frame);
                self.timeline.drag = Some(TimelineDrag::Range {
                    anchor_frame,
                    press_x,
                    moved: true,
                });
            }
        }
    }

    pub(crate) fn on_timeline_release(&mut self, context: &ComponentContext<Self>) {
        let Some(drag) = self.timeline.drag.take() else {
            return;
        };
        self.timeline.cancel_state = None;
        match drag {
            TimelineDrag::Trim(drag) => self.release_trim(drag, context),
            TimelineDrag::Downbeat { choice: Some(choice), replace, .. } =>
                self.correct_downbeat(choice, replace, context),
            TimelineDrag::Downbeat { .. } => {}
            TimelineDrag::ShotLevel { before, .. } => {
                if before != self.edit_snapshot() {
                    self.record_history(before);
                    self.invalidate_timeline_playback(context);
                    self.after_project_change(context);
                }
            }
            TimelineDrag::Song {
                before, changed, ..
            }
            | TimelineDrag::SongTrim {
                before, changed, ..
            } => {
                if changed {
                    self.record_history(before);
                    self.invalidate_timeline_playback(context);
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            TimelineDrag::SongMarker {
                before, changed, ..
            } => {
                if changed {
                    self.record_history(before);
                    self.timeline_clamp_playhead();
                    self.invalidate_timeline_playback(context);
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            TimelineDrag::Reorder {
                group,
                target,
                before,
            } => {
                if timeline_edit::reorder_included_block(&mut self.project, &group, target) {
                    self.record_history(before);
                    self.timeline_clamp_playhead();
                    self.invalidate_timeline_playback(context);
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            TimelineDrag::Range { moved, .. } => {
                if !moved {
                    self.timeline.clear_range();
                }
            }
            TimelineDrag::Scrub => {
                self.timeline_clamp_playhead();
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
            TimelineDrag::ClipPress {
                shot_id,
                pending_select,
                collapse_on_release,
                ..
            } => {
                if let Some((ctrl, shift)) = pending_select {
                    self.apply_timeline_selection(&shot_id, ctrl, shift);
                } else if collapse_on_release {
                    self.apply_timeline_selection(&shot_id, false, false);
                }
            }
            TimelineDrag::Pan { .. } => {}
            TimelineDrag::Rows { .. } => {
                rows::save(self.timeline.rows);
                self.schedule_media_refresh(context);
            }
        }
    }

    pub(crate) fn cancel_timeline_gesture(&mut self, context: &ComponentContext<Self>) {
        self.timeline.clear_zoom_lock();
        let Some(drag) = self.timeline.drag.take() else {
            // No active pointer gesture: Escape clears the selected edit and beat marker.
            self.timeline.selected_edit = None;
            self.timeline.selected_song_marker = None;
            self.timeline.last_song_press = None;
            return;
        };
        self.timeline.last_song_press = None;
        let Some(state) = self.timeline.cancel_state.take() else {
            return;
        };
        let playhead_before = self.timeline.playhead;
        self.restore_snapshot(state.snapshot);
        self.timeline.range = state.range;
        self.timeline.playhead = state.playhead;
        self.timeline.view_start = state.view_start;
        self.timeline.px_per_sec = state.px_per_sec;
        self.timeline.fit_mode = state.fit_mode;
        self.timeline.selected_song_marker = state.selected_song_marker;
        self.clamp_selected_song_marker();
        self.timeline_clamp_playhead();
        self.invalidate_timeline_playback(context);
        self.selected_shots
            .retain(|id| self.project.shot(id).is_some());
        if self
            .selected_shot
            .as_ref()
            .is_none_or(|id| !self.selected_shots.contains(id))
        {
            self.selected_shot = self.selected_shots.last().cloned();
        }
        if self
            .shots_anchor
            .as_ref()
            .is_some_and(|id| !self.selected_shots.contains(id))
        {
            self.shots_anchor = self.selected_shot.clone();
        }
        match drag {
            TimelineDrag::Trim(_) => self.preview_selected_shot(context),
            TimelineDrag::Scrub
                if (playhead_before - self.timeline.playhead).abs() > 1e-9 =>
            {
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
            _ => {}
        }
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Selects a shot from the list: included shots move the playhead to their clip start;
    /// excluded shots keep the clamped playhead and preview their source start.
    pub(crate) fn select_shot_for_timeline(
        &mut self,
        shot_id: &str,
        context: &ComponentContext<Self>,
    ) {
        let Some(shot) = self.project.shot(shot_id).cloned() else {
            return;
        };
        self.stop_timeline_playback();
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        self.timeline.drag = None;
        self.timeline.clear_zoom_lock();
        self.timeline.selected_edit = None;
        self.timeline.selected_song_marker = None;
        self.timeline.last_song_press = None;
        if let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == shot_id) {
            self.timeline.playhead = clip.start_time().clamp(0.0, total);
            self.ensure_source_preview(
                shot_id,
                clip.source_in_frame as f64 * FRAME_SECONDS,
                context,
            );
        } else {
            self.timeline.playhead = self.timeline.playhead.clamp(0.0, total);
            self.ensure_source_preview(shot_id, shot.start, context);
        }
    }

    pub(crate) fn timeline_zoom_by(&mut self, factor: f64) {
        let total = TimelineLayout::from_project(&self.project).duration();
        let width = self.timeline.width;
        self.timeline.zoom_by(factor, width / 2.0, total);
    }

    pub(crate) fn timeline_fit_all(&mut self) {
        let total = TimelineLayout::from_project(&self.project).duration();
        self.timeline.fit_all(total);
    }

    pub(crate) fn timeline_split(&mut self, context: &ComponentContext<Self>) {
        let (layout, _view) = self.timeline.sync_layout(&self.project);
        let playhead = self.timeline.playhead_clamped(layout.duration());
        let Some((clip_index, frame)) = split_target(&self.project, &layout, playhead) else {
            return;
        };
        let shot_id = layout.clips[clip_index].shot_id.clone();
        let before = self.edit_snapshot();
        if timeline_edit::split_shot(&mut self.project, &shot_id, frame).is_some() {
            self.record_history(before);
            // The left half keeps the shot id and stays selected; playhead is unchanged.
            self.select_single_shot(&shot_id);
            self.invalidate_timeline_playback(context);
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        }
    }

    /// Toolbar Remove: removes every selected shot from the timeline in one undo step.
    pub(crate) fn timeline_remove(&mut self, context: &ComponentContext<Self>) {
        let ids = self.timeline_menu_targets();
        if !ids.is_empty() {
            self.remove_shots_from_timeline(ids, context);
        }
    }

    /// Selected shots when there is a selection, else the primary shot.
    fn timeline_menu_targets(&self) -> Vec<String> {
        if !self.selected_shots.is_empty() {
            self.selected_shots.clone()
        } else {
            self.selected_shot.clone().into_iter().collect()
        }
    }

    fn timeline_reset_range_for(&mut self, shot_id: &str, context: &ComponentContext<Self>) {
        let Some(shot) = self.project.shot(shot_id).cloned() else {
            return;
        };
        let Some(duration) = self
            .project
            .file(&shot.source)
            .map(|file| file.duration)
            .filter(|duration| duration.is_finite() && *duration > 0.0)
        else {
            return;
        };
        let (start, end) = clamp_range(shot.detected_in, shot.detected_out, duration);
        if (start - shot.start).abs() <= 1e-12 && (end - shot.end).abs() <= 1e-12 {
            return;
        }
        let before = self.edit_snapshot();
        let Some(target) = self.project.shot_mut(shot_id) else {
            return;
        };
        target.start = start;
        target.end = end;
        self.record_history(before);
        self.timeline_clamp_playhead();
        self.invalidate_timeline_playback(context);
        self.preview_selected_shot(context);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Duplicates every included shot in `ids`, one undo step. The copies become selected.
    fn timeline_duplicate_ids(&mut self, ids: &[String], context: &ComponentContext<Self>) {
        let targets: Vec<String> = self
            .project
            .shots
            .iter()
            .filter(|shot| ids.iter().any(|id| id == &shot.id))
            .map(|shot| shot.id.clone())
            .collect();
        if targets.is_empty() {
            return;
        }
        let before = self.edit_snapshot();
        let mut new_ids = Vec::new();
        for id in &targets {
            if let Some(new_id) = timeline_edit::duplicate_included_shot(&mut self.project, id) {
                new_ids.push(new_id);
            }
        }
        let Some(last_new) = new_ids.last().cloned() else {
            return;
        };
        self.record_history(before);
        self.selected_shots = new_ids.clone();
        self.shots_anchor = new_ids.first().cloned();
        self.selected_shot = Some(last_new);
        self.timeline.selected_song_marker = None;
        self.timeline_clamp_playhead();
        self.invalidate_timeline_playback(context);
        self.preview_selected_shot(context);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Trims `edge` of `shot_id` to montage timeline `frame` (Start here / End here). Keeps
    /// selection and pushes one history entry on success.
    pub(crate) fn timeline_trim_edge(
        &mut self,
        shot_id: &str,
        edge: TrimEdge,
        frame: i64,
        context: &ComponentContext<Self>,
    ) {
        let layout = TimelineLayout::from_project(&self.project);
        if !trim_edge_at_frame_valid(&self.project, &layout, shot_id, frame) {
            return;
        }
        let before = self.edit_snapshot();
        if timeline_edit::trim_edge_at_frame(&mut self.project, shot_id, edge, frame) {
            self.record_history(before);
            self.select_single_shot(shot_id);
            self.timeline_clamp_playhead();
            self.invalidate_timeline_playback(context);
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        }
    }

    /// Q / W: trims the start or end of the clip under the playhead to the playhead. The clip
    /// does not need to be selected first.
    pub(crate) fn timeline_trim_here(&mut self, edge: TrimEdge, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let frame = seconds_to_frames(self.timeline.playhead_clamped(layout.duration()));
        let Some((index, _)) = layout.clip_at_timeline_frame(frame) else {
            return;
        };
        let Some(shot_id) = layout.clips.get(index).map(|clip| clip.shot_id.clone()) else {
            return;
        };
        self.timeline_trim_edge(&shot_id, edge, frame, context);
    }

    /// K (pause) and L (play). Each only acts when the state is not already the requested one.
    pub(crate) fn timeline_set_playing(&mut self, playing: bool, context: &ComponentContext<Self>) {
        if playing == self.playback.playing {
            return;
        }
        if playing {
            self.timeline_play_pause(context);
        } else {
            self.pause_timeline_playback();
        }
    }

    /// Home and End move the playhead to the start or end and preview that frame.
    pub(crate) fn timeline_seek_edge(&mut self, end: bool, context: &ComponentContext<Self>) {
        let total = TimelineLayout::from_project(&self.project).duration();
        self.timeline.playhead = if end { total } else { 0.0 };
        if total > 0.0 {
            self.timeline_preview_at_time(self.timeline.playhead, context);
        }
    }

    /// Page Up and Page Down move the playhead by one visible screen width.
    pub(crate) fn timeline_page_step(&mut self, direction: i32, context: &ComponentContext<Self>) {
        let total = TimelineLayout::from_project(&self.project).duration();
        if total <= 0.0 {
            return;
        }
        let view = self.timeline.view_for(total);
        let page = view.width / view.px_per_sec.max(1e-9);
        let target = (self.timeline.playhead + f64::from(direction) * page).clamp(0.0, total);
        self.timeline.playhead = target;
        self.timeline_preview_at_time(target, context);
    }

    /// `=` and `-` zoom 1.5x around the playhead, which stays under the same time.
    pub(crate) fn timeline_zoom_step(&mut self, direction: i32) {
        let total = TimelineLayout::from_project(&self.project).duration();
        if total <= 0.0 {
            return;
        }
        let playhead = self.timeline.playhead_clamped(total);
        let view = self.timeline.view_for(total);
        let factor = 1.5f64.powi(direction);
        self.timeline
            .zoom_at(factor, playhead, view.x(playhead), total);
    }

    /// I and O set the range start or end at the playhead and keep the other end.
    pub(crate) fn timeline_set_range_edge(&mut self, end: bool) {
        let layout = TimelineLayout::from_project(&self.project);
        let frame = seconds_to_frames(self.timeline.playhead_clamped(layout.duration()));
        let current = selected_range_frames(self.timeline.range);
        self.timeline.range = if end {
            let start = current.map_or(0, |(start, _)| start);
            range_from_frames(start, frame)
        } else {
            let stop = current.map_or(layout.total_frames, |(_, stop)| stop);
            range_from_frames(frame, stop)
        };
    }

    /// M adds a beat marker at the playhead (needs a song).
    pub(crate) fn timeline_add_marker_at_playhead(&mut self, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let playhead = self.timeline.playhead_clamped(layout.duration());
        self.timeline_add_beat_marker_at(playhead, context);
    }

    /// Shift+M and Ctrl+Shift+M jump to the next or previous beat marker from the playhead.
    pub(crate) fn timeline_next_marker(
        &mut self,
        direction: i32,
        context: &ComponentContext<Self>,
    ) {
        let total = TimelineLayout::from_project(&self.project).duration();
        let count = self
            .project
            .music
            .as_ref()
            .map_or(0, |music| music.beat_markers.len());
        let mut times: Vec<f64> = (0..count)
            .filter_map(|index| timeline_edit::song_marker_montage_time(&self.project, index))
            .filter(|time| time.is_finite())
            .collect();
        times.sort_by(f64::total_cmp);
        let playhead = self.timeline.playhead_clamped(total);
        const EPS: f64 = 1e-4;
        let target = if direction > 0 {
            times.iter().copied().find(|time| *time > playhead + EPS)
        } else {
            times
                .iter()
                .rev()
                .copied()
                .find(|time| *time < playhead - EPS)
        };
        if let Some(target) = target {
            self.timeline.playhead = target.clamp(0.0, total);
            self.timeline_preview_at_time(self.timeline.playhead, context);
        }
    }

    /// Ctrl+Shift+/ duplicates every selected clip in one undo step.
    pub(crate) fn timeline_duplicate_selected(&mut self, context: &ComponentContext<Self>) {
        let ids = self.timeline_menu_targets();
        self.timeline_duplicate_ids(&ids, context);
    }

    pub(crate) fn timeline_remove_range(&mut self, context: &ComponentContext<Self>) {
        let Some((start, end)) = selected_range_frames(self.timeline.range) else {
            return;
        };
        let total_frames = TimelineLayout::from_project(&self.project).total_frames;
        let start = start.clamp(0, total_frames);
        let end = end.clamp(0, total_frames);
        if end <= start {
            self.timeline.clear_range();
            return;
        }
        let before = self.edit_snapshot();
        if timeline_edit::remove_timeline_range(&mut self.project, start, end) {
            self.record_history(before);
            self.timeline.clear_range();
            self.timeline_clamp_playhead();
            self.invalidate_timeline_playback(context);
            self.select_sensible_clip();
            self.ensure_selected_shot(context);
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        } else {
            self.timeline.clear_range();
        }
    }

    fn select_sensible_clip(&mut self) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let playhead = self.timeline.playhead_clamped(total);
        let frame = seconds_to_frames(playhead);
        self.timeline.selected_song_marker = None;
        let id = layout
            .clip_at_timeline_frame(frame)
            .map(|(index, _)| layout.clips[index].shot_id.clone())
            .or_else(|| {
                layout
                    .clips
                    .iter()
                    .rev()
                    .find(|clip| clip.start_time() <= playhead + 1e-9)
                    .map(|clip| clip.shot_id.clone())
            })
            .or_else(|| layout.clips.first().map(|clip| clip.shot_id.clone()));
        self.selected_shots = id.clone().into_iter().collect();
        self.shots_anchor = id.clone();
        self.selected_shot = id;
    }

    pub(crate) fn on_timeline_menu_action(&mut self, key: &str, context: &ComponentContext<Self>) {
        let (prefix, action) = key.split_once(':').unwrap_or(("menu", key));
        let is_context = prefix == "canvas";
        let layout = TimelineLayout::from_project(&self.project);
        let playhead_frame = seconds_to_frames(self.timeline.playhead_clamped(layout.duration()));
        let target = if is_context {
            self.context_menu.clone()
        } else {
            None
        };
        let target_shot = if is_context {
            target
                .as_ref()
                .and_then(|target| target.shot_id.clone())
                .or_else(|| self.selected_shot.clone())
        } else {
            self.selected_shot.clone()
        };
        let edge_frame = target.as_ref().map_or(playhead_frame, |target| {
            time_to_frame_clamped(target.time, layout.total_frames)
        });
        match action {
            "Duplicate clip" => {
                if let Some(shot_id) = target_shot {
                    let targets = selection::row_targets(&self.selected_shots, &shot_id);
                    self.timeline_duplicate_ids(&targets, context);
                }
            }
            "Star" | "Unstar" => {
                if let Some(shot_id) = target_shot {
                    self.toggle_star(&shot_id, context);
                }
            }
            "Start here" | "End here" => {
                let Some(shot_id) = target_shot else {
                    return;
                };
                let edge = if action == "Start here" {
                    TrimEdge::Start
                } else {
                    TrimEdge::End
                };
                self.timeline_trim_edge(&shot_id, edge, edge_frame, context);
            }
            "Reset to detected range" => {
                if let Some(shot_id) = target_shot {
                    self.timeline_reset_range_for(&shot_id, context);
                }
            }
            "Split at playhead" => self.timeline_split(context),
            "Remove from timeline" => {
                if let Some(shot_id) = target_shot {
                    let targets = selection::row_targets(&self.selected_shots, &shot_id);
                    self.remove_shots_from_timeline(targets, context);
                }
            }
            "Add beat marker" => {
                if let Some(target) = &target {
                    self.timeline_add_beat_marker_at(target.time, context);
                }
            }
            "Remove beat marker" => {
                if let Some(index) = target.as_ref().and_then(|target| target.marker_index) {
                    self.timeline_remove_beat_marker(index, context);
                }
            }
            "Set as downbeat" => {
                let Some(target) = target.filter(|t| t.track == TimelineContextTrack::Song) else { return };
                let view = self.timeline.view_for(layout.duration());
                if let Some(source) = planner_beat_at(&self.project, &view, target.x - HEADER_W, false)
                    && let Some(choice) = borncut_core::beat_sync::synced_grid(&self.project)
                        .and_then(|grid| grid.choice(source, true))
                {
                    self.correct_downbeat(choice, None, context);
                }
            }
            "Mute" | "Unmute" | "Reset volume" => {
                if let Some(id) = target
                    .filter(|t| t.track == TimelineContextTrack::GameSound)
                    .and_then(|t| t.shot_id)
                {
                    let targets = selection::row_targets(&self.selected_shots, &id);
                    self.set_shots_audio(
                        &targets,
                        |audio| match action {
                            "Mute" => audio.muted = true,
                            "Unmute" => audio.muted = false,
                            _ => *audio = Default::default(),
                        },
                        context,
                    );
                }
            }
            "Add beat marker at playhead" => {
                let playhead = self.timeline.playhead_clamped(layout.duration());
                self.timeline_add_beat_marker_at(playhead, context);
            }
            "Remove selected beat marker" => {
                if let Some(index) = self.timeline.selected_song_marker {
                    self.timeline_remove_beat_marker(index, context);
                }
            }
            "Clear range" => self.timeline.clear_range(),
            "Keyboard shortcuts" => self.shortcuts_open = true,
            _ => {}
        }
    }

    /// Drops a selected song marker that no longer points at an existing marker.
    pub(crate) fn clamp_selected_song_marker(&mut self) {
        self.timeline.selected_song_marker =
            clamp_song_marker_selection(self.timeline.selected_song_marker, &self.project);
    }

    /// Adds a manual beat marker at `montage_time` (history push, selects the new marker and
    /// marks the project dirty).
    fn timeline_add_beat_marker_at(&mut self, montage_time: f64, context: &ComponentContext<Self>) {
        let before = self.edit_snapshot();
        let Some(index) = timeline_edit::add_song_marker(&mut self.project, montage_time) else {
            return;
        };
        self.record_history(before);
        self.timeline.selected_song_marker = Some(index);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Removes the selected beat marker, if there is one.
    pub(crate) fn timeline_remove_marker_selected(&mut self, context: &ComponentContext<Self>) {
        if let Some(index) = self.timeline.selected_song_marker
            && index
                < self
                    .project
                    .music
                    .as_ref()
                    .map_or(0, |music| music.beat_markers.len())
        {
            self.timeline_remove_beat_marker(index, context);
        }
    }

    /// Removes manual beat marker `index` (history push, clears marker selection, marks dirty).
    fn timeline_remove_beat_marker(&mut self, index: usize, context: &ComponentContext<Self>) {
        let before = self.edit_snapshot();
        if timeline_edit::remove_song_marker(&mut self.project, index) {
            self.record_history(before);
            self.timeline.selected_song_marker = None;
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        }
    }

    pub(crate) fn timeline_step_frame(&mut self, direction: i32, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let total_frames = layout.total_frames;
        let current = seconds_to_frames(self.timeline.playhead.clamp(0.0, total));
        let next = (current + i64::from(direction)).clamp(0, total_frames);
        self.timeline.playhead = (next as f64 * FRAME_SECONDS).clamp(0.0, total);
        if total_frames > 0 {
            // At the exact total this selects the last clip and previews its final frame.
            self.preview_timeline_position(self.timeline.playhead, false, context);
        }
    }

    pub(crate) fn timeline_prev_cut(&mut self, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let boundaries = cut_boundaries(&layout);
        let playhead = self.timeline.playhead.clamp(0.0, total);
        if let Some(target) = previous_cut(&boundaries, playhead) {
            self.timeline.playhead = target.clamp(0.0, total);
            if total > 0.0 {
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
        }
    }

    pub(crate) fn timeline_next_cut(&mut self, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let boundaries = cut_boundaries(&layout);
        let playhead = self.timeline.playhead.clamp(0.0, total);
        if let Some(target) = next_cut(&boundaries, playhead) {
            self.timeline.playhead = target.clamp(0.0, total);
            if total > 0.0 {
                self.timeline_preview_at_time(self.timeline.playhead, context);
            }
        }
    }

    /// Logs pointer queue/handle latency around a timeline input handler.
    pub(crate) fn traced_timeline_input(
        &mut self,
        kind: &'static str,
        action: impl FnOnce(&mut Self),
    ) {
        if !self.trace.enabled() {
            action(self);
            return;
        }
        let started = match self.trace.take_input() {
            Some((mark_kind, at)) => {
                self.trace.log(
                    "queue_ms",
                    format!("kind={mark_kind} ms={}", at.elapsed().as_millis()),
                );
                Instant::now()
            }
            None => Instant::now(),
        };
        action(self);
        self.trace.log(
            "handle_ms",
            format!("kind={kind} ms={}", started.elapsed().as_millis()),
        );
    }

    /// Shows the montage frame at timeline `time` (scrubbing, cut jumps). Playback keeps going
    /// when it was playing.
    pub(crate) fn timeline_preview_at_time(&mut self, time: f64, context: &ComponentContext<Self>) {
        self.preview_timeline_position(time, true, context);
    }

    fn preview_timeline_position(&mut self, time: f64, scrub: bool, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let frame = seconds_to_frames(playback_seek_time(time, total))
            .clamp(0, (layout.total_frames - 1).max(0));
        let loaded = self.sync_montage(frame);
        if loaded.is_none() {
            self.preview_at_timeline_time(time, context);
            return;
        }
        // A seek resumes following after the user has scrolled away.
        self.playback.follow = follows_after(UserAct::Seek);
        if let Some((index, local)) = layout.clip_at_timeline_frame(frame)
            && let Some(clip) = layout.clips.get(index)
        {
            let prepared = self.prepared_scrub_target(clip, local);
            let editing_picture = std::mem::take(&mut self.preview.editing_picture);
            if let Some(engine) = self.preview.montage() {
                let changed = editing_picture || engine.status().frame != frame;
                if scrub && (prepared.is_some() || (loaded == Some(false) && changed)) {
                    engine.scrub(frame, prepared);
                } else if loaded == Some(false) && changed {
                    engine.seek(frame);
                }
            }
            if self.selected_shot.as_deref() != Some(clip.shot_id.as_str()) {
                self.select_single_shot(&clip.shot_id);
            } else if self.selected_shots.len() != 1 {
                self.selected_shots = vec![clip.shot_id.clone()];
                self.shots_anchor = Some(clip.shot_id.clone());
            }
        }
        self.preview.show_montage();
    }

    /// Space and the play button: play from the playhead, or pause.
    pub(crate) fn timeline_play_pause(&mut self, context: &ComponentContext<Self>) {
        if self.playback.playing {
            self.pause_timeline_playback();
            self.fill_prep_in_background(context);
            return;
        }
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        if layout.clips.is_empty() {
            return;
        }
        let frame = if self.timeline.playhead >= total - 1e-4 {
            0
        } else {
            seconds_to_frames(playback_seek_time(self.timeline.playhead, total))
        };
        self.preview.retry_montage();
        if !self.preview_montage_frame(frame) {
            self.timeline_playback_failed("The preview engine couldn't start.".to_string());
            return;
        }
        if let Some(engine) = self.preview.montage() {
            engine.play();
        }
        self.pause_scrub_backfill();
        self.pause_prep();
        self.pause_timeline_media();
        self.playback.playing = true;
        self.playback.failed_clip = None;
        self.warm_knocks();
        self.playback.follow = follows_after(UserAct::Play);
        self.playback.play_started_at = Some(Instant::now());
        self.playback.generation = self.playback.generation.wrapping_add(1);
        self.playback.timer = Some(context.set_timeout(PLAY_TICK, Message::TimelinePlayTick));
        self.trace
            .log("play_start", format!("pos={:.3}", self.timeline.playhead));
    }

    /// Follows the engine's playhead while playing, and stops at the end of the montage.
    pub(crate) fn on_timeline_play_tick(&mut self, context: &ComponentContext<Self>) {
        if !self.playback.playing {
            return;
        }
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let Some(engine) = self.preview.montage() else {
            self.stop_timeline_playback();
            return;
        };
        let status = engine.status();
        self.audio_notice = status.audio_notice;
        if status.lost {
            // Play again from the playhead on a new engine.
            self.stop_timeline_playback();
            self.timeline_play_pause(context);
            return;
        }
        if let Some(error) = status.error {
            // Said once; the other clips keep playing.
            if self.playback.failed_clip.as_ref() != Some(&error) {
                self.playback.failed_clip = Some(error.clone());
                self.notice = Some(Notice::error("Can't preview a clip", error, String::new()));
            }
        }
        if status.ended {
            self.stop_timeline_playback();
            self.fill_prep_in_background(context);
            self.timeline.playhead = total;
            self.trace.log("play_end", format!("pos={total:.3}"));
            if self.looping {
                self.timeline.playhead = 0.0;
                self.timeline_play_pause(context);
            }
            return;
        }
        let frame = status.frame.clamp(0, (layout.total_frames - 1).max(0));
        self.timeline.playhead = TimelineLayout::frame_to_time(frame);
        let mut next_cut = None;
        if let Some((index, _)) = layout.clip_at_timeline_frame(frame)
            && let Some(clip) = layout.clips.get(index)
        {
            if self.selected_shot.as_deref() != Some(clip.shot_id.as_str()) {
                self.select_single_shot(&clip.shot_id);
            }
            next_cut = Some(clip.start_time() + clip.duration_time());
        }
        let playhead = self.timeline.playhead;
        let mut view = self.timeline.view_for(total);
        if self.playback.follow
            && self.timeline.drag.is_none()
            && let Some(start) = page_start(view.view_start, view.visible_span(), playhead)
            && self.timeline.set_scroll(start, total)
        {
            view = self.timeline.view_for(total);
            // One jump, nothing to coalesce: asking now saves a rebuild of the window.
            self.on_timeline_media_refresh(context);
        }
        let delay = if self.playhead_layer_live() {
            let view_end = view.view_start + view.visible_span();
            tick_delay(playhead, next_cut, Some(view_end))
        } else {
            PLAY_TICK
        };
        self.playback.timer = Some(context.set_timeout(delay, Message::TimelinePlayTick));
    }

    fn current_media_plan(&mut self) -> Option<MediaPlan> {
        if !self.timeline_active() {
            return None;
        }
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let view = self.timeline.view_for(total);
        let key = media_plan_key(&self.project, &layout, &view, self.prepared_revision);
        let plan = plan_timeline_media(&self.project, &layout, &view, &self.prepared);
        self.media.plan_key = Some(key);
        self.media.cached_plan = Some(plan.clone());
        Some(plan)
    }

    /// Cancels any in-flight media load and pending debounce without dropping cached media.
    pub(crate) fn pause_timeline_media(&mut self) {
        self.cancel_media_job();
        if let Some(timer) = self.media.refresh_timer.take() {
            timer.cancel();
        }
        self.media.debounced = false;
        self.media.last_wanted = None;
    }

    /// Cancels pending media work and clears all loaded media for a different project.
    pub(crate) fn reset_timeline_media(&mut self) {
        self.pause_timeline_media();
        self.media.job_tiles = 0;
        self.media.job_waves = 0;
        self.media.job_failed = 0;
        self.media.plan_key = None;
        self.media.cached_plan = None;
        self.media.tiles.clear();
        self.media.waves.clear();
        self.media.failed.clear();
    }

    fn cancel_media_job(&mut self) {
        if let Some(cancel) = self.media.cancel.take() {
            cancel.cancel();
        }
        self.media.generation = self.media.generation.wrapping_add(1);
        self.media.in_flight.clear();
        self.media.last_dispatched = None;
        self.media.job_started = None;
    }

    /// Compares the wanted media keys for the current view with the last observed set and
    /// arms/resets the debounce timer when they change.
    pub(crate) fn schedule_media_refresh(&mut self, context: &ComponentContext<Self>) {
        // Planning costs milliseconds: while dragging, only the timer is armed and it plans.
        if self.timeline.drag.is_some() {
            if self.media.refresh_timer.is_none() {
                self.media.debounced = true;
                self.media.refresh_timer =
                    Some(context.set_timeout(MEDIA_DEBOUNCE, Message::TimelineMediaRefresh));
            }
            return;
        }
        let wanted = self
            .current_media_plan()
            .map(|plan| plan.wanted_keys())
            .unwrap_or_default();
        if self.media.last_wanted.as_ref() == Some(&wanted) {
            return;
        }
        self.media.last_wanted = Some(wanted);
        self.media.debounced = true;
        self.media.refresh_timer =
            Some(context.set_timeout(MEDIA_DEBOUNCE, Message::TimelineMediaRefresh));
    }

    pub(crate) fn on_timeline_media_refresh(&mut self, context: &ComponentContext<Self>) {
        self.media.refresh_timer = None;
        self.media.debounced = false;
        if matches!(self.timeline.drag, Some(TimelineDrag::Trim(_))) {
            return;
        }
        self.reprioritize_prep();
        let Some(plan) = self.current_media_plan() else {
            self.cancel_media_job();
            return;
        };
        let wanted = plan.wanted_keys();
        self.media.last_wanted = Some(wanted.clone());
        // Waveforms come straight from prepared peaks: no worker, no disk.
        for (key, values) in &plan.waves {
            self.media.waves.insert(key.clone(), values.clone());
        }
        self.prune_media(&wanted);
        if let Some(cancel) = self.media.cancel.take() {
            cancel.cancel();
        }
        self.media.in_flight.clear();
        self.media.generation = self.media.generation.wrapping_add(1);
        let generation = self.media.generation;
        self.media.job_tiles = 0;
        self.media.job_waves = 0;
        self.media.job_failed = 0;
        self.media.last_dispatched = Some(wanted);
        let mut seen = HashSet::new();
        let mut jobs = Vec::new();
        for request in plan.requests {
            let key = request.key().to_string();
            if self.media.tiles.contains_key(&key)
                || self.media.failed.contains(&key)
                || !seen.insert(key.clone())
            {
                continue;
            }
            jobs.push(request);
        }
        if jobs.is_empty() {
            return;
        }
        for job in &jobs {
            self.media.in_flight.insert(job.key().to_string());
        }
        let cancel = CancelFlag::new();
        self.media.cancel = Some(cancel.clone());
        self.media.job_started = Some(Instant::now());
        if self.trace.enabled() {
            self.trace
                .log("media_request", format!("n={}", jobs.len()));
        }
        let completion = context.completion();
        thread::spawn(move || {
            timeline_media_worker(generation, jobs, cancel, completion);
        });
    }

    /// Keeps the decoded tiles and waveforms bounded: entries the current view does not want
    /// are dropped once the caches grow past a small limit.
    fn prune_media(&mut self, wanted: &[String]) {
        const MAX_TILES: usize = 480;
        const MAX_WAVES: usize = 240;
        if self.media.tiles.len() > MAX_TILES {
            let keep: HashSet<&str> = wanted.iter().map(String::as_str).collect();
            self.media.tiles.retain(|key, _| keep.contains(key.as_str()));
        }
        if self.media.waves.len() > MAX_WAVES {
            let keep: HashSet<&str> = wanted.iter().map(String::as_str).collect();
            self.media.waves.retain(|key, _| keep.contains(key.as_str()));
        }
    }

    pub(crate) fn on_timeline_media_item(
        &mut self,
        generation: u64,
        key: String,
        tile: Option<PathBuf>,
    ) {
        if generation != self.media.generation {
            return;
        }
        if self.media.tiles.contains_key(&key) || self.media.failed.contains(&key) {
            return;
        }
        match tile {
            Some(path) => match Image::new().source_file(&path) {
                Ok(image) => {
                    self.media
                        .tiles
                        .insert(key, image.stretch(Stretch::UniformToFill));
                    self.media.job_tiles += 1;
                }
                Err(_) => {
                    self.media.failed.insert(key);
                    self.media.job_failed += 1;
                }
            },
            None => {
                self.media.failed.insert(key);
                self.media.job_failed += 1;
            }
        }
    }

    pub(crate) fn on_timeline_media_job_done(
        &mut self,
        generation: u64,
        context: &ComponentContext<Self>,
    ) {
        if generation != self.media.generation {
            return;
        }
        self.media.in_flight.clear();
        self.media.cancel = None;
        let elapsed = self
            .media
            .job_started
            .take()
            .map_or(0, |started| started.elapsed().as_millis());
        if self.trace.enabled() {
            self.trace.log(
                "media_done",
                format!(
                    "gen={generation} ms={elapsed} tiles={} waves={} failed={}",
                    self.media.job_tiles, self.media.job_waves, self.media.job_failed
                ),
            );
        }
        let wanted = self
            .current_media_plan()
            .map(|plan| plan.wanted_keys())
            .unwrap_or_default();
        if self.media.last_dispatched.as_ref() != Some(&wanted) && !self.media.debounced {
            self.media.last_wanted = Some(wanted);
            self.media.debounced = true;
            self.media.refresh_timer =
                Some(context.set_timeout(MEDIA_DEBOUNCE, Message::TimelineMediaRefresh));
        }
    }
}

fn wave_height(peak: f32, gain: f64, band: f64) -> f64 {
    (f64::from(peak) * gain).clamp(0.0, 1.0) * band
}

/// Waveforms as one path per opacity instead of one element per bar and baseline: several hundred
/// elements a row made zooming and scrolling slow. `PathIcon` paints in the theme's text colour
/// and on whole pixels.
#[derive(Default)]
struct WavePaths {
    /// Opacity, whether these are baselines, and the path data. The two stay apart so that they
    /// add up where they overlap.
    paths: Vec<(f64, bool, String)>,
}

impl WavePaths {
    fn rectangle(&mut self, opacity: f64, baseline: bool, left: f64, top: f64, width: f64, height: f64) {
        use std::fmt::Write;
        let at = self.paths.iter().position(|(o, b, _)| *o == opacity && *b == baseline);
        let at = at.unwrap_or_else(|| {
            self.paths.push((opacity, baseline, String::from("F1 ")));
            self.paths.len() - 1
        });
        // Writing to a String cannot fail.
        let _ = write!(self.paths[at].2, "M{left:.3} {top:.3}h{width:.3}v{height:.3}h-{width:.3}z");
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        span: &WaveSpan,
        peaks: &[f32],
        band_height: f64,
        center_y: f64,
        bottom_aligned: bool,
        opacity: f64,
        gain: impl Fn(f64) -> f64,
    ) {
        let bins = usize::from(span.bins).min(peaks.len());
        let span_px = span.x1 - span.x0;
        if bins == 0 || !span_px.is_finite() || span_px <= 0.0 {
            return;
        }
        let slot = span_px / bins as f64;
        let bar_width = (slot - 1.0).max(1.0).min(slot);
        // A 1 px line centred between two pixels paints each at half strength; so does this.
        self.rectangle(opacity / 2.0, true, span.x0, center_y - 1.0, span_px, 2.0);
        for (index, &peak) in peaks.iter().take(bins).enumerate() {
            let bar_left = span.x0 + index as f64 * slot;
            let bar_height = wave_height(peak, gain(bar_left + slot / 2.0), band_height);
            if !bar_height.is_finite() || bar_height <= 1.0 {
                continue;
            }
            let top = center_y - if bottom_aligned { bar_height } else { bar_height / 2.0 };
            self.rectangle(opacity, false, bar_left, top, bar_width, bar_height);
        }
    }

    fn views(self) -> Vec<View> {
        self.paths
            .into_iter()
            .map(|(opacity, _, data)| {
                Border::new()
                    .opacity(opacity)
                    .canvas_left(0.0)
                    .canvas_top(0.0)
                    .is_hit_test_visible(false)
                    .content(PathIcon::new().data(data))
                    .into()
            })
            .collect()
    }
}

fn timeline_media_worker(
    generation: u64,
    jobs: Vec<MediaRequest>,
    cancel: CancelFlag,
    completion: ComponentCompletion<Message>,
) {
    // Tiles are prepared on disk already: the worker only confirms each file is there, and the
    // UI thread decodes it when the item arrives.
    let mut tiles = Vec::with_capacity(jobs.len());
    for job in jobs {
        if cancel.is_cancelled() {
            break;
        }
        let MediaRequest::Tile { key, path } = job;
        let tile = path.is_file().then_some(path);
        tiles.push((key, tile));
    }
    let _ = completion
        .clone()
        .complete(Message::TimelineMediaItems { generation, tiles });
}

#[cfg(test)]
mod tests {
    #[test]
    fn wheel_modifiers_zoom_scroll_or_resize_rows() {
        use super::{WheelAction, wheel_action};
        for (ctrl, alt, shift) in [(true, false, false), (false, true, false), (false, false, true)] {
            assert_eq!(wheel_action(ctrl, alt, shift, false), WheelAction::Zoom);
        }
        assert_eq!(wheel_action(true, false, true, false), WheelAction::Rows);
        assert_eq!(wheel_action(false, false, false, false), WheelAction::Scroll);
        assert_eq!(wheel_action(true, false, false, true), WheelAction::Scroll);
    }

    use super::*;

    #[test]
    fn song_handles_sit_on_both_ends_of_the_kept_part() {
        let mut project = Project {
            music: Some(MusicRef {
                path: "song.mp3".into(),
                title: String::new(),
                duration: 100.0,
                offset: 10.0,
                end: Some(40.0),
                beat_markers: Vec::new(),
                source_url: None,
            }),
            ..Project::default()
        };
        let view = TimelineView {
            view_start: 0.0,
            px_per_sec: 10.0,
            width: 1000.0,
            total_duration: 60.0,
        };
        assert_eq!(song_block_seconds(&project, 60.0), 30.0);
        let edges = song_edges(&project, 60.0, &view);
        assert_eq!(edges.at(0.0), Some(false));
        assert_eq!(edges.at(300.0), Some(true));
        assert_eq!(edges.at(150.0), None, "the middle still slips");
        // A song longer than the montage is cut where the montage ends; the handle is there.
        project.music.as_mut().unwrap().end = None;
        assert_eq!(song_block_seconds(&project, 60.0), 60.0);
        assert_eq!(song_edges(&project, 60.0, &view).at(600.0), Some(true));
    }
    use borncut_core::media_prep::{GridManifest, Span};
    use borncut_core::model::GameId;
    use borncut_core::model::{
        EventKind, GameSource, History, MediaEvent, MediaFile, MusicRef, ShotKind,
    };

    fn add_source(project: &mut Project, id: &str, duration: f64) {
        project.files.push(MediaFile {
            id: id.into(),
            path: std::path::PathBuf::from(format!("C:/does/not/exist/{id}.mp4")),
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

    fn add_shot(project: &mut Project, id: &str, source: &str, start: f64, end: f64) {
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
    }

    fn add_event(project: &mut Project, id: &str, source: &str, kind: EventKind, start: f64) {
        project.events.push(MediaEvent {
            id: id.into(),
            source: source.into(),
            kind,
            start,
            end: start + 0.1,
            label: String::new(),
            score: 1.0,
        });
    }

    /// 1 s + 2 s + 1 s clips = 4 s timeline (a, b, c).
    fn sample_project() -> Project {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "a", "f1", 0.0, 1.0);
        add_shot(&mut project, "b", "f1", 2.0, 4.0);
        add_shot(&mut project, "c", "f1", 4.0, 5.0);
        project
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn fit_view_zooms_around_anchor_scrolls_and_clamps() {
        let mut timeline = TimelineState::new(1000.0);
        let fit = timeline.view_for(20.0);
        assert!(timeline.fit_mode);
        assert_eq!(fit.view_start, 0.0);
        assert!(close(fit.px_per_sec, (1000.0 - 16.0) / 20.0));
        assert!(timeline.is_at_fit(20.0));

        // Zoom in keeping the time under x = 250 fixed.
        let anchor_time = fit.time(250.0);
        assert!(timeline.zoom_by(1.5, 250.0, 20.0));
        assert!(!timeline.fit_mode);
        let zoomed = timeline.view_for(20.0);
        assert!(close(zoomed.px_per_sec, fit.px_per_sec * 1.5));
        assert!(close(zoomed.time(250.0), anchor_time));
        assert!(!timeline.is_at_fit(20.0));

        // Scrolling moves the view later and clamps at the scrollable end.
        let before = timeline.view_start;
        assert!(timeline.scroll_by_px(120.0, 20.0));
        assert!(timeline.view_start > before);
        assert!(!timeline.scroll_by_px(0.0, 20.0));
        assert!(timeline.set_scroll(1000.0, 20.0));
        let view = timeline.view_for(20.0);
        assert!(close(view.view_start, view.max_view_start()));
        assert!(view.max_view_start() > 0.0);

        // Zooming out to the minimum snaps back into fit mode.
        assert!(timeline.zoom_by(0.001, 500.0, 20.0));
        assert!(timeline.fit_mode);
        let fitted = timeline.view_for(20.0);
        assert_eq!(fitted.view_start, 0.0);
        assert!(close(fitted.px_per_sec, fit.px_per_sec));
        assert!(timeline.is_at_fit(20.0));
        // Fit mode has nothing to scroll.
        assert!(!timeline.scroll_by_px(80.0, 20.0));
        timeline.fit_all(20.0);
        assert!(timeline.fit_mode);
    }

    #[test]
    fn zoom_lock_freezes_fit_zoom_during_trim_and_refits_after() {
        let width = 960.0;
        let mut timeline = TimelineState::new(width);
        let fit_48 = timeline.sync_view(4.8);
        assert!(timeline.fit_mode);
        assert!(close(
            fit_48.px_per_sec,
            TimelineView::fit(4.8, width, FIT_PAD).px_per_sec
        ));

        // Simulate a trim starting in Fit mode: freeze at the press-time view.
        timeline.fit_mode = false;
        timeline.zoom_lock = Some(fit_48.px_per_sec);
        let locked_52 = timeline.sync_view(5.2);
        assert!(close(locked_52.px_per_sec, fit_48.px_per_sec));
        assert!(close(locked_52.view_start, fit_48.view_start));
        // Shrinking the total must not clamp the locked zoom up to the larger fit zoom.
        let locked_40 = timeline.sync_view(4.0);
        assert!(close(locked_40.px_per_sec, fit_48.px_per_sec));
        assert!(close(locked_40.view_start, fit_48.view_start));
        assert!(
            locked_40.px_per_sec < TimelineView::fit(4.0, width, FIT_PAD).px_per_sec,
            "locked zoom must not be clamped up to the shorter timeline's fit zoom"
        );

        // Release: clear the lock and return to Fit; the view follows the new total again.
        timeline.clear_zoom_lock();
        assert!(timeline.zoom_lock.is_none());
        assert!(timeline.fit_mode);
        assert_eq!(timeline.view_start, 0.0);
        let refit_52 = timeline.sync_view(5.2);
        let expected = TimelineView::fit(5.2, width, FIT_PAD);
        assert_eq!(refit_52, expected);
        assert!(close(refit_52.px_per_sec, expected.px_per_sec));
        assert!(close(refit_52.view_start, expected.view_start));

        // Clearing a zoom lock when none is active leaves a zoomed view untouched.
        assert!(timeline.zoom_by(2.0, 480.0, 5.2));
        assert!(!timeline.fit_mode);
        let zoomed = timeline.sync_view(5.2);
        timeline.clear_zoom_lock();
        assert!(!timeline.fit_mode);
        assert!(timeline.zoom_lock.is_none());
        assert_eq!(timeline.sync_view(5.2), zoomed);

        // Disabled lock / fit_all behaves as before.
        timeline.fit_all(5.2);
        assert!(timeline.fit_mode);
        assert_eq!(timeline.zoom_lock, None);
        assert_eq!(
            timeline.sync_view(5.2),
            TimelineView::fit(5.2, width, FIT_PAD)
        );

        // Invalid locked zoom values fall back to normal behavior too.
        timeline.zoom_lock = Some(f64::NAN);
        timeline.fit_mode = true;
        assert_eq!(
            timeline.sync_view(4.0),
            TimelineView::fit(4.0, width, FIT_PAD)
        );
    }

    #[test]
    fn zoom_at_keeps_the_anchor_time_where_it_was() {
        let mut timeline = TimelineState::new(1000.0);
        timeline.zoom_by(2.0, 400.0, 60.0);
        let before = timeline.view_for(60.0);
        // An overview point can stand for a time outside the visible window; it still stays put.
        let anchor_time = 45.0;
        let anchor_x = before.x(anchor_time);
        assert!(anchor_x > before.width, "test point must be off screen");
        timeline.zoom_at(1.25, anchor_time, anchor_x, 60.0);
        let after = timeline.view_for(60.0);
        assert!(close(after.time(anchor_x), anchor_time));
        assert!(after.px_per_sec > before.px_per_sec);
    }

    #[test]
    fn zoom_is_clamped_to_600_and_short_timelines_pin_to_fit() {
        let mut timeline = TimelineState::new(1000.0);
        timeline.zoom_by(1000.0, 500.0, 20.0);
        assert!(close(timeline.view_for(20.0).px_per_sec, 600.0));
        assert!(!timeline.fit_mode);
        // Further zoom in is a no-op at the maximum.
        assert!(!timeline.zoom_by(1.5, 500.0, 20.0));
        assert!(close(timeline.view_for(20.0).px_per_sec, 600.0));

        // 0.5 s in 1000 px wants 1968 px/s to fit, above the normal maximum.
        let mut short = TimelineState::new(1000.0);
        let fit = short.view_for(0.5);
        assert!(fit.px_per_sec > 600.0);
        let (min_zoom, max_zoom) = short.zoom_limits(0.5);
        assert_eq!(min_zoom, fit.px_per_sec);
        assert_eq!(max_zoom, fit.px_per_sec);
        assert!(!short.zoom_by(10.0, 500.0, 0.5));
        assert!(short.fit_mode);
        assert!(close(short.view_for(0.5).px_per_sec, fit.px_per_sec));
        assert!(!short.zoom_by(0.5, 500.0, 0.5));
        assert!(short.fit_mode);

        // Empty timeline: fit fallback zoom of 1 px/s, no zoom range and zoom is a no-op.
        let mut empty = TimelineState::new(1000.0);
        let view = empty.view_for(0.0);
        assert_eq!(view.view_start, 0.0);
        assert!(close(view.px_per_sec, 1.0));
        assert!(close(empty.zoom_limits(0.0).0, 1.0));
        assert!(!empty.zoom_by(2.0, 500.0, 0.0));
        assert!(empty.fit_mode);
        assert!(empty.view_for(0.0) == view);
    }

    #[test]
    fn reset_for_project_restores_fit_and_clears_interaction() {
        let mut timeline = TimelineState::new(1000.0);
        timeline.zoom_by(3.0, 500.0, 20.0);
        timeline.playhead = 12.0;
        timeline.hover_x = 100.0;
        timeline.hover_y = 40.0;
        timeline.focused = true;
        timeline.range = Some((6, 24));
        timeline.selected_song_marker = Some(2);
        timeline.last_song_press = Some(SongPress {
            at: Instant::now(),
            x: 40.0,
            y: song_top() + 4.0,
        });
        timeline.zoom_lock = Some(123.0);
        timeline.drag = Some(TimelineDrag::Scrub);
        timeline.cancel_state = Some(GestureCancel {
            snapshot: edit_snapshot_of(&Project::default()),
            range: Some((6, 24)),
            playhead: 3.0,
            view_start: 1.0,
            px_per_sec: 50.0,
            fit_mode: false,
            selected_song_marker: Some(0),
        });
        timeline.reset_for_project(10.0);
        assert!(timeline.fit_mode);
        assert_eq!(timeline.view_start, 0.0);
        assert_eq!(timeline.playhead, 0.0);
        assert_eq!(timeline.hover_y, -1.0);
        assert!(timeline.drag.is_none());
        assert!(timeline.range.is_none());
        assert!(!timeline.has_range());
        assert!(timeline.selected_song_marker.is_none());
        assert!(timeline.last_song_press.is_none());
        assert!(timeline.zoom_lock.is_none());
        assert!(timeline.cancel_state.is_none());
        assert!(timeline.snap);
        assert!(!timeline.focused);
        assert!(close(
            timeline.view_for(10.0).px_per_sec,
            (1000.0 - 16.0) / 10.0
        ));
        assert_eq!(timeline.playhead_clamped(10.0), 0.0);
        timeline.playhead = 50.0;
        assert_eq!(timeline.playhead_clamped(10.0), 10.0);
        timeline.playhead = -3.0;
        assert_eq!(timeline.playhead_clamped(10.0), 0.0);
    }

    #[test]
    fn ruler_steps_keep_labels_about_64px_apart() {
        assert_eq!(tick_step(100.0), 1.0);
        assert_eq!(tick_step(76.0), 1.0);
        assert_eq!(tick_step(64.0), 1.0);
        assert_eq!(tick_step(600.0), 0.2);
        assert_eq!(tick_step(49.2), 2.0);
        // At 136 px/s a 0.5 s decimal step is only 68 px (< 76 px decimal budget).
        assert_eq!(tick_step(136.0), 1.0);
        assert_eq!(tick_step(0.01), *TICK_STEPS.last().unwrap());
        for px in [
            0.01, 0.05, 0.1, 20.0, 49.2, 64.0, 76.0, 100.0, 136.0, 300.0, 600.0, 5000.0,
        ] {
            let step = tick_step(px);
            assert!(step >= 0.1);
            let budget = if step >= 1.0 {
                MIN_LABEL_SPACING_PX
            } else {
                MIN_LABEL_SPACING_DECIMAL_PX
            };
            assert!(
                step * px >= budget - 1e-9 || step == *TICK_STEPS.last().unwrap(),
                "px/s {px} -> step {step} only {} px apart (budget {budget})",
                step * px
            );
        }
        // Invalid zoom falls back to 1 px/s -> the first step at least 64 px wide.
        assert_eq!(tick_step(f64::NAN), 120.0);
    }

    #[test]
    fn tick_labels_format_adaptively_and_clamp_inside_time_area() {
        assert_eq!(format_tick_label(0.0, 1.0), "0:00");
        assert_eq!(format_tick_label(65.0, 1.0), "1:05");
        assert_eq!(format_tick_label(3600.0, 60.0), "60:00");
        assert_eq!(format_tick_label(0.1, 0.2), "0:00.1");
        assert_eq!(format_tick_label(1.0, 0.2), "0:01.0");
        assert_eq!(format_tick_label(65.5, 0.5), "1:05.5");
        assert_eq!(format_tick_label(0.05, 0.05), "0:00.05");
        assert_eq!(format_tick_label(f64::NAN, 1.0), "0:00");

        let label_w = tick_label_width("0:00");
        assert!(close(label_w, 4.0 * LABEL_CHAR_WIDTH + 2.0));
        // First tick label is inset by 2 px from the time-area left edge.
        assert!(close(
            tick_label_left(0.0, label_w, HEADER_W, 400.0),
            HEADER_W + 2.0
        ));
        assert!(close(
            tick_label_left(12.0, label_w, HEADER_W, 400.0),
            HEADER_W + 14.0
        ));
        // A negative tick position (slightly offscreen) still clamps to the left inset.
        assert!(close(
            tick_label_left(-5.0, label_w, HEADER_W, 400.0),
            HEADER_W + 2.0
        ));
        // Last label clamps so its right edge stays 2 px inside the time area.
        let near_right = tick_label_left(300.0, label_w, HEADER_W, 400.0);
        assert!(near_right + label_w <= 400.0 - 2.0 + 1e-9);
        assert!(near_right >= HEADER_W + 2.0);
        // Very narrow time area never inverts the clamp range.
        assert!(close(
            tick_label_left(5.0, label_w, HEADER_W, 74.0),
            HEADER_W + 2.0
        ));
    }

    #[test]
    fn timeline_layout_rows_and_canvas_bands_fit_card() {
        assert_eq!(
            card_h(),
            2.0 * CARD_PAD + TOOLBAR_H + CARD_ROW_GAP + canvas_h()
        );
        assert_eq!(TOOLBAR_H, 32.0);
        assert_eq!(CARD_PAD, 8.0);
        assert_eq!(CARD_ROW_GAP, 8.0);
        assert_eq!(HEADER_W, 200.0);
        assert_eq!(RULER_H, 28.0);
        assert_eq!(RANGE_LANE_TOP, 20.0);
        assert_eq!(RANGE_LANE_H, 8.0);
        assert_eq!(RANGE_LANE_TOP + RANGE_LANE_H, RULER_H);
        assert_eq!(VIDEO_TOP, RULER_H);
        assert_eq!(video_h(), 48.0);
        assert_eq!(game_h(), 24.0);
        assert_eq!(game_top(), VIDEO_TOP + video_h() + 4.0);
        assert_eq!(song_top(), game_top() + game_h() + 4.0);
        assert_eq!(song_h(), 32.0);
        assert_eq!(canvas_h(), song_top() + song_h() + 4.0);
        assert_eq!(canvas_h(), 144.0);
        assert_eq!(card_h(), 200.0);
        assert_eq!(timeline_canvas_width(1180.0), 1124.0);
        assert_eq!(timeline_view_width(1180.0), 924.0);
        assert_eq!(timeline_canvas_width(920.0), 864.0);
        assert_eq!(timeline_view_width(920.0), 664.0);
        // Range lane sits strictly below the ruler label/tick area.
        assert!(!in_range_lane(0.0));
        assert!(!in_range_lane(RANGE_LANE_TOP - 0.5));
        assert!(in_range_lane(RANGE_LANE_TOP));
        assert!(in_range_lane(RULER_H - 0.5));
        assert!(!in_range_lane(RULER_H));
        assert!(!in_range_lane(f64::NAN));

        // Core hit testing uses the same band geometry and time-area coordinates.
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let view = TimelineView::fit(4.0, 1000.0, 8.0);
        assert_eq!(
            timeline_edit::hit_test(&layout, &view, &geometry(None), 400.0, VIDEO_TOP + 10.0),
            TimelineHit::Clip { clip_index: 1 }
        );
        assert_eq!(
            timeline_edit::hit_test(&layout, &view, &geometry(None), 400.0, RULER_H - 1.0),
            TimelineHit::Ruler
        );
        assert_eq!(
            timeline_edit::hit_test(&layout, &view, &geometry(None), 400.0, song_top() + 4.0),
            TimelineHit::Song
        );
        assert_eq!(
            timeline_edit::hit_test(&layout, &view, &geometry(None), 400.0, song_top() + song_h()),
            TimelineHit::Empty
        );
    }

    #[test]
    fn song_title_has_the_offset_only_while_it_moves() {
        let mut project = Project::default();
        assert!(song_title(&project, 200.0, false).is_none());
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/Stripped [id].mp3"),
            title: "Title".into(),
            duration: 30.0,
            offset: 3.5,
            source_url: None,
            end: None,
            beat_markers: Vec::new(),
        });
        assert_eq!(song_title(&project, 200.0, false).unwrap(), "Title");
        assert_eq!(song_title(&project, 200.0, true).unwrap(), "0:03.50 | Title");
        project.music.as_mut().expect("music").title = "  ".into();
        assert_eq!(song_title(&project, 200.0, false).unwrap(), "Stripped [id]");
        assert!(song_title(&project, 2.0, false).is_none());
    }

    #[test]
    fn following_stops_for_scrolls_and_edits_until_play_or_seek() {
        assert!(!follows_after(UserAct::Scroll));
        assert!(!follows_after(UserAct::Edit));
        assert!(follows_after(UserAct::Play));
        assert!(follows_after(UserAct::Seek));
    }

    #[test]
    fn visible_px_span_clips_and_keeps_tiny_clips_visible() {
        assert_eq!(visible_px_span(-10.0, 500.0, 1000.0), Some((0.0, 500.0)));
        assert_eq!(
            visible_px_span(200.0, 1200.0, 1000.0),
            Some((200.0, 1000.0))
        );
        assert_eq!(visible_px_span(-10.0, -1.0, 1000.0), None);
        assert_eq!(visible_px_span(1000.0, 1200.0, 1000.0), None);
        assert_eq!(visible_px_span(10.0, 10.0, 1000.0), None);
        assert_eq!(visible_px_span(0.0, 10.0, 0.0), None);
        // Sub-pixel clip at the left edge grows to 1 px to the right.
        assert_eq!(visible_px_span(-5.0, 0.2, 1000.0), Some((0.0, 1.0)));
        // Sub-pixel clip at the right edge shifts left to stay visible.
        let (left, right) = visible_px_span(999.8, 1200.0, 1000.0).expect("visible");
        assert!(close(left, 999.0) && close(right, 1000.0));
    }

    #[test]
    fn reorder_targets_use_centers_of_remaining_clips() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        // Drag b (1..3 s): remaining clips packed are a (0..1, center 0.5) and c (1..2, center 1.5).
        assert_eq!(reorder_target(&layout, "b", 0.0), 0);
        assert_eq!(reorder_target(&layout, "b", 0.49), 0);
        assert_eq!(reorder_target(&layout, "b", 0.6), 1);
        assert_eq!(reorder_target(&layout, "b", 1.4), 1);
        assert_eq!(reorder_target(&layout, "b", 1.6), 2);
        assert_eq!(reorder_target(&layout, "b", 100.0), 2);

        // Markers: before a -> 0, between a and c -> 1 s, after c -> 2 s.
        assert!(close(reorder_marker_time(&layout, "b", 0), 0.0));
        assert!(close(reorder_marker_time(&layout, "b", 1), 1.0));
        assert!(close(reorder_marker_time(&layout, "b", 2), 2.0));

        // Dropping b at target 2 moves it after c; target 0 moves it before a.
        let mut moved = project.clone();
        assert!(timeline_edit::reorder_included_shot(&mut moved, "b", 2));
        let ids: Vec<&str> = moved.shots.iter().map(|shot| shot.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c", "b"]);
        let mut moved = project.clone();
        assert!(timeline_edit::reorder_included_shot(&mut moved, "b", 0));
        let ids: Vec<&str> = moved.shots.iter().map(|shot| shot.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "a", "c"]);

        // A single-clip layout has only target 0.
        let single = TimelineLayout::default();
        assert_eq!(reorder_target(&single, "a", 5.0), 0);
        assert!(close(reorder_marker_time(&single, "a", 0), 0.0));
    }

    #[test]
    fn block_reorder_targets_ignore_the_whole_group_and_level_delta_clamps() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        // Group a (1 s) + c (1 s): the remaining clip b repacks to 0..2 s (center 1.0).
        let group = vec!["a".to_string(), "c".to_string()];
        assert_eq!(reorder_block_target(&layout, &group, 0.9), 0);
        assert_eq!(reorder_block_target(&layout, &group, 1.1), 1);
        assert!(close(reorder_block_marker_time(&layout, &group, 0), 0.0));
        assert!(close(reorder_block_marker_time(&layout, &group, 1), 2.0));
        // Every clip selected: nothing remains, target stays 0.
        let all: Vec<String> = layout.clips.iter().map(|clip| clip.shot_id.clone()).collect();
        assert_eq!(reorder_block_target(&layout, &all, 100.0), 0);
        assert!(close(reorder_block_marker_time(&layout, &all, 0), 0.0));
        // Sound level delta: same amount, every shot clamped to 0..=200.
        assert_eq!(level_after_delta(100, -30), 70);
        assert_eq!(level_after_delta(100, 150), 200);
        assert_eq!(level_after_delta(10, -50), 0);
        assert_eq!(level_after_delta(190, 25), 200);
    }

    #[test]
    fn timeline_menu_disables_single_clip_items_with_a_multi_selection() {
        let full = TimelineMenuState {
            duplicate: true,
            start_here: true,
            end_here: true,
            reset_range: true,
            split: true,
            remove: true,
            clear_range: true,
            starred: Some(false),
            add_beat_marker: true,
            remove_beat_marker: true,
        };
        let state = timeline_menu_state_for_selection(full.clone(), true);
        assert!(state.duplicate && state.remove, "batch actions stay enabled");
        assert!(
            !state.start_here && !state.end_here && !state.reset_range && !state.split,
            "single-clip items are disabled with several selected"
        );
        // With one selected the same state keeps the single-clip items.
        let single = timeline_menu_state_for_selection(full, false);
        assert!(
            single.start_here && single.end_here && single.reset_range && single.split,
            "single selection keeps single-clip items"
        );
        let labels: Vec<String> = timeline_menu_items(single, "canvas:", false)
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Item { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect();
        for expected in [
            "Duplicate clip    Ctrl+Shift+/",
            "Star",
            "Remove from timeline    Delete",
        ] {
            assert!(labels.iter().any(|label| label == expected), "{expected}");
        }
    }

    #[test]
    fn split_target_requires_six_frames_and_minimum_source_on_both_halves() {
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "a", "f1", 2.0, 5.0); // 3 s = 180 frames
        let layout = TimelineLayout::from_project(&project);
        assert!(split_target(&project, &layout, 0.0).is_none());
        assert!(split_target(&project, &layout, 0.05).is_none()); // frame 3
        assert_eq!(split_target(&project, &layout, 0.1), Some((0, 6)));
        assert_eq!(split_target(&project, &layout, 1.5), Some((0, 90)));
        assert_eq!(split_target(&project, &layout, 2.9), Some((0, 174)));
        assert!(split_target(&project, &layout, 2.95).is_none()); // frame 177: 3 frames left
        assert!(split_target(&project, &layout, 3.0).is_none()); // exact total is outside
        assert!(split_target(&project, &layout, -1.0).is_none());

        // Unaligned source start (2.004 s -> source frame 120): frame 6 lands at 2.1 s, which
        // leaves only 0.096 s of source on the left and must be refused like the core split.
        let mut project = Project::default();
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "u", "f1", 2.004, 5.0);
        let layout = TimelineLayout::from_project(&project);
        assert!(split_target(&project, &layout, 0.1).is_none());
        assert_eq!(split_target(&project, &layout, 0.2), Some((0, 12)));
        // The guard agrees with the core split: refused frames stay refused, the next one splits.
        let mut trial = project.clone();
        assert!(timeline_edit::split_shot(&mut trial, "u", 6).is_none());
        assert!(timeline_edit::split_shot(&mut trial, "u", 7).is_some());
    }

    #[test]
    fn cut_navigation_skips_cuts_within_half_a_frame() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let boundaries = cut_boundaries(&layout);
        assert_eq!(boundaries, vec![0.0, 1.0, 3.0, 4.0]);

        assert_eq!(previous_cut(&boundaries, 4.0), Some(3.0));
        assert_eq!(previous_cut(&boundaries, 3.0), Some(1.0));
        assert_eq!(previous_cut(&boundaries, 1.0), Some(0.0));
        assert_eq!(previous_cut(&boundaries, 0.0), None);
        assert_eq!(previous_cut(&boundaries, 0.005), None);
        assert_eq!(next_cut(&boundaries, 0.0), Some(1.0));
        assert_eq!(next_cut(&boundaries, 1.0), Some(3.0));
        assert_eq!(next_cut(&boundaries, 4.0), None);
        assert_eq!(next_cut(&boundaries, 3.995), None);
        // Within half a frame of a cut the search skips past it in both directions.
        assert_eq!(next_cut(&boundaries, 0.995), Some(3.0));
        assert_eq!(previous_cut(&boundaries, 1.005), Some(0.0));
        assert_eq!(next_cut(&[], 0.0), None);
        assert_eq!(previous_cut(&[], 0.0), None);
    }

    #[test]
    fn cursor_reflects_drag_and_hover_regions() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let view = TimelineView::fit(4.0, 1000.0, 8.0); // 246 px/s: a 0..246, b 246..738, c 738..984
        let mut timeline = TimelineState::new(1000.0);
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Arrow
        );
        // The fixed header column never hit-tests as timeline.
        timeline.hover_x = -1.0;
        timeline.hover_y = VIDEO_TOP + 10.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Arrow
        );
        // Hovering a clip body keeps the arrow.
        timeline.hover_x = 400.0;
        timeline.hover_y = VIDEO_TOP + 10.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Arrow
        );
        // Near a clip edge shows the resize cursor.
        timeline.hover_x = view.x(1.0) - 2.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::SizeWestEast
        );
        // Ruler and range lane: hand over the ruler, crosshair over the range lane.
        timeline.hover_x = 400.0;
        timeline.hover_y = 4.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Hand
        );
        timeline.hover_y = RANGE_LANE_TOP + 2.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Cross
        );
        // Song band is a hand only when a song exists.
        timeline.hover_y = song_top() + 4.0;
        assert_eq!(
            timeline.cursor_shape(&layout, &view, true),
            InputSystemCursorShape::Hand
        );
        assert_eq!(
            timeline.cursor_shape(&layout, &view, false),
            InputSystemCursorShape::Arrow
        );
        let scrolled = TimelineView::new(0.0, 600.0, 1000.0, 4.0);
        // Drag cursors win over hover.
        timeline.drag = Some(TimelineDrag::ClipPress {
            shot_id: "a".into(),
            press_x: 10.0,
            before: edit_snapshot_of(&project),
            group: vec!["a".into()],
            pending_select: None,
            collapse_on_release: false,
        });
        assert_eq!(
            timeline.cursor_shape(&layout, &scrolled, true),
            InputSystemCursorShape::Hand
        );
        timeline.drag = Some(TimelineDrag::Trim(TrimDrag {
            shot_id: "a".into(),
            kind: EditKind::End,
            press_x: 10.0,
            last_x: 10.0,
            travel: 0.0,
            active: false,
            applied: 0,
            at_limit: false,
            under: None,
            originals: Vec::new(),
            boundary: 1.0,
            snap_targets: Vec::new(),
            scrolled_at: None,
            before: edit_snapshot_of(&project),
            changed: false,
            refit_on_release: false,
            pending_select: None,
            pending_shot: None,
        }));
        assert_eq!(
            timeline.cursor_shape(&layout, &scrolled, true),
            InputSystemCursorShape::SizeWestEast
        );
        timeline.drag = Some(TimelineDrag::Range {
            anchor_frame: 0,
            press_x: 10.0,
            moved: false,
        });
        assert_eq!(
            timeline.cursor_shape(&layout, &scrolled, true),
            InputSystemCursorShape::Cross
        );
    }

    #[test]
    fn edit_snapshot_equality_and_restore_cover_all_editable_fields() {
        let mut project = sample_project();
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 60.0,
            offset: 1.25,
            source_url: None,
            end: None,
            beat_markers: vec![0.5, 1.75],
        });
        project.export.game_level = 80;
        project.export.music_level = 65;
        project.export.game_muted = true;
        let snapshot = edit_snapshot_of(&project);
        assert!(snapshot == snapshot.clone());

        // Removing a clip changes the snapshot, and restoring it brings the clip back.
        let mut without_clip = project.clone();
        let clip_id = without_clip.files[0].id.clone();
        assert!(without_clip.remove_file(&clip_id));
        assert!(edit_snapshot_of(&without_clip) != snapshot);
        let mut restored = without_clip.clone();
        apply_snapshot(&mut restored, &snapshot);
        assert_eq!(restored.files, project.files);
        assert_eq!(restored.shots, project.shots);

        let mut changed = snapshot.clone();
        changed.music.as_mut().expect("music").offset = 4.5;
        assert!(changed != snapshot);
        let mut markers = snapshot.clone();
        markers
            .music
            .as_mut()
            .expect("music")
            .beat_markers
            .push(3.0);
        assert!(markers != snapshot);
        let mut shots_changed = snapshot.clone();
        shots_changed.shots[0].start = 0.25;
        assert!(shots_changed != snapshot);
        for mutate in [
            (|p: &mut Project| p.export.game_level = 40) as fn(&mut Project),
            |p: &mut Project| p.export.music_level = 40,
            |p: &mut Project| p.export.game_muted = false,
            |p: &mut Project| p.export.music_muted = true,
            |p: &mut Project| p.music = None,
        ] {
            let mut changed_project = project.clone();
            mutate(&mut changed_project);
            assert!(edit_snapshot_of(&changed_project) != snapshot);
        }

        // Applying the snapshot restores every field.
        let mut edited = project.clone();
        edited.shots.clear();
        edited.music = None;
        edited.export.game_level = 10;
        edited.export.music_level = 20;
        edited.export.game_muted = false;
        edited.export.music_muted = true;
        apply_snapshot(&mut edited, &snapshot);
        assert_eq!(edited.shots.len(), project.shots.len());
        assert_eq!(edited.music, project.music);
        assert_eq!(edited.export.game_level, 80);
        assert_eq!(edited.export.music_level, 65);
        assert!(edited.export.game_muted);
        assert!(!edited.export.music_muted);
    }

    #[test]
    fn range_lane_maps_frames_and_enables_remove_range() {
        assert_eq!(selected_range_frames(None), None);
        assert_eq!(selected_range_frames(Some((12, 12))), None);
        assert_eq!(selected_range_frames(Some((12, 4))), Some((4, 12)));
        assert_eq!(selected_range_frames(Some((0, 1))), Some((0, 1)));
        assert_eq!(selected_range_frames(Some((-1, 4))), None);

        assert_eq!(range_from_frames(10, 10), None);
        assert_eq!(range_from_frames(10, 24), Some((10, 24)));
        assert_eq!(range_from_frames(24, 10), Some((10, 24)));
        assert_eq!(range_from_frames(0, 0), None);
        assert_eq!(range_from_frames(-2, 8), None);

        assert_eq!(range_times(None), None);
        let (t0, t1) = range_times(Some((60, 120))).expect("one second");
        assert!(close(t0, 1.0) && close(t1, 2.0));
        let (t0, t1) = range_times(Some((120, 60))).expect("reversed");
        assert!(close(t0, 1.0) && close(t1, 2.0));

        assert_eq!(time_to_frame_clamped(f64::NAN, 240), 0);
        assert_eq!(time_to_frame_clamped(-1.0, 240), 0);
        assert_eq!(time_to_frame_clamped(1.0, 240), 60);
        assert_eq!(time_to_frame_clamped(99.0, 240), 240);
        assert_eq!(time_to_frame_clamped(1.0, -5), 0);

        // Remove range enablement follows a non-empty normalized frame range.
        let mut timeline = TimelineState::new(800.0);
        assert!(!timeline.has_range());
        timeline.range = Some((8, 8));
        assert!(!timeline.has_range());
        timeline.range = Some((24, 12));
        assert!(timeline.has_range());
        timeline.range = Some((12, 13));
        assert!(timeline.has_range());
        timeline.clear_range();
        assert!(!timeline.has_range());
    }

    #[test]
    fn snap_targets_pick_nearest_edit_within_tolerance() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let px_per_sec = TimelineView::fit(4.0, 1000.0, 8.0).px_per_sec;

        // Within 8 px of a cut or the playhead snaps; outside stays put.
        assert_eq!(
            snap_to_targets(1.02, &[0.0, 1.0, 3.0], px_per_sec, 8.0),
            Some(1.0)
        );
        assert_eq!(
            snap_to_targets(1.05, &[0.0, 1.0, 3.0], px_per_sec, 8.0),
            None
        );
        // Nearest target wins; a tie picks the earlier (smaller) target.
        assert_eq!(
            snap_to_targets(1.025, &[1.0, 1.02], px_per_sec, 8.0),
            Some(1.02)
        );
        assert_eq!(
            snap_to_targets(1.25, &[1.5, 1.0], px_per_sec, 1000.0),
            Some(1.0)
        );
        assert_eq!(
            snap_to_targets(1.25, &[1.0, 1.5], px_per_sec, 1000.0),
            Some(1.0)
        );
        // Invalid inputs never snap.
        assert_eq!(snap_to_targets(f64::NAN, &[1.0], px_per_sec, 8.0), None);
        assert_eq!(snap_to_targets(1.0, &[1.0], 0.0, 8.0), None);
        assert_eq!(snap_to_targets(1.0, &[1.0], px_per_sec, 0.0), None);
        assert_eq!(snap_to_targets(1.0, &[f64::NAN], px_per_sec, 8.0), None);

        // Snap on: cuts (0, 1, 3, 4) and the playhead are targets.
        assert!(close(
            snap_time_to_edits(1.02, &layout, 2.5, px_per_sec, true),
            1.0
        ));
        assert!(close(
            snap_time_to_edits(2.51, &layout, 2.5, px_per_sec, true),
            2.5
        ));
        assert!(close(
            snap_time_to_edits(3.03, &layout, 2.5, px_per_sec, true),
            3.0
        ));
        assert!(close(
            snap_time_to_edits(1.05, &layout, 2.5, px_per_sec, true),
            1.05
        ));
        // Snap off leaves the time untouched.
        assert!(close(
            snap_time_to_edits(1.02, &layout, 2.5, px_per_sec, false),
            1.02
        ));
        assert!(close(
            snap_time_to_edits(1.02, &layout, 2.5, px_per_sec, true),
            1.0
        ));
    }

    #[test]
    fn trim_drag_travel_is_fine_with_shift() {
        // At Fit (6 px/s) a pixel is ten frames; with Shift a frame takes four pixels.
        assert!(close(drag_travel(0.0, 3.0, 6.0, false), 30.0));
        assert!(close(drag_travel(30.0, 8.0, 6.0, true), 32.0));
        assert!(close(drag_travel(32.0, -3.0, 6.0, false), 2.0));
        // Zoomed in far enough, Shift does not speed the drag up.
        assert!(close(drag_travel(0.0, 4.0, 600.0, true), 0.4));
    }

    #[test]
    fn trim_snap_moves_the_boundary_to_a_target() {
        // An end at 3 s: 29 frames right would put it at 3.48, within 8 px of 3.5.
        assert_eq!(
            snap_edit_frames(EditKind::End, 3.0, 29, &[3.5], 246.0),
            30
        );
        assert_eq!(snap_edit_frames(EditKind::Roll, 3.0, 29, &[3.5], 246.0), 30);
        // Removing from a start moves the clip's end left.
        assert_eq!(
            snap_edit_frames(EditKind::Start, 3.0, 29, &[2.5], 246.0),
            30
        );
        assert_eq!(snap_edit_frames(EditKind::End, 3.0, 12, &[3.5], 246.0), 12);
        assert_eq!(snap_edit_frames(EditKind::End, 3.0, 12, &[], 246.0), 12);
    }
    #[test]
    fn coalesce_merges_same_control_only_inside_window() {
        let base = Instant::now();
        let window = LEVEL_COALESCE_WINDOW;
        assert!(coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "game_level",
            base + Duration::from_millis(100),
            window
        ));
        // Another control never coalesces into this entry.
        assert!(!coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "music_level",
            base + Duration::from_millis(100),
            window
        ));
        // Strictly inside 600 ms; the boundary and anything later starts a new entry.
        assert!(coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "game_level",
            base + Duration::from_millis(599),
            window
        ));
        assert!(!coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "game_level",
            base + Duration::from_millis(600),
            window
        ));
        assert!(!coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "game_level",
            base + Duration::from_millis(900),
            window
        ));
        // Missing state or a clock that moved backwards starts a new entry.
        assert!(!coalesce_should_merge(
            None,
            Some(base),
            "game_level",
            base,
            window
        ));
        assert!(!coalesce_should_merge(
            Some("game_level"),
            None,
            "game_level",
            base,
            window
        ));
        assert!(!coalesce_should_merge(
            Some("game_level"),
            Some(base),
            "game_level",
            base - Duration::from_millis(1),
            window
        ));
    }

    #[test]
    fn trim_here_menu_state_and_remove_range_state() {
        let project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let empty = timeline_menu_state(&project, &layout, None, 0, 0, None);
        assert!(!empty.duplicate);
        assert!(!empty.start_here && !empty.end_here);
        assert!(!empty.reset_range && !empty.split && !empty.remove && !empty.clear_range);

        // Clip b spans timeline frames 60..180; frame 90 is strictly inside it.
        let state = timeline_menu_state(&project, &layout, Some("b"), 90, 90, None);
        assert!(state.duplicate && state.remove);
        assert!(state.start_here && state.end_here);
        assert!(state.split);
        assert!(!state.reset_range);
        assert!(!state.clear_range);

        // Too close to the clip start/end (less than 6 frames on one side): trim and split off.
        let near_start = timeline_menu_state(&project, &layout, Some("b"), 63, 63, None);
        assert!(!near_start.start_here && !near_start.end_here && !near_start.split);
        let near_end = timeline_menu_state(&project, &layout, Some("b"), 177, 177, None);
        assert!(!near_end.start_here && !near_end.end_here && !near_end.split);
        assert!(near_end.duplicate && near_end.remove);

        // Exact boundaries are outside the clip.
        assert!(!trim_edge_at_frame_valid(&project, &layout, "b", 60));
        assert!(!trim_edge_at_frame_valid(&project, &layout, "b", 180));
        assert!(!trim_edge_at_frame_valid(&project, &layout, "b", 59));
        assert!(trim_edge_at_frame_valid(&project, &layout, "b", 66));
        assert!(trim_edge_at_frame_valid(&project, &layout, "b", 174));
        assert!(!trim_edge_at_frame_valid(&project, &layout, "b", 175));
        assert!(!trim_edge_at_frame_valid(&project, &layout, "missing", 90));

        // Range selection toggles "Clear range" only for a non-empty range.
        let with_range = timeline_menu_state(&project, &layout, Some("b"), 90, 90, Some((80, 90)));
        assert!(with_range.clear_range);
        let empty_range = timeline_menu_state(&project, &layout, Some("b"), 90, 90, Some((90, 90)));
        assert!(!empty_range.clear_range);

        // A trimmed shot whose detected range differs offers Reset to detected range.
        let mut trimmed = project.clone();
        trimmed.shots[1].start = 2.2;
        let trimmed_layout = TimelineLayout::from_project(&trimmed);
        let reset = timeline_menu_state(&trimmed, &trimmed_layout, Some("b"), 95, 95, None);
        assert!(reset.reset_range);

        // Excluded or unknown target clips cannot be duplicated/removed/trimmed.
        let mut excluded = project.clone();
        excluded.shots[1].enabled = false;
        let excluded_layout = TimelineLayout::from_project(&excluded);
        let state = timeline_menu_state(&excluded, &excluded_layout, Some("b"), 0, 0, None);
        assert!(
            !state.duplicate
                && !state.remove
                && !state.start_here
                && !state.end_here
                && !state.split
        );

        // Source guard from the frame grid: shot start 2.004 s maps source frame 120, so
        // frame 6 lands at source 2.100 s, leaving only 0.096 s on the left side.
        let mut unaligned = Project::default();
        add_source(&mut unaligned, "f1", 20.0);
        add_shot(&mut unaligned, "u", "f1", 2.004, 2.504);
        let unaligned_layout = TimelineLayout::from_project(&unaligned);
        assert!(!trim_edge_at_frame_valid(
            &unaligned,
            &unaligned_layout,
            "u",
            6
        ));
        assert!(trim_edge_at_frame_valid(
            &unaligned,
            &unaligned_layout,
            "u",
            12
        ));
    }

    #[test]
    fn song_history_changes_the_preview_plan_without_changing_levels() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../test-output/song-preview")
            .join(format!("gui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let song = |title: &str| {
            let path = dir.join(format!("{title}.wav"));
            // Plan construction only checks that the path exists; engine tests decode real tones.
            std::fs::write(&path, []).unwrap();
            MusicRef {
                path,
                title: title.into(),
                duration: 3.0,
                offset: 0.0,
                source_url: None,
                end: None,
                beat_markers: Vec::new(),
            }
        };
        let first = song("first");
        let replacement = song("replacement");
        let mut project = sample_project();
        project.export.game_muted = true;
        project.export.music_level = 80;
        let mut history = History::new(8);
        let plan = borncut_playback::Plan::from_project;
        let initial = plan(&project);
        assert!(!initial.clips.is_empty());
        assert!(initial.song.is_none());

        history.record(edit_snapshot_of(&project));
        project.music = Some(first.clone());
        let added = plan(&project);
        assert_eq!(added.song.as_ref().unwrap().path, first.path);
        assert_ne!(added, initial);

        history.record(edit_snapshot_of(&project));
        project.music = Some(replacement.clone());
        let replaced = plan(&project);
        assert_eq!(replaced.song.as_ref().unwrap().path, replacement.path);
        assert_ne!(replaced, added);

        history.record(edit_snapshot_of(&project));
        project.music = None;
        assert_eq!(plan(&project), initial);
        let restored = history.undo(edit_snapshot_of(&project)).unwrap();
        apply_snapshot(&mut project, &restored);
        assert_eq!(plan(&project), replaced);
        let redone = history.redo(edit_snapshot_of(&project)).unwrap();
        apply_snapshot(&mut project, &redone);
        assert_eq!(plan(&project), initial);

        apply_snapshot(&mut project, &restored);
        project.export.music_muted = true;
        assert_eq!(plan(&project).levels.music, 0.0);
        assert_eq!(project.export.music_level, 80);
        project.export.music_muted = false;
        assert_eq!(plan(&project), replaced);
        assert_eq!(replaced.levels.music, 0.8);
        assert_eq!(replaced.levels.game, 0.0);
    }

    #[test]
    fn history_undo_restores_song_range_and_level_edits() {
        // Song add -> undo removes the song, redo restores its offset and beat markers.
        let mut project = sample_project();
        project.export.game_level = 70;
        project.export.music_level = 60;
        let before_add = edit_snapshot_of(&project);
        let mut history = History::new(8);
        history.record(before_add.clone());
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 30.0,
            offset: 2.5,
            source_url: None,
            end: None,
            beat_markers: vec![0.5, 1.5],
        });
        project.export.game_level = 35;
        project.export.music_level = 45;
        project.export.music_muted = true;
        let after_add = edit_snapshot_of(&project);
        let restored = history.undo(after_add.clone()).expect("undo song add");
        apply_snapshot(&mut project, &restored);
        assert!(project.music.is_none());
        assert_eq!(project.export.game_level, 70);
        assert_eq!(project.export.music_level, 60);
        assert!(!project.export.music_muted);
        assert!(edit_snapshot_of(&project) == before_add);
        let redone = history
            .redo(edit_snapshot_of(&project))
            .expect("redo song add");
        apply_snapshot(&mut project, &redone);
        assert!(edit_snapshot_of(&project) == after_add);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![0.5, 1.5]
        );

        // Removing a timeline range is one undo entry that restores every shot edit.
        let mut edited = sample_project();
        let before_range = edit_snapshot_of(&edited);
        assert!(timeline_edit::remove_timeline_range(&mut edited, 30, 90));
        assert!(TimelineLayout::from_project(&edited).duration() < 4.0);
        let after_range = edit_snapshot_of(&edited);
        assert!(after_range != before_range);
        let mut range_history = History::new(8);
        range_history.record(before_range.clone());
        let restored = range_history.undo(after_range).expect("undo range");
        apply_snapshot(&mut edited, &restored);
        assert!(edit_snapshot_of(&edited) == before_range);
        assert_eq!(TimelineLayout::from_project(&edited).duration(), 4.0);
    }

    #[test]
    fn knock_markers_follow_layout_and_ignore_outside_or_excluded() {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_source(&mut project, "f2", 20.0);
        add_shot(&mut project, "s1", "f1", 2.0, 5.0); // timeline 0..3
        add_shot(&mut project, "s2", "f2", 1.0, 2.0); // timeline 3..4
        add_shot(&mut project, "s3", "f1", 6.0, 7.0); // excluded below
        project.shots[2].enabled = false;

        // Multiple knocks in one clip, exact clip-boundary events, near-duplicate, events
        // outside the displayed source range, wrong kind/source and an excluded shot.
        add_event(&mut project, "e0", "f1", EventKind::KnockedDown, 2.0);
        add_event(&mut project, "e1", "f1", EventKind::KnockedDown, 2.5);
        add_event(&mut project, "e2", "f1", EventKind::KnockedDown, 3.25);
        add_event(
            &mut project,
            "e2dup",
            "f1",
            EventKind::KnockedDown,
            3.25 + 1e-9,
        );
        add_event(&mut project, "e3", "f1", EventKind::KnockedDown, 5.0);
        add_event(&mut project, "e_before", "f1", EventKind::KnockedDown, 1.99);
        add_event(&mut project, "e_after", "f1", EventKind::KnockedDown, 5.01);
        add_event(&mut project, "e_kind", "f1", EventKind::Eliminated, 3.5);
        add_event(&mut project, "e_off", "f1", EventKind::KnockedDown, 6.5);
        add_event(&mut project, "e_s2", "f2", EventKind::KnockedDown, 1.5);
        add_event(&mut project, "e_src", "f2", EventKind::KnockedDown, 3.0);

        let markers = knock_markers(&project);
        let got: Vec<(&str, f64, f64)> = markers
            .iter()
            .map(|marker| {
                (
                    marker.shot_id.as_str(),
                    marker.montage_time,
                    marker.source_time,
                )
            })
            .collect();
        assert_eq!(got.len(), 5, "markers were {got:?}");
        let expected = [
            ("s1", 0.0, 2.0),
            ("s1", 0.5, 2.5),
            ("s1", 1.25, 3.25),
            ("s1", 3.0, 5.0),
            ("s2", 3.5, 1.5),
        ];
        for (actual, (shot_id, montage, source)) in got.iter().zip(expected) {
            assert_eq!(actual.0, shot_id);
            assert!(close(actual.1, montage), "{actual:?} vs {montage}");
            assert!(close(actual.2, source), "{actual:?} vs {source}");
        }

        // Excluding a shot (or removing its source) drops its markers.
        let mut excluded = project.clone();
        excluded.shots[1].enabled = false;
        let excluded_ids: Vec<String> = knock_markers(&excluded)
            .iter()
            .map(|marker| marker.shot_id.clone())
            .collect();
        assert_eq!(excluded_ids, vec!["s1", "s1", "s1", "s1"]);
        let mut no_source = project.clone();
        no_source.files.retain(|file| file.id != "f2");
        assert_eq!(knock_markers(&no_source).len(), 4);

        // Reordering moves the markers with the clips (s2 moves before s1: +1 s shift for s1).
        let mut reordered = project.clone();
        assert!(timeline_edit::reorder_included_shot(
            &mut reordered,
            "s2",
            0
        ));
        let reordered_markers = knock_markers(&reordered);
        let positions: Vec<(&str, f64)> = reordered_markers
            .iter()
            .map(|marker| (marker.shot_id.as_str(), marker.montage_time))
            .collect();
        assert_eq!(positions.len(), 5);
        assert_eq!(positions[0].0, "s2");
        assert!(close(positions[0].1, 0.5));
        for (actual, expected) in positions[1..].iter().zip([1.0, 1.5, 2.25, 4.0]) {
            assert_eq!(actual.0, "s1");
            assert!(close(actual.1, expected), "{actual:?} vs {expected}");
        }

        // Trimming s1 to source 3.0..5.0 drops earlier events and re-anchors the rest.
        let mut trimmed = project.clone();
        assert!(timeline_edit::trim_shot(
            &mut trimmed,
            "s1",
            TrimEdge::Start,
            3.0
        ));
        let trimmed_markers = knock_markers(&trimmed);
        let positions: Vec<(&str, f64)> = trimmed_markers
            .iter()
            .map(|marker| (marker.shot_id.as_str(), marker.montage_time))
            .collect();
        assert_eq!(positions.len(), 3, "trimmed markers were {positions:?}");
        assert_eq!(positions[0].0, "s1");
        assert!(close(positions[0].1, 0.25)); // source 3.25 - 3.0
        assert_eq!(positions[1].0, "s1");
        assert!(close(positions[1].1, 2.0)); // source 5.0 at the new clip end
        assert_eq!(positions[2].0, "s2");
        assert!(close(positions[2].1, 2.5)); // s2 starts at timeline 2 now
    }

    #[test]
    fn knock_tick_visible_insets_from_clip_edges() {
        // Interior values are visible; values at/inside either inset boundary are hidden.
        assert!(knock_tick_visible(50.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(knock_tick_visible(16.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(knock_tick_visible(94.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(!knock_tick_visible(
            15.999,
            10.0,
            100.0,
            KNOCK_EDGE_INSET_PX
        ));
        assert!(!knock_tick_visible(
            94.001,
            10.0,
            100.0,
            KNOCK_EDGE_INSET_PX
        ));
        assert!(!knock_tick_visible(10.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(!knock_tick_visible(100.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(!knock_tick_visible(5.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        assert!(!knock_tick_visible(105.0, 10.0, 100.0, KNOCK_EDGE_INSET_PX));
        // A clip narrower than 2 * inset shows no tick, even around its midpoint.
        assert!(!knock_tick_visible(25.0, 20.0, 30.0, KNOCK_EDGE_INSET_PX));
        assert!(!knock_tick_visible(26.0, 20.0, 30.0, KNOCK_EDGE_INSET_PX));
        // Inset 0 allows the exact boundaries.
        assert!(knock_tick_visible(10.0, 10.0, 100.0, 0.0));
        assert!(knock_tick_visible(100.0, 10.0, 100.0, 0.0));
        assert!(!knock_tick_visible(9.999, 10.0, 100.0, 0.0));
        assert!(!knock_tick_visible(100.001, 10.0, 100.0, 0.0));
        // Invalid inputs never show a tick.
        assert!(!knock_tick_visible(f64::NAN, 10.0, 100.0, 6.0));
        assert!(!knock_tick_visible(50.0, f64::NAN, 100.0, 6.0));
        assert!(!knock_tick_visible(50.0, 10.0, f64::INFINITY, 6.0));
        assert!(!knock_tick_visible(50.0, 10.0, 100.0, -1.0));
        assert!(!knock_tick_visible(50.0, 10.0, 100.0, f64::NAN));
        assert!(!knock_tick_visible(50.0, 100.0, 10.0, 6.0));
    }

    #[test]
    fn knock_ticks_hide_near_cut_at_fit_and_show_when_zoomed_or_interior() {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        add_source(&mut project, "f1", 20.0);
        add_shot(&mut project, "s1", "f1", 0.0, 1.0); // timeline 0..1: one knock 0.05 s before cut
        add_shot(&mut project, "s2", "f1", 2.0, 4.0); // timeline 1..3: interior fight knocks
        add_event(&mut project, "near_cut", "f1", EventKind::KnockedDown, 0.95);
        add_event(&mut project, "fight_a", "f1", EventKind::KnockedDown, 2.5);
        add_event(&mut project, "fight_b", "f1", EventKind::KnockedDown, 3.5);

        let layout = TimelineLayout::from_project(&project);
        let knocks = knock_markers(&project);
        assert_eq!(knocks.len(), 3);
        let visible_in = |view: &TimelineView| -> Vec<(String, f64)> {
            let spans: Vec<Option<(f64, f64)>> = layout
                .clips
                .iter()
                .map(|clip| {
                    visible_px_span(
                        view.x(clip.start_time()),
                        view.x(clip.end_time()),
                        view.width,
                    )
                })
                .collect();
            let lookup: HashMap<&str, (f64, f64)> = layout
                .clips
                .iter()
                .enumerate()
                .filter_map(|(index, clip)| {
                    spans[index].map(|(left, right)| (clip.shot_id.as_str(), (left, right)))
                })
                .collect();
            knocks
                .iter()
                .filter(|knock| {
                    lookup
                        .get(knock.shot_id.as_str())
                        .is_some_and(|&(left, right)| {
                            knock_tick_visible(
                                view.x(knock.montage_time),
                                left,
                                right,
                                KNOCK_EDGE_INSET_PX,
                            )
                        })
                })
                .map(|knock| (knock.shot_id.clone(), knock.montage_time))
                .collect()
        };

        // Fit in a 300 px view (~95 px/s): the 0.05 s tail of s1 is only ~4.7 px inside the
        // visible span, so that tick is hidden while s2's interior knocks still show.
        let fit = TimelineView::fit(layout.duration(), 300.0, 8.0);
        let s1_right = visible_px_span(fit.x(0.0), fit.x(1.0), fit.width)
            .expect("s1 visible")
            .1;
        assert!(s1_right - fit.x(0.95) < KNOCK_EDGE_INSET_PX);
        let shown_fit = visible_in(&fit);
        assert_eq!(shown_fit.len(), 2, "shown at fit: {shown_fit:?}");
        assert!(shown_fit.iter().all(|(shot_id, _)| shot_id == "s2"));
        assert!(shown_fit.iter().any(|(_, time)| close(*time, 1.5)));
        assert!(shown_fit.iter().any(|(_, time)| close(*time, 2.5)));

        // Zoomed to 200 px/s the same s1 knock sits 10 px inside the clip end and shows.
        let zoomed = TimelineView::new(0.0, 200.0, 600.0, layout.duration());
        let s1_right = visible_px_span(zoomed.x(0.0), zoomed.x(1.0), zoomed.width)
            .expect("s1 visible")
            .1;
        assert!(s1_right - zoomed.x(0.95) >= KNOCK_EDGE_INSET_PX);
        let shown_zoomed = visible_in(&zoomed);
        assert_eq!(shown_zoomed.len(), 3, "shown zoomed: {shown_zoomed:?}");
        assert!(
            shown_zoomed
                .iter()
                .any(|(shot_id, time)| shot_id == "s1" && close(*time, 0.95))
        );

        // Hidden ticks remain snap targets: all detected knocks still feed the snap helper.
        let knock_times: Vec<f64> = knocks.iter().map(|knock| knock.montage_time).collect();
        assert_eq!(
            snap_marker_target(0.96, &knock_times, fit.px_per_sec, true),
            Some(0.95)
        );
    }

    #[test]
    fn song_marker_px_mapping_and_hit_test() {
        let mut project = sample_project();
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 30.0,
            offset: 2.0,
            source_url: None,
            end: None,
            beat_markers: vec![2.0, 4.5, 10.0],
        });
        // 100 px/s, 600 px wide, 4 s timeline: markers map to 0 px, 250 px and 800 px.
        let view = TimelineView::new(0.0, 100.0, 600.0, 4.0);
        assert!(close(
            timeline_edit::song_marker_montage_time(&project, 0).expect("marker 0"),
            0.0
        ));
        assert!(close(
            timeline_edit::song_marker_montage_time(&project, 1).expect("marker 1"),
            2.5
        ));
        assert_eq!(song_marker_px(&project, &view, 0), Some(0.0));
        assert_eq!(song_marker_px(&project, &view, 1), Some(250.0));
        assert_eq!(song_marker_px(&project, &view, 2), Some(800.0));
        assert_eq!(song_marker_px(&project, &view, 3), None);
        let mut no_music = project.clone();
        no_music.music = None;
        assert_eq!(song_marker_px(&no_music, &view, 0), None);

        // Hit testing is limited to the song row and to 5 px around a marker.
        let song_y = song_top() + 10.0;
        assert_eq!(
            song_marker_at_pointer(&project, &view, 3.0, song_y, SONG_MARKER_HIT_PX),
            Some(0)
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, 253.0, song_y, SONG_MARKER_HIT_PX),
            Some(1)
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, 254.5, song_y, SONG_MARKER_HIT_PX),
            Some(1)
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, 256.0, song_y, SONG_MARKER_HIT_PX),
            None
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, 253.0, VIDEO_TOP + 10.0, SONG_MARKER_HIT_PX),
            None
        );
        assert_eq!(
            song_marker_at_pointer(
                &project,
                &view,
                253.0,
                song_top() + song_h(),
                SONG_MARKER_HIT_PX
            ),
            None
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, 253.0, song_y, 0.0),
            None
        );
        assert_eq!(
            song_marker_at_pointer(&project, &view, -1.0, song_y, SONG_MARKER_HIT_PX),
            None
        );
        // Markers before the song offset sit at negative montage time and cannot be hit.
        let mut early = project.clone();
        early.music.as_mut().expect("music").beat_markers = vec![1.0];
        assert_eq!(song_marker_px(&early, &view, 0), Some(-100.0));
        assert_eq!(
            song_marker_at_pointer(&early, &view, 0.0, song_y, SONG_MARKER_HIT_PX),
            None
        );

        // Nearest marker wins; a tie picks the lower index.
        let mut tie = project.clone();
        tie.music.as_mut().expect("music").offset = 0.0;
        tie.music.as_mut().expect("music").beat_markers = vec![2.0, 2.04, 2.08];
        assert_eq!(
            song_marker_at_pointer(&tie, &view, 202.0, song_y, SONG_MARKER_HIT_PX),
            Some(0)
        );
        assert_eq!(
            song_marker_at_pointer(&tie, &view, 203.0, song_y, SONG_MARKER_HIT_PX),
            Some(1)
        );
        assert_eq!(
            song_marker_at_pointer(&tie, &view, 207.0, song_y, SONG_MARKER_HIT_PX),
            Some(2)
        );

        let t0 = Instant::now();
        assert!(is_song_double_press(
            Some((t0, 10.0, song_y)),
            t0 + Duration::from_millis(400),
            16.0,
            song_y + 6.0
        ));
        assert!(!is_song_double_press(
            Some((t0, 10.0, song_y)),
            t0 + Duration::from_millis(401),
            10.0,
            song_y
        ));
        assert!(!is_song_double_press(
            Some((t0, 10.0, song_y)),
            t0 + Duration::from_millis(100),
            16.1,
            song_y
        ));
        assert!(!is_song_double_press(None, t0, 10.0, song_y));
    }

    #[test]
    fn marker_drag_snap_picks_nearest_knock_and_returns_unsnapped_beyond_threshold() {
        let px = 100.0;
        // 4 px and 7 px from 1.5 snap; 10 px stays unsnapped.
        assert_eq!(snap_marker_target(1.54, &[0.5, 1.5], px, true), Some(1.5));
        assert_eq!(snap_marker_target(1.57, &[0.5, 1.5], px, true), Some(1.5));
        assert_eq!(snap_marker_target(1.6, &[0.5, 1.5], px, true), None);
        assert_eq!(snap_marker_target(1.54, &[0.5, 1.5], px, false), None);
        // Nearest knock wins when two knocks are both inside 8 px.
        assert_eq!(snap_marker_target(1.04, &[1.0, 1.1], px, true), Some(1.0));
        assert_eq!(snap_marker_target(1.07, &[1.0, 1.1], px, true), Some(1.1));
        // Equidistant knocks pick the earlier one regardless of slice order.
        assert_eq!(
            snap_marker_target(1.05, &[1.1, 1.4, 1.0], px, true),
            Some(1.0)
        );
        assert_eq!(snap_marker_target(f64::NAN, &[1.0], px, true), None);
        assert_eq!(snap_marker_target(1.0, &[1.0], 0.0, true), None);
        assert_eq!(snap_marker_target(1.0, &[], px, true), None);
    }

    #[test]
    fn song_marker_slip_snaps_to_knock_and_keeps_source_marker() {
        let mut project = sample_project();
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 30.0,
            offset: 0.0,
            source_url: None,
            end: None,
            beat_markers: vec![3.0],
        });
        // Source event 3.5 s in shot b (source 2..4 s at timeline 1..3 s) maps to montage 2.5 s.
        add_event(&mut project, "k1", "f1", EventKind::KnockedDown, 3.5);
        let knock_times: Vec<f64> = knock_markers(&project)
            .iter()
            .map(|knock| knock.montage_time)
            .collect();
        assert!(knock_times.iter().any(|time| close(*time, 2.5)));
        let snapped = snap_marker_target(2.52, &knock_times, 100.0, true).expect("snap");
        assert!(close(snapped, 2.5));
        let offset = timeline_edit::slip_song_marker_to(&mut project, 0, snapped).expect("slip");
        assert!(close(offset, 0.5));
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![3.0]
        );
        assert!(close(
            timeline_edit::song_marker_montage_time(&project, 0).expect("montage"),
            2.5
        ));
    }

    #[test]
    fn snapshot_undo_restores_beat_markers_offset_and_clamps_selection() {
        let mut project = sample_project();
        assert_eq!(clamp_song_marker_selection(Some(0), &project), None);
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 10.0,
            offset: 1.0,
            source_url: None,
            end: None,
            beat_markers: vec![1.5, 2.5],
        });
        assert_eq!(clamp_song_marker_selection(Some(1), &project), Some(1));
        assert_eq!(clamp_song_marker_selection(Some(2), &project), None);
        assert_eq!(clamp_song_marker_selection(None, &project), None);

        let mut history = History::new(8);
        let before_add = edit_snapshot_of(&project);
        history.record(before_add.clone());
        // Montage 2.0 s + offset 1.0 s = source 3.0 s, inserted last.
        let index = timeline_edit::add_song_marker(&mut project, 2.0).expect("add marker");
        assert_eq!(index, 2);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5, 3.0]
        );
        let after_add = edit_snapshot_of(&project);
        let restored = history.undo(after_add).expect("undo add");
        apply_snapshot(&mut project, &restored);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5]
        );
        assert!(close(project.music.as_ref().expect("music").offset, 1.0));
        // Selection index 2 fell out of range after undo and is clamped away.
        assert_eq!(clamp_song_marker_selection(Some(2), &project), None);
        assert_eq!(clamp_song_marker_selection(Some(1), &project), Some(1));
        let redone = history.redo(edit_snapshot_of(&project)).expect("redo add");
        apply_snapshot(&mut project, &redone);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5, 3.0]
        );
        assert_eq!(clamp_song_marker_selection(Some(2), &project), Some(2));

        // Marker drag slip changes only the offset; one undo restores offset and markers.
        let before_slip = edit_snapshot_of(&project);
        history.record(before_slip.clone());
        let offset = timeline_edit::slip_song_marker_to(&mut project, 2, 1.0).expect("slip marker");
        assert!(close(offset, 2.0));
        assert!(close(
            timeline_edit::song_marker_montage_time(&project, 2).expect("montage"),
            1.0
        ));
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5, 3.0]
        );
        let restored = history.undo(edit_snapshot_of(&project)).expect("undo slip");
        apply_snapshot(&mut project, &restored);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5, 3.0]
        );
        assert!(close(project.music.as_ref().expect("music").offset, 1.0));
        assert!(edit_snapshot_of(&project) == before_slip);

        // Marker removal is undoable with the offset and other markers intact.
        let before_remove = edit_snapshot_of(&project);
        history.record(before_remove.clone());
        assert!(timeline_edit::remove_song_marker(&mut project, 1));
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 3.0]
        );
        let restored = history
            .undo(edit_snapshot_of(&project))
            .expect("undo remove");
        apply_snapshot(&mut project, &restored);
        assert_eq!(
            project.music.as_ref().expect("music").beat_markers,
            vec![1.5, 2.5, 3.0]
        );
        assert!(close(project.music.as_ref().expect("music").offset, 1.0));
        assert!(edit_snapshot_of(&project) == before_remove);
    }

    #[test]
    fn delete_priority_prefers_song_marker_and_beat_menu_state_follows_song() {
        assert_eq!(
            timeline_delete_target(Some(0), 2, true),
            Some(TimelineDeleteTarget::SongMarker(0))
        );
        assert_eq!(
            timeline_delete_target(Some(1), 2, false),
            Some(TimelineDeleteTarget::SongMarker(1))
        );
        assert_eq!(
            timeline_delete_target(Some(2), 2, true),
            Some(TimelineDeleteTarget::Clip)
        );
        assert_eq!(
            timeline_delete_target(None, 2, true),
            Some(TimelineDeleteTarget::Clip)
        );
        assert_eq!(timeline_delete_target(None, 0, false), None);
        assert_eq!(timeline_delete_target(Some(0), 0, false), None);

        let mut project = sample_project();
        let layout = TimelineLayout::from_project(&project);
        let no_song = overflow_beat_marker_menu_state(&project, &layout, 1.0, Some(0));
        assert!(!no_song.add && !no_song.remove);
        let no_song_context = context_beat_marker_menu_state(&project, &layout, 1.0, Some(0));
        assert!(!no_song_context.add && !no_song_context.remove);

        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 10.0,
            offset: 0.0,
            source_url: None,
            end: None,
            beat_markers: vec![1.0, 2.0],
        });
        let overflow = overflow_beat_marker_menu_state(&project, &layout, 2.0, Some(1));
        assert!(overflow.add && overflow.remove);
        let bad_selection = overflow_beat_marker_menu_state(&project, &layout, 2.0, Some(2));
        assert!(bad_selection.add && !bad_selection.remove);
        let outside = overflow_beat_marker_menu_state(&project, &layout, 4.5, None);
        assert!(!outside.add && !outside.remove);

        let context = context_beat_marker_menu_state(&project, &layout, 2.0, Some(0));
        assert!(context.add && context.remove);
        let context_outside = context_beat_marker_menu_state(&project, &layout, 4.5, None);
        assert!(!context_outside.add && !context_outside.remove);
        let context_no_hit = context_beat_marker_menu_state(&project, &layout, 2.0, Some(2));
        assert!(context_no_hit.add && !context_no_hit.remove);

        assert_eq!(timeline_context_track(4.0), TimelineContextTrack::Ruler);
        assert_eq!(
            timeline_context_track(VIDEO_TOP + 1.0),
            TimelineContextTrack::Video
        );
        assert_eq!(
            timeline_context_track(song_top() + 1.0),
            TimelineContextTrack::Song
        );
        assert_eq!(
            timeline_context_track(canvas_h() + 1.0),
            TimelineContextTrack::Other
        );
        assert_eq!(
            timeline_context_track(f64::NAN),
            TimelineContextTrack::Other
        );
    }

    #[test]
    fn playback_seek_time_clamps_to_frame_safe_range() {
        assert_eq!(playback_seek_time(-3.0, 4.0), 0.0);
        assert_eq!(playback_seek_time(1.5, 4.0), 1.5);
        let end = playback_seek_time(4.0, 4.0);
        assert!((end - (4.0 - FRAME_SECONDS)).abs() < 1e-12);
        assert!((playback_seek_time(9.0, 4.0) - end).abs() < 1e-12);
        assert_eq!(playback_seek_time(f64::NAN, 4.0), 0.0);
        assert_eq!(playback_seek_time(1.0, 0.0), 0.0);
    }

    #[test]
    fn trace_drops_excess_events_if_output_stalls() {
        struct StalledWriter(Option<mpsc::Receiver<()>>);

        impl Write for StalledWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if let Some(release) = self.0.take() {
                    release.recv().expect("release the writer");
                }
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (release, blocked) = mpsc::channel();
        let writer = TraceWriter::new(StalledWriter(Some(blocked)), "header\n".into());
        for _ in 0..=TRACE_QUEUE_CAPACITY {
            writer.log("ui_frame\n".into());
        }
        let lost = writer.dropped.load(Ordering::Relaxed);
        release.send(()).unwrap();
        drop(writer);
        assert_eq!(lost, 1);
    }

    #[test]
    fn trace_appends_measurements_and_is_silent_without_file() {
        let silent = TimelineTrace::new(None);
        assert!(!silent.enabled());
        silent.log("ignored", "detail");
        silent.mark_input("canvas_press");
        assert!(silent.take_input().is_none());

        let path = std::env::temp_dir().join(format!(
            "borncut-trace-test-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("trace file");
        let trace = TimelineTrace::new(Some(file));
        assert!(trace.enabled());
        trace.log("play_request", "build key=abc");
        trace.mark_input("canvas_press");
        let (kind, _at) = trace.take_input().expect("input mark");
        assert_eq!(kind, "canvas_press");
        assert!(trace.take_input().is_none());
        drop(trace);
        let text = fs::read_to_string(&path).expect("trace contents");
        let _ = fs::remove_file(&path);
        let mut lines = text.lines();
        let header = lines.next().expect("header line");
        assert!(
            header.starts_with("trace_start t_us=0 unix_us="),
            "header was {header:?}"
        );
        let line = lines.next().expect("trace line");
        assert!(line.starts_with("t_us="), "line was {line:?}");
        assert!(
            line.ends_with(" play_request build key=abc"),
            "line was {line:?}"
        );
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn playback_state_starts_idle() {
        let playback = TimelinePlayback::default();
        assert!(!playback.playing);
        assert!(!playback.preparing);
        assert!(playback.progress.is_none());
        assert!(playback.timer.is_none());
        assert!(playback.loaded.is_none());
        assert_eq!(playback.generation, 0);
    }

    fn temp_media_file(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "borncut-media-test-{}-{label}.mp4",
            std::process::id()
        ));
        fs::write(&path, b"borncut timeline media test").expect("temp media file");
        path
    }

    fn project_with_real_source(source: &std::path::Path) -> Project {
        let mut project = Project {
            next_id: 100,
            ..Project::default()
        };
        project.files.push(MediaFile {
            id: "real".into(),
            path: source.to_path_buf(),
            name: "real.mp4".into(),
            duration: 30.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: GameId::Apex,
            game_source: GameSource::Filename,
            analyzed_by: None,
        });
        project
    }

    /// Prepared data for `file` covering all of its duration, built without FFmpeg: one tile
    /// file per half second and a flat peak envelope.
    fn prepared_for(file: &std::path::Path, duration: f64) -> PreparedSource {
        let dir = std::env::temp_dir()
            .join("borncut-plan-tests")
            .join(file.file_name().expect("file name"));
        fs::create_dir_all(&dir).expect("prepared dir");
        let tiles = (duration * 2.0).ceil() as u32 + 2;
        for index in 0..tiles {
            fs::write(dir.join(format!("{index:06}.jpg")), b"jpg").expect("tile file");
        }
        let peak_count = (duration * 200.0).ceil() as u32;
        PreparedSource {
            key: file.display().to_string(),
            dir,
            manifest: GridManifest {
                version: 2,
                has_audio: true,
                sparse: false,
                peak_count,
                source_height: 0,
                covered: vec![Span {
                    start: 0,
                    end: tiles,
                }],
            },
            peaks: vec![16384; peak_count as usize],
        }
    }

    fn prepared_map(file: &std::path::Path) -> PreparedMap {
        let mut prepared = PreparedMap::new();
        prepared.insert(file.to_path_buf(), prepared_for(file, 30.0));
        prepared
    }

    #[test]
    fn media_plan_skips_tiny_clips() {
        let file = temp_media_file("tiny");
        let prepared = prepared_map(&file);
        let mut project = project_with_real_source(&file);
        add_shot(&mut project, "tiny", "real", 0.0, 0.1);
        let layout = TimelineLayout::from_project(&project);
        // 0.1 s at 10 px/s is 1 px: below the 3 px floor.
        let view = TimelineView::new(0.0, 10.0, 800.0, layout.duration());
        let plan = plan_timeline_media(&project, &layout, &view, &prepared);
        assert!(plan.requests.is_empty());
        assert!(plan.geometry.tiles.is_empty());
        assert!(plan.geometry.clip_waves.is_empty());
        assert!(plan.geometry.song_wave.is_none());
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn media_plan_draws_a_cropped_tile_in_narrow_clips() {
        let file = temp_media_file("narrow");
        let prepared = prepared_map(&file);
        let mut project = project_with_real_source(&file);
        // 0.5 s at 8 px/s is 4 px wide: one tile cropped to the clip, and still its waveform.
        add_shot(&mut project, "narrow", "real", 0.5, 1.0);
        let layout = TimelineLayout::from_project(&project);
        let view = TimelineView::new(0.0, 8.0, 800.0, layout.duration());
        let plan = plan_timeline_media(&project, &layout, &view, &prepared);
        assert_eq!(plan.geometry.tiles.len(), 1, "a 4 px clip gets its tile");
        let tile = &plan.geometry.tiles[0];
        assert!(tile.width <= 4.0 + 1e-9, "cropped to the clip width, got {}", tile.width);
        assert_eq!(plan.geometry.clip_waves.len(), 1);
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn media_plan_excludes_offscreen_tiles_and_clips_last_tile_width() {
        let file = temp_media_file("tiles");
        let prepared = prepared_map(&file);
        let mut project = project_with_real_source(&file);
        add_shot(&mut project, "a", "real", 0.0, 2.0);
        add_shot(&mut project, "b", "real", 2.0, 6.0);
        let layout = TimelineLayout::from_project(&project);
        assert!((layout.duration() - 6.0).abs() < 1e-9);
        // 2 s visible from 4 s: clip a (0..2 s) is at x -400..-200 (offscreen); clip b
        // (2..6 s) spans x -200..200 in a 200 px wide view.
        let view = TimelineView::new(4.0, 100.0, 200.0, layout.duration());
        let plan = plan_timeline_media(&project, &layout, &view, &prepared);

        let tiles = &plan.geometry.tiles;
        assert_eq!(tiles.len(), 3);
        // Geometry is in full canvas pixels (time-area x + HEADER_W) and clamped to the
        // visible time area on the left: the tile starting at -30 px draws from the header edge.
        assert!((tiles[0].x - HEADER_W).abs() < 1e-9);
        assert!((tiles[0].width - 55.0).abs() < 1e-9);
        assert!((tiles[1].x - (HEADER_W + 55.0)).abs() < 1e-9);
        assert!((tiles[1].width - 85.0).abs() < 1e-9);
        assert!((tiles[2].x - (HEADER_W + 140.0)).abs() < 1e-9);
        assert!((tiles[2].width - 60.0).abs() < 1e-9);
        for tile in tiles {
            assert!(
                tile.x >= HEADER_W - 1e-9,
                "tile left of time area: {tile:?}"
            );
            assert!(
                tile.x + tile.width <= HEADER_W + view.width + 1e-9,
                "tile right of time area: {tile:?}"
            );
        }
        for (span, frame) in tiles.iter().zip([240i64, 288, 336]) {
            let expected = prepared.get(&file).expect("prepared").tile_path(frame as f64 / 60.0).expect("tile").to_string_lossy().into_owned();
            assert_eq!(span.key, expected);
        }
        let tile_requests: Vec<&MediaRequest> = plan
            .requests
            .iter()
            .filter(|request| matches!(request, MediaRequest::Tile { .. }))
            .collect();
        assert_eq!(tile_requests.len(), 3);
        assert!(matches!(tile_requests[0], MediaRequest::Tile { key, .. } if key == &tiles[0].key));

        // Only clip b contributes a waveform (clip a is offscreen).
        assert_eq!(plan.geometry.clip_waves.len(), 1);
        let wave = &plan.geometry.clip_waves[0];
        assert!((wave.x0 - HEADER_W).abs() < 1e-9);
        assert!((wave.x1 - (HEADER_W + 200.0)).abs() < 1e-9);
        assert_eq!(wave.bins, 67);
        let expected_wave = wave_key_for(&file, 4.0, 6.0, 67);
        assert_eq!(wave.key, expected_wave);
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn media_plan_clamps_tiles_to_visible_time_area_on_both_edges() {
        let file = temp_media_file("tile-clamp");
        let prepared = prepared_map(&file);
        let mut project = project_with_real_source(&file);
        add_shot(&mut project, "a", "real", 0.0, 2.0);
        let layout = TimelineLayout::from_project(&project);

        // Clip starts 30 px left of the viewport: first tile is clamped to the time-area edge.
        // Visible span is 1.7 s so the 0.3 s view start is inside the scrollable range.
        let left_view = TimelineView::new(0.3, 100.0, 170.0, layout.duration());
        let left_plan = plan_timeline_media(&project, &layout, &left_view, &prepared);
        let left_tiles = &left_plan.geometry.tiles;
        assert_eq!(left_tiles.len(), 3);
        assert!((left_tiles[0].x - HEADER_W).abs() < 1e-9);
        assert!((left_tiles[0].width - 55.0).abs() < 1e-9);
        assert!((left_tiles[1].x - (HEADER_W + 55.0)).abs() < 1e-9);
        assert!((left_tiles[1].width - 85.0).abs() < 1e-9);
        assert!((left_tiles[2].x - (HEADER_W + 140.0)).abs() < 1e-9);
        assert!((left_tiles[2].width - 30.0).abs() < 1e-9);
        assert_eq!(
            left_plan
                .requests
                .iter()
                .filter(|request| matches!(request, MediaRequest::Tile { .. }))
                .count(),
            left_tiles.len()
        );
        for tile in left_tiles {
            assert!(tile.x >= HEADER_W - 1e-9);
            assert!(tile.x + tile.width <= HEADER_W + left_view.width + 1e-9);
        }

        // Clip extends past the right edge: second tile is clamped, third tile is not requested.
        let right_view = TimelineView::new(0.0, 100.0, 130.0, layout.duration());
        let right_plan = plan_timeline_media(&project, &layout, &right_view, &prepared);
        let right_tiles = &right_plan.geometry.tiles;
        assert_eq!(right_tiles.len(), 2);
        assert!((right_tiles[0].x - HEADER_W).abs() < 1e-9);
        assert!((right_tiles[0].width - 85.0).abs() < 1e-9);
        assert!((right_tiles[1].x - (HEADER_W + 85.0)).abs() < 1e-9);
        assert!((right_tiles[1].width - 45.0).abs() < 1e-9);
        assert_eq!(
            right_plan
                .requests
                .iter()
                .filter(|request| matches!(request, MediaRequest::Tile { .. }))
                .count(),
            right_tiles.len()
        );
        for tile in right_tiles {
            assert!(tile.x >= HEADER_W - 1e-9);
            assert!(tile.x + tile.width <= HEADER_W + right_view.width + 1e-9);
        }

        let _ = fs::remove_file(&file);
    }

    #[test]
    fn the_level_grab_zone_leaves_the_trim_handles_free() {
        assert_eq!(level_grab(0.0, 11.9), None);
        assert_eq!(level_grab(0.0, 12.0), Some(4.0..8.0));
        assert_eq!(level_grab(100.0, 400.0), Some(114.0..386.0));
    }

    #[test]
    fn shot_level_position_round_trips_across_both_gain_bands() {
        for level in 0..=200 {
            assert_eq!(shot_level_at_y(shot_level_y(level)), level);
        }
        let span = shot_level_y(0) - shot_level_y(200);
        let full = shot_level_y(0) - shot_level_y(100);
        assert!((full - span * 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(wave_height(1.0, 1.0, full), full);
    }

    #[test]
    fn waveform_level_is_linear_and_bounded_by_the_row() {
        let full = wave_height(0.5, 1.0, 40.0);
        assert_eq!(full, 20.0);
        assert_eq!(wave_height(0.5, 0.5, 40.0), full * 0.5);
        assert_eq!(wave_height(0.5, 0.09, 40.0), full * 0.09);
        assert_eq!(wave_height(0.5, 0.0, 40.0), 0.0);
        assert_eq!(wave_height(0.9, 2.0, 40.0), 40.0);
    }

    #[test]
    fn media_plan_waveform_math_and_song_offset() {
        let file = temp_media_file("waves");
        let song = temp_media_file("song");
        let mut project = project_with_real_source(&file);
        add_shot(&mut project, "a", "real", 0.0, 2.4);
        add_shot(&mut project, "b", "real", 2.4, 5.0);
        project.music = Some(MusicRef {
            path: song.clone(),
            title: "Song".into(),
            duration: 20.0,
            offset: 3.5,
            source_url: None,
            end: None,
            beat_markers: Vec::new(),
        });
        let mut prepared = prepared_map(&file);
        prepared.insert(song.clone(), prepared_for(&song, 20.0));
        let layout = TimelineLayout::from_project(&project);
        assert!((layout.duration() - 5.0).abs() < 1e-9);
        // 3 s visible from 1 s.
        let view = TimelineView::new(1.0, 100.0, 300.0, layout.duration());
        let plan = plan_timeline_media(&project, &layout, &view, &prepared);

        // Clip a: x -100..140, visible 0..140 px -> 47 bins over source 1.0..2.4 s.
        let clip_wave = &plan.geometry.clip_waves[0];
        assert!((clip_wave.x0 - HEADER_W).abs() < 1e-9);
        assert!((clip_wave.x1 - (HEADER_W + 140.0)).abs() < 1e-9);
        assert_eq!(clip_wave.bins, 47);
        assert_eq!(clip_wave.key, wave_key_for(&file, 1.0, 2.4, 47));

        // Clip b: x 140..400, visible 140..300 px -> 54 bins over source 2.4..4.0 s.
        let clip_b_wave = &plan.geometry.clip_waves[1];
        assert!((clip_b_wave.x0 - (HEADER_W + 140.0)).abs() < 1e-9);
        assert!((clip_b_wave.x1 - (HEADER_W + 300.0)).abs() < 1e-9);
        assert_eq!(clip_b_wave.bins, 54);
        assert_eq!(clip_b_wave.key, wave_key_for(&file, 2.4, 4.0, 54));

        // Song: visible 1..4 s at offset 3.5 s -> song time 4.5..7.5 s, 300 px -> 100 bins.
        let song_wave = plan.geometry.song_wave.as_ref().expect("song wave");
        assert!((song_wave.x0 - HEADER_W).abs() < 1e-9);
        assert!((song_wave.x1 - (HEADER_W + 300.0)).abs() < 1e-9);
        assert_eq!(song_wave.bins, 100);
        assert_eq!(song_wave.key, wave_key_for(&song, 4.5, 7.5, 100));
        assert!(plan.waves.iter().any(|(key, values)| key == &song_wave.key && values.len() == 100));

        // A song that is not prepared yet is left out; the clip waveforms stay.
        let mut unprepared = prepared.clone();
        unprepared.remove(&song);
        let missing_plan = plan_timeline_media(&project, &layout, &view, &unprepared);
        assert!(missing_plan.geometry.song_wave.is_none());
        assert_eq!(missing_plan.geometry.clip_waves.len(), 2);

        let _ = fs::remove_file(&file);
        let _ = fs::remove_file(&song);
    }
}

#[cfg(feature = "pointer-probe")]
impl App {
    fn attach_probe(
        &self,
        layout: &TimelineLayout,
        view: &TimelineView,
        context: &mut ViewContext<Self>,
    ) {
        let cuts: Vec<String> = layout
            .clips
            .iter()
            .map(|clip| format!("{:.1}", HEADER_W + view.x(clip.start_time())))
            .collect();
        self.trace.log(
            "probe_cuts",
            format!("video_y={} cuts={}", VIDEO_TOP + video_h() / 2.0, cuts.join(",")),
        );
        // Long clips, so the middle of one is clear of both trim handles.
        let shown = view.width * 0.6;
        let mut long: Vec<_> = layout
            .clips
            .iter()
            .filter(|clip| view.x(clip.start_time()) >= 0.0 && view.x(clip.end_time()) < shown)
            .collect();
        long.sort_by_key(|clip| -clip.frames);
        if let Some(body) = long.first() {
            let trim = long.get(1).unwrap_or(body);
            let zones = timeline_edit::edit_zones(layout, view, self.selected_clip(layout));
            let target = |kind| {
                zones.iter().filter(|zone| zone.kind == kind)
                    .map(|zone| (zone.left + zone.right) / 2.0)
                    .filter(|x| *x > 40.0 && *x < view.width - 40.0)
                    .min_by(|a, b| (a - 111.0).abs().total_cmp(&(b - 111.0).abs()))
                    .unwrap_or(111.0) + HEADER_W
            };
            self.probe.set_targets(crate::probe::Targets {
            ruler_y: 8.0,
            video_y: VIDEO_TOP + video_h() / 2.0,
            left: HEADER_W + 4.0,
            right: HEADER_W + view.width - 4.0,
            trim_x: HEADER_W + view.x(trim.end_time()) - 1.0,
            body_x: HEADER_W + view.x(body.start_time() + body.duration_time() / 2.0),
            edge_x: target(EditKind::End),
            start_x: target(EditKind::Start),
            roll_x: target(EditKind::Roll),
            slow_from: HEADER_W + view.x(body.start_time() + 0.2),
            slow_to: HEADER_W + view.x(body.end_time() - 0.2),
            bar_width: self.preview_width(),
        });
        }
        let send: Callback<Message> = context.callback(|message: Message| message);
        self.probe.attach(
            self.preview.panel(),
            std::rc::Rc::new(Gated(self.pointer.clone(), send.clone())),
            send,
            Arc::clone(&self.trace),
        );
    }
}

/// The same calls the canvas events make.
#[cfg(feature = "pointer-probe")]
struct Gated(PointerGate, Callback<Message>);

#[cfg(feature = "pointer-probe")]
impl crate::probe::Pointer for Gated {
    fn press(&self, x: f64, y: f64) {
        self.0.press(x, y);
        self.1.call(Message::TimelineCanvasPress {
            x,
            y,
            ctrl: false,
            shift: false,
        });
    }
    fn moved(&self, x: f64, y: f64) {
        if x >= 0.0 {
            self.0.moved(x, y);
        }
    }
    fn release(&self, x: f64, y: f64) {
        self.0.release(Some((x, y)));
    }
    fn bar_press(&self, x: f64) {
        self.0.press_scrub(x);
    }
    fn bar_moved(&self, x: f64) {
        self.0.moved_scrub(x);
    }
    fn bar_release(&self) {
        self.0.release(None);
    }
}
