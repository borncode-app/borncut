//! The export running behind the editor: a snapshot of the project, its progress and outcome,
//! and the status line at the bottom of the window. Later edits, and leaving the project, do not
//! touch it. One export at a time; there is no queue.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use borncut_core::CancelFlag;
use borncut_core::model::Project;
use windows_reactor::*;

use crate::{App, Message, fact_percent};

/// Height of the status line, taken from the room the editor has.
pub(crate) const STATUS_HEIGHT: f64 = 45.0;

/// Everything the export reads, as it was when Export was pressed.
pub(crate) struct Snapshot {
    pub name: String,
    pub project: Project,
    pub out_dir: PathBuf,
    pub ffmpeg: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) enum ExportEvent {
    Started {
        index: usize,
        total: usize,
    },
    Progress {
        percent: f64,
        /// Time left for the whole export, e.g. `2 min 15 s left`, or `None` when not known.
        remaining: Option<String>,
    },
    /// An output is finished; `label` names it so that Retry does not make it again.
    Done {
        label: String,
        /// Clips of an editor timeline that are not 60 fps.
        vfr: Vec<String>,
    },
    Failed {
        label: String,
        message: String,
        details: String,
    },
    Cancelled,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum State {
    Running { cancelling: bool },
    Cancelled,
    Exported { vfr: Vec<String> },
    Failed { message: String, details: String },
}

struct Job {
    snapshot: Arc<Snapshot>,
    state: State,
    cancel: CancelFlag,
    index: usize,
    total: usize,
    percent: f64,
    remaining: Option<String>,
    /// Outputs finished, over every attempt.
    done: HashSet<String>,
    vfr: Vec<String>,
    failures: Vec<(String, String, String)>,
    /// The worker stopped for a cancel.
    cancelled: bool,
}

/// What a worker needs to run.
pub(crate) struct Run {
    pub run: u64,
    pub snapshot: Arc<Snapshot>,
    pub cancel: CancelFlag,
    pub skip: HashSet<String>,
}

#[derive(Default)]
pub(crate) struct ExportJobs {
    job: Option<Job>,
    run: u64,
}

impl ExportJobs {
    pub(crate) fn running(&self) -> bool {
        matches!(self.state(), Some(State::Running { .. }))
    }

    pub(crate) fn visible(&self) -> bool {
        self.job.is_some()
    }

    pub(crate) fn state(&self) -> Option<&State> {
        self.job.as_ref().map(|job| &job.state)
    }

    /// Where the finished files are, when there are any.
    pub(crate) fn out_dir(&self) -> Option<PathBuf> {
        let job = self.job.as_ref()?;
        (!job.done.is_empty()).then(|| job.snapshot.out_dir.clone())
    }

    /// Whole percent over all outputs; `None` before the first one starts.
    pub(crate) fn percent(&self) -> Option<f64> {
        let job = self.job.as_ref()?;
        (job.total > 0).then(|| {
            let done = job.index.saturating_sub(1) as f64 + job.percent / 100.0;
            (done / job.total as f64 * 100.0).clamp(0.0, 100.0).floor()
        })
    }

    /// Takes a new export on, unless one is running. A finished status is replaced.
    pub(crate) fn start(&mut self, snapshot: Snapshot) -> Option<Run> {
        if self.running() {
            return None;
        }
        Some(self.begin(Arc::new(snapshot), HashSet::new()))
    }

    /// Runs a failed export again: the same snapshot, without the outputs already made.
    pub(crate) fn retry(&mut self) -> Option<Run> {
        if !matches!(self.state(), Some(State::Failed { .. })) {
            return None;
        }
        let job = self.job.take()?;
        Some(self.begin(job.snapshot, job.done))
    }

    fn begin(&mut self, snapshot: Arc<Snapshot>, done: HashSet<String>) -> Run {
        self.run += 1;
        let cancel = CancelFlag::new();
        self.job = Some(Job {
            snapshot: Arc::clone(&snapshot),
            state: State::Running { cancelling: false },
            cancel: cancel.clone(),
            index: 0,
            total: 0,
            percent: 0.0,
            remaining: None,
            done: done.clone(),
            vfr: Vec::new(),
            failures: Vec::new(),
            cancelled: false,
        });
        Run {
            run: self.run,
            snapshot,
            cancel,
            skip: done,
        }
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(job) = &mut self.job
            && let State::Running { cancelling } = &mut job.state
        {
            *cancelling = true;
            job.cancel.cancel();
        }
    }

    pub(crate) fn dismiss(&mut self) {
        if !self.running() {
            self.job = None;
        }
    }

    /// Returns whether this event ended the run.
    pub(crate) fn on_event(&mut self, run: u64, event: ExportEvent) -> bool {
        if run != self.run || !self.running() {
            return false;
        }
        let Some(job) = &mut self.job else {
            return false;
        };
        match event {
            ExportEvent::Started { index, total } => {
                (job.index, job.total, job.percent) = (index, total, 0.0);
            }
            ExportEvent::Progress { percent, remaining } => {
                job.percent = percent;
                job.remaining = remaining;
            }
            ExportEvent::Done { label, vfr } => {
                job.remaining = None;
                job.done.insert(label);
                job.vfr.extend(vfr);
            }
            ExportEvent::Failed {
                label,
                message,
                details,
            } => {
                job.remaining = None;
                job.failures.push((label, message, details));
            }
            ExportEvent::Cancelled => {
                job.remaining = None;
                job.cancelled = true;
            }
            ExportEvent::Finished => {
                if job.cancelled || job.cancel.is_cancelled() {
                    job.state = State::Cancelled;
                } else if let Some((_, message, _)) = job.failures.first() {
                    let message = message.clone();
                    let details = job
                        .failures
                        .iter()
                        .map(|(label, _, details)| format!("{label}\n{details}"))
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    job.state = State::Failed { message, details };
                } else {
                    job.state = State::Exported {
                        vfr: std::mem::take(&mut job.vfr),
                    };
                }
                return true;
            }
        }
        false
    }
}

impl App {
    pub(crate) fn show_export_details(&mut self) {
        if let Some(job) = &self.export.job
            && let State::Failed { message, details } = &job.state
        {
            self.notice = Some(crate::Notice::error(
                "Export failed",
                message.clone(),
                tail(details),
            ));
        }
    }

    /// The status line: name and percent with Cancel, then Exported or the error.
    pub(crate) fn export_status(&self, context: &mut ViewContext<Self>) -> Option<View> {
        let job = self.export.job.as_ref()?;
        let name = job.snapshot.name.clone();
        let line = |text: String| {
            TextBlock::new()
                .text(text)
                .font_size(13.0)
                .vertical_alignment(VerticalAlignment::Center)
                .text_trimming(TextTrimming::CharacterEllipsis)
        };
        let dismiss = |context: &mut ViewContext<Self>| -> View {
            Button::new()
                .style(ButtonStyle::Subtle)
                .content(FontIcon::new().glyph("\u{E711}").font_size(12.0))
                .automation_name("Dismiss export")
                .on_click(context.callback(|()| Message::ExportDismiss))
                .tooltip("Dismiss")
        };
        let mut actions: Vec<View> = Vec::new();
        let text: View = match &job.state {
            State::Running { cancelling } => {
                let percent = self.export.percent();
                actions.push(
                    Border::new()
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(
                            ProgressBar::new()
                                .minimum(0.0)
                                .maximum(100.0)
                                .width(160.0)
                                .value(percent.unwrap_or(0.0))
                                .is_indeterminate(percent.is_none()),
                        )
                        .into(),
                );
                actions.push(
                    line(percent.map(fact_percent).unwrap_or_default())
                        .width(36.0)
                        .into(),
                );
                if let Some(remaining) = &job.remaining {
                    actions.push(line(remaining.clone()).into());
                }
                actions.push(
                    Button::new()
                        .content("Cancel")
                        .automation_name("Cancel export")
                        .is_enabled(!cancelling)
                        .on_click(context.callback(|()| Message::ExportCancel))
                        .into(),
                );
                line(format!("Exporting {name}")).into()
            }
            State::Cancelled => {
                actions.push(dismiss(context));
                line(format!("Export cancelled: {name}")).into()
            }
            State::Exported { vfr } => {
                actions.push(
                    Button::new()
                        .content("Open folder")
                        .automation_name("Open export folder")
                        .on_click(context.callback(|()| Message::ExportOpenFolder))
                        .into(),
                );
                actions.push(dismiss(context));
                if vfr.is_empty() {
                    line(format!("Exported {name}")).into()
                } else {
                    let text = format!("Exported {name}. Not 60 fps: {}", vfr.join(", "));
                    line(text.clone()).tooltip(text)
                }
            }
            State::Failed { message, details } => {
                actions.push(
                    Button::new()
                        .content("Retry")
                        .automation_name("Retry export")
                        .on_click(context.callback(|()| Message::ExportRetry))
                        .into(),
                );
                if !job.done.is_empty() {
                    actions.push(
                        Button::new()
                            .content("Open folder")
                            .automation_name("Open export folder")
                            .on_click(context.callback(|()| Message::ExportOpenFolder))
                            .into(),
                    );
                }
                actions.push(dismiss(context));
                if !details.trim().is_empty() && matches!(self.screen, crate::Screen::Main) {
                    actions.push(
                        Button::new()
                            .content("Details")
                            .automation_name("Export details")
                            .on_click(context.callback(|()| Message::ExportDetails))
                            .into(),
                    );
                }
                line(format!("{name}: {message}"))
                    .foreground(ThemeBrush::SystemCritical)
                    .tooltip(message.clone())
            }
        };
        Some(
            Border::new()
                .height(STATUS_HEIGHT)
                .padding(Thickness::new(20.0, 0.0, 20.0, 0.0))
                .background(ThemeBrush::CardBackground)
                .border_brush(ThemeBrush::CardStroke)
                .border_thickness(Thickness::new(0.0, 1.0, 0.0, 0.0))
                .content(
                    Grid::new()
                        .columns([GridLength::STAR, GridLength::Auto])
                        .column_spacing(12.0)
                        .children((
                            text,
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(1)
                                .children(actions),
                        )),
                )
                .into(),
        )
    }
}

/// The end of an FFmpeg log, short enough for a tooltip.
fn tail(details: &str) -> String {
    let lines: Vec<&str> = details.lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(name: &str, project: &Project) -> Snapshot {
        Snapshot {
            name: name.to_string(),
            project: project.clone(),
            out_dir: PathBuf::from("out"),
            ffmpeg: PathBuf::from("ffmpeg"),
        }
    }

    fn done(label: &str) -> ExportEvent {
        ExportEvent::Done {
            label: label.to_string(),
            vfr: Vec::new(),
        }
    }

    fn failed(label: &str) -> ExportEvent {
        ExportEvent::Failed {
            label: label.to_string(),
            message: "Export failed.".to_string(),
            details: "boom".to_string(),
        }
    }

    #[test]
    fn later_edits_and_another_project_leave_the_snapshot_alone() {
        let mut project = Project {
            name: "one".to_string(),
            ..Default::default()
        };
        project.export.bitrate_mbps = 9.0;
        let mut jobs = ExportJobs::default();
        let run = jobs.start(snapshot("one", &project)).unwrap();
        project.export.bitrate_mbps = 30.0;
        project = Project::default();
        assert_eq!(run.snapshot.project.export.bitrate_mbps, 9.0);
        assert_eq!(run.snapshot.project.name, "one");
        drop(project);
        assert!(jobs.running());
    }

    #[test]
    fn a_second_export_is_blocked_while_one_runs() {
        let project = Project::default();
        let mut jobs = ExportJobs::default();
        let first = jobs.start(snapshot("a", &project)).unwrap();
        assert!(jobs.start(snapshot("b", &project)).is_none());
        jobs.dismiss();
        assert!(jobs.running(), "dismiss does not stop a running export");
        jobs.on_event(first.run, ExportEvent::Finished);
        assert!(jobs.start(snapshot("b", &project)).is_some());
    }

    #[test]
    fn cancel_signals_the_worker_and_reports_cancelled_when_it_returns() {
        let mut jobs = ExportJobs::default();
        let run = jobs.start(snapshot("a", &Project::default())).unwrap();
        jobs.cancel();
        assert!(run.cancel.is_cancelled());
        assert_eq!(jobs.state(), Some(&State::Running { cancelling: true }));
        jobs.on_event(run.run, ExportEvent::Cancelled);
        assert!(jobs.on_event(run.run, ExportEvent::Finished));
        assert_eq!(jobs.state(), Some(&State::Cancelled));
        jobs.dismiss();
        assert!(!jobs.visible());
    }

    #[test]
    fn late_cancel_wins_over_a_queued_finish_even_without_worker_acknowledgment() {
        let mut jobs = ExportJobs::default();
        let run = jobs.start(snapshot("a", &Project::default())).unwrap();
        jobs.on_event(run.run, done("only output"));
        jobs.cancel();
        assert!(jobs.on_event(run.run, ExportEvent::Finished));
        assert_eq!(jobs.state(), Some(&State::Cancelled));
        assert!(jobs.out_dir().is_some());
        assert!(jobs.start(snapshot("b", &Project::default())).is_some());
    }

    #[test]
    fn a_failure_keeps_what_was_made_and_retry_skips_it() {
        let mut jobs = ExportJobs::default();
        let run = jobs.start(snapshot("a", &Project::default())).unwrap();
        jobs.on_event(run.run, done("youtube"));
        jobs.on_event(run.run, failed("vertical"));
        jobs.on_event(run.run, ExportEvent::Finished);
        assert!(matches!(jobs.state(), Some(State::Failed { .. })));
        assert!(jobs.out_dir().is_some());
        let again = jobs.retry().unwrap();
        assert!(again.skip.contains("youtube") && again.skip.len() == 1);
        assert!(Arc::ptr_eq(&again.snapshot, &run.snapshot));
        assert!(jobs.retry().is_none(), "nothing to retry while it runs");
        // A late message of the first run is ignored.
        jobs.on_event(run.run, ExportEvent::Finished);
        assert!(jobs.running());
        jobs.on_event(again.run, done("vertical"));
        jobs.on_event(again.run, ExportEvent::Finished);
        assert_eq!(jobs.state(), Some(&State::Exported { vfr: Vec::new() }));
        jobs.dismiss();
        assert!(!jobs.visible());
    }

    #[test]
    fn percent_runs_over_all_outputs() {
        let mut jobs = ExportJobs::default();
        let run = jobs.start(snapshot("a", &Project::default())).unwrap();
        assert_eq!(jobs.percent(), None);
        jobs.on_event(run.run, ExportEvent::Started { index: 2, total: 4 });
        jobs.on_event(
            run.run,
            ExportEvent::Progress {
                percent: 50.0,
                remaining: Some("45 s left".to_string()),
            },
        );
        assert_eq!(jobs.percent(), Some(37.0));
        assert_eq!(
            jobs.job.as_ref().unwrap().remaining.as_deref(),
            Some("45 s left")
        );
        jobs.on_event(run.run, ExportEvent::Started { index: 3, total: 4 });
        jobs.on_event(
            run.run,
            ExportEvent::Progress {
                percent: 10.0,
                remaining: Some("Finishing".to_string()),
            },
        );
        assert_eq!(
            jobs.job.as_ref().unwrap().remaining.as_deref(),
            Some("Finishing")
        );
        jobs.on_event(run.run, done("third"));
        assert_eq!(jobs.job.as_ref().unwrap().remaining, None);
    }
}
