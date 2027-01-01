//! Preview volume: how loud the app plays. An app setting, never part of the project or of an
//! export; the Game and Song levels in the timeline are.

use std::cell::Cell;

use borncut_core::{read_setting_number, write_setting_numbers};
use windows_reactor::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};

use crate::{App, Message};

const LEVEL_KEY: &str = "preview_volume";
const MUTED_KEY: &str = "preview_muted";
/// One wheel notch over the slider.
pub(crate) const STEP: i32 = 5;

thread_local! {
    /// The pointer is over the slider or its button, for the wheel hook.
    static HOVERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn hovered() -> bool {
    HOVERED.get()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Volume {
    pub(crate) level: u8,
    pub(crate) muted: bool,
    /// The last level above zero, which unmuting a slider left at 0 returns to.
    before: u8,
    /// Changed since it was last saved.
    pub(crate) unsaved: bool,
}

impl Volume {
    /// The stored values; anything missing or unreadable means full volume, not muted.
    pub(crate) fn from_stored(level: Option<f64>, muted: Option<f64>) -> Self {
        let level = level
            .filter(|level| level.is_finite())
            .map_or(100, |level| level.round().clamp(0.0, 100.0) as u8);
        Self {
            level,
            muted: muted == Some(1.0),
            before: if level == 0 { 100 } else { level },
            unsaved: false,
        }
    }

    pub(crate) fn load() -> Self {
        Self::from_stored(
            read_setting_number(LEVEL_KEY),
            read_setting_number(MUTED_KEY),
        )
    }

    pub(crate) fn save(&mut self) {
        // Best effort: losing it costs one drag.
        let _ = write_setting_numbers(&[
            (LEVEL_KEY, f64::from(self.level)),
            (MUTED_KEY, f64::from(u8::from(self.muted))),
        ]);
        self.unsaved = false;
    }

    /// The factor on everything the app plays.
    pub(crate) fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            f32::from(self.level) / 100.0
        }
    }

    /// The slider or wheel: moving it ends a mute.
    pub(crate) fn set(&mut self, level: f64) -> bool {
        if !level.is_finite() {
            return false;
        }
        let level = level.round().clamp(0.0, 100.0) as u8;
        if level == self.level {
            return false;
        }
        self.level = level;
        self.muted = false;
        if level > 0 {
            self.before = level;
        }
        self.unsaved = true;
        true
    }

    /// The speaker button.
    pub(crate) fn toggle(&mut self) {
        if self.muted || self.level == 0 {
            if self.level == 0 {
                self.level = self.before;
            }
            self.muted = false;
        } else {
            self.muted = true;
        }
        self.unsaved = true;
    }

    fn glyph(&self) -> &'static str {
        match self.gain() {
            0.0 => "\u{E74F}",
            gain if gain < 0.5 => "\u{E993}",
            _ => "\u{E767}",
        }
    }
}

impl App {
    /// Gives the new volume to everything that can be playing.
    pub(crate) fn apply_preview_volume(&mut self) {
        let gain = self.volume.gain();
        self.preview.set_volume(gain, self.project.export.game_level);
        if let Some(player) = &self.song_trimmer.player {
            player.set_volume(
                self.project.export.effective_music_level(),
                self.project.export.music_muted,
                gain,
            );
        }
    }

    /// Saves once the drag that changed the volume is over.
    pub(crate) fn save_volume_when_released(&mut self) {
        if self.volume.unsaved && unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) } >= 0 {
            self.volume.save();
        }
    }

    /// Speaker button and slider, `width` wide, for the right end of the transport row.
    pub(crate) fn volume_control(&self, width: f64, context: &mut ViewContext<Self>) -> View {
        let button = Button::new()
            .style(ButtonStyle::Subtle)
            .width(24.0)
            .height(24.0)
            .min_width(24.0)
            .min_height(24.0)
            .padding(Thickness::uniform(0.0))
            .vertical_alignment(VerticalAlignment::Center)
            .automation_name("Mute preview")
            .content(FontIcon::new().glyph(self.volume.glyph()).font_size(14.0))
            .on_click(context.callback(|()| Message::PreviewMute))
            .tooltip("Mute preview");
        let slider = Slider::new()
            .minimum(0.0)
            .maximum(100.0)
            .step_frequency(1.0)
            .value(f64::from(self.volume.level))
            .width(width)
            .min_width(width)
            .vertical_alignment(VerticalAlignment::Center)
            .automation_name("Preview volume")
            .on_value_changed(context.callback(Message::PreviewVolume))
            .tooltip("Preview volume");
        let slider = Border::new()
            .on_got_focus(context.callback(|_: FocusEventInfo| Message::SliderFocus(true)))
            .on_lost_focus(context.callback(|_: FocusEventInfo| Message::SliderFocus(false)))
            .content(slider);
        let children: Vec<View> = vec![button, slider.into()];
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Right)
            .background(Color::transparent())
            .on_pointer_entered(Callback::new(|_: PointerEventInfo| HOVERED.set(true)))
            .on_pointer_exited(Callback::new(|_: PointerEventInfo| HOVERED.set(false)))
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(2.0)
                    .children(children),
            )
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_or_missing_settings_mean_full_volume() {
        let full = Volume::from_stored(None, None);
        assert_eq!((full.level, full.muted, full.gain()), (100, false, 1.0));
        assert_eq!(Volume::from_stored(Some(f64::NAN), Some(7.0)), full);
        assert_eq!(Volume::from_stored(Some(900.0), None).level, 100);
        assert_eq!(Volume::from_stored(Some(-3.0), None).level, 0);
        let stored = Volume::from_stored(Some(40.0), Some(1.0));
        assert_eq!((stored.level, stored.muted, stored.gain()), (40, true, 0.0));
    }

    #[test]
    fn mute_returns_to_the_former_level() {
        let mut volume = Volume::from_stored(Some(40.0), None);
        volume.toggle();
        assert_eq!((volume.gain(), volume.level), (0.0, 40));
        volume.toggle();
        assert_eq!(volume.gain(), 0.4);
        // Dragged down to zero, the button brings the last audible level back.
        assert!(volume.set(12.0) && volume.set(0.0));
        volume.toggle();
        assert_eq!(volume.level, 12);
        // Moving the slider ends a mute.
        volume.toggle();
        assert!(volume.set(55.0));
        assert_eq!((volume.muted, volume.gain()), (false, 0.55));
        assert!(!volume.set(f64::INFINITY));
    }
}
