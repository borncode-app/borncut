//! Project data model shared by the GUI and CLI.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Current project file schema. Bump when a change cannot be read as schema 1.
pub const PROJECT_SCHEMA: u32 = 1;
/// Shortest shot the editor allows, in seconds.
pub const MIN_SHOT_SECONDS: f64 = 0.10;
/// Length of a manual shot when it is added, clamped to the source duration.
pub const DEFAULT_MANUAL_SHOT_SECONDS: f64 = 3.0;

/// Games BornCut knows. `Unknown` is any other file.
#[derive(
    Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub enum GameId {
    Apex,
    Valorant,
    #[default]
    Unknown,
}

impl GameId {
    pub const ALL: [GameId; 3] = [GameId::Apex, GameId::Valorant, GameId::Unknown];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Apex => "Apex Legends",
            Self::Valorant => "Valorant",
            Self::Unknown => "Unknown",
        }
    }

    /// File-system friendly name for montage output files.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Apex => "apex-legends",
            Self::Valorant => "valorant",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_slug(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|game| game.slug().eq_ignore_ascii_case(text.trim()))
    }
}

/// Where a file's game came from.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GameSource {
    /// ShadowPlay file name (`Apex Legends ...`, `Valorant ...`).
    Filename,
    /// HUD colour check on a few frames.
    Hud,
    /// Set by the user in the Clips list.
    Manual,
    #[default]
    None,
}

impl GameSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Filename => "filename",
            Self::Hud => "HUD check",
            Self::Manual => "manual",
            Self::None => "none",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MediaFile {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub fps: f64,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub game: GameId,
    #[serde(default)]
    pub game_source: GameSource,
    /// `Some("profile@version")` after the detector ran (even when it found nothing).
    #[serde(default)]
    pub analyzed_by: Option<String>,
}

impl MediaFile {
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    KnockedDown,
    Eliminated,
    Fight,
    Assist,
    Manual,
    Test,
}

impl EventKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::KnockedDown => "Knocked down",
            Self::Eliminated => "Eliminated",
            Self::Fight => "Fight",
            Self::Assist => "Assist",
            Self::Manual => "Manual",
            Self::Test => "Test",
        }
    }
}

/// A raw detector event (kept with the project so the shots can be explained).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MediaEvent {
    pub id: String,
    pub source: String,
    pub kind: EventKind,
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub score: f32,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ShotKind {
    KnockedDown,
    Eliminated,
    Fight,
    Assist,
    Manual,
    Test,
}

impl ShotKind {
    /// The detectors assign these kinds to single and merged own engagements.
    pub fn has_own_knock(self) -> bool {
        matches!(self, Self::KnockedDown | Self::Fight)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::KnockedDown => "Knocked down",
            Self::Eliminated => "Eliminated",
            Self::Fight => "Fight",
            Self::Assist => "Assist",
            Self::Manual => "Manual",
            Self::Test => "Test",
        }
    }

    pub fn label_for(self, game: GameId) -> &'static str {
        match (self, game) {
            (Self::KnockedDown, GameId::Valorant) => "Kill",
            _ => self.label(),
        }
    }

    /// Assists are suggestions only; they start switched off.
    pub fn default_enabled(self) -> bool {
        !matches!(self, Self::Assist)
    }
}

/// A non-destructive in/out range over its full source file.
///
/// `detected_in`/`detected_out` remember what the detector proposed so `Reset` can give back
/// footage the user trimmed away, and so trimming can extend past the proposal up to the source's
/// own start/end.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Shot {
    pub id: String,
    /// `MediaFile::id`
    pub source: String,
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub detected_in: f64,
    #[serde(default)]
    pub detected_out: f64,
    pub kind: ShotKind,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub score: f32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// The detector's proposed `enabled` state when the shot was created. `None` for manual
    /// shots and for projects written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_enabled: Option<bool>,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub profile: Option<String>,
    /// Event times and detector edges, kept so the padding can change without a new analysis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<crate::padding::ShotTiming>,
    /// The user's mark: "Pick best" always keeps the shot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starred: bool,
    /// Unticked by "Pick best", not by the user: the next run may pick it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pick_unticked: bool,
    /// The pre-sync range and the range produced by Sync to beat, in 60 fps frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_sync_range: Option<BarSyncRange>,
    #[serde(default, skip_serializing_if = "ShotAudio::is_default")]
    pub audio: ShotAudio,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarSyncRange {
    pub original: (i64, i64),
    pub synced: (i64, i64),
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotAudio {
    pub level: u8,
    pub muted: bool,
}

impl Default for ShotAudio {
    fn default() -> Self {
        Self {
            level: 100,
            muted: false,
        }
    }
}

impl ShotAudio {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn gain(self, row_level: u8) -> f64 {
        if self.muted {
            0.0
        } else {
            f64::from(self.level.min(200)) * f64::from(row_level.min(200)) / 10_000.0
        }
    }
}

/// Fade at a gain boundary over five milliseconds of 48 kHz audio.
pub const SHOT_GAIN_RAMP: i64 = 240;

impl Shot {
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }

    pub fn detected_duration(&self) -> f64 {
        (self.detected_out - self.detected_in).max(0.0)
    }

    pub fn is_detected_range(&self) -> bool {
        (self.start - self.detected_in).abs() < 1e-4 && (self.end - self.detected_out).abs() < 1e-4
    }

    /// Restores the detected range, clamped to the source.
    pub fn reset_range(&mut self, source_duration: f64) {
        let (start, end) = clamp_range(self.detected_in, self.detected_out, source_duration);
        self.start = start;
        self.end = end;
    }

    /// Sets the shot range inside `0..source_duration`, keeping at least `MIN_SHOT_SECONDS`.
    pub fn set_range(&mut self, start: f64, end: f64, source_duration: f64) {
        let (start, end) = clamp_range(start, end, source_duration);
        self.start = start;
        self.end = end;
    }
}

/// Clamps a range into `0..duration`, keeping a minimum span when the source allows it.
pub fn clamp_range(start: f64, end: f64, source_duration: f64) -> (f64, f64) {
    let duration = source_duration.max(0.0);
    let min_span = MIN_SHOT_SECONDS.min(duration);
    let start = if start.is_finite() {
        start.clamp(0.0, (duration - min_span).max(0.0))
    } else if start.is_sign_negative() {
        0.0
    } else {
        (duration - min_span).max(0.0)
    };
    let end = if end.is_finite() {
        end.clamp((start + min_span).min(duration), duration)
    } else if end.is_sign_negative() {
        (start + min_span).min(duration)
    } else {
        duration
    };
    (start, end)
}

/// Per-game switch. A switched-off group takes no part in analysis or export.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameGroups {
    #[serde(default = "default_true")]
    pub apex: bool,
    #[serde(default = "default_true")]
    pub valorant: bool,
    #[serde(default = "default_true")]
    pub unknown: bool,
}

impl Default for GameGroups {
    fn default() -> Self {
        Self {
            apex: true,
            valorant: true,
            unknown: true,
        }
    }
}

impl GameGroups {
    pub fn is_enabled(&self, game: GameId) -> bool {
        match game {
            GameId::Apex => self.apex,
            GameId::Valorant => self.valorant,
            GameId::Unknown => self.unknown,
        }
    }

    pub fn set(&mut self, game: GameId, enabled: bool) {
        match game {
            GameId::Apex => self.apex = enabled,
            GameId::Valorant => self.valorant = enabled,
            GameId::Unknown => self.unknown = enabled,
        }
    }
}

/// A song used by the montage. `path` is always a local file (fetched MP3 or a chosen file).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MusicRef {
    pub path: PathBuf,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub duration: f64,
    /// Seconds into the song where the montage starts (0 = from the beginning).
    #[serde(default)]
    pub offset: f64,
    /// Song second where the kept part ends; `None` keeps everything to the end of the song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    /// Manual song beat markers in song source seconds.
    #[serde(default)]
    pub beat_markers: Vec<f64>,
    /// YouTube URL the local MP3 came from, when it was fetched.
    #[serde(default)]
    pub source_url: Option<String>,
}

impl MusicRef {
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// Song offset in seconds clamped to `0..=max(0, duration)`; non-finite values become 0.
    pub fn effective_offset(&self) -> f64 {
        if !self.offset.is_finite() {
            return 0.0;
        }
        let max = if self.duration.is_finite() {
            self.duration.max(0.0)
        } else {
            0.0
        };
        self.offset.clamp(0.0, max)
    }

    /// Where the kept part ends in a song of `length` seconds, never before its start.
    pub fn effective_end(&self, length: f64) -> f64 {
        let length = if length.is_finite() {
            length.max(0.0)
        } else {
            0.0
        };
        let start = if self.offset.is_finite() {
            self.offset.clamp(0.0, length)
        } else {
            0.0
        };
        match self.end.filter(|end| end.is_finite()) {
            Some(end) => end.clamp(start, length),
            None => length,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MontageMode {
    /// All enabled shots in list order (default grouped by game, reorder freely).
    #[default]
    All,
    /// Only the shots of one game.
    OneGame,
    /// One montage per game that has enabled shots.
    PerGame,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimelineApp {
    #[default]
    Premiere,
    Vegas,
}

impl TimelineApp {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Premiere => "Premiere Pro",
            Self::Vegas => "VEGAS Pro",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Premiere => "premiere",
            Self::Vegas => "vegas",
        }
    }

    pub fn from_slug(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "premiere" | "premiere-pro" | "premierepro" => Some(Self::Premiere),
            "vegas" | "vegas-pro" | "vegaspro" => Some(Self::Vegas),
            _ => None,
        }
    }
}

/// /// A video platform that has its own checkbox and quality choice on Export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    YouTube,
    TikTok,
    Instagram,
    Facebook,
}

impl Platform {
    pub const ALL: [Platform; 4] = [
        Platform::YouTube,
        Platform::TikTok,
        Platform::Instagram,
        Platform::Facebook,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::TikTok => "TikTok",
            Self::Instagram => "Instagram",
            Self::Facebook => "Facebook",
        }
    }

    /// Resolution text shown beside the platform name.
    pub fn resolution_label(self) -> &'static str {
        match self {
            Self::YouTube => "1920x1080",
            Self::TikTok | Self::Instagram | Self::Facebook => "1080x1920",
        }
    }

    /// Video bitrate for a quality level: YouTube 12 / 24 / 50, vertical platforms 12 / 18 / 25.
    pub fn level_mbps(self, level: QualityLevel) -> f64 {
        match (self, level) {
            (Self::YouTube, QualityLevel::Standard) => 12.0,
            (Self::YouTube, QualityLevel::High) => 24.0,
            (Self::YouTube, QualityLevel::Highest) => 50.0,
            (_, QualityLevel::Standard) => 12.0,
            (_, QualityLevel::High) => 18.0,
            (_, QualityLevel::Highest) => 25.0,
        }
    }

    /// The level closest to a saved 1.1 bitrate; a tie goes to the higher level.
    pub fn nearest_level(self, bitrate_mbps: f64) -> QualityLevel {
        let bitrate = if bitrate_mbps.is_finite() {
            bitrate_mbps
        } else {
            12.0
        };
        let mut best = QualityLevel::Standard;
        let mut best_distance = f64::INFINITY;
        for level in QualityLevel::ALL {
            let distance = (self.level_mbps(level) - bitrate).abs();
            // Levels ascend, so `<=` lets the higher level win an exact tie.
            if distance <= best_distance + 1e-9 {
                best = level;
                best_distance = distance;
            }
        }
        best
    }

    /// Hard ceiling for a video bitrate on this platform (Instagram 25 Mbps).
    pub fn max_mbps(self) -> f64 {
        match self {
            Self::Instagram => 25.0,
            _ => 50.0,
        }
    }
}

/// A platform's quality choice, stored by name. Levels map to fixed bitrates per platform.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QualityLevel {
    #[default]
    Standard,
    High,
    Highest,
}

impl QualityLevel {
    pub const ALL: [QualityLevel; 3] = [
        QualityLevel::Standard,
        QualityLevel::High,
        QualityLevel::Highest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::High => "High",
            Self::Highest => "Highest",
        }
    }

    pub fn from_slug(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "standard" => Some(Self::Standard),
            "high" => Some(Self::High),
            "highest" => Some(Self::Highest),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Standard => 0,
            Self::High => 1,
            Self::Highest => 2,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::High,
            2 => Self::Highest,
            _ => Self::Standard,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ExportSettings {
    #[serde(default)]
    pub montage_mode: MontageMode,
    #[serde(default)]
    pub single_game: GameId,
    /// Legacy 1.1 single bitrate. YouTube's quality writes it back so 1.1.0 can still open the file.
    #[serde(default = "default_bitrate")]
    pub bitrate_mbps: f64,
    #[serde(default = "default_true")]
    pub youtube: bool,
    #[serde(default = "default_true")]
    pub vertical: bool,
    #[serde(default)]
    pub discord: bool,
    #[serde(default = "default_discord_mb")]
    pub discord_mb: f64,
    #[serde(default)]
    pub timeline: bool,
    #[serde(default)]
    pub timeline_app: TimelineApp,
    #[serde(default)]
    pub copy_media: bool,
    #[serde(default = "default_hundred")]
    pub game_level: u8,
    #[serde(default = "default_music_level")]
    pub music_level: u8,
    #[serde(default)]
    pub game_muted: bool,
    #[serde(default)]
    pub music_muted: bool,
    #[serde(default)]
    pub out_dir: Option<PathBuf>,
    /// Output base name; empty uses the project name.
    #[serde(default)]
    pub export_name: String,
    /// None in files written before the quality levels: TikTok follows the legacy `vertical` flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiktok: Option<bool>,
    #[serde(default)]
    pub instagram: bool,
    #[serde(default)]
    pub facebook: bool,
    /// None in 1.1 files: migrated from `bitrate_mbps` by `platform_quality`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_quality: Option<QualityLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiktok_quality: Option<QualityLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instagram_quality: Option<QualityLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facebook_quality: Option<QualityLevel>,
    /// CLI `--bitrate` numeric override for every video output (not saved). Instagram caps it at 25.
    #[serde(skip)]
    pub bitrate_override: Option<f64>,
}

fn default_bitrate() -> f64 {
    12.0
}
fn default_discord_mb() -> f64 {
    19.0
}
fn default_hundred() -> u8 {
    100
}
fn default_music_level() -> u8 {
    80
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            montage_mode: MontageMode::All,
            single_game: GameId::Apex,
            bitrate_mbps: 12.0,
            youtube: true,
            vertical: true,
            discord: false,
            discord_mb: 19.0,
            timeline: false,
            timeline_app: TimelineApp::Premiere,
            copy_media: false,
            game_level: 100,
            music_level: 80,
            game_muted: false,
            music_muted: false,
            out_dir: None,
            export_name: String::new(),
            tiktok: Some(true),
            instagram: false,
            facebook: false,
            youtube_quality: Some(QualityLevel::Standard),
            tiktok_quality: Some(QualityLevel::Standard),
            instagram_quality: Some(QualityLevel::Standard),
            facebook_quality: Some(QualityLevel::Standard),
            bitrate_override: None,
        }
    }
}

impl ExportSettings {
    pub fn platform_enabled(&self, platform: Platform) -> bool {
        match platform {
            Platform::YouTube => self.youtube,
            Platform::TikTok => self.tiktok.unwrap_or(self.vertical),
            Platform::Instagram => self.instagram,
            Platform::Facebook => self.facebook,
        }
    }

    /// Turns a platform on or off, keeping the legacy 1.1 fields in step.
    pub fn set_platform_enabled(&mut self, platform: Platform, on: bool) {
        match platform {
            Platform::YouTube => self.youtube = on,
            Platform::TikTok => {
                self.tiktok = Some(on);
                self.vertical = on;
            }
            Platform::Instagram => self.instagram = on,
            Platform::Facebook => self.facebook = on,
        }
    }

    /// The chosen level for a platform; 1.1 files migrate from the old bitrate (nearest, tie up).
    pub fn platform_quality(&self, platform: Platform) -> QualityLevel {
        match platform {
            Platform::YouTube => self
                .youtube_quality
                .unwrap_or_else(|| platform.nearest_level(self.bitrate_mbps)),
            Platform::TikTok => self.tiktok_quality.unwrap_or_else(|| {
                if self.vertical {
                    platform.nearest_level(self.bitrate_mbps)
                } else {
                    QualityLevel::Standard
                }
            }),
            Platform::Instagram => self.instagram_quality.unwrap_or(QualityLevel::Standard),
            Platform::Facebook => self.facebook_quality.unwrap_or(QualityLevel::Standard),
        }
    }

    pub fn set_platform_quality(&mut self, platform: Platform, level: QualityLevel) {
        match platform {
            Platform::YouTube => {
                self.youtube_quality = Some(level);
                self.bitrate_mbps = platform.level_mbps(level);
            }
            Platform::TikTok => self.tiktok_quality = Some(level),
            Platform::Instagram => self.instagram_quality = Some(level),
            Platform::Facebook => self.facebook_quality = Some(level),
        }
    }

    /// Video Mbps used for a platform output: its level's bitrate, or the CLI `--bitrate`
    /// override, capped at the platform maximum (Instagram 25).
    pub fn platform_mbps(&self, platform: Platform) -> f64 {
        let mbps = self
            .bitrate_override
            .filter(|value| value.is_finite())
            .unwrap_or_else(|| platform.level_mbps(self.platform_quality(platform)));
        if platform.max_mbps() < mbps {
            platform.max_mbps()
        } else {
            mbps
        }
    }

    /// Video Mbps chosen for YouTube (used for the legacy field).
    pub fn youtube_mbps(&self) -> f64 {
        self.platform_mbps(Platform::YouTube)
    }

    /// Game audio level used by renders and timeline previews: 0 when `game_muted`.
    pub fn effective_game_level(&self) -> u8 {
        if self.game_muted { 0 } else { self.game_level }
    }

    /// Music level used by renders and timeline previews: 0 when `music_muted`.
    pub fn effective_music_level(&self) -> u8 {
        if self.music_muted {
            0
        } else {
            self.music_level
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Project {
    pub schema: u32,
    #[serde(default)]
    pub name: String,
    /// Identity of this project across saves, Save As and reopening. Empty for files written
    /// before identities existed; `ensure_identity` gives one when the project is opened.
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub files: Vec<MediaFile>,
    #[serde(default)]
    pub events: Vec<MediaEvent>,
    #[serde(default)]
    pub shots: Vec<Shot>,
    #[serde(default)]
    pub group_enabled: GameGroups,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded_files: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub analyzed_sources: BTreeMap<String, (String, u64, u64)>,
    /// Where downloaded clips came from, by file path. Kept when a clip is removed, so undo has it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: crate::stream::SourceLinks,
    #[serde(default)]
    pub music: Option<MusicRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_grid: Option<std::sync::Arc<crate::beat_sync::SyncedBeatGrid>>,
    #[serde(default)]
    pub export: ExportSettings,
    #[serde(default)]
    pub next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            schema: PROJECT_SCHEMA,
            name: String::new(),
            project_id: String::new(),
            files: Vec::new(),
            events: Vec::new(),
            shots: Vec::new(),
            group_enabled: GameGroups::default(),
            excluded_files: BTreeSet::new(),
            analyzed_sources: BTreeMap::new(),
            links: BTreeMap::new(),
            music: None,
            beat_grid: None,
            export: ExportSettings::default(),
            next_id: 1,
        }
    }
}

/// File counts per group for the Clips list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GroupCounts {
    pub files: usize,
    pub shots: usize,
    pub missing: usize,
}

impl Project {
    pub(crate) fn unpack_disabled_group(&mut self, game: GameId) {
        if !self.group_enabled.is_enabled(game) {
            self.excluded_files.extend(
                self.files
                    .iter()
                    .filter(|file| file.game == game)
                    .map(|file| file.id.clone()),
            );
            self.group_enabled.set(game, true);
        }
    }

    pub fn clip_checked(&self, file: &MediaFile) -> bool {
        self.group_enabled.is_enabled(file.game) && !self.excluded_files.contains(&file.id)
    }

    pub fn set_clips_checked(&mut self, ids: &[String], checked: bool) {
        for game in GameId::ALL {
            if checked
                && self
                    .files
                    .iter()
                    .any(|file| file.game == game && ids.contains(&file.id))
            {
                self.unpack_disabled_group(game);
            }
        }
        for id in ids {
            if self.file(id).is_none() {
                continue;
            }
            if checked {
                self.excluded_files.remove(id);
            } else {
                self.excluded_files.insert(id.clone());
            }
        }
    }

    pub fn alloc_id(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1).max(1);
        format!("{prefix}{id}")
    }

    pub fn file(&self, id: &str) -> Option<&MediaFile> {
        self.files.iter().find(|file| file.id == id)
    }

    pub fn file_mut(&mut self, id: &str) -> Option<&mut MediaFile> {
        self.files.iter_mut().find(|file| file.id == id)
    }

    pub fn shot(&self, id: &str) -> Option<&Shot> {
        self.shots.iter().find(|shot| shot.id == id)
    }

    pub fn shot_mut(&mut self, id: &str) -> Option<&mut Shot> {
        self.shots.iter_mut().find(|shot| shot.id == id)
    }

    pub fn has_file_path(&self, path: &Path) -> bool {
        self.files.iter().any(|file| same_path(&file.path, path))
    }

    /// Adds a file unless the same path is already in the project.
    pub fn add_file(
        &mut self,
        path: &Path,
        info: &crate::MediaInfo,
        game: GameId,
        game_source: GameSource,
    ) -> (String, bool) {
        if let Some(existing) = self.files.iter().find(|file| same_path(&file.path, path)) {
            return (existing.id.clone(), false);
        }
        self.unpack_disabled_group(game);
        let id = self.alloc_id("f");
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.files.push(MediaFile {
            id: id.clone(),
            path: path.to_path_buf(),
            name,
            duration: info.duration,
            size: info.size,
            width: info.width,
            height: info.height,
            fps: info.fps,
            has_audio: info.has_audio,
            game,
            game_source,
            analyzed_by: None,
        });
        (id, true)
    }

    /// Removes a clip from the project together with its shots and events. The file on disk is
    /// never touched. Other shots keep their order, trims and enabled state. Returns true when
    /// the file was in the project.
    pub fn remove_file(&mut self, file_id: &str) -> bool {
        let before = self.files.len();
        self.files.retain(|file| file.id != file_id);
        if self.files.len() == before {
            return false;
        }
        self.shots.retain(|shot| shot.source != file_id);
        self.events.retain(|event| event.source != file_id);
        self.excluded_files.remove(file_id);
        self.analyzed_sources.remove(file_id);
        true
    }

    /// The user ticks or unticks the listed shots. Returns true when any shot changed.
    pub fn set_shots_enabled(&mut self, ids: &[String], enabled: bool) -> bool {
        let mut changed = false;
        for shot in &mut self.shots {
            if (shot.enabled != enabled || shot.pick_unticked) && ids.contains(&shot.id) {
                shot.enabled = enabled;
                shot.pick_unticked = false;
                changed = true;
            }
        }
        changed
    }

    /// Moves a file to another game group. Returns true when the game changed.
    pub fn set_file_game(&mut self, file_id: &str, game: GameId) -> bool {
        let Some(file) = self.file(file_id) else {
            return false;
        };
        if file.game == game {
            return false;
        }
        let checked = self.clip_checked(file);
        self.unpack_disabled_group(game);
        if !checked {
            self.excluded_files.insert(file_id.to_string());
        }
        if let Some(file) = self.file_mut(file_id) {
            file.game = game;
            file.game_source = GameSource::Manual;
        }
        true
    }

    pub fn group_counts(&self, game: GameId) -> GroupCounts {
        let mut counts = GroupCounts::default();
        for file in self.files.iter().filter(|file| file.game == game) {
            counts.files += 1;
            if !file.exists() {
                counts.missing += 1;
            }
            counts.shots += self
                .shots
                .iter()
                .filter(|shot| shot.source == file.id)
                .count();
        }
        counts
    }

    pub fn files_in_game(&self, game: GameId) -> Vec<&MediaFile> {
        self.files.iter().filter(|file| file.game == game).collect()
    }

    pub fn shots_for_file(&self, file_id: &str) -> Vec<&Shot> {
        self.shots
            .iter()
            .filter(|shot| shot.source == file_id)
            .collect()
    }

    /// A shot takes part in exports when it is enabled, its group is on, its source is known
    /// and its range has length. A source that is missing on disk stays included so exports
    /// report it instead of silently dropping the shot; `shot_ready` adds the disk check.
    pub fn shot_included(&self, shot: &Shot) -> bool {
        // A clip trimmed to exactly the minimum can measure a hair under it in binary.
        if !shot.enabled || shot.duration() + 1e-9 < MIN_SHOT_SECONDS {
            return false;
        }
        let Some(file) = self.file(&shot.source) else {
            return false;
        };
        self.clip_checked(file)
    }

    /// `shot_included` plus the source file actually being present on disk (preview, counts).
    pub fn shot_ready(&self, shot: &Shot) -> bool {
        self.shot_included(shot) && self.file(&shot.source).is_some_and(|file| file.exists())
    }

    /// Shots a full montage export would use, in list order.
    pub fn included_shots(&self) -> Vec<&Shot> {
        self.shots
            .iter()
            .filter(|shot| self.shot_included(shot))
            .collect()
    }

    pub fn included_duration(&self) -> f64 {
        self.included_shots()
            .iter()
            .map(|shot| shot.duration())
            .sum()
    }

    /// Files whose path no longer exists.
    pub fn missing_files(&self) -> Vec<&MediaFile> {
        self.files.iter().filter(|file| !file.exists()).collect()
    }

    /// Adds a manual shot for `file_id` and returns its id.
    pub fn add_manual_shot(&mut self, file_id: &str) -> Option<String> {
        let duration = self.file(file_id)?.duration.max(MIN_SHOT_SECONDS);
        let span = DEFAULT_MANUAL_SHOT_SECONDS.min(duration);
        let (start, end) = clamp_range(0.0, span, duration);
        let id = self.alloc_id("s");
        self.shots.push(Shot {
            id: id.clone(),
            source: file_id.to_string(),
            start,
            end,
            detected_in: start,
            detected_out: end,
            kind: ShotKind::Manual,
            reason: "Manual shot".to_string(),
            score: 1.0,
            enabled: true,
            detected_enabled: None,
            manual: true,
            profile: None,
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: ShotAudio::default(),
        });
        Some(id)
    }

    pub fn remove_shot(&mut self, shot_id: &str) -> bool {
        let before = self.shots.len();
        self.shots.retain(|shot| shot.id != shot_id);
        self.shots.len() != before
    }

    /// Moves the shot at `from` so that it ends up at index `to` (both clamped).
    pub fn move_shot(&mut self, from: usize, to: usize) -> bool {
        if from >= self.shots.len() {
            return false;
        }
        let to = to.min(self.shots.len() - 1);
        if from == to {
            return false;
        }
        let shot = self.shots.remove(from);
        self.shots.insert(to, shot);
        true
    }

    /// Applies a drag-reorder list of ids. Unknown ids are ignored, missing ones stay at the end.
    pub fn reorder_shots_by_ids(&mut self, ids: &[String]) -> bool {
        let before: Vec<String> = self.shots.iter().map(|shot| shot.id.clone()).collect();
        let mut reordered: Vec<Shot> = Vec::with_capacity(self.shots.len());
        for id in ids {
            if let Some(index) = self.shots.iter().position(|shot| &shot.id == id) {
                let shot = self.shots.remove(index);
                reordered.push(shot);
            }
        }
        reordered.append(&mut self.shots);
        self.shots = reordered;
        let after: Vec<String> = self.shots.iter().map(|shot| shot.id.clone()).collect();
        before != after
    }

    /// Recomputes `next_id` so ids stay unique after loading an older or edited file.
    pub fn repair_ids(&mut self) {
        let max_id = self
            .files
            .iter()
            .map(|file| &file.id)
            .chain(self.events.iter().map(|event| &event.id))
            .chain(self.shots.iter().map(|shot| &shot.id))
            .filter_map(|id| {
                id.trim_start_matches(|c: char| c.is_ascii_alphabetic())
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0);
        if self.next_id <= max_id {
            self.next_id = max_id + 1;
        }
        if self.next_id == 0 {
            self.next_id = 1;
        }
    }

    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|error| error.to_string())
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        // Check the schema before deserializing so a future file gives a clear message.
        let mut value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| format!("Not a BornCut project: {error}"))?;
        let schema = value
            .get("schema")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if schema == 0 || schema > u64::from(PROJECT_SCHEMA) {
            return Err(format!(
                "Unsupported project version {schema}. This build reads version {PROJECT_SCHEMA}."
            ));
        }
        // Projects saved with the removed DaVinci Resolve timeline output open with the
        // timeline output unticked and the default editor, never another editor silently.
        let mut legacy_resolve = false;
        if let Some(value) = value.as_object_mut()
            && let Some(export) = value
                .get_mut("export")
                .and_then(serde_json::Value::as_object_mut)
            && let Some(app) = export.get_mut("timeline_app")
            && let Some(text) = app.as_str()
            && matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "resolve" | "davinci" | "davinci-resolve"
            )
        {
            legacy_resolve = true;
            *app = serde_json::Value::String("premiere".to_string());
        }
        let mut project: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        if legacy_resolve {
            project.export.timeline = false;
            project.export.timeline_app = TimelineApp::Premiere;
        }
        project.schema = PROJECT_SCHEMA;
        project.repair_ids();
        Ok(project)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        Self::from_json(&text)
    }

    /// Gives the project an identity if it has none. Call when a project is created or opened.
    pub fn ensure_identity(&mut self) {
        if self.project_id.is_empty() {
            self.project_id = new_project_id();
        }
    }

    /// Whether `other` is the same project as `self`: the same identity, and they share at least
    /// one source file (a project whose clips are all replaced is a different project). Two
    /// projects with no clips at all are compared by identity alone.
    pub fn same_project(&self, other: &Project) -> bool {
        if self.project_id.is_empty() || self.project_id != other.project_id {
            return false;
        }
        let ours: BTreeSet<&Path> = self.files.iter().map(|file| file.path.as_path()).collect();
        let theirs: BTreeSet<&Path> = other.files.iter().map(|file| file.path.as_path()).collect();
        ours.is_empty() || theirs.is_empty() || !ours.is_disjoint(&theirs)
    }

    /// Like [`Project::save`], but first keeps the previous `keep` versions of `path` as
    /// `path.1` (newest) to `path.keep` when a different project would replace it. Ordinary
    /// edits, renames and Save As of the same project do not rotate, so the backups keep the
    /// last projects that were really replaced. An autosave that cannot be read is backed up too.
    pub fn save_rotated(&self, path: &Path, keep: usize) -> Result<(), String> {
        let text = self.to_json()?;
        let replaces_other = match std::fs::read_to_string(path) {
            Ok(current) if current == text => false,
            Ok(current) => match Project::from_json(&current) {
                Ok(previous) => !previous.same_project(self),
                Err(_) => true,
            },
            Err(_) => false,
        };
        if replaces_other && path.is_file() && keep > 0 {
            rotate_backups(path, keep);
        }
        self.save(path)
    }
    /// Writes atomically through a sibling temp file, on disk before it replaces `path`.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = self.to_json()?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        write_atomic(path, &text).map_err(|error| error.to_string())
    }
}

/// Writes `text` to a temp file of its own beside `path`, flushes it to the disk (so a power cut
/// cannot leave an empty file behind the new name), then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (tmp, file) = loop {
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}-{serial}.tmp", std::process::id()));
        let tmp = PathBuf::from(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let written = (|mut file: std::fs::File| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    })(file)
    .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Shifts `path.1` .. `path.(keep-1)` up by one and copies `path` to `path.1`. Failures are
/// ignored: a missing backup must never block the save itself.
fn rotate_backups(path: &Path, keep: usize) {
    let backup = |index: usize| PathBuf::from(format!("{}.{index}", path.display()));
    let _ = std::fs::remove_file(backup(keep));
    for index in (1..keep).rev() {
        if backup(index).is_file() {
            let _ = std::fs::rename(backup(index), backup(index + 1));
        }
    }
    let _ = std::fs::copy(path, backup(1));
}
/// A new project identity: unique enough for one user's projects (time, process and a random
/// hasher seed), not a secret.
pub fn new_project_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut first = std::collections::hash_map::RandomState::new().build_hasher();
    first.write_u128(nanos);
    first.write_u32(std::process::id());
    let mut second = std::collections::hash_map::RandomState::new().build_hasher();
    second.write_u64(first.finish());
    format!("{:016x}{:016x}", first.finish(), second.finish())
}

/// Compares two paths, resolving them when both exist.
pub fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Bounded undo/redo stack for snapshots of the editable project state.
#[derive(Clone, Debug)]
pub struct History<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    limit: usize,
    /// Steps forgotten from the old end, so that a mark stays valid.
    dropped: u64,
}

impl<T: Clone> History<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
            dropped: 0,
        }
    }

    /// Records the state before a change. Clears the redo stack.
    pub fn record(&mut self, previous: T) {
        if self.undo.len() >= self.limit {
            self.undo.remove(0);
            self.dropped += 1;
        }
        self.undo.push(previous);
        self.redo.clear();
    }

    /// Where the next step would go, to be handed to `insert_step` later.
    pub fn mark(&self) -> u64 {
        self.dropped + self.undo.len() as u64
    }

    /// Adds a step the user began at `mark` and that only now took effect, such as an import.
    /// `current` is the state just before it took effect and `add` gives a state what it brought:
    /// later states get it, and undoing the step takes it away. Redo stays.
    pub fn insert_step(&mut self, mark: u64, current: &T, mut add: impl FnMut(&mut T)) {
        let at = (mark.saturating_sub(self.dropped) as usize).min(self.undo.len());
        let without = self.undo.get(at).unwrap_or(current).clone();
        self.undo[at..]
            .iter_mut()
            .chain(&mut self.redo)
            .for_each(&mut add);
        self.undo.insert(at, without);
        if self.undo.len() > self.limit {
            self.undo.remove(0);
            self.dropped += 1;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Swaps `current` with the previous state; returns the state to restore.
    pub fn undo(&mut self, current: T) -> Option<T> {
        let previous = self.undo.pop()?;
        if self.redo.len() >= self.limit {
            self.redo.remove(0);
        }
        self.redo.push(current);
        Some(previous)
    }

    pub fn redo(&mut self, current: T) -> Option<T> {
        let next = self.redo.pop()?;
        if self.undo.len() >= self.limit {
            self.undo.remove(0);
        }
        self.undo.push(current);
        Some(next)
    }

    /// Changes every recorded state, for data that arrives outside the undo order.
    pub fn for_each_mut(&mut self, change: impl FnMut(&mut T)) {
        self.undo.iter_mut().chain(&mut self.redo).for_each(change);
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_project() -> Project {
        let mut project = Project::default();
        let info = crate::MediaInfo {
            duration: 30.0,
            size: 1000,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        };
        project.add_file(
            Path::new(r"C:\does\not\exist\a.mp4"),
            &info,
            GameId::Apex,
            GameSource::Filename,
        );
        project.add_file(
            Path::new(r"C:\does\not\exist\b.mp4"),
            &info,
            GameId::Valorant,
            GameSource::Filename,
        );
        let a = project.files[0].id.clone();
        let b = project.files[1].id.clone();
        let s1 = project.alloc_id("s");
        project.shots.push(Shot {
            id: s1,
            source: a,
            start: 2.0,
            end: 4.0,
            detected_in: 2.0,
            detected_out: 4.0,
            kind: ShotKind::KnockedDown,
            reason: "Knock".into(),
            score: 0.9,
            enabled: true,
            detected_enabled: None,
            manual: false,
            profile: Some("test@1".into()),
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: ShotAudio::default(),
        });
        let s2 = project.alloc_id("s");
        project.shots.push(Shot {
            id: s2,
            source: b,
            start: 1.0,
            end: 2.5,
            detected_in: 1.0,
            detected_out: 2.5,
            kind: ShotKind::Manual,
            reason: "Manual shot".into(),
            score: 1.0,
            enabled: true,
            detected_enabled: None,
            manual: true,
            profile: None,
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: ShotAudio::default(),
        });
        project
    }

    #[test]
    fn clamp_range_keeps_minimum_span_and_source_limits() {
        assert_eq!(clamp_range(-2.0, 5.0, 30.0), (0.0, 5.0));
        assert_eq!(clamp_range(25.0, 99.0, 30.0), (25.0, 30.0));
        assert_eq!(clamp_range(5.0, 5.0, 30.0), (5.0, 5.1));
        assert_eq!(clamp_range(5.0, 0.0, 30.0), (5.0, 5.1));
        assert_eq!(clamp_range(5.0, 2.0, 30.0), (5.0, 5.1));
        assert_eq!(clamp_range(30.0, 31.0, 30.0), (29.9, 30.0));
        assert_eq!(clamp_range(0.0, 0.05, 0.05), (0.0, 0.05));
        assert_eq!(
            clamp_range(f64::NEG_INFINITY, f64::INFINITY, 12.0),
            (0.0, 12.0)
        );
    }

    #[test]
    fn shot_range_can_extend_and_reset_to_detected() {
        let mut shot = sample_project().shots.remove(0);
        shot.set_range(0.5, 12.0, 30.0);
        assert_eq!((shot.start, shot.end), (0.5, 12.0));
        assert!(!shot.is_detected_range());
        shot.reset_range(30.0);
        assert_eq!((shot.start, shot.end), (2.0, 4.0));
        assert!(shot.is_detected_range());
    }

    #[test]
    fn ids_stay_unique_and_groups_count_files_and_shots() {
        let project = sample_project();
        let apex = project.group_counts(GameId::Apex);
        assert_eq!((apex.files, apex.shots, apex.missing), (1, 1, 1));
        let valorant = project.group_counts(GameId::Valorant);
        assert_eq!((valorant.files, valorant.shots), (1, 1));
        let unknown = project.group_counts(GameId::Unknown);
        assert_eq!((unknown.files, unknown.shots), (0, 0));
        let ids: Vec<&str> = project
            .shots
            .iter()
            .map(|shot| shot.id.as_str())
            .chain(project.files.iter().map(|file| file.id.as_str()))
            .collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(ids.len(), sorted.len());
    }

    #[test]
    fn changing_game_moves_group_and_marks_manual() {
        let mut project = sample_project();
        let id = project.files[0].id.clone();
        assert!(project.set_file_game(&id, GameId::Valorant));
        assert_eq!(project.files[0].game, GameId::Valorant);
        assert_eq!(project.files[0].game_source, GameSource::Manual);
        assert!(!project.set_file_game(&id, GameId::Valorant));
        assert_eq!(project.group_counts(GameId::Apex).files, 0);
        assert_eq!(project.group_counts(GameId::Valorant).files, 2);
    }

    #[test]
    fn excluded_clip_does_not_erase_shot_edits() {
        let project = sample_project();
        let source = project.files[0].id.clone();
        let mut saved = serde_json::to_value(&project).unwrap();
        saved["excluded_files"] = serde_json::json!([source]);
        let excluded: Project = serde_json::from_value(saved).unwrap();
        assert_eq!(excluded.shots, project.shots);
        assert_eq!(excluded.included_shots().len(), 1);
        assert!(
            excluded
                .included_shots()
                .iter()
                .all(|shot| shot.source != source)
        );
    }

    #[test]
    fn unchecking_clip_hides_its_shots_and_rechecking_restores_edits() {
        let mut project = sample_project();
        let file = project.files[0].clone();
        let all = project.included_shots().len();
        let edited = {
            let shot = project
                .shots
                .iter_mut()
                .find(|shot| shot.source == file.id)
                .expect("a shot from the first clip");
            shot.end -= 0.5;
            shot.clone()
        };
        project.set_clips_checked(std::slice::from_ref(&file.id), false);
        assert!(!project.clip_checked(&file));
        assert!(
            project
                .included_shots()
                .iter()
                .all(|shot| shot.source != file.id)
        );
        assert!(project.included_shots().len() < all);
        project.set_clips_checked(std::slice::from_ref(&file.id), true);
        assert!(project.clip_checked(&file));
        assert_eq!(project.included_shots().len(), all);
        assert_eq!(project.shot(&edited.id), Some(&edited));
    }

    #[test]
    fn unchecked_clip_is_absent_from_the_timeline_and_export_list() {
        let mut project = sample_project();
        let file = project.files[0].id.clone();
        project.set_clips_checked(std::slice::from_ref(&file), false);
        let layout = crate::timeline_edit::TimelineLayout::from_project(&project);
        assert!(layout.clips.iter().all(|clip| {
            project
                .shot(&clip.shot_id)
                .is_some_and(|shot| shot.source != file)
        }));
        assert!(
            project
                .included_shots()
                .iter()
                .all(|shot| shot.source != file)
        );
    }

    #[test]
    fn legacy_disabled_group_stays_unchecked_until_a_clip_is_checked() {
        let mut project = sample_project();
        let mut second = project.files[0].clone();
        second.id = project.alloc_id("f");
        second.path = PathBuf::from("C:/clips/second.mp4");
        project.files.push(second.clone());
        let first = project.files[0].clone();
        project.group_enabled.set(first.game, false);
        assert!(!project.clip_checked(&first));
        assert!(!project.clip_checked(&second));
        project.set_clips_checked(std::slice::from_ref(&second.id), true);
        assert!(project.clip_checked(&second));
        assert!(!project.clip_checked(&first));
        assert!(project.group_enabled.is_enabled(first.game));
    }

    #[test]
    fn saved_project_without_clip_checks_opens_with_every_clip_checked() {
        let project = sample_project();
        let json = serde_json::to_value(&project).unwrap();
        assert!(json.get("excluded_files").is_none());
        let loaded: Project = serde_json::from_value(json).unwrap();
        assert!(loaded.files.iter().all(|file| loaded.clip_checked(file)));
    }

    #[test]
    fn set_shots_enabled_touches_only_listed_shots() {
        let mut project = sample_project();
        let before: Vec<bool> = project.shots.iter().map(|shot| shot.enabled).collect();
        let target = !before[0];
        assert!(project.set_shots_enabled(&[project.shots[0].id.clone()], target));
        assert_eq!(project.shots[0].enabled, target);
        assert_eq!(project.shots[1].enabled, before[1]);
        assert!(!project.set_shots_enabled(&[project.shots[0].id.clone()], target));
    }

    #[test]
    fn disabled_groups_and_shots_are_excluded() {
        let mut project = sample_project();
        // Missing sources stay included so exports report them (no silent drops).
        assert_eq!(project.included_shots().len(), 2);
        assert_eq!(
            project
                .included_shots()
                .iter()
                .filter(|shot| project.shot_ready(shot))
                .count(),
            0
        );
        let dir = std::env::temp_dir().join(format!("borncut-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        std::fs::write(&clip, b"x").unwrap();
        project.files[0].path = clip.clone();
        project.files[1].path = clip.clone();
        assert_eq!(project.included_shots().len(), 2);
        assert_eq!(
            project
                .included_shots()
                .iter()
                .filter(|shot| project.shot_ready(shot))
                .count(),
            2
        );
        project.shots[0].enabled = false;
        assert_eq!(project.included_shots().len(), 1);
        project.shots[0].enabled = true;
        project.group_enabled.set(GameId::Apex, false);
        assert_eq!(project.included_shots().len(), 1);
        assert_eq!(project.shots[1].id, "s4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn assists_start_disabled_and_manual_shots_are_three_seconds() {
        assert!(!ShotKind::default_enabled(ShotKind::Assist));
        assert!(ShotKind::default_enabled(ShotKind::KnockedDown));
        let mut project = sample_project();
        let file = project.files[0].id.clone();
        let id = project.add_manual_shot(&file).unwrap();
        let shot = project.shot(&id).unwrap();
        assert_eq!((shot.start, shot.end), (0.0, 3.0));
        assert_eq!((shot.detected_in, shot.detected_out), (0.0, 3.0));
        assert!(shot.manual && shot.enabled);
    }

    #[test]
    fn reorder_moves_one_shot_and_drag_ids_keep_order() {
        let mut project = sample_project();
        let ids: Vec<String> = project.shots.iter().map(|s| s.id.clone()).collect();
        assert!(project.move_shot(0, 1));
        assert_eq!(project.shots[0].id, ids[1]);
        assert_eq!(project.shots[1].id, ids[0]);
        assert!(!project.move_shot(0, 0));
        assert!(!project.move_shot(9, 0));
        // Drag list with an unknown id and a missing id at the end.
        let reordered = vec![ids[0].clone(), "zzz".to_string()];
        assert!(project.reorder_shots_by_ids(&reordered));
        assert_eq!(project.shots[0].id, ids[0]);
        assert_eq!(project.shots[1].id, ids[1]);
        assert!(!project.reorder_shots_by_ids(&[ids[0].clone(), ids[1].clone()]));
    }

    #[test]
    fn project_round_trips_and_rejects_unknown_schema() {
        let project = sample_project();
        let json = project.to_json().unwrap();
        let back = Project::from_json(&json).unwrap();
        assert_eq!(project, back);
        let newer = json.replace("\"schema\": 1", "\"schema\": 2");
        let error = Project::from_json(&newer).unwrap_err();
        assert!(error.contains("Unsupported project version 2"), "{error}");
        assert!(Project::from_json("{}").is_err());
        assert!(Project::from_json("not json").is_err());
    }

    #[test]
    fn minimal_project_json_loads_with_defaults() {
        let project = Project::from_json(
            r#"{"schema":1,"files":[{"id":"f9","path":"C:/x.mp4","name":"x.mp4","game":"apex"}]}"#,
        )
        .unwrap();
        assert_eq!(project.next_id, 10);
        assert_eq!(project.export.bitrate_mbps, 12.0);
        assert!(project.export.youtube && project.export.vertical && !project.export.discord);
        assert!(project.group_enabled.apex);
        assert_eq!(project.files[0].game, GameId::Apex);
    }

    #[test]
    fn save_and_load_through_disk() {
        let dir = std::env::temp_dir().join(format!("borncut-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nested").join("demo.borncut.json");
        let project = sample_project();
        project.save(&path).unwrap();
        let back = Project::load(&path).unwrap();
        assert_eq!(project, back);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_music_without_offset_loads_as_zero_and_saved_offset_round_trips() {
        let legacy =
            r#"{"schema":1,"music":{"path":"C:/music/song.mp3","title":"Song","duration":120.0}}"#;
        let parsed = Project::from_json(legacy).unwrap();
        let music = parsed.music.as_ref().unwrap();
        assert_eq!(music.offset, 0.0);
        assert_eq!(music.effective_offset(), 0.0);

        let dir = std::env::temp_dir().join(format!("borncut-music-offset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = sample_project();
        project.music = Some(MusicRef {
            path: dir.join("song.mp3"),
            title: "Song".into(),
            duration: 120.0,
            offset: 12.5,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        // JSON round-trip keeps the offset.
        let json = project.to_json().unwrap();
        let back = Project::from_json(&json).unwrap();
        assert_eq!(back, project);
        assert_eq!(back.music.as_ref().unwrap().offset, 12.5);
        // Disk save/load keeps it too.
        let path = dir.join("demo.borncut.json");
        project.save(&path).unwrap();
        let loaded = Project::load(&path).unwrap();
        assert_eq!(loaded, project);
        assert_eq!(loaded.music.as_ref().unwrap().offset, 12.5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_project_without_markers_or_mute_flags_loads_defaults() {
        let legacy = r#"{
            "schema": 1,
            "music": {"path": "C:/music/song.mp3", "title": "Song", "duration": 120.0, "offset": 4.0},
            "export": {"music_level": 70}
        }"#;
        let project = Project::from_json(legacy).unwrap();
        let music = project.music.as_ref().unwrap();
        assert!(music.beat_markers.is_empty());
        assert_eq!((music.offset, music.duration), (4.0, 120.0));
        assert!(!project.export.game_muted);
        assert!(!project.export.music_muted);
        assert_eq!(project.export.game_level, 100);
        assert_eq!(project.export.music_level, 70);
        let defaults = ExportSettings::default();
        assert!(!defaults.game_muted && !defaults.music_muted);
        assert_eq!(defaults.effective_game_level(), 100);
        assert_eq!(defaults.effective_music_level(), 80);
    }

    #[test]
    fn a_late_step_goes_where_it_was_begun() {
        // States are lists; the import brings "f".
        let mut history: History<Vec<&str>> = History::new(10);
        let mut current = vec!["a"];
        let mark = history.mark();
        // An edit made while the import was still reading.
        history.record(current.clone());
        current = vec!["b"];
        history.insert_step(mark, &current, |state| state.push("f"));
        current.push("f");
        // The edit undoes first and keeps what was imported; then the import.
        current = history.undo(current).unwrap();
        assert_eq!(current, ["a", "f"]);
        current = history.undo(current).unwrap();
        assert_eq!(current, ["a"]);
        current = history.redo(current).unwrap();
        current = history.redo(current).unwrap();
        assert_eq!(current, ["b", "f"]);
        // Undone past the mark before it lands: redo states get it too.
        let mut history: History<Vec<&str>> = History::new(10);
        let mark = history.mark();
        history.record(vec!["a"]);
        history.record(vec!["b"]);
        let mut current = history.undo(vec!["c"]).unwrap();
        current = history.undo(current).unwrap();
        history.insert_step(mark, &current, |state| state.push("f"));
        current.push("f");
        assert_eq!(history.redo(current.clone()).unwrap(), ["b", "f"]);
    }

    #[test]
    fn beat_markers_and_mute_flags_round_trip() {
        let mut project = sample_project();
        project.music = Some(MusicRef {
            path: PathBuf::from("C:/music/song.mp3"),
            title: "Song".into(),
            duration: 120.0,
            offset: 4.0,
            end: None,
            beat_markers: vec![0.5, 2.25, 4.0],
            source_url: Some("https://example.invalid/song".into()),
        });
        project.export.game_muted = true;
        project.export.music_muted = true;
        let json = project.to_json().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["export"]["game_muted"], true);
        assert_eq!(value["export"]["music_muted"], true);
        assert_eq!(
            value["music"]["beat_markers"],
            serde_json::json!([0.5, 2.25, 4.0])
        );
        let back = Project::from_json(&json).unwrap();
        assert_eq!(back, project);
        let music = back.music.as_ref().unwrap();
        assert_eq!(music.beat_markers, vec![0.5, 2.25, 4.0]);
        assert!(back.export.game_muted && back.export.music_muted);

        // Effective levels fold mute while keeping the stored levels.
        let mut export = ExportSettings {
            game_level: 90,
            music_level: 60,
            ..ExportSettings::default()
        };
        assert_eq!(
            (
                export.effective_game_level(),
                export.effective_music_level()
            ),
            (90, 60)
        );
        export.game_muted = true;
        assert_eq!(
            (
                export.effective_game_level(),
                export.effective_music_level()
            ),
            (0, 60)
        );
        export.music_muted = true;
        assert_eq!(
            (
                export.effective_game_level(),
                export.effective_music_level()
            ),
            (0, 0)
        );
    }

    #[test]
    fn music_effective_offset_clamps_to_song_duration() {
        let music = |offset: f64, duration: f64| MusicRef {
            path: PathBuf::from("song.mp3"),
            title: String::new(),
            duration,
            offset,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        };
        assert_eq!(music(-3.0, 10.0).effective_offset(), 0.0);
        assert_eq!(music(4.0, 10.0).effective_offset(), 4.0);
        assert_eq!(music(12.0, 10.0).effective_offset(), 10.0);
        assert_eq!(music(f64::NAN, 10.0).effective_offset(), 0.0);
        assert_eq!(music(f64::INFINITY, 10.0).effective_offset(), 0.0);
        assert_eq!(music(f64::NEG_INFINITY, 10.0).effective_offset(), 0.0);
        assert_eq!(music(5.0, f64::NAN).effective_offset(), 0.0);
        assert_eq!(music(5.0, -10.0).effective_offset(), 0.0);
    }

    #[test]
    fn shot_detected_enabled_is_optional_in_project_json() {
        let old = r#"{"schema":1,"shots":[{"id":"s1","source":"f1","start":1.0,"end":2.0,"kind":"eliminated"}]}"#;
        let project = Project::from_json(old).unwrap();
        assert_eq!(project.shots[0].detected_enabled, None);
        let newer = r#"{"schema":1,"shots":[{"id":"s1","source":"f1","start":1.0,"end":2.0,"kind":"eliminated","detected_enabled":false}]}"#;
        let project = Project::from_json(newer).unwrap();
        assert_eq!(project.shots[0].detected_enabled, Some(false));
        // None legacy/manual values are omitted from saved projects.
        assert!(
            !sample_project()
                .to_json()
                .unwrap()
                .contains("detected_enabled")
        );
    }

    #[test]
    fn history_undo_redo_and_limit() {
        let mut history = History::new(2);
        let mut value = 3;
        history.record(value);
        value = 4;
        history.record(value);
        value = 5;
        history.record(value);
        value = 6;
        // Limit 2: the oldest state (3) was dropped.
        assert_eq!(history.undo(value), Some(5));
        value = 5;
        assert_eq!(history.undo(value), Some(4));
        value = 4;
        assert_eq!(history.undo(value), None);
        assert_eq!(history.redo(value), Some(5));
        value = 5;
        assert_eq!(history.redo(value), Some(6));
        value = 6;
        assert_eq!(history.redo(value), None);
        // A new change clears the redo stack.
        history.record(value);
        assert!(!history.can_redo());
        assert_eq!(history.redo(value), None);
        assert_eq!(history.undo(value), Some(6));
    }

    #[test]
    fn legacy_resolve_project_opens_with_timeline_unticked_and_premiere_selected() {
        let legacy = serde_json::json!({
            "schema": 1,
            "name": "Old Resolve cut",
            "export": {
                "timeline": true,
                "timeline_app": "resolve",
                "copy_media": true
            }
        });
        let project = Project::from_json(&legacy.to_string()).unwrap();
        assert!(!project.export.timeline);
        assert_eq!(project.export.timeline_app, TimelineApp::Premiere);
        assert!(project.export.copy_media, "other settings stay untouched");
        // A saved Resolve value never survives a reload or turns into another editor's export.
        let saved = project.to_json().unwrap();
        assert!(!saved.contains("resolve"));
        let again = Project::from_json(&saved).unwrap();
        assert_eq!(again.export.timeline_app, TimelineApp::Premiere);
        assert!(!again.export.timeline);
    }

    #[test]
    fn timeline_app_and_game_slugs_round_trip() {
        assert_eq!(
            TimelineApp::from_slug("premiere"),
            Some(TimelineApp::Premiere)
        );
        assert_eq!(TimelineApp::from_slug("VEGAS"), Some(TimelineApp::Vegas));
        assert_eq!(TimelineApp::from_slug("davinci-resolve"), None);
        for game in GameId::ALL {
            assert_eq!(GameId::from_slug(game.slug()), Some(game));
        }
    }

    /// A minimal source file record with the given path.
    fn media(path: &str) -> MediaFile {
        serde_json::from_value(serde_json::json!({
            "id": path,
            "path": path,
            "name": path,
        }))
        .expect("minimal media file")
    }

    /// A project with a source file named `clip` and the given identity.
    fn owned(id: &str, clip: &str, export_name: &str) -> Project {
        let mut project = Project {
            project_id: id.to_string(),
            ..Project::default()
        };
        project.files.push(media(clip));
        project.export.out_dir = Some(PathBuf::from(export_name));
        project
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "borncut-rotate-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn name_of(file: &Path) -> String {
        Project::load(file)
            .unwrap()
            .export
            .out_dir
            .unwrap()
            .display()
            .to_string()
    }

    #[test]
    fn ordinary_edits_of_one_project_do_not_rotate() {
        let dir = scratch("edits");
        let path = dir.join("autosave.borncut.json");
        owned("p1", "a.mp4", "v0").save_rotated(&path, 3).unwrap();
        for step in 1..=10 {
            owned("p1", "a.mp4", &format!("v{step}"))
                .save_rotated(&path, 3)
                .unwrap();
        }
        assert!(!PathBuf::from(format!("{}.1", path.display())).exists());
        assert_eq!(name_of(&path), "v10");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_different_project_rotates_and_fifty_edits_keep_it() {
        let dir = scratch("fifty");
        let path = dir.join("autosave.borncut.json");
        let backup = |index: usize| PathBuf::from(format!("{}.{index}", path.display()));
        owned("A", "a.mp4", "A-0").save_rotated(&path, 3).unwrap();
        owned("B", "b.mp4", "B-0").save_rotated(&path, 3).unwrap();
        assert_eq!(name_of(&backup(1)), "A-0", "replacing A with B keeps A");
        for step in 1..=50 {
            owned("B", "b.mp4", &format!("B-{step}"))
                .save_rotated(&path, 3)
                .unwrap();
        }
        assert_eq!(
            name_of(&backup(1)),
            "A-0",
            "50 edits of B do not push A out"
        );
        assert!(!backup(2).exists());
        assert_eq!(name_of(&path), "B-50");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_identity_on_the_same_clips_is_a_different_project() {
        let dir = scratch("new");
        let path = dir.join("autosave.borncut.json");
        owned("A", "a.mp4", "A").save_rotated(&path, 3).unwrap();
        owned("C", "a.mp4", "C").save_rotated(&path, 3).unwrap();
        assert_eq!(
            name_of(&PathBuf::from(format!("{}.1", path.display()))),
            "A"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_identity_with_a_disjoint_clip_set_is_a_different_project() {
        let dir = scratch("clips");
        let path = dir.join("autosave.borncut.json");
        owned("A", "a.mp4", "A").save_rotated(&path, 3).unwrap();
        owned("A", "other.mp4", "A2")
            .save_rotated(&path, 3)
            .unwrap();
        assert_eq!(
            name_of(&PathBuf::from(format!("{}.1", path.display()))),
            "A"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_clips_to_the_same_project_does_not_rotate() {
        let dir = scratch("add");
        let path = dir.join("autosave.borncut.json");
        owned("A", "a.mp4", "A").save_rotated(&path, 3).unwrap();
        let mut more = owned("A", "a.mp4", "A");
        more.files.push(media("b.mp4"));
        more.save_rotated(&path, 3).unwrap();
        assert!(!PathBuf::from(format!("{}.1", path.display())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_autosave_without_identity_is_backed_up_once() {
        let dir = scratch("old");
        let path = dir.join("autosave.borncut.json");
        let mut old = owned("", "a.mp4", "OLD");
        old.project_id.clear();
        std::fs::write(&path, old.to_json().unwrap()).unwrap();
        let mut current = owned("", "a.mp4", "NEW");
        current.ensure_identity();
        current.save_rotated(&path, 3).unwrap();
        assert_eq!(
            name_of(&PathBuf::from(format!("{}.1", path.display()))),
            "OLD"
        );
        assert_ne!(current.project_id, "");
        // Later edits carry the new identity, so nothing else rotates.
        current.export.out_dir = Some(PathBuf::from("NEW-2"));
        current.save_rotated(&path, 3).unwrap();
        assert!(!PathBuf::from(format!("{}.2", path.display())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_autosave_is_backed_up_before_it_is_replaced() {
        let dir = scratch("corrupt");
        let path = dir.join("autosave.borncut.json");
        std::fs::write(&path, "{ not json").unwrap();
        owned("A", "a.mp4", "A").save_rotated(&path, 3).unwrap();
        let backup = PathBuf::from(format!("{}.1", path.display()));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_as_of_the_same_project_keeps_its_identity() {
        let dir = scratch("saveas");
        let path = dir.join("autosave.borncut.json");
        let copy = dir.join("renamed.borncut.json");
        let project = owned("A", "a.mp4", "A");
        project.save_rotated(&path, 3).unwrap();
        project.save(&copy).unwrap();
        assert_eq!(Project::load(&copy).unwrap().project_id, "A");
        owned("A", "a.mp4", "A-edit")
            .save_rotated(&path, 3)
            .unwrap();
        assert!(!PathBuf::from(format!("{}.1", path.display())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_project_ids_differ() {
        assert_ne!(new_project_id(), new_project_id());
    }
}

#[cfg(test)]
mod remove_file_tests {
    use super::*;

    fn info() -> crate::MediaInfo {
        crate::MediaInfo {
            duration: 30.0,
            size: 1000,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        }
    }

    fn shot(project: &mut Project, source: &str, start: f64) -> String {
        let id = project.alloc_id("s");
        project.shots.push(Shot {
            id: id.clone(),
            source: source.to_string(),
            start,
            end: start + 2.0,
            detected_in: start,
            detected_out: start + 2.0,
            kind: ShotKind::Manual,
            reason: "Manual shot".into(),
            score: 1.0,
            enabled: true,
            detected_enabled: None,
            manual: true,
            profile: None,
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: ShotAudio::default(),
        });
        id
    }

    #[test]
    fn remove_file_drops_only_that_clips_shots_and_events() {
        let mut project = Project::default();
        let ids: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|name| {
                project
                    .add_file(
                        Path::new(&format!(r"C:\does\not\exist\{name}.mp4")),
                        &info(),
                        GameId::Apex,
                        GameSource::Filename,
                    )
                    .0
            })
            .collect();
        let a1 = shot(&mut project, &ids[0], 1.0);
        let b1 = shot(&mut project, &ids[1], 1.0);
        let b2 = shot(&mut project, &ids[1], 5.0);
        let c1 = shot(&mut project, &ids[2], 1.0);
        project.shot_mut(&b2).expect("shot").enabled = false;
        project.events.push(MediaEvent {
            id: "e1".into(),
            source: ids[1].clone(),
            kind: EventKind::KnockedDown,
            start: 1.0,
            end: 2.0,
            label: String::new(),
            score: 0.5,
        });

        assert!(project.remove_file(&ids[1]));
        assert!(project.file(&ids[1]).is_none());
        assert!(project.shot(&b1).is_none() && project.shot(&b2).is_none());
        assert!(project.events.is_empty());
        let order: Vec<&str> = project.shots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(order, vec![a1.as_str(), c1.as_str()]);
        assert!(project.shot(&a1).expect("a1").enabled);
        assert!((project.shot(&a1).expect("a1").start - 1.0).abs() < 1e-9);
    }

    #[test]
    fn re_adding_a_removed_clip_gets_a_new_id_and_no_old_shots() {
        let mut project = Project::default();
        let path = Path::new(r"C:\does\not\exist\again.mp4");
        let (first, added) = project.add_file(path, &info(), GameId::Apex, GameSource::Filename);
        assert!(added);
        shot(&mut project, &first, 1.0);
        assert!(project.remove_file(&first));
        let (second, added_again) =
            project.add_file(path, &info(), GameId::Apex, GameSource::Filename);
        assert!(added_again);
        assert_ne!(first, second);
        assert!(
            project.shots.is_empty(),
            "removed clip's shots must not come back"
        );
        assert!(project.file(&second).is_some());
    }

    #[test]
    fn remove_file_reports_unknown_ids_and_keeps_everything_else() {
        let mut project = Project::default();
        let (id, _) = project.add_file(
            Path::new(r"C:\does\not\exist\x.mp4"),
            &info(),
            GameId::Apex,
            GameSource::Filename,
        );
        shot(&mut project, &id, 1.0);
        assert!(!project.remove_file("f-missing"));
        assert_eq!(project.files.len(), 1);
        assert_eq!(project.shots.len(), 1);
    }

    #[test]
    fn new_project_defaults_to_standard_youtube_and_tiktok() {
        let export = ExportSettings::default();
        assert!(export.platform_enabled(Platform::YouTube));
        assert!(export.platform_enabled(Platform::TikTok));
        assert!(!export.platform_enabled(Platform::Instagram));
        assert!(!export.platform_enabled(Platform::Facebook));
        for platform in Platform::ALL {
            assert_eq!(export.platform_quality(platform), QualityLevel::Standard);
            assert_eq!(export.platform_mbps(platform), 12.0);
        }
        assert_eq!(
            Platform::ALL.map(|p| p.level_mbps(QualityLevel::High)),
            [24.0, 18.0, 18.0, 18.0]
        );
        assert_eq!(
            Platform::ALL.map(|p| p.level_mbps(QualityLevel::Highest)),
            [50.0, 25.0, 25.0, 25.0]
        );
        // Each platform keeps its own choice.
        let mut export = export;
        export.set_platform_quality(Platform::YouTube, QualityLevel::Highest);
        export.set_platform_quality(Platform::Instagram, QualityLevel::High);
        assert_eq!(export.platform_mbps(Platform::YouTube), 50.0);
        assert_eq!(export.platform_mbps(Platform::TikTok), 12.0);
        assert_eq!(export.platform_mbps(Platform::Instagram), 18.0);
    }

    #[test]
    fn old_project_without_quality_fields_migrates_from_bitrate_nearest_tie_up() {
        let old = r#"{"schema":1,"name":"Old","export":{"bitrate_mbps":12.0,"youtube":true,"vertical":true}}"#;
        let project = Project::from_json(old).unwrap();
        assert_eq!(
            project.export.platform_quality(Platform::YouTube),
            QualityLevel::Standard
        );
        assert_eq!(project.export.platform_mbps(Platform::YouTube), 12.0);
        assert_eq!(
            project.export.platform_quality(Platform::TikTok),
            QualityLevel::Standard
        );
        assert_eq!(project.export.platform_mbps(Platform::TikTok), 12.0);
        assert!(project.export.platform_enabled(Platform::TikTok));
        assert!(!project.export.platform_enabled(Platform::Instagram));
        assert!(!project.export.platform_enabled(Platform::Facebook));

        // Nearest level; exact ties (18 for YouTube, 15 for TikTok) go up.
        let mut export = ExportSettings {
            youtube_quality: None,
            tiktok_quality: None,
            ..ExportSettings::default()
        };
        for (bitrate, youtube, tiktok) in [
            (5.0, QualityLevel::Standard, QualityLevel::Standard),
            (12.0, QualityLevel::Standard, QualityLevel::Standard),
            (13.0, QualityLevel::Standard, QualityLevel::Standard),
            (18.0, QualityLevel::High, QualityLevel::High),
            (15.0, QualityLevel::Standard, QualityLevel::High),
            (21.0, QualityLevel::High, QualityLevel::High),
            (30.0, QualityLevel::High, QualityLevel::Highest),
            (40.0, QualityLevel::Highest, QualityLevel::Highest),
            (50.0, QualityLevel::Highest, QualityLevel::Highest),
        ] {
            export.bitrate_mbps = bitrate;
            assert_eq!(
                export.platform_quality(Platform::YouTube),
                youtube,
                "YouTube {bitrate}"
            );
            assert_eq!(
                export.platform_quality(Platform::TikTok),
                tiktok,
                "TikTok {bitrate}"
            );
        }

        // vertical=false leaves TikTok off and at Standard.
        let old = r#"{"schema":1,"name":"Off","export":{"bitrate_mbps":40.0,"youtube":false,"vertical":false}}"#;
        let project = Project::from_json(old).unwrap();
        assert!(!project.export.platform_enabled(Platform::YouTube));
        assert!(!project.export.platform_enabled(Platform::TikTok));
        assert_eq!(
            project.export.platform_quality(Platform::TikTok),
            QualityLevel::Standard
        );
        assert_eq!(
            project.export.platform_quality(Platform::YouTube),
            QualityLevel::Highest
        );
    }

    #[test]
    fn quality_is_stored_by_name_and_legacy_fields_stay_readable_by_1_1() {
        let mut project = Project::default();
        project
            .export
            .set_platform_quality(Platform::YouTube, QualityLevel::High);
        project
            .export
            .set_platform_enabled(Platform::Facebook, true);
        let json = project.to_json().unwrap();
        assert!(json.contains("\"youtube_quality\": \"high\""), "{json}");
        assert!(json.contains("\"tiktok_quality\": \"standard\""));
        assert!(json.contains("\"facebook\": true"));
        // 1.1.0 reads these fields; it ignores the newer ones.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["export"]["bitrate_mbps"], 24.0);
        assert_eq!(value["export"]["youtube"], true);
        assert_eq!(value["export"]["vertical"], true);
        let reloaded = Project::from_json(&json).unwrap();
        assert_eq!(
            reloaded.export.platform_quality(Platform::YouTube),
            QualityLevel::High
        );
        assert_eq!(reloaded.export.bitrate_mbps, 24.0);

        // CLI-quality override caps Instagram at 25 and does not leak into saved files.
        let mut export = ExportSettings::default();
        export.set_platform_enabled(Platform::Instagram, true);
        export.bitrate_override = Some(40.0);
        assert_eq!(export.platform_mbps(Platform::Instagram), 25.0);
        assert_eq!(export.platform_mbps(Platform::YouTube), 40.0);
        assert!(!export.to_json_for_test().contains("bitrate_override"));
    }

    #[test]
    fn export_names_are_safe_and_keep_unicode() {
        use crate::{export_base_name, safe_file_component};
        assert_eq!(
            safe_file_component("A/B:C*D?E\"F<G>H|I", "x"),
            "A_B_C_D_E_F_G_H_I"
        );
        assert_eq!(safe_file_component("  Montage. . ", "x"), "Montage");
        for reserved in [
            "CON", "con", "Prn", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9", "CON.txt",
        ] {
            let safe = safe_file_component(reserved, "x");
            assert!(
                !crate::is_reserved_windows_name(&safe),
                "{reserved} -> {safe}"
            );
            assert!(safe.starts_with('_'), "{reserved} -> {safe}");
        }
        assert_eq!(safe_file_component("CONSOLE", "x"), "CONSOLE");
        assert_eq!(safe_file_component("คลิปไทย", "x"), "คลิปไทย");
        assert_eq!(safe_file_component("日本語の動画", "x"), "日本語の動画");
        assert_eq!(safe_file_component("🔥🎮 montage", "x"), "🔥🎮 montage");
        let long = "ก".repeat(400);
        let safe = safe_file_component(&long, "x");
        assert_eq!(safe.chars().count(), crate::MAX_EXPORT_NAME_CHARS);
        assert_eq!(safe_file_component("...", "Fallback"), "Fallback");
        assert_eq!(safe_file_component("   ", "  "), "borncut");

        let mut project = Project {
            name: "Apex: Night / Montage?".into(),
            ..Project::default()
        };
        assert_eq!(export_base_name(&project), "Apex_ Night _ Montage_");
        project.export.export_name = String::new();
        project.name = "CAS".into();
        assert_eq!(export_base_name(&project), "CAS");
        project.export.export_name = "ล่า".into();
        assert_eq!(export_base_name(&project), "ล่า");
        project.export.export_name = "  ...  ".into();
        assert_eq!(export_base_name(&project), "CAS");
        project.name = "CON".into();
        assert_eq!(export_base_name(&project), "_CON");
    }
}

impl ExportSettings {
    #[cfg(test)]
    fn to_json_for_test(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
