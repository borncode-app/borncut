//! Shot timing: how long a shot runs before its first event and after its last one. Kept for the
//! whole app and used for every clip imported from then on; the open project changes only on
//! "Apply to this project".

use std::collections::HashSet;

use borncut_core::model::Project;
use borncut_core::padding::{MAX_PADDING, PADDING_STEP, Timing, retime};
use borncut_core::{read_setting_number, write_setting_numbers};
use windows_reactor::*;

use crate::{App, Message};

const BEFORE_KEY: &str = "shot_before";
const AFTER_KEY: &str = "shot_after";

#[derive(Default)]
pub(crate) struct TimingState {
    pub(crate) value: Timing,
    pub(crate) open: bool,
}

impl TimingState {
    pub(crate) fn load() -> Self {
        let read = |key| read_setting_number(key).unwrap_or(f64::NAN);
        Self {
            value: Timing::new(read(BEFORE_KEY), read(AFTER_KEY)),
            open: false,
        }
    }

    pub(crate) fn save(&self) {
        let _ = write_setting_numbers(&[
            (BEFORE_KEY, self.value.before),
            (AFTER_KEY, self.value.after),
        ]);
    }

    /// Gives the shots an analysis just added their length.
    pub(crate) fn pad_new(&self, before: &Project, done: &mut Project) {
        let new: HashSet<String> = done
            .shots
            .iter()
            .filter(|shot| before.shot(&shot.id).is_none())
            .map(|shot| shot.id.clone())
            .collect();
        retime(done, self.value, Some(&new));
    }
}

impl App {
    pub(crate) fn open_timing(&mut self) {
        self.timing.open = true;
    }

    pub(crate) fn close_timing(&mut self, apply: bool, context: &ComponentContext<Self>) {
        self.timing.open = false;
        self.timing.save();
        if !apply || self.clips_locked() {
            return;
        }
        let before = self.edit_snapshot();
        if retime(&mut self.project, self.timing.value, None).changed == 0 {
            return;
        }
        self.record_history(before);
        self.invalidate_timeline_playback(context);
        self.timeline_clamp_playhead();
        self.schedule_media_refresh(context);
        self.after_project_change(context);
    }

    pub(crate) fn timing_button(&self, context: &mut ViewContext<Self>) -> View {
        Button::new()
            .style(ButtonStyle::Subtle)
            .width(36.0)
            .min_width(36.0)
            .height(32.0)
            .padding(Thickness::uniform(0.0))
            .content(FontIcon::new().glyph("\u{E713}").font_size(16.0))
            .automation_name("Shot timing")
            .on_click(context.callback(|()| Message::TimingOpen))
            .tooltip("Shot timing")
    }

    pub(crate) fn timing_form(&self, context: &mut ViewContext<Self>) -> View {
        let row = |label: &'static str,
                   value: f64,
                   message: fn(f64) -> Message,
                   context: &mut ViewContext<Self>|
         -> View {
            let name = format!("{label}, seconds");
            StackPanel::new()
                .spacing(2.0)
                .children((
                    TextBlock::new().text(label).font_size(14.0),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(12.0)
                        .children((
                            Slider::new()
                                .minimum(0.0)
                                .maximum(MAX_PADDING)
                                .step_frequency(PADDING_STEP)
                                .value(value)
                                .width(240.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .automation_name(label)
                                .on_value_changed(context.callback(message)),
                            NumberBox::new()
                                .minimum(0.0)
                                .maximum(MAX_PADDING)
                                .small_change(PADDING_STEP)
                                .value(value)
                                .width(90.0)
                                .automation_name(name)
                                .on_value_changed(context.callback(move |typed: Option<f64>| {
                                    message(typed.unwrap_or(f64::NAN))
                                })),
                            TextBlock::new()
                                .text("s")
                                .font_size(14.0)
                                .vertical_alignment(VerticalAlignment::Center),
                        )),
                ))
                .into()
        };
        let value = self.timing.value;
        StackPanel::new()
            .spacing(12.0)
            .children((
                row("Before shot", value.before, Message::TimingBefore, context),
                row("After shot", value.after, Message::TimingAfter, context),
                Button::new()
                    .content("Reset")
                    .is_enabled(value != Timing::default())
                    .on_click(context.callback(|()| Message::TimingReset)),
            ))
            .into()
    }
}
