//! Beat detection for "Sync to beat": onset envelope, tempo estimate and beat tracking over a
//! song's decoded audio. Results are cached per song identity in the media cache.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::CancelFlag;
use crate::media_cache::{MediaCache, cache_key, media_identity};
use crate::media_prep::{PrepError, decode_mono_f32};

pub const SAMPLE_RATE: u32 = 22_050;
const WINDOW: usize = 1024;
const HOP: usize = 256;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
/// Autocorrelation of the onset envelope at the beat period, below which there is no clear
/// tempo (speech, ambient sound, noise).
const MIN_CLARITY: f64 = 0.10;
/// Deviation of the onset envelope below which nothing has an attack.
const MIN_ONSET: f64 = 1.0;
/// Longer songs are only analysed up to here.
const MAX_SECONDS: u32 = 20 * 60;
const CACHE_VERSION: &str = "beats-v2";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct BeatMap {
    /// Tempo from the median beat interval; 0 when unclear.
    pub bpm: f64,
    pub clarity: f64,
    /// Beat times in song seconds. Empty when the tempo is unclear.
    pub beats: Vec<f64>,
    /// Relative accent evidence at each detected beat. Used to choose the bar phase.
    #[serde(default)]
    pub accents: Vec<f64>,
}

/// Beats of the song file, from the cache when the same file was analysed before.
pub fn song_beats(ffmpeg: &Path, song: &Path, cancel: &CancelFlag) -> Result<BeatMap, PrepError> {
    let cache = MediaCache::from_env();
    let key = media_identity(song).map(|(path, size, mtime)| {
        cache_key(
            CACHE_VERSION,
            &[&path, &size.to_string(), &mtime.to_string()],
        )
    });
    if let Some(found) = key
        .as_ref()
        .and_then(|key| cache.get(key, "json"))
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        return Ok(found);
    }
    let samples = decode_mono_f32(
        ffmpeg,
        song,
        SAMPLE_RATE,
        MAX_SECONDS,
        Duration::from_secs(180),
        cancel,
    )?;
    let map = detect(&samples, cancel).ok_or(PrepError::Cancelled)?;
    if let (Some(key), Ok(bytes)) = (key, serde_json::to_vec(&map)) {
        cache.put_bytes(&key, "json", &bytes);
    }
    Ok(map)
}

/// Beats of mono audio at [`SAMPLE_RATE`]. `None` when cancelled.
pub fn detect(samples: &[f32], cancel: &CancelFlag) -> Option<BeatMap> {
    let fps = f64::from(SAMPLE_RATE) / HOP as f64;
    let envelope = onset_envelope(samples, cancel)?;
    let (period, clarity) = tempo(&envelope, fps);
    if clarity < MIN_CLARITY || period <= 0.0 {
        return Some(BeatMap {
            clarity,
            ..BeatMap::default()
        });
    }
    let frames = track(&envelope, period);
    let mut beats: Vec<f64> = frames
        .iter()
        .map(|&frame| refine(samples, frame * HOP))
        .collect();
    beats.dedup_by(|a, b| *a - *b < 0.1);
    let mut intervals: Vec<f64> = beats.windows(2).map(|pair| pair[1] - pair[0]).collect();
    intervals.sort_by(f64::total_cmp);
    let bpm = intervals.get(intervals.len() / 2).map_or(0.0, |i| 60.0 / i);
    if beats.len() < 4 {
        beats.clear();
    }
    let accents = beat_accents(samples, &beats, &envelope, cancel)?;
    Some(BeatMap {
        bpm,
        clarity,
        beats,
        accents,
    })
}

fn beat_accents(
    samples: &[f32],
    beats: &[f64],
    envelope: &[f64],
    cancel: &CancelFlag,
) -> Option<Vec<f64>> {
    const N: usize = 4096;
    let rate = f64::from(SAMPLE_RATE);
    let width = (0.09 * rate) as usize;
    let window: Vec<f32> = (0..width)
        .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / width as f64).cos()) as f32)
        .collect();
    let twiddle: Vec<_> = (0..N / 2)
        .map(|i| (-std::f32::consts::TAU * i as f32 / N as f32).sin_cos())
        .map(|(sin, cos)| (cos, sin))
        .collect();
    let (mut re, mut im) = (vec![0.0; N], vec![0.0; N]);
    beats
        .iter()
        .map(|&at| {
            if cancel.is_cancelled() {
                return None;
            }
            let start = ((at - 0.01) * rate).max(0.0) as usize;
            re.fill(0.0);
            im.fill(0.0);
            for (i, &weight) in window.iter().enumerate() {
                re[i] = samples.get(start + i).copied().unwrap_or(0.0) * weight;
            }
            fft(&mut re, &mut im, &twiddle);
            let low = ((35.0 * N as f64 / rate).ceil() as usize
                ..=(130.0 * N as f64 / rate) as usize)
                .map(|i| f64::from(re[i] * re[i] + im[i] * im[i]))
                .sum::<f64>();
            let centre = (at * rate / HOP as f64).round() as usize;
            let onset = (centre.saturating_sub(2)..=centre + 2)
                .filter_map(|i| envelope.get(i).copied())
                .fold(0.0_f64, f64::max);
            Some((1e-6 + low).log10() + 0.12 * onset.min(4.0))
        })
        .collect()
}

/// In-place radix-2 FFT.
fn fft(re: &mut [f32], im: &mut [f32], twiddle: &[(f32, f32)]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = twiddle[k * step];
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
            }
        }
        len <<= 1;
    }
}

/// Spectral flux of the log magnitude, less its local mean, with unit standard deviation.
/// Frame `i` is centred on sample `i * HOP`.
fn onset_envelope(samples: &[f32], cancel: &CancelFlag) -> Option<Vec<f64>> {
    let window: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    let twiddle: Vec<(f32, f32)> = (0..WINDOW / 2)
        .map(|k| {
            let angle = -std::f32::consts::TAU * k as f32 / WINDOW as f32;
            (angle.cos(), angle.sin())
        })
        .collect();
    let count = samples.len() / HOP;
    let mut flux = vec![0.0f64; count];
    let mut previous = vec![0.0f32; WINDOW / 2];
    let (mut re, mut im) = (vec![0.0f32; WINDOW], vec![0.0f32; WINDOW]);
    for (frame, value) in flux.iter_mut().enumerate() {
        if frame % 1024 == 0 && cancel.is_cancelled() {
            return None;
        }
        let start = (frame * HOP) as isize - (WINDOW / 2) as isize;
        for i in 0..WINDOW {
            let at = start + i as isize;
            re[i] = usize::try_from(at)
                .ok()
                .and_then(|at| samples.get(at))
                .map_or(0.0, |s| s * window[i]);
            im[i] = 0.0;
        }
        fft(&mut re, &mut im, &twiddle);
        let mut sum = 0.0f32;
        for bin in 0..WINDOW / 2 {
            let magnitude = (1.0 + 10.0 * (re[bin] * re[bin] + im[bin] * im[bin]).sqrt()).ln();
            sum += (magnitude - previous[bin]).max(0.0);
            previous[bin] = magnitude;
        }
        // The first frame has nothing to differ from.
        *value = if frame == 0 { 0.0 } else { f64::from(sum) };
    }
    let half = 16;
    let mut envelope: Vec<f64> = (0..count)
        .map(|i| {
            let range = &flux[i.saturating_sub(half)..(i + half + 1).min(count)];
            (flux[i] - range.iter().sum::<f64>() / range.len() as f64).max(0.0)
        })
        .collect();
    // A short smoothing so a beat period between two frames still correlates.
    let raw = envelope.clone();
    for i in 1..count.saturating_sub(1) {
        envelope[i] = 0.25 * raw[i - 1] + 0.5 * raw[i] + 0.25 * raw[i + 1];
    }
    let mean = envelope.iter().sum::<f64>() / count.max(1) as f64;
    let deviation =
        (envelope.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / count.max(1) as f64).sqrt();
    // Steady tones leave only a tiny ripple, which scaling must not turn into a rhythm.
    if deviation > MIN_ONSET {
        for value in &mut envelope {
            *value /= deviation;
        }
    } else {
        envelope.fill(0.0);
    }
    Some(envelope)
}

/// Beat period in envelope frames and how clearly the envelope repeats at it.
fn tempo(envelope: &[f64], fps: f64) -> (f64, f64) {
    let shortest = (60.0 / MAX_BPM * fps).floor() as usize;
    let longest = (60.0 / MIN_BPM * fps).ceil() as usize;
    if envelope.len() < longest * 4 {
        return (0.0, 0.0);
    }
    let mean = envelope.iter().sum::<f64>() / envelope.len() as f64;
    let centred: Vec<f64> = envelope.iter().map(|v| v - mean).collect();
    let correlation = |lag: usize| {
        let pairs = centred.len() - lag;
        centred[..pairs]
            .iter()
            .zip(&centred[lag..])
            .map(|(a, b)| a * b)
            .sum::<f64>()
            / pairs as f64
    };
    let zero = correlation(0);
    if zero <= 0.0 {
        return (0.0, 0.0);
    }
    let values: Vec<f64> = (0..=longest + 2).map(correlation).collect();
    // Tempi near 120 BPM are the more likely reading of an ambiguous rhythm.
    let weight = |lag: usize| {
        let octaves = (60.0 * fps / lag as f64 / 120.0).log2();
        (-0.5 * octaves * octaves).exp()
    };
    let Some(mut best) = (shortest..=longest)
        .max_by(|&a, &b| (values[a] * weight(a)).total_cmp(&(values[b] * weight(b))))
    else {
        return (0.0, 0.0);
    };
    // A rhythm repeating just as strongly at half the period is at the faster tempo.
    let half = best / 2;
    if half >= shortest
        && let Some(faster) = (half - 1..=half + 1).max_by(|&a, &b| values[a].total_cmp(&values[b]))
        && values[faster] >= 0.75 * values[best]
    {
        best = faster;
    }
    let (a, b, c) = (values[best - 1], values[best], values[best + 1]);
    let curve = a - 2.0 * b + c;
    let shift = if curve < 0.0 {
        (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    (best as f64 + shift, b / zero)
}

/// Dynamic-programming beat tracker (Ellis 2007): onsets that are strong and about one period
/// apart. The spacing may drift, so small tempo changes are followed. Leading and trailing
/// beats without any onset are dropped.
fn track(envelope: &[f64], period: f64) -> Vec<usize> {
    const TIGHTNESS: f64 = 100.0;
    let count = envelope.len();
    let nearest = (period / 2.0).round().max(1.0) as usize;
    let furthest = (period * 2.0).round() as usize;
    let penalty: Vec<f64> = (0..=furthest)
        .map(|d| TIGHTNESS * (d.max(1) as f64 / period).ln().powi(2))
        .collect();
    let mut score = vec![0.0f64; count];
    let mut back = vec![usize::MAX; count];
    for t in 0..count {
        let mut best = 0.0;
        for d in nearest..=furthest.min(t) {
            let candidate = score[t - d] - penalty[d];
            if candidate > best {
                best = candidate;
                back[t] = t - d;
            }
        }
        score[t] = envelope[t] + best;
    }
    let Some(mut at) = (0..count).max_by(|&a, &b| score[a].total_cmp(&score[b])) else {
        return Vec::new();
    };
    let mut beats = vec![at];
    while back[at] != usize::MAX {
        at = back[at];
        beats.push(at);
    }
    beats.reverse();
    let reach = nearest / 2;
    let strength = |&t: &usize| {
        envelope[t.saturating_sub(reach)..(t + reach + 1).min(count)]
            .iter()
            .fold(0.0, |a: f64, &b| a.max(b))
    };
    let mean = beats.iter().map(strength).sum::<f64>() / beats.len() as f64;
    let heard = |t: &usize| strength(t) >= 0.2 * mean;
    let first = beats.iter().position(heard).unwrap_or(beats.len());
    let last = beats.iter().rposition(heard).map_or(first, |i| i + 1);
    beats[first..last].to_vec()
}

/// The attack nearest the tracked position, to a few milliseconds: the largest jump in short
/// time energy within 40 ms. Keeps the frame time when there is no clear attack.
fn refine(samples: &[f32], at: usize) -> f64 {
    const BLOCK: usize = 64;
    let reach = SAMPLE_RATE as usize / 25;
    let from = at.saturating_sub(reach) / BLOCK;
    let to = ((at + reach) / BLOCK).min(samples.len() / BLOCK);
    let energy = |block: usize| -> f32 {
        samples[block * BLOCK..(block + 1) * BLOCK]
            .iter()
            .map(|s| s * s)
            .sum()
    };
    let mut best = (0.0f32, None);
    for block in from.max(1)..to {
        let (now, before) = (energy(block), energy(block - 1));
        if now > 2.0 * before && now - before > best.0 {
            best = (now - before, Some(block * BLOCK));
        }
    }
    best.1.unwrap_or(at) as f64 / f64::from(SAMPLE_RATE)
}

#[cfg(test)]
mod tests {
    #[test]
    fn low_band_accents_recover_shifted_bars_after_a_pickup() {
        use crate::beat_sync::bar_phases;

        let beats: Vec<_> = (0..64).map(|i| 0.375 + f64::from(i) * 0.5).collect();
        let mut samples = vec![0.0; 33 * super::SAMPLE_RATE as usize];
        for (index, &beat) in beats.iter().enumerate() {
            let phase = if index < 32 { 1 } else { 3 };
            let amplitude = if index % 4 == phase { 1.0 } else { 0.15 };
            let rate = super::SAMPLE_RATE as f64;
            for sample in 0..(rate * 0.08) as usize {
                let t = sample as f64 / rate;
                samples[(beat * rate).round() as usize + sample] =
                    (amplitude * (std::f64::consts::TAU * 62.0 * t).sin()) as f32;
            }
        }
        let accents =
            super::beat_accents(&samples, &beats, &[], &super::CancelFlag::new()).unwrap();
        let phases = bar_phases(&accents, 4);
        assert_eq!(
            phases.iter().map(|p| p.phase).collect::<Vec<_>>(),
            [1, 1, 1, 3]
        );
    }
    use super::*;

    fn noise(state: &mut u32) -> f32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        (*state as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// A short decaying noise click at each time.
    fn clicks(times: &[f64], seconds: f64) -> Vec<f32> {
        let mut samples = vec![0.0f32; (seconds * f64::from(SAMPLE_RATE)) as usize];
        let mut state = 0x1234_5678;
        for &time in times {
            let start = (time * f64::from(SAMPLE_RATE)).round() as usize;
            for i in 0..600 {
                if let Some(sample) = samples.get_mut(start + i) {
                    *sample += 0.6 * noise(&mut state) * (-(i as f32) / 120.0).exp();
                }
            }
        }
        samples
    }

    fn grid(bpm: f64, first: f64, seconds: f64) -> Vec<f64> {
        (0..)
            .map(|i| first + f64::from(i) * 60.0 / bpm)
            .take_while(|&t| t < seconds - 0.1)
            .collect()
    }

    /// (median, p95) distance in ms from each true beat to the nearest detected one.
    fn errors(truth: &[f64], found: &[f64]) -> (f64, f64) {
        let mut errors: Vec<f64> = truth
            .iter()
            .map(|t| {
                found
                    .iter()
                    .map(|f| (f - t).abs() * 1000.0)
                    .fold(f64::MAX, f64::min)
            })
            .collect();
        errors.sort_by(f64::total_cmp);
        let at = |q: f64| errors[((errors.len() - 1) as f64 * q).round() as usize];
        (at(0.5), at(0.95))
    }

    fn check(name: &str, truth: &[f64], seconds: f64, bpm: f64) {
        let map = detect(&clicks(truth, seconds), &CancelFlag::new()).unwrap();
        let (median, p95) = errors(truth, &map.beats);
        println!(
            "{name}: bpm {:.1} (true {bpm}) clarity {:.2} beats {}/{} error median {median:.1} p95 {p95:.1} ms",
            map.bpm,
            map.clarity,
            map.beats.len(),
            truth.len()
        );
        assert!(
            (map.bpm / bpm - 1.0).abs() < 0.04,
            "{name}: tempo {}",
            map.bpm
        );
        assert!(median < 10.0 && p95 < 20.0, "{name}: {median} {p95}");
        assert!(map.beats.len().abs_diff(truth.len()) <= 2, "{name}: count");
    }

    #[test]
    fn click_tracks_at_80_128_and_174_bpm_keep_their_octave() {
        for bpm in [80.0, 128.0, 174.0] {
            check(&format!("{bpm} bpm"), &grid(bpm, 0.0, 40.0), 40.0, bpm);
        }
    }

    #[test]
    fn an_offset_first_beat_and_silent_ends_are_not_filled_with_beats() {
        let truth = grid(128.0, 3.37, 30.0);
        check("offset 3.37 s", &truth, 36.0, 128.0);
    }

    #[test]
    fn a_slow_tempo_drift_is_followed() {
        // 124 to 132 BPM over the song.
        let mut truth = vec![0.5];
        while *truth.last().unwrap() < 58.0 {
            let t = *truth.last().unwrap();
            truth.push(t + 60.0 / (124.0 + 8.0 * t / 60.0));
        }
        check("drift 124-132", &truth, 60.0, 128.0);
    }

    #[test]
    fn silence_noise_and_irregular_bursts_have_no_beats() {
        let cancel = CancelFlag::new();
        let length = 30 * SAMPLE_RATE as usize;
        let silence = vec![0.0f32; length];
        let mut state = 99;
        let hiss: Vec<f32> = (0..length).map(|_| 0.3 * noise(&mut state)).collect();
        // Speech-like: bursts of random length at random gaps.
        let mut times = vec![0.3];
        while *times.last().unwrap() < 29.0 {
            let t = *times.last().unwrap();
            times.push(t + 0.12 + 0.9 * f64::from(noise(&mut state).abs()));
        }
        // Ambient: two slowly swelling tones.
        let pad: Vec<f32> = (0..length)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                0.2 * (t * 0.7).sin() * (t * 1382.3).sin() + 0.1 * (t * 2073.5).sin()
            })
            .collect();
        for (name, samples) in [
            ("silence", silence),
            ("noise", hiss),
            ("irregular", clicks(&times, 30.0)),
            ("ambient", pad),
        ] {
            let map = detect(&samples, &cancel).unwrap();
            println!(
                "{name}: clarity {:.3} beats {}",
                map.clarity,
                map.beats.len()
            );
            assert!(map.beats.is_empty(), "{name}: {}", map.clarity);
        }
    }

    #[test]
    fn a_cancelled_detection_stops() {
        let cancel = CancelFlag::new();
        cancel.cancel();
        assert!(detect(&[0.0; 4096], &cancel).is_none());
    }
}
