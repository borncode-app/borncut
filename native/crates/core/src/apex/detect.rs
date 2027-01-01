//! Banner/feature scoring per sampled frame and temporal grouping into events.
//! Ported from the round-2 POC without changing thresholds or grouping rules.

use serde::{Deserialize, Serialize};

use super::config::{EMBEDDED_ASSIST_PREFIX_PGM, EMBEDDED_ELIM_PGM, EMBEDDED_KD_PGM, Profile};
use super::template::{Rect, Template, best_match};

pub const HALF_W: usize = 960;
pub const HALF_H: usize = 540;
/// Assist-prefix classification only looks at samples within this many seconds
/// of a knocked-down event's onset (the prefix appears at the start of the banner).
pub const ASSIST_CLASSIFY_WINDOW_SEC: f64 = 1.0;

#[derive(Clone, Debug)]
pub struct Detector {
    pub kd: Template,
    pub elim: Template,
    pub assist: Template,
    pub kd_strip: Rect,
    pub elim_strip: Rect,
    pub kd_threshold: f32,
    pub elim_threshold: f32,
    pub assist_kd_gate: f32,
    pub assist_dx_min: isize,
    pub assist_dx_max: isize,
    pub assist_dy: isize,
    pub ammo_roi: Rect,
    pub damage_roi: Rect,
    pub ammo_threshold: u8,
    pub damage_threshold: u8,
    prev_ammo: Vec<bool>,
    prev_damage: Vec<bool>,
}

/// Scores for one 960x540 grayscale frame sampled at `time` seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameScore {
    pub time: f64,
    pub kd_score: f32,
    pub kd_x: usize,
    pub kd_y: usize,
    pub elim_score: f32,
    pub elim_x: usize,
    pub elim_y: usize,
    pub assist_score: f32,
    pub ammo_delta: u32,
    pub damage_delta: u32,
}

impl Detector {
    pub fn from_profile(p: &Profile) -> Result<Self, String> {
        let kd = Template::parse_pgm(EMBEDDED_KD_PGM)?;
        let elim = Template::parse_pgm(EMBEDDED_ELIM_PGM)?;
        let assist = Template::parse_pgm(EMBEDDED_ASSIST_PREFIX_PGM)?;
        for (name, v) in [
            ("kd_threshold", p.kd_threshold),
            ("elim_threshold", p.elim_threshold),
            ("assist_threshold", p.assist_threshold),
            ("assist_kd_gate", p.assist_kd_gate),
        ] {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("{name} must be within 0..1"));
            }
        }
        let kd_strip = Rect::new(p.kd_strip_x0, p.strip_y0, p.kd_strip_x1, p.strip_y1)?;
        let elim_strip = Rect::new(p.elim_strip_x0, p.strip_y0, p.elim_strip_x1, p.strip_y1)?;
        for (name, r) in [("knocked-down", kd_strip), ("eliminated", elim_strip)] {
            if r.x1 > HALF_W || r.y1 > HALF_H {
                return Err(format!(
                    "{name} strip x={}..{} y={}..{} outside {}x{} frame",
                    r.x0, r.x1, r.y0, r.y1, HALF_W, HALF_H
                ));
            }
        }
        if kd.w > kd_strip.x1 - kd_strip.x0 || kd.h > kd_strip.y1 - kd_strip.y0 {
            return Err("knocked-down template does not fit in its search strip".into());
        }
        if elim.w > elim_strip.x1 - elim_strip.x0 || elim.h > elim_strip.y1 - elim_strip.y0 {
            return Err("eliminated template does not fit in its search strip".into());
        }
        if p.assist_dx_min > p.assist_dx_max {
            return Err("assist_dx_min must not exceed assist_dx_max".into());
        }
        if p.assist_dy < 0 {
            return Err("assist_dy must be non-negative".into());
        }
        let ammo_roi = Rect::new(p.ammo_roi_x0, p.ammo_roi_y0, p.ammo_roi_x1, p.ammo_roi_y1)?;
        let damage_roi = Rect::new(
            p.damage_roi_x0,
            p.damage_roi_y0,
            p.damage_roi_x1,
            p.damage_roi_y1,
        )?;
        for (name, r) in [("ammo", ammo_roi), ("damage", damage_roi)] {
            if r.x1 > HALF_W || r.y1 > HALF_H {
                return Err(format!(
                    "{name} ROI x={}..{} y={}..{} outside {}x{} frame",
                    r.x0, r.x1, r.y0, r.y1, HALF_W, HALF_H
                ));
            }
        }
        Ok(Self {
            kd,
            elim,
            assist,
            kd_strip,
            elim_strip,
            kd_threshold: p.kd_threshold,
            elim_threshold: p.elim_threshold,
            assist_kd_gate: p.assist_kd_gate,
            assist_dx_min: p.assist_dx_min,
            assist_dx_max: p.assist_dx_max,
            assist_dy: p.assist_dy,
            ammo_roi,
            damage_roi,
            ammo_threshold: p.ammo_threshold,
            damage_threshold: p.damage_threshold,
            prev_ammo: Vec::new(),
            prev_damage: Vec::new(),
        })
    }

    fn assist_score_at(
        &self,
        frame: &[u8],
        frame_w: usize,
        frame_h: usize,
        kd_x: usize,
        kd_y: usize,
    ) -> f32 {
        let aw = self.assist.w as isize;
        let ah = self.assist.h as isize;
        let x0 = (kd_x as isize + self.assist_dx_min).max(0);
        let x1 = (kd_x as isize + self.assist_dx_max + aw).min(frame_w as isize);
        let y0 = (kd_y as isize - self.assist_dy).max(0);
        let y1 = (kd_y as isize + ah + self.assist_dy).min(frame_h as isize);
        if x0 >= x1 || y0 >= y1 {
            return 0.0;
        }
        let (x0, x1, y0, y1) = (x0 as usize, x1 as usize, y0 as usize, y1 as usize);
        if x1 - x0 < self.assist.w || y1 - y0 < self.assist.h {
            return 0.0;
        }
        let strip = Rect { x0, y0, x1, y1 };
        match best_match(frame, frame_w, frame_h, strip, &self.assist) {
            Ok(m) => m.score,
            Err(_) => 0.0,
        }
    }

    fn roi_delta(
        &mut self,
        frame: &[u8],
        frame_w: usize,
        frame_h: usize,
        roi: Rect,
        threshold: u8,
        ammo: bool,
    ) -> Result<u32, String> {
        if roi.x1 > frame_w || roi.y1 > frame_h {
            return Err(format!(
                "ROI x={}..{} y={}..{} outside {}x{} frame",
                roi.x0, roi.x1, roi.y0, roi.y1, frame_w, frame_h
            ));
        }
        let rw = roi.x1 - roi.x0;
        let rh = roi.y1 - roi.y0;
        let mut mask = Vec::with_capacity(rw * rh);
        for y in roi.y0..roi.y1 {
            let row = &frame[y * frame_w + roi.x0..y * frame_w + roi.x1];
            for &v in row {
                mask.push(v > threshold);
            }
        }
        let prev = if ammo {
            &mut self.prev_ammo
        } else {
            &mut self.prev_damage
        };
        let delta = if prev.len() == mask.len() {
            prev.iter().zip(mask.iter()).filter(|(a, b)| a != b).count() as u32
        } else {
            0
        };
        *prev = mask;
        Ok(delta)
    }

    /// Score one 960x540 grayscale sample: KD/ELIM NCC, adjacency-gated assist
    /// prefix NCC, and ammo/damage binary-mask deltas against the previous frame.
    pub fn score_frame(
        &mut self,
        frame: &[u8],
        frame_w: usize,
        frame_h: usize,
        time: f64,
    ) -> Result<FrameScore, String> {
        if frame.len() != frame_w * frame_h {
            return Err(format!(
                "frame buffer {} bytes does not match {}x{}",
                frame.len(),
                frame_w,
                frame_h
            ));
        }
        let a = best_match(frame, frame_w, frame_h, self.kd_strip, &self.kd)?;
        let b = best_match(frame, frame_w, frame_h, self.elim_strip, &self.elim)?;
        let assist_score = if a.score >= self.assist_kd_gate {
            self.assist_score_at(frame, frame_w, frame_h, a.x, a.y)
        } else {
            0.0
        };
        let ammo_roi = self.ammo_roi;
        let damage_roi = self.damage_roi;
        let (ammo_threshold, damage_threshold) = (self.ammo_threshold, self.damage_threshold);
        let ammo_delta = self.roi_delta(frame, frame_w, frame_h, ammo_roi, ammo_threshold, true)?;
        let damage_delta =
            self.roi_delta(frame, frame_w, frame_h, damage_roi, damage_threshold, false)?;
        Ok(FrameScore {
            time,
            kd_score: a.score,
            kd_x: a.x,
            kd_y: a.y,
            elim_score: b.score,
            elim_x: b.x,
            elim_y: b.y,
            assist_score,
            ammo_delta,
            damage_delta,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    KnockedDown,
    Eliminated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    KnockedDown,
    AssistKnockedDown,
    Eliminated,
}

impl EventKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EventKind::KnockedDown => "knocked_down",
            EventKind::AssistKnockedDown => "assist_knocked_down",
            EventKind::Eliminated => "eliminated",
        }
    }

    /// Sort order for events sharing the same onset.
    pub fn rank(&self) -> u8 {
        match self {
            EventKind::KnockedDown => 0,
            EventKind::AssistKnockedDown => 1,
            EventKind::Eliminated => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub onset: f64,
    pub end: f64,
    pub peak_kd: f32,
    pub peak_elim: f32,
    pub assist_score: f32,
    pub x: usize,
    pub y: usize,
}

/// Pick at most one banner label for a sample. If both templates fire, the one
/// with the larger margin over its own calibrated threshold wins.
pub fn classify_sample(s: &FrameScore, p: &Profile) -> Option<Label> {
    let kd_ok = s.kd_score >= p.kd_threshold;
    let el_ok = s.elim_score >= p.elim_threshold;
    if kd_ok && el_ok {
        if s.kd_score - p.kd_threshold >= s.elim_score - p.elim_threshold {
            Some(Label::KnockedDown)
        } else {
            Some(Label::Eliminated)
        }
    } else if kd_ok {
        Some(Label::KnockedDown)
    } else if el_ok {
        Some(Label::Eliminated)
    } else {
        None
    }
}

struct OpenEvent {
    label: Label,
    onset: f64,
    last_hit: f64,
    end: f64,
    peak_score: f32,
    peak_kd: f32,
    peak_elim: f32,
    peak_assist: f32,
    x: usize,
    y: usize,
}

impl OpenEvent {
    fn finish(self, p: &Profile) -> Event {
        match self.label {
            Label::KnockedDown => Event {
                kind: if self.peak_assist >= p.assist_threshold {
                    EventKind::AssistKnockedDown
                } else {
                    EventKind::KnockedDown
                },
                onset: self.onset,
                end: self.end,
                peak_kd: self.peak_kd,
                peak_elim: self.peak_elim,
                assist_score: self.peak_assist,
                x: self.x,
                y: self.y,
            },
            Label::Eliminated => Event {
                kind: EventKind::Eliminated,
                onset: self.onset,
                end: self.end,
                peak_kd: self.peak_kd,
                peak_elim: self.peak_elim,
                assist_score: 0.0,
                x: self.x,
                y: self.y,
            },
        }
    }
}

/// Group above-threshold samples into banner events. Gaps up to
/// `merge_gap_sec` are bridged so a single dropped sample does not split one
/// banner into two events. KD and assist renders of the same label are grouped
/// together; an event becomes `AssistKnockedDown` when its peak assist-prefix
/// score within `ASSIST_CLASSIFY_WINDOW_SEC` of the event onset reaches
/// `assist_threshold`. Later assist banners inside a long own-knock event must
/// not reclassify the event (and do not affect `Event.assist_score`).
pub fn group_events(samples: &[FrameScore], p: &Profile) -> Vec<Event> {
    let dt = 1.0 / p.sample_fps;
    let mut events: Vec<Event> = Vec::new();
    let mut open: Option<OpenEvent> = None;

    for s in samples {
        let Some(label) = classify_sample(s, p) else {
            continue;
        };
        let (score, x, y) = match label {
            Label::KnockedDown => (s.kd_score, s.kd_x, s.kd_y),
            Label::Eliminated => (s.elim_score, s.elim_x, s.elim_y),
        };
        let can_extend = matches!(&open, Some(o)
            if o.label == label && s.time - o.last_hit <= p.merge_gap_sec + 1e-9);
        if can_extend {
            let o = open.as_mut().unwrap();
            o.last_hit = s.time;
            o.end = s.time + dt;
            if score > o.peak_score {
                o.peak_score = score;
                o.x = x;
                o.y = y;
            }
            o.peak_kd = o.peak_kd.max(s.kd_score);
            o.peak_elim = o.peak_elim.max(s.elim_score);
            if label == Label::KnockedDown && s.time - o.onset <= ASSIST_CLASSIFY_WINDOW_SEC + 1e-9
            {
                o.peak_assist = o.peak_assist.max(s.assist_score);
            }
        } else {
            if let Some(o) = open.take() {
                events.push(o.finish(p));
            }
            open = Some(OpenEvent {
                label,
                onset: s.time,
                last_hit: s.time,
                end: s.time + dt,
                peak_score: score,
                peak_kd: s.kd_score,
                peak_elim: s.elim_score,
                peak_assist: if label == Label::KnockedDown {
                    s.assist_score
                } else {
                    0.0
                },
                x,
                y,
            });
        }
    }
    if let Some(o) = open {
        events.push(o.finish(p));
    }
    events.sort_by(|a, b| a.onset.total_cmp(&b.onset));
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apex::template::GrayImage;

    fn profile() -> Profile {
        Profile::embedded().unwrap()
    }

    fn sample(t: f64, kd: f32, el: f32) -> FrameScore {
        FrameScore {
            time: t,
            kd_score: kd,
            kd_x: 350,
            kd_y: 383,
            elim_score: el,
            elim_x: 410,
            elim_y: 383,
            assist_score: 0.0,
            ammo_delta: 0,
            damage_delta: 0,
        }
    }

    fn paste(frame: &mut [u8], fw: usize, img: &GrayImage, x: usize, y: usize) {
        for row in 0..img.h {
            for col in 0..img.w {
                frame[(y + row) * fw + x + col] = img.data[row * img.w + col];
            }
        }
    }

    #[test]
    fn groups_banner_and_bridges_one_missed_sample() {
        let p = profile();
        let s = vec![
            sample(0.0, 0.1, 0.1),
            sample(0.25, 0.9, 0.2),
            sample(0.50, 0.85, 0.2),
            sample(0.75, 0.2, 0.2), // dropped sample
            sample(1.00, 0.88, 0.2),
            sample(1.25, 0.1, 0.2),
            sample(1.50, 0.1, 0.2),
            sample(1.75, 0.1, 0.2),
            sample(2.00, 0.8, 0.2),
        ];
        let ev = group_events(&s, &p);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].kind, EventKind::KnockedDown);
        assert_eq!(ev[0].onset, 0.25);
        assert_eq!(ev[0].end, 1.25);
        assert!((ev[0].peak_kd - 0.9).abs() < 1e-6);
        assert_eq!(ev[0].assist_score, 0.0);
        assert_eq!(ev[1].onset, 2.0);
    }

    #[test]
    fn classifies_elimination_and_uses_margin_when_both_fire() {
        let p = profile();
        assert_eq!(
            classify_sample(&sample(0.0, 0.1, 0.9), &p),
            Some(Label::Eliminated)
        );
        assert_eq!(classify_sample(&sample(0.0, 0.1, 0.1), &p), None);
        // Both above threshold: ELIM margin 0.18 vs KD margin 0.25.
        assert_eq!(
            classify_sample(&sample(0.0, 0.95, 0.90), &p),
            Some(Label::KnockedDown)
        );
        assert_eq!(
            classify_sample(&sample(0.0, 0.80, 0.95), &p),
            Some(Label::Eliminated)
        );
    }

    #[test]
    fn assist_event_is_classified_by_peak_assist_score() {
        let p = profile();
        let mut a = sample(0.25, 0.90, 0.2);
        a.assist_score = 0.20;
        let mut b = sample(0.50, 0.85, 0.2);
        b.assist_score = 0.80;
        let mut c = sample(0.75, 0.88, 0.2);
        c.assist_score = 0.55;
        let mut d = sample(1.50, 0.90, 0.2); // 0.75 s gap > merge gap -> new event
        d.assist_score = 0.10;
        let mut e = sample(1.75, 0.86, 0.2);
        e.assist_score = 0.50;
        let ev = group_events(&[a, b, c, d, e], &p);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].kind, EventKind::AssistKnockedDown);
        assert!((ev[0].assist_score - 0.80).abs() < 1e-6);
        assert!((ev[0].peak_kd - 0.90).abs() < 1e-6);
        assert_eq!(ev[0].onset, 0.25);
        assert_eq!(ev[0].end, 1.0);
        assert_eq!(ev[1].kind, EventKind::KnockedDown);
        assert!((ev[1].assist_score - 0.50).abs() < 1e-6);
    }

    #[test]
    fn assist_classification_uses_only_first_second_from_onset() {
        let p = profile();
        let mut samples: Vec<FrameScore> = Vec::new();

        // Event 1 (onset 0.0, long 3.25 s own knock): low assist at the start,
        // then an assist knock 2.0 s in pushes the full-event max to 0.99.
        // It must stay KnockedDown and report the onset-window score 0.10.
        for k in 0..=12 {
            let mut s = sample(k as f64 * 0.25, 0.90, 0.2);
            s.assist_score = if k >= 8 { 0.99 } else { 0.10 };
            samples.push(s);
        }

        // Event 2 (onset 4.0): assist high at onset+1.0 (inclusive), plus a
        // higher 0.95 at onset+1.5 (outside the window, ignored) -> assist 0.80.
        for k in 0..=6 {
            let mut s = sample(4.0 + k as f64 * 0.25, 0.90, 0.2);
            s.assist_score = match k {
                4 => 0.80,
                6 => 0.95,
                _ => 0.10,
            };
            samples.push(s);
        }

        // Event 3 (onset 7.0): only high assist at onset+1.25 (outside window)
        // -> own knocked down, assist_score 0.10.
        for k in 0..=5 {
            let mut s = sample(7.0 + k as f64 * 0.25, 0.90, 0.2);
            s.assist_score = if k == 5 { 0.85 } else { 0.10 };
            samples.push(s);
        }

        let ev = group_events(&samples, &p);
        assert_eq!(ev.len(), 3);

        assert_eq!(ev[0].kind, EventKind::KnockedDown);
        assert_eq!((ev[0].onset, ev[0].end), (0.0, 3.25));
        assert!((ev[0].peak_kd - 0.90).abs() < 1e-6);
        assert!(
            (ev[0].assist_score - 0.10).abs() < 1e-6,
            "full-event peak leaked into classification: {}",
            ev[0].assist_score
        );

        assert_eq!(ev[1].kind, EventKind::AssistKnockedDown);
        assert_eq!((ev[1].onset, ev[1].end), (4.0, 5.75));
        assert!(
            (ev[1].assist_score - 0.80).abs() < 1e-6,
            "assist_score {} should be the onset-window peak 0.80",
            ev[1].assist_score
        );

        assert_eq!(ev[2].kind, EventKind::KnockedDown);
        assert_eq!((ev[2].onset, ev[2].end), (7.0, 8.5));
        assert!((ev[2].assist_score - 0.10).abs() < 1e-6);
    }

    #[test]
    fn label_switch_finishes_previous_event_even_within_merge_gap() {
        let p = profile();
        let mut third = sample(0.50, 0.30, 0.90);
        third.assist_score = 0.95; // must not leak into an eliminated event
        let ev = group_events(
            &[
                sample(0.0, 0.90, 0.20),
                sample(0.25, 0.85, 0.20),
                third,
                sample(0.75, 0.10, 0.10),
            ],
            &p,
        );
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].kind, EventKind::KnockedDown);
        assert_eq!((ev[0].onset, ev[0].end), (0.0, 0.5));
        assert!((ev[0].peak_kd - 0.90).abs() < 1e-6);
        assert_eq!(ev[1].kind, EventKind::Eliminated);
        assert_eq!((ev[1].onset, ev[1].end), (0.5, 0.75));
        assert!((ev[1].peak_elim - 0.90).abs() < 1e-6);
        assert!((ev[1].peak_kd - 0.30).abs() < 1e-6);
        assert_eq!(ev[1].assist_score, 0.0);
    }

    #[test]
    fn detector_finds_assist_prefix_only_next_to_knocked_down_match() {
        let p = profile();
        let mut det = Detector::from_profile(&p).unwrap();
        let kd_img = GrayImage::parse_pgm(EMBEDDED_KD_PGM).unwrap();
        let assist_img = GrayImage::parse_pgm(EMBEDDED_ASSIST_PREFIX_PGM).unwrap();
        assert_eq!((kd_img.w, kd_img.h), (det.kd.w, det.kd.h));
        assert_eq!((assist_img.w, assist_img.h), (46, 12));

        // "ASSIST," prefix at (390,381) sits 50 px left / 0 px down from the
        // knocked-down template at (440,381): inside [-52,-40] x [-2,+2].
        let mut frame = vec![0u8; HALF_W * HALF_H];
        paste(&mut frame, HALF_W, &kd_img, 440, 381);
        paste(&mut frame, HALF_W, &assist_img, 390, 381);
        let fs = det.score_frame(&frame, HALF_W, HALF_H, 10.0).unwrap();
        assert!(fs.kd_score > 0.95, "kd_score {}", fs.kd_score);
        assert_eq!((fs.kd_x, fs.kd_y), (440, 381));
        assert!(fs.assist_score > 0.95, "assist_score {}", fs.assist_score);

        // Same knocked-down banner without the prefix: assist search strip is
        // adjacent but must stay below the assist threshold.
        let mut own = vec![0u8; HALF_W * HALF_H];
        paste(&mut own, HALF_W, &kd_img, 440, 381);
        let fs_own = det.score_frame(&own, HALF_W, HALF_H, 10.25).unwrap();
        assert!(fs_own.kd_score > 0.95);
        assert!(
            fs_own.assist_score < p.assist_threshold,
            "own assist_score {}",
            fs_own.assist_score
        );

        // Prefix far to the left is outside the adjacency search strip.
        let mut far = vec![0u8; HALF_W * HALF_H];
        paste(&mut far, HALF_W, &kd_img, 440, 381);
        paste(&mut far, HALF_W, &assist_img, 300, 381);
        let fs_far = det.score_frame(&far, HALF_W, HALF_H, 10.5).unwrap();
        assert!(fs_far.kd_score > 0.95);
        assert!(
            fs_far.assist_score < p.assist_threshold,
            "far assist_score {}",
            fs_far.assist_score
        );
    }

    #[test]
    fn detector_gates_assist_search_on_kd_score() {
        let p = profile();
        let mut det = Detector::from_profile(&p).unwrap();
        let flat = vec![0u8; HALF_W * HALF_H];
        let fs = det.score_frame(&flat, HALF_W, HALF_H, 0.0).unwrap();
        assert!(fs.kd_score < p.assist_kd_gate);
        assert_eq!(fs.assist_score, 0.0);
    }

    #[test]
    fn detector_ammo_and_damage_roi_mask_deltas() {
        let p = profile();
        let mut det = Detector::from_profile(&p).unwrap();
        let mut frame = vec![0u8; HALF_W * HALF_H];
        // First frame ever: deltas are zero and masks are seeded.
        let fs0 = det.score_frame(&frame, HALF_W, HALF_H, 0.0).unwrap();
        assert_eq!((fs0.ammo_delta, fs0.damage_delta), (0, 0));

        let ammo_area = (p.ammo_roi_x1 - p.ammo_roi_x0) * (p.ammo_roi_y1 - p.ammo_roi_y0);
        let damage_area = (p.damage_roi_x1 - p.damage_roi_x0) * (p.damage_roi_y1 - p.damage_roi_y0);

        // Exactly at threshold is NOT above threshold (strict >).
        for y in p.ammo_roi_y0..p.ammo_roi_y1 {
            for x in p.ammo_roi_x0..p.ammo_roi_x1 {
                frame[y * HALF_W + x] = p.ammo_threshold;
            }
        }
        for y in p.damage_roi_y0..p.damage_roi_y1 {
            for x in p.damage_roi_x0..p.damage_roi_x1 {
                frame[y * HALF_W + x] = p.damage_threshold;
            }
        }
        let fs1 = det.score_frame(&frame, HALF_W, HALF_H, 0.25).unwrap();
        assert_eq!((fs1.ammo_delta, fs1.damage_delta), (0, 0));

        // One above threshold: full ROI flips.
        for y in p.ammo_roi_y0..p.ammo_roi_y1 {
            for x in p.ammo_roi_x0..p.ammo_roi_x1 {
                frame[y * HALF_W + x] = p.ammo_threshold + 1;
            }
        }
        for y in p.damage_roi_y0..p.damage_roi_y1 {
            for x in p.damage_roi_x0..p.damage_roi_x1 {
                frame[y * HALF_W + x] = p.damage_threshold + 1;
            }
        }
        let fs2 = det.score_frame(&frame, HALF_W, HALF_H, 0.5).unwrap();
        assert_eq!(fs2.ammo_delta as usize, ammo_area);
        assert_eq!(fs2.damage_delta as usize, damage_area);

        // Identical frame: no change.
        let fs3 = det.score_frame(&frame, HALF_W, HALF_H, 0.75).unwrap();
        assert_eq!((fs3.ammo_delta, fs3.damage_delta), (0, 0));

        // Clear 10 rows of ammo ROI and 60 rows of damage ROI: partial XOR count.
        for y in p.ammo_roi_y0..p.ammo_roi_y0 + 10 {
            for x in p.ammo_roi_x0..p.ammo_roi_x1 {
                frame[y * HALF_W + x] = 0;
            }
        }
        for y in p.damage_roi_y0..p.damage_roi_y0 + 60 {
            for x in p.damage_roi_x0..p.damage_roi_x1 {
                frame[y * HALF_W + x] = 0;
            }
        }
        let fs4 = det.score_frame(&frame, HALF_W, HALF_H, 1.0).unwrap();
        assert_eq!(
            fs4.ammo_delta as usize,
            10 * (p.ammo_roi_x1 - p.ammo_roi_x0)
        );
        assert_eq!(
            fs4.damage_delta as usize,
            60 * (p.damage_roi_x1 - p.damage_roi_x0)
        );
    }

    #[test]
    fn detector_validates_profile_geometry() {
        let mut p = profile();
        p.assist_dx_min = -30;
        p.assist_dx_max = -40;
        assert!(Detector::from_profile(&p).is_err());
        let mut p2 = profile();
        p2.ammo_roi_x1 = 2000;
        assert!(Detector::from_profile(&p2).is_err());
        let mut p3 = profile();
        p3.damage_roi_y0 = p3.damage_roi_y1;
        assert!(Detector::from_profile(&p3).is_err());
    }
}
