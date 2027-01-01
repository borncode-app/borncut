//! Apex Legends fight building (round 3): duplicate-banner dedupe, elimination
//! attachment, continuity-gated fight clustering with adaptive engagement lookback,
//! assist/elimination rows, min-length extension, explainable scoring, overlap guard,
//! chronological ordering and max-duration trim.

use super::config::Profile;
use super::detect::{Event, EventKind, FrameScore};

/// One reviewable cut candidate (row of the POC's `cuts.csv` plus internal review fields).
#[derive(Clone, Debug)]
pub struct ShotRow {
    pub cut_id: usize,
    pub enabled: bool,
    pub source: String,
    pub in_frame: u64,
    pub out_frame: u64,
    pub category: String,
    pub event_type: String,
    pub event_onset_sec: f64,
    pub event_end_sec: f64,
    pub knock_count: usize,
    pub reason: String,
    pub score: f64,
    pub cut_duration_sec: f64,
    pub notes: String,
    /// Last valid frame index + 1 of the source (for review/validation; not in CSV).
    pub source_max_frame: u64,
}

/// Per-file event/elimination accounting used by the POC's `report.json`.
#[derive(Clone, Debug, Default)]
pub struct ApexStats {
    pub own_knock_events: usize,
    pub assist_knock_events: usize,
    pub elimination_events: usize,
    pub own_knocks_after_dedupe: usize,
    pub assists_after_dedupe: usize,
    pub eliminations_attached: usize,
    pub eliminations_validated: usize,
    pub eliminations_unsupported: usize,
}

#[derive(Clone, Debug)]
pub struct BuildOutcome {
    pub rows: Vec<ShotRow>,
    pub stats: ApexStats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowCounts {
    pub ammo_events: usize,
    pub gunfire_events: u64,
    pub damage_events: usize,
}

impl WindowCounts {
    pub fn support_signals(&self) -> usize {
        (self.ammo_events > 0) as usize
            + (self.gunfire_events > 0) as usize
            + (self.damage_events > 0) as usize
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TrimOutcome {
    pub trimmed_rows: usize,
    pub trimmed_duration_sec: f64,
    pub kept_duration_sec: f64,
}

pub fn ammo_event(sample: &FrameScore, p: &Profile) -> bool {
    sample.ammo_delta > p.ammo_event_delta
}

pub fn damage_event(sample: &FrameScore, p: &Profile) -> bool {
    sample.damage_delta >= p.damage_event_delta
}

pub fn gunfire_at(gunfire: &[u16], i: usize) -> u16 {
    gunfire.get(i).copied().unwrap_or(0)
}

/// Activity counts over samples with `start_sec <= time <= end_sec` (inclusive).
pub fn window_counts(
    samples: &[FrameScore],
    gunfire: &[u16],
    start_sec: f64,
    end_sec: f64,
    p: &Profile,
) -> WindowCounts {
    let mut counts = WindowCounts::default();
    if samples.is_empty() || end_sec + 1e-9 < start_sec {
        return counts;
    }
    for (i, s) in samples.iter().enumerate() {
        if s.time + 1e-9 < start_sec {
            continue;
        }
        if s.time > end_sec + 1e-9 {
            break;
        }
        if ammo_event(s, p) {
            counts.ammo_events += 1;
        }
        if damage_event(s, p) {
            counts.damage_events += 1;
        }
        counts.gunfire_events += gunfire_at(gunfire, i) as u64;
    }
    counts
}

/// Longest consecutive run of combat-quiet samples strictly between the knock
/// sample indices of two consecutive kept own knocks. Combat-active means
/// `ammo_event || damage_event || gunfire >= 1`; out-of-range samples are quiet.
pub fn longest_quiet_run(
    samples: &[FrameScore],
    gunfire: &[u16],
    prev_onset: f64,
    next_onset: f64,
    p: &Profile,
) -> usize {
    let i0 = (prev_onset * p.sample_fps + 1e-9).floor() as isize;
    let i1 = (next_onset * p.sample_fps + 1e-9).floor() as isize;
    if i1 <= i0 + 1 {
        return 0;
    }
    let mut longest = 0usize;
    let mut run = 0usize;
    for i in (i0 + 1)..i1 {
        let active = if i < 0 || (i as usize) >= samples.len() {
            false
        } else {
            let s = &samples[i as usize];
            ammo_event(s, p) || damage_event(s, p) || gunfire_at(gunfire, i as usize) >= 1
        };
        if active {
            run = 0;
        } else {
            run += 1;
            if run > longest {
                longest = run;
            }
        }
    }
    longest
}

/// True when the longest quiet run between two consecutive kept own knocks is
/// at least `continuity_quiet_sec` long (e.g. 6 quiet samples = 1.5 s at 4 fps).
pub fn has_quiet_stretch(
    samples: &[FrameScore],
    gunfire: &[u16],
    prev_onset: f64,
    next_onset: f64,
    p: &Profile,
) -> bool {
    let quiet = longest_quiet_run(samples, gunfire, prev_onset, next_onset, p);
    quiet as f64 / p.sample_fps >= p.continuity_quiet_sec - 1e-9
}

/// Earliest sample index of the activity chain connected to the first knock
/// within the lookback window, or None when no qualifying activity is found.
pub fn find_engagement_index(
    samples: &[FrameScore],
    gunfire: &[u16],
    first_onset: f64,
    p: &Profile,
) -> Option<usize> {
    find_engagement_index_bounded(samples, gunfire, first_onset, 0, p)
}

/// Bounded variant of `find_engagement_index`: never searches sample indices
/// below `lower_bound_index` (used to keep multi-knock engagement lookback out
/// of the previous own cut).
pub fn find_engagement_index_bounded(
    samples: &[FrameScore],
    gunfire: &[u16],
    first_onset: f64,
    lower_bound_index: usize,
    p: &Profile,
) -> Option<usize> {
    if samples.is_empty() {
        return None;
    }
    let i0 = (first_onset * p.sample_fps + 1e-9).floor() as isize;
    let i0 = i0.clamp(0, (samples.len() - 1) as isize) as usize;
    let lookback = (p.fight_lookback_sec * p.sample_fps).floor().max(0.0) as usize;
    let lower = i0.saturating_sub(lookback).max(lower_bound_index);
    if lower > i0 {
        return None;
    }
    let gap_samples = (p.activity_gap_sec * p.sample_fps).round().max(0.0) as usize;
    let mut nearest_later: Option<usize> = None;
    let mut earliest: Option<usize> = None;
    for i in (lower..=i0).rev() {
        let active = ammo_event(&samples[i], p) || gunfire_at(gunfire, i) >= 2;
        if !active {
            continue;
        }
        match nearest_later {
            None => {
                earliest = Some(i);
                nearest_later = Some(i);
            }
            Some(nl) if nl - i <= gap_samples => {
                earliest = Some(i);
                nearest_later = Some(i);
            }
            Some(_) => break,
        }
    }
    earliest
}

fn support_text(c: &WindowCounts) -> String {
    format!(
        "support=ammo:{},gunfire:{},damage:{}",
        c.ammo_events, c.gunfire_events, c.damage_events
    )
}

fn sort_events_by_onset(v: &mut [Event]) {
    v.sort_by(|a, b| a.onset.total_cmp(&b.onset));
}

fn dedupe_events(sorted: &[Event], p: &Profile) -> Vec<Event> {
    let mut kept: Vec<Event> = Vec::new();
    for ev in sorted {
        let duplicate = kept.iter().rev().any(|prev| {
            ev.onset - prev.onset <= p.duplicate_gap_sec + 1e-9
                && (ev.x as f64 - prev.x as f64).abs() <= p.duplicate_x_tol + 1e-9
        });
        if !duplicate {
            kept.push(ev.clone());
        }
    }
    kept
}

fn clamp_window(start_sec: f64, end_sec: f64, fps: f64, max_frame: i64) -> (u64, u64) {
    let in_frame = ((start_sec * fps).round() as i64).clamp(0, max_frame - 1);
    let out_frame = ((end_sec * fps).round() as i64).clamp(in_frame + 1, max_frame);
    (in_frame as u64, out_frame as u64)
}

fn min_shot_frames(p: &Profile) -> u64 {
    (p.min_shot_sec * p.fps as f64).round().max(1.0) as u64
}

/// Extend a clamped `[in_frame, out_frame)` window toward `min_frames`:
/// first grow `out_frame` toward EOF (clamped to `max_frame`), then grow
/// `in_frame` backward without going below `min_in_frame` / 0. Returns
/// `(in_frame, out_frame, extended, too_short)`.
fn extend_to_min_length(
    mut in_frame: u64,
    mut out_frame: u64,
    min_frames: u64,
    max_frame: u64,
    min_in_frame: u64,
) -> (u64, u64, bool, bool) {
    if out_frame.saturating_sub(in_frame) >= min_frames {
        return (in_frame, out_frame, false, false);
    }
    let mut extended = false;
    let target_out = in_frame.saturating_add(min_frames).min(max_frame);
    if target_out > out_frame {
        out_frame = target_out;
        extended = true;
    }
    if out_frame - in_frame < min_frames {
        let shortfall = min_frames - (out_frame - in_frame);
        let new_in = in_frame.saturating_sub(shortfall).max(min_in_frame);
        if new_in < in_frame {
            in_frame = new_in;
            extended = true;
        }
    }
    let too_short = out_frame - in_frame < min_frames;
    (in_frame, out_frame, extended, too_short)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

struct OwnKnock {
    ev: Event,
    elim_confirmed: bool,
}

/// Build all candidate rows for one source file (own fights, disabled assists,
/// validated/unsupported standalone eliminations) with the overlap guard applied.
pub fn build_rows(
    source: &str,
    events: &[Event],
    samples: &[FrameScore],
    gunfire: &[u16],
    duration_sec: f64,
    p: &Profile,
) -> BuildOutcome {
    let mut own_raw: Vec<Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::KnockedDown)
        .cloned()
        .collect();
    let mut assist_raw: Vec<Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::AssistKnockedDown)
        .cloned()
        .collect();
    let mut elim_raw: Vec<Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::Eliminated)
        .cloned()
        .collect();
    sort_events_by_onset(&mut own_raw);
    sort_events_by_onset(&mut assist_raw);
    sort_events_by_onset(&mut elim_raw);

    let mut stats = ApexStats {
        own_knock_events: own_raw.len(),
        assist_knock_events: assist_raw.len(),
        elimination_events: elim_raw.len(),
        ..Default::default()
    };

    let own_kept = dedupe_events(&own_raw, p);
    let assist_kept = dedupe_events(&assist_raw, p);
    stats.own_knocks_after_dedupe = own_kept.len();
    stats.assists_after_dedupe = assist_kept.len();
    let mut own: Vec<OwnKnock> = own_kept
        .into_iter()
        .map(|ev| OwnKnock {
            ev,
            elim_confirmed: false,
        })
        .collect();

    // D. Elimination attachment: latest kept own KD within elim_collapse_sec.
    let mut standalone_elims: Vec<Event> = Vec::new();
    for el in &elim_raw {
        let mut best: Option<usize> = None;
        for (i, kd) in own.iter().enumerate() {
            if kd.ev.onset <= el.onset + 1e-9
                && el.onset - kd.ev.onset <= p.elim_collapse_sec + 1e-9
            {
                best = Some(i);
            }
        }
        if let Some(i) = best {
            own[i].elim_confirmed = true;
            stats.eliminations_attached += 1;
        } else {
            standalone_elims.push(el.clone());
        }
    }

    let fps = p.fps as f64;
    let max_frame = (duration_sec * fps).floor().max(1.0) as i64;
    let max_frame_u = max_frame as u64;
    let min_frames = min_shot_frames(p);
    let mut rows: Vec<ShotRow> = Vec::new();

    // E. Fight clustering of kept own knocks: consecutive knocks merge only
    // when within fight_gap_sec AND no >= continuity_quiet_sec quiet stretch
    // lies strictly between their sample indices.
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    for i in 0..own.len() {
        let start_new = match clusters.last() {
            None => true,
            Some(c) => {
                let prev = &own[*c.last().unwrap()].ev;
                let gap = own[i].ev.onset - prev.onset;
                gap > p.fight_gap_sec + 1e-9
                    || has_quiet_stretch(samples, gunfire, prev.onset, own[i].ev.onset, p)
            }
        };
        if start_new {
            clusters.push(vec![i]);
        } else if let Some(c) = clusters.last_mut() {
            c.push(i);
        }
    }

    let mut prev_own_out: u64 = 0;
    let mut had_prev_own = false;
    for cluster in &clusters {
        let knock_count = cluster.len();
        let first = &own[cluster[0]].ev;
        let last = &own[*cluster.last().unwrap()].ev;
        let elim_confirmed = cluster.iter().any(|&i| own[i].elim_confirmed);
        let max_gap = if knock_count >= 2 {
            cluster
                .windows(2)
                .map(|w| own[w[1]].ev.onset - own[w[0]].ev.onset)
                .fold(0.0f64, f64::max)
        } else {
            0.0
        };
        let counts = window_counts(samples, gunfire, first.onset - 2.5, last.onset + 0.25, p);
        let support = counts.support_signals();

        // Multi-knock engagement lookback must not reach into the previous own
        // row: bound its sample index by (prev_own_out / fps + pre_margin_sec).
        let lower_bound_index = if had_prev_own {
            (((prev_own_out as f64 / fps) + p.pre_margin_sec) * p.sample_fps)
                .floor()
                .max(0.0) as usize
        } else {
            0
        };

        let (start_sec, end_sec, engagement_note, mut reason) = if knock_count == 1 {
            let start = first.onset - p.pre_iso_sec;
            let end = first.onset + p.post_iso_sec;
            let mut reason = format!(
                "isolated_knock; short_window={:.3}/{:.3}",
                p.pre_iso_sec, p.post_iso_sec
            );
            if elim_confirmed {
                reason.push_str("; elim_confirmed");
            }
            reason.push_str(&format!("; {}", support_text(&counts)));
            (start, end, "fallback".to_string(), reason)
        } else {
            let (start, eng_reason, eng_note) = match find_engagement_index_bounded(
                samples,
                gunfire,
                first.onset,
                lower_bound_index,
                p,
            ) {
                Some(i) => {
                    let engagement_sec = i as f64 / p.sample_fps;
                    (
                        engagement_sec - p.pre_margin_sec,
                        format!("{:.3}", engagement_sec),
                        format!("{:.3}", engagement_sec),
                    )
                }
                None => (
                    first.onset - p.pre_iso_sec,
                    "fallback_short_pre".to_string(),
                    "fallback".to_string(),
                ),
            };
            // post_multi_sec = 0.7: end shortly after the last knock's confirmation
            // banner while staying ahead of the post-death/DEATH RECAP UI overlay,
            // which appears ~0.8 s or more after the last knock on train rows.
            let end = last.onset + p.post_multi_sec;
            let mut reason = format!(
                "merged_knocks={}; max_gap={:.3}; pre_margin={:.2}; post={:.2}; engagement={}",
                knock_count, max_gap, p.pre_margin_sec, p.post_multi_sec, eng_reason
            );
            if elim_confirmed {
                reason.push_str("; elim_confirmed");
            }
            reason.push_str(&format!("; {}", support_text(&counts)));
            (start, end, eng_note, reason)
        };

        let (base_in, mut out_frame) = clamp_window(start_sec, end_sec, fps, max_frame);
        let mut in_frame = base_in.max(prev_own_out);
        if out_frame <= in_frame {
            out_frame = (in_frame + 1).min(max_frame_u);
        }
        if out_frame <= in_frame {
            // No valid frame window remains (should not happen for real DVRs).
            continue;
        }
        let (ext_in, ext_out, extended, too_short) =
            extend_to_min_length(in_frame, out_frame, min_frames, max_frame_u, prev_own_out);
        in_frame = ext_in;
        out_frame = ext_out;
        if extended {
            reason.push_str("; extended_min_length");
        }
        if too_short {
            reason.push_str("; too_short; disabled_by_default");
        }
        // Next cluster's pre-roll/engagement bound respects the final out frame.
        prev_own_out = out_frame;
        had_prev_own = true;

        let elim_term = if elim_confirmed { 0.25 } else { 0.0 };
        let mut score =
            round2(1.0 + 0.5 * (knock_count - 1) as f64 + elim_term + 0.10 * support as f64);
        if too_short {
            score = 0.0;
        }
        let event_type = match (knock_count >= 2, elim_confirmed) {
            (false, false) => "knocked_down",
            (false, true) => "knocked_down+eliminated",
            (true, false) => "knocked_down_multi",
            (true, true) => "knocked_down_multi+eliminated",
        };
        let notes = format!(
            "last_knock_onset={:.3}; first_knock_onset={:.3}; max_gap={:.3}; engagement={}; {}; x={}",
            last.onset,
            first.onset,
            max_gap,
            engagement_note,
            support_text(&counts),
            first.x
        );
        rows.push(ShotRow {
            cut_id: 0,
            enabled: !too_short,
            source: source.to_string(),
            in_frame,
            out_frame,
            category: "own_fight".to_string(),
            event_type: event_type.to_string(),
            event_onset_sec: first.onset,
            event_end_sec: last.end,
            knock_count,
            reason,
            score,
            cut_duration_sec: (out_frame - in_frame) as f64 / fps,
            notes,
            source_max_frame: max_frame_u,
        });
    }

    // F. Assist rows: separate, disabled by default.
    for ev in &assist_kept {
        let (in_frame, out_frame) = clamp_window(
            ev.onset - p.pre_iso_sec,
            ev.onset + p.post_iso_sec,
            fps,
            max_frame,
        );
        rows.push(ShotRow {
            cut_id: 0,
            enabled: false,
            source: source.to_string(),
            in_frame,
            out_frame,
            category: "assist_knock".to_string(),
            event_type: "assist_knocked_down".to_string(),
            event_onset_sec: ev.onset,
            event_end_sec: ev.end,
            knock_count: 1,
            reason: "assist_knock; disabled_by_default".to_string(),
            score: 0.0,
            cut_duration_sec: (out_frame - in_frame) as f64 / fps,
            notes: format!("x={}", ev.x),
            source_max_frame: max_frame_u,
        });
    }

    // G. Standalone eliminations: validated or unsupported.
    for ev in &standalone_elims {
        let counts = window_counts(
            samples,
            gunfire,
            ev.onset - p.elim_validate_window_sec,
            ev.onset + 0.25,
            p,
        );
        let support = counts.support_signals();
        let validated = counts.ammo_events >= 1
            && (counts.ammo_events >= 2
                || counts.gunfire_events >= p.gunfire_events_min as u64
                || counts.damage_events >= 1);
        let (mut in_frame, mut out_frame) = clamp_window(
            ev.onset - p.pre_elim_sec,
            ev.onset + p.post_elim_sec,
            fps,
            max_frame,
        );
        let (enabled, score, reason) = if validated {
            stats.eliminations_validated += 1;
            let (ext_in, ext_out, extended, too_short) =
                extend_to_min_length(in_frame, out_frame, min_frames, max_frame_u, 0);
            in_frame = ext_in;
            out_frame = ext_out;
            let mut reason = format!("elim_validated; {}", support_text(&counts));
            if extended {
                reason.push_str("; extended_min_length");
            }
            if too_short {
                reason.push_str("; too_short; disabled_by_default");
            }
            let score = if too_short {
                0.0
            } else {
                round2(0.75 + 0.10 * support as f64)
            };
            (!too_short, score, reason)
        } else {
            stats.eliminations_unsupported += 1;
            (
                false,
                0.0,
                format!(
                    "elim_unsupported; {}; disabled_by_default",
                    support_text(&counts)
                ),
            )
        };
        rows.push(ShotRow {
            cut_id: 0,
            enabled,
            source: source.to_string(),
            in_frame,
            out_frame,
            category: "elimination".to_string(),
            event_type: "eliminated".to_string(),
            event_onset_sec: ev.onset,
            event_end_sec: ev.end,
            knock_count: 0,
            reason,
            score,
            cut_duration_sec: (out_frame - in_frame) as f64 / fps,
            notes: format!("x={}", ev.x),
            source_max_frame: max_frame_u,
        });
    }

    // H. Overlap guard.
    // 1) Validated elimination rows must never overlap an enabled own fight.
    let own_spans: Vec<(u64, u64)> = rows
        .iter()
        .filter(|r| r.enabled && r.category == "own_fight")
        .map(|r| (r.in_frame, r.out_frame))
        .collect();
    for r in rows.iter_mut() {
        if r.enabled && r.category == "elimination" {
            let overlaps = own_spans
                .iter()
                .any(|&(a, b)| r.in_frame < b && a < r.out_frame);
            if overlaps {
                r.enabled = false;
                r.reason.push_str("; overlap_dedup");
            }
        }
    }
    // 2) Walk remaining enabled rows chronologically. An elimination that
    // overlaps any earlier kept span (e.g. a previous standalone elimination)
    // is disabled; own fights stay enabled (they are non-overlapping already).
    let mut order: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .map(|(i, _)| i)
        .collect();
    order.sort_by_key(|&i| (rows[i].in_frame, rows[i].out_frame));
    let mut kept_spans: Vec<(u64, u64)> = Vec::new();
    for idx in order {
        let (start, end) = (rows[idx].in_frame, rows[idx].out_frame);
        let is_elim = rows[idx].category == "elimination";
        let overlaps = kept_spans.iter().any(|&(a, b)| start < b && a < end);
        if is_elim && overlaps {
            rows[idx].enabled = false;
            rows[idx].reason.push_str("; overlap_dedup");
        } else {
            kept_spans.push((start, end));
        }
    }

    BuildOutcome { rows, stats }
}

/// Sort rows globally by (source, in_frame, out_frame, category) and assign
/// sequential 1-based cut ids. Does not sort by score.
pub fn finalize_rows(rows: &mut [ShotRow]) {
    rows.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.in_frame.cmp(&b.in_frame))
            .then_with(|| a.out_frame.cmp(&b.out_frame))
            .then_with(|| a.category.cmp(&b.category))
    });
    for (i, r) in rows.iter_mut().enumerate() {
        r.cut_id = i + 1;
    }
}

/// Apply the optional global duration cap over chronologically sorted rows.
/// Only enabled `own_fight`/`elimination` rows count; rows that no longer fit
/// are disabled and get `; trimmed_by_max_duration` appended to their reason.
pub fn apply_max_duration(rows: &mut [ShotRow], max_duration: f64, fps: u32) -> TrimOutcome {
    let mut out = TrimOutcome::default();
    let fps = fps as f64;
    if max_duration <= 0.0 {
        out.kept_duration_sec = rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| (r.out_frame - r.in_frame) as f64 / fps)
            .sum();
        return out;
    }
    let mut total = 0.0f64;
    for r in rows.iter_mut() {
        if !r.enabled || (r.category != "own_fight" && r.category != "elimination") {
            continue;
        }
        let dur = (r.out_frame - r.in_frame) as f64 / fps;
        if total + dur > max_duration + 1e-9 {
            r.enabled = false;
            r.reason.push_str("; trimmed_by_max_duration");
            out.trimmed_rows += 1;
            out.trimmed_duration_sec += dur;
        } else {
            total += dur;
        }
    }
    out.kept_duration_sec = total;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile::embedded().unwrap()
    }

    fn ev(kind: EventKind, onset: f64, end: f64, x: usize) -> Event {
        Event {
            kind,
            onset,
            end,
            peak_kd: if kind == EventKind::Eliminated {
                0.2
            } else {
                0.9
            },
            peak_elim: if kind == EventKind::Eliminated {
                0.9
            } else {
                0.2
            },
            assist_score: if kind == EventKind::AssistKnockedDown {
                0.9
            } else {
                0.0
            },
            x,
            y: 383,
        }
    }

    fn kd(onset: f64, x: usize) -> Event {
        ev(EventKind::KnockedDown, onset, onset + 0.75, x)
    }

    fn assist(onset: f64, x: usize) -> Event {
        ev(EventKind::AssistKnockedDown, onset, onset + 0.75, x)
    }

    fn elim(onset: f64, x: usize) -> Event {
        ev(EventKind::Eliminated, onset, onset + 0.25, x)
    }

    fn samples_for(duration_sec: f64, p: &Profile) -> Vec<FrameScore> {
        let n = (duration_sec * p.sample_fps).round() as usize + 1;
        (0..n)
            .map(|i| FrameScore {
                time: i as f64 / p.sample_fps,
                kd_score: 0.0,
                kd_x: 0,
                kd_y: 0,
                elim_score: 0.0,
                elim_x: 0,
                elim_y: 0,
                assist_score: 0.0,
                ammo_delta: 0,
                damage_delta: 0,
            })
            .collect()
    }

    fn idx(t: f64, p: &Profile) -> usize {
        (t * p.sample_fps).round() as usize
    }

    fn build(
        events: &[Event],
        samples: &[FrameScore],
        gunfire: &[u16],
        duration: f64,
    ) -> BuildOutcome {
        let p = profile();
        build_rows("x.DVR.mp4", events, samples, gunfire, duration, &p)
    }

    fn rows_only<'a>(outcome: &'a BuildOutcome, category: &str) -> Vec<&'a ShotRow> {
        outcome
            .rows
            .iter()
            .filter(|r| r.category == category)
            .collect()
    }

    #[test]
    fn single_knock_has_short_isolated_window_and_reason() {
        let out = build(&[kd(10.0, 350)], &[], &[], 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert!(r.enabled);
        assert_eq!(r.category, "own_fight");
        assert_eq!(r.event_type, "knocked_down");
        assert_eq!(r.knock_count, 1);
        assert_eq!(r.event_onset_sec, 10.0);
        assert_eq!(r.event_end_sec, 10.75);
        assert_eq!(r.in_frame, 507);
        assert_eq!(r.out_frame, 603);
        assert!((r.cut_duration_sec - 1.6).abs() < 1e-12);
        assert_eq!(r.score, 1.0);
        assert_eq!(
            r.reason,
            "isolated_knock; short_window=1.550/0.050; support=ammo:0,gunfire:0,damage:0"
        );
        assert_eq!(
            r.notes,
            "last_knock_onset=10.000; first_knock_onset=10.000; max_gap=0.000; engagement=fallback; support=ammo:0,gunfire:0,damage:0; x=350"
        );
        assert_eq!(r.source_max_frame, 7200);
        assert_eq!(out.stats.own_knock_events, 1);
        assert_eq!(out.stats.own_knocks_after_dedupe, 1);
        assert_eq!(out.stats.eliminations_attached, 0);
    }

    #[test]
    fn window_signal_thresholds_and_inclusive_bounds() {
        let p = profile();
        let mut s = samples_for(5.0, &p);
        s[idx(1.0, &p)].ammo_delta = p.ammo_event_delta; // not > delta
        s[idx(1.0, &p)].damage_delta = p.damage_event_delta - 1; // not >=
        s[idx(1.25, &p)].ammo_delta = p.ammo_event_delta + 1;
        s[idx(1.25, &p)].damage_delta = p.damage_event_delta;
        let mut g = vec![0u16; s.len()];
        g[idx(1.25, &p)] = 7;
        g[idx(1.5, &p)] = 3;

        let inclusive = window_counts(&s, &g, 1.25, 1.5, &p);
        assert_eq!(
            inclusive,
            WindowCounts {
                ammo_events: 1,
                gunfire_events: 10,
                damage_events: 1
            }
        );
        assert_eq!(inclusive.support_signals(), 3);

        let no_signals = window_counts(&s, &g, 0.5, 1.0, &p);
        assert_eq!(no_signals, WindowCounts::default());
        assert_eq!(no_signals.support_signals(), 0);

        // Missing gunfire bins count as zero; empty samples yield zero.
        let partial = window_counts(&s, &g[..2], 1.25, 1.5, &p);
        assert_eq!(partial.gunfire_events, 0);
        assert_eq!(
            window_counts(&[], &[], 0.0, 10.0, &p),
            WindowCounts::default()
        );
    }

    #[test]
    fn single_knock_with_elim_and_support_signals() {
        let p = profile();
        let mut s = samples_for(16.0, &p);
        s[idx(7.5, &p)].ammo_delta = 46;
        s[idx(8.0, &p)].ammo_delta = 100;
        s[idx(8.0, &p)].damage_delta = 500;
        let mut g = vec![0u16; s.len()];
        g[idx(8.25, &p)] = 3;
        let out = build(&[kd(10.0, 350), elim(12.0, 410)], &s, &g, 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert!(r.enabled);
        assert_eq!(r.category, "own_fight");
        assert_eq!(r.event_type, "knocked_down+eliminated");
        assert_eq!(r.score, 1.55);
        assert_eq!(
            r.reason,
            "isolated_knock; short_window=1.550/0.050; elim_confirmed; support=ammo:2,gunfire:3,damage:1"
        );
        assert_eq!(out.stats.eliminations_attached, 1);
        assert_eq!(out.stats.eliminations_validated, 0);
        assert_eq!(rows_only(&out, "elimination").len(), 0);
    }

    #[test]
    fn multi_knock_merges_up_to_fight_gap_and_splits_beyond() {
        let p = profile();
        let s = samples_for(120.0, &p);
        // 88.75 + 93.75 (gap 5.0): sparse gunfire=1 hits every second keep all
        // quiet runs under 1.5 s, so continuity merges this into one fight.
        let mut g = vec![0u16; s.len()];
        for t in [90.0, 91.0, 92.0, 93.0] {
            g[idx(t, &p)] = 1;
        }
        let out = build(&[kd(88.75, 350), kd(93.75, 400)], &s, &g, 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert_eq!(r.knock_count, 2);
        assert_eq!(r.event_type, "knocked_down_multi");
        assert_eq!(r.event_onset_sec, 88.75);
        assert_eq!(r.event_end_sec, 94.5);
        assert_eq!(r.score, 1.6); // 1 + 0.5 knock + 0.10 gunfire support
        assert_eq!(r.in_frame, 5232);
        assert_eq!(r.out_frame, 5667); // (93.75 + 0.7) * 60
        assert_eq!(
            r.reason,
            "merged_knocks=2; max_gap=5.000; pre_margin=1.40; post=0.70; engagement=fallback_short_pre; support=ammo:0,gunfire:4,damage:0"
        );
        assert_eq!(
            r.notes,
            "last_knock_onset=93.750; first_knock_onset=88.750; max_gap=5.000; engagement=fallback; support=ammo:0,gunfire:4,damage:0; x=350"
        );

        // Gap exactly 5.25 still merges when evidence bridges the gap.
        let mut g_boundary = vec![0u16; s.len()];
        for t in [11.0, 12.0, 13.0, 14.0, 15.0] {
            g_boundary[idx(t, &p)] = 1;
        }
        let boundary = build(&[kd(10.0, 1), kd(15.25, 2)], &s, &g_boundary, 120.0);
        assert_eq!(boundary.rows.len(), 1);
        assert_eq!(boundary.rows[0].knock_count, 2);
        assert!(boundary.rows[0].notes.contains("max_gap=5.250"));
        assert_eq!(boundary.rows[0].out_frame, 957); // (15.25 + 0.7) * 60
        assert!(boundary.rows[0].reason.contains("post=0.70"));
        assert!(
            boundary.rows[0]
                .reason
                .contains("support=ammo:0,gunfire:5,damage:0")
        );

        // Gap 5.26 splits into two isolated single-knock fights even with evidence.
        let split = build(&[kd(10.0, 1), kd(15.26, 2)], &s, &g_boundary, 120.0);
        assert_eq!(split.rows.len(), 2);
        assert_eq!(split.rows[0].event_type, "knocked_down");
        assert_eq!(split.rows[1].event_type, "knocked_down");
        assert!(split.rows[0].out_frame <= split.rows[1].in_frame);
    }

    #[test]
    fn duplicate_same_x_banners_are_dropped_for_own_and_assist() {
        let events = vec![
            kd(10.0, 100),
            kd(12.5, 102), // gap 2.5 and |dx| 2 -> duplicate
            kd(20.0, 102), // too late -> kept, separate fight
            kd(30.0, 500),
            kd(31.0, 520), // same gap but different x -> kept, merges with 30.0
            assist(40.0, 300),
            assist(41.75, 301), // duplicate assist
            assist(43.0, 400),  // too late -> kept
        ];
        let out = build(&events, &[], &[], 120.0);
        assert_eq!(out.stats.own_knock_events, 5);
        assert_eq!(out.stats.own_knocks_after_dedupe, 4);
        assert_eq!(out.stats.assist_knock_events, 3);
        assert_eq!(out.stats.assists_after_dedupe, 2);
        let own = rows_only(&out, "own_fight");
        assert_eq!(own.len(), 3);
        assert_eq!(own[0].knock_count, 1);
        assert_eq!(own[0].event_onset_sec, 10.0);
        assert_eq!(own[1].knock_count, 1);
        assert_eq!(own[1].event_onset_sec, 20.0);
        assert_eq!(own[2].knock_count, 2);
        assert_eq!(own[2].event_onset_sec, 30.0);
        let assists = rows_only(&out, "assist_knock");
        assert_eq!(assists.len(), 2);
        assert_eq!(assists[0].event_onset_sec, 40.0);
        assert_eq!(assists[1].event_onset_sec, 43.0);
    }

    #[test]
    fn assist_rows_are_disabled_and_use_iso_window() {
        let out = build(&[assist(20.0, 250)], &[], &[], 60.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert!(!r.enabled);
        assert_eq!(r.category, "assist_knock");
        assert_eq!(r.event_type, "assist_knocked_down");
        assert_eq!(r.knock_count, 1);
        assert_eq!(r.score, 0.0);
        assert_eq!(r.event_onset_sec, 20.0);
        assert_eq!(r.event_end_sec, 20.75);
        assert_eq!(r.reason, "assist_knock; disabled_by_default");
        assert_eq!(r.notes, "x=250");
        assert_eq!(r.in_frame, 1107);
        assert_eq!(r.out_frame, 1203);
        assert_eq!(out.stats.assist_knock_events, 1);
    }

    #[test]
    fn elimination_attaches_to_latest_kept_kd_within_collapse_window() {
        let events = vec![
            kd(10.0, 100),
            kd(16.0, 120),    // gap 6.0 > 5.25 -> separate cluster
            elim(16.25, 410), // latest KD 16.0 (also within 6.5 of 10.0)
            kd(30.0, 130),
            elim(36.5, 410), // exactly 6.5 after KD 30.0 -> attaches
            elim(36.6, 411), // 6.6 after KD 30.0 -> standalone
        ];
        let out = build(&events, &[], &[], 120.0);
        let own = rows_only(&out, "own_fight");
        assert_eq!(own.len(), 3);
        // Row for KD 10.0 must not be elim_confirmed; KD 16.0 and 30.0 are.
        assert_eq!(own[0].event_onset_sec, 10.0);
        assert_eq!(own[0].event_type, "knocked_down");
        assert!(!own[0].reason.contains("elim_confirmed"));
        assert_eq!(own[1].event_onset_sec, 16.0);
        assert_eq!(own[1].event_type, "knocked_down+eliminated");
        assert_eq!(own[2].event_onset_sec, 30.0);
        assert_eq!(own[2].event_type, "knocked_down+eliminated");
        assert_eq!(own[2].score, 1.25);
        assert_eq!(out.stats.eliminations_attached, 2);
        let standalone = rows_only(&out, "elimination");
        assert_eq!(standalone.len(), 1);
        assert_eq!(standalone[0].event_onset_sec, 36.6);
        assert!(!standalone[0].enabled);
        assert_eq!(out.stats.eliminations_unsupported, 1);
    }

    #[test]
    fn elimination_that_precedes_knock_is_standalone() {
        // A KD before the elim would attach; an elim slightly earlier does not.
        let out = build(&[elim(9.9, 410), kd(10.0, 350)], &[], &[], 120.0);
        let own = rows_only(&out, "own_fight");
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].event_type, "knocked_down");
        assert_eq!(rows_only(&out, "elimination").len(), 1);
        assert_eq!(out.stats.eliminations_attached, 0);
    }

    #[test]
    fn standalone_elimination_validation_rules() {
        let p = profile();

        // (a) no signals.
        let s0 = samples_for(15.0, &p);
        let g0 = vec![0u16; s0.len()];
        let a = build(&[elim(10.0, 410)], &s0, &g0, 60.0);
        let r = &a.rows[0];
        assert!(!r.enabled);
        assert_eq!(r.category, "elimination");
        assert_eq!(r.event_type, "eliminated");
        assert_eq!(r.knock_count, 0);
        assert_eq!(r.score, 0.0);
        assert_eq!(
            r.reason,
            "elim_unsupported; support=ammo:0,gunfire:0,damage:0; disabled_by_default"
        );
        assert_eq!(r.in_frame, 507);
        assert_eq!(r.out_frame, 603);
        assert_eq!(r.notes, "x=410");
        assert_eq!(a.stats.eliminations_unsupported, 1);

        // (b) ammo=1 alone is not enough.
        let mut s1 = samples_for(15.0, &p);
        s1[idx(7.5, &p)].ammo_delta = 46;
        let b = build(&[elim(10.0, 410)], &s1, &g0, 60.0);
        assert!(!b.rows[0].enabled);
        assert!(
            b.rows[0]
                .reason
                .contains("support=ammo:1,gunfire:0,damage:0")
        );

        // (c) ammo=1 + gunfire=1 is not enough.
        let mut g1 = vec![0u16; s1.len()];
        g1[idx(8.0, &p)] = 1;
        let c = build(&[elim(10.0, 410)], &s1, &g1, 60.0);
        assert!(!c.rows[0].enabled);
        assert!(
            c.rows[0]
                .reason
                .contains("support=ammo:1,gunfire:1,damage:0")
        );

        // (d) ammo=1 + gunfire=2 validates, support_signals=2 -> 0.95.
        let mut g2 = vec![0u16; s1.len()];
        g2[idx(8.0, &p)] = 1;
        g2[idx(8.25, &p)] = 1;
        let d = build(&[elim(10.0, 410)], &s1, &g2, 60.0);
        let r = &d.rows[0];
        assert!(r.enabled);
        assert_eq!(r.score, 0.95);
        assert_eq!(
            r.reason,
            "elim_validated; support=ammo:1,gunfire:2,damage:0"
        );
        assert_eq!(d.stats.eliminations_validated, 1);

        // (e) ammo>=2 alone validates, support_signals=1 -> 0.85.
        let mut s2 = samples_for(15.0, &p);
        s2[idx(7.5, &p)].ammo_delta = 50;
        s2[idx(7.75, &p)].ammo_delta = 50;
        let e = build(&[elim(10.0, 410)], &s2, &g0, 60.0);
        let r = &e.rows[0];
        assert!(r.enabled);
        assert_eq!(r.score, 0.85);
        assert_eq!(
            r.reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0"
        );

        // (f) ammo=1 + damage=1 (at inclusive window end 10.25) validates -> 0.95.
        let mut s3 = samples_for(15.0, &p);
        s3[idx(7.5, &p)].ammo_delta = 46;
        s3[idx(10.25, &p)].damage_delta = 500;
        let f = build(&[elim(10.0, 410)], &s3, &g0, 60.0);
        let r = &f.rows[0];
        assert!(r.enabled);
        assert_eq!(r.score, 0.95);
        assert_eq!(
            r.reason,
            "elim_validated; support=ammo:1,gunfire:0,damage:1"
        );

        // (g) gunfire+damage without ammo is unsupported.
        let mut s5 = samples_for(15.0, &p);
        s5[idx(9.0, &p)].damage_delta = 500;
        let mut g3 = vec![0u16; s5.len()];
        g3[idx(9.0, &p)] = 5;
        let g = build(&[elim(10.0, 410)], &s5, &g3, 60.0);
        let r = &g.rows[0];
        assert!(!r.enabled);
        assert_eq!(
            r.reason,
            "elim_unsupported; support=ammo:0,gunfire:5,damage:1; disabled_by_default"
        );

        // (h) signals outside [onset-2.5, onset+0.25] are ignored.
        let mut s4 = samples_for(15.0, &p);
        s4[idx(7.25, &p)].ammo_delta = 60;
        s4[idx(10.5, &p)].ammo_delta = 60;
        let h = build(&[elim(10.0, 410)], &s4, &g0, 60.0);
        assert!(!h.rows[0].enabled);
        assert!(
            h.rows[0]
                .reason
                .contains("support=ammo:0,gunfire:0,damage:0")
        );
    }

    #[test]
    fn validated_elimination_is_extended_to_min_length() {
        let p = profile();
        // Elimination at onset 0.0: clamped window 0..3 -> extended to 0..48.
        let mut s = samples_for(5.0, &p);
        s[idx(0.0, &p)].ammo_delta = 50;
        s[idx(0.25, &p)].ammo_delta = 50;
        let g = vec![0u16; s.len()];
        let out = build(&[elim(0.0, 410)], &s, &g, 60.0);
        let r = &out.rows[0];
        assert!(r.enabled);
        assert_eq!(r.category, "elimination");
        assert_eq!((r.in_frame, r.out_frame), (0, 48));
        assert!((r.cut_duration_sec - 0.8).abs() < 1e-12);
        assert_eq!(r.score, 0.85);
        assert_eq!(
            r.reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0; extended_min_length"
        );

        // 0.5 s source cannot reach 48 frames -> disabled too_short with score 0.
        let tiny = build(&[elim(0.0, 410)], &s, &g, 0.5);
        let t = &tiny.rows[0];
        assert!(!t.enabled);
        assert_eq!(t.score, 0.0);
        assert_eq!((t.in_frame, t.out_frame), (0, 30));
        assert_eq!(
            t.reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0; extended_min_length; too_short; disabled_by_default"
        );
        assert_eq!(tiny.stats.eliminations_validated, 1);
    }

    #[test]
    fn multi_knock_adaptive_start_follows_activity_chain() {
        let p = profile();
        let s = samples_for(20.0, &p);
        let mut g = vec![0u16; s.len()];
        // Connected chain attached to first knock at 10.0: 7.5 -> 6.0 (1.5 s).
        g[idx(7.5, &p)] = 2;
        g[idx(6.0, &p)] = 2;
        // Older burst at 3.0 is 3.0 s before 6.0 (inside lookback) and breaks the chain.
        g[idx(3.0, &p)] = 5;
        // Continuity evidence strictly between 10.0 and 13.0 (gunfire=1).
        g[idx(11.0, &p)] = 1;
        g[idx(12.0, &p)] = 1;
        let out = build(&[kd(10.0, 100), kd(13.0, 150)], &s, &g, 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert_eq!(r.knock_count, 2);
        assert_eq!(r.in_frame, 276); // (6.0 - 1.4) * 60
        assert_eq!(r.out_frame, 822); // (13.0 + 0.7) * 60
        assert_eq!(
            r.reason,
            "merged_knocks=2; max_gap=3.000; pre_margin=1.40; post=0.70; engagement=6.000; support=ammo:0,gunfire:4,damage:0"
        );
        assert_eq!(
            r.notes,
            "last_knock_onset=13.000; first_knock_onset=10.000; max_gap=3.000; engagement=6.000; support=ammo:0,gunfire:4,damage:0; x=100"
        );
        assert_eq!(r.score, 1.6);

        // Ammo delta > ammo_event_delta counts as activity; a single gunfire bin count of 1 does not.
        let mut s2 = samples_for(20.0, &p);
        s2[idx(5.0, &p)].ammo_delta = 46;
        let mut g2 = vec![0u16; s2.len()];
        g2[idx(7.0, &p)] = 1; // inactive: too weak
        g2[idx(8.25, &p)] = 1;
        g2[idx(11.0, &p)] = 1; // continuity bridge between the two knocks
        g2[idx(12.0, &p)] = 1;
        let out2 = build(&[kd(10.0, 100), kd(13.0, 150)], &s2, &g2, 120.0);
        let r2 = &out2.rows[0];
        assert_eq!(r2.in_frame, 216); // (5.0 - 1.4) * 60
        assert_eq!(r2.out_frame, 822);
        assert!(r2.reason.contains("engagement=5.000"));
        assert!(r2.reason.contains("support=ammo:0,gunfire:3,damage:0"));
    }

    #[test]
    fn multi_knock_falls_back_to_short_pre_without_activity() {
        let p = profile();
        let s = samples_for(20.0, &p);
        let mut g = vec![0u16; s.len()];
        g[idx(8.0, &p)] = 1; // below the gunfire>=2 engagement threshold
        g[idx(11.0, &p)] = 1; // continuity bridges (gunfire>=1) between the knocks
        g[idx(12.0, &p)] = 1;
        let out = build(&[kd(10.0, 100), kd(13.0, 150)], &s, &g, 120.0);
        let r = &out.rows[0];
        assert_eq!(r.in_frame, 507); // (10.0 - 1.55) * 60
        assert_eq!(r.out_frame, 822);
        assert_eq!(
            r.reason,
            "merged_knocks=2; max_gap=3.000; pre_margin=1.40; post=0.70; engagement=fallback_short_pre; support=ammo:0,gunfire:3,damage:0"
        );
        assert!(r.notes.contains("engagement=fallback"));
        // Gunfire hits count as support signals (score +0.10) even though single
        // hits are too weak to start an engagement chain.
        assert_eq!(r.score, 1.6);
    }

    #[test]
    fn multi_knock_lookback_window_limits_engagement_search() {
        let p = profile();
        // lookback = 7.5 s -> lower sample index 10 (t=2.5) for first knock at 10.0.
        let s = samples_for(20.0, &p);
        let mut g_inside = vec![0u16; s.len()];
        g_inside[idx(2.5, &p)] = 2;
        g_inside[idx(11.0, &p)] = 1; // continuity bridge
        g_inside[idx(12.0, &p)] = 1;
        let inside = build(&[kd(10.0, 1), kd(13.0, 2)], &s, &g_inside, 120.0);
        assert_eq!(inside.rows.len(), 1);
        assert!(inside.rows[0].reason.contains("engagement=2.500"));
        assert_eq!(inside.rows[0].in_frame, 66); // (2.5 - 1.4) * 60

        let mut g_outside = vec![0u16; s.len()];
        g_outside[idx(2.25, &p)] = 2;
        g_outside[idx(11.0, &p)] = 1; // continuity bridge
        g_outside[idx(12.0, &p)] = 1;
        let outside = build(&[kd(10.0, 1), kd(13.0, 2)], &s, &g_outside, 120.0);
        assert_eq!(outside.rows.len(), 1);
        assert!(
            outside.rows[0]
                .reason
                .contains("engagement=fallback_short_pre")
        );
        assert_eq!(outside.rows[0].in_frame, 507);
    }

    #[test]
    fn multi_knock_score_combines_knocks_elim_and_support() {
        let p = profile();
        let mut s = samples_for(25.0, &p);
        s[idx(8.0, &p)].ammo_delta = 46;
        s[idx(9.0, &p)].damage_delta = 500;
        let mut g = vec![0u16; s.len()];
        g[idx(10.0, &p)] = 2;
        // Continuity evidence bridging 10->13 and 13->17 (gunfire=1 hits).
        for t in [11.0, 12.0, 14.0, 15.0, 16.0] {
            g[idx(t, &p)] = 1;
        }
        let out = build(
            &[kd(10.0, 1), kd(13.0, 2), kd(17.0, 3), elim(18.0, 410)],
            &s,
            &g,
            120.0,
        );
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert_eq!(r.knock_count, 3);
        assert_eq!(r.event_type, "knocked_down_multi+eliminated");
        assert_eq!(r.score, 2.55);
        // The ammo signal at t=8.0 extends the activity chain back from 10.0.
        assert_eq!(
            r.reason,
            "merged_knocks=3; max_gap=4.000; pre_margin=1.40; post=0.70; engagement=8.000; elim_confirmed; support=ammo:1,gunfire:7,damage:1"
        );
        assert_eq!(r.in_frame, 396); // (8.0 - 1.4) * 60
        assert_eq!(r.out_frame, 1062); // (17.0 + 0.7) * 60
        assert_eq!(r.event_end_sec, 17.75);
    }

    #[test]
    fn continuity_quiet_stretch_splits_otherwise_mergeable_pair() {
        let p = profile();
        let s = samples_for(20.0, &p);
        // Pair at 10.0 + 12.5 (gap 2.5): one active sample at 11.0 leaves quiet
        // runs of 3 and 5 samples (max 1.25 s < 1.5 s) -> merged.
        let mut g_merge = vec![0u16; s.len()];
        g_merge[idx(11.0, &p)] = 1;
        assert_eq!(longest_quiet_run(&s, &g_merge, 10.0, 12.5, &p), 5);
        assert!(!has_quiet_stretch(&s, &g_merge, 10.0, 12.5, &p));
        let merged = build(&[kd(10.0, 100), kd(12.5, 200)], &s, &g_merge, 120.0);
        assert_eq!(merged.rows.len(), 1);
        let r = &merged.rows[0];
        assert_eq!(r.knock_count, 2);
        assert_eq!(r.event_type, "knocked_down_multi");
        assert_eq!(r.in_frame, 507);
        assert_eq!(r.out_frame, 792); // (12.5 + 0.7) * 60
        assert!(r.reason.contains("post=0.70"));
        assert!(r.reason.contains("support=ammo:0,gunfire:1,damage:0"));

        // Pair at 10.0 + 12.75 (gap 2.75 <= 5.25): active at 11.0 leaves a
        // 6-sample quiet run (1.5 s) -> split into two isolated single fights.
        let mut g_split = vec![0u16; s.len()];
        g_split[idx(11.0, &p)] = 1;
        assert_eq!(longest_quiet_run(&s, &g_split, 10.0, 12.75, &p), 6);
        assert!(has_quiet_stretch(&s, &g_split, 10.0, 12.75, &p));
        let split = build(&[kd(10.0, 100), kd(12.75, 200)], &s, &g_split, 120.0);
        assert_eq!(split.rows.len(), 2);
        assert!(
            split
                .rows
                .iter()
                .all(|r| r.category == "own_fight" && r.enabled && r.knock_count == 1)
        );
        assert!(split.rows.iter().all(|r| r.event_type == "knocked_down"));
        assert_eq!(
            (split.rows[0].in_frame, split.rows[0].out_frame),
            (507, 603)
        );
        assert_eq!(
            (split.rows[1].in_frame, split.rows[1].out_frame),
            (672, 768)
        );
        assert!(split.rows[0].out_frame <= split.rows[1].in_frame);
    }

    #[test]
    fn continuity_bridges_five_second_gap_with_mixed_evidence_and_splits_on_quiet() {
        let p = profile();
        let mut s = samples_for(20.0, &p);
        let mut g = vec![0u16; s.len()];
        // Mixed ammo/damage/gunfire evidence strictly between 10.0 (idx 40)
        // and 15.0 (idx 60): quiet runs never exceed 4 samples (1.0 s).
        s[idx(11.0, &p)].ammo_delta = 46;
        s[idx(12.25, &p)].damage_delta = 500;
        g[idx(13.5, &p)] = 1;
        s[idx(14.75, &p)].ammo_delta = 50;
        assert_eq!(longest_quiet_run(&s, &g, 10.0, 15.0, &p), 4);

        let out = build(&[kd(10.0, 100), kd(15.0, 150)], &s, &g, 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert_eq!(r.knock_count, 2);
        assert_eq!(r.event_type, "knocked_down_multi");
        assert_eq!(r.in_frame, 507);
        assert_eq!(r.out_frame, 942); // (15.0 + 0.7) * 60
        assert_eq!(r.score, 1.80); // 1 + 0.5 + 0.10 * 3 support signals
        assert_eq!(
            r.reason,
            "merged_knocks=2; max_gap=5.000; pre_margin=1.40; post=0.70; engagement=fallback_short_pre; support=ammo:2,gunfire:1,damage:1"
        );

        // Without bridging evidence the same gap holds a long quiet stretch and
        // splits into two isolated single-knock fights.
        let quiet_samples = samples_for(20.0, &p);
        let quiet_gunfire = vec![0u16; quiet_samples.len()];
        assert!(has_quiet_stretch(
            &quiet_samples,
            &quiet_gunfire,
            10.0,
            15.0,
            &p
        ));
        let split = build(
            &[kd(10.0, 100), kd(15.0, 150)],
            &quiet_samples,
            &quiet_gunfire,
            120.0,
        );
        assert_eq!(split.rows.len(), 2);
        assert!(
            split
                .rows
                .iter()
                .all(|r| r.knock_count == 1 && r.event_type == "knocked_down")
        );
        assert_eq!(
            (split.rows[0].in_frame, split.rows[0].out_frame),
            (507, 603)
        );
        assert_eq!(
            (split.rows[1].in_frame, split.rows[1].out_frame),
            (807, 903)
        );
    }

    #[test]
    fn continuity_keeps_2354_like_pair_merged_with_damage_ammo_evidence() {
        let p = profile();
        let mut s = samples_for(120.0, &p);
        let mut g = vec![0u16; s.len()];
        // 112.5 -> 116.0 (gap 3.5): ammo/damage/gunfire evidence continues between.
        s[idx(113.5, &p)].ammo_delta = 46;
        s[idx(114.5, &p)].damage_delta = 500;
        g[idx(115.5, &p)] = 1;
        assert_eq!(longest_quiet_run(&s, &g, 112.5, 116.0, &p), 3);

        let out = build(&[kd(112.5, 377), kd(116.0, 390)], &s, &g, 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert_eq!(r.knock_count, 2);
        assert_eq!(r.event_type, "knocked_down_multi");
        assert_eq!(r.in_frame, 6657); // (112.5 - 1.55) * 60
        assert_eq!(r.out_frame, 7002); // (116.0 + 0.7) * 60
        assert_eq!(r.score, 1.80);
        assert_eq!(
            r.reason,
            "merged_knocks=2; max_gap=3.500; pre_margin=1.40; post=0.70; engagement=fallback_short_pre; support=ammo:1,gunfire:1,damage:1"
        );
    }

    #[test]
    fn engagement_lookback_is_bounded_by_previous_own_cut() {
        let p = profile();
        let mut s = samples_for(20.0, &p);
        let g = vec![0u16; s.len()];
        // Activity inside the first cut's pre-roll (t=8.5) would pull an
        // unbounded lookback back into the previous shot.
        s[idx(8.5, &p)].ammo_delta = 50;
        // Second cluster: 14.0 + 16.0 (gap 2.0) with continuity evidence at
        // 14.5/15.0/15.5, but no qualifying engagement activity before 14.0.
        s[idx(14.5, &p)].ammo_delta = 46;
        s[idx(15.0, &p)].ammo_delta = 46;
        s[idx(15.5, &p)].ammo_delta = 46;

        // Direct check: unbounded search finds the old ammo hit at index 34;
        // bounded search (lower bound 45) never looks there.
        assert_eq!(find_engagement_index(&s, &g, 14.0, &p), Some(34));
        let prev_single = build(&[kd(10.0, 350)], &s, &g, 120.0);
        assert_eq!(
            (prev_single.rows[0].in_frame, prev_single.rows[0].out_frame),
            (507, 603)
        );
        // lower = floor((603 / 60 + 1.4) * 4) = floor(45.8) = 45 (t=11.25)
        assert_eq!(find_engagement_index_bounded(&s, &g, 14.0, 45, &p), None);

        let out = build(
            &[kd(10.0, 350), kd(14.0, 360), kd(16.0, 370)],
            &s,
            &g,
            120.0,
        );
        assert_eq!(out.rows.len(), 2);
        let (single, multi) = (&out.rows[0], &out.rows[1]);
        assert_eq!((single.in_frame, single.out_frame), (507, 603));
        assert_eq!(multi.knock_count, 2);
        // Fallback short pre (14.0 - 1.55 = 12.45 -> frame 747), NOT the old
        // unbounded engagement at 8.5 (which would clamp to frame 603).
        assert_eq!(multi.in_frame, 747);
        assert_eq!(multi.out_frame, 1002); // (16.0 + 0.7) * 60
        assert!(multi.in_frame >= single.out_frame);
        assert!(multi.reason.contains("engagement=fallback_short_pre"));
        assert!(multi.reason.contains("post=0.70"));
        assert!(multi.reason.contains("support=ammo:3,gunfire:0,damage:0"));
    }

    #[test]
    fn short_own_cut_at_start_or_eof_is_extended_to_min_length() {
        // Onset 0.0: clamped window [0, 3) = 3 frames -> extended forward to 48.
        let out = build(&[kd(0.0, 405)], &[], &[], 120.0);
        assert_eq!(out.rows.len(), 1);
        let r = &out.rows[0];
        assert!(r.enabled);
        assert_eq!((r.in_frame, r.out_frame), (0, 48));
        assert!((r.cut_duration_sec - 0.8).abs() < 1e-12);
        assert_eq!(r.score, 1.0);
        assert_eq!(
            r.reason,
            "isolated_knock; short_window=1.550/0.050; support=ammo:0,gunfire:0,damage:0; extended_min_length"
        );

        // Near-EOF window with 1 frame left: post_iso=0 gives in=7199, out=7200;
        // forward extension is capped at 7200, so in_frame extends back to 7152.
        let mut q = profile();
        q.pre_iso_sec = 0.0;
        q.post_iso_sec = 0.0;
        let tail = build_rows("x", &[kd(119.99, 1)], &[], &[], 120.0, &q);
        let t = &tail.rows[0];
        assert!(t.enabled);
        assert_eq!((t.in_frame, t.out_frame), (7152, 7200));
        assert!((t.cut_duration_sec - 0.8).abs() < 1e-12);
        assert!(t.reason.ends_with("; extended_min_length"));

        // Too-short source: 0.5 s file = 30 frames total < 48. The window extends
        // as far as possible (0..30) then disables as too_short with score 0.
        let tiny = build(&[kd(0.4, 1)], &[], &[], 0.5);
        let s = &tiny.rows[0];
        assert!(!s.enabled);
        assert_eq!(s.score, 0.0);
        assert_eq!((s.in_frame, s.out_frame), (0, 30));
        assert_eq!(
            s.reason,
            "isolated_knock; short_window=1.550/0.050; support=ammo:0,gunfire:0,damage:0; extended_min_length; too_short; disabled_by_default"
        );

        // Direct helper check: backward extension is limited by min_in_frame.
        assert_eq!(
            extend_to_min_length(86, 90, 48, 120, 0),
            (72, 120, true, false)
        );
        assert_eq!(
            extend_to_min_length(48, 57, 48, 60, 48),
            (48, 60, true, true)
        );
        assert_eq!(
            extend_to_min_length(0, 60, 48, 60, 0),
            (0, 60, false, false)
        );
    }

    #[test]
    fn own_frames_are_clamped_against_previous_own_cut_and_duration() {
        let mut p = profile();
        p.pre_iso_sec = 6.0;
        p.post_iso_sec = 1.0;
        let out = build_rows("x", &[kd(10.0, 1), kd(16.5, 2)], &[], &[], 120.0, &p);
        assert_eq!(out.rows.len(), 2);
        // Row 1: [4.0, 11.0] -> frames 240..660.
        assert_eq!((out.rows[0].in_frame, out.rows[0].out_frame), (240, 660));
        // Row 2 wants [10.5, 17.5] -> 630..1050, clamped to start at 660.
        assert_eq!((out.rows[1].in_frame, out.rows[1].out_frame), (660, 1050));
        assert_eq!(out.rows[0].out_frame, out.rows[1].in_frame);

        // End of source clamps out_frame to duration * fps.
        let mut q = profile();
        q.pre_iso_sec = 6.0;
        q.post_iso_sec = 5.0;
        let tail = build_rows("x", &[kd(119.9, 1)], &[], &[], 120.0, &q);
        assert_eq!(tail.rows[0].in_frame, 6834);
        assert_eq!(tail.rows[0].out_frame, 7200);
        assert_eq!(tail.rows[0].source_max_frame, 7200);
    }

    #[test]
    fn overlap_dedup_disables_enabled_elimination_over_own_fight() {
        let p = profile();
        let mut s = samples_for(15.0, &p);
        s[idx(7.0, &p)].ammo_delta = 50;
        s[idx(7.25, &p)].ammo_delta = 50;
        let g = vec![0u16; s.len()];
        // Elim at 9.5 is before the KD at 10.0, so standalone; it validates from
        // ammo at 7.0/7.25 and overlaps the own row frames 507..603.
        let out = build(&[elim(9.5, 410), kd(10.0, 350)], &s, &g, 120.0);
        let own = rows_only(&out, "own_fight");
        let el = rows_only(&out, "elimination");
        assert_eq!(own.len(), 1);
        assert!(own[0].enabled);
        assert_eq!(el.len(), 1);
        assert_eq!((el[0].in_frame, el[0].out_frame), (477, 573));
        assert!(!el[0].enabled);
        assert_eq!(
            el[0].reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0; overlap_dedup"
        );
        assert_eq!(out.stats.eliminations_validated, 1);

        // Non-overlapping validated elim stays enabled.
        let mut s2 = samples_for(30.0, &p);
        s2[idx(18.0, &p)].ammo_delta = 50;
        s2[idx(18.25, &p)].ammo_delta = 50;
        let g2 = vec![0u16; s2.len()];
        let out2 = build(&[kd(10.0, 350), elim(20.0, 410)], &s2, &g2, 120.0);
        let el2 = rows_only(&out2, "elimination");
        assert_eq!(el2.len(), 1);
        assert!(el2[0].enabled);
        assert_eq!(
            el2[0].reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0"
        );
        assert_eq!(out2.rows.iter().filter(|r| r.enabled).count(), 2);
    }

    #[test]
    fn overlap_dedup_disables_later_of_two_overlapping_eliminations() {
        let p = profile();
        let mut s = samples_for(40.0, &p);
        // Inside both elimination validation windows: [7.5, 10.25] and [8.75, 11.5].
        s[idx(8.75, &p)].ammo_delta = 50;
        s[idx(9.0, &p)].ammo_delta = 50;
        let g = vec![0u16; s.len()];
        let out = build(
            &[elim(10.0, 381), elim(11.25, 381), kd(30.0, 350)],
            &s,
            &g,
            120.0,
        );
        let el = rows_only(&out, "elimination");
        assert_eq!(el.len(), 2);
        // Earlier elimination: frames 507..603, kept.
        assert_eq!((el[0].in_frame, el[0].out_frame), (507, 603));
        assert!(el[0].enabled);
        assert_eq!(
            el[0].reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0"
        );
        // Later elimination: frames 582..678 overlaps 507..603 -> disabled.
        assert_eq!((el[1].in_frame, el[1].out_frame), (582, 678));
        assert!(!el[1].enabled);
        assert_eq!(
            el[1].reason,
            "elim_validated; support=ammo:2,gunfire:0,damage:0; overlap_dedup"
        );
        assert_eq!(out.stats.eliminations_validated, 2);
        // Own fight far later stays enabled; no two enabled rows overlap.
        let own = rows_only(&out, "own_fight");
        assert_eq!(own.len(), 1);
        assert!(own[0].enabled);
        let mut spans: Vec<(u64, u64)> = out
            .rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| (r.in_frame, r.out_frame))
            .collect();
        spans.sort_unstable();
        assert_eq!(spans.len(), 2);
        for w in spans.windows(2) {
            assert!(w[0].1 <= w[1].0, "enabled rows overlap: {w:?}");
        }
    }

    #[test]
    fn finalize_rows_sorts_by_source_and_time_and_assigns_cut_ids() {
        let p = profile();
        let a = build_rows(
            "a.DVR.mp4",
            &[elim(2.0, 410), kd(20.0, 350)],
            &[],
            &[],
            120.0,
            &p,
        );
        let b = build_rows(
            "b.DVR.mp4",
            &[kd(10.0, 350), assist(5.0, 250)],
            &[],
            &[],
            120.0,
            &p,
        );
        let mut rows = Vec::new();
        rows.extend(b.rows.clone());
        rows.extend(a.rows.clone());
        finalize_rows(&mut rows);
        let order: Vec<(usize, &str, u64, &str)> = rows
            .iter()
            .map(|r| (r.cut_id, r.source.as_str(), r.in_frame, r.category.as_str()))
            .collect();
        assert_eq!(order.len(), 4);
        assert_eq!(order[0], (1, "a.DVR.mp4", 27, "elimination"));
        assert_eq!(order[1], (2, "a.DVR.mp4", 1107, "own_fight"));
        assert_eq!(order[2], (3, "b.DVR.mp4", 207, "assist_knock"));
        assert_eq!(order[3], (4, "b.DVR.mp4", 507, "own_fight"));

        // Same source name but passed out of chronological order.
        let a2 = build_rows(
            "s.DVR.mp4",
            &[elim(2.0, 410), kd(20.0, 350)],
            &[],
            &[],
            120.0,
            &p,
        );
        let b2 = build_rows(
            "s.DVR.mp4",
            &[kd(10.0, 350), assist(5.0, 250)],
            &[],
            &[],
            120.0,
            &p,
        );
        let mut mixed = Vec::new();
        mixed.extend(a2.rows);
        mixed.extend(b2.rows);
        finalize_rows(&mut mixed);
        let expected: Vec<u64> = vec![27, 207, 507, 1107];
        let got: Vec<u64> = mixed.iter().map(|r| r.in_frame).collect();
        assert_eq!(got, expected);
        assert!(mixed.iter().enumerate().all(|(i, r)| r.cut_id == i + 1));
    }

    #[test]
    fn max_duration_trims_enabled_rows_chronologically_and_skips_oversized() {
        // Three single fights at ~10s, 20s, 30s (each 96 frames = 1.6 s), plus
        // a disabled assist row.
        let mut rows = build(
            &[kd(10.0, 1), kd(20.0, 2), kd(30.0, 3), assist(40.0, 4)],
            &[],
            &[],
            120.0,
        )
        .rows;
        finalize_rows(&mut rows);
        // 1.6 + 1.6 + 1.6 = 4.8 > 3.3 -> third enabled row is trimmed.
        let trim = apply_max_duration(&mut rows, 3.3, 60);
        assert_eq!(trim.trimmed_rows, 1);
        assert!((trim.trimmed_duration_sec - 1.6).abs() < 1e-12);
        assert!((trim.kept_duration_sec - 3.2).abs() < 1e-12);
        let own: Vec<&ShotRow> = rows.iter().filter(|r| r.category == "own_fight").collect();
        assert!(own[0].enabled && own[1].enabled && !own[2].enabled);
        assert!(own[2].reason.ends_with("; trimmed_by_max_duration"));
        let assist_row = rows.iter().find(|r| r.category == "assist_knock").unwrap();
        assert!(!assist_row.enabled);
        assert_eq!(assist_row.reason, "assist_knock; disabled_by_default");

        // max_duration 0 = unlimited, no further trims.
        let unlimited = apply_max_duration(&mut rows, 0.0, 60);
        assert_eq!(unlimited.trimmed_rows, 0);
        assert!((unlimited.kept_duration_sec - 3.2).abs() < 1e-12);

        // Oversized row is skipped and a later smaller row still fits.
        let mk = |src: &str, in_frame: u64, frames: u64| ShotRow {
            cut_id: 0,
            enabled: true,
            source: src.to_string(),
            in_frame,
            out_frame: in_frame + frames,
            category: "own_fight".to_string(),
            event_type: "knocked_down".to_string(),
            event_onset_sec: 0.0,
            event_end_sec: 0.0,
            knock_count: 1,
            reason: "isolated_knock".to_string(),
            score: 1.0,
            cut_duration_sec: frames as f64 / 60.0,
            notes: String::new(),
            source_max_frame: 7200,
        };
        let mut manual = vec![mk("a", 0, 96), mk("b", 0, 300), mk("c", 0, 96)];
        let t2 = apply_max_duration(&mut manual, 4.0, 60);
        assert_eq!(t2.trimmed_rows, 1);
        assert!(manual[0].enabled);
        assert!(!manual[1].enabled);
        assert!(manual[1].reason.ends_with("; trimmed_by_max_duration"));
        assert!(manual[2].enabled);
        assert!((t2.kept_duration_sec - 3.2).abs() < 1e-12);
        assert!((t2.trimmed_duration_sec - 5.0).abs() < 1e-12);
    }

    #[test]
    fn empty_input_builds_no_rows_and_zero_stats() {
        let p = profile();
        let out = build_rows("x", &[], &[], &[], 0.0, &p);
        assert!(out.rows.is_empty());
        assert_eq!(out.stats.own_knock_events, 0);
        assert_eq!(out.stats.assist_knock_events, 0);
        assert_eq!(out.stats.elimination_events, 0);
    }
}
