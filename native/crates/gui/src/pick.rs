//! Stars and "Pick best". Picking asks first; the confirmed pick is one undo step.

use borncut_core::beats::{BeatMap, song_beats};
use borncut_core::model::Project;
use borncut_core::pick::{PickPlan, apply_plan, plan_length, plan_song};
use borncut_core::{CancelFlag, FPS_NUM};
use windows_reactor::*;

use crate::selection;
use crate::{App, Message, UiError, Worker, spawn_worker};

/// The lengths on offer without a song, in seconds.
const FIXED: [u32; 5] = [30, 60, 90, 120, 180];
/// 1:00 to start with.
const DEFAULT: usize = 1;
const ENTER: u32 = 0x0D;

#[derive(Default)]
pub(crate) struct Pick {
    generation: u64,
    /// The song being read for a pick.
    cancel: Option<CancelFlag>,
    worker: Option<Worker>,
    /// What the open dialog asks about.
    dialog: Option<Ask>,
}

struct Ask {
    goal: Goal,
    plan: PickPlan,
    /// What of the project the plan was made from.
    print: Print,
}

enum Goal {
    /// The song's beats; none where there is no song file to read.
    Song(BeatMap),
    /// No song: the chosen entry of `FIXED`.
    Length(usize),
}

impl Pick {
    pub(crate) fn running(&self) -> bool {
        self.cancel.is_some()
    }

    pub(crate) fn open(&self) -> bool {
        self.dialog.is_some()
    }

    /// Drops the dialog and any reading of the song; nothing changes.
    pub(crate) fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        if let Some(worker) = self.worker.take() {
            worker.procs.terminate();
        }
        self.generation = self.generation.wrapping_add(1);
        self.dialog = None;
    }
}

/// Everything a pick depends on.
#[derive(PartialEq)]
struct Print(Project);

fn print_of(project: &Project) -> Print {
    let mut copy = project.clone();
    // Names, levels and outputs do not change what is picked.
    copy.name = String::new();
    copy.export = Default::default();
    copy.next_id = 0;
    Print(copy)
}

fn plan(project: &Project, goal: &Goal) -> Option<PickPlan> {
    match goal {
        Goal::Song(map) => plan_song(project, map),
        Goal::Length(index) => plan_length(project, f64::from(*FIXED.get(*index)?)),
    }
}

fn ask(project: &Project, goal: Goal) -> Option<Ask> {
    Some(Ask {
        plan: plan(project, &goal)?,
        goal,
        print: print_of(project),
    })
}

/// The kept part of the song, where there is one.
fn song_of(project: &Project) -> Option<&borncut_core::MusicRef> {
    project
        .music
        .as_ref()
        .filter(|music| music.effective_end(music.duration) > music.effective_offset())
}

fn clock(frames: i64) -> String {
    let seconds = frames / i64::from(FPS_NUM);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn lines(plan: &PickPlan) -> [String; 2] {
    [
        format!("Keep {} of {} shots", plan.keep.len(), plan.of),
        format!(
            "{} \u{2192} {}",
            clock(plan.frames_now),
            clock(plan.frames_after)
        ),
    ]
}

impl App {
    pub(crate) fn toggle_star(&mut self, shot_id: &str, context: &ComponentContext<Self>) {
        if self.clips_locked() {
            return;
        }
        let Some(current) = self.project.shot(shot_id).map(|shot| shot.starred) else {
            return;
        };
        let want = !current;
        let targets: Vec<String> = selection::row_targets(&self.selected_shots, shot_id);
        let targets: Vec<String> = targets
            .into_iter()
            .filter(|id| {
                self.project
                    .shot(id)
                    .is_some_and(|shot| shot.starred != want)
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let before = self.edit_snapshot();
        for id in &targets {
            if let Some(shot) = self.project.shot_mut(id) {
                shot.starred = want;
            }
        }
        self.record_history(before);
        self.after_project_change(context);
    }

    pub(crate) fn open_pick(&mut self, context: &ComponentContext<Self>) {
        if self.pick.running() {
            self.pick.cancel();
            return;
        }
        if self.clips_locked() {
            return;
        }
        self.pick.cancel();
        self.trace.log("pick_start", "");
        let Some(music) = song_of(&self.project) else {
            self.pick.dialog = ask(&self.project, Goal::Length(DEFAULT));
            return;
        };
        let (Some(ffmpeg), true) = (self.ffmpeg.clone(), music.exists()) else {
            self.show_pick(BeatMap::default());
            return;
        };
        let path = music.path.clone();
        let cancel = CancelFlag::new();
        self.pick.cancel = Some(cancel.clone());
        let generation = self.pick.generation;
        let completion = context.completion();
        self.pick.worker = Some(spawn_worker(move || {
            let result = song_beats(&ffmpeg, &path, &cancel).map_err(|error| error.to_string());
            let _ = completion.complete(Message::PickBeatsReady { generation, result });
        }));
    }

    pub(crate) fn on_pick_beats(&mut self, generation: u64, result: Result<BeatMap, String>) {
        if generation != self.pick.generation {
            return;
        }
        self.pick.cancel = None;
        self.pick.worker = None;
        match result {
            Ok(map) => self.show_pick(map),
            Err(error) => self.error = Some(UiError::new("Couldn't read the song", "", error)),
        }
    }

    fn show_pick(&mut self, map: BeatMap) {
        // Another question may have come up while the song was read.
        let free = self.prompt.is_none()
            && self.rename.is_none()
            && self.delete.is_none()
            && self.close_export.is_none()
            && !self.busy_prompt
            && self.add_media.link.is_none()
            && !self.timing.open
            && !self.clips_locked();
        if free {
            self.pick.dialog = ask(&self.project, Goal::Song(map));
            if let Some(shown) = &self.pick.dialog {
                self.trace.log("pick_dialog", lines(&shown.plan).join(" | "));
            }
        }
    }

    /// Brings an open dialog up to date with a project that changed under it.
    pub(crate) fn refresh_pick(&mut self) {
        if let Some(mut shown) = self.pick.dialog.take() {
            if shown.print == print_of(&self.project) {
                self.pick.dialog = Some(shown);
                return;
            }
            // Another song needs its own beats: the question is withdrawn.
            let same_song = match shown.goal {
                Goal::Song(_) => song_of(&self.project).is_some_and(|music| {
                    shown
                        .print
                        .0
                        .music
                        .as_ref()
                        .is_some_and(|old| old.path == music.path)
                }),
                Goal::Length(_) => song_of(&self.project).is_none(),
            };
            if same_song {
                shown.plan = match plan(&self.project, &shown.goal) {
                    Some(plan) => plan,
                    None => return,
                };
                shown.print = print_of(&self.project);
                self.pick.dialog = Some(shown);
            }
        }
    }

    pub(crate) fn pick_target(&mut self, index: usize) {
        if let Some(shown) = &mut self.pick.dialog {
            if matches!(shown.goal, Goal::Length(chosen) if chosen != index) {
                if let Some(next) = ask(&self.project, Goal::Length(index)) {
                    *shown = next;
                }
            }
        }
    }

    pub(crate) fn close_pick(&mut self, apply: bool, context: &ComponentContext<Self>) {
        let Some(shown) = self.pick.dialog.take() else {
            return;
        };
        if !apply || self.clips_locked() {
            return;
        }
        // Never a stale pick: one made from another state of the project is asked about again.
        if shown.print != print_of(&self.project) {
            self.pick.dialog = Some(shown);
            self.refresh_pick();
            return;
        }
        self.cancel_timeline_gesture(context);
        let before = self.edit_snapshot();
        if !apply_plan(&mut self.project, &shown.plan) {
            return;
        }
        self.record_history(before);
        self.after_shots_replaced(context);
    }

    pub(crate) fn pick_form(&self, context: &mut ViewContext<Self>) -> View {
        let Some(shown) = &self.pick.dialog else {
            return StackPanel::new().into();
        };
        let [kept, length] = lines(&shown.plan);
        let choice: View = match shown.goal {
            Goal::Song(_) => StackPanel::new().into(),
            Goal::Length(index) => ComboBox::new()
                .items_source(
                    FIXED
                        .map(|s| format!("{}:{:02}", s / 60, s % 60))
                        .to_vec(),
                )
                .selected_index(Some(index))
                .width(200.0)
                .margin(Thickness::new(0.0, 0.0, 0.0, 8.0))
                .automation_name("Target length")
                .on_selection_changed(context.callback(|index: Option<usize>| {
                    Message::PickTarget(index.unwrap_or(DEFAULT))
                }))
                .into(),
        };
        // The list has the focus when the dialog opens and would take Enter to drop down; Enter is
        // the default button, "Pick". An open list keeps its own keys.
        let send = context.forward();
        let choice = Border::new()
            .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
                let enter = event.key.0 == ENTER && !crate::keys::popup_open();
                if enter && !event.status.was_down {
                    send.call(Message::PickClosed(true));
                }
                enter
            }))
            .content(choice);
        StackPanel::new()
            .spacing(4.0)
            .children((
                choice,
                TextBlock::new().text(kept).font_size(14.0),
                TextBlock::new().text(length).font_size(14.0),
            ))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_says_two_short_lines() {
        let plan = PickPlan {
            keep: vec!["a".into(); 98],
            of: 124,
            frames_now: 234 * 60 + 59,
            frames_after: 216 * 60,
        };
        assert_eq!(
            lines(&plan),
            ["Keep 98 of 124 shots", "3:54 \u{2192} 3:36"]
        );
    }

    #[test]
    fn a_plan_is_stale_after_an_edit_but_not_after_a_rename_or_a_level() {
        let mut project = Project::default();
        let print = print_of(&project);
        project.name = "other".into();
        project.export.music_level = 5;
        assert!(print == print_of(&project));
        project.excluded_files.insert("f1".into());
        assert!(print != print_of(&project));
    }

    #[test]
    fn cancelling_drops_the_job_and_outdates_its_result() {
        let mut pick = Pick {
            cancel: Some(CancelFlag::new()),
            ..Pick::default()
        };
        let flag = pick.cancel.clone().unwrap();
        let generation = pick.generation;
        pick.cancel();
        assert!(flag.is_cancelled() && !pick.running() && !pick.open());
        assert_ne!(pick.generation, generation);
    }
}
