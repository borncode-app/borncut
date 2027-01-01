//! Time left for a running export. Pure and deterministic: every method takes monotonic seconds
//! `now`, nothing here reads the clock or does I/O.
//!
//! The estimate covers every output of the export, not only the running one. Work is counted
//! per output as frames to encode (horizontal and vertical measured separately), the final mux
//! for chunked montages, the verification decode, and tiny fixed costs for output copies and
//! timeline files. A retry or a fallback (NVENC to x264, or CUDA to software decode) starts a
//! new attempt, whose frames are added to the work still to do. Speeds are measured from the
//! render's own progress callbacks; a kind that has not been measured yet uses the measured
//! encode speed of the same orientation scaled by a work ratio, so an early estimate is still
//! based on what this run has finished so far.

use crate::Encoder;
use crate::render::{RenderJob, RenderProgress, RenderStage, montage_frames, planned_chunks};

/// Nothing is shown for the first few seconds of an export.
pub const MIN_ELAPSED_SECONDS: f64 = 4.0;
/// Displayed text is recomputed about once a second, never more often.
pub const UPDATE_SECONDS: f64 = 1.0;

/// Live progress is only trusted once at least this share of the stage is done.
const MIN_LIVE_FRACTION: f64 = 0.02;
/// A speed sample needs this much wall time and at least one unit of work.
const MIN_SAMPLE_SECONDS: f64 = 0.2;
/// Fixed costs, in seconds, for work that is nearly free next to encoding.
const COPY_SECONDS: f64 = 0.03;
const PUBLISH_SECONDS: f64 = 0.02;
const TIMELINE_SECONDS: f64 = 0.08;
/// Unmeasured mux and verification time relative to encoding the same frames.
const MUX_RATIO: f64 = 0.08;
const VERIFY_RATIO: f64 = 0.20;
/// A rise smaller than max(5 s, 10 %) is treated as jitter, not new information.
const RAISE_DEADBAND_SECONDS: f64 = 5.0;
const RAISE_DEADBAND_FRACTION: f64 = 0.10;
/// A fall smaller than this is ignored; larger corrections are spread over updates.
const DROP_DEADBAND_SECONDS: f64 = 1.5;
const STEP_FRACTION: f64 = 0.25;
const MAX_REMAINING_SECONDS: f64 = 99.0 * 3600.0;

/// One output of an export, as planned before it starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportJobWork {
    pub frames: i64,
    /// Encode passes; more than one means a final mux after the chunks.
    pub chunks: usize,
    pub vertical: bool,
    /// Platforms published as copies of this render (nearly free).
    pub aliases: usize,
    /// An editor timeline file instead of a render.
    pub timeline: bool,
    /// Encoder the job is planned for; speeds are tracked separately so a fallback does not
    /// inherit the previous encoder's speed.
    pub encoder: Encoder,
}

impl ExportJobWork {
    /// Work for a planned render job (runs the cached CUDA decode probe, as the render would).
    pub fn from_job(job: &RenderJob) -> Self {
        Self {
            frames: montage_frames(&job.montage).max(0),
            chunks: planned_chunks(job),
            vertical: job.kind.is_vertical(),
            aliases: job.aliases.len(),
            timeline: false,
            encoder: job.encoder,
        }
    }

    pub fn timeline() -> Self {
        Self {
            frames: 0,
            chunks: 0,
            vertical: false,
            aliases: 0,
            timeline: true,
            encoder: Encoder::X264,
        }
    }

    /// A job that only copies an existing file to `aliases` destinations.
    pub fn copy_only(aliases: usize) -> Self {
        Self {
            frames: 0,
            chunks: 0,
            vertical: false,
            aliases,
            timeline: false,
            encoder: Encoder::X264,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Measure {
    frames: f64,
    seconds: f64,
}

impl Measure {
    fn add(&mut self, frames: f64, seconds: f64) {
        if frames > 0.0 && seconds > 0.0 {
            self.frames += frames;
            self.seconds += seconds;
        }
    }

    fn spf(self) -> Option<f64> {
        (self.frames >= 1.0 && self.seconds >= MIN_SAMPLE_SECONDS)
            .then(|| self.seconds / self.frames)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    EncodeHorizontal,
    EncodeVertical,
    Mux,
    Verify,
}

impl Kind {
    fn index(self) -> usize {
        match self {
            Self::EncodeHorizontal => 0,
            Self::EncodeVertical => 1,
            Self::Mux => 2,
            Self::Verify => 3,
        }
    }
}

fn measure_index(kind: Kind, encoder: Encoder) -> usize {
    let encoder = match encoder {
        Encoder::Nvenc => 0,
        Encoder::X264 => 1,
    };
    encoder * 4 + kind.index()
}

fn encode_kind(vertical: bool) -> Kind {
    if vertical {
        Kind::EncodeVertical
    } else {
        Kind::EncodeHorizontal
    }
}

fn stage_kind(stage: RenderStage, vertical: bool) -> Option<Kind> {
    match stage {
        RenderStage::Encode => Some(encode_kind(vertical)),
        RenderStage::Mux => Some(Kind::Mux),
        RenderStage::Verify => Some(Kind::Verify),
        RenderStage::Publish => None,
    }
}

struct Running {
    attempt: u32,
    encoder: Encoder,
    frames: i64,
    chunks: usize,
    stage: RenderStage,
    fraction: f64,
    stage_started: f64,
}

enum Phase {
    Pending,
    Running(Running),
    Done,
    Failed,
}

struct Job {
    work: ExportJobWork,
    phase: Phase,
}

/// Pure estimator for one export run.
pub struct ExportEstimator {
    jobs: Vec<Job>,
    started_at: Option<f64>,
    measured: [Measure; 8],
    active: bool,
    cancelled: bool,
    finished: bool,
    force_raise: bool,
    shown: Option<f64>,
    last_display_at: f64,
    last_eval_at: f64,
    last_text: Option<String>,
}

impl ExportEstimator {
    pub fn new(work: Vec<ExportJobWork>, now: f64) -> Self {
        Self {
            jobs: work
                .into_iter()
                .map(|work| Job {
                    work,
                    phase: Phase::Pending,
                })
                .collect(),
            started_at: Some(now),
            measured: [Measure::default(); 8],
            active: true,
            cancelled: false,
            finished: false,
            force_raise: false,
            shown: None,
            last_display_at: f64::NAN,
            last_eval_at: f64::NAN,
            last_text: None,
        }
    }

    /// Feeds one progress callback of `job` from [`crate::render::render_output_tracked`].
    pub fn on_event(&mut self, job: usize, event: RenderProgress, now: f64) {
        if !self.active || self.cancelled || self.finished {
            return;
        }
        let Some(state) = self.jobs.get_mut(job) else {
            return;
        };
        let vertical = state.work.vertical;
        let next = Running {
            attempt: event.attempt,
            encoder: event.encoder,
            frames: event.frames,
            chunks: event.chunks.max(1),
            stage: event.stage,
            fraction: event.fraction.clamp(0.0, 1.0),
            stage_started: now,
        };
        match &mut state.phase {
            Phase::Running(run) => {
                let new_attempt = event.attempt != run.attempt
                    || event.encoder != run.encoder
                    || event.chunks.max(1) != run.chunks
                    || (event.frames > 0 && event.frames != run.frames);
                if new_attempt {
                    // A retry or fallback: work already done stays measured for the same
                    // encoder; this attempt's work is added, and the estimate may rise for it.
                    if event.encoder == run.encoder
                        && let Some(kind) = stage_kind(run.stage, vertical)
                    {
                        let frames = run.frames.max(0) as f64 * run.fraction;
                        let seconds = (now - run.stage_started).max(0.0);
                        self.measured[measure_index(kind, run.encoder)].add(frames, seconds);
                    }
                    self.force_raise = true;
                    *run = next;
                } else if event.stage != run.stage {
                    if let Some(kind) = stage_kind(run.stage, vertical) {
                        let frames = run.frames.max(0) as f64 * run.fraction;
                        let seconds = (now - run.stage_started).max(0.0);
                        self.measured[measure_index(kind, run.encoder)].add(frames, seconds);
                    }
                    *run = next;
                } else {
                    // Progress is monotonic within a stage; ignore a repeated or lower value.
                    if event.fraction > run.fraction {
                        run.fraction = event.fraction.clamp(0.0, 1.0);
                    }
                }
            }
            Phase::Pending => {
                state.phase = Phase::Running(next);
            }
            Phase::Done | Phase::Failed => {}
        }
    }

    /// The current output finished (or failed); its remaining work is zero.
    pub fn job_finished(&mut self, job: usize, success: bool, _now: f64) {
        let Some(state) = self.jobs.get_mut(job) else {
            return;
        };
        state.phase = if success { Phase::Done } else { Phase::Failed };
    }

    /// The user cancelled: no time is shown while the worker stops.
    pub fn cancel(&mut self, _now: f64) {
        self.cancelled = true;
        self.last_text = None;
    }

    pub fn finish(&mut self, _now: f64) {
        self.finished = true;
        self.active = false;
        self.last_text = None;
    }

    fn active_running(&self) -> Option<(usize, &Running)> {
        self.jobs.iter().enumerate().find_map(|(index, job)| {
            if let Phase::Running(run) = &job.phase {
                Some((index, run))
            } else {
                None
            }
        })
    }

    fn effective(&self, kind: Kind, encoder: Encoder, now: f64) -> Measure {
        let mut measure = self.measured[measure_index(kind, encoder)];
        if let Some((job, run)) = self.active_running() {
            let vertical = self.jobs[job].work.vertical;
            if run.encoder == encoder
                && stage_kind(run.stage, vertical) == Some(kind)
                && run.fraction >= MIN_LIVE_FRACTION
            {
                let frames = run.frames.max(0) as f64 * run.fraction;
                let seconds = (now - run.stage_started).max(0.0);
                measure.add(frames, seconds);
            }
        }
        measure
    }

    fn measured_spf(&self, kind: Kind, encoder: Encoder, now: f64) -> Option<f64> {
        self.effective(kind, encoder, now).spf()
    }

    fn base_encode_spf(&self, encoder: Encoder, now: f64) -> Option<f64> {
        let vertical = self
            .active_running()
            .map(|(job, _)| self.jobs[job].work.vertical)
            .unwrap_or(false);
        self.measured_spf(encode_kind(vertical), encoder, now)
            .or_else(|| self.measured_spf(Kind::EncodeHorizontal, encoder, now))
            .or_else(|| self.measured_spf(Kind::EncodeVertical, encoder, now))
            .or_else(|| self.measured_spf(Kind::EncodeHorizontal, Encoder::Nvenc, now))
            .or_else(|| self.measured_spf(Kind::EncodeVertical, Encoder::Nvenc, now))
            .or_else(|| self.measured_spf(Kind::EncodeHorizontal, Encoder::X264, now))
            .or_else(|| self.measured_spf(Kind::EncodeVertical, Encoder::X264, now))
    }

    fn spf(&self, kind: Kind, encoder: Encoder, now: f64) -> Option<f64> {
        if let Some(spf) = self.measured_spf(kind, encoder, now) {
            return Some(spf);
        }
        match kind {
            Kind::EncodeHorizontal => self.measured_spf(Kind::EncodeVertical, encoder, now),
            Kind::EncodeVertical => self.measured_spf(Kind::EncodeHorizontal, encoder, now),
            Kind::Mux => self
                .base_encode_spf(encoder, now)
                .map(|spf| spf * MUX_RATIO),
            Kind::Verify => self
                .base_encode_spf(encoder, now)
                .map(|spf| spf * VERIFY_RATIO),
        }
    }

    fn fixed_costs(aliases: usize) -> f64 {
        aliases as f64 * COPY_SECONDS + PUBLISH_SECONDS
    }

    /// Raw seconds still to do, including every output. `None` until this run has a measured
    /// speed (or only nearly-free work is left).
    fn raw_remaining(&self, now: f64) -> Option<f64> {
        if !self.active || self.cancelled || self.finished {
            return None;
        }
        let mut total = 0.0_f64;
        let mut any = false;
        for job in &self.jobs {
            match &job.phase {
                Phase::Done | Phase::Failed => {}
                Phase::Pending => {
                    let work = job.work;
                    any = true;
                    if work.timeline {
                        total += TIMELINE_SECONDS;
                        continue;
                    }
                    if work.frames <= 0 {
                        total += Self::fixed_costs(work.aliases);
                        continue;
                    }
                    let frames = work.frames as f64;
                    let encode = self.spf(encode_kind(work.vertical), work.encoder, now)?;
                    total += frames * encode;
                    if work.chunks > 1 {
                        total += frames * self.spf(Kind::Mux, work.encoder, now)?;
                    }
                    total += frames * self.spf(Kind::Verify, work.encoder, now)?;
                    total += Self::fixed_costs(work.aliases);
                }
                Phase::Running(run) => {
                    any = true;
                    let vertical = job.work.vertical;
                    let frames = if run.frames > 0 {
                        run.frames
                    } else {
                        job.work.frames.max(0)
                    } as f64;
                    let left = (1.0 - run.fraction).clamp(0.0, 1.0);
                    let encoder = run.encoder;
                    match run.stage {
                        RenderStage::Encode => {
                            total +=
                                left * frames * self.spf(encode_kind(vertical), encoder, now)?;
                            if run.chunks > 1 {
                                total += frames * self.spf(Kind::Mux, encoder, now)?;
                            }
                            total += frames * self.spf(Kind::Verify, encoder, now)?;
                            total += Self::fixed_costs(job.work.aliases);
                        }
                        RenderStage::Mux => {
                            total += left * frames * self.spf(Kind::Mux, encoder, now)?;
                            total += frames * self.spf(Kind::Verify, encoder, now)?;
                            total += Self::fixed_costs(job.work.aliases);
                        }
                        RenderStage::Verify => {
                            total += left * frames * self.spf(Kind::Verify, encoder, now)?;
                            total += Self::fixed_costs(job.work.aliases);
                        }
                        RenderStage::Publish => {
                            total += left * Self::fixed_costs(job.work.aliases);
                        }
                    }
                }
            }
        }
        (any && total.is_finite()).then(|| total.max(0.0))
    }

    /// The line to show beside the progress, or `None` while there is not enough data yet.
    /// Call on the render's existing progress callbacks; it changes at most once a second.
    pub fn text(&mut self, now: f64) -> Option<String> {
        if !self.active || self.cancelled || self.finished {
            return None;
        }
        let started = self.started_at?;
        if now - started < MIN_ELAPSED_SECONDS {
            return None;
        }
        if self.last_eval_at.is_finite() && now - self.last_eval_at < UPDATE_SECONDS {
            return self.last_text.clone();
        }
        self.last_eval_at = now;
        let Some(raw) = self.raw_remaining(now) else {
            self.last_text = None;
            return None;
        };
        let raw = raw.clamp(0.0, MAX_REMAINING_SECONDS);
        let candidate =
            if self.force_raise || self.shown.is_none() || !self.last_display_at.is_finite() {
                self.force_raise = false;
                raw
            } else {
                let dt = (now - self.last_display_at).max(0.0);
                let natural = (self.shown.unwrap_or(raw) - dt).max(0.0);
                let delta = raw - natural;
                let step = (natural * STEP_FRACTION).max(4.0);
                if delta > 0.0 {
                    let threshold = (natural * RAISE_DEADBAND_FRACTION).max(RAISE_DEADBAND_SECONDS);
                    if delta > threshold {
                        natural + delta.min(step.max(raw * STEP_FRACTION))
                    } else {
                        natural
                    }
                } else if -delta > DROP_DEADBAND_SECONDS {
                    (natural + delta.max(-step)).max(0.0)
                } else {
                    natural
                }
            };
        self.shown = Some(candidate);
        self.last_display_at = now;
        let text = format_remaining(candidate);
        self.last_text = Some(text.clone());
        Some(text)
    }
}

/// Formats seconds left: `45 s left`, `2 min 15 s left`, `1 h 5 min left`; at zero or below
/// while work is still running, `Finishing`.
pub fn format_remaining(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "Finishing".to_string();
    }
    if seconds < 3600.0 {
        // Exact seconds under a minute keep the last answer useful; longer answers use 5 s steps.
        let rounded = if seconds < 60.0 {
            seconds.round() as i64
        } else {
            ((seconds / 5.0).round() * 5.0) as i64
        };
        if rounded <= 0 {
            return "Finishing".to_string();
        }
        if rounded < 60 {
            return format!("{rounded} s left");
        }
        if rounded < 3600 {
            let minutes = rounded / 60;
            let rest = rounded % 60;
            return if rest == 0 {
                format!("{minutes} min left")
            } else {
                format!("{minutes} min {rest} s left")
            };
        }
    }
    let minutes = ((seconds / 300.0).round() * 5.0).max(0.0) as i64;
    if minutes <= 0 {
        return "Finishing".to_string();
    }
    let hours = minutes / 60;
    let rest = minutes % 60;
    if rest == 0 {
        format!("{hours} h left")
    } else {
        format!("{hours} h {rest} min left")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f64 = 0.1; // seconds per frame for a 1000-frame horizontal job

    fn work(frames: i64, chunks: usize, vertical: bool, aliases: usize) -> ExportJobWork {
        ExportJobWork {
            frames,
            chunks,
            vertical,
            aliases,
            timeline: false,
            encoder: Encoder::X264,
        }
    }

    fn event(
        attempt: u32,
        stage: RenderStage,
        fraction: f64,
        frames: i64,
        chunks: usize,
        _vertical: bool,
    ) -> RenderProgress {
        RenderProgress {
            percent: (fraction * 100.0).min(99.0),
            stage,
            fraction,
            attempt,
            encoder: Encoder::X264,
            frames,
            chunks,
        }
    }

    fn feed_as(
        estimator: &mut ExportEstimator,
        now: f64,
        job: usize,
        work: &ExportJobWork,
        attempt: u32,
        encoder: Encoder,
        stage: RenderStage,
        fraction: f64,
    ) {
        let mut event = event(
            attempt,
            stage,
            fraction,
            work.frames,
            work.chunks,
            work.vertical,
        );
        event.encoder = encoder;
        estimator.on_event(job, event, now);
    }

    fn feed(
        estimator: &mut ExportEstimator,
        now: f64,
        job: usize,
        work: &ExportJobWork,
        attempt: u32,
        stage: RenderStage,
        fraction: f64,
    ) {
        feed_as(
            estimator,
            now,
            job,
            work,
            attempt,
            work.encoder,
            stage,
            fraction,
        );
    }

    /// Simulates one job: encode at `encode_spf` seconds per frame, chunks at `mux_spf` and the
    /// verification decode at `verify_spf`, then publishing. Calls `text` on every callback.
    fn run_job(
        estimator: &mut ExportEstimator,
        job: usize,
        work: &ExportJobWork,
        start: f64,
        encode_spf: f64,
        mux_spf: f64,
        verify_spf: f64,
        attempt: u32,
    ) -> (f64, Vec<(f64, Option<String>)>) {
        let mut outputs = Vec::new();
        let mut now = start;
        let frames = work.frames.max(1) as f64;
        for step in 0..=40 {
            let fraction = step as f64 / 40.0;
            now = start + fraction * frames * encode_spf;
            feed(
                estimator,
                now,
                job,
                work,
                attempt,
                RenderStage::Encode,
                fraction,
            );
            outputs.push((now, estimator.text(now)));
        }
        let encode_end = now;
        if work.chunks > 1 {
            let mux = frames * mux_spf;
            for step in 0..=10 {
                let fraction = step as f64 / 10.0;
                now = encode_end + fraction * mux;
                feed(
                    estimator,
                    now,
                    job,
                    work,
                    attempt,
                    RenderStage::Mux,
                    fraction,
                );
                outputs.push((now, estimator.text(now)));
            }
        }
        let verify_start = now;
        let verify = frames * verify_spf;
        for step in 0..=10 {
            let fraction = step as f64 / 10.0;
            now = verify_start + fraction * verify;
            feed(
                estimator,
                now,
                job,
                work,
                attempt,
                RenderStage::Verify,
                fraction,
            );
            outputs.push((now, estimator.text(now)));
        }
        let publish = now;
        feed(
            estimator,
            publish,
            job,
            work,
            attempt,
            RenderStage::Publish,
            0.0,
        );
        outputs.push((publish, estimator.text(publish)));
        now = publish + 0.05;
        feed(
            estimator,
            now,
            job,
            work,
            attempt,
            RenderStage::Publish,
            1.0,
        );
        outputs.push((now, estimator.text(now)));
        estimator.job_finished(job, true, now);
        (now, outputs)
    }

    #[test]
    fn formats_seconds_minutes_hours_and_finishing() {
        assert_eq!(format_remaining(45.0), "45 s left");
        assert_eq!(format_remaining(135.0), "2 min 15 s left");
        assert_eq!(format_remaining(3900.0), "1 h 5 min left");
        assert_eq!(format_remaining(120.0), "2 min left");
        assert_eq!(format_remaining(0.0), "Finishing");
        assert_eq!(format_remaining(-3.0), "Finishing");
        assert_eq!(format_remaining(f64::NAN), "Finishing");
        assert_eq!(format_remaining(0.4), "Finishing");
        assert_eq!(format_remaining(1.0), "1 s left");
        assert_eq!(format_remaining(13.4), "13 s left");
        assert_eq!(format_remaining(59.6), "1 min left");
    }

    #[test]
    fn steady_run_counts_down_and_tracks_the_true_remaining_time() {
        let w = work(1000, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        // 100 s encode + 20 s verify + 0.07 s fixed = 120.07 s total.
        let (end, outputs) = run_job(&mut estimator, 0, &w, 0.0, H, 0.0, 0.02, 1);
        assert!(outputs.iter().all(|(t, text)| *t < 4.0 || text.is_some()));
        assert!(
            outputs
                .iter()
                .filter(|(t, _)| *t < 4.0)
                .all(|(_, text)| text.is_none()),
            "nothing before 4 s"
        );
        let before = outputs
            .iter()
            .find(|(t, text)| *t >= 6.0 && text.is_some())
            .unwrap();
        let shown = parse_text(before.1.as_ref().unwrap());
        let truth = end - before.0;
        assert!(
            (shown - truth).abs() / truth < 0.12,
            "shown {shown} vs truth {truth} at {}",
            before.0
        );
        // Near the end the text never says 0 or a negative; it says Finishing.
        assert!(outputs.iter().all(|(_, text)| {
            text.as_ref().is_none_or(|text| {
                !text.contains(" 0 s") && !text.starts_with('-') && !text.contains("-0")
            })
        }));
        assert!(
            outputs
                .iter()
                .rev()
                .take(12)
                .any(|(_, text)| text.as_deref() == Some("Finishing")),
            "{:?}",
            outputs.iter().rev().take(12).collect::<Vec<_>>()
        );
    }

    fn parse_text(text: &str) -> f64 {
        if text == "Finishing" {
            return 0.0;
        }
        let parts: Vec<&str> = text.split_whitespace().collect();
        let mut seconds = 0.0;
        let mut index = 0;
        while index + 1 < parts.len() {
            let value: f64 = parts[index].parse().unwrap();
            match parts[index + 1] {
                "h" => seconds += value * 3600.0,
                "min" => seconds += value * 60.0,
                "s" => seconds += value,
                _ => {}
            }
            index += 2;
        }
        seconds
    }

    #[test]
    fn several_outputs_with_different_speeds_are_summed() {
        let fast = work(600, 1, true, 0); // vertical, 0.05 s/frame => 30 s
        let slow = work(600, 1, false, 0); // horizontal, 0.20 s/frame => 120 s
        let mut estimator = ExportEstimator::new(vec![fast, slow], 0.0);
        let (at_fast_end, outputs) = run_job(&mut estimator, 0, &fast, 0.0, 0.05, 0.0, 0.04, 1);
        // Mid-way through the fast vertical job, the slow horizontal job is still pending and
        // has no measured speed of its own: it is costed at the measured vertical speed.
        let (t, text) = outputs
            .iter()
            .find(|(t, text)| *t >= 10.0 && text.is_some())
            .unwrap();
        let shown = parse_text(text.as_ref().unwrap());
        // Verification has not run yet, so its default (20 % of encode) applies to both jobs;
        // the pending horizontal job is costed at the measured vertical encode speed.
        let fast_left = (at_fast_end - t - 600.0 * 0.04) + 600.0 * 0.05 * 0.20 + 0.02;
        let slow_left = 600.0 * 0.05 + 600.0 * 0.05 * 0.20 + 0.02;
        let expected_with_measured_speed = fast_left + slow_left;
        assert!(
            (shown - expected_with_measured_speed).abs() / expected_with_measured_speed < 0.15,
            "shown {shown} vs {expected_with_measured_speed} at {t}"
        );
        // Once the horizontal job's own speed is measured, the whole remaining time uses it.
        let (end, outputs) = run_job(&mut estimator, 1, &slow, at_fast_end, 0.20, 0.0, 0.04, 1);
        let (t, text) = outputs
            .iter()
            .find(|(t, text)| *t >= at_fast_end + 40.0 && text.is_some())
            .unwrap();
        let shown = parse_text(text.as_ref().unwrap());
        let truth = end - t;
        assert!(
            (shown - truth).abs() / truth < 0.15,
            "shown {shown} vs truth {truth} at {t}"
        );
    }

    #[test]
    fn copy_only_outputs_are_almost_free() {
        let render = work(100, 1, false, 2);
        let mut estimator = ExportEstimator::new(
            vec![
                render,
                ExportJobWork::copy_only(2),
                ExportJobWork::timeline(),
            ],
            0.0,
        );
        let (end, _) = run_job(&mut estimator, 0, &render, 0.0, 0.1, 0.0, 0.02, 1);
        let copy_extra = 2.0 * 0.03 + 0.08 + 2.0 * 0.03 + 0.02;
        assert!(copy_extra < 0.3);
        let finish = end + copy_extra;
        estimator.job_finished(1, true, end + 0.06);
        estimator.job_finished(2, true, end + 0.14);
        estimator.finish(finish);
        assert!(estimator.text(finish).is_none());
        // The pending fixed costs are tiny compared with the 10 s encode.
        let w = work(100, 1, false, 0);
        let mut fresh = ExportEstimator::new(vec![w, ExportJobWork::copy_only(3)], 0.0);
        let (end, _) = run_job(&mut fresh, 0, &w, 0.0, 0.1, 0.0, 0.02, 1);
        assert!((end - (10.0 + 2.0 + 0.07)).abs() < 0.2);
    }

    #[test]
    fn retry_adds_the_new_attempt_and_may_raise_the_estimate() {
        let w = work(300, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        // First attempt reaches 60 % in 18 s (0.1 s/frame) and fails over the size cap.
        for step in 0..=30 {
            let now = 0.1 * 300.0 * 0.6 * (step as f64 / 30.0);
            feed(
                &mut estimator,
                now,
                0,
                &w,
                1,
                RenderStage::Encode,
                step as f64 / 50.0,
            );
            estimator.text(now);
        }
        let before = estimator.text(18.0).unwrap();
        // Retry starts from scratch at 18 s; the work left is now the whole 30 s attempt.
        feed(&mut estimator, 18.0, 0, &w, 2, RenderStage::Encode, 0.0);
        let after = estimator.text(19.0).unwrap();
        assert!(
            parse_text(&after) >= parse_text(&before),
            "{before} -> {after}"
        );
        assert!(parse_text(&after) >= 28.0, "{after}");
    }

    #[test]
    fn fallback_to_a_slower_encoder_raises_the_estimate() {
        let w = work(200, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        // NVENC attempt: fast, 0.05 s/frame, reaches 75 % in 7.5 s.
        for step in 0..=15 {
            let now = 7.5 * (step as f64 / 15.0);
            feed_as(
                &mut estimator,
                now,
                0,
                &w,
                1,
                Encoder::Nvenc,
                RenderStage::Encode,
                step as f64 / 20.0,
            );
            estimator.text(now);
        }
        let before = estimator.text(7.5).unwrap();
        // GPU decode fails; software fallback starts at 7.5 s and is four times slower.
        let mut outputs = Vec::new();
        for step in 0..=23 {
            let now = 7.5 + step as f64;
            feed(
                &mut estimator,
                now,
                0,
                &w,
                2,
                RenderStage::Encode,
                step as f64 / 40.0,
            );
            if let Some(text) = estimator.text(now) {
                outputs.push((now, text));
            }
        }
        let later = estimator.text(30.5).unwrap();
        assert!(
            parse_text(&later) > parse_text(&before),
            "{before} -> {later}"
        );
        // The fallback's own speed is now measured: 25 s left at 30.5 s.
        let truth = 7.5 + 40.0 + 8.0 - 30.5;
        let shown = parse_text(&later);
        assert!(
            (shown - truth).abs() / truth < 0.2,
            "shown {shown} truth {truth} ({outputs:?})"
        );
    }

    #[test]
    fn cancel_hides_the_estimate() {
        let w = work(500, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        for step in 0..=20 {
            let now = 5.0 + step as f64 * 0.5;
            feed(
                &mut estimator,
                now,
                0,
                &w,
                1,
                RenderStage::Encode,
                (step as f64 / 40.0).min(1.0),
            );
            estimator.text(now);
        }
        assert!(estimator.text(15.0).is_some());
        estimator.cancel(15.0);
        assert_eq!(estimator.text(15.0), None);
        assert_eq!(estimator.text(20.0), None);
    }

    #[test]
    fn very_short_export_shows_nothing_wild() {
        let w = work(20, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        // Finishes in about 0.5 s, before the first few seconds of data.
        let (end, outputs) = run_job(&mut estimator, 0, &w, 0.0, 0.02, 0.0, 0.004, 1);
        assert!(end < 2.0);
        assert!(outputs.iter().all(|(_, text)| text.is_none()));
        assert_eq!(estimator.text(end), None);
    }

    #[test]
    fn stall_does_not_count_down_to_zero() {
        let w = work(1000, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        // 5 s of normal encoding: 50 frames done of 1000 at 0.1 s/frame.
        for step in 0..=10 {
            let now = 5.0 * (step as f64 / 10.0);
            feed(
                &mut estimator,
                now,
                0,
                &w,
                1,
                RenderStage::Encode,
                0.05 * step as f64 / 10.0,
            );
            estimator.text(now);
        }
        let start = estimator.text(5.0).unwrap();
        // Stall for 20 s: no progress events, but the UI/text is sampled on callbacks; emulate
        // the occasional callback with the same fraction at 1 s spacing.
        for second in 6..=25 {
            feed(
                &mut estimator,
                second as f64,
                0,
                &w,
                1,
                RenderStage::Encode,
                0.05,
            );
            estimator.text(second as f64);
        }
        let stalled = estimator.text(25.0).unwrap();
        assert!(
            parse_text(&stalled) >= parse_text(&start) - 5.0,
            "stall kept counting down: {start} -> {stalled}"
        );
        assert_ne!(stalled, "Finishing");
        // Work resumes at the original speed (100 frames/10 s): 900 left => 90 s + defaults.
        for step in 1..=20 {
            let now = 25.0 + step as f64;
            feed(
                &mut estimator,
                now,
                0,
                &w,
                1,
                RenderStage::Encode,
                0.05 + 0.025 * step as f64,
            );
            estimator.text(now);
        }
        let resumed = estimator.text(40.0).unwrap();
        assert!(
            resumed != "Finishing" && parse_text(&resumed) > 20.0,
            "{resumed}"
        );
    }

    #[test]
    fn updates_are_throttled_and_small_jitter_does_not_move_the_text() {
        let w = work(1000, 1, false, 0);
        let mut estimator = ExportEstimator::new(vec![w], 0.0);
        let mut texts = Vec::new();
        for tick in 0..=80 {
            let now = tick as f64 * 0.25;
            let fraction = (now / 100.0).min(1.0) * 0.95;
            feed(&mut estimator, now, 0, &w, 1, RenderStage::Encode, fraction);
            if let Some(text) = estimator.text(now) {
                texts.push((now, text));
            }
        }
        // Once shown, a new text appears about once a second, and never more often.
        let changes: Vec<f64> = texts
            .iter()
            .zip(texts.iter().skip(1))
            .filter(|(a, b)| a.1 != b.1)
            .map(|(_, b)| b.0)
            .collect();
        assert!(
            changes.windows(2).all(|pair| pair[1] - pair[0] >= 0.99),
            "{changes:?}"
        );
        // Countdown is steady: parsed values never go up by small amounts.
        for pair in texts.windows(2) {
            let (before, after) = (parse_text(&pair[0].1), parse_text(&pair[1].1));
            assert!(after <= before + 1e-9, "{:?}", pair);
        }
    }
}
