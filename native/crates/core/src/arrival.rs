//! What a background import brings to a project that kept being edited: the clips a scan found
//! and the events and shots an analysis detected. The same arrival is applied to the project and
//! to every undo and redo state, so undoing an edit keeps what arrived, and the edit's own changes
//! are untouched by the arrival. The editor adds one step of its own for the clips a scan brought
//! (`History::insert_step`), so that only undoing the import itself takes them out.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::model::{MediaEvent, MediaFile, Project, Shot, same_path};

/// One analysed clip: what changed between the copy the worker got and the copy it returned.
#[derive(Clone, Debug)]
struct Analysed {
    before: MediaFile,
    tag: Option<String>,
    identity: Option<(String, u64, u64)>,
    events: Vec<MediaEvent>,
    /// Old detector output the analysis replaced, as the worker saw it.
    replaced: Vec<Shot>,
    added: Vec<Shot>,
}

#[derive(Clone, Debug, Default)]
pub struct Arrival {
    files: Vec<MediaFile>,
    analysed: Vec<Analysed>,
}

/// The parts of a project state an arrival changes.
pub struct State<'a> {
    pub files: &'a mut Vec<MediaFile>,
    pub analyzed_sources: &'a mut BTreeMap<String, (String, u64, u64)>,
    pub events: &'a mut Vec<MediaEvent>,
    pub shots: &'a mut Vec<Shot>,
}

impl Arrival {
    /// The clips `scanned` has that `current` does not, with ids of `current`. Applies them to
    /// `current`.
    pub fn from_scan(scanned: &Project, current: &mut Project) -> Self {
        let mut arrival = Self::default();
        // Resolving a path reads the disk: once per file, not once per pair.
        let key = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut have: HashSet<PathBuf> = current.files.iter().map(|file| key(&file.path)).collect();
        for file in &scanned.files {
            if !have.insert(key(&file.path)) {
                continue;
            }
            current.unpack_disabled_group(file.game);
            let mut file = file.clone();
            file.id = current.alloc_id("f");
            arrival.files.push(file.clone());
            current.files.push(file);
        }
        arrival
    }

    /// What analysing turned `before` into, with ids of `current`. Applies it to `current`.
    pub fn from_analysis(before: &Project, done: &Project, current: &mut Project) -> Self {
        let mut arrival = Self::default();
        for file in &done.files {
            let Some(old) = before.file(&file.id) else {
                continue;
            };
            let identity = done.analyzed_sources.get(&file.id);
            if old.analyzed_by == file.analyzed_by
                && before.analyzed_sources.get(&file.id) == identity
            {
                continue;
            }
            let events = done
                .events
                .iter()
                .filter(|event| event.source == file.id)
                .map(|event| {
                    let mut event = event.clone();
                    event.id = current.alloc_id("e");
                    event
                })
                .collect();
            let replaced = before
                .shots
                .iter()
                .filter(|shot| shot.source == file.id && done.shot(&shot.id).is_none())
                .cloned()
                .collect();
            let added = done
                .shots
                .iter()
                .filter(|shot| shot.source == file.id && before.shot(&shot.id).is_none())
                .map(|shot| {
                    let mut shot = shot.clone();
                    shot.id = current.alloc_id("s");
                    shot
                })
                .collect();
            arrival.analysed.push(Analysed {
                before: old.clone(),
                tag: file.analyzed_by.clone(),
                identity: identity.cloned(),
                events,
                replaced,
                added,
            });
        }
        arrival.apply(State {
            files: &mut current.files,
            analyzed_sources: &mut current.analyzed_sources,
            events: &mut current.events,
            shots: &mut current.shots,
        });
        arrival
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.analysed.is_empty()
    }

    pub fn files_added(&self) -> usize {
        self.files.len()
    }

    pub fn shots_added(&self) -> usize {
        self.analysed.iter().map(|one| one.added.len()).sum()
    }

    /// Brings one state up to date. A clip the state does not hold, holds under another game or
    /// already has analysed is left alone, so applying twice changes nothing.
    pub fn apply(&self, state: State<'_>) {
        for file in &self.files {
            if !state.files.iter().any(|have| {
                have.id == file.id
                    || (have.path.file_name() == file.path.file_name()
                        && same_path(&have.path, &file.path))
            }) {
                state.files.push(file.clone());
            }
        }
        for one in &self.analysed {
            let id = &one.before.id;
            let Some(file) = state.files.iter_mut().find(|file| {
                file.id == *id
                    && file.game == one.before.game
                    && file.analyzed_by == one.before.analyzed_by
            }) else {
                continue;
            };
            if one
                .added
                .iter()
                .any(|shot| state.shots.iter().any(|have| have.id == shot.id))
            {
                continue;
            }
            file.analyzed_by.clone_from(&one.tag);
            match &one.identity {
                Some(identity) => state.analyzed_sources.insert(id.clone(), identity.clone()),
                None => state.analyzed_sources.remove(id),
            };
            state.events.retain(|event| event.source != *id);
            state.events.extend(one.events.iter().cloned());
            // New clips go to the end; a re-analysis takes the place of what it replaced.
            let at = state
                .shots
                .iter()
                .position(|shot| one.replaced.contains(shot));
            state.shots.retain(|shot| !one.replaced.contains(shot));
            let at = at.unwrap_or(state.shots.len()).min(state.shots.len());
            state.shots.splice(at..at, one.added.iter().cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GameId, GameSource, History, ShotKind};

    fn info() -> crate::MediaInfo {
        crate::MediaInfo {
            duration: 20.0,
            size: 1,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
        }
    }

    fn scanned(current: &Project, name: &str) -> Project {
        let mut project = current.clone();
        project.add_file(
            std::path::Path::new(name),
            &info(),
            GameId::Apex,
            GameSource::Filename,
        );
        project
    }

    /// The worker's copy of `before` with one shot detected in every unanalysed clip.
    fn analyse(before: &Project) -> Project {
        let mut done = before.clone();
        let ids: Vec<String> = done
            .files
            .iter()
            .filter(|file| file.analyzed_by.is_none())
            .map(|file| file.id.clone())
            .collect();
        for id in ids {
            let shot = done.add_manual_shot(&id).unwrap();
            let shot = done.shot_mut(&shot).unwrap();
            shot.manual = false;
            shot.kind = ShotKind::Fight;
            done.file_mut(&id).unwrap().analyzed_by = Some("test@1".into());
        }
        done
    }

    fn apply(history: &mut History<Project>, arrival: &Arrival) {
        history.for_each_mut(|state| {
            arrival.apply(State {
                files: &mut state.files,
                analyzed_sources: &mut state.analyzed_sources,
                events: &mut state.events,
                shots: &mut state.shots,
            });
        });
    }

    fn import(current: &mut Project, history: &mut History<Project>, name: &str) -> Project {
        let arrival = Arrival::from_scan(&scanned(current, name), current);
        apply(history, &arrival);
        current.clone()
    }

    fn finish(current: &mut Project, history: &mut History<Project>, before: &Project) {
        let arrival = Arrival::from_analysis(before, &analyse(before), current);
        apply(history, &arrival);
    }

    fn sources(project: &Project) -> Vec<&str> {
        project
            .shots
            .iter()
            .map(|shot| project.file(&shot.source).unwrap().name.as_str())
            .collect()
    }

    #[test]
    fn edits_made_during_an_import_survive_and_undo_keeps_the_new_shots() {
        let mut project = Project::default();
        let mut history = History::new(10);
        let before = import(&mut project, &mut history, "a.mp4");
        finish(&mut project, &mut history, &before);
        let before = import(&mut project, &mut history, "b.mp4");
        // Edited while b is analysed: a's shot is disabled.
        history.record(project.clone());
        project.shots[0].enabled = false;
        finish(&mut project, &mut history, &before);
        assert_eq!(sources(&project), ["a.mp4", "b.mp4"], "appended at the end");
        assert!(!project.shots[0].enabled);

        let undone = history.undo(project.clone()).unwrap();
        assert!(undone.shots[0].enabled, "the edit is undone");
        assert_eq!(sources(&undone), ["a.mp4", "b.mp4"], "the new shots stay");
        let redone = history.redo(undone).unwrap();
        assert!(!redone.shots[0].enabled);
        assert_eq!(redone.shots, project.shots);
    }

    #[test]
    fn two_imports_in_a_row_keep_their_order_and_ids_apart() {
        let mut project = Project::default();
        let mut history = History::new(10);
        let first = import(&mut project, &mut history, "a.mp4");
        // The second clip is added while the first is still being analysed.
        import(&mut project, &mut history, "b.mp4");
        finish(&mut project, &mut history, &first);
        let second = project.clone();
        finish(&mut project, &mut history, &second);
        assert_eq!(sources(&project), ["a.mp4", "b.mp4"]);
        assert_ne!(project.shots[0].id, project.shots[1].id);
    }

    #[test]
    fn a_clip_removed_during_analysis_gets_its_shots_back_only_through_undo() {
        let mut project = Project::default();
        let mut history = History::new(10);
        let before = import(&mut project, &mut history, "a.mp4");
        history.record(project.clone());
        let id = project.files[0].id.clone();
        project.remove_file(&id);
        finish(&mut project, &mut history, &before);
        assert!(project.files.is_empty() && project.shots.is_empty());
        let restored = history.undo(project).unwrap();
        assert_eq!(sources(&restored), ["a.mp4"]);
    }

    #[test]
    fn an_unanalysed_clip_changes_nothing() {
        // A failed or cancelled clip comes back as it went.
        let mut project = Project::default();
        let mut history = History::new(10);
        let before = import(&mut project, &mut history, "a.mp4");
        let arrival = Arrival::from_analysis(&before, &before, &mut project);
        assert!(arrival.is_empty());
        assert_eq!(project.files, before.files);
    }
}
