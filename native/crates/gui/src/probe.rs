//! Test builds only (`--features pointer-probe`): feeds a 1000 events/s pointer stream into the
//! timeline's handlers from the UI thread, so pointer work can be measured without moving the
//! user's cursor. Waits for the file named by `BORNCUT_POINTER_PROBE`; its words name the
//! scenarios to run (`hover`, `scrub`, `trim`, `reorder`, `play`, `pause`, `zoom`, `fit`), or
//! single steps `p:x,y` (press), `m:x,y` (move) and `r:x,y` (release) in canvas coordinates.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use windows_reactor::*;

use crate::Message;
use crate::timeline::RowEdge;
use crate::timeline::TimelineTrace;

/// Events per second of a high-rate mouse.
const RATE: f64 = 1000.0;
/// Seconds of movement per scenario, and of quiet after it for the queue to drain.
const MOVE: f64 = 2.0;
const SETTLE: f64 = 1.5;

/// Canvas points the scenarios use, filled in by the timeline's view.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Targets {
    pub ruler_y: f64,
    pub video_y: f64,
    pub left: f64,
    pub right: f64,
    /// Right edge of a clip near a third of the way along, and the middle of another.
    pub trim_x: f64,
    pub body_x: f64,
    /// Right edge of the clip end nearest 111 px after time zero (the recorded trim drag).
    pub edge_x: f64,
    pub start_x: f64,
    pub roll_x: f64,
    pub slow_from: f64,
    pub slow_to: f64,
    pub bar_width: f64,
}

/// What the scenarios drive: the same entry points the canvas events use.
pub(crate) trait Pointer {
    fn press(&self, x: f64, y: f64);
    fn moved(&self, x: f64, y: f64);
    fn release(&self, x: f64, y: f64);
    fn bar_press(&self, x: f64);
    fn bar_moved(&self, x: f64);
    fn bar_release(&self);
}

struct Running {
    name: String,
    started: Instant,
    sent: u64,
    released: bool,
    at: Targets,
}

#[derive(Default)]
struct State {
    queue: Vec<String>,
    running: Option<Running>,
    observation: Option<ElementObservation>,
}

#[derive(Default)]
pub(crate) struct Probe {
    targets: Rc<std::cell::Cell<Targets>>,
    state: Rc<RefCell<State>>,
}

impl Probe {
    pub(crate) fn set_targets(&self, targets: Targets) {
        self.targets.set(targets);
    }

    /// Starts watching for the trigger file once the preview panel exists.
    pub(crate) fn attach(
        &self,
        panel: &ElementRef<SwapChainPanel>,
        pointer: Rc<dyn Pointer>,
        send: Callback<Message>,
        trace: Arc<TimelineTrace>,
    ) {
        let Some(path) = std::env::var_os("BORNCUT_POINTER_PROBE") else {
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.observation.is_some() {
            return;
        }
        let shared = Rc::clone(&self.state);
        let targets = Rc::clone(&self.targets);
        state.observation = Some(panel.observe_surface(move |event| {
            if !matches!(event, SwapChainPanelEvent::Rendering) {
                return;
            }
            let mut state = shared.borrow_mut();
            if state.running.is_none() {
                if state.queue.is_empty() {
                    let Ok(words) = std::fs::read_to_string(&path) else {
                        return;
                    };
                    let _ = std::fs::remove_file(&path);
                    state.queue = words.split_whitespace().rev().map(String::from).collect();
                }
                let Some(name) = state.queue.pop() else {
                    return;
                };
                // Height drags and wheel notches as the app receives them.
                if let Some(rest) = name.strip_prefix("row:") {
                    if let Some((edge, delta)) = rest.split_once(':')
                        && let Ok(delta) = delta.parse::<f64>()
                    {
                        let edge = match edge {
                            "video" => RowEdge::Video,
                            "song" => RowEdge::Song,
                            _ => RowEdge::Card,
                        };
                        send.call(Message::TimelineRowPress { edge, y: 500.0 });
                        send.call(Message::TimelineRowMoved(500.0 + delta));
                        send.call(Message::TimelineCanvasRelease);
                    }
                    return;
                }
                if let Some(delta) = name.strip_prefix("shiftwheel:") {
                    if let Ok(delta) = delta.parse() {
                        send.call(Message::TimelineWheel {
                            delta,
                            ctrl: true,
                            alt: false,
                            shift: true,
                            horizontal: false,
                            at: crate::wheel::WheelAt { x: 0.0, y: -1.0 },
                        });
                    }
                    return;
                }
                // Song trimmer drags as `song:<from>:<to>` on a 1000 px wide trimmer.
                if let Some(rest) = name.strip_prefix("song:") {
                    if let Some((from, to)) = rest.split_once(':')
                        && let (Ok(x), Ok(to)) = (from.parse::<f64>(), to.parse::<f64>())
                    {
                        send.call(Message::SongPress { x, width: 1000.0 });
                        send.call(Message::SongMoved(to));
                        send.call(Message::TimelineCanvasRelease);
                    }
                    return;
                }
                // `add:<path>` adds a video as if it had been dropped on the window.
                if let Some(path) = name.strip_prefix("add:") {
                    let paths = path.replace('|', " ");
                    send.call(Message::Dropped(paths.split(';').map(Into::into).collect()));
                    return;
                }
                if name == "shiftz" {
                    send.call(Message::TimelineToggleFit);
                    return;
                }
                if name == "ctrl-z" {
                    crate::keys::probe_history_key(0x5a, 0x2c);
                    return;
                }
                if name == "ctrl-y" {
                    crate::keys::probe_history_key(0x59, 0x15);
                    return;
                }
                if name == "ctrl-shift-z" {
                    crate::keys::probe_key(0x5a, 0x2c, true);
                    return;
                }
                if name == "ctrl-k" {
                    crate::keys::probe_history_key(0x4b, 0x25);
                    return;
                }
                if name == "scrub-bar" {
                    send.call(Message::ScrubPress { x: 360.0, width: 1000.0 });
                    send.call(Message::ScrubMoved(420.0));
                    send.call(Message::TimelineCanvasRelease);
                    return;
                }
                if name == "snapshot" {
                    send.call(Message::ProbeHistory);
                    return;
                }
                if let Some((step, at)) = name.split_once(':') {
                    let at = at.split_once(',').and_then(|(x, y)| x.parse().ok().zip(y.parse().ok()));
                    if let Some((x, y)) = at {
                        match step {
                            "p" => pointer.press(x, y),
                            "m" => pointer.moved(x, y),
                            "r" => pointer.release(x, y),
                            _ => {}
                        }
                    }
                    trace.log("probe_step", format!("name={name}"));
                    return;
                }
                if matches!(name.as_str(), "cs" | "ct" | "trim-start" | "cb" | "roll" | "slow" | "steps" | "clicks" | "random") {
                    state.running = Some(Running {
                        name,
                        started: Instant::now(),
                        sent: 0,
                        released: false,
                        at: targets.get(),
                    });
                    return;
                }
                match name.as_str() {
                    "play" | "pause" => send.call(Message::TimelinePlayPause),
                    "zoom" => (0..4).for_each(|_| send.call(Message::TimelineZoomIn)),
                    "fit" => send.call(Message::TimelineFitAll),
                    _ => {}
                }
                trace.log("probe_begin", format!("name={name}"));
                let at = targets.get();
                match name.as_str() {
                    "scrub" => pointer.press(at.left, at.ruler_y),
                    "trim" => pointer.press(at.trim_x, at.video_y),
                    "reorder" => pointer.press(at.body_x, at.video_y),
                    _ => {}
                }
                state.running = Some(Running {
                    name,
                    started: Instant::now(),
                    sent: 0,
                    released: false,
                    at,
                });
                return;
            }
            let run = state.running.as_mut().unwrap();
            let elapsed = run.started.elapsed().as_secs_f64();
            if matches!(run.name.as_str(), "cs" | "ct" | "trim-start" | "cb" | "roll" | "slow" | "steps" | "clicks" | "random") {
                if recorded(run, elapsed, pointer.as_ref(), &send) {
                    state.running = None;
                }
                return;
            }
            let moves = !matches!(run.name.as_str(), "play" | "pause" | "zoom" | "fit");
            let due = (elapsed.min(MOVE) * RATE) as u64;
            while moves && run.sent < due {
                run.sent += 1;
                // There and back, so a trim ends on the frame it started on.
                let t = run.sent as f64 / (MOVE * RATE);
                let swing = 1.0 - (2.0 * t - 1.0).abs();
                let (x, y) = position(&run.name, run.at, swing);
                pointer.moved(x, y);
            }
            if moves && elapsed >= MOVE && !run.released {
                run.released = true;
                if run.name != "hover" {
                    let (x, y) = position(&run.name, run.at, 0.0);
                    pointer.release(x, y);
                }
                trace.log(
                    "probe_released",
                    format!("name={} events={}", run.name, run.sent),
                );
            }
            if elapsed >= MOVE + SETTLE {
                trace.log(
                    "probe_end",
                    format!("name={} events={}", run.name, run.sent),
                );
                state.running = None;
            }
        }));
    }
}

/// Screen x of time zero and of the recorded drags in the comparison with Resolve, whose window
/// was as wide as the one these run in.
const ZERO: f64 = 386.0;

/// The comparison's drag: a move every 8 ms, there and back twice in 3 s, then 40 moves to the
/// far end. `u` is the position between the two ends.
fn recorded_path(step: u64) -> f64 {
    if step <= 374 {
        (1.0 - (step as f64 / 374.0 * std::f64::consts::PI * 4.0).cos()) / 2.0
    } else {
        (step - 374) as f64 / 40.0
    }
}

/// Runs one recorded scenario; true when it is over. Moves start 100 ms after the press.
fn recorded(run: &mut Running, elapsed: f64, pointer: &dyn Pointer, send: &Callback<Message>) -> bool {
    let (every, count) = match run.name.as_str() {
        "steps" => (0.033, 60),
        "clicks" => (0.4, 10),
        "random" => (0.35, 50),
        _ => (0.008, 415),
    };
    let zero = run.at.left - 4.0;
    let ends = match run.name.as_str() {
        "cs" => (zero + 393.0 - ZERO, zero + 830.0 - ZERO, run.at.ruler_y),
        "ct" => (run.at.edge_x, run.at.edge_x - 40.0, run.at.video_y),
        "trim-start" => (run.at.start_x, run.at.start_x + 40.0, run.at.video_y),
        "roll" => (run.at.roll_x, run.at.roll_x - 40.0, run.at.video_y),
        "slow" => (run.at.slow_from, run.at.slow_to, run.at.ruler_y),
        _ => (0.0, 400.0, 0.0),
    };
    let x = |step: u64| {
        let position = if run.name == "slow" { step as f64 / (count - 1) as f64 } else { recorded_path(step) };
        ends.0 + (ends.1 - ends.0) * position
    };
    if run.sent == 0 {
        borncut_playback::mark(&format!("press {}", run.name));
        match run.name.as_str() {
            "cs" | "ct" | "trim-start" | "roll" | "slow" => pointer.press(ends.0, ends.2),
            "cb" => {
                pointer.bar_press(0.0);
                send.call(Message::ScrubPress { x: 0.0, width: run.at.bar_width });
            }
            _ => {}
        }
        run.sent = 1;
    }
    let due = (((elapsed - 0.1) / every).max(0.0) as u64).min(count);
    while run.sent <= due {
        let step = run.sent - 1;
        borncut_playback::mark(&format!("input {} {}", run.name, run.sent));
        match run.name.as_str() {
            "cs" | "ct" | "trim-start" | "roll" | "slow" => pointer.moved(x(step), ends.2),
            "cb" => pointer.bar_moved(x(step)),
            "steps" => send.call(Message::TimelineStepFrame(if run.sent <= 30 { 1 } else { -1 })),
            _ => {
                let at = if run.name == "random" {
                    let n = run.sent.wrapping_mul(2_654_435_761) as u32;
                    run.at.left + (run.at.right - run.at.left) * f64::from(n) / f64::from(u32::MAX)
                } else {
                    zero + 40.0 + 90.0 * ((run.sent * 7) % 10) as f64
                };
                pointer.press(at, run.at.ruler_y);
                pointer.release(at, run.at.ruler_y);
            }
        }
        run.sent += 1;
    }
    // Held for 1.5 s after the last move, as in the comparison.
    let end = 0.1 + every * count as f64 + 1.5;
    if elapsed < end {
        return false;
    }
    match run.name.as_str() {
        "cs" | "ct" | "trim-start" | "roll" | "slow" => pointer.release(x(count - 1), ends.2),
        "cb" => pointer.bar_release(),
        _ => {}
    }
    borncut_playback::mark(&format!("released {}", run.name));
    true
}

fn position(name: &str, at: Targets, swing: f64) -> (f64, f64) {
    let span = at.right - at.left;
    match name {
        "scrub" => (at.left + span * swing, at.ruler_y),
        "trim" => (at.trim_x - 60.0 * swing, at.video_y),
        "reorder" => (at.body_x + (at.right - at.body_x) * swing, at.video_y),
        _ => (at.left + span * swing, at.video_y),
    }
}
