//! Per-game shot detection boundary. Each game implements `GameProfile`; games that are
//! recognised but have no detector yet say so instead of inventing results.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::CancelFlag;
use crate::model::{EventKind, GameId, MediaFile, ShotKind};

/// A raw event reported by a detector (start/end are seconds in the source file).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NewEvent {
    pub kind: EventKind,
    pub start: f64,
    pub end: f64,
    pub label: String,
    pub score: f32,
}

/// A proposed shot, in seconds. `detected_in`/`detected_out` are set from this when stored.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NewShot {
    pub start: f64,
    pub end: f64,
    pub kind: ShotKind,
    pub reason: String,
    pub score: f32,
    pub enabled: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct DetectOutput {
    pub events: Vec<NewEvent>,
    pub shots: Vec<NewShot>,
    /// Raw detector payload carried only for the detection cache; never stored in projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Box<crate::apex::RawDetection>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DetectError {
    pub message: String,
    pub details: String,
}

impl DetectError {
    pub fn new(message: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: details.into(),
        }
    }

    pub fn cancelled() -> Self {
        Self::new("Cancelled", "")
    }
}

/// Shot detector for one game. `detect` blocks and must be called from a worker thread.
pub trait GameProfile: Send + Sync {
    /// Stable id used in project files (`apex`, `valorant`, `test`).
    fn id(&self) -> &'static str;
    fn game(&self) -> GameId;
    /// Bump when detection output changes so old projects are not silently mixed with new runs.
    fn version(&self) -> &'static str;

    /// Cache identity of the raw scan. Defaults to [`Self::version`]; detectors that cache a
    /// raw payload independently of their selection rules override this so rule-only bumps
    /// still reuse the cached scan.
    fn raw_version(&self) -> &'static str {
        self.version()
    }

    /// Re-derives the applyable output from a cached detection under the current rules.
    /// `None` treats the cached entry as a miss (e.g. a raw-less or stale raw payload).
    fn derive_cached(&self, cached: DetectOutput) -> Option<DetectOutput> {
        Some(cached)
    }

    /// `false` for games that are recognised but have no detector yet.
    fn has_detector(&self) -> bool {
        true
    }

    /// `true` when this profile has a hardware-decode path (NVDEC) worth probing for parallel
    /// analysis. Profiles without one always scan in software.
    fn supports_hw_decode(&self) -> bool {
        false
    }

    /// Analyzes one source file. `progress` receives 0..=1. Checks `cancel` regularly.
    fn detect(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
    ) -> Result<DetectOutput, DetectError>;

    /// Like [`Self::detect`], with an explicit video decode backend. Profiles without a
    /// hardware-decode path ignore `decode` and run their regular detector.
    fn detect_with_decode(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
        decode: crate::apex::ScanDecode,
    ) -> Result<DetectOutput, DetectError> {
        let _ = decode;
        self.detect(ffmpeg, file, cancel, progress)
    }
}

/// Valorant detector: the player's own kills from the kill feed. See [`crate::valorant`].
pub struct ValorantProfile;

impl GameProfile for ValorantProfile {
    fn id(&self) -> &'static str {
        "valorant"
    }

    fn game(&self) -> GameId {
        GameId::Valorant
    }

    fn version(&self) -> &'static str {
        crate::valorant::PROFILE_VERSION
    }

    fn supports_hw_decode(&self) -> bool {
        true
    }

    fn detect(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
    ) -> Result<DetectOutput, DetectError> {
        self.detect_with_decode(
            ffmpeg,
            file,
            cancel,
            progress,
            crate::apex::ScanDecode::Software,
        )
    }

    fn detect_with_decode(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
        decode: crate::apex::ScanDecode,
    ) -> Result<DetectOutput, DetectError> {
        crate::valorant::detect(ffmpeg, file, cancel, progress, decode)
    }
}

static VALORANT_PROFILE: ValorantProfile = ValorantProfile;

/// Apex Legends round-3 detector: banner template matching on 4 fps half-res frames,
/// HUD ammo/damage mask deltas, gunfire audio and the continuity-aware round-3
/// fight/assist/elimination row builder. Version `round3` (stored as `apex@round3`
/// on analyzed files); cached raw scans are versioned separately by `RAW_VERSION`.
pub struct ApexProfile;

impl GameProfile for ApexProfile {
    fn id(&self) -> &'static str {
        "apex"
    }

    fn game(&self) -> GameId {
        GameId::Apex
    }

    fn version(&self) -> &'static str {
        crate::apex::PROFILE_VERSION
    }

    fn raw_version(&self) -> &'static str {
        crate::apex::RAW_VERSION
    }

    fn derive_cached(&self, cached: DetectOutput) -> Option<DetectOutput> {
        let raw = cached.raw?;
        crate::apex::build_detection(&raw).ok()
    }

    fn has_detector(&self) -> bool {
        true
    }

    fn supports_hw_decode(&self) -> bool {
        true
    }

    fn detect(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
    ) -> Result<DetectOutput, DetectError> {
        crate::apex::detect(ffmpeg, file, cancel, progress)
    }

    fn detect_with_decode(
        &self,
        ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
        decode: crate::apex::ScanDecode,
    ) -> Result<DetectOutput, DetectError> {
        crate::apex::detect_with_decode(ffmpeg, file, cancel, progress, decode)
    }
}

static APEX_PROFILE: ApexProfile = ApexProfile;

/// The registered detector for `game`, or `None` when the game has none.
pub fn detector_for(game: GameId) -> Option<&'static dyn GameProfile> {
    let profile: &'static dyn GameProfile = match game {
        GameId::Apex => &APEX_PROFILE,
        GameId::Valorant => &VALORANT_PROFILE,
        GameId::Unknown => return None,
    };
    profile.has_detector().then_some(profile)
}

/// Deterministic stand-in detector used by tests (and only by tests) to exercise the
/// `GameProfile` pipeline without real footage.
pub struct TestProfile {
    pub delay_ms: u64,
}

impl Default for TestProfile {
    fn default() -> Self {
        Self { delay_ms: 2 }
    }
}

impl TestProfile {
    pub fn new() -> Self {
        Self::default()
    }
}

impl GameProfile for TestProfile {
    fn id(&self) -> &'static str {
        "test"
    }

    fn game(&self) -> GameId {
        GameId::Apex
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn detect(
        &self,
        _ffmpeg: &Path,
        file: &MediaFile,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(f64),
    ) -> Result<DetectOutput, DetectError> {
        let duration = file.duration;
        if !(duration.is_finite() && duration > 0.0) {
            return Err(DetectError::new("File has no duration", ""));
        }
        for step in 0..=8 {
            if cancel.is_cancelled() {
                return Err(DetectError::cancelled());
            }
            progress(f64::from(step) / 8.0);
            if self.delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.delay_ms));
            }
        }
        let mut output = DetectOutput::default();
        if duration < 6.0 {
            let end = (duration - 0.05).max(0.1);
            output.events.push(NewEvent {
                kind: EventKind::Test,
                start: 0.0,
                end,
                label: "Test fight".into(),
                score: 0.9,
            });
            output.shots.push(NewShot {
                start: 0.0,
                end,
                kind: ShotKind::Test,
                reason: "Test fight".into(),
                score: 0.9,
                enabled: true,
            });
            return Ok(output);
        }
        // A fight, a knock and an assist suggestion (off by default).
        let fight = (duration * 0.25, (duration * 0.45).min(duration));
        let knock = (duration * 0.58, (duration * 0.70).min(duration));
        let assist = (duration * 0.80, (duration * 0.88).min(duration));
        output.events.push(NewEvent {
            kind: EventKind::Fight,
            start: fight.0,
            end: fight.1,
            label: "Test fight".into(),
            score: 0.92,
        });
        output.events.push(NewEvent {
            kind: EventKind::KnockedDown,
            start: knock.0,
            end: knock.1,
            label: "Test knock".into(),
            score: 0.88,
        });
        output.events.push(NewEvent {
            kind: EventKind::Assist,
            start: assist.0,
            end: assist.1,
            label: "Test assist".into(),
            score: 0.71,
        });
        output.shots.push(NewShot {
            start: fight.0,
            end: fight.1,
            kind: ShotKind::Fight,
            reason: "Test fight".into(),
            score: 0.92,
            enabled: true,
        });
        output.shots.push(NewShot {
            start: knock.0,
            end: knock.1,
            kind: ShotKind::KnockedDown,
            reason: "Test knock".into(),
            score: 0.88,
            enabled: true,
        });
        output.shots.push(NewShot {
            start: assist.0,
            end: assist.1,
            kind: ShotKind::Assist,
            reason: "Test assist".into(),
            score: 0.71,
            enabled: false,
        });
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GameSource;
    use std::path::PathBuf;

    fn sample(duration: f64) -> MediaFile {
        MediaFile {
            id: "f1".into(),
            path: PathBuf::from(r"C:\clips\a.mp4"),
            name: "a.mp4".into(),
            duration,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: GameId::Apex,
            game_source: GameSource::Filename,
            analyzed_by: None,
        }
    }

    #[test]
    fn both_detectors_are_registered_and_support_hardware_decode() {
        assert!(!TestProfile { delay_ms: 0 }.supports_hw_decode());
        for (game, tag) in [
            (GameId::Apex, "apex@round3"),
            (GameId::Valorant, "valorant@feed1"),
        ] {
            let registered = detector_for(game).expect("detector");
            assert!(registered.supports_hw_decode());
            assert_eq!(crate::analyze::analyzed_tag(registered), tag);
        }
        assert!(detector_for(GameId::Unknown).is_none());
    }

    #[test]
    fn apex_profile_is_registered_with_round3_detector() {
        let profile = ApexProfile;
        assert_eq!(profile.id(), "apex");
        assert_eq!(profile.game(), GameId::Apex);
        assert_eq!(profile.version(), "round3");
        assert_eq!(profile.raw_version(), "raw1");
        assert!(profile.has_detector());
        let registered = detector_for(GameId::Apex).expect("Apex has a detector");
        assert_eq!(registered.id(), "apex");
        assert_eq!(registered.game(), GameId::Apex);
        assert_eq!(registered.version(), "round3");
        assert_eq!(registered.raw_version(), "raw1");
        assert!(registered.has_detector());
        assert_eq!(crate::analyze::analyzed_tag(registered), "apex@round3");
        // A cached output without a raw payload cannot be re-derived for Apex.
        assert!(profile.derive_cached(DetectOutput::default()).is_none());

        // Invalid durations are rejected before any FFmpeg process is started.
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let error = profile
                .detect(
                    Path::new("ffmpeg"),
                    &sample(bad),
                    &CancelFlag::new(),
                    &mut |_| {},
                )
                .unwrap_err();
            assert!(error.message.contains("duration"), "{bad}: {error:?}");
        }
        // An already-cancelled run returns immediately without touching FFmpeg.
        let cancel = CancelFlag::new();
        cancel.cancel();
        let error = profile
            .detect(Path::new("ffmpeg"), &sample(30.0), &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(error.message, "Cancelled");
    }

    #[test]
    fn test_profile_returns_fight_knock_and_disabled_assist() {
        let profile = TestProfile { delay_ms: 0 };
        let mut steps = Vec::new();
        let output = profile
            .detect(
                Path::new("ffmpeg"),
                &sample(40.0),
                &CancelFlag::new(),
                &mut |p| steps.push(p),
            )
            .unwrap();
        assert_eq!(output.shots.len(), 3);
        assert_eq!(output.shots[0].kind, ShotKind::Fight);
        assert_eq!(output.shots[1].kind, ShotKind::KnockedDown);
        assert_eq!(output.shots[2].kind, ShotKind::Assist);
        assert!(!output.shots[2].enabled);
        assert!(output.shots[0].enabled);
        assert_eq!(steps.first(), Some(&0.0));
        assert_eq!(steps.last(), Some(&1.0));
        let short = profile
            .detect(
                Path::new("ffmpeg"),
                &sample(3.0),
                &CancelFlag::new(),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(short.shots.len(), 1);
        assert!(short.shots[0].end <= 3.0);
    }

    #[test]
    fn test_profile_stops_when_cancelled() {
        let cancel = CancelFlag::new();
        cancel.cancel();
        let profile = TestProfile { delay_ms: 0 };
        let error = profile
            .detect(Path::new("ffmpeg"), &sample(40.0), &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(error.message, "Cancelled");
        let zero = profile
            .detect(
                Path::new("ffmpeg"),
                &sample(0.0),
                &CancelFlag::new(),
                &mut |_| {},
            )
            .unwrap_err();
        assert!(zero.message.contains("duration"));
    }
}
