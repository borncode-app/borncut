//! What to play: the montage as clips on the 60 fps grid, the song and the levels. Pure data.

use std::path::PathBuf;

use borncut_core::Project;
use borncut_core::model::MusicRef;
use borncut_core::render::song_fade;
use borncut_core::timeline_edit::TimelineLayout;

pub const FPS: i64 = 60;
pub const RATE: i64 = 48_000;
/// Audio samples per video frame.
pub const SPF: i64 = RATE / FPS;

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub path: PathBuf,
    /// First timeline frame.
    pub start: i64,
    pub frames: i64,
    /// First source frame on the 60 fps grid.
    pub source_in: i64,
    pub has_audio: bool,
    pub audio: borncut_core::model::ShotAudio,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub path: PathBuf,
    /// Seconds into the song where the montage starts.
    pub offset: f64,
    /// Out-fade `(start, length)` in timeline seconds.
    pub fade: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub game: f32,
    pub music: f32,
}

impl Levels {
    pub fn from_project(project: &Project) -> Self {
        let export = &project.export;
        Self {
            game: f32::from(export.effective_game_level().min(200)) / 100.0,
            music: f32::from(export.effective_music_level().min(200)) / 100.0,
        }
    }
}

/// The song under a montage `seconds` long. A trimmed tail fades out at its end and stays silent.
fn song_of(music: &MusicRef, seconds: f64) -> Song {
    let stored = music.duration.is_finite() && music.duration > 0.0;
    let offset = if stored {
        music.effective_offset()
    } else if music.offset.is_finite() {
        music.offset.max(0.0)
    } else {
        0.0
    };
    let length = if stored { music.duration } else { seconds };
    Song {
        path: music.path.clone(),
        offset,
        fade: song_fade((music.effective_end(length) - offset).max(0.0), seconds),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub clips: Vec<Clip>,
    pub total: i64,
    pub song: Option<Song>,
    pub levels: Levels,
    pub limit_game: bool,
}

impl Plan {
    pub fn from_project(project: &Project) -> Self {
        let layout = TimelineLayout::from_project(project);
        let clips: Vec<Clip> = layout
            .clips
            .iter()
            .filter_map(|clip| {
                let shot = project.shots.get(clip.shot_index)?;
                let file = project.file(&shot.source)?;
                Some(Clip {
                    path: file.path.clone(),
                    start: clip.start_frame,
                    frames: clip.frames,
                    source_in: clip.source_in_frame,
                    has_audio: file.has_audio,
                    audio: shot.audio,
                })
            })
            .collect();
        let seconds = layout.duration();
        let song = project
            .music
            .as_ref()
            .filter(|music| music.exists())
            .map(|music| song_of(music, seconds));
        let limit_game = clips.iter().any(|clip: &Clip| !clip.audio.is_default());
        Self {
            clips,
            total: layout.total_frames,
            song,
            levels: Levels::from_project(project),
            limit_game,
        }
    }

    /// The first timeline frame at which `new` shows or sounds different from this plan, so
    /// playback before it can carry on. The out-fade is a gain applied as the sound leaves and
    /// does not count.
    pub fn differs_from(&self, new: &Plan) -> i64 {
        let song = |plan: &Plan| plan.song.as_ref().map(|s| (s.path.clone(), s.offset));
        if song(self) != song(new) {
            return 0;
        }
        let same = self
            .clips
            .iter()
            .zip(&new.clips)
            .take_while(|(a, b)| a == b)
            .count();
        match (self.clips.get(same), new.clips.get(same)) {
            (Some(a), Some(b)) => a.start.min(b.start),
            (None, None) => i64::MAX,
            _ => self.total.min(new.total),
        }
    }

    /// Index of the clip showing timeline `frame`.
    pub fn clip_at(&self, frame: i64) -> Option<usize> {
        let index = self.clips.partition_point(|clip| clip.start <= frame);
        let index = index.checked_sub(1)?;
        let clip = &self.clips[index];
        (frame < clip.start + clip.frames).then_some(index)
    }

    /// Song gain at timeline `seconds` (linear out-fade, like FFmpeg's default `afade`).
    pub fn fade_gain(&self, seconds: f64) -> f32 {
        match self.song.as_ref().and_then(|song| song.fade) {
            Some((start, length)) if seconds > start => {
                (1.0 - (seconds - start) / length).clamp(0.0, 1.0) as f32
            }
            _ => 1.0,
        }
    }
}

/// Whether a source frame stamped `pts` seconds belongs at or before output slot `slot`: the
/// export's `fps=60` filter rounds each input timestamp to the nearest slot.
pub fn due(pts: f64, slot: i64) -> bool {
    pts < (slot as f64 + 0.5) / FPS as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_export_resolve_the_same_game_gain() {
        let mut project = Project::default();
        let info = borncut_core::MediaInfo {
            duration: 6.0,
            size: 1,
            width: 320,
            height: 180,
            fps: 60.0,
            has_audio: true,
        };
        let (source, _) = project.add_file(
            std::path::Path::new("sample.mp4"),
            &info,
            borncut_core::GameId::Unknown,
            borncut_core::GameSource::Manual,
        );
        project.add_manual_shot(&source).unwrap();
        for row_level in [0, 9, 50, 100, 200, 255] {
            for shot_level in [0, 9, 50, 100, 200, 255] {
                for (row_muted, shot_muted) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    project.export.game_level = row_level;
                    project.export.game_muted = row_muted;
                    project.shots[0].audio = borncut_core::model::ShotAudio {
                        level: shot_level,
                        muted: shot_muted,
                    };
                    let preview = Plan::from_project(&project);
                    let rendered = borncut_core::render::resolved_included(&project);
                    let preview_gain =
                        preview.clips[0].audio.gain(100) as f32 * preview.levels.game;
                    let export_gain = rendered[0]
                        .audio
                        .gain(project.export.effective_game_level())
                        as f32;
                    assert!((preview_gain - export_gain).abs() < 0.000_001);
                }
            }
        }
    }

    fn plan() -> Plan {
        let clip = |start, frames| Clip {
            path: PathBuf::from("a.mp4"),
            start,
            frames,
            source_in: 0,
            has_audio: true,
            audio: Default::default(),
        };
        Plan {
            clips: vec![clip(0, 30), clip(30, 6), clip(36, 60)],
            total: 96,
            song: Some(Song {
                path: PathBuf::from("s.mp3"),
                offset: 0.0,
                fade: Some((1.0, 0.5)),
            }),
            levels: Levels {
                game: 1.0,
                music: 1.0,
            },
            limit_game: false,
        }
    }

    #[test]
    fn clip_lookup_uses_half_open_ranges() {
        let plan = plan();
        assert_eq!(plan.clip_at(0), Some(0));
        assert_eq!(plan.clip_at(29), Some(0));
        assert_eq!(plan.clip_at(30), Some(1));
        assert_eq!(plan.clip_at(36), Some(2));
        assert_eq!(plan.clip_at(95), Some(2));
        assert_eq!(plan.clip_at(96), None);
        assert_eq!(plan.clip_at(-1), None);
    }

    #[test]
    fn frames_are_due_like_the_fps_filter() {
        assert!(due(0.0, 0));
        assert!(due(1.004, 60));
        assert!(!due(1.009, 60));
        assert!(due(1.009, 61));
    }

    #[test]
    fn a_trimmed_song_is_silent_after_its_end() {
        let music = MusicRef {
            path: PathBuf::from("s.mp3"),
            title: String::new(),
            duration: 200.0,
            offset: 10.0,
            end: Some(14.0),
            beat_markers: Vec::new(),
            source_url: None,
        };
        let mut plan = plan();
        plan.song = Some(song_of(&music, 60.0));
        assert_eq!(plan.fade_gain(1.0), 1.0);
        assert_eq!(plan.fade_gain(3.0), 0.5);
        assert_eq!(plan.fade_gain(5.0), 0.0);
    }

    #[test]
    fn appending_clips_changes_nothing_before_the_old_end() {
        let old = plan();
        let mut new = old.clone();
        new.clips.push(Clip {
            audio: Default::default(),
            path: PathBuf::from("b.mp4"),
            start: 96,
            frames: 30,
            source_in: 0,
            has_audio: true,
        });
        new.total = 126;
        new.song.as_mut().unwrap().fade = Some((1.5, 0.5));
        assert_eq!(old.differs_from(&new), 96);
        assert_eq!(old.differs_from(&old), i64::MAX);
        let mut trimmed = old.clone();
        trimmed.clips[1].source_in = 5;
        assert_eq!(old.differs_from(&trimmed), 30);
        let mut slipped = old.clone();
        slipped.song.as_mut().unwrap().offset = 2.0;
        assert_eq!(old.differs_from(&slipped), 0);
    }

    #[test]
    fn song_fades_linearly() {
        let plan = plan();
        assert_eq!(plan.fade_gain(0.5), 1.0);
        assert_eq!(plan.fade_gain(1.25), 0.5);
        assert_eq!(plan.fade_gain(2.0), 0.0);
    }
}
