//! The editor's left panel: the Clips, Shots and Song tabs, its width, and whether it is open.

use borncut_core::{read_setting_number, write_setting_numbers};
use windows_reactor::*;

use crate::{App, Message};

pub(crate) const PANEL_MIN: f64 = 280.0;
pub(crate) const PANEL_MAX: f64 = 600.0;
const PANEL_DEFAULT: f64 = 340.0;
/// The preview keeps at least this much beside the panel.
const PREVIEW_MIN: f64 = 500.0;
/// The panel while it is closed: its tabs, stacked.
const RAIL_W: f64 = 60.0;
pub(crate) const GRIP_W: f64 = 8.0;

const TAB_KEY: &str = "panel_tab";
const OPEN_KEY: &str = "panel_open";
const WIDTH_KEY: &str = "panel_width";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Panel {
    #[default]
    Clips,
    Shots,
    Song,
}

impl Panel {
    pub(crate) const ALL: [Self; 3] = [Self::Clips, Self::Shots, Self::Song];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Clips => "Clips",
            Self::Shots => "Shots",
            Self::Song => "Song",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PanelState {
    pub tab: Panel,
    pub open: bool,
    /// The width the user chose; a narrow window shows less without forgetting it.
    pub width: f64,
    /// The edge drag in progress: window x and width at the press.
    drag: Option<(f64, f64)>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            tab: Panel::Clips,
            open: true,
            width: PANEL_DEFAULT,
            drag: None,
        }
    }
}

impl PanelState {
    pub(crate) fn from_numbers(tab: Option<f64>, open: Option<f64>, width: Option<f64>) -> Self {
        let default = Self::default();
        Self {
            tab: tab
                .and_then(|tab| Panel::ALL.get(tab as usize).copied())
                .unwrap_or(default.tab),
            open: open.is_none_or(|open| open != 0.0),
            width: width
                .filter(|width| width.is_finite())
                .map_or(default.width, |width| width.clamp(PANEL_MIN, PANEL_MAX)),
            drag: None,
        }
    }

    pub(crate) fn numbers(&self) -> [(&'static str, f64); 3] {
        let tab = Panel::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        [
            (TAB_KEY, tab as f64),
            (OPEN_KEY, if self.open { 1.0 } else { 0.0 }),
            (WIDTH_KEY, self.width),
        ]
    }

    pub(crate) fn load() -> Self {
        Self::from_numbers(
            read_setting_number(TAB_KEY),
            read_setting_number(OPEN_KEY),
            read_setting_number(WIDTH_KEY),
        )
    }

    fn save(&self) {
        // Best effort: losing the panel layout costs one click.
        let _ = write_setting_numbers(&self.numbers());
    }

    /// The open tab's button closes the panel; any other opens it on that tab.
    pub(crate) fn toggle(&mut self, tab: Panel) {
        if self.open && self.tab == tab {
            self.open = false;
        } else {
            self.show(tab);
        }
    }

    pub(crate) fn show(&mut self, tab: Panel) {
        self.tab = tab;
        self.open = true;
    }

    pub(crate) fn is_showing(&self, tab: Panel) -> bool {
        self.open && self.tab == tab
    }

    /// The panel's width in a window `client_w` wide.
    pub(crate) fn shown_width(&self, client_w: f64) -> f64 {
        let room = (client_w - 40.0 - GRIP_W - PREVIEW_MIN).clamp(PANEL_MIN, PANEL_MAX);
        self.width.min(room).round()
    }

    pub(crate) fn column_width(&self, client_w: f64) -> f64 {
        if self.open {
            self.shown_width(client_w)
        } else {
            RAIL_W
        }
    }

    pub(crate) fn press(&mut self, window_x: f64, client_w: f64) {
        self.drag = Some((window_x, self.shown_width(client_w)));
    }

    pub(crate) fn moved(&mut self, window_x: f64) {
        if let Some((from, width)) = self.drag {
            self.width = (width + window_x - from).clamp(PANEL_MIN, PANEL_MAX);
        }
    }

    pub(crate) fn release(&mut self) {
        if self.drag.take().is_some() {
            self.save();
        }
    }
}

impl App {
    pub(crate) fn press_panel_tab(&mut self, tab: Panel) {
        self.panel.toggle(tab);
        if !self.panel.is_showing(Panel::Song) {
            self.song_trimmer.close();
        }
        if !self.panel.is_showing(Panel::Clips) {
            self.selected_files.clear();
            self.files_anchor = None;
        }
        if !self.panel.is_showing(Panel::Shots) {
            self.selected_shots.clear();
            self.shots_anchor = None;
        } else if self.selected_shots.is_empty()
            && let Some(id) = self.selected_shot.clone()
            && self.visible_shots().any(|shot| shot.id == id)
        {
            self.selected_shots.push(id);
        }
        self.last_list = if self.panel.is_showing(Panel::Clips) {
            Some(crate::selection::ListKind::Clips)
        } else if self.panel.is_showing(Panel::Shots) {
            Some(crate::selection::ListKind::Shots)
        } else {
            None
        };
        self.panel.save();
    }

    pub(crate) fn show_panel(&mut self, tab: Panel) {
        if !self.panel.is_showing(tab) {
            self.press_panel_tab(tab);
        }
    }

    fn panel_tab(&self, tab: Panel, context: &mut ViewContext<Self>) -> View {
        let active = self.panel.is_showing(tab);
        Button::new()
            .style(ButtonStyle::Subtle)
            .min_width(0.0)
            .padding(Thickness::xy(10.0, 4.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .automation_name(if active {
                format!("{} tab, selected", tab.label())
            } else {
                format!("{} tab", tab.label())
            })
            .content(
                StackPanel::new().spacing(3.0).children((
                    TextBlock::new()
                        .text(tab.label())
                        .font_size(13.0)
                        .font_weight(if active {
                            FontWeight::SEMI_BOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .horizontal_alignment(HorizontalAlignment::Center),
                    Border::new()
                        .height(2.0)
                        .width(24.0)
                        .corner_radius(1.0)
                        .background(ThemeBrush::Accent)
                        .opacity(if active { 1.0 } else { 0.0 })
                        .horizontal_alignment(HorizontalAlignment::Center),
                )),
            )
            .on_click(context.callback(move |()| Message::PanelTab(tab)))
            .into()
    }

    /// The tabs over the chosen panel, or only the tabs while it is closed.
    pub(crate) fn panel_view(&self, context: &mut ViewContext<Self>) -> View {
        let tabs: Vec<View> = Panel::ALL
            .into_iter()
            .map(|tab| self.panel_tab(tab, context))
            .collect();
        let tabs = StackPanel::new()
            .orientation(if self.panel.open {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            })
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Top)
            .children(tabs);
        let body: View = if !self.panel.open {
            Border::new().into()
        } else {
            match self.panel.tab {
                Panel::Clips => self.clips_panel(context),
                Panel::Shots => {
                    crate::timed_view(&self.trace, "shots_page_us", || self.shot_list(context))
                }
                Panel::Song => ScrollViewer::new()
                    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                    .content(self.song_panel(self.panel.shown_width(self.client_size.0), context))
                    .into(),
            }
        };
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR])
            .row_spacing(8.0)
            .children((tabs, Border::new().grid_row(1).content(body)))
            .into()
    }

    /// The panel's right edge, which drags its width.
    pub(crate) fn panel_grip(&self, context: &mut ViewContext<Self>) -> View {
        if !self.panel.open {
            return Border::new().into();
        }
        let send: Callback<Message> = context.callback(|message: Message| message);
        let (press, moved, release, lost) = (
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
            self.pointer.clone(),
        );
        Border::new()
            .background(Color::transparent())
            .capture_pointer_on_press(true)
            .pointer_cursor(InputSystemCursorShape::SizeWestEast)
            .automation_name("Panel width")
            .on_pointer_pressed(Callback::new(move |event: PointerEventInfo| {
                if event.is_left_button_pressed {
                    press.press_panel(event.window_x);
                    send.call(Message::PanelGripPress(event.window_x));
                }
            }))
            .on_pointer_moved(Callback::new(move |event: PointerEventInfo| {
                moved.moved_panel(event.window_x);
            }))
            .on_pointer_released(Callback::new(move |_: PointerEventInfo| {
                release.release(None)
            }))
            .on_pointer_capture_lost(Callback::new(move |()| lost.release(None)))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_tab_closes_the_panel_and_any_tab_opens_it() {
        let mut state = PanelState::default();
        assert!(state.is_showing(Panel::Clips));
        state.toggle(Panel::Clips);
        assert!(!state.open);
        state.toggle(Panel::Clips);
        assert!(state.is_showing(Panel::Clips));
        state.toggle(Panel::Song);
        assert!(
            state.is_showing(Panel::Song),
            "another tab switches, it does not close"
        );
    }

    #[test]
    fn state_and_width_are_remembered_within_limits() {
        let mut state = PanelState::default();
        state.toggle(Panel::Shots);
        state.press(400.0, 1180.0);
        state.moved(460.0);
        state.toggle(Panel::Shots);
        let [(_, tab), (_, open), (_, width)] = state.numbers();
        let again = PanelState::from_numbers(Some(tab), Some(open), Some(width));
        assert_eq!(
            (again.tab, again.open, again.width),
            (Panel::Shots, false, 400.0)
        );
        let odd = PanelState::from_numbers(Some(9.0), None, Some(f64::NAN));
        assert_eq!(
            (odd.tab, odd.open, odd.width),
            (Panel::Clips, true, PANEL_DEFAULT)
        );
        assert_eq!(
            PanelState::from_numbers(None, None, Some(5000.0)).width,
            PANEL_MAX
        );
    }

    #[test]
    fn a_narrow_window_shows_less_without_forgetting_the_width() {
        let state = PanelState::from_numbers(None, None, Some(600.0));
        assert_eq!(state.shown_width(920.0), 372.0);
        assert_eq!(state.shown_width(1600.0), 600.0);
        assert_eq!(state.width, 600.0);
    }
}
