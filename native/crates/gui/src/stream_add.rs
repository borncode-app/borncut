//! "YouTube link": a finished video or stream, or a range of it, saved as an ordinary clip. The
//! dialog looks the video up while it is open; the download runs behind the editor and shows on
//! the Clips panel where imports do.

use std::path::{Path, PathBuf};

use borncut_core::CancelFlag;
use borncut_core::music::{find_qjs, find_ytdlp};
use borncut_core::stream::{
    ErrorKind, Fetched, Link, Progress as StreamProgress, Request, StreamError, Tools, VideoInfo,
    fetch_with_schedule, format_time, free_space, http_fetcher, lookup_with_schedule, parse_link,
    parse_time,
};
use borncut_core::ytdlp::{RetrySchedule, RetryStatus};
use windows_reactor::*;

use crate::{App, Message, Worker, card, detach_workers, panel::Panel, spawn_worker};

#[derive(Debug)]
pub(crate) enum Msg {
    Open,
    Link(String),
    Start(String),
    End(String),
    Looked(u64, Result<VideoInfo, StreamError>),
    LookupRetry(u64, RetryStatus),
    Closed(bool),
    Progress(u64, StreamProgress),
    Done(u64, Result<Fetched, StreamError>),
    Cancel,
    Retry,
    Dismiss,
}

#[derive(Default)]
struct Dialog {
    link: String,
    start: String,
    end: String,
    /// The video being looked up or shown.
    id: String,
    info: Option<Result<VideoInfo, StreamError>>,
    lookup: Option<(u64, CancelFlag, Worker)>,
    lookup_retry: Option<RetryStatus>,
}

#[derive(Clone)]
struct Wanted {
    id: String,
    start: f64,
    end: f64,
    dir: PathBuf,
}

struct Job {
    run: u64,
    wanted: Wanted,
    cancel: CancelFlag,
    percent: Option<f64>,
    joining: bool,
    retry: Option<RetryStatus>,
    worker: Worker,
}

#[derive(Default)]
pub(crate) struct StreamAdd {
    dialog: Option<Dialog>,
    job: Option<Job>,
    failed: Option<(Wanted, StreamError)>,
    /// The dialog to bring back, or the download to retry, once yt-dlp is installed.
    after_tools: Option<AfterTools>,
    run: u64,
}

enum AfterTools {
    Dialog(String, String, String),
    Retry(Wanted),
}

impl StreamAdd {
    #[cfg(test)]
    pub(crate) fn lookup_ready(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.info, Some(Ok(_))))
    }
    pub(crate) fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// Closes the dialog and hands back its lookup.
    pub(crate) fn close_dialog(&mut self) -> Vec<Worker> {
        match self.dialog.take().and_then(|dialog| dialog.lookup) {
            Some((_, cancel, worker)) => {
                cancel.cancel();
                vec![worker]
            }
            None => Vec::new(),
        }
    }

    /// Cancels everything and hands back the workers; the download removes its partial files.
    pub(crate) fn stop(&mut self) -> Vec<Worker> {
        let mut workers = self.close_dialog();
        if let Some(job) = self.job.take() {
            job.cancel.cancel();
            workers.push(job.worker);
        }
        self.failed = None;
        self.after_tools = None;
        self.run += 1;
        workers
    }

    pub(crate) fn running(&self) -> Option<&Worker> {
        self.job.as_ref().map(|job| &job.worker)
    }
}

fn tools(ffmpeg: Option<&PathBuf>) -> Option<Tools> {
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let ytdlp = find_ytdlp(app_dir.as_deref())?;
    let qjs = find_qjs(app_dir.as_deref(), &ytdlp)?;
    Some(Tools {
        ytdlp,
        qjs,
        ffmpeg: ffmpeg?.clone(),
    })
}

/// The range the two fields ask for, or the short reason it is not one.
fn range(start: &str, end: &str, duration: f64) -> Result<(f64, f64), &'static str> {
    let field = |text: &str, empty: f64| {
        if text.trim().is_empty() {
            Some(empty)
        } else {
            parse_time(text)
        }
    };
    let (Some(start), Some(end)) = (field(start, 0.0), field(end, duration)) else {
        return Err("Invalid time");
    };
    // The End field holds whole seconds of a length that has a fraction.
    let end = if end >= duration.floor() && end <= duration + 1.0 {
        duration
    } else {
        end
    };
    if start >= duration || end > duration + 1.0 {
        Err("Past the end of the video")
    } else if end - start < 1.0 {
        Err("End must be after Start")
    } else {
        Ok((start, end))
    }
}

fn size_label(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{} MB", mb.round().max(1.0) as u64)
    }
}

impl App {
    fn stream_dir(&self) -> PathBuf {
        self.current_out_dir().join("YouTube")
    }

    pub(crate) fn on_stream(&mut self, message: Msg, context: &ComponentContext<Self>) {
        match message {
            Msg::Open => {
                if self.stream.dialog_open()
                    || self.stream.job.is_some()
                    || self.stream.after_tools.is_some()
                {
                    return;
                }
                let link = crate::add_media::clipboard_text()
                    .filter(|text| parse_link(text).is_some())
                    .unwrap_or_default();
                self.stream.dialog = Some(Dialog::default());
                self.stream_link(link.trim().to_string(), context);
            }
            Msg::Link(text) => self.stream_link(text, context),
            Msg::Start(text) => {
                if let Some(dialog) = &mut self.stream.dialog {
                    dialog.start = text;
                }
            }
            Msg::End(text) => {
                if let Some(dialog) = &mut self.stream.dialog {
                    dialog.end = text;
                }
            }
            Msg::Looked(run, result) => {
                if let Some(dialog) = &mut self.stream.dialog
                    && dialog.lookup.as_ref().is_some_and(|(at, ..)| *at == run)
                {
                    dialog.lookup = None;
                    dialog.lookup_retry = None;
                    if let Ok(info) = &result
                        && dialog.end.is_empty()
                    {
                        dialog.end = format_time(info.duration);
                    }
                    dialog.info = Some(result);
                }
            }
            Msg::LookupRetry(run, status) => {
                if let Some(dialog) = &mut self.stream.dialog
                    && dialog.lookup.as_ref().is_some_and(|(at, ..)| *at == run)
                {
                    dialog.lookup_retry = Some(status);
                }
            }
            Msg::Closed(add) => self.stream_closed(add, context),
            Msg::Progress(run, progress) => {
                if let Some(job) = &mut self.stream.job
                    && job.run == run
                {
                    match progress {
                        StreamProgress::Percent(percent) => {
                            job.joining = percent.is_none();
                            job.percent = percent;
                            job.retry = None;
                        }
                        StreamProgress::Retrying(status) => {
                            job.joining = false;
                            job.percent = None;
                            job.retry = Some(status);
                        }
                    }
                }
            }
            Msg::Done(run, result) => self.stream_done(run, result, context),
            Msg::Cancel => {
                if let Some(job) = &self.stream.job {
                    job.cancel.cancel();
                    job.worker.procs.terminate();
                }
                if self.stream.after_tools.take().is_some() {
                    let cancel = self.tools_cancel.clone();
                    self.cancel_tools(cancel.as_ref());
                }
            }
            Msg::Retry => {
                if let Some((wanted, error)) = self.stream.failed.take() {
                    if matches!(error.kind, ErrorKind::NeedsUpdate | ErrorKind::MissingTools) {
                        self.stream.after_tools = Some(AfterTools::Retry(wanted));
                        self.update(Message::ToolsGet, context);
                    } else {
                        self.stream_start(wanted, None, context);
                    }
                }
            }
            Msg::Dismiss => self.stream.failed = None,
        }
    }

    /// Takes the link field's text and looks a new video up.
    fn stream_link(&mut self, text: String, context: &ComponentContext<Self>) {
        let tools = tools(self.ffmpeg.as_ref());
        let run = self.stream.run + 1;
        let Some(dialog) = &mut self.stream.dialog else {
            return;
        };
        dialog.link = text;
        let link = parse_link(&dialog.link);
        let id = link.as_ref().map_or("", |link| link.id.as_str());
        if id == dialog.id {
            return;
        }
        if let Some((_, cancel, worker)) = dialog.lookup.take() {
            cancel.cancel();
            worker.procs.terminate();
            detach_workers(vec![worker]);
        }
        dialog.id = id.to_string();
        dialog.info = None;
        dialog.lookup_retry = None;
        dialog.end.clear();
        dialog.start = link
            .as_ref()
            .and_then(|Link { start, .. }| *start)
            .map_or_else(|| "0:00".to_string(), format_time);
        if id.is_empty() {
            return;
        }
        let Some(tools) = tools else {
            return;
        };
        let cancel = CancelFlag::new();
        let stop = cancel.clone();
        let id = id.to_string();
        let completion = context.completion();
        let worker = spawn_worker(move || {
            let progress_completion = completion.clone();
            let result = lookup_with_schedule(
                &tools,
                &id,
                &stop,
                &RetrySchedule::standard(),
                |status| {
                    let _ = progress_completion
                        .clone()
                        .complete(Message::Stream(Msg::LookupRetry(run, status)));
                },
            );
            let _ = completion.complete(Message::Stream(Msg::Looked(run, result)));
        });
        dialog.lookup = Some((run, cancel, worker));
        self.stream.run = run;
    }

    fn stream_closed(&mut self, add: bool, context: &ComponentContext<Self>) {
        let Some(mut dialog) = self.stream.dialog.take() else {
            return;
        };
        if let Some((_, cancel, worker)) = dialog.lookup.take() {
            cancel.cancel();
            worker.procs.terminate();
            detach_workers(vec![worker]);
        }
        if !add || dialog.id.is_empty() {
            return;
        }
        let update = matches!(&dialog.info, Some(Err(error))
            if matches!(error.kind, ErrorKind::NeedsUpdate | ErrorKind::MissingTools));
        if update || tools(self.ffmpeg.as_ref()).is_none() {
            if self.ffmpeg.is_none() {
                self.ffmpeg_missing();
                return;
            }
            self.stream.after_tools =
                Some(AfterTools::Dialog(dialog.link, dialog.start, dialog.end));
            self.show_panel(Panel::Clips);
            self.update(Message::ToolsGet, context);
            return;
        }
        let Some(Ok(info)) = dialog.info else {
            return;
        };
        let Ok((start, end)) = range(&dialog.start, &dialog.end, info.duration) else {
            return;
        };
        let wanted = Wanted {
            id: dialog.id,
            start,
            end,
            dir: self.stream_dir(),
        };
        self.stream_start(wanted, Some(info), context);
    }

    /// Downloads `wanted`. Without `info` (a retry) the video is looked up again, since its
    /// addresses expire.
    fn stream_start(
        &mut self,
        wanted: Wanted,
        info: Option<VideoInfo>,
        context: &ComponentContext<Self>,
    ) {
        if self.stream.job.is_some() {
            return;
        }
        let Some(tools) = tools(self.ffmpeg.as_ref()) else {
            self.stream.failed = Some((
                wanted,
                StreamError {
                    kind: ErrorKind::MissingTools,
                    message: "yt-dlp is missing".to_string(),
                    details: String::new(),
                },
            ));
            return;
        };
        self.stream.failed = None;
        self.stream.run += 1;
        let run = self.stream.run;
        let cancel = CancelFlag::new();
        let stop = cancel.clone();
        let asked = wanted.clone();
        let completion = context.completion();
        let worker = spawn_worker(move || {
            let report = completion.clone();
            let mut last: Option<StreamProgress> = None;
            let mut report_progress = |progress: StreamProgress| {
                let key = match progress {
                    StreamProgress::Percent(percent) => {
                        StreamProgress::Percent(percent.map(|p| p as u32 as f64))
                    }
                    StreamProgress::Retrying(status) => StreamProgress::Retrying(status),
                };
                if last != Some(key) {
                    last = Some(key);
                    let _ = report
                        .clone()
                        .complete(Message::Stream(Msg::Progress(run, progress)));
                }
            };
            let looked_up = info.map_or_else(
                || {
                    lookup_with_schedule(
                        &tools,
                        &asked.id,
                        &stop,
                        &RetrySchedule::standard(),
                        |status| {
                            report_progress(StreamProgress::Retrying(status));
                        },
                    )
                },
                Ok,
            );
            let result = looked_up.and_then(|info| {
                let request = Request {
                    tools,
                    info,
                    start: asked.start,
                    end: asked.end,
                    dir: asked.dir,
                };
                fetch_with_schedule(
                    &request,
                    &http_fetcher(),
                    &stop,
                    &RetrySchedule::standard(),
                    report_progress,
                )
            });
            let _ = completion.complete(Message::Stream(Msg::Done(run, result)));
        });
        self.stream.job = Some(Job {
            run,
            wanted,
            cancel,
            percent: Some(0.0),
            joining: false,
            retry: None,
            worker,
        });
        self.show_panel(Panel::Clips);
    }

    fn stream_done(
        &mut self,
        run: u64,
        result: Result<Fetched, StreamError>,
        context: &ComponentContext<Self>,
    ) {
        if self.stream.job.as_ref().is_none_or(|job| job.run != run) {
            return;
        }
        let job = self.stream.job.take().expect("matching download");
        if job.cancel.is_cancelled() || !self.keep_draft_lock() {
            return;
        }
        match result {
            Ok(fetched) => {
                self.project
                    .links
                    .insert(fetched.path.to_string_lossy().into_owned(), fetched.link);
                self.persist_draft();
                // From here it is a file like any other: read, recognised and analysed.
                self.begin_scan(vec![fetched.path], context);
            }
            Err(error) if error.kind == ErrorKind::Cancelled => {}
            Err(error) => self.stream.failed = Some((job.wanted, error)),
        }
    }

    /// Called when the yt-dlp download ends. True when this dialog or download was waiting.
    pub(crate) fn stream_tools_done(
        &mut self,
        failure: Option<&str>,
        context: &ComponentContext<Self>,
    ) -> bool {
        let Some(after) = self.stream.after_tools.take() else {
            return false;
        };
        match (after, failure) {
            (AfterTools::Dialog(link, start, end), None) => {
                self.stream.dialog = Some(Dialog::default());
                self.stream_link(link, context);
                if let Some(dialog) = &mut self.stream.dialog {
                    dialog.start = start;
                    dialog.end = end;
                }
            }
            (AfterTools::Retry(wanted), None) => self.stream_start(wanted, None, context),
            (AfterTools::Retry(wanted), Some(why)) => {
                self.stream.failed = Some((
                    wanted,
                    StreamError {
                        kind: ErrorKind::MissingTools,
                        message: format!("Couldn't download yt-dlp: {why}"),
                        details: String::new(),
                    },
                ));
            }
            (AfterTools::Dialog(..), Some(why)) => {
                self.notice = Some(crate::Notice::warning(
                    "Couldn't download yt-dlp",
                    why.to_string(),
                ));
            }
        }
        true
    }

    /// Progress or failure at the top of the Clips panel.
    pub(crate) fn stream_card(&self, context: &mut ViewContext<Self>) -> Option<View> {
        let button = |label: &'static str, make: fn() -> Msg, context: &mut ViewContext<Self>| {
            Button::new()
                .content(label)
                .automation_name(format!("{label} download"))
                .on_click(context.callback(move |()| Message::Stream(make())))
        };
        let (text, percent, running) = if let Some(job) = &self.stream.job {
            let text = match (job.retry, job.percent) {
                (Some(status), _) => status.text(),
                (None, _) if job.joining => "Joining".to_string(),
                (None, Some(percent)) => {
                    format!("Downloading {}%", percent.clamp(0.0, 100.0) as u32)
                }
                (None, None) => "Downloading".to_string(),
            };
            let percent = if job.retry.is_some() {
                None
            } else {
                job.percent
            };
            (text, percent, true)
        } else if self.stream.after_tools.is_some() {
            let tools = self.tools_job.as_ref();
            let text = match tools.and_then(|job| job.percent) {
                Some(percent) => format!("Downloading yt-dlp {}%", percent.round() as u32),
                None => "Downloading yt-dlp".to_string(),
            };
            (text, tools.and_then(|job| job.percent), true)
        } else {
            let (_, error) = self.stream.failed.as_ref()?;
            (error.message.clone(), None, false)
        };
        let mut rows: Vec<View> = vec![
            TextBlock::new()
                .text(text)
                .font_size(13.0)
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        ];
        let buttons: Vec<View> = if running {
            rows.push(
                ProgressBar::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .value(percent.unwrap_or(0.0).clamp(0.0, 100.0))
                    .is_indeterminate(percent.is_none())
                    .into(),
            );
            vec![button("Cancel", || Msg::Cancel, context).into()]
        } else {
            vec![
                button("Retry", || Msg::Retry, context).into(),
                button("Dismiss", || Msg::Dismiss, context).into(),
            ]
        };
        rows.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children(buttons)
                .into(),
        );
        Some(card(StackPanel::new().spacing(6.0).children(rows).into()))
    }

    pub(crate) fn stream_dialog(
        &self,
        dialog: ContentDialog,
        context: &mut ViewContext<Self>,
    ) -> ContentDialog {
        let Some(state) = &self.stream.dialog else {
            return dialog;
        };
        let line = |text: String| -> View {
            TextBlock::new()
                .text(text)
                .font_size(13.0)
                .text_wrapping(TextWrapping::Wrap)
                .into()
        };
        let field = |label: &'static str,
                     text: &str,
                     width: f64,
                     make: fn(String) -> Msg,
                     context: &mut ViewContext<Self>| {
            TextBox::new()
                .placeholder_text(label)
                .text(text)
                .width(width)
                .automation_name(label)
                .on_text_changed(context.callback(move |text: std::rc::Rc<str>| {
                    Message::Stream(make(text.to_string()))
                }))
        };
        let mut rows: Vec<View> =
            vec![field("YouTube link", &state.link, 360.0, Msg::Link, context).into()];
        let have_tools = tools(self.ffmpeg.as_ref()).is_some();
        let mut button = if have_tools { "Add" } else { "Get yt-dlp" };
        let mut enabled = !have_tools && !state.id.is_empty();
        if !state.link.is_empty() && state.id.is_empty() {
            rows.push(line("Invalid link".to_string()));
        }
        if state.lookup.is_some() {
            if let Some(status) = &state.lookup_retry {
                rows.push(line(status.text()));
            }
            rows.push(
                ProgressBar::new()
                    .is_indeterminate(true)
                    .width(360.0)
                    .into(),
            );
        }
        match &state.info {
            Some(Ok(info)) => {
                rows.push(line(info.title.clone()));
                rows.push(line(format_time(info.duration)));
                let start = field("Start", &state.start, 120.0, Msg::Start, context);
                let end = field("End", &state.end, 120.0, Msg::End, context);
                rows.push(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((start, end))
                        .into(),
                );
                match range(&state.start, &state.end, info.duration) {
                    Ok((start, end)) => {
                        let room = self.stream_space(info, start, end);
                        rows.push(line(size_label(info.estimate_bytes(start, end))));
                        if !room {
                            rows.push(line("Not enough disk space".to_string()));
                        } else if self.stream.job.is_some() {
                            rows.push(line("A download is running".to_string()));
                        }
                        enabled = room && self.stream.job.is_none();
                    }
                    Err(why) => rows.push(line(why.to_string())),
                }
            }
            Some(Err(error)) => {
                rows.push(line(error.message.clone()));
                if matches!(error.kind, ErrorKind::NeedsUpdate) {
                    button = "Update yt-dlp";
                    enabled = true;
                }
            }
            None => {}
        }
        dialog
            .title("YouTube link")
            .primary_button_text(button)
            .is_primary_button_enabled(enabled)
            .default_button(ContentDialogButton::Primary)
            .close_button_text("Cancel")
            .content(StackPanel::new().spacing(8.0).width(360.0).children(rows))
            .on_closed(context.callback(|result: ContentDialogResult| {
                Message::Stream(Msg::Closed(result == ContentDialogResult::Primary))
            }))
    }

    /// Whether the output volume has room for the range.
    fn stream_space(&self, info: &VideoInfo, start: f64, end: f64) -> bool {
        let dir = self.stream_dir();
        let Some(tools) = tools(self.ffmpeg.as_ref()) else {
            return false;
        };
        let request = Request {
            tools,
            info: info.clone(),
            start,
            end,
            dir,
        };
        request.existing().is_some()
            || free_space(&request.dir).is_none_or(|free| free >= request.space_needed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_fields_make_a_range_or_say_why_not() {
        assert_eq!(range("", "", 600.5), Ok((0.0, 600.5)));
        assert_eq!(range("1:00", "2:00", 600.0), Ok((60.0, 120.0)));
        assert_eq!(range("0:00", "10:00", 600.5), Ok((0.0, 600.5)));
        assert_eq!(range("x", "", 600.0), Err("Invalid time"));
        assert_eq!(range("2:00", "1:00", 600.0), Err("End must be after Start"));
        assert_eq!(range("0", "11:00", 600.0), Err("Past the end of the video"));
        assert_eq!(size_label(115_000_000), "115 MB");
        assert_eq!(size_label(7_600_000_000), "7.6 GB");
    }
}
