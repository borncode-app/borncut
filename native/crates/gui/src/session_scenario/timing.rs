//! Timeline zoom/scroll timing workload. The trace file (BORNCUT_TIMELINE_TRACE) records
//! `timeline_us` for every render between the phase markers.
use super::*;

thread_local! {
    static STAGE: Cell<u8> = const { Cell::new(0) };
    static TICK: Cell<u32> = const { Cell::new(0) };
    static WAIT_FROM: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

pub(super) fn step(app: &mut App, context: &ComponentContext<App>) -> bool {
    match STAGE.get() {
        0 => {
            let fixture = PathBuf::from(std::env::var_os("BORNCUT_TIMING_PROJECT").unwrap());
            let mut project = Project::load(&fixture).unwrap();
            project.project_id = "timing-scenario".into();
            project.name = "project-54.json".into();
            let copy = borncut_core::local_data_dir().join("timing.borncut.json");
            project.save(&copy).unwrap();
            app.open_file(copy, context);
            assert!(matches!(app.screen, Screen::Main), "editor did not open");
            STAGE.set(1);
            false
        }
        1 => {
            let ready = app.thumbs.len() >= 16 && app.prep.is_none();
            let timed_out = WAIT_FROM.with_borrow_mut(|from| {
                let start = *from.get_or_insert_with(Instant::now);
                start.elapsed() > Duration::from_secs(12)
            });
            if !ready && !timed_out {
                return false;
            }
            WAIT_FROM.with_borrow_mut(|from| *from = None);
            TICK.set(0);
            STAGE.set(2);
            false
        }
        2 => {
            // Settle a little so the trace starts from a quiet editor.
            if TICK.replace(TICK.get() + 1) < 30 {
                return false;
            }
            app.trace.log("timing_phase", "zoom_begin");
            TICK.set(0);
            STAGE.set(3);
            false
        }
        3 => {
            let step = TICK.get();
            if step < 40 {
                let message = if step % 2 == 0 {
                    Message::TimelineZoomIn
                } else {
                    Message::TimelineZoomOut
                };
                app.update(message, context);
                TICK.set(step + 1);
                return false;
            }
            app.trace.log("timing_phase", "zoom_end");
            TICK.set(0);
            STAGE.set(4);
            false
        }
        4 => {
            // Zoom in a few steps from Fit, then start the scroll workload.
            let tick = TICK.get();
            if tick < 8 {
                if tick < 4 {
                    app.update(Message::TimelineZoomIn, context);
                }
                TICK.set(tick + 1);
                return false;
            }
            app.trace.log("timing_phase", "scroll_begin");
            TICK.set(0);
            STAGE.set(5);
            false
        }
        5 => {
            let step = TICK.get();
            if step < 40 {
                let delta = if step % 2 == 0 { 100 } else { -100 };
                let width = app.timeline.width;
                app.update(
                    Message::TimelineWheel {
                        delta,
                        ctrl: false,
                        alt: false,
                        shift: false,
                        horizontal: false,
                        at: crate::wheel::WheelAt {
                            x: width * 0.6,
                            y: 80.0,
                        },
                    },
                    context,
                );
                TICK.set(step + 1);
                return false;
            }
            app.trace.log("timing_phase", "scroll_end");
            TICK.set(0);
            STAGE.set(6);
            false
        }
        6 => {
            if TICK.replace(TICK.get() + 1) < 10 {
                return false;
            }
            true
        }
        _ => true,
    }
}
