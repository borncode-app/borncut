//! Export tab: output name, platform targets and quality, timeline options, levels, song and
//! export button.

use borncut_core::model::{MontageMode, Platform, QualityLevel, TimelineApp};
use borncut_core::render::{build_montages, estimated_output_bytes, format_rate};
use borncut_core::timeline::media_copy_bytes;
use borncut_core::{
    DISCORD_MAX_TARGET_MB, DISCORD_MIN_TARGET_MB, format_bytes, format_clock, format_clock_precise,
    free_space_at,
};
use windows_reactor::*;

use crate::{App, Message, NoticeAction, card};

/// First column of every Outputs row: wide enough for the longest checkbox label.
const OUTPUT_LABEL_WIDTH: f64 = 192.0;
/// Width shared by every dropdown and the Discord size box on the Outputs card.
const OUTPUT_CONTROL_WIDTH: f64 = 180.0;

fn platform_checkbox_label(platform: Platform) -> &'static str {
    match platform {
        Platform::YouTube => "YouTube 1920x1080",
        Platform::TikTok => "TikTok 1080x1920",
        Platform::Instagram => "Instagram 1080x1920",
        Platform::Facebook => "Facebook 1080x1920",
    }
}

fn platform_focus_field(platform: Platform) -> &'static str {
    match platform {
        Platform::YouTube => "youtube_quality",
        Platform::TikTok => "tiktok_quality",
        Platform::Instagram => "instagram_quality",
        Platform::Facebook => "facebook_quality",
    }
}

fn platform_automation(platform: Platform) -> &'static str {
    match platform {
        Platform::YouTube => "YouTube quality",
        Platform::TikTok => "TikTok quality",
        Platform::Instagram => "Instagram quality",
        Platform::Facebook => "Facebook quality",
    }
}

impl App {
    pub(crate) fn export_view(&self, context: &mut ViewContext<Self>) -> View {
        let left = StackPanel::new().spacing(12.0).children((
            self.name_card(context),
            self.outputs_card(context),
            self.export_song_card(context),
            self.audio_card(context),
            self.folder_card(context),
        ));
        let right = self.summary_card(context);
        let history = |label: &'static str, enabled: bool| {
            Button::new()
                .style(ButtonStyle::Subtle)
                .content(label)
                .min_width(0.0)
                .padding(Thickness::xy(8.0, 4.0))
                .is_enabled(enabled)
                .automation_name(label)
        };
        let undo =
            history("Undo", self.history.can_undo()).on_click(context.callback(|()| Message::Undo));
        let redo =
            history("Redo", self.history.can_redo()).on_click(context.callback(|()| Message::Redo));
        let buttons = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .children((undo, redo));
        let page = Grid::new()
            .columns([GridLength::STAR, GridLength::Pixel(300.0)])
            .column_spacing(16.0)
            .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
            .children((
                ScrollViewer::new()
                    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                    .content(left),
                Border::new().grid_column(1).content(right),
            ));
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR])
            .children((buttons, Border::new().grid_row(1).content(page)))
            .into()
    }

    fn name_card(&self, context: &mut ViewContext<Self>) -> View {
        let export = &self.project.export;
        let placeholder = self.display_name();
        let field =
            TextBox::new()
                .text(export.export_name.clone())
                .placeholder_text(placeholder)
                .automation_name("Export name")
                .on_text_changed(context.callback(|text: std::rc::Rc<str>| {
                    Message::ExportNameChanged(text.to_string())
                }));
        card(
            StackPanel::new()
                .spacing(10.0)
                .children((
                    card_title("Name"),
                    crate::keys::control_focus("export_name", context).content(field),
                ))
                .into(),
        )
    }

    fn platform_row(&self, platform: Platform, context: &mut ViewContext<Self>) -> View {
        let export = &self.project.export;
        let enabled = export.platform_enabled(platform);
        let level = export.platform_quality(platform);
        let items: Vec<String> = QualityLevel::ALL
            .iter()
            .map(|item| {
                format!(
                    "{}, {} Mbps",
                    item.label(),
                    format_rate(platform.level_mbps(*item))
                )
            })
            .collect();
        let combo = ComboBox::new()
            .items_source(items)
            .selected_index(Some(level.index()))
            .width(OUTPUT_CONTROL_WIDTH)
            .automation_name(platform_automation(platform))
            .is_enabled(enabled)
            .on_selection_changed(context.callback(move |index: Option<usize>| {
                Message::PlatformQualityChanged(platform, index)
            }));
        Grid::new()
            .columns([
                GridLength::Pixel(OUTPUT_LABEL_WIDTH),
                GridLength::Auto,
                GridLength::STAR,
            ])
            .column_spacing(8.0)
            .children((
                CheckBox::new()
                    .content(platform_checkbox_label(platform))
                    .is_checked(enabled)
                    .automation_name(platform_checkbox_label(platform))
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_is_checked_changed(context.callback(move |checked: Option<bool>| {
                        Message::PlatformToggled(platform, checked.unwrap_or(false))
                    })),
                crate::keys::control_focus(platform_focus_field(platform), context)
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(combo),
                TextBlock::new().grid_column(2),
            ))
            .into()
    }

    fn outputs_card(&self, context: &mut ViewContext<Self>) -> View {
        let export = &self.project.export;
        let mut rows: Vec<View> = vec![card_title("Outputs")];
        for platform in Platform::ALL {
            rows.push(self.platform_row(platform, context));
        }
        let discord_mb = Border::new()
            .grid_column(1)
            .vertical_alignment(VerticalAlignment::Center)
            .on_got_focus(
                context.callback(|_: FocusEventInfo| Message::TextInputFocus {
                    field: "discord_mb",
                    focused: true,
                }),
            )
            .on_lost_focus(
                context.callback(|_: FocusEventInfo| Message::TextInputFocus {
                    field: "discord_mb",
                    focused: false,
                }),
            )
            .content(
                NumberBox::new()
                    .minimum(DISCORD_MIN_TARGET_MB)
                    .maximum(DISCORD_MAX_TARGET_MB)
                    .small_change(1.0)
                    .value(export.discord_mb)
                    .width(OUTPUT_CONTROL_WIDTH)
                    .automation_name("Discord target size in MB")
                    .is_enabled(export.discord)
                    .on_value_changed(context.callback(Message::DiscordMbChanged)),
            );
        rows.push(
            Grid::new()
                .columns([
                    GridLength::Pixel(OUTPUT_LABEL_WIDTH),
                    GridLength::Auto,
                    GridLength::Auto,
                ])
                .column_spacing(8.0)
                .children((
                    CheckBox::new()
                        .content("Discord")
                        .is_checked(export.discord)
                        .automation_name("Discord")
                        .vertical_alignment(VerticalAlignment::Center)
                        .on_is_checked_changed(context.callback(|checked: Option<bool>| {
                            Message::DiscordToggled(checked.unwrap_or(false))
                        })),
                    discord_mb,
                    TextBlock::new()
                        .text("MB")
                        .font_size(13.0)
                        .opacity(if export.discord { 1.0 } else { 0.55 })
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(2),
                ))
                .into(),
        );
        let app_index = match export.timeline_app {
            TimelineApp::Premiere => 0,
            TimelineApp::Vegas => 1,
            TimelineApp::Resolve => 2,
        };
        let timeline_app = ComboBox::new()
            .items_source(["Premiere Pro", "VEGAS Pro", "DaVinci Resolve"])
            .selected_index(Some(app_index))
            .width(OUTPUT_CONTROL_WIDTH)
            .automation_name("Timeline app")
            .is_enabled(export.timeline)
            .on_selection_changed(context.callback(Message::TimelineAppChanged));
        rows.push(
            Grid::new()
                .columns([
                    GridLength::Pixel(OUTPUT_LABEL_WIDTH),
                    GridLength::Auto,
                    GridLength::STAR,
                ])
                .column_spacing(8.0)
                .children((
                    CheckBox::new()
                        .content("Editor timeline")
                        .is_checked(export.timeline)
                        .automation_name("Editor timeline")
                        .vertical_alignment(VerticalAlignment::Center)
                        .on_is_checked_changed(context.callback(|checked: Option<bool>| {
                            Message::TimelineToggled(checked.unwrap_or(false))
                        })),
                    crate::keys::control_focus("timeline_app", context)
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(timeline_app),
                    TextBlock::new().grid_column(2),
                ))
                .into(),
        );
        let copy_checkbox = CheckBox::new()
            .content("Copy media beside XML")
            .is_checked(export.copy_media)
            .automation_name("Copy media beside XML")
            .is_enabled(export.timeline)
            .on_is_checked_changed(context.callback(|checked: Option<bool>| {
                Message::CopyMediaToggled(checked.unwrap_or(false))
            }));
        rows.push(copy_checkbox.into());
        if export.timeline && export.copy_media {
            let montages = build_montages(&self.project, MontageMode::All, export.single_game);
            let copy_bytes: u64 = montages
                .iter()
                .map(|montage| media_copy_bytes(montage, self.project.music.as_ref()))
                .sum();
            let out_dir = self.current_out_dir();
            let free = free_space_at(&out_dir);
            let enough = free.is_none_or(|free| free >= copy_bytes.saturating_add(20_000_000));
            let text = format!("Copy size: {}", format_bytes(copy_bytes));
            let mut line = TextBlock::new().text(text).font_size(12.0).opacity(0.72);
            if !enough {
                let available = free.map(format_bytes).unwrap_or_default();
                line = TextBlock::new()
                    .text(format!(
                        "Copy size: {} | {} free",
                        format_bytes(copy_bytes),
                        available
                    ))
                    .font_size(12.0)
                    .foreground(ThemeBrush::SystemCritical);
            }
            rows.push(line.into());
        }
        card(StackPanel::new().spacing(10.0).children(rows).into())
    }

    fn audio_card(&self, context: &mut ViewContext<Self>) -> View {
        let export = &self.project.export;
        let level_row = |label: &str,
                         value: u8,
                         muted: bool,
                         automation: &str,
                         mute_automation: &'static str,
                         message: fn(f64) -> Message,
                         mute_message: fn(bool) -> Message,
                         context: &mut ViewContext<Self>|
         -> View {
            let slider = Slider::new()
                .minimum(0.0)
                .maximum(100.0)
                .step_frequency(5.0)
                .value(f64::from(value))
                .width(240.0)
                .automation_name(automation)
                .on_value_changed(context.callback(message));
            let mute = mute_button(muted, mute_automation, mute_message, context);
            Grid::new()
                .columns([
                    GridLength::Pixel(120.0),
                    GridLength::Auto,
                    GridLength::Auto,
                    GridLength::Auto,
                    GridLength::STAR,
                ])
                .column_spacing(8.0)
                .children((
                    TextBlock::new()
                        .text(label)
                        .font_size(13.0)
                        .vertical_alignment(VerticalAlignment::Center),
                    slider.grid_column(1),
                    TextBlock::new()
                        .text(format!("{value}%"))
                        .font_size(13.0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(2),
                    Border::new()
                        .grid_column(3)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(mute),
                    Border::new().grid_column(4),
                ))
                .into()
        };
        card(
            StackPanel::new()
                .spacing(10.0)
                .children((
                    card_title("Levels"),
                    level_row(
                        "Game",
                        export.game_level,
                        export.game_muted,
                        "Game audio level",
                        "Mute game audio",
                        Message::GameLevelChanged,
                        Message::GameMutedChanged,
                        context,
                    ),
                    level_row(
                        "Song",
                        export.music_level,
                        export.music_muted,
                        "Song level",
                        "Mute song",
                        Message::MusicLevelChanged,
                        Message::MusicMutedChanged,
                        context,
                    ),
                ))
                .into(),
        )
    }

    fn export_song_card(&self, context: &mut ViewContext<Self>) -> View {
        card(
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .column_spacing(8.0)
                .children((
                    StackPanel::new()
                        .spacing(4.0)
                        .children((card_title("Song"), self.song_summary())),
                    Button::new()
                        .grid_column(1)
                        .style(ButtonStyle::Subtle)
                        .content("Change song")
                        .vertical_alignment(VerticalAlignment::Center)
                        .on_click(context.callback(|()| Message::ShowSong)),
                ))
                .into(),
        )
    }

    fn song_summary(&self) -> View {
        let Some(song) = &self.project.music else {
            return TextBlock::new()
                .text("No song")
                .font_size(13.0)
                .opacity(0.72)
                .into();
        };
        let exists = song.path.is_file();
        let title = if song.title.trim().is_empty() {
            "Song"
        } else {
            &song.title
        };
        let duration = if exists {
            format_clock(song.duration)
        } else if song.duration > 0.0 {
            format!("Missing | {}", format_clock(song.duration))
        } else {
            "Missing".to_string()
        };
        StackPanel::new()
            .spacing(2.0)
            .children((
                TextBlock::new()
                    .text(title)
                    .font_size(14.0)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .text_trimming(TextTrimming::CharacterEllipsis),
                TextBlock::new()
                    .text(duration)
                    .font_size(12.0)
                    .opacity(if exists { 0.72 } else { 1.0 })
                    .foreground(if exists {
                        ThemeBrush::PrimaryText
                    } else {
                        ThemeBrush::SystemCritical
                    }),
            ))
            .into()
    }

    /// The Song panel: the song, its trimmer and where to get another. `width` is the panel's.
    pub(crate) fn song_panel(&self, width: f64, context: &mut ViewContext<Self>) -> View {
        let mut rows: Vec<View> = Vec::new();
        rows.extend(self.song_status_panel(context));
        {
            if let Some(song) = &self.project.music {
                let exists = song.path.is_file();
                let remove = Button::new()
                    .style(ButtonStyle::Subtle)
                    .content("Remove")
                    .automation_name("Remove song")
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_click(context.callback(|()| Message::SongRemove));
                rows.push(
                    Grid::new()
                        .columns([GridLength::STAR, GridLength::Auto])
                        .column_spacing(8.0)
                        .children((self.song_summary(), remove))
                        .into(),
                );
                // Room for the panel's scrollbar.
                let width = (width - 16.0).max(200.0);
                if exists && let Some(trimmer) = self.song_trimmer(width, context) {
                    rows.push(trimmer);
                }
                if !exists && song.source_url.is_some() {
                    rows.push(
                        Button::new()
                            .content("Fetch again")
                            .automation_name("Fetch song again")
                            .horizontal_alignment(HorizontalAlignment::Left)
                            .on_click(
                                context.callback(|()| {
                                    Message::NoticeAction(NoticeAction::RefetchSong)
                                }),
                            )
                            .into(),
                    );
                }
            } else {
                rows.push(self.song_summary());
            }
        }
        StackPanel::new()
            .spacing(10.0)
            .margin(Thickness::new(0.0, 0.0, 12.0, 0.0))
            .children(rows)
            .into()
    }

    fn folder_card(&self, context: &mut ViewContext<Self>) -> View {
        let out_dir = self.current_out_dir();
        let path = TextBlock::new()
            .text(out_dir.display().to_string())
            .font_size(13.0)
            .opacity(0.72)
            .vertical_alignment(VerticalAlignment::Center)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .tooltip(out_dir.display().to_string());
        card(
            StackPanel::new()
                .spacing(10.0)
                .children((
                    card_title("Output folder"),
                    Grid::new()
                        .columns([GridLength::STAR, GridLength::Auto])
                        .column_spacing(8.0)
                        .children((
                            path,
                            Button::new()
                                .content("Change")
                                .automation_name("Change output folder")
                                .grid_column(1)
                                .on_click(context.callback(|()| Message::ChooseOutDir)),
                        )),
                ))
                .into(),
        )
    }

    fn has_audio(&self, source: &str) -> bool {
        self.project.file(source).is_some_and(|file| file.has_audio)
    }

    fn summary_card(&self, _context: &mut ViewContext<Self>) -> View {
        let export = &self.project.export;
        let montages = build_montages(&self.project, MontageMode::All, export.single_game);
        let mut rows: Vec<View> = vec![card_title("Summary")];
        if montages.is_empty() {
            rows.push(
                TextBlock::new()
                    .text("No shots to export")
                    .font_size(13.0)
                    .opacity(0.72)
                    .into(),
            );
        } else {
            for montage in &montages {
                rows.push(
                    TextBlock::new()
                        .text(format!(
                            "{}: {} shots, {}",
                            montage.title,
                            montage.shots.len(),
                            format_clock_precise(montage.duration())
                        ))
                        .font_size(13.0)
                        .text_wrapping(TextWrapping::Wrap)
                        .into(),
                );
            }
        }
        let mut targets: Vec<String> = Vec::new();
        for platform in Platform::ALL {
            if export.platform_enabled(platform) {
                let level = export.platform_quality(platform);
                let amount = export.platform_mbps(platform);
                targets.push(format!(
                    "{} {} Mbps ({})",
                    platform.label(),
                    format_rate(amount),
                    level.label()
                ));
            }
        }
        if export.discord {
            targets.push(format!("Discord {} MB", format_rate(export.discord_mb)));
        }
        if export.timeline {
            targets.push(format!("{} timeline", export.timeline_app.display_name()));
        }
        let audible = |muted: bool, level: u8| !muted && level > 0;
        let mut audio: Vec<&str> = Vec::new();
        if audible(export.game_muted, export.game_level)
            && montages.iter().any(|montage| {
                montage
                    .shots
                    .iter()
                    .any(|shot| self.has_audio(&shot.file_id))
            })
        {
            audio.push("Game");
        }
        if audible(export.music_muted, export.music_level) && self.project.music.is_some() {
            audio.push("Song");
        }
        rows.push(
            TextBlock::new()
                .text(if audio.is_empty() {
                    "Audio: None".to_string()
                } else {
                    format!("Audio: {}", audio.join(", "))
                })
                .font_size(12.0)
                .opacity(0.72)
                .into(),
        );
        rows.push(
            TextBlock::new()
                .text(format!("Outputs: {}", targets.join(", ")))
                .font_size(12.0)
                .opacity(0.72)
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        );
        let missing_sources = self
            .project
            .included_shots()
            .iter()
            .filter(|shot| {
                self.project
                    .file(&shot.source)
                    .is_some_and(|file| !file.exists())
            })
            .count();
        if missing_sources > 0 {
            rows.push(
                TextBlock::new()
                    .text(format!("{missing_sources} shots have missing sources"))
                    .font_size(12.0)
                    .foreground(ThemeBrush::SystemCritical)
                    .into(),
            );
        }
        let estimated = estimated_output_bytes(&self.project);
        if estimated > 0 {
            rows.push(
                TextBlock::new()
                    .text(format!("Estimated size: {}", format_bytes(estimated)))
                    .font_size(12.0)
                    .opacity(0.72)
                    .into(),
            );
        }
        let tasks = self.planned_task_count();
        rows.push(
            TextBlock::new()
                .text(format!("{tasks} tasks"))
                .font_size(12.0)
                .opacity(0.72)
                .into(),
        );
        // The export action itself sits bottom-right in the footer.
        card(StackPanel::new().spacing(10.0).children(rows).into())
    }
}

fn card_title(text: &str) -> View {
    TextBlock::new()
        .text(text)
        .font_size(14.0)
        .font_weight(FontWeight::SEMI_BOLD)
        .into()
}

/// The speaker button: the same on the tracks and on Export.
pub(crate) fn mute_button(
    muted: bool,
    name: &'static str,
    message: fn(bool) -> Message,
    context: &mut ViewContext<App>,
) -> View {
    Button::new()
        .style(ButtonStyle::Subtle)
        .width(24.0)
        .height(24.0)
        .min_width(24.0)
        .min_height(24.0)
        .padding(Thickness::uniform(0.0))
        .horizontal_content_alignment(HorizontalAlignment::Center)
        .vertical_content_alignment(VerticalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .automation_name(name)
        .content(
            FontIcon::new()
                // Segoe MDL2 Assets: E767 = Volume (sound on), E74F = Mute.
                .glyph(if muted { "\u{E74F}" } else { "\u{E767}" })
                .font_size(14.0)
                .foreground(ThemeBrush::PrimaryText),
        )
        .on_click(context.callback(move |()| message(!muted)))
        .tooltip(name)
}
