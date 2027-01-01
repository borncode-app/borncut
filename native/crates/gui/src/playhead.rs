//! The playhead during playback: two composition visuals (on the scrub bar and over the
//! tracks), moved on every composition frame from the engine's audio clock. Moving them rebuilds
//! and redraws nothing of the timeline. Paused, the timeline draws the playhead as usual.
//!
//! windows-reactor can put a composition visual on a `Grid` but has no composition types, so the
//! few used here are generated from `Microsoft.UI.winmd` (`composition_bindings.rs`). A second
//! `SwapChainPanel` would not do: it hides the XAML content under it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use borncut_playback::{FPS, PlayheadClock};
use windows_core::Interface;
use windows_numerics::{Vector2, Vector3};
use windows_reactor::*;

use crate::composition_bindings::{Color, CompositionColorBrush, Compositor, Visual};
use crate::timeline::TimelineTrace;

/// The playhead counts as out of view this long before the right edge, so the page turns first.
const PAGE_LEAD: f64 = 0.02;
/// Longest and shortest waits between playback ticks while the visuals move on their own.
const TICK_MAX: f64 = 0.1;
const TICK_MIN: f64 = 0.008;
/// Scrub bar and tracks.
const LINES: usize = 2;
/// Widths of the two, in DIPs.
const WIDTHS: [f64; LINES] = [crate::transport::HEAD_W, 2.0];
const LINE: f64 = WIDTHS[1];

/// Where the timeline draws time, in DIPs from the left of the card's rows. Times are in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PlayheadLayout {
    /// Time at the left edge of the track area, its zoom, and the montage length.
    pub view_start: f64,
    pub px_per_sec: f64,
    pub total: f64,
    /// Left edge and width of the track area.
    pub left: f64,
    pub width: f64,
    /// Width of the scrub bar.
    pub bar: f64,
    /// Heights of the scrub bar and of the tracks.
    pub heights: [f64; LINES],
    pub dark: bool,
}

impl PlayheadLayout {
    /// Left edges of the scrub head and the track line (`None` when it is out of view) for the
    /// playhead at timeline frame position `frame`.
    fn lines(&self, frame: f64) -> [Option<f64>; LINES] {
        let time = frame / FPS as f64;
        let last = (self.width - LINE).max(0.0);
        let x = (time - self.view_start) * self.px_per_sec;
        let track = (self.width > 0.0 && (-0.5..=self.width + 0.5).contains(&x))
            .then(|| self.left + x.clamp(0.0, last));
        let travel = (self.bar - WIDTHS[0]).max(0.0);
        let head = (self.bar > 0.0 && self.total > 0.0)
            .then(|| (time / self.total * travel).clamp(0.0, travel));
        [head, track]
    }

    fn color(&self, line: usize) -> Color {
        if line == 0 {
            return Color {
                a: 255,
                r: 0xff,
                g: 0x45,
                b: 0x3a,
            };
        }
        let (a, v) = if self.dark { (242, 255) } else { (217, 0) };
        Color {
            a,
            r: v,
            g: v,
            b: v,
        }
    }
}

struct Line {
    /// The sprite, as the base class that places and shows it.
    sprite: Visual,
    brush: CompositionColorBrush,
    /// Pixel column on screen (`Some(None)`: hidden); `None` when it has to be set again.
    shown: Option<Option<i64>>,
}

#[derive(Default)]
struct State {
    layout: PlayheadLayout,
    scale: f64,
    visuals: [Option<Line>; LINES],
    clock: Option<PlayheadClock>,
    /// The frame last drawn.
    frame: f64,
    /// Where the timeline has the playhead, shown while the clock is not running: before the
    /// audio starts, and between a seek and the audio resuming.
    target: f64,
}

impl State {
    fn set_layout(&mut self, layout: PlayheadLayout) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        for (line, visual) in self.visuals.iter_mut().enumerate() {
            let Some(visual) = visual else { continue };
            visual.shown = None;
            let _ = visual.brush.SetColor(layout.color(line));
            let _ = visual.sprite.SetSize(Vector2 {
                x: WIDTHS[line] as f32,
                y: layout.heights[line] as f32,
            });
        }
    }

    /// Moves the visuals to the clock's position. Returns the track line's pixel column.
    fn draw(&mut self) -> Option<i64> {
        let playing = self.clock.is_some();
        match self.clock.as_ref().and_then(PlayheadClock::position) {
            // Carrying the clock on can overshoot by a fraction of a frame; never step back for it.
            Some(now) if now < self.frame && self.frame - now < 1.5 => {}
            Some(now) => self.frame = now,
            None => self.frame = self.target,
        }
        let wanted = if playing {
            self.layout.lines(self.frame)
        } else {
            [None; LINES]
        };
        let scale = self.scale.max(0.1);
        let mut track = None;
        for (visual, left) in self.visuals.iter_mut().zip(wanted) {
            let column = left.map(|left| (left * scale).round() as i64);
            track = column;
            let Some(visual) = visual else { continue };
            if visual.shown == Some(column) {
                continue;
            }
            if let Some(column) = column {
                let _ = visual.sprite.SetOffset(Vector3 {
                    x: (column as f64 / scale) as f32,
                    y: 0.0,
                    z: 0.0,
                });
            }
            if visual.sprite.SetIsVisible(column.is_some()).is_ok() {
                visual.shown = Some(column);
            }
        }
        track
    }
}

struct Host {
    element: ElementRef<Grid>,
    _observation: ElementObservation,
}

/// The playhead's visuals and, while playing, the composition-frame subscription that moves them.
pub(crate) struct PlayheadLayer {
    state: Rc<RefCell<State>>,
    hosts: [Host; LINES],
    frames: Option<ElementObservation>,
    trace: Arc<TimelineTrace>,
}

impl PlayheadLayer {
    pub(crate) fn new(trace: Arc<TimelineTrace>) -> Self {
        let state = Rc::new(RefCell::new(State::default()));
        let host = |line: usize| {
            let element: ElementRef<Grid> = ElementRef::new();
            let state = Rc::clone(&state);
            let target = element.clone();
            let observation = element.observe_composition_host(move |event| match event {
                CompositionHostEvent::Ready {
                    compositor, scale, ..
                } => {
                    let mut state = state.borrow_mut();
                    state.scale = scale;
                    let Ok(visual) = create_visual(&compositor) else {
                        return;
                    };
                    let Ok(child) = visual.sprite.cast() else {
                        return;
                    };
                    if target.request_set_child_visual(Some(child), |_| {}) {
                        state.visuals[line] = Some(visual);
                        let layout = std::mem::take(&mut state.layout);
                        state.set_layout(layout);
                        state.draw();
                    }
                }
                CompositionHostEvent::Metrics { scale, .. } => {
                    let mut state = state.borrow_mut();
                    state.scale = scale;
                    state.draw();
                }
            });
            Host {
                element,
                _observation: observation,
            }
        };
        Self {
            hosts: [host(0), host(1)],
            state,
            frames: None,
            trace,
        }
    }

    /// The `Grid` each line is drawn over: 0 the scrub bar, 1 the tracks.
    pub(crate) fn host(&self, line: usize) -> &ElementRef<Grid> {
        &self.hosts[line].element
    }

    pub(crate) fn set_layout(&self, layout: PlayheadLayout) {
        let mut state = self.state.borrow_mut();
        state.set_layout(layout);
        state.draw();
    }

    /// Starts following `clock` on `panel`'s composition frames, from timeline frame `frame`.
    pub(crate) fn start(
        &mut self,
        panel: &ElementRef<SwapChainPanel>,
        clock: PlayheadClock,
        frame: f64,
    ) {
        {
            let mut state = self.state.borrow_mut();
            state.clock = Some(clock);
            state.frame = frame;
            state.target = frame;
            state.draw();
        }
        let state = Rc::clone(&self.state);
        let trace = Arc::clone(&self.trace);
        self.frames = Some(panel.observe_surface(move |event| {
            if matches!(event, SwapChainPanelEvent::Rendering) {
                let mut state = state.borrow_mut();
                let x = state.draw();
                if trace.enabled() {
                    let at = state.frame;
                    trace.log("playhead", format!("x={} at={at:.3}", x.unwrap_or(-1)));
                }
            }
        }));
    }

    /// The timeline's own playhead, in frames.
    pub(crate) fn set_target(&self, frame: f64) {
        let mut state = self.state.borrow_mut();
        state.target = frame;
        state.draw();
    }

    pub(crate) fn stop(&mut self) {
        self.frames = None;
        let mut state = self.state.borrow_mut();
        state.clock = None;
        state.draw();
    }

    pub(crate) fn running(&self) -> bool {
        self.frames.is_some()
    }

    /// Whether the visuals are there to show it.
    pub(crate) fn ready(&self) -> bool {
        self.state.borrow().visuals.iter().all(Option::is_some)
    }
}

fn create_visual(compositor: &windows_core::IUnknown) -> windows_core::Result<Line> {
    let compositor: Compositor = compositor.cast()?;
    let brush = compositor.CreateColorBrushWithColor(PlayheadLayout::default().color(1))?;
    let sprite = compositor.CreateSpriteVisual()?;
    sprite.SetBrush(&brush)?;
    let sprite: Visual = sprite.cast()?;
    sprite.SetIsVisible(false)?;
    Ok(Line {
        sprite,
        brush,
        shown: None,
    })
}
/// The new left edge when playback has carried the playhead out of the view: the next page
/// starts at the playhead.
pub(crate) fn page_start(view_start: f64, span: f64, playhead: f64) -> Option<f64> {
    let outside = playhead >= view_start + span - PAGE_LEAD || playhead < view_start - 0.001;
    (span > PAGE_LEAD && outside).then_some(playhead)
}

/// How long until the timeline has something to change: the next cut, the next page, or the time
/// readout.
pub(crate) fn tick_delay(playhead: f64, next_cut: Option<f64>, view_end: Option<f64>) -> Duration {
    let wait = [next_cut, view_end.map(|end| end - PAGE_LEAD)]
        .into_iter()
        .flatten()
        .map(|at| at - playhead)
        .filter(|wait| *wait > 0.0)
        .fold(TICK_MAX, f64::min);
    Duration::from_secs_f64(wait.max(TICK_MIN))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_only_when_the_playhead_leaves_the_view() {
        assert_eq!(page_start(10.0, 20.0, 10.0), None);
        assert_eq!(page_start(10.0, 20.0, 29.9), None);
        assert_eq!(page_start(10.0, 20.0, 29.99), Some(29.99));
        assert_eq!(page_start(10.0, 20.0, 45.0), Some(45.0));
        assert_eq!(page_start(10.0, 20.0, 3.0), Some(3.0));
        assert_eq!(page_start(0.0, 0.0, 3.0), None);
    }

    #[test]
    fn ticks_wake_for_the_next_cut_or_page() {
        let ms = |delay: Duration| (delay.as_secs_f64() * 1000.0).round();
        assert_eq!(ms(tick_delay(1.0, Some(5.0), Some(9.0))), 100.0);
        assert_eq!(ms(tick_delay(1.0, Some(1.05), Some(9.0))), 50.0);
        assert_eq!(ms(tick_delay(1.0, Some(5.0), Some(1.06))), 40.0);
        assert_eq!(ms(tick_delay(1.0, Some(1.001), None)), 8.0);
        // Already past the point: fall back to the steady rate.
        assert_eq!(ms(tick_delay(6.0, Some(5.0), None)), 100.0);
    }

    #[test]
    fn places_the_lines_from_the_time() {
        let layout = PlayheadLayout {
            view_start: 10.0,
            px_per_sec: 50.0,
            total: 100.0,
            left: 164.0,
            width: 1000.0,
            bar: 508.0,
            heights: [14.0, 126.0],
            dark: true,
        };
        assert_eq!(layout.lines(900.0), [Some(75.0), Some(414.0)]);
        assert!(layout.lines(900.5)[1] > layout.lines(900.0)[1]);
        assert_eq!(layout.lines(0.0)[1], None);
        assert_eq!(layout.lines(60.0 * 31.0)[1], None);
        assert_eq!(layout.lines(60.0 * 30.0)[1], Some(164.0 + 998.0));
    }
}
