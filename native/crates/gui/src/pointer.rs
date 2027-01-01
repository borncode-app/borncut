//! Pointer input of the timeline card. A message rebuilds the whole view, so moves send none
//! unless something is being dragged: hover is kept here and its highlight is drawn by
//! composition visuals (the cursor comes from static zones in the canvas). While dragging, moves
//! are merged to one message per composition frame, and release delivers the final position first.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use borncut_core::timeline_edit::{EditKind, EditPoint, TimelineLayout, TimelineView};
use windows_core::Interface;
use windows_numerics::{Vector2, Vector3};
use windows_reactor::*;

use crate::Message;
use crate::rows::{canvas_h, song_h, song_top, video_h};
use crate::composition_bindings::{Color, CompositionColorBrush, Compositor, Visual};
use crate::timeline::{
    HEADER_W, RANGE_LANE_H, RANGE_LANE_TOP, SongEdges, TimelineHover,
    TimelineState, VIDEO_TOP, hover_target_at, visible_px_span,
};

/// Marks a move of a height drag, whose position is one window coordinate.
const ROW: f64 = -2.0;
/// Marks a move on the song trimmer, whose position is along its width.
const SONG: f64 = -3.0;
/// Marks a move of the panel edge, whose position is one window coordinate.
const PANEL: f64 = -4.0;
/// Marks a move on the scrub bar, whose position is along its width.
const SCRUB: f64 = -5.0;
/// Without composition frames for this long, a pending drag move is sent from the move itself.
const STALLED: Duration = Duration::from_millis(100);
/// Highlight rectangles: four outline sides (or the range lane fill), the hovered edge line and
/// the selected edit point's line.
const RECTS: usize = 6;

/// The drag moves waiting for the next composition frame.
#[derive(Debug, Default)]
struct Moves {
    pressed: bool,
    pending: Option<(f64, f64)>,
    /// Send the last position again each frame: a drag is scrolling the view.
    repeat: bool,
    sent: Option<(f64, f64)>,
    /// A move message is queued and not yet handled.
    in_flight: bool,
}

impl Moves {
    fn press(&mut self, x: f64, y: f64) {
        *self = Self {
            pressed: true,
            sent: Some((x, y)),
            ..Self::default()
        };
    }

    fn moved(&mut self, x: f64, y: f64) {
        self.pending = Some((x, y));
    }

    /// The move to send on this composition frame.
    fn frame(&mut self) -> Option<(f64, f64)> {
        if self.in_flight {
            return None;
        }
        let next = match self.pending.take() {
            Some(next) if self.repeat || Some(next) != self.sent => next,
            None if self.repeat => self.sent?,
            _ => return None,
        };
        self.sent = Some(next);
        self.in_flight = true;
        Some(next)
    }

    /// Ends the drag. `None` when nothing was pressed; otherwise the position still to deliver,
    /// taken from the release event when it has one.
    fn release(&mut self, at: Option<(f64, f64)>) -> Option<Option<(f64, f64)>> {
        if !std::mem::replace(&mut self.pressed, false) {
            return None;
        }
        let last = at.or(self.pending).filter(|last| Some(*last) != self.sent);
        self.pending = None;
        Some(last)
    }
}

/// What the timeline drew last, to resolve hover against.
pub(crate) struct Scene {
    pub layout: TimelineLayout,
    pub view: TimelineView,
    pub has_music: bool,
    /// Song strip span in track pixels.
    pub song: Option<(f64, f64)>,
    pub song_edges: SongEdges,
    pub dark: bool,
    pub selected: Option<usize>,
    pub edit: Option<EditLine>,
}

/// The selected edit point; `dragging` while it is being trimmed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EditLine {
    pub point: EditPoint,
    pub dragging: bool,
    pub at_limit: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Tint {
    /// White on dark, black on light.
    #[default]
    Plain,
    Accent,
    /// The edge that will move.
    Green,
    /// No more footage.
    Red,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    tint: Tint,
    opacity: f64,
}

fn outline(left: f64, right: f64, top: f64, height: f64) -> [Option<Rect>; RECTS] {
    let side = |x: f64, y: f64, w: f64, h: f64| {
        Some(Rect {
            x,
            y,
            w,
            h,
            tint: Tint::Plain,
            opacity: 0.35,
        })
    };
    let x = HEADER_W + left;
    let w = right - left;
    [
        side(x, top, w, 1.0),
        side(x, top + height - 1.0, w, 1.0),
        side(x, top + 1.0, 1.0, height - 2.0),
        side(x + w - 1.0, top + 1.0, 1.0, height - 2.0),
        None,
        None,
    ]
}

/// The line on the edge an edit moves: left of the cut for an end, right of it for a start,
/// both sides for a roll.
fn edit_line(point: EditPoint, width: f64, scene: &Scene) -> Option<Rect> {
    let clip = scene.layout.clips.get(point.clip)?;
    let (x, before, after) = match point.kind {
        EditKind::End => (scene.view.x(clip.end_time()), width, 0.0),
        EditKind::Start => (scene.view.x(clip.start_time()), 0.0, width),
        EditKind::Roll => (scene.view.x(clip.end_time()), width, width),
    };
    let track = scene.view.width;
    if !(-0.5..=track + 0.5).contains(&x) {
        return None;
    }
    let left = (x - before).clamp(0.0, (track - before - after).max(0.0));
    Some(Rect {
        x: HEADER_W + left,
        y: VIDEO_TOP,
        w: before + after,
        h: video_h(),
        tint: Tint::Green,
        opacity: 1.0,
    })
}

fn highlight(target: TimelineHover, scene: &Scene) -> [Option<Rect>; RECTS] {
    let view = &scene.view;
    let width = view.width;
    match target {
        TimelineHover::Clip(index)
        | TimelineHover::TrimStart(index)
        | TimelineHover::TrimEnd(index)
        | TimelineHover::Roll(index) => {
            let Some(clip) = scene.layout.clips.get(index) else {
                return [None; RECTS];
            };
            let (start, end) = (view.x(clip.start_time()), view.x(clip.end_time()));
            let Some((left, right)) = visible_px_span(start, end, width) else {
                return [None; RECTS];
            };
            let kind = match target {
                TimelineHover::TrimStart(_) => Some(EditKind::Start),
                TimelineHover::TrimEnd(_) => Some(EditKind::End),
                TimelineHover::Roll(_) => Some(EditKind::Roll),
                _ => None,
            };
            let mut rects = match kind {
                Some(EditKind::Roll) => [None; RECTS],
                _ => outline(left, right, VIDEO_TOP, video_h()),
            };
            // Thinner and dimmer than the selected one.
            rects[4] = kind.and_then(|kind| {
                edit_line(EditPoint { clip: index, kind }, 2.0, scene)
                    .map(|line| Rect { opacity: 0.65, ..line })
            });
            rects
        }
        TimelineHover::Song | TimelineHover::SongStart | TimelineHover::SongEnd => {
            match scene.song {
                Some((left, right)) if right > left + 0.5 => {
                    let mut rects = outline(left, right, song_top(), song_h());
                    let x = match target {
                        TimelineHover::SongStart => Some(left),
                        TimelineHover::SongEnd => Some(right - 2.0),
                        _ => None,
                    };
                    rects[4] = x.map(|x| Rect {
                        x: HEADER_W + x,
                        y: song_top(),
                        w: 2.0,
                        h: song_h(),
                        tint: Tint::Green,
                        opacity: 0.65,
                    });
                    rects
                }
                _ => [None; RECTS],
            }
        }
        TimelineHover::RangeLane => {
            let mut rects = [None; RECTS];
            rects[0] = Some(Rect {
                x: HEADER_W,
                y: RANGE_LANE_TOP,
                w: width,
                h: RANGE_LANE_H,
                tint: Tint::Accent,
                opacity: 0.18,
            });
            rects
        }
        _ => [None; RECTS],
    }
}

/// The XAML accent fill: a lighter shade on dark, a darker one on light.
pub(crate) fn accent(dark: bool) -> (u8, u8, u8) {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent");
    let value = wide("AccentPalette");
    let mut palette = [0u8; 32];
    let mut size = palette.len() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            palette.as_mut_ptr().cast(),
            &mut size,
        )
    };
    // Entries run Light3, Light2, Light1, Accent, Dark1, ...
    let at = if dark { 4 } else { 16 };
    if status == 0 && size as usize >= at + 3 {
        (palette[at], palette[at + 1], palette[at + 2])
    } else if dark {
        (0x60, 0xCD, 0xFF)
    } else {
        (0x00, 0x5F, 0xB8)
    }
}

pub(crate) struct Sprite {
    pub(crate) visual: Visual,
    pub(crate) brush: CompositionColorBrush,
}

pub(crate) fn create_sprite(compositor: &windows_core::IUnknown) -> windows_core::Result<Sprite> {
    let compositor: Compositor = compositor.cast()?;
    let brush = compositor.CreateColorBrushWithColor(Color {
        a: 0,
        r: 0,
        g: 0,
        b: 0,
    })?;
    let sprite = compositor.CreateSpriteVisual()?;
    sprite.SetBrush(&brush)?;
    let visual: Visual = sprite.cast()?;
    visual.SetIsVisible(false)?;
    Ok(Sprite { visual, brush })
}

#[derive(Default)]
struct State {
    moves: Moves,
    /// Pointer in canvas coordinates (`y` is -1 outside it) and over the overview strip.
    x: f64,
    y: f64,
    over_canvas: bool,
    scene: Option<Scene>,
    sprites: [Option<Sprite>; RECTS],
    shown: [Option<Rect>; RECTS],
    dark: bool,
    accent: (u8, u8, u8),
    frames: Option<ElementObservation>,
    last_frame: Option<Instant>,
    send: Option<Callback<Message>>,
    panel: Option<ElementRef<SwapChainPanel>>,
}

impl State {
    fn draw(&mut self) {
        let dragging = self
            .scene
            .as_ref()
            .and_then(|scene| scene.edit)
            .is_some_and(|edit| edit.dragging);
        let mut wanted = match &self.scene {
            Some(scene) if self.over_canvas && !dragging => {
                let x = self.x - HEADER_W;
                let target = hover_target_at(
                    x,
                    self.y,
                    &scene.layout,
                    &scene.view,
                    scene.has_music,
                    scene.selected,
                );
                let target = match (target, scene.song_edges.at(x)) {
                    (TimelineHover::Song, Some(true)) => TimelineHover::SongEnd,
                    (TimelineHover::Song, Some(false)) => TimelineHover::SongStart,
                    _ => target,
                };
                highlight(target, scene)
            }
            _ => [None; RECTS],
        };
        wanted[5] = self.scene.as_ref().and_then(|scene| {
            let edit = scene.edit?;
            edit_line(edit.point, 3.0, scene).map(|line| Rect {
                tint: if edit.at_limit { Tint::Red } else { Tint::Green },
                ..line
            })
        });
        let dark = self.scene.as_ref().is_none_or(|scene| scene.dark);
        if dark != self.dark || self.accent == (0, 0, 0) {
            self.dark = dark;
            self.accent = accent(dark);
            self.shown = [None; RECTS];
            for sprite in self.sprites.iter().flatten() {
                let _ = sprite.visual.SetIsVisible(false);
            }
        }
        for (index, rect) in wanted.into_iter().enumerate() {
            let Some(sprite) = &self.sprites[index] else {
                continue;
            };
            if self.shown[index] == rect {
                continue;
            }
            let Some(rect) = rect else {
                if sprite.visual.SetIsVisible(false).is_ok() {
                    self.shown[index] = None;
                }
                continue;
            };
            let (r, g, b) = match rect.tint {
                Tint::Accent => self.accent,
                Tint::Plain if dark => (255, 255, 255),
                Tint::Plain => (0, 0, 0),
                Tint::Green => (0x3D, 0xDC, 0x84),
                Tint::Red => (0xFF, 0x5A, 0x4E),
            };
            let a = (rect.opacity * 255.0).round() as u8;
            let drawn = sprite
                .brush
                .SetColor(Color { a, r, g, b })
                .and_then(|()| {
                    sprite.visual.SetOffset(Vector3 {
                        x: rect.x as f32,
                        y: rect.y as f32,
                        z: 0.0,
                    })
                })
                .and_then(|()| {
                    sprite.visual.SetSize(Vector2 {
                        x: rect.w as f32,
                        y: rect.h as f32,
                    })
                })
                .and_then(|()| sprite.visual.SetIsVisible(true));
            if drawn.is_ok() {
                self.shown[index] = Some(rect);
            }
        }
    }

    fn move_message(at: (f64, f64)) -> Message {
        if at.1 == SCRUB {
            Message::ScrubMoved(at.0)
        } else if at.1 == PANEL {
            Message::PanelGripMoved(at.0)
        } else if at.1 == SONG {
            Message::SongMoved(at.0)
        } else if at.1 == ROW {
            Message::TimelineRowMoved(at.0)
        } else {
            Message::TimelinePointerMoved { x: at.0, y: at.1 }
        }
    }
}

struct Host {
    element: ElementRef<Grid>,
    _observation: ElementObservation,
}

/// Shared with the canvas and overview event handlers, which run on the UI thread.
pub(crate) struct PointerGate {
    state: Rc<RefCell<State>>,
    hosts: Rc<[Host; RECTS]>,
}

impl Clone for PointerGate {
    fn clone(&self) -> Self {
        Self {
            state: Rc::clone(&self.state),
            hosts: Rc::clone(&self.hosts),
        }
    }
}

impl PointerGate {
    pub(crate) fn new() -> Self {
        let state = Rc::new(RefCell::new(State {
            y: -1.0,
            ..State::default()
        }));
        let hosts = std::array::from_fn(|index| {
            let element: ElementRef<Grid> = ElementRef::new();
            let shared = Rc::clone(&state);
            let target = element.clone();
            let observation = element.observe_composition_host(move |event| {
                if let CompositionHostEvent::Ready { compositor, .. } = event {
                    let Ok(sprite) = create_sprite(&compositor) else {
                        return;
                    };
                    let Ok(child) = sprite.visual.cast() else {
                        return;
                    };
                    if target.request_set_child_visual(Some(child), |_| {}) {
                        let mut state = shared.borrow_mut();
                        state.sprites[index] = Some(sprite);
                        state.shown[index] = None;
                        state.draw();
                    }
                }
            });
            Host {
                element,
                _observation: observation,
            }
        });
        Self {
            state,
            hosts: Rc::new(hosts),
        }
    }

    /// One `Grid` per highlight rectangle, placed at the canvas's top left.
    pub(crate) fn hosts(&self) -> impl Iterator<Item = &ElementRef<Grid>> {
        self.hosts.iter().map(|host| &host.element)
    }

    /// Called by the view with what it is drawing.
    pub(crate) fn set_scene(
        &self,
        scene: Scene,
        send: Callback<Message>,
        panel: &ElementRef<SwapChainPanel>,
    ) {
        let mut state = self.state.borrow_mut();
        state.scene = Some(scene);
        state.send = Some(send);
        state.panel = Some(panel.clone());
        state.draw();
    }

    /// Gives the timeline state the pointer position the handlers kept from it.
    pub(crate) fn sync(&self, timeline: &mut TimelineState) {
        let state = self.state.borrow();
        if state.scene.is_none() {
            return;
        }
        timeline.hover_x = (state.x - HEADER_W).clamp(-HEADER_W, timeline.width.max(0.0));
        timeline.hover_y = state.y;
    }

    /// Keeps drag moves coming while the pointer rests where a drag scrolls the view.
    pub(crate) fn set_repeat(&self, repeat: bool) {
        self.state.borrow_mut().moves.repeat = repeat;
    }

    /// The app handled a drag move.
    pub(crate) fn handled(&self) {
        self.state.borrow_mut().moves.in_flight = false;
    }

    pub(crate) fn canvas_entered(&self, x: f64, y: f64) {
        self.point(x, y);
    }

    /// The canvas's children pass their own exits up, so only a position outside it counts.
    pub(crate) fn canvas_exited(&self, x: f64, y: f64) {
        let width = self
            .state
            .borrow()
            .scene
            .as_ref()
            .map(|scene| scene.view.width);
        if width.is_some_and(|width| {
            (0.0..canvas_h()).contains(&y) && (0.0..HEADER_W + width).contains(&x)
        }) {
            return;
        }
        let mut state = self.state.borrow_mut();
        state.over_canvas = false;
        state.y = -1.0;
        state.draw();
    }

    fn point(&self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            let mut state = self.state.borrow_mut();
            state.x = x;
            state.y = y;
            state.over_canvas = true;
            state.draw();
        }
    }

    /// A press on the song trimmer; the release goes through `TimelineCanvasRelease`.
    pub(crate) fn press_song(&self, x: f64) {
        self.collect(x, SONG);
    }

    pub(crate) fn moved_song(&self, x: f64) {
        self.queue(x, SONG);
    }

    /// A press on the scrub bar, along its width.
    pub(crate) fn press_scrub(&self, x: f64) {
        self.collect(x, SCRUB);
    }

    pub(crate) fn moved_scrub(&self, x: f64) {
        self.queue(x, SCRUB);
    }

    /// A press on the panel edge, in window coordinates.
    pub(crate) fn press_panel(&self, window_x: f64) {
        self.collect(window_x, PANEL);
    }

    pub(crate) fn moved_panel(&self, window_x: f64) {
        self.queue(window_x, PANEL);
    }

    /// A press on a row divider, in window coordinates.
    pub(crate) fn press_row(&self, window_y: f64) {
        self.collect(window_y, ROW);
    }

    pub(crate) fn moved_row(&self, window_y: f64) {
        self.queue(window_y, ROW);
    }

    /// Starts collecting the moves of a press; the caller sends the press itself.
    pub(crate) fn press(&self, x: f64, y: f64) {
        self.point(x, y);
        self.collect(x, y);
    }

    fn collect(&self, x: f64, y: f64) {
        let mut state = self.state.borrow_mut();
        state.moves.press(x, y);
        state.last_frame = Some(Instant::now());
        let shared = Rc::downgrade(&self.state);
        state.frames = state.panel.as_ref().map(|panel| {
            panel.observe_surface(move |event| {
                if !matches!(event, SwapChainPanelEvent::Rendering) {
                    return;
                }
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let next = {
                    let mut state = shared.borrow_mut();
                    state.last_frame = Some(Instant::now());
                    state.moves.frame().zip(state.send.clone())
                };
                if let Some((at, send)) = next {
                    send.call(State::move_message(at));
                }
            })
        });
    }

    /// A move in canvas coordinates.
    pub(crate) fn moved(&self, x: f64, y: f64) {
        if !x.is_finite() {
            return;
        }
        self.point(x, y);
        self.queue(x, y);
    }

    /// Sends a drag move with the next composition frame.
    fn queue(&self, x: f64, y: f64) {
        let next = {
            let mut state = self.state.borrow_mut();
            if !state.moves.pressed {
                return;
            }
            state.moves.moved(x, y);
            if state.last_frame.is_none_or(|at| at.elapsed() > STALLED) {
                state.moves.frame().zip(state.send.clone())
            } else {
                None
            }
        };
        if let Some((at, send)) = next {
            send.call(State::move_message(at));
        }
    }

    /// Ends a press: the final position first, then the release itself. `at` is where the
    /// pointer was released, when the event says.
    pub(crate) fn release(&self, at: Option<(f64, f64)>) {
        let next = {
            let mut state = self.state.borrow_mut();
            state.frames = None;
            state.moves.release(at).zip(state.send.clone())
        };
        if let Some((last, send)) = next {
            if let Some(last) = last {
                send.call(State::move_message(last));
            }
            send.call(Message::TimelineCanvasRelease);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_between_two_frames_become_one() {
        let mut moves = Moves::default();
        moves.press(1.0, 2.0);
        for x in 2..18 {
            moves.moved(f64::from(x), 2.0);
        }
        assert_eq!(moves.frame(), Some((17.0, 2.0)));
        assert_eq!(moves.frame(), None);
        // Nothing more is sent until the last one was handled.
        moves.moved(20.0, 2.0);
        assert_eq!(moves.frame(), None);
        moves.in_flight = false;
        assert_eq!(moves.frame(), Some((20.0, 2.0)));
    }

    #[test]
    fn release_delivers_the_final_position_once() {
        let mut moves = Moves::default();
        moves.press(1.0, 2.0);
        moves.moved(5.0, 2.0);
        assert_eq!(moves.release(Some((6.0, 2.0))), Some(Some((6.0, 2.0))));
        assert_eq!(moves.release(Some((6.0, 2.0))), None);

        moves.press(1.0, 2.0);
        moves.moved(9.0, 2.0);
        // Capture lost: no position of its own, so the pending one counts.
        assert_eq!(moves.release(None), Some(Some((9.0, 2.0))));

        moves.press(1.0, 2.0);
        moves.moved(4.0, 2.0);
        assert_eq!(moves.frame(), Some((4.0, 2.0)));
        assert_eq!(moves.release(Some((4.0, 2.0))), Some(None));
    }
}
