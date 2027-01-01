//! Which timeline frame to show at a vertical blank, from the audio clock.
//!
//! `floor(position)` alone is unstable on a display whose refresh is a whole multiple of the frame
//! rate (60 Hz, 120 Hz): when a frame falls due close to the blank, wake-up jitter flips the choice
//! between this refresh and the next for as long as the two clocks stay in that phase, which at
//! their usual drift is many seconds of repeats and skips. Two things prevent it:
//!
//! - the position is read at the *expected* blank time (a phase-locked estimate of the blank grid),
//!   not at the jittery wake-up time;
//! - at whole multiples, the rounding point is moved away from the edge and held there, so clock
//!   drift costs one repeat or skip per refresh of accumulated drift and no more.
//!
//! The audio clock stays the master: the picture is within about one frame of it at all times.

use crate::plan::FPS;

/// Intervals measured before the blank grid is trusted.
const WARMUP: usize = 32;
/// Rounding point shift, and how close to an edge it may get, in refreshes.
const SHIFT: f64 = 0.2;
const EDGE: f64 = 0.1;
/// How far the picture may lead the sound, in frames, to keep an even cadence.
const SLACK: f64 = 0.3;

#[derive(Default)]
pub(crate) struct Pacer {
    intervals: Vec<f64>,
    last: f64,
    /// Refresh period in seconds; zero until measured.
    period: f64,
    /// Estimated time of the blank that started this tick.
    blank: f64,
    shift: f64,
    /// Ticks in a row that did not fit the grid.
    misses: u32,
    /// Ticks since the grid was anchored.
    age: u32,
    /// The last position at the estimated blank, without wake-up jitter.
    position: f64,
    /// The frame last chosen, and the blank it was first chosen for.
    shown: i64,
    changed: f64,
}

impl Pacer {
    /// Playback is starting: anchor the grid anew. period is what the compositor reports, when it
    /// does; otherwise the first ticks measure it.
    pub(crate) fn start(&mut self, period: Option<f64>) {
        if let Some(period) = period {
            self.period = period;
        }
        self.last = f64::NEG_INFINITY;
        self.shift = SHIFT;
        self.misses = 0;
        self.intervals.clear();
    }

    /// The de-jittered position of the last tick, in frames.
    pub(crate) fn position(&self) -> f64 {
        self.position
    }

    /// The frame for the blank seen at `now` (seconds), when the audio clock reads `position`
    /// frames at `now`. Call once per vertical blank.
    pub(crate) fn frame(&mut self, now: f64, position: f64) -> i64 {
        let frame = self.choose(now, position);
        if frame != self.shown {
            self.shown = frame;
            self.changed = self.blank;
        }
        frame
    }

    fn choose(&mut self, now: f64, position: f64) -> i64 {
        let interval = now - self.last;
        self.last = now;
        if !(0.0..0.1).contains(&interval) {
            // First tick, or the first after a pause: the grid is re-anchored, the period kept.
            self.blank = now;
            self.age = 0;
            self.position = position;
            self.shown = i64::MIN;
            return position.floor() as i64;
        }
        if self.period == 0.0 {
            self.intervals.push(interval);
            if self.intervals.len() == WARMUP {
                self.intervals.sort_by(f64::total_cmp);
                // The mean of the ordinary intervals: the median alone is off by up to the jitter.
                let median = self.intervals[WARMUP / 2];
                let ordinary = self
                    .intervals
                    .iter()
                    .filter(|i| (*i - median).abs() < median / 4.0);
                let (sum, count) = ordinary.fold((0.0, 0), |(s, n), i| (s + i, n + 1));
                self.period = sum / f64::from(count);
                self.intervals.clear();
            }
            self.blank = now;
            self.position = position;
            return position.floor() as i64;
        }
        let mut expected = self.blank + self.period;
        expected += ((now - expected) / self.period).round().max(0.0) * self.period;
        let error = now - expected;
        self.misses = if error.abs() > self.period / 4.0 {
            self.misses + 1
        } else {
            0
        };
        if self.misses > 30 {
            // The display changed rate: measure again.
            self.period = 0.0;
            self.misses = 0;
            self.blank = now;
            self.position = position;
            return position.floor() as i64;
        }
        // Late wake-ups have a long tail; one of them must not drag the grid.
        let error = error.clamp(-0.001, 0.001);
        // Average the first wake-ups so one late one does not anchor the grid, then track slowly.
        self.age = self.age.saturating_add(1);
        self.blank = expected + error * (1.0 / f64::from(self.age + 1)).max(0.05);
        if self.age > 20 {
            self.period += 0.001 * error;
        }
        let position = position - (now - self.blank) * FPS as f64;
        self.position = position;

        let refreshes = 1.0 / (self.period * FPS as f64);
        let whole = refreshes.round();
        if whole < 1.0 || (refreshes - whole).abs() > 0.02 * whole {
            // Refreshes fall at many different phases (144, 165 Hz), so some always lie on a frame
            // edge, where noise would hold a frame a refresh too long or too short. Hold each for
            // the two whole numbers of refreshes around the ratio while the sound allows it.
            return self.hold(position, refreshes);
        }
        let slot = position * whole;
        let phase = (slot + self.shift).rem_euclid(1.0);
        if !(EDGE..=1.0 - EDGE).contains(&phase) {
            self.shift = -self.shift;
        }
        ((slot + self.shift).floor() / whole).floor() as i64
    }

    fn hold(&self, position: f64, refreshes: f64) -> i64 {
        let due = position.floor() as i64;
        let shown = self.shown;
        // Below one refresh a frame there is nothing to even out; far from the sound, follow it.
        if refreshes < 1.0 || shown == i64::MIN || !(shown - 1..=shown + 1).contains(&due) {
            return due;
        }
        let held = ((self.blank - self.changed) / self.period).round();
        let ahead = position - shown as f64;
        if held < refreshes.floor() {
            shown
        } else if held >= refreshes.ceil() && ahead > 1.0 - SLACK {
            shown + 1
        } else {
            due.max(shown)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wake-up time minus the fitted blank grid, in ms: 64 quantiles of 25,000 wake-ups in seven
    /// recorded playback traces (60.002 Hz).
    const JITTER_MS: [f64; 64] = [
        -0.356, -0.308, -0.283, -0.267, -0.252, -0.24, -0.23, -0.22, -0.211, -0.203, -0.195,
        -0.187, -0.18, -0.174, -0.166, -0.159, -0.151, -0.143, -0.136, -0.129, -0.122, -0.115,
        -0.107, -0.099, -0.091, -0.083, -0.075, -0.067, -0.059, -0.051, -0.044, -0.036, -0.028,
        -0.02, -0.013, -0.006, 0.001, 0.008, 0.015, 0.021, 0.028, 0.035, 0.041, 0.048, 0.054,
        0.061, 0.069, 0.077, 0.086, 0.095, 0.106, 0.119, 0.133, 0.154, 0.174, 0.195, 0.219, 0.25,
        0.287, 0.33, 0.383, 0.46, 0.59, 1.014,
    ];

    #[derive(Default, Clone, Copy)]
    struct Run {
        skips: u32,
        repeats: u32,
        /// Most skips and repeats within any one second.
        burst: u32,
        /// Audio position minus the shown frame at the blank, in frames.
        low: f64,
        high: f64,
    }

    /// 60 s of playback. `skips` counts frames never shown; `repeats` counts refreshes beyond the
    /// normal hold (more than `ceil(refresh / 60)`), and short holds above 60 Hz.
    fn simulate(hz: f64, drift_ppm: f64, phase: f64, seed: u64, paced: bool) -> Run {
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let rate = FPS as f64 * (1.0 + drift_ppm * 1e-6);
        let ratio = hz / FPS as f64;
        let longest = (ratio - 0.01).ceil().max(1.0) as u32;
        let shortest = (ratio + 0.01).floor().max(1.0) as u32;
        let mut pacer = Pacer::default();
        pacer.start(Some(1.0 / hz));
        let mut run = Run {
            low: f64::MAX,
            high: f64::MIN,
            ..Run::default()
        };
        let mut events = Vec::new();
        let (mut shown, mut held) = (0i64, 0u32);
        for i in 0..(60.0 * hz) as u32 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let blank = f64::from(i) / hz;
            let now = blank + JITTER_MS[(random % 64) as usize] / 1000.0;
            let position = phase + now * rate + 10.0;
            let chosen = if paced {
                pacer.frame(now + 1.0, position)
            } else {
                position.floor() as i64
            };
            let next = chosen.max(shown);
            if i == 0 {
                shown = next;
                held = 1;
                continue;
            }
            let count;
            if next == shown {
                held += 1;
                count = u32::from(held > longest);
                run.repeats += count;
            } else {
                let lost = (next - shown - 1) as u32;
                run.skips += lost;
                let short = u32::from(held < shortest && lost == 0 && shown > 11);
                run.repeats += short;
                count = lost + short;
                shown = next;
                held = 1;
            }
            events.extend((0..count).map(|_| blank));
            // The first second includes the measurement of the refresh period.
            if blank > 1.0 {
                let offset = phase + blank * rate + 10.0 - shown as f64;
                run.low = run.low.min(offset);
                run.high = run.high.max(offset);
            }
        }
        for (i, at) in events.iter().enumerate() {
            let within = events[i..].iter().take_while(|t| **t - at < 1.0).count();
            run.burst = run.burst.max(within as u32);
        }
        run
    }

    /// Worst case over every phase (100 steps) and three clock drifts.
    fn worst(hz: f64, paced: bool) -> Run {
        let mut worst = Run {
            low: f64::MAX,
            high: f64::MIN,
            ..Run::default()
        };
        for step in 0..100u64 {
            for (n, drift) in [-100.0, 13.0, 100.0].into_iter().enumerate() {
                let run = simulate(
                    hz,
                    drift,
                    step as f64 / 100.0,
                    step * 3 + n as u64 + 1,
                    paced,
                );
                worst.skips = worst.skips.max(run.skips);
                worst.repeats = worst.repeats.max(run.repeats);
                worst.burst = worst.burst.max(run.burst);
                worst.low = worst.low.min(run.low);
                worst.high = worst.high.max(run.high);
            }
        }
        worst
    }

    #[test]
    fn fractional_rates_hold_frames_evenly() {
        for hz in [144.0, 164.0, 165.022] {
            for step in 0..100u64 {
                let mut pacer = Pacer::default();
                pacer.start(Some(1.0 / hz));
                let (mut shown, mut since, mut uneven) = (0i64, 0u32, 0);
                for i in 0..(30.0 * hz) as u32 {
                    let jitter = JITTER_MS[(u64::from(i) * 37 + step) as usize % 64] / 1000.0;
                    let now = f64::from(i) / hz + jitter;
                    let position = step as f64 / 100.0 + now * FPS as f64 + 10.0;
                    let frame = pacer.frame(now + 1.0, position).max(shown);
                    if frame != shown {
                        let held = i - since;
                        let ratio = hz / FPS as f64;
                        if i > hz as u32
                            && (f64::from(held) < ratio.floor() || f64::from(held) > ratio.ceil())
                        {
                            uneven += 1;
                        }
                        assert!(i < 100 || frame == shown + 1, "{hz}: skipped");
                        (shown, since) = (frame, i);
                    }
                    let offset = position - shown as f64;
                    assert!(i < 100 || (-0.4..1.4).contains(&offset), "{hz}: {offset}");
                }
                assert!(uneven <= 1, "{hz} phase {step}: {uneven} uneven holds");
            }
        }
    }

    #[test]
    fn pacing_has_no_bursts_at_any_phase() {
        println!("hz      pacing  max_skips max_extra_or_short max_in_1s offset_frames");
        for hz in [60.002, 59.94, 120.0, 144.0, 164.0] {
            for paced in [false, true] {
                let run = worst(hz, paced);
                println!(
                    "{hz:<7} {:<7} {:<9} {:<18} {:<9} {:.2}..{:.2}",
                    if paced { "pacer" } else { "floor" },
                    run.skips,
                    run.repeats,
                    run.burst,
                    run.low,
                    run.high
                );
                if !paced {
                    continue;
                }
                assert!(run.low > -0.35 && run.high < 1.35, "{hz}: A/V offset");
                assert!(run.burst <= 2, "{hz}: burst of {}", run.burst);
                // 59.94 Hz cannot show 60 frames a second: one skip per 1000 frames is due.
                let due = if hz == 59.94 { 4 } else { 1 };
                assert!(run.skips <= due + 1, "{hz}: {} skips", run.skips);
            }
        }
        // The recorded failure: a frame due at the blank, without the pacer.
        assert!(simulate(60.002, 13.0, 0.0, 7, false).skips > 20);
    }
}
