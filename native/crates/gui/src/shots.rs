//! Shots tab: review list with thumbnails, drag reorder, enable switches, compact preview
//! card and the montage timeline card.

use borncut_core::format_clock_precise;
use borncut_core::model::Shot;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows_reactor::*;

use crate::rows::card_h;
use crate::selection;
use crate::{App, Message, card};

/// How long after a row press the list wrapper still counts the same event as the row's.
const ROW_PRESS_WINDOW: Duration = Duration::from_millis(50);

thread_local! {
    /// Pointer id and time of the last shot row press, so the list wrapper does not
    /// treat the same event (bubbling past the row) as a click on empty space.
    static ROW_PRESS: std::cell::RefCell<Option<(u32, Instant)>> =
        const { std::cell::RefCell::new(None) };
}

/// How long a file's missing state is trusted before the file system is checked again.
const MISSING_TTL: Duration = Duration::from_secs(1);

/// Caches for the shot list: the whole list, one row per shot, and file missing state.
#[derive(Default)]
pub(crate) struct ShotListCache {
    list: Option<(u64, View)>,
    rows: HashMap<String, (u64, DataItem)>,
    missing: Option<(Instant, HashMap<String, bool>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EventFilter {
    All,
    Knock,
    Elimination,
    Assist,
    Fight,
    Manual,
    Starred,
}

impl EventFilter {
    const ALL: [Self; 7] = [
        Self::All,
        Self::Knock,
        Self::Elimination,
        Self::Assist,
        Self::Fight,
        Self::Manual,
        Self::Starred,
    ];
    const LABELS: [&str; 7] = [
        "All events",
        "Knock",
        "Elimination",
        "Assist",
        "Fight",
        "Manual",
        "Starred",
    ];

    fn matches(self, shot: &Shot, has_detector: bool) -> bool {
        use borncut_core::model::ShotKind;
        match self {
            Self::All => true,
            Self::Knock => {
                shot.kind == ShotKind::KnockedDown || (has_detector && shot.kind.has_own_knock())
            }
            Self::Elimination => shot.kind == ShotKind::Eliminated,
            Self::Assist => shot.kind == ShotKind::Assist,
            Self::Fight => shot.kind == ShotKind::Fight,
            Self::Manual => shot.manual,
            Self::Starred => shot.starred,
        }
    }
}

impl App {
    pub(crate) fn visible_shots(&self) -> impl Iterator<Item = &Shot> {
        self.project.shots.iter().filter(|shot| {
            self.project.file(&shot.source).is_some_and(|file| {
                self.project.clip_checked(file)
                    && self
                        .shot_source_filter
                        .as_ref()
                        .is_none_or(|id| id == &shot.source)
                    && self
                        .shot_event_filter
                        .matches(shot, borncut_core::profile::detector_for(file.game).is_some())
            })
        })
    }

    /// The editor: the left panel, the preview, and the timeline under both.
    pub(crate) fn editor_view(&self, context: &mut ViewContext<Self>) -> View {
        self.apply_rows();
        let panel_w = self.panel.column_width(self.client_size.0);
        let grip_w = crate::panel::GRIP_W;
        let top = Grid::new()
            .columns([
                GridLength::Pixel(panel_w),
                GridLength::Pixel(grip_w),
                GridLength::STAR,
            ])
            .column_spacing(2.0)
            .children((
                self.panel_view(context),
                Border::new()
                    .grid_column(1)
                    .content(self.panel_grip(context)),
                Border::new().grid_column(2).content(crate::timed_view(
                    &self.trace,
                    "shot_editor_us",
                    || self.shot_editor(context),
                )),
            ));
        Grid::new()
            .rows([GridLength::STAR, GridLength::Pixel(card_h())])
            .row_spacing(10.0)
            .children((
                top,
                crate::timed_view(&self.trace, "timeline_us", || self.timeline_card(context)),
            ))
            .into()
    }

    /// The shot list builds one row per shot, each with a thumbnail. The playhead and the pointer
    /// rebuild the window often, and thumbnails arrive one at a time, so the whole list and each
    /// row are reused while nothing they show has changed.
    pub(crate) fn shot_list(&self, context: &mut ViewContext<Self>) -> View {
        let mut cache = self.shot_list_cache.borrow_mut();
        let missing = self.missing_files(&mut cache);
        let tracing = self.trace.enabled();
        let row_keys: Vec<u64> = crate::timed_view(&self.trace, "shot_key_us", || {
            self.visible_shots()
                .map(|shot| {
                    let gone = missing.get(shot.source.as_str()).copied().unwrap_or(false);
                    self.shot_row_key(shot, gone)
                })
                .collect()
        });
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            row_keys.hash(&mut hash);
            self.selected_shot.hash(&mut hash);
            self.selected_shots.hash(&mut hash);
            self.dark.hash(&mut hash);
            self.shot_source_filter.hash(&mut hash);
            self.shot_event_filter.hash(&mut hash);
            self.project.shots.len().hash(&mut hash);
            self.clips_locked().hash(&mut hash);
            self.pick.running().hash(&mut hash);
            for file in &self.project.files {
                file.id.hash(&mut hash);
                file.name.hash(&mut hash);
                self.project.clip_checked(file).hash(&mut hash);
            }
            self.project.included_duration().to_bits().hash(&mut hash);
            self.project.included_shots().len().hash(&mut hash);
            hash.finish()
        };
        if let Some((cached, view)) = &cache.list
            && *cached == key
        {
            if tracing {
                self.trace.log("shot_list", "cache=hit");
            }
            return view.clone();
        }
        if tracing {
            self.trace.log(
                "shot_list",
                format!(
                    "cache=miss thumbs={} shots={}",
                    self.thumbs.len(),
                    self.project.shots.len()
                ),
            );
        }
        let items: Vec<DataItem> = self
            .visible_shots()
            .zip(&row_keys)
            .map(|(shot, &row_key)| {
                if let Some((cached, item)) = cache.rows.get(&shot.id)
                    && *cached == row_key
                {
                    return item.clone();
                }
                let gone = missing.get(shot.source.as_str()).copied().unwrap_or(false);
                let item = self.shot_item(shot, gone, context);
                cache.rows.insert(shot.id.clone(), (row_key, item.clone()));
                item
            })
            .collect();
        let live: HashSet<&str> = self
            .project
            .shots
            .iter()
            .map(|shot| shot.id.as_str())
            .collect();
        cache.rows.retain(|id, _| live.contains(id.as_str()));
        let view = self.build_shot_list(items, context);
        cache.list = Some((key, view.clone()));
        view
    }

    /// Missing state per source file id. The file system is checked at most once a second, so
    /// a file that goes missing or comes back shows up in the list within that time.
    pub(crate) fn missing_files(&self, cache: &mut ShotListCache) -> HashMap<String, bool> {
        let fresh = cache
            .missing
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < MISSING_TTL);
        if !fresh {
            let map = self
                .project
                .files
                .iter()
                .map(|file| (file.id.clone(), !file.exists()))
                .collect();
            cache.missing = Some((Instant::now(), map));
        }
        cache
            .missing
            .as_ref()
            .map(|(_, map)| map.clone())
            .unwrap_or_default()
    }

    /// Hash of every input `shot_item` reads for one shot.
    fn shot_row_key(&self, shot: &Shot, missing: bool) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        shot.id.hash(&mut hash);
        shot.source.hash(&mut hash);
        shot.start.to_bits().hash(&mut hash);
        shot.end.to_bits().hash(&mut hash);
        shot.enabled.hash(&mut hash);
        shot.starred.hash(&mut hash);
        shot.kind.label().hash(&mut hash);
        shot.reason.hash(&mut hash);
        self.thumbs.get(&shot.id).hash(&mut hash);
        self.row_game(shot).hash(&mut hash);
        self.row_source(shot).hash(&mut hash);
        self.selected_shots.contains(&shot.id).hash(&mut hash);
        self.row_menu_target
            .borrow()
            .as_ref()
            .is_some_and(|(panel, id)| *panel == crate::panel::Panel::Shots && id == &shot.id)
            .hash(&mut hash);
        missing.hash(&mut hash);
        hash.finish()
    }

    /// The source file name of a shot's row, shortened beside the duration.
    fn row_source(&self, shot: &Shot) -> &str {
        self.project
            .file(&shot.source)
            .map_or("", |file| file.name.as_str())
    }

    /// The game named on a shot's row: only when the shots come from more than one.
    fn row_game(&self, shot: &Shot) -> Option<&'static str> {
        let game = self.project.file(&shot.source)?.game;
        let mixed = self.project.files.iter().any(|file| {
            file.game != game
                && self.project.clip_checked(file)
                && self
                    .project
                    .shots
                    .iter()
                    .any(|other| other.source == file.id)
        });
        mixed.then(|| game.display_name())
    }

    fn build_shot_list(&self, items: Vec<DataItem>, context: &mut ViewContext<Self>) -> View {
        let included = self.project.included_shots().len();
        let duration: f64 = self
            .project
            .included_shots()
            .iter()
            .map(|shot| shot.duration())
            .sum();
        let summary = format!(
            "{} shots, {} included, {}",
            self.project.shots.len(),
            included,
            format_clock_precise(duration)
        );
        let visible: Vec<_> = self.visible_shots().collect();
        let state = crate::clips::selection_state(
            visible.iter().filter(|shot| shot.enabled).count(),
            visible.len(),
        );
        let ids: Vec<_> = visible.iter().map(|shot| shot.id.clone()).collect();
        let select_all = CheckBox::new()
            .content("Select all")
            .automation_name("Select all visible shots")
            .is_checked(state)
            .is_enabled(!visible.is_empty() && !self.clips_locked())
            .on_click(context.callback(move |()| {
                Message::VisibleShotsChecked(ids.clone(), state != Some(true))
            }));
        let files: Vec<_> = self
            .project
            .files
            .iter()
            .filter(|file| self.project.clip_checked(file))
            .collect();
        let sources: Vec<_> = std::iter::once("All clips")
            .chain(files.iter().map(|file| file.name.as_str()))
            .collect();
        let source_index = self
            .shot_source_filter
            .as_ref()
            .and_then(|id| files.iter().position(|file| &file.id == id))
            .map_or(0, |index| index + 1);
        let source_ids: Vec<_> = files.iter().map(|file| file.id.clone()).collect();
        let source = ComboBox::new()
            .items_source(sources)
            .selected_index(Some(source_index))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .automation_name("Source clip")
            .on_selection_changed(context.callback(move |index: Option<usize>| {
                Message::ShotSourceFilter(
                    index
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|index| source_ids.get(index))
                        .cloned(),
                )
            }));
        let event = ComboBox::new()
            .items_source(EventFilter::LABELS)
            .selected_index(
                EventFilter::ALL
                    .iter()
                    .position(|event| *event == self.shot_event_filter),
            )
            .automation_name("Event type")
            .width(108.0)
            .on_selection_changed(context.callback(|index: Option<usize>| {
                Message::ShotEventFilter(
                    index
                        .and_then(|index| EventFilter::ALL.get(index).copied())
                        .unwrap_or(EventFilter::All),
                )
            }));
        let pick = Button::new()
            .style(ButtonStyle::Subtle)
            .content(if self.pick.running() {
                "Cancel pick"
            } else {
                "Pick best"
            })
            .min_width(0.0)
            .padding(Thickness::xy(8.0, 4.0))
            .is_enabled(!self.project.shots.is_empty() && !self.clips_locked())
            .grid_column(1)
            .on_click(context.callback(|()| Message::PickOpen));
        let select_all = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .children((select_all, pick));
        let header = StackPanel::new().spacing(4.0).children((
            TextBlock::new()
                .text(summary)
                .font_size(13.0)
                .opacity(0.72)
                .vertical_alignment(VerticalAlignment::Center)
                .text_trimming(TextTrimming::CharacterEllipsis),
            select_all,
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .column_spacing(4.0)
                .children((
                    crate::keys::control_focus("shot_source", context).content(source),
                    crate::keys::control_focus("shot_event", context)
                        .grid_column(1)
                        .content(event),
                )),
        ));
        let body: View = if visible.is_empty() {
            card(
                StackPanel::new()
                    .spacing(8.0)
                    .margin(Thickness::new(4.0, 24.0, 4.0, 24.0))
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((TextBlock::new()
                        .text("No shots yet")
                        .font_size(15.0)
                        .font_weight(FontWeight::SEMI_BOLD),))
                    .into(),
            )
        } else {
            let reorder = visible.len() == self.project.shots.len();
            let send: Callback<Message> = context.callback(|message: Message| message);
            let list: View = ListView::new()
                .selection_mode(ListViewSelectionMode::None)
                .can_drag_items(reorder)
                .can_reorder_items(reorder)
                .allow_drop(reorder)
                .items(items)
                .automation_name("Shots")
                .on_reordered(context.callback(|keys: Vec<Key>| {
                    Message::ShotsReordered(
                        keys.iter()
                            .filter_map(|key| key.as_str().map(str::to_string))
                            .collect(),
                    )
                }))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .into();
            // A click on empty space below the rows clears the selection.
            Border::new()
                .background(Color::transparent())
                .on_pointer_pressed(RoutedCallback::new(move |event: PointerEventInfo| {
                    if !event.is_left_button_pressed {
                        return false;
                    }
                    let from_row = ROW_PRESS.with_borrow_mut(|last| {
                        let row = last.take().is_some_and(|(pointer, at)| {
                            pointer == event.pointer_id
                                && at.elapsed() <= ROW_PRESS_WINDOW
                        });
                        row
                    });
                    if from_row {
                        return false;
                    }
                    send.call(Message::ShotListEmpty);
                    true
                }))
                .content(list)
                .into()
        };
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR])
            .row_spacing(8.0)
            .children((header, Border::new().grid_row(1).content(body)))
            .into()
    }

    fn shot_item(&self, shot: &Shot, missing: bool, context: &mut ViewContext<Self>) -> DataItem {
        let title = self.shot_title(shot);
        let thumb: View = if let Some(path) = self.thumbs.get(&shot.id)
            && let Ok(image) = Image::new().source_file(path)
        {
            Border::new()
                .width(64.0)
                .height(36.0)
                .corner_radius(CornerRadius::uniform(4.0))
                .background(Color::rgb(0, 0, 0))
                .content(image.stretch(Stretch::UniformToFill))
                .into()
        } else {
            Border::new()
                .width(64.0)
                .height(36.0)
                .corner_radius(CornerRadius::uniform(4.0))
                .background(ThemeBrush::CardBackground)
                .border_brush(ThemeBrush::CardStroke)
                .border_thickness(Thickness::xy(0.0, 1.0))
                .into()
        };
        let mut summary = match self.row_game(shot) {
            Some(game) => format!("{game} | {}", format_clock_precise(shot.duration())),
            None => format_clock_precise(shot.duration()),
        };
        if missing {
            summary.push_str(" | Missing");
        }
        // The duration (with the game and Missing note) keeps its own width; only the
        // source beside it is shortened on a narrow panel.
        let mut facts_text = TextBlock::new()
            .text(summary)
            .font_size(12.0)
            .opacity(0.72)
            .vertical_alignment(VerticalAlignment::Center);
        if missing {
            facts_text = facts_text.opacity(1.0).foreground(ThemeBrush::SystemCritical);
        }
        let source_name = self.row_source(shot).to_string();
        let source_label = selection::source_label(&source_name);
        let source = TextBlock::new()
            .text(format!("| {source_label}"))
            .font_size(11.0)
            .opacity(0.55)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .vertical_alignment(VerticalAlignment::Center)
            .margin(Thickness::new(6.0, 0.0, 4.0, 0.0))
            .grid_column(1)
            .tooltip(source_name);
        let facts = Grid::new()
            .columns([GridLength::Auto, GridLength::STAR])
            .children((facts_text, source));
        let shot_id = shot.id.clone();
        let include = CheckBox::new()
            .is_checked(shot.enabled)
            .automation_name(format!("Include {title}"))
            .min_width(0.0)
            .vertical_alignment(VerticalAlignment::Center)
            .grid_column(3)
            .on_is_checked_changed(context.callback(move |checked: Option<bool>| {
                Message::ShotIncludeClicked(shot_id.clone(), checked.unwrap_or(false))
            }));
        let star_id = shot.id.clone();
        let star = Button::new()
            .style(ButtonStyle::Subtle)
            .width(32.0)
            .height(32.0)
            .min_width(32.0)
            .min_height(32.0)
            .padding(Thickness::uniform(0.0))
            .vertical_alignment(VerticalAlignment::Center)
            .grid_column(2)
            .content(
                FontIcon::new()
                    .glyph(if shot.starred { "\u{E735}" } else { "\u{E734}" })
                    .font_size(14.0),
            )
            .automation_name(format!(
                "{} {title}",
                if shot.starred { "Unstar" } else { "Star" }
            ))
            .on_click(context.callback(move |()| Message::ToggleStar(star_id.clone())));
        let row = Grid::new()
            .columns([
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
                GridLength::Auto,
            ])
            .column_spacing(8.0)
            .children((
                thumb,
                StackPanel::new()
                    .grid_column(1)
                    .spacing(2.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        TextBlock::new()
                            .text(title.clone())
                            .font_size(13.0)
                            .font_weight(FontWeight::SEMI_BOLD)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                        facts,
                    )),
                star,
                include,
            ));
        let is_selected = self.selected_shots.contains(&shot.id);
        // A right-click on this row keeps a selection that contains it, otherwise selects
        // only this row; the menu targets that post-click set.
        let acts_on: Vec<String> = if is_selected {
            self.selected_shots.clone()
        } else {
            vec![shot.id.clone()]
        };
        let multiple = acts_on.len() > 1;
        let locked = self.clips_locked();
        let can_remove = !locked
            && acts_on.iter().any(|id| {
                self.project
                    .shot(id)
                    .is_some_and(|shot| self.project.shot_included(shot))
            });
        let item = |key: &str, label: &str, enabled: bool| {
            if enabled {
                MenuItem::item(key, label)
            } else {
                MenuItem::disabled(key, label)
            }
        };
        let context_menu = Menu::new(
            vec![
                item(
                    "include",
                    if shot.enabled { "Exclude" } else { "Include" },
                    !locked,
                ),
                item("star", if shot.starred { "Unstar" } else { "Star" }, !locked),
                MenuItem::separator("shot-menu-sep-1"),
                item("remove", "Remove from timeline", can_remove),
                MenuItem::separator("shot-menu-sep-2"),
                item("up", "Move up", !locked && !multiple),
                item("down", "Move down", !locked && !multiple),
            ],
            {
                let id = shot.id.clone();
                let enabled = shot.enabled;
                context.callback(move |key: Key| {
                    let id = id.clone();
                    match key.as_str().unwrap_or_default() {
                        "include" => Message::ShotIncludeClicked(id, !enabled),
                        "star" => Message::ToggleStar(id),
                        "remove" => Message::ShotMenuRemove(id),
                        "up" => Message::MoveShot(id, -1),
                        "down" => Message::MoveShot(id, 1),
                        _ => Message::ShotListEmpty,
                    }
                })
            },
        );
        let send: Callback<Message> = context.callback(|message: Message| message);
        let press_id = shot.id.clone();
        let outline: Brush = if is_selected {
            ThemeBrush::Accent.into()
        } else {
            Brush::Solid(Color::transparent())
        };
        let menu_target = self
            .row_menu_target
            .borrow()
            .as_ref()
            .is_some_and(|(panel, id)| *panel == crate::panel::Panel::Shots && id == &shot.id);
        let mut row_border = Border::new()
            .corner_radius(6.0)
            .border_thickness(2.0)
            .border_brush(outline)
            .background(if is_selected {
                selection::selected_fill(self.dark)
            } else {
                Color::transparent()
            })
            .padding(Thickness::new(4.0, 2.0, 4.0, 2.0))
            .horizontal_alignment(HorizontalAlignment::Stretch);
        if menu_target {
            row_border = row_border
                .is_tab_stop(true)
                .element_ref(&self.row_menu_focus);
        }
        let row: View = row_border
            .on_pointer_pressed(RoutedCallback::new(move |event: PointerEventInfo| {
                if event.is_right_button_pressed {
                    send.call(Message::ShotRowRightPressed(press_id.clone()));
                    return false;
                }
                if !event.is_left_button_pressed {
                    return false;
                }
                ROW_PRESS.with_borrow_mut(|last| {
                    *last = Some((event.pointer_id, Instant::now()));
                });
                let (ctrl, shift) =
                    selection::press_modifiers(event.modifiers, selection::key_modifiers());
                send.call(Message::ShotRowPressed(press_id.clone(), ctrl, shift));
                // Let the ListView keep receiving the press for drag reorder.
                false
            }))
            .content(row)
            .menu(context_menu)
            .into();
        DataItem::new(shot.id.clone(), title).content(row)
    }

    fn shot_editor(&self, context: &mut ViewContext<Self>) -> View {
        if self.project.shots.is_empty() {
            return Border::new()
                .padding(Thickness::uniform(12.0))
                .corner_radius(CornerRadius::uniform(8.0))
                .background(ThemeBrush::CardBackground)
                .border_brush(ThemeBrush::CardStroke)
                .border_thickness(Thickness::xy(0.0, 1.0))
                .content(
                    TextBlock::new()
                        .text("No shots yet")
                        .opacity(0.72)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                )
                .into();
        }
        let shot = self
            .selected_shot
            .as_ref()
            .and_then(|id| self.project.shot(id));
        let header: View = match shot {
            Some(shot) => self.shot_header(shot, context),
            None => Border::new().into(),
        };
        Border::new()
            .padding(Thickness::uniform(10.0))
            .corner_radius(CornerRadius::uniform(8.0))
            .background(ThemeBrush::CardBackground)
            .border_brush(ThemeBrush::CardStroke)
            .border_thickness(Thickness::xy(0.0, 1.0))
            .content(
                Grid::new()
                    .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                    .row_spacing(6.0)
                    .children((
                        header,
                        Border::new().grid_row(1).content(self.preview.view(
                            context,
                            if self.playback.preparing {
                                self.playback.progress.as_deref()
                            } else {
                                None
                            },
                        )),
                        Border::new()
                            .grid_row(2)
                            .content(self.transport(context)),
                    )),
            )
            .into()
    }

    fn shot_title(&self, shot: &Shot) -> String {
        if !shot.reason.trim().is_empty() {
            return shot.reason.trim().to_string();
        }
        let game = self.project.file(&shot.source).map_or_else(Default::default, |file| file.game);
        shot.kind.label_for(game).to_string()
    }

    fn shot_header(&self, shot: &Shot, context: &mut ViewContext<Self>) -> View {
        let title = self.shot_title(shot);
        let game = self
            .project
            .file(&shot.source)
            .map(|file| file.game)
            .unwrap_or_default();
        let source_name = self
            .project
            .file(&shot.source)
            .map(|file| file.name.clone())
            .unwrap_or_default();
        let header = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(8.0)
            .children((
                StackPanel::new()
                    .spacing(0.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        TextBlock::new()
                            .text(title)
                            .font_size(16.0)
                            .font_weight(FontWeight::SEMI_BOLD)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                        TextBlock::new()
                            .text(format!("{} | {}", game.display_name(), source_name))
                            .font_size(12.0)
                            .opacity(0.72)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                    )),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(2.0)
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        Button::new()
                            .style(ButtonStyle::Subtle)
                            .content("Move up")
                            .automation_name("Move shot up")
                            .min_width(0.0)
                            .min_height(0.0)
                            .padding(Thickness::xy(8.0, 4.0))
                            .on_click({
                                let id = shot.id.clone();
                                context.callback(move |()| Message::MoveShot(id.clone(), -1))
                            }),
                        Button::new()
                            .style(ButtonStyle::Subtle)
                            .content("Move down")
                            .automation_name("Move shot down")
                            .min_width(0.0)
                            .min_height(0.0)
                            .padding(Thickness::xy(8.0, 4.0))
                            .on_click({
                                let id = shot.id.clone();
                                context.callback(move |()| Message::MoveShot(id.clone(), 1))
                            }),
                    )),
            ));
        header.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use borncut_core::model::{Shot, ShotKind};

    fn shot(kind: ShotKind, manual: bool) -> Shot {
        Shot {
            id: "s".into(),
            source: "f1".into(),
            start: 0.0,
            end: 1.0,
            detected_in: 0.0,
            detected_out: 1.0,
            kind,
            reason: String::new(),
            score: 0.0,
            enabled: true,
            detected_enabled: None,
            manual,
            profile: None,
            timing: None,
            starred: false,
            pick_unticked: false,
            bar_sync_range: None,
            audio: Default::default(),
        }
    }

    #[test]
    fn knock_view_is_typed_and_never_matches_elimination_or_assist() {
        let knock = EventFilter::Knock;
        assert!(knock.matches(&shot(ShotKind::KnockedDown, false), true));
        assert!(knock.matches(&shot(ShotKind::Fight, false), true));
        assert!(!knock.matches(&shot(ShotKind::Eliminated, false), true));
        assert!(!knock.matches(&shot(ShotKind::Assist, false), true));
    }

    #[test]
    fn manual_and_kind_filters_select_only_their_shots() {
        assert!(EventFilter::Manual.matches(&shot(ShotKind::Fight, true), false));
        assert!(!EventFilter::Manual.matches(&shot(ShotKind::Fight, false), false));
        assert!(EventFilter::Elimination.matches(&shot(ShotKind::Eliminated, false), true));
        assert!(EventFilter::Assist.matches(&shot(ShotKind::Assist, false), true));
        assert!(EventFilter::All.matches(&shot(ShotKind::Test, false), false));
    }
}
