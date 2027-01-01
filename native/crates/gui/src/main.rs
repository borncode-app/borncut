#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod add_media;
mod beat;
mod clips;
mod close_guard;
mod export;
mod export_job;
mod home;
mod import;
mod keys;
mod panel;
mod pick;
mod player;
mod playhead;
mod pointer;
#[allow(dead_code, non_snake_case, clippy::all)]
mod composition_bindings;
mod preview;
#[cfg(feature = "pointer-probe")]
mod probe;
mod prep;
mod rows;
mod selection;
mod session;
#[cfg(test)]
mod session_scenario;
mod song;
mod stream_add;
mod shots;
mod timeline;
mod timing;
#[cfg(test)]
mod undo_tests;
mod volume;
mod warm;
mod hwwheel;
mod wheel;
mod scale;
mod scroll;
mod transport;

use export_job::ExportEvent;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use borncut_core::library::{DraftLock, Library, instance_token, library_dir, now_secs};
use borncut_core::model::{
    GameId, History, MontageMode, MusicRef, Platform, Project, QualityLevel, TimelineApp,
};
use home::HomeItem;
use session::{Choice, Leave, Plan};
use borncut_core::music::{
    FetchRequest, FetchedSong, MusicError, fetch_song, find_qjs, find_ytdlp,
    song_duration,
};
use borncut_core::export_time::{ExportEstimator, ExportJobWork};
use borncut_core::profile::TestProfile;
use borncut_core::render::{
    RenderOutcome, build_montages, output_file_name, planned_jobs, render_output_tracked,
};
use borncut_core::timeline::{TimelineJob, export_timeline};
use borncut_core::timeline_edit::{TimelineLayout, TrimEdge, normalize_song_markers};
use borncut_core::tools::{InstalledTools, ToolError, install_tools};
use borncut_core::{
    AnalyzeSummary, CancelFlag, DetectCache, ScanSummary, analyze_project, autosave_file,
    default_analyze_jobs, default_output_dir, detect_h264_encoder,
    find_ffmpeg, load_export_preferences, load_last_dir,
    local_data_dir, music_dir, remember_export_preferences, remember_last_dir, scan_into,
};
use windows_pickers::{FolderPicker, OpenFilePicker, PickerLocation, SaveFilePicker};
use windows_reactor::*;
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Videos};

use playhead::PlayheadLayer;
use preview::{PreviewMetrics, PreviewState};
use timeline::{
    EditSnapshot, PreparedMap, Timed, TimelineContextTarget, TimelineMedia, TimelinePlayback,
    TimelineState, TimelineTrace, timeline_view_width,
};

const APP_NAME: &str = "BornCut";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const AUTOSAVE_DELAY: Duration = Duration::from_millis(600);
/// Previous autosaves kept as utosave.borncut.json.1 (newest) to .3 before a different project replaces them.
const AUTOSAVE_BACKUPS: usize = 3;
/// How long "Saved" stays up.
const SAVED_SHOWN: Duration = Duration::from_secs(3);
const DEFAULT_CLIENT_WIDTH: f64 = 1180.0;
const DEFAULT_CLIENT_HEIGHT: f64 = 780.0;

// ---------------------------------------------------------------------------
/// Runs one part of the window build and logs its duration while tracing is on.
fn timed_view<T>(trace: &TimelineTrace, name: &'static str, build: impl FnOnce() -> T) -> T {
    let started = trace.enabled().then(Instant::now);
    let out = build();
    if let Some(started) = started {
        trace.log(name, format!("us={}", started.elapsed().as_micros()));
    }
    out
}

// Startup and small state types
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct Startup {
    project: Option<PathBuf>,
    inputs: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Editor,
    Export,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoticeAction {
    RefetchSong,
}

#[derive(Clone)]
struct Notice {
    severity: InfoBarSeverity,
    title: String,
    message: String,
    details: String,
    action: Option<(String, NoticeAction)>,
}

impl Notice {
    fn success(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: InfoBarSeverity::Success,
            title: title.into(),
            message: message.into(),
            details: String::new(),
            action: None,
        }
    }

    fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: InfoBarSeverity::Warning,
            title: title.into(),
            message: message.into(),
            details: String::new(),
            action: None,
        }
    }

    fn error(
        title: impl Into<String>,
        message: impl Into<String>,
        details: impl Into<String>,
    ) -> Self {
        Self {
            severity: InfoBarSeverity::Error,
            title: title.into(),
            message: message.into(),
            details: details.into(),
            action: None,
        }
    }
}

#[derive(Clone)]
struct UiError {
    title: String,
    message: String,
    details: String,
    action: Option<(String, NoticeAction)>,
}

impl UiError {
    fn new(
        title: impl Into<String>,
        message: impl Into<String>,
        details: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            details: details.into(),
            action: None,
        }
    }
}

#[derive(Clone)]
struct BusyProgress {
    label: String,
    percent: Option<f64>,
}

#[derive(Clone)]
struct SongFetchState {
    revision: u64,
    previous_song: Option<MusicRef>,
    phase: String,
    /// None while the phase has no measured percent: the bar moves without a number.
    percent: Option<f64>,
    cancelling: bool,
}

#[derive(Clone)]
enum Screen {
    Main,
    /// The start page: create, open, and the projects BornCut has drafts for.
    Home,
    /// Loading screen before Shots while media is prepared. `percent` is `None` until the first
    /// measured progress.
    Preparing {
        percent: Option<f64>,
    },
}

/// How long after the last wheel step the cursor zones are rebuilt.
const ZONES_REST: std::time::Duration = std::time::Duration::from_millis(200);

enum Message {
    #[cfg(test)]
    SessionScenario,
    // Project / shell
    TabSelected(Tab),
    /// A left panel tab was pressed.
    PanelTab(panel::Panel),
    PanelGripPress(f64),
    PanelGripMoved(f64),
    /// Export's "Change song": the editor with the Song panel open.
    ShowSong,
    TimingOpen,
    TimingBefore(f64),
    TimingAfter(f64),
    TimingReset,
    TimingClosed(bool),
    ScrubPress {
        x: f64,
        width: f64,
    },
    ScrubMoved(f64),
    ToggleLoop,
    /// A clip row was pressed: file id, Ctrl held, Shift held.
    FileRowPressed(String, bool, bool),
    /// A right-click on a clip row: keep a selection that contains it, else select only it.
    ClipRowRightPressed(String),
    /// Focuses the row that was right-clicked once it has rendered.
    RowMenuFocusReady,
    /// A click on empty space in the Clips list.
    ClipListEmpty,
    /// A clip row's include box was clicked: file id, new state.
    ClipIncludeClicked(String, bool),
    /// The row menu's Remove was used on a clip row.
    ClipMenuRemove(String),
    OpenProject,
    ProjectPicked(Result<Option<PathBuf>, String>),
    SongProbed {
        revision: u64,
        path: PathBuf,
        duration: Option<f64>,
    },
    ExportChecked {
        check: u64,
        song_missing: bool,
        missing: Vec<String>,
    },
    /// Added paths sorted into videos and a song, for the project of that epoch.
    Routed(u64, add_media::Routed),
    PrepMissing(u64, Vec<PathBuf>),
    ClipDetails(String),
    ExportDetails,
    SaveCopy,
    /// The "Saved" confirmation has been up long enough.
    SavedShown,
    /// The project name in the editor header.
    RenameOpen,
    ProjectSaved(Result<Option<PathBuf>, String>),
    NewProject,
    Autosave,
    /// Home (start page): create, open, and the project list.
    GoHome,
    CreateProject,
    StartupProject(PathBuf),
    HomeLoaded {
        generation: u64,
        items: Vec<HomeItem>,
    },
    HomeOpen(String),
    /// Opens or closes the ••• menu of one card.
    HomeMenu(String),
    HomeRename(String),
    RenameText(String),
    RenameConfirm,
    RenameCancel,
    HomeDuplicate(String),
    HomeDelete(String),
    DeleteConfirm,
    DeleteCancel,
    /// The save prompt was answered (or dismissed, which counts as Cancel).
    PromptAnswer(Choice),
    /// Every 200 ms: polls close requests, refreshes the draft lock every 10 s, and installs the
    /// close hook once the window exists.
    Tick,
    /// The busy prompt: stop the running work and close.
    BusyStop,
    BusyCancel,
    DismissError,
    ErrorAction(NoticeAction),
    // Drag and drop
    Dropped(Vec<PathBuf>),
    DragActive(bool),
    // Clips / scan
    AddFiles,
    FilesPicked(Result<Vec<PathBuf>, String>),
    AddFolder,
    FolderPicked(Result<Option<PathBuf>, String>),
    ScanProgress {
        run: u64,
        index: usize,
        total: usize,
        name: String,
    },
    ScanDone {
        run: u64,
        project: Project,
        summary: ScanSummary,
    },
    CancelScan,
    AnalyzeProgress {
        run: u64,
        name: String,
        percent: f64,
    },
    AnalyzeDone {
        run: u64,
        project: Project,
        summary: AnalyzeSummary,
    },
    CancelAnalyze,
    RetryClip(String),
    ClipsChecked(Vec<String>, bool),
    FileGameChanged(String, GameId),
    AddManualShot(String),
    // Shots / review
    /// A shot row was pressed: shot id, Ctrl held, Shift held.
    ShotRowPressed(String, bool, bool),
    /// A right-click on a shot row: keep a selection that contains it, else select only it.
    ShotRowRightPressed(String),
    /// A click on empty space in the Shots list.
    ShotListEmpty,
    /// A shot row's include box was clicked: shot id, new state.
    ShotIncludeClicked(String, bool),
    /// The Shots row menu's Remove from timeline was used on this row.
    ShotMenuRemove(String),
    /// The Clips row menu's Include/Exclude was used on this row.
    ClipMenuInclude(String, bool),
    /// Ctrl+A on the list used last.
    SelectAllList,
    ShotsReordered(Vec<String>),
    VisibleShotsChecked(Vec<String>, bool),
    ShotSourceFilter(Option<String>),
    ShotEventFilter(shots::EventFilter),
    MoveShot(String, i32),
    ToggleStar(String),
    PickOpen,
    PickTarget(usize),
    PickClosed(bool),
    PickBeatsReady {
        generation: u64,
        result: Result<borncut_core::beats::BeatMap, String>,
    },
    Undo,
    Redo,
    PrepBatch {
        generation: u64,
        outcomes: Vec<borncut_core::media_prep::PrepOutcome>,
    },
    PrepFinished {
        generation: u64,
        cancelled: bool,
    },
    PrepCancel,
    // Window / timeline / preview
    WindowResized(f64, f64),
    WindowKeysInstalled,
    SliderFocus(bool),
    #[cfg(feature = "pointer-probe")]
    ProbeHistory,
    TimelineWheel {
        delta: i32,
        ctrl: bool,
        alt: bool,
        shift: bool,
        horizontal: bool,
        at: wheel::WheelAt,
    },
    /// Middle button on the tracks.
    TimelineCanvasPanPress {
        x: f64,
    },
    TimelineRowPress {
        edge: timeline::RowEdge,
        y: f64,
    },
    TimelineRowMoved(f64),
    TimelineToggleFit,
    /// The pointer entered (true) or left (false) the timeline card.
    /// The pointer entered or left the toolbar or overview part of the card.
    TimelineCanvasPress {
        x: f64,
        y: f64,
        ctrl: bool,
        shift: bool,
    },
    TimelineCanvasRightPress {
        x: f64,
        y: f64,
    },
    TimelineMenuAction(String),
    TimelineSnapToggled(bool),
    TimelineToggleSnap,
    TimelinePause,
    TimelinePlay,
    /// Home (false) moves the playhead to the start, End (true) to the end.
    TimelineSeekEdge(bool),
    /// Page Up (-1) and Page Down (+1) move the playhead by one visible screen.
    TimelinePageStep(i32),
    /// `=` (+1) and `-` (-1) zoom around the playhead.
    TimelineZoomStep(i32),
    /// I (false) sets the range start and O (true) the range end, at the playhead.
    TimelineSetRangeEdge(bool),
    TimelineAddMarkerAtPlayhead,
    /// Shift+M (+1) jumps to the next beat marker, Ctrl+Shift+M (-1) to the previous one.
    TimelineNextMarker(i32),
    TimelineClearRange,
    TimelineToggleSelectedEnabled,
    TimelineDuplicateSelected,
    /// Ctrl+S: saves to the open project file, or asks for one when the project has none yet.
    SaveCurrent,
    ShortcutsClosed,
    TimelineRemoveRange,
    SyncToBeat,
    BeatsReady {
        generation: u64,
        result: Result<(borncut_core::beats::BeatMap, borncut_core::beat_sync::KnockTimes), String>,
    },
    TimelineStartHere,
    TimelineEndHere,
    TimelineCancelGesture,
    /// Moves the selected edit point by output frames.
    TimelineNudge(i64),
    TimelinePointerMoved {
        x: f64,
        y: f64,
    },
    TimelineCanvasRelease,
    TimelineFocus(bool),
    TimelineZoomIn,
    TimelineZoomOut,
    TimelineFitAll,
    TimelineSplit,
    TimelineRemove,
    TimelineDelete,
    TimelineStepFrame(i32),
    TimelinePrevCut,
    TimelineNextCut,
    TimelinePlayPause,
    TimelinePlayTick,
    TimelineMediaRefresh,
    /// The wheel stopped: the cursor zones catch up with the view.
    TimelineWheelRest,
    TimelineMediaItems {
        generation: u64,
        /// Every tile of one request, so the window is rebuilt once and not once per tile.
        tiles: Vec<(String, Option<PathBuf>)>,
    },
    PreviewSurface(PreviewMetrics),
    ColorScheme(ColorScheme),
    PreviewPlayerReady {
        session: u64,
        shot_id: String,
        player: Option<player::Player>,
    },
    PreviewFrameReady {
        session: u64,
        generation: u64,
        path: PathBuf,
    },
    // Export settings
    ExportNameChanged(String),
    PlatformToggled(Platform, bool),
    PlatformQualityChanged(Platform, Option<usize>),
    DiscordToggled(bool),
    DiscordMbChanged(Option<f64>),
    TimelineToggled(bool),
    TimelineAppChanged(Option<usize>),
    CopyMediaToggled(bool),
    ScrollFrame,
    ScrollIdle,
    PreviewVolume(f64),
    PreviewMute,
    PreviewVolumeStep(i32),
    GameLevelChanged(f64),
    MusicLevelChanged(f64),
    GameMutedChanged(bool),
    MusicMutedChanged(bool),
    TextInputFocus {
        field: &'static str,
        focused: bool,
    },
    ChooseOutDir,
    OutDirPicked(Result<Option<PathBuf>, String>),
    Stream(stream_add::Msg),
    // Song / tools
    YouTubeOpen,
    YouTubeLink(String),
    YouTubeClosed(bool),
    SongRetry,
    SongFetch,
    SongCancel,
    SongProgress {
        revision: u64,
        phase: String,
        percent: Option<f64>,
    },
    SongDone(u64, Result<FetchedSong, MusicError>),
    SongRemove,
    SongPlayPause,
    SongPlayerReady {
        request: u64,
        player: Option<Arc<player::Player>>,
    },
    SongTick,
    SongPress {
        x: f64,
        width: f64,
    },
    SongMoved(f64),
    ToolsGet,
    ToolsCancel,
    ToolsProgress {
        run: u64,
        stage: String,
        percent: Option<f64>,
    },
    ToolsDone(u64, Result<InstalledTools, ToolError>),
    NoticeClosed,
    NoticeAction(NoticeAction),
    // Export run
    ExportStart,
    ExportCancel,
    /// One message of export run `run`; a run that was replaced or stopped is ignored.
    ExportEvent(u64, ExportEvent),
    ExportDismiss,
    ExportRetry,
    ExportOpenFolder,
    /// The answer to closing while an export runs: `None` keeps exporting.
    CloseExport(Option<Choice>),
    CloseAfterDialog,
}

struct App {
    ffmpeg: Option<PathBuf>,
    project: Project,
    tab: Tab,
    panel: panel::PanelState,
    /// The clip list, reused while nothing it shows has changed (see `clips::clips_panel`).
    clip_list_cache: std::cell::RefCell<Option<(u64, View)>>,
    import: import::ImportState,
    /// Width of the scrub bar while it is being dragged.
    scrubbing: Option<f64>,
    looping: bool,
    add_media: add_media::AddMedia,
    stream: stream_add::StreamAdd,
    timing: timing::TimingState,
    volume: volume::Volume,
    /// Set when a page change should move keyboard focus into the timeline after drawing.
    focus_canvas: std::cell::Cell<bool>,
    /// Clips selected in the Clips panel (Ctrl and Shift click), in selection order.
    selected_files: Vec<String>,
    /// Clip that a Shift click extends the selection from.
    files_anchor: Option<String>,
    /// Shots highlighted in the Shots list (Ctrl and Shift click), in selection order.
    selected_shots: Vec<String>,
    /// Shot that a Shift click extends the shots selection from.
    shots_anchor: Option<String>,
    /// The list whose rows were used last (Ctrl+A selects all of it).
    last_list: Option<selection::ListKind>,
    /// The Clips list, focused after a page change or a clip edit so keys keep reaching the app.
    clips_focus: ElementRef<Border>,
    focus_clips: std::cell::Cell<bool>,
    /// The list row that was right-clicked, focused so the native context menu also opens
    /// from the keyboard (Menu key / Shift+F10).
    row_menu_focus: ElementRef<Border>,
    row_menu_target: std::cell::RefCell<Option<(panel::Panel, String)>>,
    row_menu_timer: Option<ComponentTimer>,
    screen: Screen,
    error: Option<UiError>,
    drag_active: bool,
    autosave_timer: Option<ComponentTimer>,
    saved_timer: Option<ComponentTimer>,
    song_trimmer: song::SongTrimmer,
    history: History<EditSnapshot>,
    history_coalesce_key: Option<&'static str>,
    history_coalesce_at: Option<Instant>,
    /// The last coalesced change came with a mouse button down: the drag it belongs to goes on.
    history_coalesce_held: bool,
    /// Where in the history the running scan's files were added.
    scan_mark: u64,
    selected_shot: Option<String>,
    // Thumbnails and media preparation
    epoch: u64,
    thumbs: HashMap<String, PathBuf>,
    /// Prepared sources by path, filled by preparation runs (see `prep`).
    prepared: PreparedMap,
    prepared_revision: u64,
    prep: Option<prep::PrepRun>,
    prep_generation: u64,
    scrub_backfill: Option<(CancelFlag, Worker)>,
    prep_failed: HashSet<PathBuf>,
    /// Page to show once the loading screen finishes.
    // Background jobs
    scan: Option<BusyProgress>,
    scan_cancel: Option<CancelFlag>,
    scan_worker: Option<Worker>,
    /// Run number of the current scan; messages of an older run are ignored.
    scan_run: u64,
    analyze: Option<BusyProgress>,
    analyze_cancel: Option<CancelFlag>,
    analyze_worker: Option<Worker>,
    analyze_run: u64,
    // Preview, montage timeline and playback
    preview: PreviewState,
    playhead: PlayheadLayer,
    pointer: pointer::PointerGate,
    scroller: scroll::Scroller,
    glide: Option<scroll::Glide>,
    #[cfg(feature = "pointer-probe")]
    probe: probe::Probe,
    /// The window shows the dark theme (for what is not drawn by XAML).
    dark: bool,
    timeline: TimelineState,
    playback: TimelinePlayback,
    media: TimelineMedia,
    trace: Arc<TimelineTrace>,
    timeline_canvas: ElementRef<Border>,
    /// Shot list caches (see `shots::shot_list`).
    shot_list_cache: std::cell::RefCell<shots::ShotListCache>,
    shot_source_filter: Option<String>,
    shot_event_filter: shots::EventFilter,
    /// "Pick best": the song being read, or the dialog asking to confirm.
    pick: pick::Pick,
    context_menu: Option<TimelineContextTarget>,
    client_size: (f64, f64),
    /// "Don't Save" was answered before the Open picker; applied once a file is picked.
    open_drops_changes: bool,
    export_check: u64,
    pending_export: Option<export_job::Snapshot>,
    /// Shortcut dispatcher for the window's UI thread.
    keys: RoutedCallback<KeyEventInfo>,
    window_keys_requested: bool,
    slider_focused: bool,
    /// Page and busy state the key handler reads; `view` keeps it current.
    keys_state: Arc<AtomicU8>,
    /// The "Keyboard shortcuts" list from the ••• menu is open.
    shortcuts_open: bool,
    /// Audio problem reported by the playback engine on the last play tick (Shots readout).
    audio_notice: Option<borncut_playback::AudioNotice>,
    typing_inputs: HashSet<&'static str>,
    typing_flag: Arc<AtomicBool>,
    // Export UI
    song_url: String,
    song_revision: u64,
    song_probe: Option<(u64, PathBuf, Worker)>,
    song_fetch: Option<SongFetchState>,
    song_cancel: Option<CancelFlag>,
    song_worker: Option<Worker>,
    beat_sync: beat::BeatSync,
    beat_worker: Option<Worker>,
    warm: warm::Warm,
    tools_job: Option<BusyProgress>,
    tools_cancel: Option<CancelFlag>,
    tools_worker: Option<Worker>,
    tools_run: u64,
    notice: Option<Notice>,
    export: export_job::ExportJobs,
    export_worker: Option<Worker>,
    /// The close dialog of a running export is up; true when it also has to settle changes.
    close_export: Option<bool>,
    /// A close waiting for the dialog it interrupted to go away.
    close_later: Option<ComponentTimer>,
    temp_dir: PathBuf,
    // Projects (see `home`, `session` and borncut_core::library)
    library: Library,
    /// Identifies this window to the draft locks.
    token: String,
    /// The draft this window is editing.
    draft_lock: Option<DraftLock>,
    home_items: Vec<HomeItem>,
    home_loaded: bool,
    /// The card whose ••• menu is open on Home.
    home_menu: Option<String>,
    home_generation: u64,
    home_worker: Option<Worker>,
    /// Hash of the project as its saved file holds it. `None` for a project never saved.
    saved_hash: Option<u64>,
    /// The save prompt is open for this destination.
    prompt: Option<Leave>,
    /// Rename dialog: project id and the text typed so far.
    rename: Option<(String, String)>,
    /// Delete dialog: project id and name.
    delete: Option<(String, String)>,
    heartbeat_timer: Option<ComponentTimer>,
    startup_timer: Option<ComponentTimer>,
    ticks: u32,
    hook_installed: bool,
    /// The busy prompt is open: work is running and the window is closing.
    busy_prompt: bool,
}

/// Poll period for close requests and the draft lock (see close_guard).
const TICK: Duration = Duration::from_millis(200);
/// Longer than a dialog takes to fade out.
const DIALOG_GONE: Duration = Duration::from_millis(600);
/// Ticks between draft-lock refreshes (every 10 s; see orncut_core::library).
const LOCK_BEAT_TICKS: u32 = 50;

impl Component for App {
    type Input = Startup;
    type Message = Message;

    fn create(input: &Startup, context: &ComponentContext<Self>) -> Self {
        let ffmpeg = find_ffmpeg();
        let temp_dir = std::env::temp_dir().join(format!("borncut-gui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let _ = fs::create_dir_all(temp_dir.join("thumbs"));
        // The library: drafts per project. The old single autosave is copied in once; the old
        // files themselves are never changed.
        let mut library = Library::open(&library_dir());
        let _ = library.migrate_legacy(&autosave_file(), AUTOSAVE_BACKUPS);
        library.adopt_external_saves();
        let token = instance_token();
        let mut project = Project::default();
        let (saved_dir, saved_export) = load_export_preferences();
        if let Some(export) = saved_export {
            project.export = export;
        }
        project.export.out_dir = Some(saved_dir.unwrap_or_else(default_output_dir));
        project.ensure_identity();
        let error = if ffmpeg.is_none() {
            Some(UiError::new(
                "FFmpeg is missing",
                "Place ffmpeg.exe next to BornCut.exe or on PATH.",
                String::new(),
            ))
        } else {
            None
        };
        let typing_flag = Arc::new(AtomicBool::new(false));
        let keys_state = Arc::new(AtomicU8::new(0));
        let keys = keys::keys_handler(
            context.forward(),
            Arc::clone(&typing_flag),
            Arc::clone(&keys_state),
        );
        let window_keys_requested = queue_window_keys(context, &keys);
        let trace = TimelineTrace::from_env();
        if trace.enabled() {
            let hz = borncut_playback::display_refresh_hz().unwrap_or(0.0);
            trace.log("display", format!("refresh_hz={hz:.3}"));
        }
        let preview = PreviewState::new(context, Arc::clone(&trace));
        let playback = TimelinePlayback::new();
        let playhead = PlayheadLayer::new(Arc::clone(&trace));
        let media = TimelineMedia::new();
        let client_size = scale::fit_to_screen((DEFAULT_CLIENT_WIDTH, DEFAULT_CLIENT_HEIGHT));
        borncut_core::media_prep::set_tile_scale(scale::display_scale());
        let timeline = TimelineState::new(timeline_view_width(client_size.0));
        let mut app = Self {
            ffmpeg,
            project,
            tab: Tab::Editor,
            panel: panel::PanelState::load(),
            clip_list_cache: Default::default(),
            import: Default::default(),
            scrubbing: None,
            looping: false,
            add_media: Default::default(),
            stream: Default::default(),
            timing: timing::TimingState::load(),
            volume: volume::Volume::load(),
            focus_canvas: std::cell::Cell::new(false),
            selected_files: Vec::new(),
            files_anchor: None,
            selected_shots: Vec::new(),
            shots_anchor: None,
            last_list: None,
            clips_focus: ElementRef::new(),
            focus_clips: std::cell::Cell::new(false),
            row_menu_focus: ElementRef::new(),
            row_menu_target: std::cell::RefCell::new(None),
            row_menu_timer: None,
            screen: Screen::Home,
            error,
            drag_active: false,
            autosave_timer: None,
            saved_timer: None,
            song_trimmer: Default::default(),
            history: History::new(100),
            history_coalesce_key: None,
            history_coalesce_at: None,
            history_coalesce_held: false,
            scan_mark: 0,
            selected_shot: None,
            epoch: 1,
            thumbs: HashMap::new(),
            prepared: PreparedMap::new(),
            prepared_revision: 0,
            prep: None,
            prep_generation: 0,
            scrub_backfill: None,
            prep_failed: HashSet::new(),
            scan: None,
            scan_cancel: None,
            scan_worker: None,
            scan_run: 0,
            analyze: None,
            analyze_cancel: None,
            analyze_worker: None,
            analyze_run: 0,
            preview,
            playhead,
            pointer: pointer::PointerGate::new(),
            scroller: scroll::Scroller::new(),
            glide: None,
            #[cfg(feature = "pointer-probe")]
            probe: Default::default(),
            dark: std::env::var("BORNCUT_THEME").as_deref() != Ok("light"),
            timeline,
            playback,
            media,
            trace,
            timeline_canvas: ElementRef::new(),
            shot_list_cache: std::cell::RefCell::new(shots::ShotListCache::default()),
            shot_source_filter: None,
            shot_event_filter: shots::EventFilter::All,
            pick: pick::Pick::default(),
            context_menu: None,
            client_size,
            open_drops_changes: false,
            export_check: 0,
            pending_export: None,
            keys,
            window_keys_requested,
            slider_focused: false,
            keys_state,
            shortcuts_open: false,
            audio_notice: None,
            typing_inputs: HashSet::new(),
            typing_flag,
            song_url: String::new(),
            song_revision: 0,
            song_probe: None,
            song_fetch: None,
            song_cancel: None,
            song_worker: None,
            beat_sync: beat::BeatSync::default(),
            beat_worker: None,
            warm: Default::default(),
            tools_job: None,
            tools_cancel: None,
            tools_worker: None,
            tools_run: 0,
            notice: None,
            export: Default::default(),
            export_worker: None,
            close_export: None,
            close_later: None,
            temp_dir,
            library,
            token,
            draft_lock: None,
            home_items: Vec::new(),
            home_loaded: false,
            home_menu: None,
            home_generation: 0,
            home_worker: None,
            saved_hash: None,
            prompt: None,
            rename: None,
            delete: None,
            heartbeat_timer: None,
            startup_timer: None,
            ticks: 0,
            hook_installed: false,
            busy_prompt: false,
        };
        // Startup goes to Home, or straight to a project file given on the command line.
        app.refresh_home(context);
        app.heartbeat_timer = Some(context.set_timeout(TICK, Message::Tick));
        if let Some(path) = input.project.clone() {
            app.startup_timer = Some(context.set_timeout(
                Duration::from_millis(1),
                Message::StartupProject(path),
            ));
        }
        if !input.inputs.is_empty() {
            // Files given on the command line go into a new project, which becomes a draft.
            app.create_project(false, context);
            app.begin_scan(input.inputs.clone(), context);
        }
        #[cfg(test)]
        if session_scenario::active() {
            app.startup_timer = Some(context.set_timeout(TICK, Message::SessionScenario));
        }
        app
    }

    fn update(&mut self, message: Message, context: &ComponentContext<Self>) {
        #[cfg(test)]
        if matches!(message, Message::SessionScenario) {
            session_scenario::run(self, context);
            return;
        }
        if !self.window_keys_requested {
            self.window_keys_requested = queue_window_keys(context, &self.keys);
        }
        self.refresh_playhead();
        self.on_message(message, context);
        self.sync_playhead();
    }

    fn view(&self, _input: &Startup, context: &mut ViewContext<Self>) -> View {
        let view_started = self.trace.enabled().then(Instant::now);
        self.keys_state.store(
            if matches!(self.screen, Screen::Main)
                && !self.shortcuts_open
                && self.prompt.is_none()
                && self.rename.is_none()
                && self.delete.is_none()
                && self.close_export.is_none()
                && !self.busy_prompt
                && self.add_media.link.is_none()
                && !self.stream.dialog_open()
                && !self.pick.open()
                && !self.timing.open
            {
                keys::pack_state(self.tab, false)
                    | if self.slider_focused { keys::SLIDER_FOCUSED } else { 0 }
            } else {
                0
            },
            Ordering::SeqCst,
        );
        wheel::set_area(wheel::Area {
            active: self.keys_state.load(Ordering::SeqCst) != 0 && self.tab == Tab::Editor,
            below: if self.export.visible() {
                export_job::STATUS_HEIGHT
            } else {
                0.0
            },
        });
        context.on_color_scheme(context.callback(Message::ColorScheme));
        context.on_window_size(
            context.callback(|size: WindowSize| {
                let scale = scale::test_scale();
                Message::WindowResized(size.width / scale, size.height / scale)
            }),
        );
        let theme = match std::env::var("BORNCUT_THEME").unwrap_or_default().as_str() {
            "light" => WindowTheme::Light,
            "dark" => WindowTheme::Dark,
            _ => WindowTheme::System,
        };
        // In the display's own units: a test scale asks for a window that much larger.
        let scale = scale::test_scale();
        let fitted = scale::fit_to_screen((DEFAULT_CLIENT_WIDTH, DEFAULT_CLIENT_HEIGHT));
        let start = (fitted.0 * scale, fitted.1 * scale);
        let mut visuals = WindowVisuals::new()
            .client_size(start.0, start.1)
            .theme(theme)
            .backdrop(SystemBackdrop::Mica)
            .constraints(WindowConstraints {
                min_width: Some(920.0 * scale),
                min_height: Some(620.0 * scale),
                max_width: None,
                max_height: None,
            });
        let mut title_bar = TitleBar::new().title(APP_NAME);
        if let Some(icon) = asset_path("borncut.ico") {
            if let Ok(image) = Icon::image_file(&icon) {
                title_bar = title_bar.icon(image);
            }
            visuals = visuals.icon(icon.to_string_lossy().into_owned());
        }
        context.window_visuals(visuals);
        context.window_title(APP_NAME);

        if self.focus_canvas.get()
            && self.tab == Tab::Editor
            && matches!(self.screen, Screen::Main)
            && self.timeline_canvas.request_focus()
        {
            self.focus_canvas.set(false);
        }
        if self.focus_clips.get()
            && self.tab == Tab::Editor
            && matches!(self.screen, Screen::Main)
            && self.clips_focus.request_focus()
        {
            self.focus_clips.set(false);
        }
        // Keep each shell cell in the same slot even when its contents are absent.
        let mut cells: Vec<View> = vec![title_bar.into()];
        // Every page except Home has the toolbar, so the BornCut mark is always a way back.
        if !matches!(self.screen, Screen::Home) {
            cells.push(
                Border::new()
                    .grid_row(1)
                    .content(timed_view(&self.trace, "toolbar_us", || {
                        self.toolbar(context)
                    }))
                    .into(),
            );
        } else {
            cells.push(Border::new().grid_row(1).into());
        }
        if let Some(error) = &self.error {
            cells.push(
                Border::new()
                    .grid_row(2)
                    .padding(Thickness::new(20.0, 0.0, 20.0, 8.0))
                    .content(error_view(error, context))
                    .into(),
            );
        } else {
            cells.push(Border::new().grid_row(2).into());
        }
        if let Some(notice) = &self.notice {
            cells.push(
                Border::new()
                    .grid_row(3)
                    .padding(Thickness::new(20.0, 0.0, 20.0, 8.0))
                    .content(notice_view(notice, context))
                    .into(),
            );
        } else {
            cells.push(Border::new().grid_row(3).into());
        }
        match &self.screen {
            Screen::Main => {
                let content: View = match self.tab {
                    Tab::Editor => self.editor_view(context),
                    Tab::Export => self.export_view(context),
                };
                let body = if self.tab == Tab::Export {
                    ScrollViewer::new()
                        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                        .content(content)
                        .into()
                } else {
                    content
                };
                let mut main = Border::new()
                    .grid_row(4)
                    .padding(Thickness::new(
                        timeline::PAGE_SIDE,
                        4.0,
                        timeline::PAGE_SIDE,
                        timeline::PAGE_BOTTOM,
                    ))
                    .drop_policy(DragDropPolicy::new().storage_items(
                        DragDropAction::new(DragDropOperation::Copy).caption("Add videos"),
                    ))
                    .on_drop(context.callback(dropped_paths))
                    .on_drag_enter(context.callback(drag_active))
                    .on_drag_over(context.callback(drag_active))
                    .on_drag_leave(context.callback(|()| Message::DragActive(false)))
                    .content(body);
                if self.tab == Tab::Editor {
                    main = main.background(Color::transparent());
                }
                if self.drag_active && self.tab == Tab::Editor {
                    main = main.background(ThemeBrush::CardBackground);
                }
                let shortcuts_dialog = ContentDialog::new()
                    .is_open(self.shortcuts_open)
                    .title("Keyboard shortcuts")
                    .close_button_text("Close")
                    .content(keys::shortcut_list())
                    .on_closed(context.callback(|_: ContentDialogResult| Message::ShortcutsClosed));
                let dialog = if self.shortcuts_open {
                    shortcuts_dialog
                } else {
                    self.app_dialog(context)
                };
                cells.push(main.content_dialog(dialog));
            }
            Screen::Home => {
                cells.push(
                    Border::new()
                        .grid_row(4)
                        .padding(Thickness::new(24.0, 16.0, 24.0, 16.0))
                        .content(
                            Grid::new()
                                .rows([GridLength::STAR, GridLength::Auto])
                                .children((
                                    home::view(&self.home_items,
                                        self.home_loaded,
                                        self.home_menu.as_deref(),
                                        self.client_size.0,
                                        context,
                                    ),
                                    Border::new()
                                        .horizontal_alignment(HorizontalAlignment::Center)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .content(if self.home_loaded {
                                            View::from(Border::new())
                                        } else {
                                            self.loading_banner()
                                        }),
                                    Border::new()
                                        .horizontal_alignment(HorizontalAlignment::Right)
                                        .vertical_alignment(VerticalAlignment::Top)
                                        .content(self.timing_button(context)),
                                    TextBlock::new()
                                        .text(format!("v{APP_VERSION}"))
                                        .font_size(12.0)
                                        .opacity(0.72)
                                        .grid_row(1),
                                )),
                        )
                        .content_dialog(self.app_dialog(context)),
                );
            }
            Screen::Preparing { percent } => {
                cells.push(
                    Border::new()
                        .grid_row(4)
                        .padding(Thickness::new(24.0, 16.0, 24.0, 16.0))
                        .content(self.preparing_view(*percent, context))
                        .content_dialog(self.app_dialog(context)),
                );
            }
        }
        if let Some(status) = self.export_status(context) {
            cells.push(Border::new().grid_row(5).content(status).into());
        } else {
            cells.push(Border::new().grid_row(5).into());
        }
        let view: View = Grid::new()
            .rows([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
            ])
            .keyed_children(
                ["title-bar", "header", "error", "notice", "page", "export-status"]
                    .into_iter()
                    .zip(cells)
                    .map(|(key, cell)| KeyedView::new(key, cell)),
            )
            .into();
        // A forced test scale: the page at its layout size, enlarged to fill the window.
        #[cfg(feature = "pointer-probe")]
        let view: View = if scale::test_scale() > 1.0 {
            Viewbox::new()
                .stretch(Stretch::Fill)
                .content(
                    Border::new()
                        .width(self.client_size.0)
                        .height(self.client_size.1)
                        .content(view),
                )
                .into()
        } else {
            view
        };
        // Keep the native TitleBar's ancestors mounted across page changes. WinUI
        // subscribes the title bar to window-level non-client pointer events.
        let view: View = Border::new().content(view).into();
        if let Some(started) = view_started {
            self.trace.log(
                "app_view_us",
                format!("us={}", started.elapsed().as_micros()),
            );
        }
        view
    }
}

impl App {
    fn on_message(&mut self, message: Message, context: &ComponentContext<Self>) {
        // Times the whole handler (the Drop guard covers every early return).
        let _timed = self
            .trace
            .enabled()
            .then(|| Timed::start(Arc::clone(&self.trace), "update_us"));
        self.pointer.sync(&mut self.timeline);
        match message {
            #[cfg(test)]
            Message::SessionScenario => unreachable!(),
            // ---- Shell ------------------------------------------------------
            Message::TabSelected(tab) => {
                if matches!(self.screen, Screen::Main) {
                    self.go_to(tab, context);
                }
            }
            Message::PanelTab(tab) => self.press_panel_tab(tab),
            Message::PanelGripPress(x) => {
                self.last_list = None;
                self.panel.press(x, self.client_size.0);
            }
            Message::PanelGripMoved(x) => {
                self.panel.moved(x);
                self.pointer.handled();
            }
            Message::ScrubPress { x, width } => {
                self.last_list = None;
                self.pause_prep();
                self.scrubbing = Some(width);
                self.scrub_to(x, context);
            }
            Message::ScrubMoved(x) => {
                self.scrub_to(x, context);
                self.pointer.handled();
            }
            Message::ToggleLoop => self.looping = !self.looping,
            Message::TimingOpen => self.open_timing(),
            Message::TimingBefore(seconds) => {
                let after = self.timing.value.after;
                self.timing.value = borncut_core::padding::Timing::new(seconds, after);
            }
            Message::TimingAfter(seconds) => {
                let before = self.timing.value.before;
                self.timing.value = borncut_core::padding::Timing::new(before, seconds);
            }
            Message::TimingReset => self.timing.value = Default::default(),
            Message::TimingClosed(apply) => self.close_timing(apply, context),
            Message::ShowSong => {
                self.go_to(Tab::Editor, context);
                self.show_panel(panel::Panel::Song);
            }
            Message::FileRowPressed(file_id, ctrl, shift) => {
                if !self.clips_locked() && self.panel.is_showing(panel::Panel::Clips) {
                    self.last_list = Some(selection::ListKind::Clips);
                    let order = self.clip_order();
                    selection::apply_press(
                        &mut self.selected_files,
                        &mut self.files_anchor,
                        &order,
                        &file_id,
                        ctrl,
                        shift,
                    );
                }
            }
            Message::ClipRowRightPressed(file_id) => {
                if !self.clips_locked() && self.panel.is_showing(panel::Panel::Clips) {
                    self.last_list = Some(selection::ListKind::Clips);
                    if !self.selected_files.contains(&file_id) {
                        self.selected_files = vec![file_id.clone()];
                        self.files_anchor = Some(file_id.clone());
                    }
                    *self.row_menu_target.borrow_mut() =
                        Some((panel::Panel::Clips, file_id));
                    self.row_menu_timer =
                        Some(context.set_timeout(Duration::from_millis(25), Message::RowMenuFocusReady));
                }
            }
            Message::RowMenuFocusReady => {
                self.row_menu_timer = None;
                let _ = self.row_menu_focus.request_focus();
            }
            Message::ClipListEmpty => {
                if self.panel.is_showing(panel::Panel::Clips) {
                    self.last_list = Some(selection::ListKind::Clips);
                    self.selected_files.clear();
                    self.files_anchor = None;
                }
            }
            Message::ClipIncludeClicked(file_id, enabled) | Message::ClipMenuInclude(file_id, enabled) => {
                if !self.clips_locked() {
                    let targets = selection::row_targets(&self.selected_files, &file_id);
                    self.set_clips_checked(targets, enabled, context);
                }
            }
            Message::ClipMenuRemove(file_id) => {
                if !self.clips_locked() {
                    let targets = selection::row_targets(&self.selected_files, &file_id);
                    self.remove_files(targets, context);
                }
            }
            Message::OpenProject => self.request_leave(Leave::OpenFile, context),
            Message::ProjectPicked(Ok(Some(path))) => self.open_file(path, context),
            Message::ProjectPicked(Ok(None)) => self.open_drops_changes = false,
            Message::ProjectPicked(Err(error)) => {
                self.open_drops_changes = false;
                self.error = Some(UiError::new(
                    "Couldn't open the project",
                    "Try again.",
                    error,
                ));
            }
            Message::SaveCopy => self.open_save_picker(context),
            Message::ProjectSaved(result) => {
                // A copy leaves the project, its name and its saved state as they were.
                let step = save_step(result, |path| {
                    self.project.save(path).map_err(|error| error.to_string())
                });
                match step {
                    SaveStep::Cancelled => {}
                    SaveStep::Failed(error) => {
                        self.error = Some(UiError::new(
                            "Couldn't save the copy",
                            "Choose another folder.",
                            error,
                        ));
                    }
                    SaveStep::Saved(path) => {
                        if let Some(parent) = path.parent() {
                            let _ = remember_last_dir(parent);
                        }
                        self.error = None;
                    }
                }
            }
            Message::SongPlayPause => self.song_play_pause(context),
            Message::SongPlayerReady { request, player } => {
                self.on_song_player(request, player, context);
            }
            Message::SongTick => self.on_song_tick(context),
            Message::SongPress { x, width } => {
                self.last_list = None;
                self.on_song_press(x, width);
            }
            Message::SongMoved(x) => {
                self.on_song_moved(x);
                self.pointer.handled();
            }
            Message::SavedShown => {
                if self.notice.as_ref().is_some_and(|notice| notice.title == "Saved") {
                    self.notice = None;
                }
            }
            Message::RenameOpen => {
                self.rename = Some((self.project.project_id.clone(), self.display_name()));
            }
            Message::NewProject => self.request_leave(Leave::NewProject, context),
            Message::GoHome => self.request_leave(Leave::Home, context),
            Message::CreateProject => self.request_leave(Leave::NewProject, context),
            Message::StartupProject(path) => self.open_file(path, context),
            Message::HomeLoaded { generation, items } => {
                if generation == self.home_generation {
                    self.home_worker.take();
                    self.home_items = items;
                    self.home_loaded = true;
                }
            }
            Message::HomeMenu(id) => {
                self.home_menu = if self.home_menu.as_deref() == Some(id.as_str()) {
                    None
                } else {
                    Some(id)
                };
            }
            Message::HomeOpen(id) => {
                self.enter_draft(&id, false, context);
            }
            Message::HomeRename(id) => {
                self.home_menu = None;
                let name = self.home_name(&id);
                self.rename = Some((id, name));
            }
            Message::RenameText(text) => {
                if let Some((_, value)) = self.rename.as_mut() {
                    *value = text;
                }
            }
            Message::RenameConfirm => {
                if let Some((id, name)) = self.rename.take() {
                    // The loading screen of a first import has the project open too.
                    let open = !matches!(self.screen, Screen::Home) && id == self.project.project_id;
                    if open {
                        if self.project.name != name.trim() {
                            let before = self.edit_snapshot();
                            self.project.name = name.trim().to_string();
                            self.record_history(before);
                        }
                        self.persist_draft();
                    } else {
                        if let Ok(lock) = self.library.lock(&id, &self.token) {
                            if let Err(error) = self.library.rename_open(&id, &name, &lock) {
                                self.error = Some(UiError::new(
                                    "Couldn't rename the project",
                                    "Try again.",
                                    error,
                                ));
                            }
                        } else {
                            self.error = Some(opened_elsewhere("Close it there first."));
                        }
                        self.refresh_home(context);
                    }
                }
            }
            Message::RenameCancel => self.rename = None,
            Message::HomeDuplicate(id) => {
                if let Err(error) = self.library.duplicate(&id) {
                    self.error = Some(UiError::new(
                        "Couldn't duplicate the project",
                        "Try again.",
                        error,
                    ));
                }
                self.refresh_home(context);
            }
            Message::HomeDelete(id) => {
                self.home_menu = None;
                let name = self.home_name(&id);
                self.delete = Some((id, name));
            }
            Message::DeleteConfirm => {
                if let Some((id, _)) = self.delete.take() {
                    if let Ok(lock) = self.library.lock(&id, &self.token) {
                        if let Err(error) = self.library.remove_open(&id, &lock) {
                            self.error = Some(UiError::new(
                                "Couldn't delete the project",
                                "Try again.",
                                error,
                            ));
                        }
                    } else {
                        self.error = Some(UiError::new(
                            "This project is open in another window",
                            "Close it there first.",
                            String::new(),
                        ));
                    }
                    self.refresh_home(context);
                }
            }
            Message::DeleteCancel => self.delete = None,
            Message::PromptAnswer(choice) => self.answer_prompt(choice, context),
            Message::Tick => {
                if self.history_coalesce_held && !timeline::pointer_held() {
                    self.reset_history_coalesce();
                }
                self.ticks = self.ticks.wrapping_add(1);
                if self.ticks.is_multiple_of(LOCK_BEAT_TICKS) {
                    self.keep_draft_lock();
                }
                if !self.hook_installed {
                    self.hook_installed = close_guard::install();
                }
                if close_guard::take_display_changed() {
                    self.preview.retry_montage();
                }
                if close_guard::take_requested() {
                    self.request_leave(Leave::Close, context);
                }
                self.land(context);
                self.warm_knocks();
                self.save_volume_when_released();
                self.heartbeat_timer = Some(context.set_timeout(TICK, Message::Tick));
            }
            Message::BusyStop => {
                self.busy_prompt = false;
                // The work stops only once the close is certain (`close_window_now`).
                if self.draft_lock.is_some() && self.is_dirty() {
                    self.prompt = Some(Leave::Close);
                } else {
                    self.perform_leave(Leave::Close, context);
                }
            }
            Message::BusyCancel => self.busy_prompt = false,
            Message::Autosave => self.persist_draft(),
            Message::DismissError => self.error = None,
            Message::ErrorAction(action) => self.run_notice_action(action, context),
            // ---- Drag and drop ---------------------------------------------
            Message::Dropped(paths) => {
                self.drag_active = false;
                if !paths.is_empty()
                    && self.tab == Tab::Editor
                    && matches!(self.screen, Screen::Main)
                {
                    self.add_paths(paths, context);
                }
            }
            Message::DragActive(active) => self.drag_active = active,

            // ---- Clips / scan ----------------------------------------------
            Message::AddFiles => {
                let mut picker = OpenFilePicker::new()
                    .title("Add files")
                    .filter_extensions(
                        "Videos and audio",
                        borncut_core::VIDEO_EXTENSIONS
                            .into_iter()
                            .chain(borncut_core::AUDIO_EXTENSIONS),
                    )
                    .filter_all()
                    .location(PickerLocation::Computer);
                if let Some(dir) = picker_folder(load_last_dir(), &FOLDERID_Videos) {
                    picker = picker.folder(dir);
                }
                let accepted = picker.request_multiple(context, |result| {
                    Message::FilesPicked(result.map_err(|error| error.to_string()))
                });
                if !accepted {
                    self.error = Some(UiError::new(
                        "The picker is busy",
                        "Try again.",
                        String::new(),
                    ));
                }
            }
            Message::FilesPicked(Ok(paths)) => {
                if !paths.is_empty() {
                    self.add_paths(paths, context);
                }
            }
            Message::FilesPicked(Err(error)) => {
                self.error = Some(UiError::new(
                    "Couldn't open the picker",
                    "Try again.",
                    error,
                ));
            }
            Message::AddFolder => {
                let mut picker = FolderPicker::new()
                    .title("Add folder")
                    .location(PickerLocation::Computer);
                if let Some(dir) = picker_folder(load_last_dir(), &FOLDERID_Videos) {
                    picker = picker.folder(dir);
                }
                let accepted = picker.request(context, |result| {
                    Message::FolderPicked(result.map_err(|error| error.to_string()))
                });
                if !accepted {
                    self.error = Some(UiError::new(
                        "The picker is busy",
                        "Try again.",
                        String::new(),
                    ));
                }
            }
            Message::FolderPicked(Ok(Some(dir))) => {
                self.begin_scan(vec![dir], context);
            }
            Message::FolderPicked(Ok(None)) => {}
            Message::FolderPicked(Err(error)) => {
                self.error = Some(UiError::new(
                    "Couldn't open the picker",
                    "Try again.",
                    error,
                ));
            }
            Message::ScanProgress {
                run,
                index,
                total,
                name,
            } => {
                if run != self.scan_run {
                    return;
                }
                if let Some(scan) = &mut self.scan {
                    scan.label = format!("Reading {index} of {total}: {name}");
                    scan.percent = Some(if total > 0 {
                        (index as f64 - 0.5) / total as f64 * 100.0
                    } else {
                        0.0
                    });
                }
            }
            Message::ScanDone {
                run,
                project,
                summary,
            } => {
                if run != self.scan_run || self.scan.is_none() {
                    return;
                }
                self.scan = None;
                self.scan_cancel = None;
                self.scan_worker = None;
                self.import
                    .landed
                    .push(import::Landed::Scan(project, summary));
                self.land(context);
            }
            Message::CancelScan | Message::CancelAnalyze => self.cancel_import(),
            Message::RetryClip(id) => self.retry_clip(&id, context),
            Message::AnalyzeProgress {
                run,
                name,
                percent,
            } => {
                if run == self.analyze_run {
                    self.on_analyze_progress(name, percent);
                }
            }
            Message::AnalyzeDone {
                run,
                project,
                summary,
            } => {
                if run != self.analyze_run {
                    return;
                }
                let Some(before) = self.import.job.take() else {
                    return;
                };
                self.analyze = None;
                self.analyze_cancel = None;
                self.analyze_worker = None;
                self.import.progress.clear();
                self.import.landed.push(import::Landed::Analysis {
                    before,
                    done: project,
                    summary,
                });
                self.land(context);
            }
            Message::ClipsChecked(ids, enabled) => self.set_clips_checked(ids, enabled, context),
            Message::FileGameChanged(file_id, game) => {
                if self.clips_locked() {
                    return;
                }
                let targets: Vec<String> = selection::row_targets(&self.selected_files, &file_id)
                    .into_iter()
                    .filter(|id| self.project.file(id).is_some())
                    .collect();
                let before = self.edit_snapshot();
                let mut changed = false;
                for id in &targets {
                    changed |= self.project.set_file_game(id, game);
                }
                if changed {
                    self.record_history(before);
                    self.invalidate_timeline_playback(context);
                    self.timeline_clamp_playhead();
                    if self.tab == Tab::Editor {
                        self.ensure_selected_shot(context);
                    }
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            Message::AddManualShot(file_id) => {
                let before = self.edit_snapshot();
                if let Some(id) = self.project.add_manual_shot(&file_id) {
                    self.record_history(before);
                    self.stop_timeline_playback();
                    self.select_single_shot(&id);
                    self.select_shot_for_timeline(&id, context);
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                    self.error = None;
                }
            }

            // ---- Shots / review --------------------------------------------
            Message::ShotRowPressed(shot_id, ctrl, shift) => {
                if self.clips_locked()
                    || !self.panel.is_showing(panel::Panel::Shots)
                    || !self
                        .visible_shots()
                        .any(|shot| shot.id == shot_id)
                {
                    return;
                }
                self.last_list = Some(selection::ListKind::Shots);
                let order: Vec<String> = self
                    .visible_shots()
                    .map(|shot| shot.id.clone())
                    .collect();
                selection::apply_press(
                    &mut self.selected_shots,
                    &mut self.shots_anchor,
                    &order,
                    &shot_id,
                    ctrl,
                    shift,
                );
                let primary = selection::primary_after(
                    &self.selected_shots,
                    self.selected_shot.as_deref(),
                    &shot_id,
                );
                self.set_primary_shot(primary, context);
            }
            Message::ShotRowRightPressed(shot_id) => {
                if self.clips_locked()
                    || !self.panel.is_showing(panel::Panel::Shots)
                    || !self.visible_shots().any(|shot| shot.id == shot_id)
                {
                    return;
                }
                self.last_list = Some(selection::ListKind::Shots);
                if !self.selected_shots.contains(&shot_id) {
                    self.selected_shots = vec![shot_id.clone()];
                    self.shots_anchor = Some(shot_id.clone());
                    self.set_primary_shot(Some(shot_id.clone()), context);
                }
                *self.row_menu_target.borrow_mut() = Some((panel::Panel::Shots, shot_id));
                self.row_menu_timer =
                    Some(context.set_timeout(Duration::from_millis(25), Message::RowMenuFocusReady));
            }
            Message::ShotListEmpty => {
                if self.panel.is_showing(panel::Panel::Shots) {
                    self.last_list = Some(selection::ListKind::Shots);
                    self.selected_shots.clear();
                    self.shots_anchor = None;
                    self.set_primary_shot(None, context);
                }
            }
            Message::ShotMenuRemove(shot_id) => {
                let targets = selection::row_targets(&self.selected_shots, &shot_id);
                self.remove_shots_from_timeline(targets, context);
            }
            Message::SelectAllList => self.select_all_in_last_list(context),
            Message::ShotsReordered(ids) => {
                let before = self.edit_snapshot();
                if self.project.reorder_shots_by_ids(&ids) {
                    self.playback.follow = timeline::follows_after(timeline::UserAct::Edit);
                    self.record_history(before);
                    self.invalidate_timeline_playback(context);
                    self.timeline_clamp_playhead();
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            Message::ShotIncludeClicked(shot_id, enabled) => {
                let targets = selection::row_targets(&self.selected_shots, &shot_id);
                self.set_shots_enabled(&targets, enabled, context);
            }
            Message::ToggleStar(shot_id) => self.toggle_star(&shot_id, context),
            Message::PickOpen => self.open_pick(context),
            Message::PickTarget(index) => self.pick_target(index),
            Message::PickClosed(apply) => self.close_pick(apply, context),
            Message::PickBeatsReady { generation, result } => {
                self.on_pick_beats(generation, result);
            }
            Message::ShotSourceFilter(source) => {
                self.shot_source_filter = source;
                self.prune_selections();
            }
            Message::ShotEventFilter(event) => {
                self.shot_event_filter = event;
                self.prune_selections();
            }
            Message::VisibleShotsChecked(ids, enabled) => {
                if self.clips_locked() {
                    return;
                }
                let targets: Vec<String> = self
                    .visible_shots()
                    .filter(|shot| ids.contains(&shot.id))
                    .map(|shot| shot.id.clone())
                    .collect();
                let before = self.edit_snapshot();
                if self.project.set_shots_enabled(&targets, enabled) {
                    self.record_history(before);
                    self.invalidate_timeline_playback(context);
                    self.timeline_clamp_playhead();
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            Message::MoveShot(shot_id, delta) => {
                let Some(from) = self
                    .project
                    .shots
                    .iter()
                    .position(|shot| shot.id == shot_id)
                else {
                    return;
                };
                let to = (from as i64 + i64::from(delta))
                    .clamp(0, self.project.shots.len() as i64 - 1)
                    as usize;
                if from != to {
                    let before = self.edit_snapshot();
                    if self.project.move_shot(from, to) {
                        self.record_history(before);
                        self.invalidate_timeline_playback(context);
                        self.timeline_clamp_playhead();
                        self.schedule_media_refresh(context);
                        self.after_project_change(context);
                    }
                }
            }
            Message::Undo => {
                if self.clips_locked() {
                    return;
                }
                if self.timeline.drag.is_some() {
                    self.cancel_timeline_gesture(context);
                    return;
                }
                if self.cancel_song_drag() {
                    return;
                }
                self.reset_history_coalesce();
                let current = self.edit_snapshot();
                if let Some(previous) = self.history.undo(current) {
                    self.restore_and_reveal(previous, context);
                }
                keys::trace(format_args!(
                    "history command=undo mark={}",
                    self.history.mark()
                ));
            }
            Message::Redo => {
                if self.clips_locked() || self.timeline.drag.is_some() || self.song_dragging() {
                    return;
                }
                self.reset_history_coalesce();
                let current = self.edit_snapshot();
                if let Some(next) = self.history.redo(current) {
                    self.restore_and_reveal(next, context);
                }
                keys::trace(format_args!(
                    "history command=redo mark={}",
                    self.history.mark()
                ));
            }
            Message::PrepBatch { generation, outcomes } => {
                self.on_prep_batch(generation, outcomes, context);
            }
            Message::PrepFinished {
                generation,
                cancelled,
            } => self.on_prep_finished(generation, cancelled, context),
            Message::PrepCancel => self.cancel_prep_gate(),

            // ---- Window / timeline / preview ---------------------------------
            Message::WindowResized(width, height) => {
                self.on_window_resized(width, height);
                self.schedule_media_refresh(context);
            }
            Message::WindowKeysInstalled => {}
            Message::SliderFocus(focused) => self.slider_focused = focused,
            #[cfg(feature = "pointer-probe")]
            Message::ProbeHistory => {
                let shots: Vec<_> = self
                    .project
                    .shots
                    .iter()
                    .map(|shot| (shot.id.as_str(), shot.start, shot.end))
                    .collect();
                let total = TimelineLayout::from_project(&self.project).total_frames;
                self.trace.log(
                    "history_probe",
                    format!("mark={} total={total:?} shots={shots:?}", self.history.mark()),
                );
            }
            Message::TimelineCanvasPanPress { x } => self.on_timeline_pan_press(x),
            Message::TimelineRowPress { edge, y } => self.on_row_press(edge, y),
            Message::TimelineRowMoved(y) => {
                self.on_row_moved(y);
                self.pointer.handled();
            }
            Message::TimelineToggleFit => self.timeline_toggle_fit(),
            Message::TimelineWheel {
                delta,
                ctrl,
                alt,
                shift,
                horizontal,
                at,
            } => {
                let before = self.media.zones_view.unwrap_or_else(|| {
                    let total = TimelineLayout::from_project(&self.project).duration();
                    self.timeline.view_for(total)
                });
                self.on_timeline_wheel(delta, ctrl, alt, shift, horizontal, at);
                self.media.zones_view = Some(before);
                self.media.zones_timer =
                    Some(context.set_timeout(ZONES_REST, Message::TimelineWheelRest));
                self.schedule_media_refresh(context);
            }
            Message::TimelineCanvasPress {
                x,
                y,
                ctrl,
                shift,
            } => {
                self.reset_history_coalesce();
                self.last_list = None;
                self.selected_files.clear();
                self.traced_timeline_input("canvas_press", |app| {
                    app.on_timeline_canvas_press_with_modifiers(x, y, ctrl, shift, context)
                });
            }
            Message::TimelineCanvasRightPress { x, y } => {
                self.last_list = None;
                self.selected_files.clear();
                self.traced_timeline_input("canvas_right_press", |app| {
                    app.on_timeline_canvas_right_press(x, y, context)
                });
            }
            Message::TimelineMenuAction(key) => self.on_timeline_menu_action(&key, context),
            Message::TimelineSnapToggled(on) => {
                self.timeline.snap = on;
            }
            Message::TimelineRemoveRange => self.timeline_remove_range(context),
            Message::SyncToBeat => self.start_beat_sync(context),
            Message::BeatsReady { generation, result } => {
                self.on_beats_ready(generation, result, context);
            }
            Message::TimelineStartHere => self.timeline_trim_here(TrimEdge::Start, context),
            Message::TimelineEndHere => self.timeline_trim_here(TrimEdge::End, context),
            Message::TimelineCancelGesture => {
                if self.pick.running() {
                    self.pick.cancel();
                } else if self.beat_sync.running() {
                    self.cancel_beat_sync(context);
                } else {
                    let dragging = self.timeline.drag.is_some();
                    self.cancel_timeline_gesture(context);
                    if !dragging {
                        self.selected_files.clear();
                        self.files_anchor = None;
                        self.selected_shots.clear();
                        self.shots_anchor = None;
                        self.set_primary_shot(None, context);
                    }
                }
            }
            Message::TimelineNudge(frames) => self.timeline_nudge(frames, context),
            Message::TimelinePointerMoved { x, y } => {
                self.pointer.handled();
                self.traced_timeline_input("pointer_moved", |app| {
                    app.on_timeline_pointer_moved(x, y, context)
                });
            }
            Message::TimelineCanvasRelease => {
                // The song trimmer and the panel edge share the pointer gate, and so its release.
                self.panel.release();
                self.scrubbing = None;
                self.on_song_release(context);
                self.traced_timeline_input("canvas_release", |app| {
                    app.on_timeline_release(context)
                });
                self.apply_pending_beat_sync(context);
                self.fill_prep_in_background(context);
            }
            Message::TimelineFocus(focused) => self.on_timeline_focus(focused),
            Message::TimelineZoomIn => {
                self.timeline_zoom_by(1.5);
                self.schedule_media_refresh(context);
            }
            Message::TimelineZoomOut => {
                self.timeline_zoom_by(1.0 / 1.5);
                self.schedule_media_refresh(context);
            }
            Message::TimelineFitAll => {
                self.timeline_fit_all();
                self.schedule_media_refresh(context);
            }
            Message::TimelineToggleSnap => self.timeline.snap = !self.timeline.snap,
            Message::TimelinePause => self.timeline_set_playing(false, context),
            Message::TimelinePlay => self.timeline_set_playing(true, context),
            Message::TimelineSeekEdge(end) => self.timeline_seek_edge(end, context),
            Message::TimelinePageStep(direction) => self.timeline_page_step(direction, context),
            Message::TimelineZoomStep(direction) => self.timeline_zoom_step(direction),
            Message::TimelineSetRangeEdge(end) => self.timeline_set_range_edge(end),
            Message::TimelineAddMarkerAtPlayhead => self.timeline_add_marker_at_playhead(context),
            Message::TimelineNextMarker(direction) => self.timeline_next_marker(direction, context),
            Message::TimelineClearRange => self.timeline.clear_range(),
            Message::TimelineToggleSelectedEnabled => {
                let enabled = self.selected_shot.clone().and_then(|shot_id| {
                    let shot = self.project.shot(&shot_id)?;
                    let targets = selection::row_targets(&self.selected_shots, &shot_id);
                    Some((targets, !shot.enabled))
                });
                if let Some((targets, enabled)) = enabled {
                    self.set_shots_enabled(&targets, enabled, context);
                }
            }
            Message::TimelineDuplicateSelected => self.timeline_duplicate_selected(context),
            Message::SaveCurrent => {
                self.save_project(context);
            }
            Message::ShortcutsClosed => self.shortcuts_open = false,
            Message::TimelineSplit => self.timeline_split(context),
            Message::TimelineRemove => self.timeline_remove(context),
            Message::TimelineDelete => {
                // Delete acts only on the list of the open panel: never on a selection
                // hidden by another panel, and never on the Export page.
                if self.tab != Tab::Editor {
                    return;
                }
                if self.panel.is_showing(panel::Panel::Clips) {
                    if !self.selected_files.is_empty() {
                        let ids = self.selected_files.clone();
                        self.remove_files(ids, context);
                    } else {
                        self.remove_selected_marker(context);
                    }
                } else if !self.remove_selected_marker(context) {
                    let ids: Vec<String> = if self.selected_shots.is_empty() {
                        self.selected_shot.clone().into_iter().collect()
                    } else {
                        self.selected_shots.clone()
                    };
                    if !ids.is_empty() {
                        self.remove_shots_from_timeline(ids, context);
                    }
                }
            }
            Message::TimelineStepFrame(direction) => self.timeline_step_frame(direction, context),
            Message::TimelinePrevCut => self.timeline_prev_cut(context),
            Message::TimelineNextCut => self.timeline_next_cut(context),
            Message::TimelinePlayPause => self.timeline_play_pause(context),
            Message::TimelinePlayTick => self.on_timeline_play_tick(context),
            Message::TimelineMediaRefresh => self.on_timeline_media_refresh(context),
            Message::TimelineWheelRest => {
                self.media.zones_view = None;
                self.media.zones_timer = None;
            }
            Message::TimelineMediaItems { generation, tiles } => {
                for (key, tile) in tiles {
                    self.on_timeline_media_item(generation, key, tile);
                }
                self.on_timeline_media_job_done(generation, context);
            }
            Message::PreviewSurface(metrics) => self.on_preview_surface(metrics),
            Message::ColorScheme(scheme) => self.dark = scheme == ColorScheme::Dark,
            Message::PreviewPlayerReady {
                session,
                shot_id,
                player,
            } => self.on_preview_player_ready(session, shot_id, player, context),
            Message::PreviewFrameReady {
                session,
                generation,
                path,
            } => self.on_preview_frame_ready(session, generation, path),

            // ---- Export settings -------------------------------------------
            Message::ExportNameChanged(text) => {
                if self.project.export.export_name != text {
                    let before = self.edit_snapshot();
                    self.project.export.export_name = text;
                    self.record_coalesced_history("export_name", before);
                    self.after_project_change(context);
                }
            }
            Message::PlatformToggled(platform, on) => {
                if self.project.export.platform_enabled(platform) != on {
                    let before = self.edit_snapshot();
                    self.project.export.set_platform_enabled(platform, on);
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::PlatformQualityChanged(platform, index) => {
                let Some(index) = index else {
                    return;
                };
                let level = QualityLevel::from_index(index);
                if self.project.export.platform_quality(platform) != level {
                    let before = self.edit_snapshot();
                    self.project.export.set_platform_quality(platform, level);
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::DiscordToggled(on) => {
                if self.project.export.discord != on {
                    let before = self.edit_snapshot();
                    self.project.export.discord = on;
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::DiscordMbChanged(value) => {
                if let Some(value) = value {
                    let value = (value * 10.0).round() / 10.0;
                    if (self.project.export.discord_mb - value).abs() > 1e-6 {
                        let before = self.edit_snapshot();
                        self.project.export.discord_mb = value.clamp(
                            borncut_core::DISCORD_MIN_TARGET_MB,
                            borncut_core::DISCORD_MAX_TARGET_MB,
                        );
                        self.record_coalesced_history("discord_mb", before);
                        self.after_project_change(context);
                    }
                }
            }
            Message::TimelineToggled(on) => {
                if self.project.export.timeline != on {
                    let before = self.edit_snapshot();
                    self.project.export.timeline = on;
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::TimelineAppChanged(index) => {
                if let Some(index) = index {
                    let app = match index {
                        1 => TimelineApp::Vegas,
                        2 => TimelineApp::Resolve,
                        _ => TimelineApp::Premiere,
                    };
                    if self.project.export.timeline_app != app {
                        let before = self.edit_snapshot();
                        self.project.export.timeline_app = app;
                        self.record_history(before);
                        self.after_project_change(context);
                    }
                }
            }
            Message::CopyMediaToggled(on) => {
                if self.project.export.copy_media != on {
                    let before = self.edit_snapshot();
                    self.project.export.copy_media = on;
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::ScrollFrame => self.on_scroll_frame(context),
            Message::ScrollIdle => self.scroller.idle(),
            Message::PreviewVolume(value) => {
                if self.volume.set(value) {
                    self.apply_preview_volume();
                }
            }
            Message::PreviewMute => {
                self.volume.toggle();
                self.apply_preview_volume();
                self.volume.save();
            }
            Message::PreviewVolumeStep(step) => {
                let level = i32::from(self.volume.level) + step;
                if self.volume.set(f64::from(level)) {
                    self.apply_preview_volume();
                }
            }
            Message::GameLevelChanged(value) => {
                let value = value.round().clamp(0.0, 100.0) as u8;
                if self.project.export.game_level != value {
                    let before = self.edit_snapshot();
                    self.project.export.game_level = value;
                    self.record_coalesced_history("game_level", before);
                    self.sync_preview_levels();
                    self.after_project_change(context);
                }
            }
            Message::MusicLevelChanged(value) => {
                let value = value.round().clamp(0.0, 100.0) as u8;
                if self.project.export.music_level != value {
                    let before = self.edit_snapshot();
                    self.project.export.music_level = value;
                    self.record_coalesced_history("music_level", before);
                    self.sync_preview_levels();
                    self.after_project_change(context);
                }
            }
            Message::GameMutedChanged(on) => {
                if self.project.export.game_muted != on {
                    let before = self.edit_snapshot();
                    self.project.export.game_muted = on;
                    self.record_history(before);
                    self.sync_preview_levels();
                    self.after_project_change(context);
                }
            }
            Message::MusicMutedChanged(on) => {
                if self.project.export.music_muted != on {
                    let before = self.edit_snapshot();
                    self.project.export.music_muted = on;
                    self.record_history(before);
                    self.sync_preview_levels();
                    self.after_project_change(context);
                }
            }
            Message::TextInputFocus { field, focused } => {
                if focused {
                    self.typing_inputs.insert(field);
                } else {
                    self.typing_inputs.remove(field);
                    if field == "export_name" {
                        // One Undo step per visit to the name field.
                        self.reset_history_coalesce();
                    }
                }
                self.typing_flag
                    .store(!self.typing_inputs.is_empty(), Ordering::SeqCst);
            }
            Message::ChooseOutDir => {
                let mut picker = FolderPicker::new()
                    .title("Export folder")
                    .location(PickerLocation::Computer);
                if let Some(dir) = picker_folder(Some(self.current_out_dir()), &FOLDERID_Videos) {
                    picker = picker.folder(dir);
                }
                let accepted = picker.request(context, |result| {
                    Message::OutDirPicked(result.map_err(|error| error.to_string()))
                });
                if !accepted {
                    self.error = Some(UiError::new(
                        "The picker is busy",
                        "Try again.",
                        String::new(),
                    ));
                }
            }
            Message::OutDirPicked(Ok(Some(dir))) => {
                if self.project.export.out_dir.as_ref() != Some(&dir) {
                    let before = self.edit_snapshot();
                    self.project.export.out_dir = Some(dir);
                    self.record_history(before);
                    self.after_project_change(context);
                }
            }
            Message::OutDirPicked(Ok(None)) => {}
            Message::OutDirPicked(Err(error)) => {
                self.error = Some(UiError::new(
                    "Couldn't open the picker",
                    "Try again.",
                    error,
                ));
            }

            // ---- Song and yt-dlp tools -------------------------------------
            Message::Stream(message) => self.on_stream(message, context),
            Message::YouTubeOpen => self.open_youtube(),
            Message::YouTubeLink(text) => {
                if let Some(link) = &mut self.add_media.link {
                    *link = text;
                }
            }
            Message::YouTubeClosed(add) => self.close_youtube(add, context),
            Message::SongRetry => self.retry_song(context),
            Message::SongFetch => {
                if self.song_fetch.is_some() || self.tools_job.is_some() {
                    return;
                }
                let url = self.song_url.trim().to_string();
                if let Err(message) = borncut_core::music::validate_youtube_url(&url) {
                    self.add_media.error = Some(add_media::SongError {
                        message: message.to_string(),
                        needs_tools: false,
                    });
                    return;
                }
                let Some(ffmpeg) = self.ffmpeg.clone() else {
                    self.error = Some(UiError::new(
                        "FFmpeg is missing",
                        "Place ffmpeg.exe next to BornCut.exe or on PATH.",
                        String::new(),
                    ));
                    return;
                };
                let app_dir = std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_path_buf));
                let (Some(ytdlp), Some(qjs)) = (
                    find_ytdlp(app_dir.as_deref()),
                    find_ytdlp(app_dir.as_deref())
                        .and_then(|found| find_qjs(app_dir.as_deref(), &found)),
                ) else {
                    self.add_media.error = Some(add_media::SongError {
                        message: "yt-dlp is missing".to_string(),
                        needs_tools: true,
                    });
                    return;
                };
                let cancel = CancelFlag::new();
                self.song_revision = self.song_revision.wrapping_add(1);
                let revision = self.song_revision;
                self.song_cancel = Some(cancel.clone());
                self.song_fetch = Some(SongFetchState {
                    revision,
                    previous_song: self.project.music.clone(),
                    phase: "Finding song".to_string(),
                    percent: None,
                    cancelling: false,
                });
                self.notice = None;
                let request = FetchRequest {
                    ytdlp,
                    qjs,
                    ffmpeg,
                    music_dir: music_dir(),
                    url,
                };
                let completion = context.completion();
                self.song_worker = Some(spawn_worker(move || {
                    let progress_completion = completion.clone();
                    let result = fetch_song(&request, &cancel, |progress| {
                        let _ = progress_completion.clone().complete(Message::SongProgress {
                            revision,
                            phase: progress.phase.label().to_string(),
                            percent: progress.percent,
                        });
                    });
                    let _ = completion.complete(Message::SongDone(revision, result));
                }));
            }
            Message::SongCancel => self.cancel_song_fetch(),
            Message::SongProgress {
                revision,
                phase,
                percent,
            } => {
                if let Some(fetch) = &mut self.song_fetch
                    && fetch.revision == revision
                    && !fetch.cancelling
                {
                    fetch.phase = phase;
                    fetch.percent = percent;
                }
            }
            Message::SongDone(revision, result) => {
                if self
                    .song_fetch
                    .as_ref()
                    .is_none_or(|fetch| fetch.revision != revision)
                {
                    return;
                }
                let fetch = self.song_fetch.take().expect("matching song fetch");
                self.song_cancel = None;
                self.song_worker = None;
                if fetch.cancelling
                    || revision != self.song_revision
                    || fetch.previous_song != self.project.music
                {
                    return;
                }
                self.song_revision = self.song_revision.wrapping_add(1);
                match result {
                    Ok(song) => {
                        let before = self.edit_snapshot();
                        self.project.beat_grid = None;
                        self.project.music = Some(MusicRef {
                            path: song.path,
                            title: song.title.clone(),
                            duration: song.duration,
                            offset: 0.0,
                            source_url: Some(song.source_url.clone()),
                            end: None,
                            beat_markers: Vec::new(),
                        });
                        if let Some(music) = self.project.music.as_mut() {
                            normalize_song_markers(music);
                        }
                        self.song_trimmer.close();
                        self.timeline.selected_song_marker = None;
                        self.record_history(before);
                        self.song_url.clear();
                        self.add_media.error = None;
                        self.show_panel(panel::Panel::Song);
                        self.invalidate_timeline_playback(context);
                        self.schedule_media_refresh(context);
                        self.after_project_change(context);
                    }
                    Err(error) => self.add_media.error = add_media::fetch_failure(&error),
                }
            }
            Message::SongRemove => {
                self.song_revision = self.song_revision.wrapping_add(1);
                self.cancel_song_fetch();
                let before = self.edit_snapshot();
                if self.project.music.take().is_some() {
                    self.project.beat_grid = None;
                    self.timeline.selected_song_marker = None;
                    self.timeline.last_song_press = None;
                    self.record_history(before);
                    self.notice = None;
                    self.invalidate_timeline_playback(context);
                    self.schedule_media_refresh(context);
                    self.after_project_change(context);
                }
            }
            Message::ToolsGet => {
                if self.tools_job.is_some() || self.song_fetch.is_some() {
                    return;
                }
                let cancel = CancelFlag::new();
                self.add_media.error = None;
                self.tools_cancel = Some(cancel.clone());
                self.tools_job = Some(BusyProgress {
                    label: "Checking releases…".to_string(),
                    percent: None,
                });
                self.notice = None;
                self.tools_run += 1;
                let run = self.tools_run;
                let completion = context.completion();
                let dir = local_data_dir();
                self.tools_worker = Some(spawn_worker(move || {
                    let progress_completion = completion.clone();
                    let result = install_tools(&dir, &cancel, &mut |progress| {
                        let _ = progress_completion
                            .clone()
                            .complete(Message::ToolsProgress {
                                run,
                                stage: progress.stage.to_string(),
                                percent: progress.percent,
                            });
                    });
                    let _ = completion.complete(Message::ToolsDone(run, result));
                }));
            }
            Message::ToolsCancel => {
                let cancel = self.tools_cancel.clone();
                self.cancel_tools(cancel.as_ref());
                if let Some(job) = &mut self.tools_job {
                    job.label = "Cancelling…".to_string();
                }
            }
            Message::ToolsProgress {
                run,
                stage,
                percent,
            } => {
                if run != self.tools_run {
                    return;
                }
                if let Some(job) = &mut self.tools_job {
                    job.label = stage;
                    job.percent = percent;
                }
            }
            Message::ToolsDone(run, result) => {
                if run != self.tools_run {
                    return;
                }
                self.tools_job = None;
                self.tools_cancel = None;
                self.tools_worker = None;
                match result {
                    Ok(_) => {
                        self.stream_tools_done(None, context);
                        if std::mem::take(&mut self.add_media.fetch_after_tools) {
                            self.update(Message::SongFetch, context);
                        }
                    }
                    Err(error) if error.cancelled => {}
                    Err(error) if self.stream_tools_done(Some(&error.message), context) => {}
                    Err(error) => {
                        self.add_media.fetch_after_tools = false;
                        self.add_media.error = Some(add_media::SongError {
                            message: format!("Couldn't download yt-dlp: {}", error.message),
                            needs_tools: true,
                        });
                    }
                }
            }
            Message::NoticeClosed => self.notice = None,
            Message::NoticeAction(action) => self.run_notice_action(action, context),

            // ---- Export run ------------------------------------------------
            Message::ExportStart => self.start_export(context),
            Message::ExportCancel => {
                self.pending_export = None;
                self.export.cancel();
            }
            Message::ExportChecked {
                check,
                song_missing,
                missing,
            } => {
                if check == self.export_check
                    && let Some(snapshot) = self.pending_export.take()
                {
                    self.on_export_checked(snapshot, song_missing, missing, context);
                }
            }
            Message::SongProbed {
                revision,
                path,
                duration,
            } => self.on_song_probed(revision, path, duration, context),
            Message::Routed(epoch, routed) => {
                if epoch == self.epoch && !matches!(self.screen, Screen::Home) {
                    self.add_routed(routed, context);
                }
            }
            Message::PrepMissing(generation, sources) => {
                if prep::belongs_to_run(self.prep.as_ref().map(|run| run.generation), generation) {
                    self.prep_failed.extend(sources);
                }
            }
            Message::ClipDetails(id) => self.show_clip_details(&id),
            Message::ExportDetails => self.show_export_details(),
            Message::ExportEvent(run, event) => {
                if self.export.on_event(run, event)
                    && let Some(worker) = self.export_worker.take()
                {
                    // The worker sent its last message and is returning.
                    detach_workers(vec![worker]);
                }
            }
            Message::ExportDismiss => self.export.dismiss(),
            Message::ExportRetry => {
                if self.pending_export.is_none()
                    && let Some(run) = self.export.retry()
                {
                    self.spawn_export(run, context);
                }
            }
            Message::ExportOpenFolder => {
                if let Some(dir) = self.export.out_dir()
                    && let Err(error) = open_with_shell(&dir)
                {
                    self.error = Some(UiError::new(
                        "Couldn't open the folder",
                        "Open it in Explorer.",
                        error,
                    ));
                }
            }
            Message::CloseExport(choice) => self.answer_close_export(choice, context),
            Message::CloseAfterDialog => {
                self.close_later = None;
                self.request_leave(Leave::Close, context);
            }
        }
    }
}

/// A background job: its thread, and the processes that thread's job started.
struct Worker {
    handle: thread::JoinHandle<()>,
    procs: borncut_core::ProcScope,
}

/// Runs `body` on a new thread that belongs to its own process scope. Every FFmpeg or yt-dlp
/// process the job starts is registered there, so ending the job ends only its own processes.
fn spawn_worker(body: impl FnOnce() + Send + 'static) -> Worker {
    let procs = borncut_core::ProcScope::new();
    let scope = procs.clone();
    let handle = thread::spawn(move || {
        let _scope = scope.enter();
        body();
    });
    Worker { handle, procs }
}

/// Closing waits at most this long in total for all background jobs together.
const CLOSE_BUDGET: Duration = Duration::from_secs(3);
/// Jobs still running at this point have their own processes ended; the rest of the budget
/// lets their threads return.
const CLOSE_KILL_AFTER: Duration = Duration::from_millis(2500);

/// Waits for `workers` to finish, sharing one budget between them. A job still running at the
/// budget has its own processes ended, and its thread is left to return on its own.
fn close_workers(workers: Vec<Worker>) {
    let started = Instant::now();
    let kill_at = started + CLOSE_KILL_AFTER;
    let end = started + CLOSE_BUDGET;
    let mut pending = workers;
    loop {
        pending.retain(|worker| !worker.handle.is_finished());
        if pending.is_empty() || Instant::now() >= kill_at {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if pending.is_empty() {
        return;
    }
    let ended: usize = pending.iter().map(|worker| worker.procs.terminate()).sum();
    while Instant::now() < end && pending.iter().any(|worker| !worker.handle.is_finished()) {
        thread::sleep(Duration::from_millis(10));
    }
    let stuck = pending
        .iter()
        .filter(|worker| !worker.handle.is_finished())
        .count();
    if stuck > 0 {
        eprintln!(
            "BornCut: {stuck} background job(s) did not stop within {} ms; ended {ended} job process group(s)",
            CLOSE_BUDGET.as_millis()
        );
    }
}

/// Stops jobs the app keeps running (a project switch, Home) without waiting on the UI thread.
/// A late result from them is ignored by its run number.
fn detach_workers(workers: Vec<Worker>) {
    if workers.is_empty() {
        return;
    }
    // If the reaper cannot start, the workers drop and their threads finish on their own.
    let _ = thread::Builder::new()
        .name("borncut-reaper".to_string())
        .spawn(move || close_workers(workers));
}

impl Drop for App {
    fn drop(&mut self) {
        // A crash or a Windows shutdown keeps the draft: edits are written as they happen, and
        // a clean exit writes once more.
        if self.draft_lock.is_some() {
            self.persist_draft();
        }
        // Signal every job first, then wait on one shared budget.
        let mut workers = self.signal_background_work();
        workers.extend(self.stop_export());
        workers.extend(self.home_worker.take());
        close_workers(workers);
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

impl App {
    fn current_out_dir(&self) -> PathBuf {
        self.project
            .export
            .out_dir
            .clone()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(default_output_dir)
    }

    /// Signals every background job to stop, clears the UI state they own, and takes their
    /// workers. Nothing waits here: the caller decides whether to wait (close) or detach.
    fn signal_background_work(&mut self) -> Vec<Worker> {
        self.pending_export = None;
        self.import = Default::default();
        self.scan = None;
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.cancel();
        }
        self.scan_run += 1;
        self.analyze = None;
        if let Some(cancel) = self.analyze_cancel.take() {
            cancel.cancel();
        }
        self.analyze_run += 1;
        self.song_revision = self.song_revision.wrapping_add(1);
        self.song_url.clear();
        self.add_media = Default::default();
        if let Some(cancel) = self.song_cancel.take() {
            cancel.cancel();
        }
        self.song_fetch = None;
        if let Some(cancel) = self.tools_cancel.take() {
            cancel.cancel();
        }
        self.tools_run += 1;
        self.tools_job = None;
        self.pause_prep();
        self.beat_sync.cancel();
        self.timeline.drag = None;
        self.timeline.clear_zoom_lock();
        self.stop_timeline_playback();
        self.reset_timeline_media();
        self.preview.stop();
        self.selected_shot = None;
        self.pause_scrub_backfill();
        let stream = self.stream.stop();
        [
            self.scan_worker.take(),
            self.analyze_worker.take(),
            self.song_worker.take(),
            self.song_probe.take().map(|(_, _, worker)| worker),
            self.beat_worker.take(),
            self.warm.stop(),
            self.tools_worker.take(),
            self.prep.take().map(|run| run.worker),
            self.scrub_backfill.take().map(|(_, worker)| worker),
        ]
        .into_iter()
        .flatten()
        .chain(stream)
        .collect()
    }

    /// Cancels a running export and takes its worker. Only closing the app does this: leaving a
    /// project keeps it running.
    fn stop_export(&mut self) -> Option<Worker> {
        self.export.cancel();
        self.export_worker.take()
    }

    /// Reads the song's length on a worker; [`App::on_song_probed`] takes the result.
    fn set_song_file(&mut self, path: PathBuf, context: &ComponentContext<Self>) {
        if self.song_probe.as_ref().is_some_and(|(revision, pending, _)| {
            *revision == self.song_revision && pending == &path
        }) {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.error = Some(UiError::new(
                "FFmpeg is missing",
                "Place ffmpeg.exe next to BornCut.exe or on PATH.",
                String::new(),
            ));
            return;
        };
        self.song_revision = self.song_revision.wrapping_add(1);
        self.cancel_song_fetch();
        self.notice = None;
        let revision = self.song_revision;
        let pending_path = path.clone();
        let completion = context.completion();
        let worker = spawn_worker(move || {
            let duration = song_duration(&ffmpeg, &path);
            let _ = completion.complete(Message::SongProbed {
                revision,
                path,
                duration,
            });
        });
        if let Some((_, _, old)) = self.song_probe.replace((revision, pending_path, worker)) {
            detach_workers(vec![old]);
        }
    }

    fn on_song_probed(
        &mut self,
        revision: u64,
        path: PathBuf,
        duration: Option<f64>,
        context: &ComponentContext<Self>,
    ) {
        // Another song, a removal or another project came first.
        if self.song_probe.as_ref().is_some_and(|(id, _, _)| *id == revision) {
            self.song_probe = None;
        }
        if revision != self.song_revision {
            return;
        }
        let Some(duration) = duration else {
            self.notice = Some(Notice::error(
                "Couldn't read this song",
                "Choose an MP3, M4A, WAV or other audio file.",
                format!("FFmpeg could not read {}", path.display()),
            ));
            return;
        };
        let before = self.edit_snapshot();
        let title = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Song".to_string());
        let song = MusicRef {
            path,
            title,
            duration,
            offset: 0.0,
            source_url: None,
            end: None,
            beat_markers: Vec::new(),
        };
        add_media::replace_song(&mut self.project, song);
        self.add_media.error = None;
        if let Some(music) = self.project.music.as_mut() {
            normalize_song_markers(music);
        }
        self.song_trimmer.close();
        self.timeline.selected_song_marker = None;
        self.record_history(before);
        self.invalidate_timeline_playback(context);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    fn cancel_song_fetch(&mut self) {
        if let Some(cancel) = &self.song_cancel {
            cancel.cancel();
        }
        if let Some(fetch) = &mut self.song_fetch {
            fetch.cancelling = true;
        }
    }

    /// Replaces the whole project (open, new, scan). Clears undo, timeline interaction and thumbnails.
    fn replace_project(&mut self, project: Project, context: &ComponentContext<Self>) {
        self.beat_sync.cancel();
        self.pick.cancel();
        self.song_trimmer.close();
        self.project = project;
        self.shot_source_filter = None;
        self.shot_event_filter = shots::EventFilter::All;
        self.project.ensure_identity();
        if let Some(music) = self.project.music.as_mut() {
            normalize_song_markers(music);
        }
        self.epoch += 1;
        self.thumbs.clear();
        self.prep_failed.clear();
        self.history.clear();
        self.reset_history_coalesce();
        self.context_menu = None;
        self.selected_shot = None;
        self.selected_files.clear();
        self.files_anchor = None;
        self.selected_shots.clear();
        self.shots_anchor = None;
        self.last_list = None;
        let total = TimelineLayout::from_project(&self.project).duration();
        self.timeline.reset_for_project(total);
        self.stop_timeline_playback();
        self.reset_timeline_media();
        self.preview.stop();
        self.ensure_selected_shot(context);
        self.fill_shot_thumbs();
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    fn after_project_change(&mut self, context: &ComponentContext<Self>) {
        self.prune_selections();
        self.refresh_pick();
        self.clamp_selected_song_marker();
        if self.draft_lock.is_some() {
            self.autosave_timer = Some(context.set_timeout(AUTOSAVE_DELAY, Message::Autosave));
        }
        self.fill_shot_thumbs();
        self.name_after_game();
        self.start_analysis(context);
        if !self.import.gate {
            self.fill_prep_in_background(context);
        }
    }

    /// A project still called "Montage <today>" takes the game's name once a clip shows it.
    fn name_after_game(&mut self) {
        let today = home::today_label();
        if !session::is_generic_name(&self.project.name, &today) {
            return;
        }
        let Some(game) = self
            .project
            .files
            .iter()
            .map(|file| file.game)
            .find(|game| *game != GameId::Unknown)
        else {
            return;
        };
        self.project.name = session::auto_name(game.display_name(), &today, &self.taken_names());
    }

    /// Names of the other projects.
    fn taken_names(&self) -> Vec<String> {
        self.library
            .entries()
            .iter()
            .filter(|entry| entry.id != self.project.project_id)
            .map(|entry| entry.name.clone())
            .collect()
    }

    fn after_shots_replaced(&mut self, context: &ComponentContext<Self>) {
        self.sync_shot_selection();
        self.timeline.drag = None;
        self.timeline.clear_zoom_lock();
        self.timeline.clear_cancel_state();
        self.context_menu = None;
        self.timeline_clamp_playhead();
        self.invalidate_timeline_playback(context);
        if self.tab == Tab::Editor {
            self.ensure_selected_shot(context);
        }
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Writes the open project's draft and its Home entry. Nothing is written on Home or
    /// without an open draft, so a closed or unopened project is never recreated.
    fn persist_draft(&mut self) {
        self.autosave_timer = None;
        if matches!(self.screen, Screen::Home) || !self.keep_draft_lock() {
            return;
        }
        let _timed = self
            .trace
            .enabled()
            .then(|| Timed::start(Arc::clone(&self.trace), "persist_us"));
        let tab = tab_key(self.tab);
        let lock = self.draft_lock.as_ref().unwrap();
        if let Err(error) = self.library.write_open_project(lock, &mut self.project, tab, false)
            && self.keep_draft_lock()
        {
            self.error = Some(UiError::new(
                "Couldn't save the draft",
                "Check that BornCut can write to its data folder.",
                error,
            ));
        }
    }

    /// Refreshes the draft lock. When another window has taken the draft over, this one stops
    /// writing it and says so. False when there is no draft to write.
    fn keep_draft_lock(&mut self) -> bool {
        match self.draft_lock.as_ref().map(DraftLock::beat) {
            Some(Ok(())) => true,
            Some(Err(_)) => {
                self.draft_lock = None;
                self.autosave_timer = None;
                self.error = Some(opened_elsewhere("Changes here are no longer saved."));
                false
            }
            None => false,
        }
    }

    // ---- Projects: Home, drafts, and leaving the editor ----------------------

    /// Whether the editor holds changes a prompt must cover.
    fn is_dirty(&self) -> bool {
        let has_content = !self.project.files.is_empty()
            || !self.project.shots.is_empty()
            || self.project.music.is_some();
        session::is_dirty(self.saved_hash, self.project_hash(), has_content)
    }

    fn project_hash(&self) -> u64 {
        session::hash_text(&comparable_json(&self.project))
    }

    /// Goes to `leave` if nothing would be lost; otherwise opens the save prompt first. Home
    /// and a closed editor have nothing to lose.
    fn request_leave(&mut self, leave: Leave, context: &ComponentContext<Self>) {
        self.open_drops_changes = false;
        if leave == Leave::Close {
            self.pending_export = None;
        }
        // Every question shares one dialog, so one still up (or fading out after its answer)
        // would answer the next one with its own closing. Dismiss it and ask once it is gone.
        if leave == Leave::Close && self.dismiss_dialog() {
            self.close_later =
                Some(context.set_timeout(DIALOG_GONE, Message::CloseAfterDialog));
            return;
        }
        // The save question is already up.
        if leave == Leave::Close && self.prompt == Some(Leave::Close) {
            return;
        }
        // Closing with work running asks once. Only the confirmed close stops the work.
        if leave == Leave::Close && self.export.running() {
            // One question covers the export and unsaved changes.
            self.close_export = Some(self.draft_lock.is_some() && self.is_dirty());
            self.busy_prompt = false;
            self.prompt = None;
            return;
        }
        if leave == Leave::Close && self.busy_now() {
            self.busy_prompt = true;
            return;
        }
        if self.draft_lock.is_none() || !self.is_dirty() {
            self.perform_leave(leave, context);
        } else {
            self.prompt = Some(leave);
        }
    }

    /// Cancels a dialog that is not about closing. True when one was up.
    fn dismiss_dialog(&mut self) -> bool {
        let up = self.pick.open()
            || self.rename.is_some()
            || self.delete.is_some()
            || self.add_media.link.is_some()
            || self.stream.dialog_open()
            || self.timing.open;
        self.pick.cancel();
        self.rename = None;
        self.delete = None;
        self.add_media.link = None;
        detach_workers(self.stream.close_dialog());
        self.timing.open = false;
        up
    }

    fn perform_leave(&mut self, leave: Leave, context: &ComponentContext<Self>) {
        match leave {
            Leave::Home => self.go_home(context),
            Leave::NewProject => self.create_project(false, context),
            Leave::OpenFile => self.show_open_picker(context),
            Leave::Close => self.close_window_now(context),
        }
    }

    /// Stops the background work the editor started, so nothing outlives the project it belonged
    /// to. The app keeps running, so the workers are reaped off the UI thread; their late results
    /// are ignored by run number.
    fn stop_busy_work(&mut self) {
        let workers = self.signal_background_work();
        detach_workers(workers);
    }

    fn go_home(&mut self, context: &ComponentContext<Self>) {
        self.stop_busy_work();
        self.preview.stop();
        self.song_trimmer.close();
        self.persist_draft();
        self.draft_lock = None;
        self.prompt = None;
        self.screen = Screen::Home;
        self.error = None;
        // The editor's notices (for example "Analysis complete") belong to that project.
        self.notice = None;
        self.refresh_home(context);
    }

    fn show_open_picker(&mut self, context: &ComponentContext<Self>) {
        #[cfg(test)]
        if session_scenario::active() {
            return;
        }
        let mut picker = OpenFilePicker::new()
            .title("Open project")
            .filter_extensions("BornCut project", ["json"])
            .filter_all()
            .location(PickerLocation::Computer);
        if let Some(dir) = picker_folder(load_last_dir(), &FOLDERID_Documents) {
            picker = picker.folder(dir);
        }
        let accepted = picker.request(context, |result| {
            Message::ProjectPicked(result.map_err(|error| error.to_string()))
        });
        if !accepted {
            self.open_drops_changes = false;
            self.error = Some(UiError::new(
                "The picker is busy",
                "Try again.",
                String::new(),
            ));
        }
    }

    /// Opens a saved project file. Its draft is the file's content, under the file's identity
    /// unless another draft already has that identity with different content.
    fn open_file(&mut self, path: PathBuf, context: &ComponentContext<Self>) {
        let drop_changes = std::mem::take(&mut self.open_drops_changes);
        match Project::load(&path) {
            Ok(mut project) => {
                let id = &project.project_id;
                if borncut_core::library::valid_id(id) && self.library.entry(id).is_none() {
                    // Another window may have imported it since we loaded the Home index.
                    if self.library.held_by_other(id, &self.token, now_secs()) {
                        self.report_open_elsewhere();
                        return;
                    }
                    if self.library.draft_path(id).is_file() {
                        self.library = Library::open(self.library.dir());
                    }
                }
                if project.export.out_dir.is_none() {
                    project.export.out_dir = load_export_preferences().0;
                }
                if let Some(parent) = path.parent() {
                    let _ = remember_last_dir(parent);
                }
                match self.library.import_file(&path, project) {
                    Ok(id) => {
                        self.enter_draft(&id, drop_changes, context);
                    }
                    Err(error) => {
                        self.error = Some(UiError::new(
                            "Couldn't open this project",
                            "Try again.",
                            error,
                        ));
                    }
                }
            }
            Err(error) => {
                self.error = Some(UiError::new(
                    "Couldn't open this project",
                    "Check that the file is a BornCut project.",
                    error,
                ));
            }
        }
    }

    /// Takes the draft for this window. Another live window holding it is reported, not shared.
    fn report_open_elsewhere(&mut self) {
        self.error = Some(UiError::new(
            "This project is open in another window",
            "Switch to that window, or open another project.",
            String::new(),
        ));
    }

    /// Opens a draft in the editor, whatever page it was saved on.
    fn enter_draft(
        &mut self,
        id: &str,
        discard_current: bool,
        context: &ComponentContext<Self>,
    ) -> bool {
        self.library.refresh();
        if self.library.entry(id).is_none() {
            self.error = Some(UiError::new(
                "Couldn't open this project",
                "It is no longer in the project list.",
                String::new(),
            ));
            return false;
        };
        // Dropping a lock removes its file, so the same draft keeps the one it has.
        let held = self.project.project_id == id && self.keep_draft_lock();
        let lock = if held {
            None
        } else {
            match self.library.lock(id, &self.token) {
                Ok(lock) => Some(lock),
                Err(_) => {
                    self.report_open_elsewhere();
                    return false;
                }
            }
        };
        let target_lock = lock.as_ref().or(self.draft_lock.as_ref()).unwrap();
        let mut project = match self.library.open_locked_draft(id, target_lock) {
            Ok(project) => project,
            Err(error) => {
                self.error = Some(UiError::new(
                    "Couldn't open this project",
                    "The draft could not be read.",
                    error,
                ));
                return false;
            }
        };
        project.ensure_identity();
        if discard_current && self.draft_lock.is_some() {
            let old = self.project.project_id.clone();
            if self.library.has_saved(&old) {
                if !self.revert_to_saved() {
                    return false;
                }
                if held {
                    project = self.project.clone();
                }
            } else if !held && !self.discard_draft() {
                return false;
            }
        }
        let saved_hash = self
            .library
            .read_saved(id)
            .ok()
            .map(|saved| session::hash_text(&comparable_json(&saved)));
        if lock.is_some() {
            self.draft_lock = lock;
        }
        self.stop_busy_work();
        self.notice = None;
        self.home_menu = None;
        self.autosave_timer = None;
        self.saved_hash = saved_hash;
        self.tab = Tab::Editor;
        self.screen = Screen::Main;
        self.error = None;
        self.replace_project(project, context);
        if matches!(self.screen, Screen::Main) {
            self.enter_tab(Tab::Editor, context);
        }
        true
    }

    /// Starts a new project with the default name, output folder and export settings.
    fn create_project(&mut self, discard_current: bool, context: &ComponentContext<Self>) {
        let taken: Vec<String> = self
            .library
            .entries()
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let today = home::today_label();
        let (saved_dir, saved_export) = load_export_preferences();
        let mut project = Project::default();
        if let Some(export) = saved_export {
            project.export = export;
        }
        project.export.out_dir = Some(saved_dir.unwrap_or_else(default_output_dir));
        project.name = session::auto_name("Montage", &today, &taken);
        project.ensure_identity();
        if let Err(error) = self.library.write_draft(&mut project, None, tab_key(Tab::Editor)) {
            self.error = Some(UiError::new(
                "Couldn't create the project",
                "Check that BornCut can write to its data folder.",
                error,
            ));
            return;
        }
        let id = &project.project_id;
        if !self.enter_draft(id, discard_current, context)
            && let Ok(lock) = self.library.lock(id, &self.token)
        {
            let _ = self.library.remove_open(id, &lock);
        }
    }

    fn home_name(&self, id: &str) -> String {
        self.library
            .entry(id)
            .map(|entry| entry.name.clone())
            .unwrap_or_default()
    }

    /// Reads the Home list on a worker thread. A newer request makes older results ignored.
    fn refresh_home(&mut self, context: &ComponentContext<Self>) {
        self.home_menu = None;
        self.library.refresh();
        self.home_generation += 1;
        let generation = self.home_generation;
        let entries = self.library.entries().to_vec();
        let dir = self.library.dir().to_path_buf();
        let token = self.token.clone();
        let ffmpeg = self.ffmpeg.clone();
        let completion = context.completion();
        if let Some(worker) = self.home_worker.take() {
            worker.procs.terminate();
        }
        self.home_worker = Some(spawn_worker(move || {
            let items = home::load_items(&dir, &entries, ffmpeg.as_deref(), &token, now_secs());
            let _ = completion.complete(Message::HomeLoaded { generation, items });
        }));
    }

    /// Save: keeps the project as the saved version in the library. Returns whether it did.
    fn save_project(&mut self, context: &ComponentContext<Self>) -> bool {
        if matches!(self.screen, Screen::Home) {
            return false;
        }
        if !self.keep_draft_lock() {
            self.error = Some(opened_elsewhere("Changes here are no longer saved."));
            return false;
        }
        self.project.ensure_identity();
        let lock = self.draft_lock.as_ref().unwrap();
        if let Err(error) =
            self.library.write_open_project(lock, &mut self.project, tab_key(self.tab), true)
        {
            if !self.keep_draft_lock() {
                return false;
            }
            self.error = Some(UiError::new(
                "Couldn't save the project",
                "Check that BornCut can write to its data folder.",
                error,
            ));
            return false;
        }
        self.saved_hash = Some(self.project_hash());
        self.error = None;
        self.autosave_timer = None;
        self.notice = Some(Notice::success("Saved", ""));
        self.saved_timer = Some(context.set_timeout(SAVED_SHOWN, Message::SavedShown));
        true
    }

    fn answer_close_export(&mut self, choice: Option<Choice>, context: &ComponentContext<Self>) {
        let Some(dirty) = self.close_export.take() else {
            return;
        };
        let Some(choice) = choice else {
            return;
        };
        if dirty {
            self.prompt = Some(Leave::Close);
            self.answer_prompt(choice, context);
        } else {
            self.close_window_now(context);
        }
    }

    /// The prompt's answer. The plan comes from `session::plan`; this only runs it.
    fn answer_prompt(&mut self, choice: Choice, context: &ComponentContext<Self>) {
        let Some(leave) = self.prompt.take() else {
            return;
        };
        if session::waits_for_file(choice, leave) {
            self.open_drops_changes = true;
            self.show_open_picker(context);
            return;
        }
        if choice == Choice::DontSave && leave == Leave::NewProject {
            self.create_project(true, context);
            return;
        }
        let saved = self.library.has_saved(&self.project.project_id);
        let plan = session::plan(choice, saved);
        let succeeded = match plan {
            Plan::Stay => false,
            Plan::Save => self.save_project(context),
            Plan::Revert => self.revert_to_saved(),
            Plan::Discard => self.discard_draft(),
        };
        if let Some(next) = session::after(plan, leave, succeeded) {
            self.perform_leave(next, context);
        }
    }

    /// Removes the draft of a project that was never saved. Only BornCut's own draft goes.
    fn discard_draft(&mut self) -> bool {
        let id = self.project.project_id.clone();
        let Some(lock) = self.draft_lock.as_ref() else {
            return false;
        };
        match self.library.remove_open(&id, lock) {
            Ok(()) => {
                self.draft_lock = None;
                self.autosave_timer = None;
                true
            }
            Err(error) => {
                self.error = Some(UiError::new(
                    "Couldn't discard the draft",
                    "Try again.",
                    error,
                ));
                false
            }
        }
    }

    /// Puts the saved version over the draft: the changes since the last save go.
    fn revert_to_saved(&mut self) -> bool {
        match self.library.read_saved(&self.project.project_id) {
            Ok(mut saved) => {
                saved.project_id = self.project.project_id.clone();
                // The name is library metadata (see `comparable_json`): a revert keeps it.
                saved.name = self.project.name.clone();
                let Some(lock) = self.draft_lock.as_ref() else {
                    return false;
                };
                if let Err(error) =
                    self.library.write_open_project(lock, &mut saved, tab_key(self.tab), false)
                {
                    self.error = Some(UiError::new(
                        "Couldn't save the draft",
                        "Check that BornCut can write to its data folder.",
                        error,
                    ));
                    return false;
                }
                self.autosave_timer = None;
                self.project = saved;
                self.saved_hash = Some(self.project_hash());
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(UiError::new(
                    "Couldn't read the saved project",
                    "Choose Save to replace it.",
                    error,
                ));
                false
            }
        }
    }

    /// Closes the window once the editor's work is settled (see `close_window_now`).
    fn close_window_now(&mut self, context: &ComponentContext<Self>) {
        // Waited for here, on one shared budget, so that no export is left half written.
        let mut workers = self.signal_background_work();
        workers.extend(self.stop_export());
        workers.extend(self.home_worker.take());
        close_workers(workers);
        self.preview.stop();
        self.persist_draft();
        self.draft_lock = None;
        if !close_guard::close_now() {
            let _ = context.close_window();
        }
    }

    /// Whether scanning, analysis, export, song fetch or a tool install is still running.
    fn busy_now(&self) -> bool {
        [
            &self.scan_worker,
            &self.analyze_worker,
            &self.song_worker,
            &self.tools_worker,
        ]
        .iter()
        .filter_map(|worker| worker.as_ref())
        .chain(self.stream.running())
        .any(|worker| !worker.handle.is_finished())
    }

    /// The project's name as Home, the header and the prompt all show it.
    fn display_name(&self) -> String {
        borncut_core::library::display_name(&self.project.name, None)
    }

    /// The one dialog of the projects flow: the save prompt, Rename, or Delete.
    fn app_dialog(&self, context: &mut ViewContext<Self>) -> ContentDialog {
        #[derive(Clone, Copy)]
        enum Kind {
            CloseExport(bool),
            Busy,
            Prompt,
            Rename,
            Delete,
            Timing,
            YouTube,
            Stream,
            Pick,
            Closed,
        }
        let kind = if let Some(dirty) = self.close_export {
            Kind::CloseExport(dirty)
        } else if self.busy_prompt {
            Kind::Busy
        } else if self.prompt.is_some() {
            Kind::Prompt
        } else if self.rename.is_some() {
            Kind::Rename
        } else if self.delete.is_some() {
            Kind::Delete
        } else if self.add_media.link.is_some() {
            Kind::YouTube
        } else if self.stream.dialog_open() {
            Kind::Stream
        } else if self.pick.open() {
            Kind::Pick
        } else if self.timing.open {
            Kind::Timing
        } else {
            Kind::Closed
        };
        let dialog = ContentDialog::new().is_open(!matches!(kind, Kind::Closed));
        match kind {
            // As in the save prompt, a question with nothing under it goes in the middle.
            Kind::CloseExport(false) => dialog
                .content(
                    TextBlock::new()
                        .text("Stop the export and close?")
                        .font_size(20.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text_wrapping(TextWrapping::Wrap)
                        .margin(Thickness::new(0.0, 14.0, 0.0, 0.0)),
                )
                .primary_button_text("Stop and close")
                .close_button_text("Keep exporting")
                .on_closed(context.callback(|result: ContentDialogResult| {
                    Message::CloseExport(
                        (result == ContentDialogResult::Primary).then_some(Choice::DontSave),
                    )
                })),
            Kind::CloseExport(true) => dialog
                .title("Stop the export and close?")
                .content(
                    TextBlock::new()
                        .text(format!("Save changes to \"{}\"?", self.display_name()))
                        .font_size(14.0)
                        .text_wrapping(TextWrapping::Wrap),
                )
                .primary_button_text("Save and close")
                .default_button(ContentDialogButton::Primary)
                .secondary_button_text("Don't Save")
                .close_button_text("Keep exporting")
                .on_closed(context.callback(|result: ContentDialogResult| {
                    Message::CloseExport(match result {
                        ContentDialogResult::Primary => Some(Choice::Save),
                        ContentDialogResult::Secondary => Some(Choice::DontSave),
                        _ => None,
                    })
                })),
            Kind::Pick => dialog
                .title("Pick best")
                .primary_button_text("Pick")
                .default_button(ContentDialogButton::Primary)
                .close_button_text("Cancel")
                .content(self.pick_form(context))
                .on_closed(context.callback(|result: ContentDialogResult| {
                    Message::PickClosed(result == ContentDialogResult::Primary)
                })),
            Kind::Busy => dialog
                .title("Stop the running work and close?")
                .primary_button_text("Stop and close")
                .close_button_text("Cancel")
                .on_closed(context.callback(|result: ContentDialogResult| match result {
                    ContentDialogResult::Primary => Message::BusyStop,
                    _ => Message::BusyCancel,
                })),
            Kind::Prompt => dialog
                // The dialog has a minimum height, so the question sits in the middle of it: a title
                // alone would leave an empty block under it.
                .content(
                    TextBlock::new()
                        .text(format!("Save changes to \"{}\"?", self.display_name()))
                        .font_size(20.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text_wrapping(TextWrapping::Wrap)
                        .margin(Thickness::new(0.0, 14.0, 0.0, 0.0)),
                )
                .primary_button_text("Save")
                .default_button(ContentDialogButton::Primary)
                .secondary_button_text("Don't Save")
                .close_button_text("Cancel")
                .on_closed(context.callback(|result: ContentDialogResult| {
                    Message::PromptAnswer(match result {
                        ContentDialogResult::Primary => Choice::Save,
                        ContentDialogResult::Secondary => Choice::DontSave,
                        _ => Choice::Cancel,
                    })
                })),
            Kind::Rename => {
                let value = self
                    .rename
                    .as_ref()
                    .map(|(_, text)| text.clone())
                    .unwrap_or_default();
                dialog
                    .title("Rename project")
                    .primary_button_text("Rename")
                    .close_button_text("Cancel")
                    .content(TextBox::new().text(value).on_text_changed(context.callback(
                        |text: std::rc::Rc<str>| Message::RenameText(text.to_string()),
                    )))
                    .on_closed(context.callback(|result: ContentDialogResult| match result {
                        ContentDialogResult::Primary => Message::RenameConfirm,
                        _ => Message::RenameCancel,
                    }))
            }
            Kind::Delete => {
                let name = self
                    .delete
                    .as_ref()
                    .map(|(_, name)| name.clone())
                    .unwrap_or_default();
                dialog
                    .title(format!("Delete \"{name}\"?"))
                    .primary_button_text("Delete")
                    .close_button_text("Cancel")
                    .content(
                        TextBlock::new()
                            .text("Your videos and any saved project file stay where they are.")
                            .font_size(14.0),
                    )
                    .on_closed(context.callback(|result: ContentDialogResult| match result {
                        ContentDialogResult::Primary => Message::DeleteConfirm,
                        _ => Message::DeleteCancel,
                    }))
            }
            Kind::YouTube => self.youtube_dialog(dialog, context),
            Kind::Stream => self.stream_dialog(dialog, context),
            Kind::Timing => {
                let dialog = dialog
                    .title("Shot timing")
                    .close_button_text("Close")
                    .content(self.timing_form(context))
                    .on_closed(context.callback(|result: ContentDialogResult| {
                        Message::TimingClosed(matches!(result, ContentDialogResult::Primary))
                    }));
                if matches!(self.screen, Screen::Main) {
                    dialog.primary_button_text("Apply to this project")
                } else {
                    dialog
                }
            }
            Kind::Closed => dialog.on_closed(context.callback(|_: ContentDialogResult| {
                Message::RenameCancel
            })),
        }
    }

    // ---- Thumbnails -----------------------------------------------------

    // ---- Notices ---------------------------------------------------------

    fn run_notice_action(&mut self, action: NoticeAction, context: &ComponentContext<Self>) {
        match action {
            NoticeAction::RefetchSong => {
                if let Some(song) = &self.project.music
                    && let Some(url) = &song.source_url
                {
                    self.song_url = url.clone();
                    self.retry_song(context);
                }
            }
        }
    }

    // ---- Export run ------------------------------------------------------

    fn planned_task_count(&self) -> usize {
        let montages = build_montages(
            &self.project,
            MontageMode::All,
            self.project.export.single_game,
        );
        let render_tasks = planned_jobs(
            std::path::Path::new("ffmpeg"),
            borncut_core::Encoder::X264,
            &self.project,
            std::path::Path::new(""),
            None,
        )
        .len();
        render_tasks
            + if self.project.export.timeline {
                montages.len()
            } else {
                0
            }
    }

    fn start_export(&mut self, context: &ComponentContext<Self>) {
        if !matches!(self.screen, Screen::Main)
            || self.export.running()
            || self.pending_export.is_some()
        {
            return;
        }
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.error = Some(UiError::new(
                "FFmpeg is missing",
                "Place ffmpeg.exe next to BornCut.exe or on PATH.",
                String::new(),
            ));
            return;
        };
        let export = &self.project.export;
        if !Platform::ALL
            .iter()
            .any(|platform| export.platform_enabled(*platform))
            && !export.discord
            && !export.timeline
        {
            self.notice = Some(Notice::warning(
                "No outputs selected",
                "Choose at least one output.",
            ));
            return;
        }
        if self.planned_task_count() == 0 {
            self.notice = Some(Notice::warning(
                "Nothing to export",
                "Enable shots and choose at least one output.",
            ));
            return;
        }
        self.export_check = self.export_check.wrapping_add(1);
        let check = self.export_check;
        let song = self.project.music.as_ref().map(|song| song.path.clone());
        let sources: Vec<PathBuf> = self
            .project
            .included_shots()
            .iter()
            .filter_map(|shot| self.project.file(&shot.source))
            .map(|file| file.path.clone())
            .collect();
        let out_dir = self.current_out_dir();
        let mut project = self.project.clone();
        project.export.out_dir = Some(out_dir.clone());
        self.pending_export = Some(export_job::Snapshot {
            name: self.display_name(),
            project,
            out_dir,
            ffmpeg,
        });
        let completion = context.completion();
        thread::spawn(move || {
            let (song_missing, missing) = missing_inputs(song.as_deref(), sources);
            let _ = completion.complete(Message::ExportChecked {
                check,
                song_missing,
                missing,
            });
        });
    }

    fn on_export_checked(
        &mut self,
        snapshot: export_job::Snapshot,
        song_missing: bool,
        missing: Vec<String>,
        context: &ComponentContext<Self>,
    ) {
        if song_missing && let Some(song) = &snapshot.project.music {
            let message = if song.source_url.is_some() {
                "Fetch the song again or remove it."
            } else {
                "Choose the song file again or remove it."
            };
            self.notice = Some(Notice::error(
                "Song file is missing",
                message,
                song.path.display().to_string(),
            ));
            return;
        }
        if !missing.is_empty() {
            self.notice = Some(Notice::error(
                "A source file is missing",
                "Restore the file or disable its shots.",
                missing.join("\n"),
            ));
            return;
        }
        let _ = fs::create_dir_all(&snapshot.out_dir);
        let _ = remember_export_preferences(&snapshot.out_dir, &snapshot.project.export);
        self.notice = None;
        self.error = None;
        if let Some(run) = self.export.start(snapshot) {
            self.spawn_export(run, context);
            self.go_to(Tab::Editor, context);
        }
    }

    fn spawn_export(&mut self, run: export_job::Run, context: &ComponentContext<Self>) {
        let completion = context.completion();
        self.export_worker = Some(spawn_worker(move || {
            let (id, report) = (run.run, completion.clone());
            guard_export(
                move || export_worker(run, completion),
                |event| {
                    let _ = report.clone().complete(Message::ExportEvent(id, event));
                },
            );
        }));
    }
}

// ---------------------------------------------------------------------------
// Workers
// ---------------------------------------------------------------------------

/// Whether the song file is gone, and which source files are, each once and sorted.
fn missing_inputs(song: Option<&Path>, sources: Vec<PathBuf>) -> (bool, Vec<String>) {
    let mut missing: Vec<String> = sources
        .iter()
        .filter(|path| !path.is_file())
        .map(|path| path.display().to_string())
        .collect();
    missing.sort();
    missing.dedup();
    (song.is_some_and(|path| !path.is_file()), missing)
}

/// A panic in the export ends the run as failed instead of leaving it running.
fn guard_export(body: impl FnOnce(), mut emit: impl FnMut(ExportEvent)) {
    let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) else {
        return;
    };
    let details = panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    emit(ExportEvent::Failed {
        label: "Export".to_string(),
        message: "Export failed".to_string(),
        details,
    });
    emit(ExportEvent::Finished);
}

fn scan_worker(
    run: u64,
    mut project: Project,
    ffmpeg: PathBuf,
    inputs: Vec<PathBuf>,
    cancel: CancelFlag,
    completion: ComponentCompletion<Message>,
) {
    let progress_completion = completion.clone();
    let summary = scan_into(&mut project, &ffmpeg, &inputs, &cancel, |progress| {
        let _ = progress_completion.clone().complete(Message::ScanProgress {
            run,
            index: progress.index,
            total: progress.total,
            name: progress.name,
        });
    });
    let _ = completion.complete(Message::ScanDone {
        run,
        project,
        summary,
    });
}

fn analyze_worker(
    run: u64,
    mut project: Project,
    ffmpeg: PathBuf,
    cancel: CancelFlag,
    // True for a first import: nothing can be playing, so clips are prepared as they finish.
    ahead: bool,
    completion: ComponentCompletion<Message>,
) {
    let _ = TestProfile::new;
    let cache = DetectCache::default();
    let mut waiting: Vec<borncut_core::model::MediaFile> = if ahead {
        project
            .files
            .iter()
            .filter(|file| file.analyzed_by.is_none() && project.clip_checked(file))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let lookup = cache.clone();
    let next_ready = move || {
        let (at, shots) = waiting.iter().enumerate().find_map(|(at, file)| {
            let profile = borncut_core::detector_for(file.game)?;
            Some((at, lookup.load(profile, file)?.shots))
        })?;
        Some(prep::job_ahead(&waiting.remove(at), &shots))
    };
    let prep_cache = borncut_core::media_prep::PrepCache::from_env();
    let jobs = default_analyze_jobs();
    let mut summary = AnalyzeSummary::default();
    let tool = ffmpeg.clone();
    borncut_core::media_prep::prepare_while(&prep_cache, &tool, &cancel, next_ready, || {
    for game in GameId::ALL {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        if !project.files.iter().any(|file| file.game == game) {
            continue;
        }
        let Some(profile) = borncut_core::detector_for(game) else {
            continue;
        };
        let progress_completion = completion.clone();
        // Only whole-percent steps are sent: each one rebuilds the window.
        let mut shown = std::collections::HashMap::new();
        let result = analyze_project(
            &mut project,
            &ffmpeg,
            profile,
            &cancel,
            &mut |progress| {
                let percent = (progress.file_progress * 100.0).floor();
                if shown.insert(progress.file_name.clone(), percent as i64) != Some(percent as i64)
                {
                    let _ = progress_completion
                        .clone()
                        .complete(Message::AnalyzeProgress {
                            run,
                            name: progress.file_name.clone(),
                            percent,
                        });
                }
            },
            Some(&cache),
            jobs,
        );
        summary.failed.extend(result.failed);
        summary.cancelled |= result.cancelled;
    }
    });
    let _ = completion.complete(Message::AnalyzeDone {
        run,
        project,
        summary,
    });
}

fn export_worker(job: export_job::Run, completion: ComponentCompletion<Message>) {
    let export_job::Run {
        run,
        snapshot,
        cancel,
        skip,
    } = job;
    let (ffmpeg, out_dir) = (&snapshot.ffmpeg, &snapshot.out_dir);
    let emit = |event: ExportEvent| {
        let _ = completion
            .clone()
            .complete(Message::ExportEvent(run, event));
    };
    // One montage from every included shot, in timeline order. A mode stored by an older build is
    // ignored here; the saved project keeps its field untouched.
    let mut project = snapshot.project.clone();
    project.export.montage_mode = MontageMode::All;
    let encoder = detect_h264_encoder(ffmpeg);
    let app = project.export.timeline_app;
    let render_label = |job: &borncut_core::render::RenderJob| {
        output_file_name(&job.base_name, &job.kind)
    };
    let timeline_label = |_montage: &borncut_core::render::Montage| {
        format!(
            "{}_timeline.xml ({})",
            borncut_core::export_base_name(&project),
            app.display_name()
        )
    };
    let mut jobs = planned_jobs(ffmpeg, encoder, &project, out_dir, None);
    jobs.retain(|job| !skip.contains(&render_label(job)));
    let mut montages = if project.export.timeline {
        build_montages(&project, MontageMode::All, project.export.single_game)
    } else {
        Vec::new()
    };
    montages.retain(|montage| !skip.contains(&timeline_label(montage)));
    let total = jobs.len() + montages.len();
    let mut work: Vec<ExportJobWork> = jobs.iter().map(ExportJobWork::from_job).collect();
    work.extend(montages.iter().map(|_| ExportJobWork::timeline()));
    let clock = Instant::now();
    let mut estimator = ExportEstimator::new(work, 0.0);
    let mut index = 0usize;
    for (job_index, job) in jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            estimator.cancel(clock.elapsed().as_secs_f64());
            emit(ExportEvent::Cancelled);
            break;
        }
        index += 1;
        let label = render_label(job);
        emit(ExportEvent::Started { index, total });
        let progress_completion = completion.clone();
        let mut last_percent = -1.0_f64;
        let mut last_remaining: Option<String> = None;
        let outcome = render_output_tracked(job, &cancel, |event| {
            let now = clock.elapsed().as_secs_f64();
            estimator.on_event(job_index, event, now);
            let remaining = estimator.text(now);
            // Only the redraws the export already had: percent steps, plus a changed estimate.
            if event.percent != last_percent || remaining != last_remaining {
                last_percent = event.percent;
                last_remaining = remaining.clone();
                let _ = progress_completion.clone().complete(Message::ExportEvent(
                    run,
                    ExportEvent::Progress {
                        percent: event.percent,
                        remaining,
                    },
                ));
            }
        });
        estimator.job_finished(
            job_index,
            matches!(&outcome, RenderOutcome::Done { .. }),
            clock.elapsed().as_secs_f64(),
        );
        match outcome {
            RenderOutcome::Done { .. } => emit(ExportEvent::Done {
                label,
                vfr: Vec::new(),
            }),
            RenderOutcome::Cancelled => {
                estimator.cancel(clock.elapsed().as_secs_f64());
                emit(ExportEvent::Cancelled);
                break;
            }
            RenderOutcome::Failed { message, details } => {
                emit(ExportEvent::Failed {
                    label,
                    message,
                    details,
                });
            }
        }
    }
    {
        // A cancel after the last video still has to be reported before a timeline is skipped.
        for (offset, montage) in montages.iter().enumerate() {
            if cancel.is_cancelled() {
                estimator.cancel(clock.elapsed().as_secs_f64());
                emit(ExportEvent::Cancelled);
                break;
            }
            index += 1;
            let label = timeline_label(montage);
            emit(ExportEvent::Started { index, total });
            let job = TimelineJob {
                project: &project,
                montage,
                app,
                ffmpeg,
                out_dir,
                copy_media: project.export.copy_media,
                sequence_name: None,
            };
            let result = export_timeline(&job, &cancel, &mut |_| {});
            estimator.job_finished(
                jobs.len() + offset,
                result.is_ok(),
                clock.elapsed().as_secs_f64(),
            );
            match result {
                Ok(report) => emit(ExportEvent::Done {
                    label,
                    vfr: report.vfr_clips,
                }),
                Err(error) if error.cancelled => {
                    estimator.cancel(clock.elapsed().as_secs_f64());
                    emit(ExportEvent::Cancelled);
                    break;
                }
                Err(error) => {
                    emit(ExportEvent::Failed {
                        label,
                        message: error.message,
                        details: error.details,
                    });
                }
            }
        }
    }
    estimator.finish(clock.elapsed().as_secs_f64());
    emit(ExportEvent::Finished);
}

// ---------------------------------------------------------------------------
// Views shared by tabs (toolbar, footer, info bars, exporting, done)
// ---------------------------------------------------------------------------

impl App {
    /// Sets a shot's enabled state (the checkbox, or Shift+E on the selected shot) as one
    /// undoable edit. Several shots (a selection) change in one step.
    fn set_shots_enabled(
        &mut self,
        shot_ids: &[String],
        enabled: bool,
        context: &ComponentContext<Self>,
    ) {
        let targets: Vec<String> = shot_ids
            .iter()
            .filter(|id| {
                self.project
                    .shot(id)
                    .is_some_and(|shot| shot.enabled != enabled)
            })
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let before = self.edit_snapshot();
        for id in &targets {
            if let Some(shot) = self.project.shot_mut(id) {
                shot.enabled = enabled;
                shot.pick_unticked = false;
            }
        }
        self.record_history(before);
        self.invalidate_timeline_playback(context);
        self.timeline_clamp_playhead();
        if self.tab == Tab::Editor {
            self.ensure_selected_shot(context);
        }
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Sets the include box of these clips in one undo step.
    fn set_clips_checked(
        &mut self,
        ids: Vec<String>,
        enabled: bool,
        context: &ComponentContext<Self>,
    ) {
        if self.clips_locked()
            || !ids.iter().any(|id| {
                self.project
                    .file(id)
                    .is_some_and(|file| self.project.clip_checked(file) != enabled)
            })
        {
            return;
        }
        let before = self.edit_snapshot();
        self.project.set_clips_checked(&ids, enabled);
        self.record_history(before);
        self.invalidate_timeline_playback(context);
        self.timeline_clamp_playhead();
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Makes `id` the primary shot (preview and timeline) as a list click does.
    pub(crate) fn set_primary_shot(
        &mut self,
        id: Option<String>,
        context: &ComponentContext<Self>,
    ) {
        if id == self.selected_shot {
            return;
        }
        if id.is_none() {
            self.selected_shots.clear();
            self.shots_anchor = None;
        }
        self.selected_shot = id;
        match self.selected_shot.clone() {
            Some(shot_id) => self.select_shot_for_timeline(&shot_id, context),
            None => {
                self.timeline.drag = None;
                self.timeline.clear_zoom_lock();
                self.stop_timeline_playback();
                self.preview.stop();
            }
        }
    }

    /// Keeps one consistent shot selection: every selected id exists, the primary shot is
    /// inside the selection, and the anchor points at a selected shot.
    pub(crate) fn sync_shot_selection(&mut self) {
        self.selected_shots
            .retain(|id| self.project.shot(id).is_some());
        if self
            .selected_shot
            .as_ref()
            .is_none_or(|id| !self.selected_shots.contains(id))
        {
            self.selected_shot = self.selected_shots.last().cloned();
        }
        if self.selected_shots.is_empty() {
            self.selected_shot = None;
        }
        if self
            .shots_anchor
            .as_ref()
            .is_some_and(|id| !self.selected_shots.contains(id))
        {
            self.shots_anchor = self.selected_shot.clone();
        }
    }

    /// Ctrl+A: selects every row of the list that was used last.
    pub(crate) fn select_all_in_last_list(&mut self, context: &ComponentContext<Self>) {
        if self.tab != Tab::Editor {
            return;
        }
        match self.last_list {
            Some(selection::ListKind::Clips)
                if self.panel.is_showing(panel::Panel::Clips) && !self.clips_locked() =>
            {
                let order = self.clip_order();
                self.selected_files = order.clone();
                if self
                    .files_anchor
                    .as_ref()
                    .is_none_or(|anchor| !order.contains(anchor))
                {
                    self.files_anchor = order.first().cloned();
                }
            }
            Some(selection::ListKind::Shots)
                if self.panel.is_showing(panel::Panel::Shots) && !self.clips_locked() =>
            {
                let ids: Vec<String> = self
                    .visible_shots()
                    .map(|shot| shot.id.clone())
                    .collect();
                if ids.is_empty() {
                    return;
                }
                self.selected_shots = ids.clone();
                if self
                    .shots_anchor
                    .as_ref()
                    .is_none_or(|anchor| !ids.contains(anchor))
                {
                    self.shots_anchor = ids.first().cloned();
                }
                let primary = self
                    .selected_shot
                    .clone()
                    .filter(|id| ids.contains(id))
                    .or_else(|| ids.first().cloned());
                self.set_primary_shot(primary, context);
            }
            _ => {}
        }
    }

    /// Drops ids from both list selections that are no longer in the project or shown.
    pub(crate) fn prune_selections(&mut self) {
        let files = self.clip_order();
        self.selected_files.retain(|id| files.contains(id));
        if self
            .files_anchor
            .as_ref()
            .is_some_and(|id| !files.contains(id))
        {
            self.files_anchor = None;
        }
        let visible: Vec<String> = self
            .visible_shots()
            .map(|shot| shot.id.clone())
            .collect();
        self.selected_shots.retain(|id| visible.contains(id));
        if self
            .shots_anchor
            .as_ref()
            .is_some_and(|id| !visible.contains(id))
        {
            self.shots_anchor = None;
        }
        self.sync_shot_selection();
    }

    /// Removes the selected beat marker, if there is one. Returns whether one was removed.
    pub(crate) fn remove_selected_marker(&mut self, context: &ComponentContext<Self>) -> bool {
        let count = self
            .project
            .music
            .as_ref()
            .map_or(0, |music| music.beat_markers.len());
        match timeline::timeline_delete_target(self.timeline.selected_song_marker, count, false) {
            Some(timeline::TimelineDeleteTarget::SongMarker(_)) => {
                self.timeline_remove_marker_selected(context);
                true
            }
            _ => false,
        }
    }

    /// Removes/unchecks several shots from the timeline as one undo step.
    pub(crate) fn remove_shots_from_timeline(
        &mut self,
        shot_ids: Vec<String>,
        context: &ComponentContext<Self>,
    ) {
        let mut before = None;
        let mut changed = false;
        for id in &shot_ids {
            let included = self
                .project
                .shot(id)
                .is_some_and(|shot| self.project.shot_included(shot));
            if !included {
                continue;
            }
            if before.is_none() {
                before = Some(self.edit_snapshot());
            }
            if borncut_core::timeline_edit::remove_from_timeline(&mut self.project, id) {
                changed = true;
            }
        }
        if !changed {
            return;
        }
        if let Some(before) = before {
            self.record_history(before);
        }
        self.timeline_clamp_playhead();
        self.invalidate_timeline_playback(context);
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    /// Save a copy: asks where to put a project file (the menu and Ctrl+Shift+S).
    fn open_save_picker(&mut self, context: &ComponentContext<Self>) {
        let suggested = format!("{}.borncut.json", file_stem(&self.display_name()));
        let mut picker = SaveFilePicker::new()
            .title("Save a copy")
            .filter_extensions("BornCut project", ["json"])
            .suggested_name(suggested)
            .default_extension("json")
            .location(PickerLocation::Computer);
        if let Some(dir) = picker_folder(load_last_dir(), &FOLDERID_Documents) {
            picker = picker.folder(dir);
        }
        let accepted = picker.request(context, |result| {
            Message::ProjectSaved(result.map_err(|error| error.to_string()))
        });
        if !accepted {
            self.error = Some(UiError::new(
                "The picker is busy",
                "Try again.",
                String::new(),
            ));
        }
    }

    /// Moves to another page. Leaving the editor stops playback; the playhead, selection and
    /// zoom stay.
    fn go_to(&mut self, tab: Tab, context: &ComponentContext<Self>) {
        if self.tab == tab {
            return;
        }
        self.enter_tab(tab, context);
    }

    /// Switches the page now, without the loading screen, and sets the editor up when it is
    /// the one shown.
    fn enter_tab(&mut self, tab: Tab, context: &ComponentContext<Self>) {
        if self.tab != tab {
            self.song_trimmer.close();
            self.leave_shots();
            self.typing_inputs.clear();
            self.typing_flag.store(false, Ordering::SeqCst);
            self.tab = tab;
            self.error = None;
        }
        if tab == Tab::Editor {
            self.fill_prep_in_background(context);
            // Move the keyboard into the timeline after the page is drawn, so Space plays and
            // pauses instead of clicking.
            self.focus_canvas.set(true);
            if self.shot_source_filter.as_ref().is_some_and(|id| {
                !self
                    .project
                    .file(id)
                    .is_some_and(|file| self.project.clip_checked(file))
            }) {
                self.shot_source_filter = None;
            }
            self.ensure_selected_shot(context);
            if let Some(engine) = self.preview.montage() {
                engine.warmer().warm();
            }
            self.schedule_media_refresh(context);
        }
    }

    /// Clip edits are locked while the editor is not on screen.
    pub(crate) fn clips_locked(&self) -> bool {
        !matches!(self.screen, Screen::Main)
    }

    /// Clips in the order the Clips panel lists them: by game group, then project order.
    pub(crate) fn clip_order(&self) -> Vec<String> {
        GameId::ALL
            .iter()
            .flat_map(|game| {
                self.project
                    .files_in_game(*game)
                    .into_iter()
                    .map(|file| file.id.clone())
            })
            .collect()
    }

    /// Removes clips from the project with their shots and events. One undo step restores them,
    /// their shots, order, trims and the selection. Files on disk are never touched.
    pub(crate) fn remove_files(&mut self, file_ids: Vec<String>, context: &ComponentContext<Self>) {
        if self.clips_locked() {
            return;
        }
        // Undo restores the project and the selection as they were before this removal, so the
        // snapshot is taken before the rows being removed replace the selection.
        let before = self.edit_snapshot();
        let mut removed = 0;
        for id in &file_ids {
            if self.project.remove_file(id) {
                removed += 1;
            }
        }
        if removed == 0 {
            return;
        }
        self.record_history(before);
        self.selected_files.clear();
        self.files_anchor = None;
        self.focus_clips.set(true);
        self.stop_timeline_playback();
        self.preview.stop();
        self.reset_timeline_media();
        self.error = None;
        self.after_shots_replaced(context);
    }
}

impl App {
    /// Header: Home, the project name, then Save and Export.
    fn toolbar(&self, context: &mut ViewContext<Self>) -> View {
        // One name everywhere: the same as on the Home card and in the save prompt.
        let project_name = self.display_name();
        let home = Button::new()
            .style(ButtonStyle::Subtle)
            .width(36.0)
            .min_width(36.0)
            .padding(Thickness::uniform(0.0))
            .height(32.0)
            .content(FontIcon::new().glyph("\u{E80F}").font_size(16.0))
            .automation_name("Home")
            .on_click(context.callback(|()| Message::GoHome))
            .tooltip("Home");
        let title = Button::new()
            .style(ButtonStyle::Subtle)
            .content(
                TextBlock::new()
                    .text(project_name)
                    .font_size(15.0)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .vertical_alignment(VerticalAlignment::Center)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .max_width(420.0),
            )
            .automation_name("Rename project")
            .on_click(context.callback(|()| Message::RenameOpen));
        let mut actions: Vec<View> = Vec::new();
        if matches!(self.screen, Screen::Main) {
            if self.tab == Tab::Export {
                actions.push(
                    Button::new()
                        .style(ButtonStyle::Subtle)
                        .content("Back")
                        .automation_name("Back to editor")
                        .on_click(context.callback(|()| Message::TabSelected(Tab::Editor)))
                        .into(),
                );
            }
            actions.push(self.timing_button(context));
            actions.push(
                Button::new()
                    .content("Save")
                    .automation_name("Save project")
                    .on_click(context.callback(|()| Message::SaveCurrent))
                    .into(),
            );
            actions.push(
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .content(FontIcon::new().glyph("\u{E712}").font_size(14.0))
                    .automation_name("More save actions")
                    .menu(Menu::new(
                        vec![MenuItem::item("copy", "Save a copy\tCtrl+Shift+S")],
                        context.callback(|_: Key| Message::SaveCopy),
                    )),
            );
            let export = Button::new()
                .style(ButtonStyle::Accent)
                .content("Export")
                .min_width(96.0);
            actions.push(if self.tab == Tab::Export {
                export
                    .automation_name("Start export")
                    .is_enabled(self.ffmpeg.is_some() && !self.export.running())
                    .on_click(context.callback(|()| Message::ExportStart))
                    .into()
            } else {
                export
                    .automation_name("Export")
                    .on_click(context.callback(|()| Message::TabSelected(Tab::Export)))
                    .into()
            });
        }
        Border::new()
            .padding(Thickness::new(20.0, 4.0, 20.0, 8.0))
            .content(
                Grid::new()
                    .columns([GridLength::Auto, GridLength::Auto, GridLength::STAR, GridLength::Auto])
                    .column_spacing(8.0)
                    .children((
                        Border::new().grid_column(0).content(home),
                        title.grid_column(1),
                        Border::new()
                            .grid_column(2)
                            .horizontal_alignment(HorizontalAlignment::Left)
                            .vertical_alignment(VerticalAlignment::Center)
                            .content(if matches!(self.screen, Screen::Main) && self.tab == Tab::Editor {
                                self.add_media_button(context)
                            } else {
                                Border::new().into()
                            }),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .grid_column(3).children(actions),
                    )),
            )
            .into()
    }

}

// ---------------------------------------------------------------------------
// Shared view helpers
// ---------------------------------------------------------------------------

pub(crate) fn card(content: View) -> View {
    Border::new()
        .padding(Thickness::uniform(12.0))
        .corner_radius(CornerRadius::uniform(8.0))
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(Thickness::xy(0.0, 1.0))
        .content(content)
        .into()
}

pub(crate) fn error_view(error: &UiError, context: &mut ViewContext<App>) -> View {
    let bar = InfoBar::new()
        .is_open(true)
        .severity(InfoBarSeverity::Error)
        .title(error.title.clone())
        .message(error.message.clone())
        .is_closable(true)
        .on_closed(context.callback(|()| Message::DismissError));
    let mut parts: Vec<View> = vec![bar.into()];
    if let Some((label, action)) = &error.action {
        let action = *action;
        parts.push(
            Button::new()
                .content(label.clone())
                .automation_name(label.clone())
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_click(context.callback(move |()| Message::ErrorAction(action)))
                .into(),
        );
    }
    if !error.details.is_empty() {
        parts.push(
            Expander::new()
                .header("Details")
                .is_expanded(false)
                .content(
                    TextBlock::new()
                        .text(error.details.clone())
                        .font_size(12.0)
                        .opacity(0.78)
                        .text_wrapping(TextWrapping::Wrap)
                        .is_text_selection_enabled(true),
                )
                .into(),
        );
    }
    StackPanel::new().spacing(6.0).children(parts).into()
}

pub(crate) fn notice_view(notice: &Notice, context: &mut ViewContext<App>) -> View {
    let bar = InfoBar::new()
        .is_open(true)
        .severity(notice.severity)
        .title(notice.title.clone())
        .message(notice.message.clone())
        .is_closable(true)
        .on_closed(context.callback(|()| Message::NoticeClosed));
    let mut parts: Vec<View> = vec![bar.into()];
    if let Some((label, action)) = &notice.action {
        let label = label.clone();
        let action = *action;
        parts.push(
            Button::new()
                .content(label.clone())
                .automation_name(label)
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_click(context.callback(move |()| Message::NoticeAction(action)))
                .into(),
        );
    }
    if !notice.details.is_empty() {
        parts.push(
            Expander::new()
                .header("Details")
                .is_expanded(false)
                .content(
                    TextBlock::new()
                        .text(notice.details.clone())
                        .font_size(12.0)
                        .opacity(0.78)
                        .text_wrapping(TextWrapping::Wrap)
                        .is_text_selection_enabled(true),
                )
                .into(),
        );
    }
    StackPanel::new().spacing(6.0).children(parts).into()
}

pub(crate) fn fact_percent(percent: f64) -> String {
    format!("{}%", percent.round().clamp(0.0, 100.0) as i64)
}

fn dropped_paths(data: DroppedData) -> Message {
    match data {
        DroppedData::StorageItems(items) => {
            let paths: Vec<PathBuf> = items
                .into_iter()
                .map(|item| PathBuf::from(item.path))
                .collect();
            Message::Dropped(paths)
        }
        _ => Message::Dropped(Vec::new()),
    }
}

fn drag_active(kind: DragKind) -> Message {
    Message::DragActive(matches!(kind, DragKind::StorageItems))
}

fn asset_path(file: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("assets").join("brand").join(file));
        candidates.push(dir.join("../../../assets/brand").join(file));
    }
    // A release build must not carry the build folder's path.
    #[cfg(debug_assertions)]
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../assets/brand")
            .join(file),
    );
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .and_then(|path| std::path::absolute(path).ok())
}

fn open_with_shell(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW returned {}.", result as isize))
    }
}

fn parse_startup(args: impl Iterator<Item = std::ffi::OsString>) -> Startup {
    let mut project = None;
    let mut inputs = Vec::new();
    for arg in args {
        let text = arg.to_string_lossy();
        if text.starts_with("--") {
            continue;
        }
        let lower = text.to_ascii_lowercase();
        if project.is_none() && lower.ends_with(".json") {
            project = Some(PathBuf::from(arg));
        } else {
            inputs.push(PathBuf::from(arg));
        }
    }
    Startup { project, inputs }
}

fn queue_window_keys(
    context: &ComponentContext<App>,
    keys: &RoutedCallback<KeyEventInfo>,
) -> bool {
    let keys = keys.clone();
    let send = context.forward();
    context.run_window(move |window| {
        keys::install_window_keys(window.as_raw(), keys, send);
        Message::WindowKeysInstalled
    })
}

fn main() {
    if let Err(message) = borncut_core::guard::check_current() {
        eprintln!("{message}");
        std::process::exit(3);
    }
    let startup = parse_startup(std::env::args_os().skip(1));
    let result = windows_reactor::App::run_component::<App>(startup);
    keys::uninstall_window_keys();
    if let Err(error) = result {
        show_startup_failure(&error.to_string());
        std::process::exit(1);
    }
}

fn show_startup_failure(error: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let text = wide(&format!("BornCut couldn't start.\n\n{error}"));
    let title = wide("BornCut");
    // SAFETY: both strings are NUL terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// What a Save As picker result does. The picker lives on the user's desktop and is never
/// automated; tests call [`save_step`] with the results it would return.
#[derive(Debug, PartialEq)]
enum SaveStep {
    Cancelled,
    Saved(PathBuf),
    Failed(String),
}

/// Applies a picker result: cancel writes nothing, a picker error writes nothing, and a chosen
/// path is written through `write` (after the `.json` rule) and reported as saved or failed.
fn save_step(
    result: Result<Option<PathBuf>, String>,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> SaveStep {
    match result {
        Ok(None) => SaveStep::Cancelled,
        Err(error) => SaveStep::Failed(error),
        Ok(Some(path)) => {
            let path = with_project_extension(path);
            match write(&path) {
                Ok(()) => SaveStep::Saved(path),
                Err(error) => SaveStep::Failed(error),
            }
        }
    }
}

/// A project name as a file name.
fn file_stem(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Adds `.borncut.json` to a chosen name unless it already ends in `.json`.
fn with_project_extension(mut path: PathBuf) -> PathBuf {
    let ends_with_json = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase().ends_with(".json"))
        .unwrap_or(false);
    if !ends_with_json {
        path.set_extension("borncut.json");
    }
    path
}
/// The project as compared for "unsaved changes". The draft's identity is BornCut's own and the
/// output folder falls back to the saved preference when a file has none, so both are filled the
/// same way on each side; anything the user changed still differs.
fn comparable_json(project: &Project) -> String {
    let mut copy = project.clone();
    copy.project_id.clear();
    // Analysis bookkeeping (events, which tag analyzed a file, source identities) is not a user
    // change: an analysis counts only through the shots it changed.
    copy.events.clear();
    copy.analyzed_sources.clear();
    // The name is library metadata: Rename on Home saves it to the draft at once and never prompts.
    copy.name.clear();
    // The id counter only grows: undoing a split restores the shots but not the counter.
    copy.next_id = 0;
    // Re-analysis gives replaced shots new ids; the same shots with new ids are not a change.
    for shot in &mut copy.shots {
        shot.id.clear();
    }
    for file in &mut copy.files {
        file.analyzed_by = None;
    }
    if copy.export.out_dir.is_none() {
        copy.export.out_dir = load_export_preferences().0;
    }
    copy.to_json().unwrap_or_default()
}

fn opened_elsewhere(next: &str) -> UiError {
    UiError::new(
        "This project is open in another window",
        next,
        String::new(),
    )
}

/// The page as the library stores it (`Entry::last_tab`).
fn tab_key(tab: Tab) -> &'static str {
    match tab {
        Tab::Editor => "editor",
        Tab::Export => "export",
    }
}

fn picker_folder(preferred: Option<PathBuf>, known: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, SHGetKnownFolderPath};

    fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
        let mut raw = std::ptr::null_mut();
        // The Shell returns a NUL-terminated allocation, including on some failure paths.
        let result = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) };
        if raw.is_null() {
            return None;
        }
        let path = (result >= 0).then(|| {
            let len = (0..).take_while(|&i| unsafe { *raw.add(i) } != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(unsafe {
                std::slice::from_raw_parts(raw, len)
            }))
        });
        unsafe { CoTaskMemFree(raw.cast()) };
        path.filter(|path| path.is_absolute() && path.is_dir())
    }

    preferred
        .filter(|dir| dir.is_absolute() && answers_as_folder(dir.clone()))
        .or_else(|| known_folder(known))
        .or_else(|| known_folder(&FOLDERID_Documents))
        .or_else(|| known_folder(&FOLDERID_Profile))
}

/// `is_dir` with a time limit; the late answer is dropped.
fn answers_as_folder(dir: PathBuf) -> bool {
    let (send, receive) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(dir.is_dir());
    });
    receive
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_reports_each_missing_input_once() {
        let here = std::env::current_exe().unwrap();
        let gone = here.with_extension("gone");
        let (song, sources) =
            missing_inputs(Some(&gone), vec![gone.clone(), here.clone(), gone.clone()]);
        assert!(song);
        assert_eq!(sources, [gone.display().to_string()]);
        assert_eq!(missing_inputs(Some(&here), vec![here.clone()]), (false, vec![]));
    }

    #[test]
    fn a_panic_in_the_export_ends_the_run_as_failed() {
        let mut events = Vec::new();
        guard_export(|| panic!("boom"), |event| events.push(event));
        assert!(matches!(
            &events[..],
            [ExportEvent::Failed { details, .. }, ExportEvent::Finished] if details == "boom"
        ));
        let mut quiet = Vec::new();
        guard_export(|| {}, |event| quiet.push(event));
        assert!(quiet.is_empty());
    }

    #[test]
    fn a_stuck_worker_does_not_hold_up_close() {
        let started = Instant::now();
        close_workers(vec![spawn_worker(|| {
            thread::sleep(Duration::from_secs(10))
        })]);
        // One budget for the close, never the worker's 10 s.
        assert!(
            started.elapsed() < CLOSE_BUDGET + Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn close_shares_one_budget_between_all_jobs() {
        let started = Instant::now();
        let stuck: Vec<Worker> = (0..5)
            .map(|_| spawn_worker(|| thread::sleep(Duration::from_secs(10))))
            .collect();
        close_workers(stuck);
        // Five stuck jobs cost one budget in total, not five.
        assert!(
            started.elapsed() < CLOSE_BUDGET + Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_finished_worker_closes_without_waiting() {
        let quick = spawn_worker(|| {});
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        close_workers(vec![quick]);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn detaching_a_stuck_worker_returns_at_once() {
        let started = Instant::now();
        detach_workers(vec![spawn_worker(|| {
            thread::sleep(Duration::from_secs(10))
        })]);
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn save_as_cancel_writes_nothing() {
        let step = save_step(Ok(None), |_| panic!("a cancelled picker must not write"));
        assert_eq!(step, SaveStep::Cancelled);
    }

    #[test]
    fn save_as_picker_error_writes_nothing() {
        let step = save_step(Err("picker failed".into()), |_| {
            panic!("a picker error must not write")
        });
        assert_eq!(step, SaveStep::Failed("picker failed".into()));
    }

    #[test]
    fn save_as_failed_write_reports_the_error_and_keeps_no_path() {
        let step = save_step(Ok(Some(PathBuf::from("C:/nope/mine"))), |_| {
            Err("disk full".into())
        });
        assert_eq!(step, SaveStep::Failed("disk full".into()));
    }

    #[test]
    fn save_as_success_writes_the_json_path_and_reports_it() {
        let mut written = None;
        let step = save_step(Ok(Some(PathBuf::from("C:/x/mine"))), |path| {
            written = Some(path.to_path_buf());
            Ok(())
        });
        let expected = PathBuf::from("C:/x/mine.borncut.json");
        assert_eq!(written, Some(expected.clone()));
        assert_eq!(step, SaveStep::Saved(expected));
    }

    #[test]
    fn project_extension_is_added_only_when_missing() {
        assert_eq!(
            with_project_extension(PathBuf::from("a/b.JSON")),
            PathBuf::from("a/b.JSON")
        );
        assert_eq!(
            with_project_extension(PathBuf::from("a/b.json")),
            PathBuf::from("a/b.json")
        );
        assert_eq!(
            with_project_extension(PathBuf::from("a/b")),
            PathBuf::from("a/b.borncut.json")
        );
    }

    #[test]
    fn picker_ignores_missing_or_relative_start_folders() {

        use windows_sys::Win32::UI::Shell::FOLDERID_Music;
        let valid = std::env::temp_dir();
        assert_eq!(
            picker_folder(Some(valid.clone()), &FOLDERID_Documents),
            Some(valid)
        );
        for known in [&FOLDERID_Music, &FOLDERID_Videos, &FOLDERID_Documents] {
            let fallback = picker_folder(Some(PathBuf::from("missing-relative")), known)
                .expect("a real Windows known folder");
            assert!(fallback.is_absolute() && fallback.is_dir());
        }
    }

    #[test]
    fn startup_reads_project_and_inputs() {
        let parse = |args: &[&str]| parse_startup(args.iter().map(std::ffi::OsString::from));
        let empty = parse(&[]);
        assert_eq!(empty.project, None);
        assert!(empty.inputs.is_empty());
        let mixed = parse(&["C:\\clips", "show.borncut.json", "C:\\more"]);
        assert_eq!(mixed.project, Some(PathBuf::from("show.borncut.json")));
        assert_eq!(
            mixed.inputs,
            vec![PathBuf::from("C:\\clips"), PathBuf::from("C:\\more")]
        );
        let only_project = parse(&["C:\\work\\a.JSON"]);
        assert_eq!(
            only_project.project,
            Some(PathBuf::from("C:\\work\\a.JSON"))
        );
        assert!(only_project.inputs.is_empty());
    }

    #[test]
    fn percent_text_is_plain() {
        assert_eq!(fact_percent(0.0), "0%");
        assert_eq!(fact_percent(45.6), "46%");
        assert_eq!(fact_percent(120.0), "100%");
    }

    #[test]
    fn clip_presses_select_toggle_and_extend_ranges() {
        let order: Vec<String> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let mut selected: Vec<String> = Vec::new();
        let mut anchor: Option<String> = None;

        selection::apply_press(&mut selected, &mut anchor, &order, "b", false, false);
        assert_eq!(selected, ["b"]);
        selection::apply_press(&mut selected, &mut anchor, &order, "d", true, false);
        assert_eq!(selected, ["b", "d"]);
        selection::apply_press(&mut selected, &mut anchor, &order, "d", true, false);
        assert_eq!(selected, ["b"]);

        // The last Ctrl press ("d") is the anchor. Shift selects the run in list order, both
        // directions, and keeps that anchor.
        selection::apply_press(&mut selected, &mut anchor, &order, "e", false, true);
        assert_eq!(selected, ["d", "e"]);
        selection::apply_press(&mut selected, &mut anchor, &order, "a", false, true);
        assert_eq!(selected, ["a", "b", "c", "d"]);
        assert_eq!(anchor.as_deref(), Some("d"));

        // Shift with no anchor acts as a plain press.
        let mut fresh_anchor: Option<String> = None;
        selection::apply_press(&mut selected, &mut fresh_anchor, &order, "c", false, true);
        assert_eq!(selected, ["c"]);
        assert_eq!(fresh_anchor.as_deref(), Some("c"));
    }
}

#[cfg(test)]
mod project_compare_tests {
    use super::*;

    #[test]
    fn draft_identity_is_not_a_change() {
        let saved = Project {
            name: "Clip".into(),
            ..Project::default()
        };
        let mut draft = saved.clone();
        draft.project_id = "draft-id".into();
        assert_eq!(comparable_json(&saved), comparable_json(&draft));
    }

    #[test]
    fn analysis_bookkeeping_is_not_a_change_but_shots_are() {
        let saved = Project::default();
        let mut analyzed = saved.clone();
        analyzed.analyzed_sources.insert("x".into(), ("id".into(), 1, 2));
        for file in &mut analyzed.files {
            file.analyzed_by = Some("apex@1".into());
        }
        assert_eq!(comparable_json(&saved), comparable_json(&analyzed));
        let mut with_shot = saved.clone();
        with_shot.shots.push(borncut_core::model::Shot {
            id: "s1".into(),
            source: "f1".into(),
            start: 1.0,
            end: 3.0,
            detected_in: 1.0,
            detected_out: 3.0,
            kind: borncut_core::model::ShotKind::Fight,
            reason: "Knock".into(),
            score: 0.9,
            enabled: true,
            detected_enabled: Some(true),
            manual: false,
            profile: Some("apex@1".into()),
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: Default::default(),
        });
        assert_ne!(comparable_json(&saved), comparable_json(&with_shot));
    }
    #[test]
    fn a_real_edit_is_a_change() {
        let saved = Project::default();
        let mut edited = saved.clone();
        edited.project_id = "draft-id".into();
        edited.export.export_name = "Montage".into();
        assert_ne!(comparable_json(&saved), comparable_json(&edited));
    }

    /// A file written before the mute switches existed, as the app holds it after opening.
    fn opened_project() -> (Project, Project) {
        let mut project = Project::default();
        project.export.out_dir = Some(PathBuf::from("out"));
        let file = r#"{"id":"f1","path":"clip.mp4","name":"clip.mp4","duration":20.0}"#;
        let json = project.to_json().expect("json");
        let json = json.replacen("\"files\": []", &format!("\"files\": [{file}]"), 1);
        project = Project::from_json(&json).expect("one file");
        project.shots.push(borncut_core::model::Shot {
            id: "s1".into(),
            source: "f1".into(),
            start: 1.0,
            end: 5.0,
            detected_in: 1.0,
            detected_out: 5.0,
            kind: borncut_core::model::ShotKind::Fight,
            reason: "Knock".into(),
            score: 0.9,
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
        project.next_id = 2;
        let json: String = project
            .to_json()
            .expect("json")
            .lines()
            .filter(|line| !line.contains("_muted"))
            .collect();
        assert!(!json.contains("_muted"));
        let saved = Project::from_json(&json).expect("saved");
        let mut draft = saved.clone();
        draft.ensure_identity();
        (saved, draft)
    }

    #[test]
    fn opening_a_file_is_not_a_change() {
        let (saved, draft) = opened_project();
        let stored = Project::from_json(&draft.to_json().expect("json")).expect("draft");
        assert_eq!(comparable_json(&saved), comparable_json(&stored));
    }

    #[test]
    fn split_and_undo_is_not_a_change() {
        let (saved, mut draft) = opened_project();
        let snapshot = timeline::edit_snapshot_of(&draft);
        let shot = draft.shots[0].id.clone();
        assert!(borncut_core::timeline_edit::split_shot(&mut draft, &shot, 60).is_some());
        assert_ne!(comparable_json(&saved), comparable_json(&draft));
        timeline::apply_snapshot(&mut draft, &snapshot);
        assert_ne!(draft.next_id, saved.next_id);
        assert_eq!(comparable_json(&saved), comparable_json(&draft));
    }

    #[test]
    fn every_export_setting_is_a_change() {
        let (saved, draft) = opened_project();
        let changes: [fn(&mut borncut_core::model::ExportSettings); 18] = [
            |e| e.export_name = "Montage".into(),
            |e| e.youtube = !e.youtube,
            |e| e.tiktok = Some(!e.platform_enabled(Platform::TikTok)),
            |e| e.instagram = !e.instagram,
            |e| e.facebook = !e.facebook,
            |e| e.youtube_quality = Some(QualityLevel::High),
            |e| e.tiktok_quality = Some(QualityLevel::High),
            |e| e.instagram_quality = Some(QualityLevel::High),
            |e| e.facebook_quality = Some(QualityLevel::High),
            |e| e.discord = !e.discord,
            |e| e.discord_mb += 1.0,
            |e| e.timeline = !e.timeline,
            |e| e.copy_media = !e.copy_media,
            |e| e.game_level -= 1,
            |e| e.music_level -= 1,
            |e| e.game_muted = true,
            |e| e.music_muted = true,
            |e| e.out_dir = Some(PathBuf::from("elsewhere")),
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut edited = draft.clone();
            change(&mut edited.export);
            assert_ne!(comparable_json(&saved), comparable_json(&edited), "{index}");
        }
    }

    #[test]
    fn a_rename_is_not_a_change() {
        let saved = Project::default();
        let mut renamed = saved.clone();
        renamed.name = "Renamed copy".into();
        assert_eq!(comparable_json(&saved), comparable_json(&renamed));
    }
}
