//! Optional event trace for measurements. Set `BORNCUT_PLAYBACK_TRACE` to a file path and every
//! engine thread appends one line per event: microseconds since the first event, then the text.
//! Without the variable nothing is written and the calls cost one atomic load.

use std::fmt::Arguments;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

struct Sink {
    start: Instant,
    lines: Sender<String>,
}

static SINK: OnceLock<Option<Sink>> = OnceLock::new();

fn sink() -> Option<&'static Sink> {
    SINK.get_or_init(|| {
        let path = std::env::var_os("BORNCUT_PLAYBACK_TRACE")?;
        let mut out = BufWriter::new(File::create(path).ok()?);
        let start = Instant::now();
        // Wall-clock time at 0, to align this trace with the app's timeline trace.
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros();
        let _ = writeln!(out, "0 trace_start unix_us={unix}");
        let _ = out.flush();
        Some(Sink {
            start,
            lines: writer(out),
        })
    })
    .as_ref()
}

/// The file is written on its own thread: a slow disk must not stall the engine it measures.
fn writer(mut out: BufWriter<File>) -> Sender<String> {
    let (lines, inbox) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        while let Ok(line) = inbox.recv() {
            let _ = writeln!(out, "{line}");
            for line in inbox.try_iter() {
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
        }
    });
    lines
}

pub fn enabled() -> bool {
    sink().is_some()
}

/// Appends one line. Written and flushed as soon as the disk allows.
pub fn event(args: Arguments) {
    if let Some(sink) = sink() {
        let micros = sink.start.elapsed().as_micros();
        let _ = sink.lines.send(format!("{micros} {args}"));
    }
}

/// Microseconds since the trace started, for fields that need an absolute time.
pub fn micros(at: Instant) -> u128 {
    sink().map_or(0, |sink| {
        at.saturating_duration_since(sink.start).as_micros()
    })
}
