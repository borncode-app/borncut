//! The Clips panel: include or exclude them, and each clip's game.

use std::collections::HashMap;
use std::path::PathBuf;

use borncut_core::model::MediaFile;
use borncut_core::{GameId, detector_for, format_clock};
use windows_reactor::*;

use crate::import::ClipStatus;
use crate::selection;
use crate::{App, Message, card};

impl App {
    pub(crate) fn clips_panel(&self, context: &mut ViewContext<Self>) -> View {
        let counts = format!(
            "{}, {}",
            count_label(self.project.files.len(), "file", "files"),
            count_label(self.project.shots.len(), "shot", "shots")
        );
        let select = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .children((
                self.clip_checkbox(context),
                TextBlock::new()
                    .text(counts)
                    .font_size(12.0)
                    .opacity(0.72)
                    .vertical_alignment(VerticalAlignment::Center)
                    .grid_column(1),
            ));
        let mut top: Vec<View> = vec![select.into()];
        if let Some(scan) = &self.scan {
            top.push(busy_panel(
                &scan.label,
                scan.percent,
                "Cancel",
                true,
                context,
            ));
        }
        if let Some(analyze) = &self.analyze {
            top.push(busy_panel(
                &analyze.label,
                analyze.percent,
                "Cancel",
                false,
                context,
            ));
        }
        if let Some(download) = self.stream_card(context) {
            top.push(download);
        }
        // A focusable list keeps the keyboard in the window after a clip is removed, so
        // Delete and Ctrl+Z still reach the keys.
        let list = Border::new()
            .grid_row(1)
            .element_ref(&self.clips_focus)
            .is_tab_stop(true)
            .content(self.clip_list(context));
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR])
            .row_spacing(8.0)
            .children((StackPanel::new().spacing(8.0).children(top), list))
            .into()
    }

    /// The rows are reused while nothing they show has changed: the playhead and the pointer
    /// rebuild the window often.
    fn clip_list(&self, context: &mut ViewContext<Self>) -> View {
        use std::hash::{Hash, Hasher};
        if self.project.files.is_empty() {
            return TextBlock::new()
                .text("Drop videos here")
                .font_size(15.0)
                .font_weight(FontWeight::SEMI_BOLD)
                .horizontal_alignment(HorizontalAlignment::Center)
                .margin(Thickness::new(0.0, 32.0, 0.0, 0.0))
                .into();
        }
        let order = self.clip_order();
        // The playhead redraws the window every frame: no file system calls and one pass over
        // the shots here.
        let missing = self.missing_files(&mut self.shot_list_cache.borrow_mut());
        let mut shot_thumbs: HashMap<&str, &PathBuf> = HashMap::new();
        for shot in &self.project.shots {
            if let Some(thumb) = self.thumbs.get(&shot.id) {
                shot_thumbs.entry(shot.source.as_str()).or_insert(thumb);
            }
        }
        let rows: Vec<(&MediaFile, bool, Option<PathBuf>, ClipStatus)> = order
            .iter()
            .filter_map(|id| self.project.file(id))
            .map(|file| {
                (
                    file,
                    !missing.get(file.id.as_str()).copied().unwrap_or(false),
                    shot_thumbs
                        .get(file.id.as_str())
                        .map(|thumb| (*thumb).clone())
                        .or_else(|| self.clip_thumb(file)),
                    self.clip_status(&file.id),
                )
            })
            .collect();
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.clips_locked().hash(&mut hash);
        self.dark.hash(&mut hash);
        for (file, exists, thumb, status) in &rows {
            status.hash(&mut hash);
            file.id.hash(&mut hash);
            file.name.hash(&mut hash);
            file.duration.to_bits().hash(&mut hash);
            file.game.slug().hash(&mut hash);
            exists.hash(&mut hash);
            thumb.hash(&mut hash);
            self.project.clip_checked(file).hash(&mut hash);
            self.selected_files.contains(&file.id).hash(&mut hash);
        }
        self.row_menu_target
            .borrow()
            .as_ref()
            .filter(|(panel, _)| *panel == crate::panel::Panel::Clips)
            .map(|(_, id)| id.as_str())
            .hash(&mut hash);
        let key = hash.finish();
        let mut cache = self.clip_list_cache.borrow_mut();
        if let Some((cached, view)) = cache.as_ref()
            && *cached == key
        {
            return view.clone();
        }
        let views: Vec<View> = rows
            .into_iter()
            .map(|(file, exists, thumb, status)| {
                self.file_row(file, exists, thumb.as_ref(), status, context)
            })
            .collect();
        let list: View = ScrollViewer::new()
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .content(
                StackPanel::new()
                    .spacing(2.0)
                    .margin(Thickness::new(0.0, 0.0, 12.0, 0.0))
                    .children(views),
            )
            .into();
        // Empty space around the rows clears the selection.
        let send: Callback<Message> = context.callback(|message: Message| message);
        let view: View = Border::new()
            .background(Color::transparent())
            .on_pointer_pressed(RoutedCallback::new(move |event: PointerEventInfo| {
                if !event.is_left_button_pressed {
                    return false;
                }
                send.call(Message::ClipListEmpty);
                true
            }))
            .content(list)
            .into();
        *cache = Some((key, view.clone()));
        view
    }

    /// For a clip without a shot thumbnail: its middle, once it is prepared.
    fn clip_thumb(&self, file: &MediaFile) -> Option<PathBuf> {
        self.prepared
            .get(&file.path)
            .and_then(|prepared| prepared.tile_path(file.duration / 2.0))
    }

    /// What the import is doing with this clip: progress, or why it is not analysed.
    fn status_view(
        &self,
        file: &MediaFile,
        status: &ClipStatus,
        context: &mut ViewContext<Self>,
    ) -> View {
        let (text, retry) = match status {
            ClipStatus::Ready => return Border::new().into(),
            ClipStatus::Waiting => ("Waiting".to_string(), false),
            ClipStatus::Analyzing(percent) => {
                return ProgressBar::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .value(f64::from(*percent))
                    .into();
            }
            ClipStatus::Failed(_) => ("Couldn't analyze".to_string(), true),
            ClipStatus::Skipped => ("Not analyzed".to_string(), true),
        };
        let mut label = TextBlock::new()
            .text(text)
            .font_size(12.0)
            .vertical_alignment(VerticalAlignment::Center);
        if let ClipStatus::Failed(_) = status {
            label = label.foreground(ThemeBrush::SystemCritical);
        }
        let mut children: Vec<View> = vec![label.into()];
        if let ClipStatus::Failed(_) = status {
            let id = file.id.clone();
            children.push(
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .content("Details")
                    .padding(Thickness::xy(8.0, 2.0))
                    .min_width(0.0)
                    .automation_name(format!("Details for {}", file.name))
                    .on_click(context.callback(move |()| Message::ClipDetails(id.clone())))
                    .into(),
            );
        }
        if retry {
            let id = file.id.clone();
            children.push(
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .content("Retry")
                    .padding(Thickness::xy(8.0, 2.0))
                    .min_width(0.0)
                    .automation_name(format!("Retry {}", file.name))
                    .on_click(context.callback(move |()| Message::RetryClip(id.clone())))
                    .into(),
            );
        }
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children(children)
            .into()
    }

    pub(crate) fn exporting(&self) -> bool {
        !matches!(self.screen, crate::Screen::Main)
    }

    fn clip_checkbox(&self, context: &mut ViewContext<Self>) -> CheckBox {
        let files = &self.project.files;
        let checked = files
            .iter()
            .filter(|file| self.project.clip_checked(file))
            .count();
        let state = selection_state(checked, files.len());
        let enabled = !self.clips_locked() && !files.is_empty();
        let ids: Vec<_> = files.iter().map(|file| file.id.clone()).collect();
        CheckBox::new()
            .content("Select all")
            .automation_name("Select all clips")
            .is_enabled(enabled)
            .is_checked(state)
            .on_click(
                context.callback(move |()| Message::ClipsChecked(ids.clone(), state != Some(true))),
            )
    }

    fn file_row(
        &self,
        file: &MediaFile,
        exists: bool,
        thumb: Option<&PathBuf>,
        status: ClipStatus,
        context: &mut ViewContext<Self>,
    ) -> View {
        let mut meta = format_clock(file.duration);
        if !exists {
            meta.push_str(" | Missing");
        } else if detector_for(file.game).is_none() {
            meta.push_str(" | No shot detector yet");
        }
        let mut meta_view = TextBlock::new()
            .text(meta)
            .font_size(12.0)
            .opacity(0.72)
            .text_trimming(TextTrimming::CharacterEllipsis);
        if !exists {
            meta_view = meta_view
                .opacity(1.0)
                .foreground(ThemeBrush::SystemCritical);
        }
        let name_view = TextBlock::new()
            .text(file.name.clone())
            .font_size(12.0)
            .text_wrapping(TextWrapping::Wrap)
            .tooltip(file.path.display().to_string());
        let frame = Border::new()
            .width(64.0)
            .height(36.0)
            .corner_radius(CornerRadius::uniform(4.0));
        let thumb: View = match thumb.and_then(|path| Image::new().source_file(path).ok()) {
            Some(image) => frame
                .background(Color::rgb(0, 0, 0))
                .content(image.stretch(Stretch::UniformToFill))
                .into(),
            None => frame.background(ThemeBrush::CardBackground).into(),
        };
        let locked = self.clips_locked();
        let is_selected = self.selected_files.contains(&file.id);
        // A right-click on this row keeps a selection that contains it, otherwise selects
        // only this row; so the menu targets that post-click set.
        let acts_on: Vec<String> = if is_selected {
            self.selected_files.clone()
        } else {
            vec![file.id.clone()]
        };
        let multiple = acts_on.len() > 1;
        let games: Vec<MenuItem> = GameId::ALL
            .iter()
            .map(|game| {
                let mark = if *game == file.game { "\u{2713} " } else { "" };
                MenuItem::item(
                    format!("game:{}", game.slug()),
                    format!("{mark}{}", game.display_name()),
                )
            })
            .collect();
        let entry = |key: &str, label: &str, enabled: bool| {
            if enabled {
                MenuItem::item(key, label)
            } else {
                MenuItem::disabled(key, label)
            }
        };
        let checked = self.project.clip_checked(file);
        let include_label = if checked { "Exclude" } else { "Include" };
        let menu_callback = {
            let id = file.id.clone();
            let current = file.game;
            context.callback(move |key: Key| {
                let id = id.clone();
                match key.as_str().unwrap_or_default() {
                    "include" => Message::ClipMenuInclude(id, !checked),
                    "add" => Message::AddManualShot(id),
                    "remove" => Message::ClipMenuRemove(id),
                    other => Message::FileGameChanged(
                        id,
                        other
                            .strip_prefix("game:")
                            .and_then(GameId::from_slug)
                            .unwrap_or(current),
                    ),
                }
            })
        };
        let more = Button::new()
            .style(ButtonStyle::Subtle)
            .width(32.0)
            .min_width(32.0)
            .padding(Thickness::uniform(0.0))
            .vertical_alignment(VerticalAlignment::Center)
            .content(FontIcon::new().glyph("\u{E712}").font_size(14.0))
            .automation_name(format!("More actions for {}", file.name))
            .menu(Menu::new(
                vec![
                    MenuItem::submenu("game", "Game", games.clone()),
                    entry("add", "Add shot", !locked && !multiple),
                    entry("remove", "Remove", !locked),
                ],
                menu_callback.clone(),
            ));
        let context_menu = Menu::new(
            vec![
                entry("include", include_label, !locked),
                MenuItem::submenu("game", "Game", games),
                entry("add", "Add shot", !locked && !multiple),
                entry("remove", "Remove", !locked),
            ],
            menu_callback,
        );
        let press_id = file.id.clone();
        let include_id = file.id.clone();
        let include = CheckBox::new()
            .min_width(0.0)
            .automation_name(format!("Include {}", file.name))
            .is_checked(checked)
            .is_enabled(!locked)
            .vertical_alignment(VerticalAlignment::Center)
            .on_click(
                context.callback(move |()| {
                    Message::ClipIncludeClicked(include_id.clone(), !checked)
                }),
            );
        let row = Grid::new()
            .columns([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
            ])
            .column_spacing(8.0)
            .children((
                include,
                Border::new().grid_column(1).content(thumb),
                StackPanel::new()
                    .grid_column(2)
                    .spacing(2.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        name_view,
                        meta_view,
                        self.status_view(file, &status, context),
                    )),
                Border::new().grid_column(3).content(more),
            ));
        // The outline and light fill mark selected rows; both stay fixed in size so
        // unselected rows keep the same layout. Unselected rows use an invisible border in
        // the card colour and a transparent fill that makes the whole row hit-testable.
        let send: Callback<Message> = context.callback(|message: Message| message);
        let menu_target = self
            .row_menu_target
            .borrow()
            .as_ref()
            .is_some_and(|(panel, id)| *panel == crate::panel::Panel::Clips && id == &file.id);
        let mut row_border = Border::new()
            .corner_radius(6.0)
            .border_thickness(2.0)
            .border_brush(if is_selected {
                ThemeBrush::Accent
            } else {
                ThemeBrush::CardBackground
            })
            .background(if is_selected {
                selection::selected_fill(self.dark)
            } else {
                Color::transparent()
            })
            .padding(Thickness::new(4.0, 2.0, 4.0, 2.0));
        if menu_target {
            row_border = row_border
                .is_tab_stop(true)
                .element_ref(&self.row_menu_focus);
        }
        row_border
            .on_pointer_pressed(RoutedCallback::new(move |event: PointerEventInfo| {
                if event.is_right_button_pressed {
                    send.call(Message::ClipRowRightPressed(press_id.clone()));
                    return false;
                }
                if !event.is_left_button_pressed {
                    return false;
                }
                let (ctrl, shift) =
                    selection::press_modifiers(event.modifiers, selection::key_modifiers());
                send.call(Message::FileRowPressed(press_id.clone(), ctrl, shift));
                true
            }))
            .content(row)
            .menu(context_menu)
            .into()
    }
}

pub(crate) fn selection_state(checked: usize, total: usize) -> Option<bool> {
    if checked == 0 {
        Some(false)
    } else if checked == total {
        Some(true)
    } else {
        None
    }
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    let noun = if count == 1 { singular } else { plural };
    format!("{count} {noun}")
}

fn busy_panel(
    label: &str,
    percent: Option<f64>,
    cancel_label: &str,
    cancel_scan: bool,
    context: &mut ViewContext<App>,
) -> View {
    let bar = ProgressBar::new()
        .minimum(0.0)
        .maximum(100.0)
        .value(percent.unwrap_or(0.0).clamp(0.0, 100.0))
        .is_indeterminate(percent.is_none());
    let text = match percent {
        Some(percent) => format!("{} ({}%)", label, percent.round().clamp(0.0, 100.0) as i64),
        None => label.to_string(),
    };
    card(
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                StackPanel::new()
                    .spacing(6.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        TextBlock::new()
                            .text(text)
                            .font_size(13.0)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                        bar,
                    )),
                Button::new()
                    .content(cancel_label)
                    .automation_name(cancel_label)
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_click(context.callback(move |()| {
                        if cancel_scan {
                            Message::CancelScan
                        } else {
                            Message::CancelAnalyze
                        }
                    })),
            ))
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_all_state_is_mixed_only_between_none_and_all() {
        assert_eq!(selection_state(0, 3), Some(false));
        assert_eq!(selection_state(1, 3), None);
        assert_eq!(selection_state(3, 3), Some(true));
    }

    #[test]
    fn count_labels_use_singular_and_plural() {
        assert_eq!(count_label(0, "file", "files"), "0 files");
        assert_eq!(count_label(1, "file", "files"), "1 file");
        assert_eq!(count_label(2, "file", "files"), "2 files");
        assert_eq!(count_label(1, "shot", "shots"), "1 shot");
        assert_eq!(count_label(2, "shot", "shots"), "2 shots");
        assert_eq!(count_label(1, "missing", "missing"), "1 missing");
        assert_eq!(count_label(2, "missing", "missing"), "2 missing");
    }
}
