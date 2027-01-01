//! Apex Legends round-3 shot detector, ported from the standalone POC.
//!
//! Pipeline per source file (all thresholds live in the embedded `profile.json`):
//! 1. FFmpeg decodes 4 fps frames at 960x540 grayscale; each frame is scored with
//!    NCC template matching for the knocked-down / eliminated banners, an
//!    adjacency-gated assist prefix, and ammo/damage HUD mask deltas.
//! 2. FFmpeg extracts 8 kHz mono audio; 20 ms RMS first-difference hops become
//!    per-sample gunfire counts (audio failure means zero gunfire, never a failure).
//! 3. Above-threshold samples are grouped into raw events. This raw scan
//!    (samples, gunfire, grouped raw events, duration) is what the detection cache
//!    stores; it is unchanged by row/selection rule changes.
//! 4. `rows::build_rows` dedupes banners, attaches eliminations, clusters fights,
//!    builds assist and standalone-elimination candidate rows, validates them
//!    with HUD/audio support signals, applies the overlap guard and scores each
//!    row; rows are mapped to BornCut `NewShot`s at 60 fps frame indices and raw
//!    events to `NewEvent`s. This step is re-run from a cached raw scan under the
//!    current embedded rules.
//!
//! Two versions identify the stages: [`RAW_VERSION`] tracks the raw scan and
//! [`PROFILE_VERSION`] tracks the row/selection rules. The cache is keyed by the
//! raw version, so changing only selection rules re-derives shots without
//! rescanning video.

pub mod audio;
pub mod config;
pub mod detect;
pub mod refine;
pub mod rows;
pub mod scan;
pub mod template;

pub use scan::ScanDecode;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::CancelFlag;
use crate::model::{EventKind, MediaFile, ShotKind};
use crate::profile::{DetectError, DetectOutput, NewEvent, NewShot};

use config::Profile;
use detect::{Detector, Event as ApexEvent, EventKind as ApexEventKind};
use rows::{ShotRow, build_rows, finalize_rows};

/// Version reported by `ApexProfile::version` (stored as `apex@round3` on analyzed files).
/// Bump when row/selection rules change; cached raw scans are re-derived without a rescan.
pub const PROFILE_VERSION: &str = "round3";

/// Cache identity of the raw scan. Bump only when templates, scan rates, thresholds,
/// geometry or event grouping change; row/selection-only changes use [`PROFILE_VERSION`].
pub const RAW_VERSION: &str = "raw1";

/// Fraction of the progress bar spent on the video pass; the rest is audio + rows.
const VIDEO_PROGRESS_END: f64 = 0.9;

/// Raw output of one Apex scan: grouped raw events, 4 fps frame scores, gunfire
/// bins and the source duration at scan time. Stored in the detection cache so
/// row building can be re-run under newer rules without rescanning the video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawDetection {
    pub version: String,
    pub duration: f64,
    pub events: Vec<ApexEvent>,
    pub samples: Vec<detect::FrameScore>,
    pub gunfire: Vec<u16>,
}

/// Runs the video and audio scans and groups raw events. Progress goes 0..=0.9
/// during the video pass and continues through audio; the caller reports 1.0
/// once rows are built. Uses software H.264 decode; see
/// [`scan_detection_with_decode`] to choose the decode backend.
pub fn scan_detection(
    ffmpeg: &Path,
    file: &MediaFile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<RawDetection, DetectError> {
    scan_detection_with_decode(ffmpeg, file, cancel, progress, ScanDecode::Software)
}

/// Like [`scan_detection`], with an explicit video decode backend. Audio decode is
/// unchanged and the raw payload is identical for every backend.
pub(crate) fn scan_detection_with_decode(
    ffmpeg: &Path,
    file: &MediaFile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
    decode: ScanDecode,
) -> Result<RawDetection, DetectError> {
    let duration = file.duration;
    if !(duration.is_finite() && duration > 0.0) {
        return Err(DetectError::new(
            "File has no duration",
            "Apex detection needs a positive, finite source duration.",
        ));
    }
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    let profile = Profile::embedded()
        .map_err(|error| DetectError::new("Apex detector profile is invalid", error))?;
    if !profile.game.trim().eq_ignore_ascii_case("apex") {
        return Err(DetectError::new(
            "Apex detector profile is for another game",
            profile.game,
        ));
    }
    let mut detector = Detector::from_profile(&profile)
        .map_err(|error| DetectError::new("Apex detector geometry is invalid", error))?;

    progress(0.0);
    let samples = scan::scan_video_with(
        ffmpeg,
        &file.path,
        &profile,
        &mut detector,
        duration,
        cancel,
        &mut |fraction| {
            progress(fraction.clamp(0.0, 1.0) * VIDEO_PROGRESS_END);
        },
        decode,
    )?;
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    progress(VIDEO_PROGRESS_END);

    let audio_span = 1.0 - VIDEO_PROGRESS_END;
    let gunfire = match scan::scan_audio(
        ffmpeg,
        &file.path,
        profile.sample_fps,
        profile.audio_diff_db,
        duration,
        cancel,
        &mut |fraction| {
            progress(VIDEO_PROGRESS_END + fraction.clamp(0.0, 0.99) * audio_span);
        },
    ) {
        Ok(gunfire) => gunfire,
        Err(error) if cancel.is_cancelled() || error.message == "Cancelled" => {
            return Err(DetectError::cancelled());
        }
        // Audio problems must never fail a video scan: continue with zero gunfire.
        Err(_) => Vec::new(),
    };
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }

    let events = detect::group_events(&samples, &profile);
    Ok(RawDetection {
        version: RAW_VERSION.to_string(),
        duration,
        events,
        samples,
        gunfire,
    })
}

/// Rebuilds the BornCut detector output from a raw scan using the current embedded
/// Apex rules. Fails when the raw payload was produced by an older raw detector.
pub fn build_detection(raw: &RawDetection) -> Result<DetectOutput, DetectError> {
    let profile = Profile::embedded()
        .map_err(|error| DetectError::new("Apex detector profile is invalid", error))?;
    build_detection_with(raw, &profile)
}

/// Like [`build_detection`], with an explicit rule profile so tests can change
/// only selection constants on the same raw payload.
pub(crate) fn build_detection_with(
    raw: &RawDetection,
    profile: &Profile,
) -> Result<DetectOutput, DetectError> {
    if raw.version != RAW_VERSION {
        return Err(DetectError::new(
            "Raw Apex detection is from an older detector version",
            format!(
                "Cached raw version {:?} does not match {:?}.",
                raw.version, RAW_VERSION
            ),
        ));
    }
    if !profile.game.trim().eq_ignore_ascii_case("apex") {
        return Err(DetectError::new(
            "Apex detector profile is for another game",
            profile.game.clone(),
        ));
    }
    // The source label only feeds the CSV-style `ShotRow::source`; mapped
    // outputs do not carry it.
    let mut outcome = build_rows(
        "source",
        &raw.events,
        &raw.samples,
        &raw.gunfire,
        raw.duration,
        profile,
    );
    finalize_rows(&mut outcome.rows);
    Ok(map_output(
        &raw.events,
        &outcome.rows,
        raw.duration,
        profile.fps,
    ))
}

/// Run the full Apex round-3 detector on one source file. The returned output
/// carries the raw detection payload so callers can cache it. Uses software
/// H.264 decode; see [`detect_with_decode`] to choose the decode backend.
pub fn detect(
    ffmpeg: &Path,
    file: &MediaFile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<DetectOutput, DetectError> {
    detect_with_decode(ffmpeg, file, cancel, progress, ScanDecode::Software)
}

/// Like [`detect`], with an explicit video decode backend. The raw payload and
/// derived output are byte-identical for every backend.
pub(crate) fn detect_with_decode(
    ffmpeg: &Path,
    file: &MediaFile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
    decode: ScanDecode,
) -> Result<DetectOutput, DetectError> {
    let raw = scan_detection_with_decode(ffmpeg, file, cancel, progress, decode)?;
    let mut output = build_detection(&raw)?;
    output.raw = Some(Box::new(raw));
    progress(1.0);
    Ok(output)
}

/// BornCut `ShotKind` for one round-3 row.
///
/// Own fights are `Fight` once they merge two or more knocks and `KnockedDown`
/// for an isolated single knock (with or without an attached elimination);
/// assist rows are `Assist`; standalone elimination rows are `Eliminated`.
pub fn row_kind(row: &ShotRow) -> ShotKind {
    match row.category.as_str() {
        "own_fight" if row.knock_count >= 2 => ShotKind::Fight,
        "own_fight" => ShotKind::KnockedDown,
        "assist_knock" => ShotKind::Assist,
        "elimination" => ShotKind::Eliminated,
        _ => ShotKind::Fight,
    }
}

/// Short human-readable reason shown on the shot card.
pub fn row_reason(row: &ShotRow) -> String {
    match row.category.as_str() {
        "own_fight" => {
            let mut reason = if row.knock_count >= 2 {
                format!("Fight ({} knocks)", row.knock_count)
            } else {
                "Knocked down".to_string()
            };
            if row.event_type.contains("eliminated") {
                reason.push_str(" + elimination");
            }
            reason
        }
        "assist_knock" => "Assist".to_string(),
        "elimination" => {
            if row.reason.starts_with("elim_validated") {
                "Eliminated".to_string()
            } else {
                "Eliminated (unsupported)".to_string()
            }
        }
        _ => row.reason.clone(),
    }
}

/// Map raw grouped events and finalized round-3 rows to BornCut detector output.
/// Frame indices are converted at `fps` (60) and every timestamp is clamped to
/// `duration`.
pub fn map_output(events: &[ApexEvent], rows: &[ShotRow], duration: f64, fps: u32) -> DetectOutput {
    let fps = f64::from(fps.max(1));
    let clamp_time = |value: f64| {
        if value.is_finite() {
            value.clamp(0.0, duration)
        } else {
            0.0
        }
    };
    let mut output = DetectOutput::default();
    for event in events {
        let (kind, score) = match event.kind {
            ApexEventKind::KnockedDown => (EventKind::KnockedDown, event.peak_kd),
            ApexEventKind::AssistKnockedDown => (EventKind::Assist, event.assist_score),
            ApexEventKind::Eliminated => (EventKind::Eliminated, event.peak_elim),
        };
        let start = clamp_time(event.onset);
        let end = clamp_time(event.end).max(start);
        output.events.push(NewEvent {
            kind,
            start,
            end,
            label: kind.label().to_string(),
            score,
        });
    }
    for row in rows {
        let kind = row_kind(row);
        let start = clamp_time(row.in_frame as f64 / fps);
        let end = clamp_time(row.out_frame as f64 / fps).max(start);
        output.shots.push(NewShot {
            start,
            end,
            kind,
            reason: row_reason(row),
            score: row.score as f32,
            enabled: row.enabled,
        });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apex::config::Profile;
    use crate::apex::detect::{Event, EventKind as RawKind, FrameScore};

    fn raw(kind: RawKind, onset: f64, end: f64, x: usize) -> Event {
        Event {
            kind,
            onset,
            end,
            peak_kd: if kind == RawKind::Eliminated {
                0.2
            } else {
                0.9
            },
            peak_elim: if kind == RawKind::Eliminated {
                0.9
            } else {
                0.2
            },
            assist_score: if kind == RawKind::AssistKnockedDown {
                0.9
            } else {
                0.0
            },
            x,
            y: 383,
        }
    }

    fn kd(onset: f64, x: usize) -> Event {
        raw(RawKind::KnockedDown, onset, onset + 0.75, x)
    }

    fn assist(onset: f64, x: usize) -> Event {
        raw(RawKind::AssistKnockedDown, onset, onset + 0.75, x)
    }

    fn elim(onset: f64, x: usize) -> Event {
        raw(RawKind::Eliminated, onset, onset + 0.25, x)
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

    fn approx(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    fn style_row(
        category: &str,
        event_type: &str,
        knock_count: usize,
        reason: &str,
        enabled: bool,
    ) -> ShotRow {
        ShotRow {
            cut_id: 1,
            enabled,
            source: "x.DVR.mp4".into(),
            in_frame: 0,
            out_frame: 60,
            category: category.into(),
            event_type: event_type.into(),
            event_onset_sec: 0.0,
            event_end_sec: 1.0,
            knock_count,
            reason: reason.into(),
            score: 1.0,
            cut_duration_sec: 1.0,
            notes: String::new(),
            source_max_frame: 7200,
        }
    }

    #[test]
    fn rows_and_events_map_to_borncut_shapes() {
        let p = Profile::embedded().unwrap();
        let events = vec![
            kd(10.0, 350),
            elim(12.0, 410),
            kd(30.0, 100),
            kd(33.0, 150),
            assist(45.0, 250),
            elim(55.0, 411),
        ];
        let mut samples = samples_for(60.0, &p);
        // Two ammo events validate the standalone elimination at 55.0 s.
        samples[(53.5 * p.sample_fps).round() as usize].ammo_delta = 50;
        samples[(53.75 * p.sample_fps).round() as usize].ammo_delta = 50;
        // Sparse gunfire bridges the 30.0 s and 33.0 s knocks under the
        // continuity rule (no quiet stretch >= continuity_quiet_sec between them).
        let mut gunfire = vec![0u16; samples.len()];
        gunfire[(31.0 * p.sample_fps).round() as usize] = 1;
        gunfire[(32.0 * p.sample_fps).round() as usize] = 1;
        let mut input = build_rows("Apex.mp4", &events, &samples, &gunfire, 60.0, &p);
        assert_eq!(input.rows.len(), 4);
        let multi = input.rows.iter().find(|row| row.knock_count == 2).unwrap();
        assert_eq!((multi.in_frame, multi.out_frame), (1707, 2022));
        assert!(multi.reason.contains("post=0.70"));
        finalize_rows(&mut input.rows);
        let output = map_output(&events, &input.rows, 60.0, p.fps);
        assert!(
            output
                .shots
                .iter()
                .all(|shot| shot.end - shot.start >= 0.8 - 1e-9)
        );

        assert_eq!(output.shots.len(), 4);
        let shot = &output.shots[0];
        assert_eq!(shot.kind, ShotKind::KnockedDown);
        assert_eq!(shot.reason, "Knocked down + elimination");
        assert!(shot.enabled);
        approx(shot.score as f64, 1.25);
        approx(shot.start, 507.0 / 60.0);
        approx(shot.end, 603.0 / 60.0);

        let shot = &output.shots[1];
        assert_eq!(shot.kind, ShotKind::Fight);
        assert_eq!(shot.reason, "Fight (2 knocks)");
        assert!(shot.enabled);
        approx(shot.score as f64, 1.6);
        approx(shot.start, 1707.0 / 60.0);
        approx(shot.end, 2022.0 / 60.0);

        let shot = &output.shots[2];
        assert_eq!(shot.kind, ShotKind::Assist);
        assert_eq!(shot.reason, "Assist");
        assert!(!shot.enabled);
        approx(shot.score as f64, 0.0);
        approx(shot.start, 2607.0 / 60.0);
        approx(shot.end, 2703.0 / 60.0);

        let shot = &output.shots[3];
        assert_eq!(shot.kind, ShotKind::Eliminated);
        assert_eq!(shot.reason, "Eliminated");
        assert!(shot.enabled);
        approx(shot.score as f64, 0.85);
        approx(shot.start, 3207.0 / 60.0);
        approx(shot.end, 3303.0 / 60.0);

        assert_eq!(output.events.len(), 6);
        let kinds: Vec<EventKind> = output.events.iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::KnockedDown,
                EventKind::Eliminated,
                EventKind::KnockedDown,
                EventKind::KnockedDown,
                EventKind::Assist,
                EventKind::Eliminated,
            ]
        );
        for (event, expected_label) in output.events.iter().zip([
            "Knocked down",
            "Eliminated",
            "Knocked down",
            "Knocked down",
            "Assist",
            "Eliminated",
        ]) {
            assert_eq!(event.label, expected_label);
            approx(event.score as f64, 0.9);
        }
        approx(output.events[0].start, 10.0);
        approx(output.events[0].end, 10.75);
        approx(output.events[5].start, 55.0);
        approx(output.events[5].end, 55.25);
    }

    #[test]
    fn raw_detection_rederives_shots_when_only_rules_change() {
        let default_profile = Profile::embedded().unwrap();
        let mut raw = RawDetection {
            version: RAW_VERSION.to_string(),
            duration: 20.0,
            events: vec![kd(10.0, 350), kd(12.5, 360)],
            // Empty frame scores: all activity comes from the gunfire bins, which
            // keep the combat-quiet run at 0 so continuity merges the two knocks.
            samples: samples_for(20.0, &default_profile),
            gunfire: vec![1u16; 81],
        };
        let output = build_detection_with(&raw, &default_profile).unwrap();
        assert!(output.raw.is_none());
        assert_eq!(output.events.len(), 2);
        assert_eq!(output.shots.len(), 1);
        let shot = &output.shots[0];
        assert_eq!(shot.kind, ShotKind::Fight);
        assert_eq!(shot.reason, "Fight (2 knocks)");
        assert!(shot.enabled);
        approx(shot.start, 507.0 / 60.0);
        approx(shot.end, 792.0 / 60.0);

        // A rule-only change (longer multi-knock tail) re-derives the same raw scan.
        let mut longer_post = default_profile.clone();
        longer_post.post_multi_sec = 1.5;
        let wider = build_detection_with(&raw, &longer_post).unwrap();
        assert!(wider.raw.is_none());
        assert_eq!(wider.shots.len(), 1);
        approx(wider.shots[0].start, 507.0 / 60.0);
        approx(wider.shots[0].end, 840.0 / 60.0);

        raw.version = "raw0".to_string();
        let error = build_detection_with(&raw, &default_profile).unwrap_err();
        assert!(
            error.message.contains("older detector version"),
            "{error:?}"
        );
    }

    #[test]
    fn row_kind_and_reason_cover_every_category() {
        let multi_elim = style_row(
            "own_fight",
            "knocked_down_multi+eliminated",
            3,
            "merged_knocks=3; elim_confirmed",
            true,
        );
        assert_eq!(row_kind(&multi_elim), ShotKind::Fight);
        assert_eq!(row_reason(&multi_elim), "Fight (3 knocks) + elimination");

        let single = style_row("own_fight", "knocked_down", 1, "isolated_knock", true);
        assert_eq!(row_kind(&single), ShotKind::KnockedDown);
        assert_eq!(row_reason(&single), "Knocked down");

        let assist_row = style_row(
            "assist_knock",
            "assist_knocked_down",
            1,
            "assist_knock; disabled_by_default",
            false,
        );
        assert_eq!(row_kind(&assist_row), ShotKind::Assist);
        assert_eq!(row_reason(&assist_row), "Assist");

        let validated = style_row(
            "elimination",
            "eliminated",
            0,
            "elim_validated; support=ammo:2,gunfire:0,damage:0; overlap_dedup",
            false,
        );
        assert_eq!(row_kind(&validated), ShotKind::Eliminated);
        assert_eq!(row_reason(&validated), "Eliminated");

        let unsupported = style_row(
            "elimination",
            "eliminated",
            0,
            "elim_unsupported; support=ammo:0,gunfire:0,damage:0; disabled_by_default",
            false,
        );
        assert_eq!(row_kind(&unsupported), ShotKind::Eliminated);
        assert_eq!(row_reason(&unsupported), "Eliminated (unsupported)");

        let unknown = style_row("other", "other", 0, "custom reason", true);
        assert_eq!(row_kind(&unknown), ShotKind::Fight);
        assert_eq!(row_reason(&unknown), "custom reason");
    }

    #[test]
    fn mapping_clamps_times_to_source_duration() {
        let events = vec![raw(RawKind::KnockedDown, 9.0, 12.0, 350)];
        let row = style_row("own_fight", "knocked_down", 1, "isolated_knock", true);
        // style_row uses frames 0..60; make a row spanning 8..12 s plus one starting past the end.
        let mut in_range = row.clone();
        in_range.in_frame = 480;
        in_range.out_frame = 720;
        let mut past_end = row;
        past_end.in_frame = 700;
        past_end.out_frame = 720;

        let output = map_output(&events, &[in_range, past_end], 10.0, 60);
        approx(output.events[0].start, 9.0);
        approx(output.events[0].end, 10.0);
        approx(output.shots[0].start, 8.0);
        approx(output.shots[0].end, 10.0);
        // Rows fully past the clamped duration collapse to an empty range, which
        // `analyze_files` drops because it is shorter than MIN_SHOT_SECONDS.
        approx(output.shots[1].start, 10.0);
        approx(output.shots[1].end, 10.0);
    }

    #[test]
    fn missing_ffmpeg_is_a_readable_error() {
        let file = MediaFile {
            id: "f1".into(),
            path: std::path::PathBuf::from(r"C:\does\not\exist\a.mp4"),
            name: "a.mp4".into(),
            duration: 30.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: crate::model::GameId::Apex,
            game_source: crate::model::GameSource::Filename,
            analyzed_by: None,
        };
        let error = detect(
            Path::new("borncut-no-such-ffmpeg-binary-xyz"),
            &file,
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error.message, "Could not start FFmpeg for video scan");
        assert!(!error.details.is_empty());
    }
}
