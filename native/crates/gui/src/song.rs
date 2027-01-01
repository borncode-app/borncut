//! The song trimmer: waveform, head and tail handles, play/pause and a playhead. It takes its
//! width from whoever places it and knows nothing about the page around it.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use borncut_core::model::MusicRef;
use borncut_core::{format_clock_precise, timeline_edit};
use windows_reactor::*;

use crate::player::Player;
use crate::timeline::EditSnapshot;
use crate::{App, Message};

const WAVE_H: f64 = 56.0;
const BIN_PX: f64 = 3.0;
/// Pixels either side of an end that grab it.
const GRAB_PX: f64 = 8.0;
const TICK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grab {
    Head,
    Tail,
    Seek,
}

/// What a press at `x` takes hold of, with the ends drawn at `head` and `tail`.
pub(crate) fn grab_at(x: f64, head: f64, tail: f64) -> Grab {
    let (to_head, to_tail) = ((x - head).abs(), (x - tail).abs());
    if to_head <= GRAB_PX && to_head <= to_tail {
        Grab::Head
    } else if to_tail <= GRAB_PX {
        Grab::Tail
    } else {
        Grab::Seek
    }
}

#[derive(Default)]
pub(crate) struct SongTrimmer {
    pub(crate) player: Option<Arc<Player>>,
    /// The song the player holds or is opening.
    path: std::path::PathBuf,
    pub(crate) request: u64,
    playing: bool,
    /// Song second under the playhead.
    position: f64,
    /// The press in progress, the project before it and the width it was pressed on.
    drag: Option<(Grab, EditSnapshot, f64)>,
    timer: Option<ComponentTimer>,
}

impl SongTrimmer {
    /// Silences the song and lets the file go.
    pub(crate) fn close(&mut self) {
        *self = Self {
            request: self.request.wrapping_add(1),
            ..Self::default()
        };
    }
}

impl App {
    fn trimmed_song(&self) -> Option<&MusicRef> {
        self.project
            .music
            .as_ref()
            .filter(|music| music.duration > 0.0 && music.duration.is_finite())
    }

    /// Where the playhead is shown: inside the kept part until the user clicks elsewhere.
    fn song_position(&self, music: &MusicRef) -> f64 {
        if self.song_trimmer.path == music.path {
            self.song_trimmer.position.clamp(0.0, music.duration)
        } else {
            music.effective_offset()
        }
    }

    pub(crate) fn song_play_pause(&mut self, context: &ComponentContext<Self>) {
        let Some(music) = self.trimmed_song().cloned() else {
            return;
        };
        if self.song_trimmer.playing {
            if let Some(player) = &self.song_trimmer.player {
                player.pause();
            }
            self.song_trimmer.playing = false;
            self.song_trimmer.timer = None;
            return;
        }
        let end = music.effective_end(music.duration);
        let mut from = self.song_position(&music);
        // Play starts over once the end was reached.
        if from >= end - 0.05 {
            from = music.effective_offset();
        }
        self.song_trimmer.position = from;
        self.song_trimmer.playing = true;
        match &self.song_trimmer.player {
            Some(player) if self.song_trimmer.path == music.path => {
                player.seek(from);
                self.start_song(context);
            }
            _ => {
                self.song_trimmer.player = None;
                self.song_trimmer.path = music.path.clone();
                self.song_trimmer.request = self.song_trimmer.request.wrapping_add(1);
                let request = self.song_trimmer.request;
                let completion = context.completion();
                thread::spawn(move || {
                    let player = Player::open_audio(&music.path, from).ok().map(Arc::new);
                    let _ = completion.complete(Message::SongPlayerReady {
                        request,
                        player,
                    });
                });
            }
        }
    }

    fn start_song(&mut self, context: &ComponentContext<Self>) {
        if let Some(player) = &self.song_trimmer.player {
            player.set_volume(
                self.project.export.effective_music_level(),
                self.project.export.music_muted,
                self.volume.gain(),
            );
            player.play();
        }
        self.song_trimmer.timer = Some(context.set_timeout(TICK, Message::SongTick));
    }

    pub(crate) fn on_song_player(
        &mut self,
        request: u64,
        player: Option<Arc<Player>>,
        context: &ComponentContext<Self>,
    ) {
        if self.song_trimmer.request != request {
            return;
        }
        match player {
            Some(player) => {
                self.song_trimmer.player = Some(player);
                if self.song_trimmer.playing {
                    self.start_song(context);
                }
            }
            None => self.song_trimmer.close(),
        }
    }

    pub(crate) fn on_song_tick(&mut self, context: &ComponentContext<Self>) {
        let Some(music) = self.trimmed_song().cloned() else {
            self.song_trimmer.close();
            return;
        };
        if self.song_trimmer.path != music.path {
            self.song_trimmer.close();
            return;
        }
        let (true, Some(player)) = (self.song_trimmer.playing, &self.song_trimmer.player) else {
            return;
        };
        let end = music.effective_end(music.duration);
        let position = player.position();
        self.song_trimmer.position = position.min(end);
        if position >= end {
            player.pause();
            self.song_trimmer.playing = false;
            self.song_trimmer.timer = None;
        } else {
            self.song_trimmer.timer = Some(context.set_timeout(TICK, Message::SongTick));
        }
    }

    pub(crate) fn on_song_press(&mut self, x: f64, width: f64) {
        let Some(music) = self.trimmed_song() else {
            return;
        };
        let px = width / music.duration;
        let grab = grab_at(
            x,
            music.effective_offset() * px,
            music.effective_end(music.duration) * px,
        );
        let before = self.edit_snapshot();
        self.song_trimmer.drag = Some((grab, before, width));
        self.on_song_moved(x);
    }

    pub(crate) fn on_song_moved(&mut self, x: f64) {
        let Some((grab, _, width)) = self.song_trimmer.drag.as_ref() else {
            return;
        };
        let (grab, width) = (*grab, *width);
        let Some(music) = self.trimmed_song() else {
            return;
        };
        let at = (x / width).clamp(0.0, 1.0) * music.duration;
        let path = music.path.clone();
        match grab {
            Grab::Head => {
                timeline_edit::set_song_start(&mut self.project, at);
            }
            Grab::Tail => {
                timeline_edit::set_song_end(&mut self.project, at);
            }
            Grab::Seek => {
                if self.song_trimmer.path != path {
                    self.song_trimmer.close();
                    self.song_trimmer.path = path;
                }
                self.song_trimmer.position = at;
                if let Some(player) = &self.song_trimmer.player {
                    player.seek(at);
                }
            }
        }
    }

    pub(crate) fn on_song_release(&mut self, context: &ComponentContext<Self>) {
        let Some((_, before, _)) = self.song_trimmer.drag.take() else {
            return;
        };
        if self.project.music != before.music {
            self.record_history(before);
            self.invalidate_timeline_playback(context);
            self.schedule_media_refresh(context);
            self.after_project_change(context);
        }
    }

    /// Puts the song back as it was at the press. False without a drag.
    pub(crate) fn cancel_song_drag(&mut self) -> bool {
        let Some((_, before, _)) = self.song_trimmer.drag.take() else {
            return false;
        };
        self.project.music = before.music;
        true
    }

    pub(crate) fn song_dragging(&self) -> bool {
        self.song_trimmer.drag.is_some()
    }

    /// The trimmer, `width` wide; nothing without a song of known length.
    pub(crate) fn song_trimmer(&self, width: f64, context: &mut ViewContext<Self>) -> Option<View> {
        let music = self.trimmed_song()?;
        let duration = music.duration;
        let start = music.effective_offset();
        let end = music.effective_end(duration);
        let px = width / duration;
        let (head, tail) = (start * px, end * px);
        let mut layers: Vec<View> = vec![
            Rectangle::new()
                .fill(ThemeBrush::Accent)
                .opacity(0.35)
                .width((tail - head).max(1.0))
                .height(WAVE_H)
                .canvas_left(head)
                .canvas_top(0.0)
                .into(),
        ];
        // Peaks come from the background preparation; until then the box stays plain.
        if let Some(peaks) = self.prepared.get(&music.path).and_then(|song| {
            let bins = (width / BIN_PX).floor().clamp(1.0, 2000.0) as u16;
            song.wave_bins(0.0, duration, bins)
        }) {
            layers.push(
                Rectangle::new()
                    .fill(ThemeBrush::PrimaryText)
                    .opacity(0.5)
                    .width(width)
                    .height(1.0)
                    .canvas_top(WAVE_H / 2.0 - 0.5)
                    .into(),
            );
            let slot = width / peaks.len() as f64;
            let loudest = peaks.iter().copied().fold(0.0_f32, f32::max).max(1e-4);
            for (index, peak) in peaks.iter().enumerate() {
                // As on the timeline: silence is the flat line, anything audible stands above it.
                if *peak <= 1.0 / 32768.0 {
                    continue;
                }
                let height = (f64::from(peak / loudest) * (WAVE_H - 8.0)).max(3.0);
                let left = index as f64 * slot;
                let kept = left >= head - slot && left <= tail;
                layers.push(
                    Rectangle::new()
                        .fill(ThemeBrush::PrimaryText)
                        .opacity(if kept { 0.8 } else { 0.25 })
                        .width((slot - 1.0).max(1.0))
                        .height(height)
                        .canvas_left(left)
                        .canvas_top((WAVE_H - height) / 2.0)
                        .into(),
                );
            }
        }
        let line = |x: f64, w: f64, fill: Color| -> View {
            Rectangle::new()
                .fill(fill)
                .width(w)
                .height(WAVE_H)
                .canvas_left(x.clamp(0.0, (width - w).max(0.0)))
                .canvas_top(0.0)
                .into()
        };
        let green = Color::rgb(0x3d, 0xd6, 0x68);
        layers.push(line(head, 2.0, green));
        layers.push(line(tail - 2.0, 2.0, green));
        layers.push(line(
            self.song_position(music) * px,
            1.0,
            Color::rgb(0xff, 0xff, 0xff),
        ));
        // Cursor areas must be inside the element that takes the input, or they are never hit.
        let zone = |left: f64, wide: f64, cursor| -> View {
            Border::new()
                .width(wide)
                .height(WAVE_H)
                .background(Color::transparent())
                .pointer_cursor(cursor)
                .canvas_left(left)
                .canvas_top(0.0)
                .into()
        };
        layers.push(zone(0.0, width, InputSystemCursorShape::Hand));
        for edge in [head, tail] {
            let left = (edge - GRAB_PX).max(0.0);
            layers.push(zone(
                left,
                (edge + GRAB_PX).min(width) - left,
                InputSystemCursorShape::SizeWestEast,
            ));
        }

        let send: Callback<Message> = context.callback(|message: Message| message);
        let (press, moved, release, lost) = (
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
        );
        let wave = Border::new()
            .width(width)
            .height(WAVE_H)
            .horizontal_alignment(HorizontalAlignment::Left)
            .corner_radius(4.0)
            .background(ThemeBrush::CardBackground)
            .capture_pointer_on_press(true)
            .automation_name("Song trim")
            .on_pointer_pressed(Callback::new(move |event: PointerEventInfo| {
                if event.is_left_button_pressed {
                    press.press_song(event.x);
                    send.call(Message::SongPress { x: event.x, width });
                }
            }))
            .on_pointer_moved(Callback::new(move |event: PointerEventInfo| {
                moved.moved_song(event.x);
            }))
            .on_pointer_released(Callback::new(move |_: PointerEventInfo| {
                release.release(None)
            }))
            .on_pointer_capture_lost(Callback::new(move |()| lost.release(None)))
            .content(Canvas::new().children(layers));

        let time = |seconds: f64| {
            TextBlock::new()
                .text(format_clock_precise(seconds))
                .font_size(12.0)
                .font_family("Consolas")
                .vertical_alignment(VerticalAlignment::Center)
        };
        let play = Button::new()
            .style(ButtonStyle::Subtle)
            .content(
                FontIcon::new()
                    .glyph(if self.song_trimmer.playing {
                        "\u{E769}"
                    } else {
                        "\u{E768}"
                    })
                    .font_size(14.0),
            )
            .automation_name(if self.song_trimmer.playing {
                "Pause song"
            } else {
                "Play song"
            })
            .on_click(context.callback(|()| Message::SongPlayPause));
        let times = Grid::new()
            .width(width)
            .horizontal_alignment(HorizontalAlignment::Left)
            .columns([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
            ])
            .column_spacing(8.0)
            .children((
                play.grid_column(0),
                time(start).grid_column(1),
                time(end - start)
                    .opacity(0.72)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .grid_column(3),
                time(end).grid_column(5),
            ));
        Some(
            StackPanel::new()
                .spacing(4.0)
                .children((wave, times))
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_grab_the_nearer_end_else_seek() {
        assert_eq!(grab_at(3.0, 0.0, 300.0), Grab::Head);
        assert_eq!(grab_at(296.0, 0.0, 300.0), Grab::Tail);
        assert_eq!(grab_at(150.0, 0.0, 300.0), Grab::Seek);
        assert_eq!(grab_at(106.0, 100.0, 108.0), Grab::Tail);
    }
}
