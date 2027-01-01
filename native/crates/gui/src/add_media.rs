//! "Add media": videos and audio from files, a folder of videos, or a song from YouTube. The
//! project has one song, so a new one replaces it as one Undo step.

use std::path::{Path, PathBuf};

use borncut_core::model::{MusicRef, Project};
use borncut_core::music::{MusicError, MusicErrorKind, validate_youtube_url};
use borncut_core::{AUDIO_EXTENSIONS, CancelFlag};
use windows_reactor::*;

use crate::{App, Message, Notice, panel};

/// What a set of picked or dropped paths is for.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Routed {
    /// Videos, folders and anything unknown: the scan takes them or reports them.
    pub(crate) scan: Vec<PathBuf>,
    /// The first audio file.
    pub(crate) song: Option<PathBuf>,
    /// Further audio files, which are not used.
    pub(crate) extra_songs: usize,
}

fn is_audio(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        AUDIO_EXTENSIONS.contains(&extension.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

pub(crate) fn route(paths: Vec<PathBuf>) -> Routed {
    let mut routed = Routed::default();
    for path in paths {
        if !is_audio(&path) || path.is_dir() {
            routed.scan.push(path);
        } else if routed.song.is_none() {
            routed.song = Some(path);
        } else {
            routed.extra_songs += 1;
        }
    }
    routed
}

/// The clipboard's text, when it is one YouTube link.
pub(crate) fn youtube_link(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 2048 || text.chars().any(char::is_whitespace) {
        return None;
    }
    validate_youtube_url(text).ok()?;
    Some(text.to_string())
}

pub(crate) fn clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    // SAFETY: the clipboard is opened and closed on this thread; the handle belongs to the
    // clipboard, is locked while read and never read past its size.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(u32::from(CF_UNICODETEXT));
        let mut text = None;
        if !handle.is_null() {
            let data = GlobalLock(handle).cast::<u16>();
            if !data.is_null() {
                let units = std::slice::from_raw_parts(data, GlobalSize(handle) / 2);
                let end = units.iter().position(|&unit| unit == 0);
                text = Some(String::from_utf16_lossy(
                    &units[..end.unwrap_or(units.len())],
                ));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        text
    }
}

/// Puts `song` in the project's one song slot.
pub(crate) fn replace_song(project: &mut Project, song: MusicRef) {
    project.beat_grid = None;
    project.music = Some(song);
}

/// A song fetch or tool install that failed; the link is kept for Retry.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SongError {
    pub(crate) message: String,
    /// Retry first updates or installs the YouTube tools.
    pub(crate) needs_tools: bool,
}

/// `None` for a cancelled fetch, which is not a failure.
pub(crate) fn fetch_failure(error: &MusicError) -> Option<SongError> {
    let needs_tools = matches!(
        error.kind,
        MusicErrorKind::NeedsUpdate | MusicErrorKind::MissingTools
    );
    match error.kind {
        MusicErrorKind::Cancelled => None,
        _ => Some(SongError {
            message: error.message.clone(),
            needs_tools,
        }),
    }
}

/// Running or failed song work: the text and its one button.
struct SongStatus {
    text: String,
    percent: Option<f64>,
    button: (&'static str, &'static str, fn() -> Message),
    enabled: bool,
}

/// State of the YouTube dialog and of what follows it.
#[derive(Default)]
pub(crate) struct AddMedia {
    /// The dialog's link field while it is open.
    pub(crate) link: Option<String>,
    /// Fetch `song_url` once the tools are installed.
    pub(crate) fetch_after_tools: bool,
    pub(crate) error: Option<SongError>,
}

pub(crate) fn tools_missing() -> bool {
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    borncut_core::music::find_ytdlp(app_dir.as_deref())
        .and_then(|found| borncut_core::music::find_qjs(app_dir.as_deref(), &found))
        .is_none()
}

impl App {
    pub(crate) fn add_media_button(&self, context: &mut ViewContext<Self>) -> View {
        let menu = Menu::new(
            vec![
                MenuItem::item("files", "Add files\tCtrl+I"),
                MenuItem::item("folder", "Add folder"),
                MenuItem::item("link", "YouTube link"),
                MenuItem::item("youtube", "YouTube song"),
            ],
            context.callback(|key: Key| match key.as_str().unwrap_or_default() {
                "files" => Message::AddFiles,
                "folder" => Message::AddFolder,
                "link" => Message::Stream(crate::stream_add::Msg::Open),
                _ => Message::YouTubeOpen,
            }),
        );
        Button::new()
            .content("Add media")
            .automation_name("Add media")
            .is_enabled(!self.exporting())
            .menu(menu)
    }

    /// Picked or dropped paths: audio becomes the song, the rest goes through the scan.
    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>, context: &ComponentContext<Self>) {
        let epoch = self.epoch;
        let completion = context.completion();
        std::thread::spawn(move || {
            let _ = completion.complete(Message::Routed(epoch, route(paths)));
        });
    }

    pub(crate) fn add_routed(&mut self, routed: Routed, context: &ComponentContext<Self>) {
        let has_song = routed.song.is_some();
        let extra = routed.extra_songs;
        let song_name = routed.song.as_ref().and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        if let Some(song) = routed.song {
            self.set_song_file(song, context);
        }
        if !routed.scan.is_empty() {
            self.show_panel(panel::Panel::Clips);
            self.begin_scan(routed.scan, context);
        }
        if has_song {
            self.show_panel(panel::Panel::Song);
        }
        if extra > 0
            && let Some(name) = song_name
        {
            self.notice = Some(Notice::success(format!("Using {name}"), ""));
        }
    }

    pub(crate) fn open_youtube(&mut self) {
        let clipboard = clipboard_text().and_then(|text| youtube_link(&text));
        self.add_media.link = Some(clipboard.unwrap_or_else(|| self.song_url.clone()));
    }

    pub(crate) fn close_youtube(&mut self, add: bool, context: &ComponentContext<Self>) {
        let Some(link) = self.add_media.link.take() else {
            return;
        };
        if !add || link.trim().is_empty() {
            return;
        }
        self.song_url = link.trim().to_string();
        self.show_panel(panel::Panel::Song);
        self.retry_song(context);
    }

    /// Fetches `song_url`, installing the tools first when they are missing or out of date.
    pub(crate) fn retry_song(&mut self, context: &ComponentContext<Self>) {
        let needs_tools = self
            .add_media
            .error
            .take()
            .is_some_and(|error| error.needs_tools);
        if needs_tools || (validate_youtube_url(&self.song_url).is_ok() && tools_missing()) {
            self.add_media.fetch_after_tools = true;
            self.update(Message::ToolsGet, context);
        } else {
            self.update(Message::SongFetch, context);
        }
    }

    pub(crate) fn youtube_dialog(
        &self,
        dialog: ContentDialog,
        context: &mut ViewContext<Self>,
    ) -> ContentDialog {
        let link = self.add_media.link.clone().unwrap_or_default();
        dialog
            .title("YouTube")
            .primary_button_text(if tools_missing() {
                "Get yt-dlp and add"
            } else {
                "Add"
            })
            .default_button(ContentDialogButton::Primary)
            .close_button_text("Cancel")
            .content(
                TextBox::new()
                    .placeholder_text("YouTube link")
                    .text(link)
                    .width(360.0)
                    .automation_name("YouTube link")
                    .on_text_changed(
                        context.callback(|text: std::rc::Rc<str>| {
                            Message::YouTubeLink(text.to_string())
                        }),
                    ),
            )
            .on_closed(context.callback(|result: ContentDialogResult| {
                Message::YouTubeClosed(matches!(result, ContentDialogResult::Primary))
            }))
    }

    fn song_status(&self) -> Option<SongStatus> {
        let cancel: fn() -> Message = || Message::SongCancel;
        let cancel_tools: fn() -> Message = || Message::ToolsCancel;
        let with = |text: &str, percent: Option<f64>| match percent {
            Some(percent) => format!("{text} {}%", percent.round().clamp(0.0, 100.0) as i64),
            None => text.to_string(),
        };
        if let Some(fetch) = &self.song_fetch {
            Some(SongStatus {
                text: with(&fetch.phase, fetch.percent),
                percent: fetch.percent,
                button: ("Cancel", "Cancel song fetch", cancel),
                enabled: !fetch.cancelling,
            })
        } else if let Some(job) = &self.tools_job {
            Some(SongStatus {
                text: with(&job.label, job.percent),
                percent: job.percent,
                button: ("Cancel", "Cancel yt-dlp download", cancel_tools),
                enabled: true,
            })
        } else {
            self.add_media.error.as_ref().map(|error| SongStatus {
                text: error.message.clone(),
                percent: None,
                button: ("Retry", "Retry song", || Message::SongRetry),
                enabled: true,
            })
        }
    }

    /// Progress or failure in the Song panel.
    pub(crate) fn song_status_panel(&self, context: &mut ViewContext<Self>) -> Option<View> {
        let status = self.song_status()?;
        let (label, name, message) = status.button;
        let running = self.add_media.error.is_none() || self.song_fetch.is_some();
        let mut rows: Vec<View> = vec![
            TextBlock::new()
                .text(status.text)
                .font_size(13.0)
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        ];
        if running {
            rows.push(
                ProgressBar::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .value(status.percent.unwrap_or(0.0).clamp(0.0, 100.0))
                    .is_indeterminate(status.percent.is_none())
                    .into(),
            );
        }
        rows.push(
            Button::new()
                .content(label)
                .automation_name(name)
                .is_enabled(status.enabled)
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_click(context.callback(move |()| message()))
                .into(),
        );
        Some(StackPanel::new().spacing(6.0).children(rows).into())
    }

    /// The same on the timeline's Song row.
    pub(crate) fn song_status_row(&self, context: &mut ViewContext<Self>) -> Option<View> {
        let status = self.song_status()?;
        let (label, name, message) = status.button;
        Some(
            Border::new()
                .background(ThemeBrush::CardBackground)
                .padding(Thickness::xy(8.0, 0.0))
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((
                            TextBlock::new()
                                .text(status.text)
                                .font_size(12.0)
                                .max_width(360.0)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .vertical_alignment(VerticalAlignment::Center),
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .content(TextBlock::new().text(label).font_size(12.0))
                                .height(24.0)
                                .min_height(24.0)
                                .min_width(0.0)
                                .padding(Thickness::xy(8.0, 0.0))
                                .automation_name(format!("{name}, timeline"))
                                .is_enabled(status.enabled)
                                .on_click(context.callback(move |()| message())),
                        )),
                )
                .into(),
        )
    }

    /// A fetch cancelled from either place also drops a pending one.
    pub(crate) fn cancel_tools(&mut self, cancel: Option<&CancelFlag>) {
        self.add_media.fetch_after_tools = false;
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::edit_snapshot_of;
    use borncut_core::model::History;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn song(name: &str) -> MusicRef {
        MusicRef {
            path: PathBuf::from(name),
            title: name.into(),
            duration: 10.0,
            offset: 0.0,
            source_url: None,
            end: None,
            beat_markers: Vec::new(),
        }
    }

    #[test]
    fn files_are_routed_by_type() {
        let routed = route(paths(&[
            "a.MP4", "b.mp3", "c.mkv", "d.WAV", "e.flac", "f.txt",
        ]));
        assert_eq!(routed.scan, paths(&["a.MP4", "c.mkv", "f.txt"]));
        assert_eq!(routed.song, Some(PathBuf::from("b.mp3")));
        assert_eq!(routed.extra_songs, 2);
        assert_eq!(route(paths(&["a.mp4"])).song, None);
        assert!(route(paths(&["b.ogg"])).scan.is_empty());
    }

    #[test]
    fn only_a_youtube_link_is_taken_from_the_clipboard() {
        assert_eq!(
            youtube_link("  https://youtu.be/dQw4w9WgXcQ\r\n").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ")
        );
        assert!(youtube_link("https://www.youtube.com/watch?v=dQw4w9WgXcQ").is_some());
        assert!(youtube_link("https://example.com/watch?v=dQw4w9WgXcQ").is_none());
        assert!(youtube_link("see https://youtu.be/dQw4w9WgXcQ").is_none());
        assert!(youtube_link("").is_none());
    }

    #[test]
    fn a_new_song_replaces_the_old_one_and_undo_brings_it_back() {
        let mut project = Project::default();
        replace_song(&mut project, song("one.mp3"));
        let mut history = History::new(8);
        history.record(edit_snapshot_of(&project));
        replace_song(&mut project, song("two.mp3"));
        assert_eq!(
            project.music.as_ref().map(|m| m.title.as_str()),
            Some("two.mp3")
        );
        let undone = history.undo(edit_snapshot_of(&project)).expect("one step");
        assert_eq!(
            undone.music.map(|music| music.title).as_deref(),
            Some("one.mp3")
        );
    }

    #[test]
    fn cancelling_is_not_a_failure_and_a_failure_says_what_retry_needs() {
        let error = |kind| MusicError {
            kind,
            message: "No".into(),
            details: String::new(),
        };
        assert_eq!(fetch_failure(&error(MusicErrorKind::Cancelled)), None);
        assert!(
            !fetch_failure(&error(MusicErrorKind::InvalidUrl))
                .unwrap()
                .needs_tools
        );
        assert!(
            fetch_failure(&error(MusicErrorKind::NeedsUpdate))
                .unwrap()
                .needs_tools
        );
        assert!(
            fetch_failure(&error(MusicErrorKind::MissingTools))
                .unwrap()
                .needs_tools
        );
    }
}
