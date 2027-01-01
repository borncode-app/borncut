//! Compact shot preview. The montage engine (`borncut_playback`) owns the swap-chain panel while the
//! timeline has included clips: playhead, scrubbing, edits and shot selection all show its exact
//! frames. A source player (or an FFmpeg still while it loads) is used only for shots outside the
//! montage.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use borncut_core::extract_frame;
use borncut_core::timeline_edit::{FRAME_SECONDS, TimelineLayout};
use borncut_playback::{Engine, Options};
use windows::core::IUnknown;
use windows_reactor::*;

use crate::player::Player;
use crate::timeline::TimelineTrace;
use crate::{App, Message, Screen, Tab};

pub(crate) const PREVIEW_FILTER: &str = "scale=1280:720:force_original_aspect_ratio=decrease";
/// How long a fallback still waits before running FFmpeg, so jumps during scrubbing coalesce.
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, Debug)]
pub struct PreviewMetrics {
    pub binding: SwapChainPanelBinding,
    pub width: f64,
    pub height: f64,
    pub scale_x: f32,
    pub scale_y: f32,
}

/// Clamps a source time into the seekable range, keeping one frame clear of the end.
pub(crate) fn clamp_source_time(time: f64, duration: f64) -> f64 {
    let duration = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        0.0
    };
    let time = if time.is_finite() { time.max(0.0) } else { 0.0 };
    time.min((duration - FRAME_SECONDS).max(0.0))
}

pub struct PreviewState {
    pub(crate) scrub_source: Option<(PathBuf, f64)>,
    pub(crate) editing_picture: bool,
    panel: ElementRef<SwapChainPanel>,
    metrics: Option<PreviewMetrics>,
    /// Panel binding and chain serial the active swap chain was attached for.
    attached: Option<(SwapChainPanelBinding, u64)>,
    /// Bumped whenever the swap chain shown on the panel changes.
    chain_serial: u64,
    /// The montage engine, created on first use.
    montage: Option<Engine>,
    montage_failed: bool,
    montage_chain: Option<IUnknown>,
    /// The panel shows the montage; otherwise the source player or a fallback still.
    showing_montage: bool,
    /// The preview volume, given to every engine and player made here.
    volume: f32,
    /// Source player for shots outside the montage.
    player: Option<Player>,
    /// Shot the source player belongs to.
    source_shot: Option<String>,
    /// Shot whose player open is still in flight.
    pending_shot: Option<String>,
    /// Latest source time requested for the pending or active player.
    wanted_time: f64,
    loading: bool,
    session: u64,
    frame: Option<PathBuf>,
    frame_generation: Arc<AtomicU64>,
    frame_processes: borncut_core::ProcScope,
    _observation: ElementObservation,
}

impl PreviewState {
    pub fn new(context: &ComponentContext<App>, trace: Arc<TimelineTrace>) -> Self {
        let panel = ElementRef::new();
        let send = context.forward();
        let frames = trace.enabled().then(|| Arc::clone(&trace));
        let observe = move |event: SwapChainPanelEvent| match event {
            SwapChainPanelEvent::Metrics {
                binding,
                width,
                height,
                scale_x,
                scale_y,
            } => send.call(Message::PreviewSurface(PreviewMetrics {
                binding,
                width,
                height,
                scale_x,
                scale_y,
            })),
            // One call per composition frame of the UI thread. Subscribed only while tracing.
            SwapChainPanelEvent::Rendering => {
                if let Some(trace) = &frames {
                    trace.log("ui_frame", "");
                }
            }
        };
        let observation = if trace.enabled() {
            panel.observe_surface(observe)
        } else {
            panel.observe_surface_metrics(observe)
        };
        Self {
            panel,
            scrub_source: None,
            editing_picture: false,
            metrics: None,
            attached: None,
            chain_serial: 0,
            montage: None,
            montage_failed: false,
            montage_chain: None,
            showing_montage: false,
            volume: crate::volume::Volume::load().gain(),
            player: None,
            source_shot: None,
            pending_shot: None,
            wanted_time: 0.0,
            loading: false,
            session: 0,
            frame: None,
            frame_generation: Arc::new(AtomicU64::new(0)),
            frame_processes: borncut_core::ProcScope::new(),
            _observation: observation,
        }
    }

    /// The preview volume, for the engine and the clip player, and for engines made later.
    pub(crate) fn set_volume(&mut self, volume: f32, game_level: u8) {
        self.volume = volume;
        if let Some(engine) = &self.montage {
            engine.set_volume(volume);
        }
        if let Some(player) = &self.player {
            player.set_volume(game_level, false, volume);
        }
    }

    pub fn set_metrics(&mut self, metrics: PreviewMetrics) {
        if self.metrics.is_none_or(|old| {
            old.binding != metrics.binding
                || old.scale_x != metrics.scale_x
                || old.scale_y != metrics.scale_y
        }) {
            self.retry_montage();
        }
        self.metrics = Some(metrics);
        self.attach_player();
    }

    /// Matches the engine and source player to the panel and puts the chosen swap chain on it.
    fn attach_player(&mut self) {
        let Some(metrics) = self.metrics else {
            return;
        };
        if let Some(engine) = &self.montage {
            engine.resize(
                metrics.width,
                metrics.height,
                metrics.scale_x,
                metrics.scale_y,
            );
        }
        if let Some(player) = &self.player {
            player.resize(
                metrics.width,
                metrics.height,
                metrics.scale_x,
                metrics.scale_y,
            );
        }
        let chain = if self.showing_montage {
            self.montage_chain.clone()
        } else {
            self.player.as_ref().and_then(|player| player.swap_chain())
        };
        let Some(chain) = chain else {
            return;
        };
        let token = (metrics.binding, self.chain_serial);
        if self.attached != Some(token) && self.panel.request_set_swap_chain(chain, |_| {}) {
            self.attached = Some(token);
        }
    }

    /// The montage engine, when it has been created.
    /// The preview's panel, whose composition frames also pace the playhead.
    pub fn panel(&self) -> &ElementRef<SwapChainPanel> {
        &self.panel
    }

    pub fn montage(&self) -> Option<&Engine> {
        self.montage.as_ref()
    }

    /// Creates the montage engine on first use and puts it on the panel.
    pub fn ensure_montage(&mut self) -> Option<&Engine> {
        self.ensure_montage_with(|options| Engine::new(options).ok())
    }

    fn ensure_montage_with(
        &mut self,
        create: impl FnOnce(Options) -> Option<Engine>,
    ) -> Option<&Engine> {
        if self.montage_failed {
            return None;
        }
        if self.montage.is_none() {
            let options = Options {
                software: std::env::var_os("BORNCUT_SOFTWARE_DECODE").is_some(),
                silent: false,
            };
            let engine = match create(options) {
                Some(engine) => engine,
                None => {
                    self.montage_failed = true;
                    return None;
                }
            };
            engine.set_volume(self.volume);
            self.montage_chain = engine.swap_chain();
            self.montage = Some(engine);
            self.showing_montage = true;
            self.chain_serial = self.chain_serial.wrapping_add(1);
            self.attach_player();
        }
        self.montage.as_ref()
    }

    pub(crate) fn retry_montage(&mut self) {
        self.montage_failed = false;
    }

    /// Drops an engine whose graphics device is gone, so the next use builds a new one.
    pub fn drop_lost_montage(&mut self) -> bool {
        // The source player has its own device; reopened the next time its shot is shown.
        if self.player.as_ref().is_some_and(Player::lost) {
            self.player = None;
            self.source_shot = None;
        }
        if !self.montage().is_some_and(|engine| engine.status().lost) {
            return false;
        }
        self.forget_montage();
        true
    }

    fn forget_montage(&mut self) {
        self.montage = None;
        self.montage_chain = None;
        self.showing_montage = false;
    }

    #[cfg(test)]
    pub(crate) fn check_montage_recovery(&mut self) {
        assert!(self.ensure_montage().is_some());
        // Inject the notification after device loss, without resetting the machine's GPU.
        self.forget_montage();
        assert!(self.ensure_montage_with(|_| None).is_none());
        for _ in 0..4 {
            assert!(self.ensure_montage_with(|_| panic!("retry on scrub")).is_none());
        }
        self.retry_montage();
        assert!(self.ensure_montage().is_some());
    }

    /// Puts the montage on the panel.
    pub fn show_montage(&mut self) {
        if self.showing_montage || self.montage_chain.is_none() {
            return;
        }
        self.showing_montage = true;
        self.chain_serial = self.chain_serial.wrapping_add(1);
        self.attach_player();
    }

    /// Puts the source player, or the fallback still, on the panel.
    pub fn show_source(&mut self) {
        if !self.showing_montage {
            return;
        }
        self.showing_montage = false;
        self.chain_serial = self.chain_serial.wrapping_add(1);
        self.attach_player();
    }

    pub fn has_source_player(&self, shot_id: &str) -> bool {
        self.player.is_some() && self.source_shot.as_deref() == Some(shot_id)
    }

    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }

    /// Pauses the source player and the montage, keeping both attached.
    pub fn pause(&self) {
        if let Some(player) = &self.player {
            player.pause();
        }
        if let Some(engine) = &self.montage {
            engine.pause();
        }
    }

    fn cancel_frame_request(&mut self) {
        self.frame_generation.fetch_add(1, Ordering::SeqCst);
        self.frame_processes.terminate();
        self.frame_processes = borncut_core::ProcScope::new();
    }

    fn next_frame_generation(&mut self) -> u64 {
        self.frame_generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    /// Begins a fresh source player session for `shot_id`, invalidating in-flight work.
    fn begin_open(&mut self, shot_id: &str, source_time: f64) -> u64 {
        self.session = self.session.wrapping_add(1);
        self.player = None;
        self.source_shot = None;
        self.pending_shot = Some(shot_id.to_string());
        self.wanted_time = source_time;
        self.loading = true;
        self.cancel_frame_request();
        self.frame = None;
        self.session
    }

    /// Accepts the result of a player open. Returns `true` when a player became active.
    fn accept_player(&mut self, shot_id: String, player: Option<Player>) -> bool {
        self.loading = false;
        self.pending_shot = None;
        self.cancel_frame_request();
        let Some(player) = player else {
            self.show_source();
            return false;
        };
        if let Some(engine) = &self.montage {
            engine.pause();
        }
        self.player = Some(player);
        self.source_shot = Some(shot_id);
        self.showing_montage = false;
        self.chain_serial = self.chain_serial.wrapping_add(1);
        self.attach_player();
        true
    }

    /// Stops the preview: pauses everything and invalidates in-flight requests.
    pub fn stop(&mut self) {
        self.scrub_source = None;
        self.editing_picture = false;
        self.pause();
        // The montage is leaving the screen: its decoders can close.
        if let Some(engine) = &self.montage {
            engine.release();
        }
        self.session = self.session.wrapping_add(1);
        self.player = None;
        self.source_shot = None;
        self.pending_shot = None;
        self.loading = false;
        self.attached = None;
        self.cancel_frame_request();
        self.frame = None;
    }

    /// Compact preview surface: black rounded frame with the swap-chain panel, fallback still
    /// and status overlay layered in one grid cell.
    pub fn view(&self, context: &mut ViewContext<App>, status: Option<&str>) -> View {
        let mut layers: Vec<View> = vec![SwapChainPanel::new().element_ref(&self.panel).into()];
        if !self.showing_montage
            && self.player.is_none()
            && let Some(image) = self
                .frame
                .as_deref()
                .and_then(|path| Image::new().source_file(path).ok())
        {
            layers.push(image.stretch(Stretch::Uniform).into());
        }
        if let Some(status) = status {
            layers.push(
                StackPanel::new()
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .spacing(6.0)
                    .children((
                        ProgressRing::new().is_active(true).width(28.0).height(28.0),
                        TextBlock::new().text(status).font_size(12.0),
                    ))
                    .into(),
            );
        } else if self.loading {
            layers.push(
                ProgressRing::new()
                    .is_active(true)
                    .width(32.0)
                    .height(32.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
            );
        }
        let warmer = self.montage.as_ref().map(Engine::warmer);
        Border::new()
            .corner_radius(CornerRadius::uniform(6.0))
            .background(Color::rgb(0, 0, 0))
            .on_pointer_entered(Callback::new(move |_: PointerEventInfo| {
                if let Some(warmer) = &warmer {
                    warmer.warm();
                }
            }))
            .automation_name("Preview")
            .on_pointer_pressed(context.callback(|event: PointerEventInfo| {
                if event.is_left_button_pressed {
                    Message::TimelinePlayPause
                } else {
                    Message::TimelineCanvasRelease
                }
            }))
            .content(Grid::new().children(layers))
            .into()
    }
}

impl App {
    /// Shows `shot_id` at `source_time`: the montage frame when the shot is included, otherwise
    /// the source player.
    pub(crate) fn ensure_source_preview(
        &mut self,
        shot_id: &str,
        source_time: f64,
        context: &ComponentContext<Self>,
    ) {
        let Some(shot) = self.project.shot(shot_id) else {
            return;
        };
        let Some(file) = self.project.file(&shot.source).cloned() else {
            return;
        };
        let source_time = clamp_source_time(source_time, file.duration);
        if let Some(frame) = self.montage_frame_for(shot_id, source_time)
            && self.preview_montage_frame(frame)
        {
            return;
        }
        if self.playback.playing {
            self.stop_timeline_playback();
        }
        if self.preview.has_source_player(shot_id) {
            self.preview.wanted_time = source_time;
            if let Some(player) = self.preview.player() {
                player.seek(source_time);
            }
            self.preview.loading = false;
            self.preview.cancel_frame_request();
            return;
        }
        self.preview.wanted_time = source_time;
        if self.preview.loading && self.preview.pending_shot.as_deref() == Some(shot_id) {
            self.request_preview_frame(&file.path, source_time, context);
            return;
        }
        let session = self.preview.begin_open(shot_id, source_time);
        self.request_preview_frame(&file.path, source_time, context);
        let completion = context.completion();
        let path = file.path.clone();
        let id = shot_id.to_string();
        thread::spawn(move || {
            let player = Player::open(&path, source_time).ok();
            let _ = completion.complete(Message::PreviewPlayerReady {
                session,
                shot_id: id,
                player,
            });
        });
    }

    /// Extracts a fallback still after a short debounce unless a newer request superseded it.
    pub(crate) fn request_preview_frame(
        &mut self,
        source_path: &Path,
        time: f64,
        context: &ComponentContext<Self>,
    ) {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return;
        };
        let session = self.preview.session;
        let generation = self.preview.next_frame_generation();
        let flag = Arc::clone(&self.preview.frame_generation);
        let target = self
            .temp_dir
            .join(format!("preview-{session}-{generation}.jpg"));
        let source = source_path.to_path_buf();
        let completion = context.completion();
        let processes = self.preview.frame_processes.clone();
        thread::spawn(move || {
            let _scope = processes.enter();
            thread::sleep(PREVIEW_DEBOUNCE);
            if flag.load(Ordering::SeqCst) != generation {
                return;
            }
            if extract_frame(&ffmpeg, &source, time, &target, PREVIEW_FILTER).is_ok() {
                let _ = completion.complete(Message::PreviewFrameReady {
                    session,
                    generation,
                    path: target,
                });
            }
        });
    }

    /// Selects the clip under a timeline time and previews its mapped source frame. At the
    /// timeline end the last clip's final frame is shown.
    pub(crate) fn preview_at_timeline_time(&mut self, time: f64, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        if layout.clips.is_empty() {
            return;
        }
        let t = if time.is_finite() {
            time.clamp(0.0, total)
        } else {
            0.0
        };
        let index = match layout.clip_at_time(t) {
            Some((index, _)) => index,
            None if t >= total - 1e-9 => layout.clips.len() - 1,
            None => return,
        };
        let clip = &layout.clips[index];
        let at_end = index == layout.clips.len() - 1 && t >= total - 1e-9;
        let offset = if at_end {
            (clip.duration_time() - FRAME_SECONDS).max(0.0)
        } else {
            (t - clip.start_time()).clamp(0.0, clip.duration_time())
        };
        let source_time = clip.source_in_frame as f64 * FRAME_SECONDS + offset;
        let shot_id = clip.shot_id.clone();
        self.select_single_shot(&shot_id);
        self.ensure_source_preview(&shot_id, source_time, context);
    }

    /// Previews the selected shot: at the playhead when it sits inside that shot's clip,
    /// otherwise at the clip's (or shot's) source start.
    pub(crate) fn preview_selected_shot(&mut self, context: &ComponentContext<Self>) {
        let Some(shot_id) = self.selected_shot.clone() else {
            return;
        };
        let Some(shot) = self.project.shot(&shot_id).cloned() else {
            return;
        };
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        let playhead = self.timeline.playhead.clamp(0.0, total);
        if let Some(clip) = layout.clips.iter().find(|clip| clip.shot_id == shot_id) {
            let source_time = if playhead >= clip.start_time() && playhead < clip.end_time() {
                clip.source_in_frame as f64 * FRAME_SECONDS
                    + (playhead - clip.start_time()).clamp(0.0, clip.duration_time())
            } else {
                clip.source_in_frame as f64 * FRAME_SECONDS
            };
            self.ensure_source_preview(&shot_id, source_time, context);
        } else {
            self.ensure_source_preview(&shot_id, shot.start, context);
        }
    }

    /// Makes sure a shot is selected (preferring the first included clip) and previews it when
    /// the Shots tab is showing.
    pub(crate) fn ensure_selected_shot(&mut self, context: &ComponentContext<Self>) {
        let layout = TimelineLayout::from_project(&self.project);
        let total = layout.duration();
        self.timeline.playhead = self.timeline.playhead.clamp(0.0, total);
        let shot_valid = |id: &str| {
            self.project
                .shot(id)
                .and_then(|shot| self.project.file(&shot.source))
                .is_some_and(|file| self.project.clip_checked(file))
        };
        let valid = self.selected_shot.as_deref().is_some_and(shot_valid);
        if !valid {
            if let Some(primary) = self
                .selected_shots
                .iter()
                .rev()
                .find(|id| shot_valid(id))
                .cloned()
            {
                self.selected_shot = Some(primary);
            } else {
                self.selected_shots.clear();
                self.shots_anchor = None;
                self.selected_shot = layout
                    .clips
                    .first()
                    .map(|clip| clip.shot_id.clone())
                    .or_else(|| self.visible_shots().next().map(|shot| shot.id.clone()));
                if let Some(id) = self.selected_shot.clone() {
                    self.select_single_shot(&id);
                }
            }
        }
        if self.selected_shot.is_none() {
            self.preview.stop();
            return;
        }
        if self.tab == Tab::Editor && matches!(self.screen, Screen::Main) {
            self.preview_selected_shot(context);
        }
    }

    pub(crate) fn on_preview_surface(&mut self, metrics: PreviewMetrics) {
        self.preview.set_metrics(metrics);
    }

    pub(crate) fn on_preview_player_ready(
        &mut self,
        session: u64,
        shot_id: String,
        player: Option<Player>,
        context: &ComponentContext<Self>,
    ) {
        if session != self.preview.session
            || self.selected_shot.as_deref() != Some(shot_id.as_str())
        {
            return;
        }
        match player {
            Some(player) => {
                player.set_volume(self.project.export.game_level, false, self.volume.gain());
                let wanted = self.preview.wanted_time;
                if self.preview.accept_player(shot_id, Some(player))
                    && let Some(active) = self.preview.player()
                {
                    active.seek(wanted);
                }
            }
            None => {
                self.preview.accept_player(shot_id.clone(), None);
                if let Some(shot) = self.project.shot(&shot_id)
                    && let Some(file) = self.project.file(&shot.source).cloned()
                {
                    let wanted = self.preview.wanted_time;
                    self.request_preview_frame(&file.path, wanted, context);
                }
            }
        }
    }

    pub(crate) fn on_preview_frame_ready(&mut self, session: u64, generation: u64, path: PathBuf) {
        if session == self.preview.session
            && self.preview.frame_generation.load(Ordering::SeqCst) == generation
        {
            self.preview.frame = Some(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_time_clamps_to_seekable_range() {
        assert_eq!(clamp_source_time(-2.0, 10.0), 0.0);
        assert_eq!(clamp_source_time(2.5, 10.0), 2.5);
        assert!((clamp_source_time(10.0, 10.0) - (10.0 - FRAME_SECONDS)).abs() < 1e-12);
        assert!((clamp_source_time(50.0, 10.0) - (10.0 - FRAME_SECONDS)).abs() < 1e-12);
        assert_eq!(clamp_source_time(1.0, 0.0), 0.0);
        assert_eq!(clamp_source_time(f64::NAN, 10.0), 0.0);
        assert_eq!(clamp_source_time(1.0, f64::NAN), 0.0);
        assert_eq!(clamp_source_time(f64::INFINITY, 10.0), 0.0);
    }
}
