//! Gunfire audio feature: 20 ms hops of 8 kHz mono s16le PCM whose RMS
//! first-difference level crosses the calibrated dBFS threshold increment a
//! 4 fps sample bin. Ported from the round-2 POC.

/// Convert 8 kHz mono s16le PCM bytes into per-sample gunfire counts.
/// 20 ms hops whose RMS first-difference level exceeds `diff_db_threshold`
/// increment the sample bin `floor(hop_start_sec * sample_fps)`.
pub fn audio_gunfire_bins(pcm: &[u8], sample_fps: f64, diff_db_threshold: f64) -> Vec<u16> {
    const SAMPLE_RATE: f64 = 8000.0;
    const HOP: usize = 160; // 20 ms at 8 kHz
    if !(sample_fps > 0.0 && sample_fps.is_finite()) {
        return Vec::new();
    }
    let nsamples = pcm.len() / 2;
    if nsamples < HOP {
        return Vec::new();
    }
    let samples: Vec<i16> = pcm[..nsamples * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    let duration_sec = nsamples as f64 / SAMPLE_RATE;
    let bins = ((duration_sec * sample_fps).ceil() as usize) + 2;
    let mut gunfire = vec![0u16; bins.max(1)];
    for (h, chunk) in samples.as_chunks::<HOP>().0.iter().enumerate() {
        let mut sum_sq = 0.0f64;
        for j in 1..chunk.len() {
            // Normalize to [-1, 1) full scale so the dB result is dBFS and
            // matches the -27 dB threshold calibrated on normalized audio.
            let d = (chunk[j] as f64 - chunk[j - 1] as f64) / 32768.0;
            sum_sq += d * d;
        }
        let diff_rms = (sum_sq / (HOP - 1) as f64).sqrt();
        let db = 20.0 * (diff_rms + 1e-6).log10();
        if db > diff_db_threshold {
            let bin = (((h * HOP) as f64 / SAMPLE_RATE) * sample_fps).floor() as usize;
            if bin < gunfire.len() {
                gunfire[bin] = gunfire[bin].saturating_add(1);
            }
        }
    }
    gunfire
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_gunfire_bins_marks_loud_hops_in_sample_bins() {
        let mut pcm = vec![0u8; 8000 * 2];
        for h in [0usize, 1, 2, 13, 49] {
            for j in 0..160usize {
                let v: i16 = if j % 2 == 0 { 30000 } else { -30000 };
                let off = (h * 160 + j) * 2;
                pcm[off..off + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        let bins = audio_gunfire_bins(&pcm, 4.0, -27.0);
        // ceil(1.0 s * 4 fps) + 2 = 6 bins.
        assert_eq!(bins.len(), 6);
        assert_eq!(bins[0], 3); // hops at 0.00, 0.02, 0.04 s
        assert_eq!(bins[1], 1); // hop at 0.26 s
        assert_eq!(bins[2], 0);
        assert_eq!(bins[3], 1); // hop at 0.98 s
        assert_eq!(bins[4], 0);
        assert_eq!(bins[5], 0);

        // Silence never crosses the threshold; a threshold above the full-scale
        // alternating-hop level (~+5.25 dBFS) suppresses even loud hops.
        let silent = audio_gunfire_bins(&vec![0u8; 8000 * 2], 4.0, -27.0);
        assert_eq!(silent.iter().sum::<u16>(), 0);
        let strict = audio_gunfire_bins(&pcm, 4.0, 10.0);
        assert_eq!(strict.iter().sum::<u16>(), 0);

        // Too little data -> no bins.
        assert!(audio_gunfire_bins(&[0u8; 10], 4.0, -27.0).is_empty());
    }

    fn alternating_pcm(amplitude: i16) -> Vec<u8> {
        let mut pcm = vec![0u8; 8000 * 2];
        for j in 0..8000usize {
            let v: i16 = if j % 2 == 0 { amplitude } else { -amplitude };
            let off = j * 2;
            pcm[off..off + 2].copy_from_slice(&v.to_le_bytes());
        }
        pcm
    }

    #[test]
    fn audio_gunfire_bins_uses_dbfs_calibration() {
        // Full-scale alternating hop: diff_RMS = 60000/32768 ~= 1.83 -> ~+5.3 dBFS.
        let loud = alternating_pcm(30000);
        let loud_bins = audio_gunfire_bins(&loud, 4.0, -27.0);
        assert_eq!(
            loud_bins.iter().sum::<u16>(),
            50,
            "all 50 loud hops flagged"
        );
        assert_eq!(loud_bins[0], 13); // hops 0..=12 start before 0.25 s
        assert_eq!(loud_bins[1], 12); // hops 13..=24
        assert_eq!(loud_bins[2], 13); // hops 25..=37
        assert_eq!(loud_bins[3], 12); // hops 38..=49
        assert_eq!(loud_bins[4], 0);
        assert_eq!(loud_bins[5], 0);

        // Low-amplitude alternating hop (+/-150 raw): diff_RMS ~= 0.009155
        // -> ~-40.8 dBFS, which must NOT be flagged at the -27 dB calibration.
        let quiet = alternating_pcm(150);
        let quiet_bins = audio_gunfire_bins(&quiet, 4.0, -27.0);
        assert_eq!(quiet_bins.iter().sum::<u16>(), 0);
        // But it is real signal: a -45 dBFS threshold does flag it.
        let sensitive_bins = audio_gunfire_bins(&quiet, 4.0, -45.0);
        assert_eq!(sensitive_bins.iter().sum::<u16>(), 50);

        // Silence has no energy and is never flagged.
        let silent_bins = audio_gunfire_bins(&vec![0u8; 8000 * 2], 4.0, -45.0);
        assert_eq!(silent_bins.iter().sum::<u16>(), 0);

        // Mixed file: only the full-scale hops count at -27 dB.
        let mut mixed = vec![0u8; 8000 * 2];
        for (h, amp) in [(0usize, 30000i16), (20, 150), (21, 150)] {
            for j in 0..160usize {
                let v: i16 = if j % 2 == 0 { amp } else { -amp };
                let off = (h * 160 + j) * 2;
                mixed[off..off + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        let mixed_bins = audio_gunfire_bins(&mixed, 4.0, -27.0);
        assert_eq!(mixed_bins.iter().sum::<u16>(), 1);
        assert_eq!(mixed_bins[0], 1);
    }
}
