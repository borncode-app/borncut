//! Under the preview, as in Resolve: a scrub bar over the whole montage and the transport.

use borncut_core::timeline_edit::TimelineLayout;
use windows_reactor::*;

use crate::{App, Message};

/// Height of the scrub bar and width of its playhead's head.
pub(crate) const BAR_H: f64 = 14.0;
pub(crate) const HEAD_W: f64 = 8.0;

/// The montage time under `x` on a bar `width` wide: the head's centre follows the pointer.
pub(crate) fn time_at(x: f64, width: f64, total: f64) -> f64 {
    let travel = (width - HEAD_W).max(1.0);
    ((x - HEAD_W / 2.0) / travel).clamp(0.0, 1.0) * total
}

impl App {
    /// Width of the editor's centre column inside its card, which the scrub bar fills.
    pub(crate) fn preview_width(&self) -> f64 {
        let panel = self.panel.column_width(self.client_size.0);
        (self.client_size.0 - 40.0 - panel - crate::panel::GRIP_W - 4.0 - 20.0).max(200.0)
    }

    pub(crate) fn scrub_to(&mut self, x: f64, context: &ComponentContext<Self>) {
        let Some(width) = self.scrubbing else {
            return;
        };
        let total = TimelineLayout::from_project(&self.project).duration();
        if total <= 0.0 {
            return;
        }
        self.timeline.playhead = time_at(x, width, total);
        self.timeline_preview_at_time(self.timeline.playhead, context);
        self.schedule_media_refresh(context);
    }

    fn scrub_bar(&self, total: f64, context: &mut ViewContext<Self>) -> View {
        let width = self.preview_width();
        let playhead = self.timeline.playhead_clamped(total);
        let at = if total > 0.0 {
            playhead / total * (width - HEAD_W).max(0.0)
        } else {
            0.0
        };
        let layers: Vec<View> = vec![
            Rectangle::new()
                .fill(ThemeBrush::PrimaryText)
                .opacity(0.2)
                .width(width)
                .height(4.0)
                .radius_x(2.0)
                .radius_y(2.0)
                .canvas_top((BAR_H - 4.0) / 2.0)
                .into(),
            // While playing, the playhead's own layer draws the head.
            Rectangle::new()
                .fill(Color::rgb(0xff, 0x45, 0x3a))
                .opacity(if self.playhead_layer_live() { 0.0 } else { 1.0 })
                .width(HEAD_W)
                .height(BAR_H)
                .radius_x(3.0)
                .radius_y(3.0)
                .canvas_left(at)
                .into(),
        ];
        let send: Callback<Message> = context.callback(|message: Message| message);
        let (press, moved, release, lost) = (
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
        );
        let input = Border::new()
            .width(width)
            .height(BAR_H)
            .background(Color::transparent())
            .capture_pointer_on_press(true)
            .pointer_cursor(InputSystemCursorShape::Hand)
            .automation_name("Scrub bar")
            .on_pointer_pressed(Callback::new(move |event: PointerEventInfo| {
                if event.is_left_button_pressed {
                    press.press_scrub(event.x);
                    send.call(Message::ScrubPress { x: event.x, width });
                }
            }))
            .on_pointer_moved(Callback::new(move |event: PointerEventInfo| {
                moved.moved_scrub(event.x);
            }))
            .on_pointer_released(Callback::new(move |_: PointerEventInfo| {
                release.release(None)
            }))
            .on_pointer_capture_lost(Callback::new(move |()| lost.release(None)))
            .content(Canvas::new().width(width).height(BAR_H).children(layers));
        Grid::new()
            .width(width)
            .height(BAR_H)
            .children((
                input,
                Grid::new()
                    .element_ref(self.playhead.host(0))
                    .width(1.0)
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .is_hit_test_visible(false),
            ))
            .into()
    }

    /// The scrub bar with the transport centred under it.
    pub(crate) fn transport(&self, context: &mut ViewContext<Self>) -> View {
        let layout = TimelineLayout::from_project(&self.project);
        let can_play = self.ffmpeg.is_some() && !layout.clips.is_empty();
        let playing = self.playback.playing;
        let button = |glyph: &'static str,
                      name: &'static str,
                      enabled: bool,
                      on: bool,
                      message: fn() -> Message,
                      context: &mut ViewContext<Self>|
         -> View {
            Button::new()
                .style(ButtonStyle::Subtle)
                .width(36.0)
                .height(30.0)
                .min_width(36.0)
                .min_height(30.0)
                .padding(Thickness::uniform(0.0))
                .is_enabled(enabled)
                .content(
                    StackPanel::new().spacing(2.0).children((
                        FontIcon::new()
                            .glyph(glyph)
                            .font_size(14.0)
                            .horizontal_alignment(HorizontalAlignment::Center),
                        // Marks a toggle that is on.
                        Border::new()
                            .width(16.0)
                            .height(2.0)
                            .background(ThemeBrush::Accent)
                            .opacity(if on { 1.0 } else { 0.0 })
                            .horizontal_alignment(HorizontalAlignment::Center),
                    )),
                )
                .automation_name(name)
                .on_click(context.callback(move |()| message()))
                .tooltip(name)
        };
        let buttons: Vec<View> = vec![
            button(
                "\u{E892}",
                "Previous cut",
                can_play,
                false,
                || Message::TimelinePrevCut,
                context,
            ),
            button(
                "\u{E76B}",
                "Previous frame",
                can_play,
                false,
                || Message::TimelineStepFrame(-1),
                context,
            ),
            button(
                if playing { "\u{E769}" } else { "\u{E768}" },
                if playing {
                    "Pause montage"
                } else {
                    "Play montage"
                },
                can_play,
                false,
                || Message::TimelinePlayPause,
                context,
            ),
            button(
                "\u{E76C}",
                "Next frame",
                can_play,
                false,
                || Message::TimelineStepFrame(1),
                context,
            ),
            button(
                "\u{E893}",
                "Next cut",
                can_play,
                false,
                || Message::TimelineNextCut,
                context,
            ),
            button(
                "\u{E8EE}",
                if self.looping { "Loop, on" } else { "Loop" },
                can_play,
                self.looping,
                || Message::ToggleLoop,
                context,
            ),
        ];
        // Audio problems (no output device, or a song that can't be read).
        let audio = match self.audio_notice {
            Some(borncut_playback::AudioNotice::NoOutput) => "No audio output",
            Some(borncut_playback::AudioNotice::SongUnreadable) => "Song audio unavailable",
            None => "",
        };
        // The buttons stay centred; the volume takes what is left beside them.
        let slider = ((self.preview_width() - 236.0) / 2.0 - 30.0).clamp(40.0, 90.0);
        let row = Grid::new().children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(4.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .children(buttons),
            TextBlock::new()
                .text(audio)
                .font_size(12.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .vertical_alignment(VerticalAlignment::Center)
                .is_hit_test_visible(false),
            self.volume_control(slider, context),
        ));
        StackPanel::new()
            .spacing(4.0)
            .children((self.scrub_bar(layout.duration(), context), row))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scrub_bar_reaches_both_ends() {
        assert_eq!(time_at(0.0, 808.0, 60.0), 0.0);
        assert_eq!(time_at(808.0, 808.0, 60.0), 60.0);
        assert_eq!(time_at(404.0, 808.0, 60.0), 30.0);
    }
}
