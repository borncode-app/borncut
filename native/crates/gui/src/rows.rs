//! Heights of the Game, Game sound and Song rows.

use std::sync::atomic::{AtomicU32, Ordering};

use borncut_core::{read_setting_number, write_setting_numbers};

use crate::timeline::RULER_H;

/// Gap between the rows and below the song row.
const ROW_GAP: f64 = 4.0;
/// Card height outside the canvas: padding, toolbar and their gap.
const CARD_CHROME: f64 = 56.0;
pub(crate) const VIDEO_MIN: f64 = 40.0;
/// The cached thumbnails are 72 px tall; taller would draw them blurred.
pub(crate) const VIDEO_MAX: f64 = 72.0;
pub(crate) const VIDEO_DEFAULT: f64 = 56.0;
pub(crate) const GAME_MIN: f64 = 36.0;
pub(crate) const GAME_MAX: f64 = 100.0;
pub(crate) const GAME_DEFAULT: f64 = 48.0;
pub(crate) const SONG_MIN: f64 = 24.0;
pub(crate) const SONG_MAX: f64 = 112.0;
/// Room for the waveform and the title strip under it.
pub(crate) const SONG_DEFAULT: f64 = 48.0;
/// The preview and page chrome always keep this much of the window.
const OUTSIDE_CARD: f64 = 390.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rows {
    pub video: f64,
    pub game: f64,
    pub song: f64,
}

impl Default for Rows {
    fn default() -> Self {
        Self {
            video: VIDEO_DEFAULT,
            game: GAME_DEFAULT,
            song: SONG_DEFAULT,
        }
    }
}

fn limit(value: f64, low: f64, high: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.round().clamp(low, high)
    } else {
        fallback
    }
}

impl Rows {
    pub(crate) fn new(video: f64, song: f64) -> Self {
        Self {
            video: limit(video, VIDEO_MIN, VIDEO_MAX, VIDEO_DEFAULT),
            game: GAME_DEFAULT,
            song: limit(song, SONG_MIN, SONG_MAX, SONG_DEFAULT),
        }
    }

    fn canvas(&self) -> f64 {
        RULER_H + self.video + self.game + self.song + 3.0 * ROW_GAP
    }

    pub(crate) fn with_game(mut self, game: f64) -> Self {
        self.game = limit(game, GAME_MIN, GAME_MAX, GAME_DEFAULT);
        self
    }

    /// Distribute space across the three rows, including remaining room at their limits.
    pub(crate) fn grown(&self, delta: f64) -> Self {
        let third = (delta / 3.0).round();
        let mut next =
            Self::new(self.video + third, self.song + third).with_game(self.game + third);
        let remaining = |next: &Self| delta - (next.canvas() - self.canvas());
        next = next.with_game(next.game + remaining(&next));
        next.song = limit(
            next.song + remaining(&next),
            SONG_MIN,
            SONG_MAX,
            SONG_DEFAULT,
        );
        next.video = limit(
            next.video + remaining(&next),
            VIDEO_MIN,
            VIDEO_MAX,
            VIDEO_DEFAULT,
        );
        next
    }

    /// These rows made to fit a window `client_h` tall; the preview keeps the rest.
    pub(crate) fn fitted(&self, client_h: f64) -> Self {
        let room = (client_h - OUTSIDE_CARD - CARD_CHROME)
            .max(Self::new(VIDEO_MIN, SONG_MIN).with_game(GAME_MIN).canvas());
        let over = self.canvas() - room;
        if over <= 0.0 {
            *self
        } else {
            self.grown(-over)
        }
    }
}

const VIDEO_KEY: &str = "timeline_video_h";
const SONG_KEY: &str = "timeline_song_h";
const GAME_KEY: &str = "timeline_game_h";

/// The rows the user last chose.
pub(crate) fn load() -> Rows {
    let video = read_setting_number(VIDEO_KEY);
    let game = read_setting_number(GAME_KEY);
    let song = read_setting_number(SONG_KEY);
    if (video, game, song) == (Some(72.0), Some(28.0), Some(46.0)) {
        return Rows::default();
    }
    Rows::new(video.unwrap_or(VIDEO_DEFAULT), song.unwrap_or(SONG_DEFAULT))
        .with_game(game.unwrap_or(GAME_DEFAULT))
}

pub(crate) fn save(rows: Rows) {
    // Best effort: losing a row height costs one drag.
    let _ = write_setting_numbers(&[
        (VIDEO_KEY, rows.video),
        (GAME_KEY, rows.game),
        (SONG_KEY, rows.song),
    ]);
}
// Unit tests draw the compact rows their coordinates were written for.
static VIDEO: AtomicU32 = AtomicU32::new(48);
static GAME: AtomicU32 = AtomicU32::new(24);
static SONG: AtomicU32 = AtomicU32::new(32);

/// The rows the timeline draws and hit-tests with from now on.
pub(crate) fn set_shown(rows: Rows) {
    VIDEO.store(rows.video as u32, Ordering::Relaxed);
    GAME.store(rows.game as u32, Ordering::Relaxed);
    SONG.store(rows.song as u32, Ordering::Relaxed);
}

pub(crate) fn video_h() -> f64 {
    f64::from(VIDEO.load(Ordering::Relaxed))
}

pub(crate) fn song_h() -> f64 {
    f64::from(SONG.load(Ordering::Relaxed))
}

pub(crate) fn song_top() -> f64 {
    game_top() + game_h() + ROW_GAP
}

pub(crate) fn game_top() -> f64 {
    RULER_H + video_h() + ROW_GAP
}

pub(crate) fn game_h() -> f64 {
    f64::from(GAME.load(Ordering::Relaxed))
}

/// The gap under the song row is where the position indicator shows.
pub(crate) fn canvas_h() -> f64 {
    song_top() + song_h() + ROW_GAP
}

pub(crate) fn card_h() -> f64 {
    canvas_h() + CARD_CHROME
}

pub(crate) fn thumb_h() -> f64 {
    video_h()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_stay_within_their_limits_and_fit_the_smallest_window() {
        assert_eq!(Rows::new(1000.0, -5.0), Rows::new(VIDEO_MAX, SONG_MIN));
        assert_eq!(Rows::new(f64::NAN, f64::NAN), Rows::default());
        // The default rows fit the smallest window the app allows (620 px).
        let small = Rows::default().fitted(620.0);
        assert!(small.canvas() <= 620.0 - OUTSIDE_CARD - CARD_CHROME + 1.0);
        assert!(small.video >= VIDEO_MIN && small.song >= SONG_MIN);
        assert_eq!(Rows::default().fitted(1000.0), Rows::default());
        let grown = Rows::new(62.0, 32.0).grown(60.0);
        assert_eq!(grown.canvas() - Rows::new(62.0, 32.0).canvas(), 60.0);
        assert_eq!(grown.canvas() - grown.grown(-60.0).canvas(), 60.0);
        assert_eq!(
            Rows::default().grown(1000.0),
            Rows::new(VIDEO_MAX, SONG_MAX).with_game(GAME_MAX)
        );
    }
}
