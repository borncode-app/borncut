//! Moving along the timeline: the short glide after a wheel notch and the position indicator
//! that shows while the view moves and then fades. Both run on the display's frames, which are
//! listened to only while one of them has something to do. The indicator is drawn by the
//! compositor, so fading never rebuilds the page.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_core::Interface;
use windows_numerics::{Vector2, Vector3};
use windows_reactor::*;

use crate::Message;
use crate::composition_bindings::Color;
use crate::pointer::{Sprite, create_sprite};

/// How much of the visible width one wheel notch moves.
pub(crate) const NOTCH: f64 = 0.12;
const GLIDE: Duration = Duration::from_millis(110);
const STAY: f64 = 0.8;
const FADE: f64 = 0.2;
const THICK: f64 = 4.0;
const SHORTEST: f64 = 24.0;
const OPACITY: f64 = 0.45;
/// The bar and its two rounded ends.
const PARTS: usize = 3;

/// A movement of the view start from one time to another, easing out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Glide {
    from: f64,
    pub(crate) to: f64,
    started: Instant,
    /// The view start this glide set last; another means something else moved the view.
    pub(crate) set: f64,
}

impl Glide {
    pub(crate) fn new(from: f64, to: f64, now: Instant) -> Self {
        Self {
            from,
            to,
            started: now,
            set: from,
        }
    }

    /// The view start at `now`, and whether the glide is over.
    pub(crate) fn at(&self, now: Instant) -> (f64, bool) {
        let t = (now.saturating_duration_since(self.started).as_secs_f64()
            / GLIDE.as_secs_f64())
        .min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        (self.from + (self.to - self.from) * eased, t >= 1.0)
    }
}

/// What the view is showing, in seconds, and where the canvas has its time axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shown {
    pub(crate) start: f64,
    pub(crate) span: f64,
    pub(crate) total: f64,
    /// Canvas x of the time axis and its width.
    pub(crate) left: f64,
    pub(crate) width: f64,
    /// Canvas height.
    pub(crate) height: f64,
    pub(crate) dark: bool,
}

impl Shown {
    fn scrolls(&self) -> bool {
        self.total > 0.0 && self.width > SHORTEST && self.span < self.total - 1e-6
    }

    /// The indicator's `(left, width)` on the canvas.
    fn thumb(&self) -> (f64, f64) {
        let width = (self.width * self.span / self.total).clamp(SHORTEST, self.width);
        let travel = self.total - self.span;
        let part = (self.start / travel).clamp(0.0, 1.0);
        (self.left + part * (self.width - width), width)
    }
}

/// How opaque the indicator is `age` seconds after the last movement; `None` once it is gone.
fn fade(age: f64) -> Option<f64> {
    (age < STAY + FADE).then(|| ((STAY + FADE - age) / FADE).min(1.0))
}

#[derive(Default)]
struct State {
    sprites: [Option<Sprite>; PARTS],
    shown: Option<Shown>,
    moved: Option<Instant>,
    alpha: u8,
    gliding: bool,
    /// A glide frame is queued and not yet handled.
    in_flight: bool,
    frames: Option<ElementObservation>,
    panel: Option<ElementRef<SwapChainPanel>>,
    send: Option<Callback<Message>>,
}

impl State {
    fn place(&mut self) {
        let Some(shown) = self.shown.filter(Shown::scrolls) else {
            return;
        };
        let (left, width) = shown.thumb();
        let top = shown.height - THICK;
        let parts = [
            (left + 1.0, top, width - 2.0, THICK),
            (left, top + 1.0, 1.0, THICK - 2.0),
            (left + width - 1.0, top + 1.0, 1.0, THICK - 2.0),
        ];
        for (sprite, (x, y, w, h)) in self.sprites.iter().zip(parts) {
            if let Some(sprite) = sprite {
                let _ = sprite.visual.SetOffset(Vector3 {
                    x: x as f32,
                    y: y as f32,
                    z: 0.0,
                });
                let _ = sprite.visual.SetSize(Vector2 {
                    x: w as f32,
                    y: h as f32,
                });
            }
        }
    }

    fn paint(&mut self, opacity: f64) {
        let dark = self.shown.is_none_or(|shown| shown.dark);
        let value = if dark { 255 } else { 0 };
        let alpha = (opacity * OPACITY * 255.0).round() as u8;
        if alpha == self.alpha {
            return;
        }
        self.alpha = alpha;
        for sprite in self.sprites.iter().flatten() {
            let _ = sprite.brush.SetColor(Color {
                a: alpha,
                r: value,
                g: value,
                b: value,
            });
            let _ = sprite.visual.SetIsVisible(alpha > 0);
        }
    }

    /// One display frame: a glide step and the indicator's fade. Returns what to send.
    fn frame(&mut self, now: Instant) -> Option<Message> {
        if let Some(moved) = self.moved {
            match fade(now.saturating_duration_since(moved).as_secs_f64()) {
                Some(opacity) => self.paint(opacity),
                None => {
                    self.paint(0.0);
                    self.moved = None;
                }
            }
        }
        if self.gliding {
            return (!std::mem::replace(&mut self.in_flight, true)).then_some(Message::ScrollFrame);
        }
        // Nothing left to do: the app drops the frame subscription (not from inside it).
        (self.moved.is_none()).then_some(Message::ScrollIdle)
    }
}

struct Host {
    element: ElementRef<Grid>,
    _observation: ElementObservation,
}

#[derive(Clone)]
pub(crate) struct Scroller {
    state: Rc<RefCell<State>>,
    hosts: Rc<[Host; PARTS]>,
}

impl Scroller {
    pub(crate) fn new() -> Self {
        let state = Rc::new(RefCell::new(State::default()));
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
                        state.alpha = 0;
                        state.place();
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

    /// One `Grid` per rectangle, placed at the canvas's top left.
    pub(crate) fn hosts(&self) -> impl Iterator<Item = &ElementRef<Grid>> {
        self.hosts.iter().map(|host| &host.element)
    }

    /// Called by the view with what it is drawing: a change of position or zoom shows the
    /// indicator. Nothing shows when the whole timeline fits.
    pub(crate) fn set_shown(
        &self,
        shown: Shown,
        send: Callback<Message>,
        panel: &ElementRef<SwapChainPanel>,
    ) {
        let mut state = self.state.borrow_mut();
        state.send = Some(send);
        state.panel = Some(panel.clone());
        let before = state.shown.replace(shown);
        if before == Some(shown) {
            return;
        }
        state.place();
        let moved = before.is_some_and(|before| {
            (before.start - shown.start).abs() > 1e-6 || (before.span - shown.span).abs() > 1e-6
        });
        if !shown.scrolls() {
            state.moved = None;
            state.paint(0.0);
        } else if moved {
            state.moved = Some(Instant::now());
            state.paint(1.0);
            drop(state);
            self.listen();
        }
    }

    /// Starts or ends the glide frames.
    pub(crate) fn glide(&self, on: bool) {
        self.state.borrow_mut().gliding = on;
        if on {
            self.listen();
        }
    }

    /// The app handled a glide frame.
    pub(crate) fn handled(&self) {
        self.state.borrow_mut().in_flight = false;
    }

    /// Stops listening once nothing moves or fades.
    pub(crate) fn idle(&self) {
        let mut state = self.state.borrow_mut();
        if !state.gliding && state.moved.is_none() {
            state.frames = None;
        }
    }

    fn listen(&self) {
        let mut state = self.state.borrow_mut();
        if state.frames.is_some() {
            return;
        }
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
                    state.frame(Instant::now()).zip(state.send.clone())
                };
                if let Some((message, send)) = next {
                    send.call(message);
                }
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glide_eases_to_its_target_in_a_tenth_of_a_second() {
        let now = Instant::now();
        let glide = Glide::new(10.0, 20.0, now);
        assert_eq!(glide.at(now), (10.0, false));
        let (middle, done) = glide.at(now + GLIDE / 2);
        assert!(middle > 18.0 && middle < 20.0 && !done);
        assert_eq!(glide.at(now + GLIDE), (20.0, true));
    }

    #[test]
    fn the_indicator_follows_the_view_and_fades_after_it_stops() {
        assert_eq!(fade(0.0), Some(1.0));
        assert!(fade(STAY).unwrap() > 0.999);
        assert!((fade(STAY + FADE / 2.0).unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(fade(STAY + FADE), None);
        let mut shown = Shown {
            start: 0.0,
            span: 10.0,
            total: 100.0,
            left: 200.0,
            width: 900.0,
            height: 100.0,
            dark: true,
        };
        assert_eq!(shown.thumb(), (200.0, 90.0));
        shown.start = 90.0;
        assert_eq!(shown.thumb(), (1010.0, 90.0));
        // A long timeline keeps a visible length.
        shown.total = 10_000.0;
        assert_eq!(shown.thumb().1, SHORTEST);
        shown.total = 10.0;
        assert!(!shown.scrolls());
    }
}
