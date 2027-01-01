//! BornCut's project library: one draft per project under `projects/`, the index that lists the
//! drafts on Home, the one-time copy of the old single autosave, and short locks so two windows
//! never write the same draft.
//!
//! Drafts are named by project identity (`<project_id>.borncut.json`), so two projects never share
//! a file. Next to the autosaved draft the library keeps the last saved version
//! (`<id>.saved.json`), written only by Save. Project files outside the library are read to
//! import or migrate them and are never written by this module.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{Project, new_project_id};

const INDEX_FILE: &str = "index.json";
const MARKER_FILE: &str = "migrated.json";
const COVERS_DIR: &str = "covers";
/// Held only while the index or a draft lock is read and written back.
const GUARD_FILE: &str = "library.guard";
const INDEX_VERSION: u32 = 1;
/// Name shown for a project that has no name yet.
pub const DEFAULT_NAME: &str = "Untitled project";
/// A lock whose heartbeat is older than this belongs to a window that is gone.
pub const LOCK_STALE_SECS: u64 = 30;

/// `%LOCALAPPDATA%\BornCut\projects` (or the `BORNCUT_DATA_DIR` override).
pub fn library_dir() -> PathBuf {
    crate::local_data_dir().join("projects")
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A token for one running window: process id plus a random part.
pub fn instance_token() -> String {
    format!("{}-{}", std::process::id(), new_project_id())
}

/// Where the Home cover comes from: one frame of the first included shot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CoverSource {
    pub path: PathBuf,
    /// Source time of the frame, the middle of the shot.
    pub time: f64,
}

/// One project as Home lists it. Everything here can be rebuilt from the draft.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    /// The saved project file, when the project was saved or opened from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<PathBuf>,
    /// Last change to the draft, seconds since the epoch.
    pub modified: u64,
    /// Length of the included shots, in seconds.
    #[serde(default)]
    pub duration: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<CoverSource>,
    /// Page the project was left on: `clips`, `shots` or `export`.
    #[serde(default)]
    pub last_tab: String,
}

#[derive(Serialize, Deserialize)]
struct IndexFile {
    version: u32,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct LockFile {
    token: String,
    beat: u64,
}

/// Outcome of the one-time copy from the old autosave.
#[derive(Debug, Default, PartialEq)]
pub struct Migration {
    /// Ids of drafts created from the old files, newest first.
    pub copied: Vec<String>,
    /// Old files that could not be read and were skipped.
    pub skipped: Vec<PathBuf>,
}

/// A draft id is safe to use as a file name.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn draft_name(id: &str) -> String {
    format!("{id}.borncut.json")
}

/// The external file a project was imported from, so reopening it unchanged finds the project.
#[derive(Serialize, Deserialize)]
struct Source {
    path: PathBuf,
    hash: u64,
}

/// FNV-1a of a file's bytes. Kept on disk, so it must not change between builds.
fn file_hash(path: &Path) -> Option<u64> {
    let bytes = fs::read(path).ok()?;
    Some(bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    }))
}

/// A name without the project file endings that older builds left in it.
fn clean_name(name: &str) -> String {
    let mut name = name.trim();
    for ending in [".json", ".borncut"] {
        if let Some(cut) = name.len().checked_sub(ending.len())
            && name
                .get(cut..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(ending))
        {
            name = name[..cut].trim_end();
        }
    }
    name.to_string()
}

/// The Home entry a project shows as of `modified`.
pub fn entry_for(
    project: &Project,
    id: &str,
    saved_path: Option<PathBuf>,
    modified: u64,
    last_tab: &str,
) -> Entry {
    let duration = project
        .shots
        .iter()
        .filter(|shot| shot.enabled)
        .map(|shot| shot.duration())
        .sum();
    let cover = project
        .shots
        .iter()
        .find(|shot| shot.enabled)
        .and_then(|shot| {
            project.file(&shot.source).map(|file| CoverSource {
                path: file.path.clone(),
                time: shot.start + shot.duration() / 2.0,
            })
        });
    Entry {
        id: id.to_string(),
        name: display_name(&project.name, saved_path.as_deref()),
        saved_path,
        modified,
        duration,
        cover,
        last_tab: if last_tab.is_empty() {
            "clips".to_string()
        } else {
            last_tab.to_string()
        },
    }
}

/// The one name of a project everywhere (Home card, editor header, save prompt): its own name,
/// else the saved file's name without its `.json` / `.borncut` endings, else the default.
pub fn display_name(name: &str, saved_path: Option<&Path>) -> String {
    if !name.trim().is_empty() {
        return name.trim().to_string();
    }
    if let Some(stem) = saved_path.and_then(|path| path.file_stem()) {
        let stem = stem.to_string_lossy();
        let stem = stem.strip_suffix(".borncut").unwrap_or(&stem).trim();
        if !stem.is_empty() {
            return stem.to_string();
        }
    }
    DEFAULT_NAME.to_string()
}

/// Name plus the sorted source files of a project: what identifies one version of it.
fn version_key(project: &Project) -> String {
    if project.files.is_empty() {
        // Nothing to match a version by: an empty project is only ever its own identity.
        return format!("id\u{1f}{}", project.project_id);
    }
    let mut files: Vec<String> = project
        .files
        .iter()
        .map(|file| file.path.display().to_string().to_ascii_lowercase())
        .collect();
    files.sort();
    format!("{}\u{1f}{}", project.name.trim(), files.join("\u{1f}"))
}

fn file_modified_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(now_secs, |elapsed| elapsed.as_secs())
}

/// Reads the index. `None` when it is missing or cannot be parsed.
fn read_index(dir: &Path) -> Option<Vec<Entry>> {
    let text = fs::read_to_string(dir.join(INDEX_FILE)).ok()?;
    let index: IndexFile = serde_json::from_str(&text).ok()?;
    (index.version == INDEX_VERSION).then_some(index.entries)
}

/// Builds entries from every draft in `dir` that `known` does not already list. A draft that
/// cannot be read is listed from its saved version, or left out without one.
fn scan_drafts(dir: &Path, known: &[Entry]) -> Vec<Entry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(id) = name.strip_suffix(".borncut.json") else {
            continue;
        };
        if !valid_id(id) || dir.join(format!("{id}.deleted")).exists()
            || known.iter().any(|entry| entry.id == id)
        {
            continue;
        }
        let Ok(project) = Project::load(&path)
            .or_else(|_| Project::load(&dir.join(format!("{id}.saved.json"))))
        else {
            continue;
        };
        entries.push(entry_for(
            &project,
            id,
            None,
            file_modified_secs(&path),
            "clips",
        ));
    }
    entries
}

/// The draft store: entries sorted newest first, with the index kept in step with the drafts.
pub struct Library {
    dir: PathBuf,
    entries: Vec<Entry>,
    /// True when the index was missing or unreadable and was rebuilt from the drafts.
    pub rebuilt: bool,
}

impl Library {
    /// Opens the library in `dir`, creating it when missing. A missing or corrupt index is
    /// rebuilt from the drafts; the corrupt file is kept as `index.json.corrupt`.
    pub fn open(dir: &Path) -> Library {
        let _ = fs::create_dir_all(dir);
        let guard = guard(dir);
        let (entries, rebuilt) = match read_index(dir) {
            Some(entries) => (entries, false),
            None => {
                let index_path = dir.join(INDEX_FILE);
                if guard.is_some() && index_path.is_file() {
                    let _ = fs::rename(&index_path, dir.join("index.json.corrupt"));
                }
                (scan_drafts(dir, &[]), true)
            }
        };
        let mut library = Library {
            dir: dir.to_path_buf(),
            entries,
            rebuilt,
        };
        let before = library.entries.len();
        // Drafts another window wrote without this index hearing of them.
        let missing = scan_drafts(&library.dir, &library.entries);
        let found = !missing.is_empty();
        library.entries.extend(missing);
        let dir_for_check = library.dir.clone();
        library.entries.retain(|entry| {
            valid_id(&entry.id) && dir_for_check.join(draft_name(&entry.id)).is_file()
                && !dir_for_check.join(format!("{}.deleted", entry.id)).exists()
        });
        library.sort();
        if guard.is_some() && (rebuilt || found || library.entries.len() != before) {
            let _ = library.save_index();
        }
        library
    }

    /// Entries, newest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn draft_path(&self, id: &str) -> PathBuf {
        self.dir.join(draft_name(id))
    }

    pub fn cover_path(&self, id: &str) -> PathBuf {
        self.dir.join(COVERS_DIR).join(format!("{id}.jpg"))
    }

    fn saved_version_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.saved.json"))
    }

    fn source_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.source"))
    }

    /// Whether the project was ever saved.
    pub fn has_saved(&self, id: &str) -> bool {
        valid_id(id) && self.saved_version_path(id).is_file()
    }

    /// The project as it was last saved.
    pub fn read_saved(&self, id: &str) -> Result<Project, String> {
        if !valid_id(id) {
            return Err(format!("'{id}' is not a project id"));
        }
        Project::load(&self.saved_version_path(id))
    }

    /// Save: keeps `project` as the last saved version. A failed write leaves the previous one.
    pub fn write_saved(&self, project: &Project) -> Result<(), String> {
        let id = &project.project_id;
        if !valid_id(id) {
            return Err(format!("'{id}' is not a project id"));
        }
        project.save(&self.saved_version_path(id))
    }

    fn record_source(&self, id: &str, path: &Path, hash: Option<u64>) {
        let Some(hash) = hash else {
            return;
        };
        let source = Source {
            path: path.to_path_buf(),
            hash,
        };
        // Best effort: without it, reopening the file imports it again.
        if let Ok(text) = serde_json::to_string(&source) {
            let _ = crate::model::write_atomic(&self.source_path(id), &text);
        }
    }

    /// The project already imported from `path`, if the file has not changed since.
    fn imported_from(&self, path: &Path, hash: Option<u64>) -> Option<String> {
        let hash = hash?;
        self.entries
            .iter()
            .find(|entry| {
                fs::read_to_string(self.source_path(&entry.id))
                    .ok()
                    .and_then(|text| serde_json::from_str::<Source>(&text).ok())
                    .is_some_and(|source| {
                        source.hash == hash && crate::model::same_path(&source.path, path)
                    })
            })
            .map(|entry| entry.id.clone())
    }

    /// `wanted`, or `wanted 2` and so on when another project has that name.
    fn free_name(&self, wanted: &str, id: &str) -> String {
        let taken = |name: &str| {
            self.entries
                .iter()
                .any(|entry| entry.id != id && entry.name == name)
        };
        if !taken(wanted) {
            return wanted.to_string();
        }
        (2..)
            .map(|index| format!("{wanted} {index}"))
            .find(|name| !taken(name))
            .unwrap_or_else(|| wanted.to_string())
    }

    /// Entries from older builds that point at an external saved file get a copy of it as their
    /// saved version. The external file is only read. Safe to run at every start.
    pub fn adopt_external_saves(&mut self) {
        self.refresh();
        for entry in self.entries.clone() {
            let Some(path) = entry.saved_path.clone() else {
                continue;
            };
            if self.has_saved(&entry.id) {
                continue;
            }
            let Ok(mut saved) = Project::load(&path) else {
                continue;
            };
            let hash = file_hash(&path);
            let Some(_guard) = guard(&self.dir) else {
                return;
            };
            self.refresh();
            let Some(entry) = self.entry(&entry.id).cloned() else {
                continue;
            };
            if self.has_saved(&entry.id) || self.held_by_other(&entry.id, "", now_secs())
                || entry.saved_path.as_ref() != Some(&path) {
                continue;
            }
            saved.project_id = entry.id.clone();
            if self.write_saved(&saved).is_err() {
                continue;
            }
            self.record_source(&entry.id, &path, hash);
            // Older builds named a project after its file, endings included.
            if let Ok(mut draft) = self.read_draft(&entry.id) {
                let name = clean_name(&display_name(&draft.name, Some(&path)));
                if name != draft.name && !name.is_empty() {
                    draft.name = name;
                    let _ =
                        self.write_draft_inner(&mut draft, entry.saved_path.clone(), &entry.last_tab);
                }
            }
        }
    }

    pub fn read_draft(&self, id: &str) -> Result<Project, String> {
        if !valid_id(id) {
            return Err(format!("'{id}' is not a project id"));
        }
        if self.dir.join(format!("{id}.deleted")).exists() {
            return Err("The project was deleted".into());
        }
        Project::load(&self.draft_path(id))
    }

    /// The draft, or, when it cannot be read, the last saved version put in its place. The
    /// unreadable draft is kept beside it as `<id>.borncut.json.corrupt`.
    pub fn open_draft(&self, id: &str) -> Result<Project, String> {
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        self.open_draft_inner(id)
    }

    pub fn open_locked_draft(&self, id: &str, lock: &DraftLock) -> Result<Project, String> {
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        if lock.path != self.lock_path(id) || !lock.owns_draft() {
            return Err("The draft is no longer locked by this window".into());
        }
        self.open_draft_inner(id)
    }

    fn open_draft_inner(&self, id: &str) -> Result<Project, String> {
        if valid_id(id) && self.dir.join(format!("{id}.deleted")).exists() {
            return Err("The project was deleted".into());
        }
        let error = match self.read_draft(id) {
            Ok(mut project) => {
                project.project_id = id.to_string();
                return Ok(project);
            }
            Err(error) => error,
        };
        let Ok(mut saved) = self.read_saved(id) else {
            return Err(error);
        };
        saved.project_id = id.to_string();
        if let Some(entry) = self.entry(id) {
            saved.name = entry.name.clone();
        }
        let draft = self.draft_path(id);
        if draft.exists() {
            // A failed replacement leaves the original draft in place.
            let mut original = fs::File::open(&draft).map_err(|_| error.clone())?;
            for n in 0.. {
                let suffix = if n == 0 { ".corrupt".into() } else { format!(".corrupt-{n}") };
                let mut aside = draft.as_os_str().to_owned();
                aside.push(suffix);
                match fs::OpenOptions::new().write(true).create_new(true).open(aside) {
                    Ok(mut file) => {
                        std::io::copy(&mut original, &mut file).map_err(|err| err.to_string())?;
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err.to_string()),
                }
            }
        }
        saved.save(&draft)?;
        Ok(saved)
    }

    fn sort(&mut self) {
        self.entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id)));
    }

    fn upsert(&mut self, entry: Entry) {
        match self.entries.iter_mut().find(|item| item.id == entry.id) {
            Some(item) => *item = entry,
            None => self.entries.push(entry),
        }
        self.sort();
    }

    /// The on-disk index wins, including deletions and same-second metadata changes.
    pub fn refresh(&mut self) {
        if let Some(entries) = read_index(&self.dir) {
            self.entries = entries;
        }
        let dir = self.dir.clone();
        self.entries
            .retain(|entry| valid_id(&entry.id) && dir.join(draft_name(&entry.id)).is_file()
                && !dir.join(format!("{}.deleted", entry.id)).exists());
        self.sort();
    }

    /// Called with the library guard held.
    fn save_index(&self) -> Result<(), String> {
        let index = IndexFile {
            version: INDEX_VERSION,
            entries: self.entries.clone(),
        };
        let text = serde_json::to_string_pretty(&index).map_err(|error| error.to_string())?;
        crate::model::write_atomic(&self.dir.join(INDEX_FILE), &text)
            .map_err(|error| error.to_string())
    }

    /// Writes the project's draft (atomically) and its Home entry. A project without a valid
    /// identity gets a new one first, so drafts never collide.
    pub fn write_draft(
        &mut self,
        project: &mut Project,
        saved_path: Option<PathBuf>,
        last_tab: &str,
    ) -> Result<(), String> {
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        self.refresh();
        self.write_draft_inner(project, saved_path, last_tab)
    }

    /// Writes only while the editor owns the draft. Save commits the saved version last;
    /// an index error cannot advance the saved version, and a saved-file error keeps the draft.
    pub fn write_open_project(
        &mut self,
        lock: &DraftLock,
        project: &mut Project,
        last_tab: &str,
        save: bool,
    ) -> Result<(), String> {
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        let id = &project.project_id;
        if lock.path != self.lock_path(id) || !lock.owns_draft() {
            return Err("The draft is no longer locked by this window".into());
        }
        self.refresh();
        let saved_path = self.entry(id).and_then(|entry| entry.saved_path.clone());
        self.write_draft_inner(project, saved_path, last_tab)?;
        if save {
            self.write_saved(project)?;
        }
        Ok(())
    }

    fn write_draft_inner(
        &mut self,
        project: &mut Project,
        saved_path: Option<PathBuf>,
        last_tab: &str,
    ) -> Result<(), String> {
        project.ensure_identity();
        if !valid_id(&project.project_id) {
            project.project_id = new_project_id();
        }
        let id = project.project_id.clone();
        if self.dir.join(format!("{id}.deleted")).exists() {
            return Err("The project was deleted".into());
        }
        project.save(&self.draft_path(&id))?;
        let entry = entry_for(project, &id, saved_path, now_secs(), last_tab);
        self.upsert(entry);
        self.save_index()
    }

    /// Records a saved project file for an existing draft (after Save or Save As).
    pub fn set_saved_path(&mut self, id: &str, saved_path: Option<PathBuf>) -> Result<(), String> {
        let mut project = self.read_draft(id)?;
        let last_tab = self.entry(id).map(|entry| entry.last_tab.clone()).unwrap_or_default();
        self.write_draft(&mut project, saved_path, &last_tab)
    }

    /// Gives an unowned draft a new name.
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), String> {
        self.rename_inner(id, name, None)
    }

    pub fn rename_open(&mut self, id: &str, name: &str, lock: &DraftLock) -> Result<(), String> {
        self.rename_inner(id, name, Some(lock))
    }

    fn rename_inner(&mut self, id: &str, name: &str, lock: Option<&DraftLock>) -> Result<(), String> {
        if !valid_id(id) {
            return Err(format!("'{id}' is not a project id"));
        }
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        let authorized = lock.map_or_else(
            || !self.held_by_other(id, "", now_secs()),
            |lock| lock.path == self.lock_path(id) && lock.owns_draft(),
        );
        if !authorized {
            return Err("The draft is locked by another window".into());
        }
        self.refresh();
        let mut project = self.read_draft(id)?;
        project.project_id = id.to_string();
        project.name = name.trim().to_string();
        let (saved, tab) = self
            .entry(id)
            .map(|entry| (entry.saved_path.clone(), entry.last_tab.clone()))
            .unwrap_or_default();
        self.write_draft_inner(&mut project, saved, &tab)
    }

    /// Copies a draft to a new project with a new identity and no saved file. Returns the new id.
    pub fn duplicate(&mut self, id: &str) -> Result<String, String> {
        let mut project = self.read_draft(id)?;
        let base = if project.name.trim().is_empty() {
            DEFAULT_NAME.to_string()
        } else {
            project.name.clone()
        };
        project.name = format!("{base} copy");
        project.project_id = new_project_id();
        let new_id = project.project_id.clone();
        let tab = self.entry(id).map(|entry| entry.last_tab.clone()).unwrap_or_default();
        self.write_draft(&mut project, None, &tab)?;
        self.write_saved(&project)?;
        Ok(new_id)
    }

    /// Removes BornCut's own draft, saved version, cover and lock for `id`. Project files outside
    /// the library and the videos and songs they refer to are never touched.
    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        self.remove_inner(id, None)
    }

    pub fn remove_open(&mut self, id: &str, lock: &DraftLock) -> Result<(), String> {
        self.remove_inner(id, Some(lock))
    }

    fn remove_inner(&mut self, id: &str, lock: Option<&DraftLock>) -> Result<(), String> {
        if !valid_id(id) {
            return Err(format!("'{id}' is not a project id"));
        }
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        let authorized = lock.map_or_else(
            || !self.held_by_other(id, "", now_secs()),
            |lock| lock.path == self.lock_path(id) && lock.owns_draft(),
        );
        if !authorized {
            return Err("The draft is no longer locked by this window".into());
        }
        self.refresh();
        let draft = self.draft_path(id);
        let deleted = self.dir.join(format!("{id}.deleted"));
        crate::model::write_atomic(&deleted, "").map_err(|error| error.to_string())?;
        if draft.is_file() && let Err(error) = fs::remove_file(&draft) {
            let _ = fs::remove_file(deleted);
            return Err(error.to_string());
        }
        for path in [self.saved_version_path(id), self.source_path(id)] {
            if path.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
        let _ = fs::remove_file(self.cover_path(id));
        let _ = fs::remove_file(self.lock_path(id));
        self.entries.retain(|entry| entry.id != id);
        self.save_index()
    }

    /// Imports an external project file and returns the project's id. A file that was imported
    /// before and has not changed gives that project back; a changed one becomes a new project.
    /// The file itself is left as it is.
    pub fn import_file(&mut self, path: &Path, mut project: Project) -> Result<String, String> {
        let hash = file_hash(path);
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        self.refresh();
        if let Some(id) = self.imported_from(path, hash) {
            return Ok(id);
        }
        project.ensure_identity();
        if !valid_id(&project.project_id) {
            project.project_id = new_project_id();
        }
        let id = project.project_id.clone();
        project.name = clean_name(&display_name(&project.name, Some(path)));
        if self.dir.join(format!("{id}.deleted")).exists() {
            project.project_id = new_project_id();
        } else if self.entry(&id).is_some() || self.draft_path(&id).exists() {
            let same = self
                .read_draft(&id)
                .is_ok_and(|existing| existing == project);
            if same {
                if self.held_by_other(&id, "", now_secs()) {
                    return Ok(id);
                }
                if !self.has_saved(&id) {
                    self.write_saved(&project)?;
                }
                self.record_source(&id, path, hash);
                return Ok(id);
            }
            project.project_id = new_project_id();
        }
        let id = project.project_id.clone();
        project.name = self.free_name(&project.name, &id);
        self.write_draft_inner(&mut project, Some(path.to_path_buf()), "")?;
        self.write_saved(&project)?;
        self.record_source(&id, path, hash);
        Ok(id)
    }
    /// Copies the drafts from the old single autosave and its rotated backups (`.1` newest to
    /// `.keep`). Only the first copy of each project identity is kept, so an older backup of a
    /// project already copied is skipped. Originals are read, never changed or removed. Runs
    /// once: a marker file in the library records that it happened.
    pub fn migrate_legacy(&mut self, autosave: &Path, keep: usize) -> Result<Migration, String> {
        let _guard = guard(&self.dir).ok_or("Couldn't lock the project library")?;
        self.refresh();
        let marker = self.dir.join(MARKER_FILE);
        if marker.is_file() {
            return Ok(Migration::default());
        }
        let mut sources = vec![autosave.to_path_buf()];
        for index in 1..=keep {
            sources.push(PathBuf::from(format!("{}.{index}", autosave.display())));
        }
        let mut outcome = Migration::default();
        // Name and source files of each copied project. An older backup of the same project (same
        // name over the same videos, under any identity) is a version, not another project.
        let mut copied_versions: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for source in sources.into_iter().filter(|path| path.is_file()) {
            let Ok(project) = Project::load(&source) else {
                outcome.skipped.push(source);
                continue;
            };
            let mut project = project;
            let id = if valid_id(&project.project_id) {
                project.project_id.clone()
            } else {
                new_project_id()
            };
            if outcome.copied.contains(&id) || self.entry(&id).is_some() {
                continue;
            }
            let version = version_key(&project);
            if copied_versions.contains(&version) {
                continue;
            }
            let modified = file_modified_secs(&source);
            let draft = self.draft_path(&id);
            if project.project_id == id {
                // The same bytes, copied: the draft is exactly what the old file held.
                fs::copy(&source, &draft).map_err(|error| error.to_string())?;
                let entry = entry_for(&project, &id, None, modified, "clips");
                self.upsert(entry);
            } else {
                project.project_id = id.clone();
                project.save(&draft)?;
                let entry = entry_for(&project, &id, None, modified, "clips");
                self.upsert(entry);
            }
            copied_versions.insert(version);
            outcome.copied.push(id);
        }
        self.save_index()?;
        let text = serde_json::json!({
            "copied": outcome.copied,
            "skipped": outcome.skipped.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
        });
        fs::write(&marker, text.to_string()).map_err(|error| error.to_string())?;
        Ok(outcome)
    }

    fn lock_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.lock"))
    }

    /// Whether another window holds the draft at `now`.
    pub fn held_by_other(&self, id: &str, token: &str, now: u64) -> bool {
        draft_held_by_other(&self.dir, id, token, now)
    }

    /// Takes the draft for this window. Fails with the other window's heartbeat time when
    /// another live window holds it. A stale lock is taken over.
    pub fn lock(&self, id: &str, token: &str) -> Result<DraftLock, u64> {
        let now = now_secs();
        let path = self.lock_path(id);
        if !valid_id(id) {
            return Err(0);
        }
        let _guard = guard(&self.dir).ok_or(0u64)?;
        if self.dir.join(format!("{id}.deleted")).exists() {
            return Err(0);
        }
        if let Some(lock) = read_lock(&path)
            && lock.token != token
            && now.saturating_sub(lock.beat) < LOCK_STALE_SECS
        {
            return Err(lock.beat);
        }
        let text = lock_text(token).ok_or(0u64)?;
        crate::model::write_atomic(&path, &text).map_err(|_| 0u64)?;
        Ok(DraftLock {
            path,
            token: token.to_string(),
        })
    }
}

/// Whether another live window holds the draft `id` in `dir`, without opening the library. Used
/// by background readers that must not touch the index.
pub fn draft_held_by_other(dir: &Path, id: &str, token: &str, now: u64) -> bool {
    match read_lock(&dir.join(format!("{id}.lock"))) {
        Some(lock) => lock.token != token && now.saturating_sub(lock.beat) < LOCK_STALE_SECS,
        None => false,
    }
}

/// An OS lock shared by every window, released when dropped. A failed acquisition permits
/// reading the library but never changing its index or an existing owner.
fn guard(dir: &Path) -> Option<fs::File> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(GUARD_FILE))
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

fn lock_text(token: &str) -> Option<String> {
    serde_json::to_string(&LockFile {
        token: token.to_string(),
        beat: now_secs(),
    })
    .ok()
}

fn read_lock(path: &Path) -> Option<LockFile> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// A draft held by this window. Call [`DraftLock::beat`] at least every `LOCK_STALE_SECS / 3`
/// seconds; dropping it releases the draft if it is still ours.
pub struct DraftLock {
    path: PathBuf,
    token: String,
}

impl DraftLock {
    fn owns_draft(&self) -> bool {
        read_lock(&self.path).is_some_and(|lock| lock.token == self.token)
    }

    /// Refreshes the heartbeat. Fails when the draft is no longer this window's: another window
    /// took it over (after this one slept or hung) or removed it. The draft must not be written
    /// after that.
    pub fn beat(&self) -> Result<(), u64> {
        let _guard = self.path.parent().and_then(guard).ok_or(0u64)?;
        match read_lock(&self.path) {
            Some(lock) if lock.token == self.token => {}
            Some(lock) => return Err(lock.beat),
            None => return Err(0),
        }
        let text = lock_text(&self.token).ok_or(0u64)?;
        crate::model::write_atomic(&self.path, &text).map_err(|_| 0u64)
    }
}

impl Drop for DraftLock {
    fn drop(&mut self) {
        let Some(_guard) = self.path.parent().and_then(guard) else {
            return;
        };
        if self.owns_draft() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Helper for callers that keep covers next to the drafts.
pub fn ensure_covers_dir(dir: &Path) -> PathBuf {
    let covers = dir.join(COVERS_DIR);
    let _ = fs::create_dir_all(&covers);
    covers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GameId, GameSource, MediaFile};

    fn temp_root(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "borncut-library-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn project(id: &str, name: &str) -> Project {
        let mut project = Project {
            project_id: id.to_string(),
            name: name.to_string(),
            ..Project::default()
        };
        project.files.push(MediaFile {
            id: "f1".into(),
            path: PathBuf::from("C:/videos/clip.mp4"),
            name: "clip.mp4".into(),
            duration: 10.0,
            size: 0,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: GameId::default(),
            game_source: GameSource::default(),
            analyzed_by: None,
        });
        project
    }

    fn write_project(path: &Path, project: &Project) {
        project.save(path).expect("write fixture");
    }

    #[test]
    fn migration_copies_each_project_once_and_leaves_originals_alone() {
        let root = temp_root("migrate");
        let legacy = root.join("legacy");
        fs::create_dir_all(&legacy).unwrap();
        let autosave = legacy.join("autosave.borncut.json");
        write_project(&autosave, &project("aaaa1111", "Alpha"));
        write_project(&PathBuf::from(format!("{}.1", autosave.display())), &project("aaaa1111", "Alpha older"));
        write_project(&PathBuf::from(format!("{}.2", autosave.display())), &project("bbbb2222", "Beta"));
        fs::write(format!("{}.3", autosave.display()), "{ not json").unwrap();
        let before: Vec<Vec<u8>> = [
            autosave.clone(),
            PathBuf::from(format!("{}.1", autosave.display())),
            PathBuf::from(format!("{}.2", autosave.display())),
            PathBuf::from(format!("{}.3", autosave.display())),
        ]
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect();

        let mut library = Library::open(&root.join("projects"));
        let outcome = library.migrate_legacy(&autosave, 3).unwrap();
        assert_eq!(outcome.copied, vec!["aaaa1111".to_string(), "bbbb2222".to_string()]);
        assert_eq!(outcome.skipped.len(), 1, "the corrupt .3 is reported");
        assert_eq!(library.read_draft("aaaa1111").unwrap().name, "Alpha", "newest copy wins");
        assert_eq!(library.read_draft("bbbb2222").unwrap().name, "Beta");
        assert!(library.entry("aaaa1111").unwrap().saved_path.is_none());

        // Originals unchanged.
        for (path, bytes) in [
            autosave.clone(),
            PathBuf::from(format!("{}.1", autosave.display())),
            PathBuf::from(format!("{}.2", autosave.display())),
            PathBuf::from(format!("{}.3", autosave.display())),
        ]
        .iter()
        .zip(before.iter())
        {
            assert_eq!(&fs::read(path).unwrap(), bytes, "{} changed", path.display());
        }

        // Runs once.
        let again = library.migrate_legacy(&autosave, 3).unwrap();
        assert_eq!(again, Migration::default());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn display_name_follows_one_rule() {
        assert_eq!(display_name("", Some(Path::new("C:/x/apex54-copy.json"))), "apex54-copy");
        assert_eq!(display_name("", Some(Path::new("autosave.borncut.json"))), "autosave");
        assert_eq!(display_name("  Mine ", Some(Path::new("x.json"))), "Mine");
        assert_eq!(display_name("", None), DEFAULT_NAME);
        assert_eq!(display_name("   ", None), DEFAULT_NAME);
    }

    #[test]
    fn older_versions_of_one_project_import_once() {
        let root = temp_root("versions");
        let legacy = root.join("legacy");
        fs::create_dir_all(&legacy).unwrap();
        let autosave = legacy.join("autosave.borncut.json");
        let video = root.join("clip.mp4");
        let mut newest = project("aaaa1111", "Alpha");
        newest.files[0].path = video.clone();
        // Same name over the same videos under other identities: versions of Alpha.
        let mut older = project("bbbb2222", "Alpha");
        older.files[0].path = video.clone();
        let mut other = project("cccc3333", "Beta");
        other.files[0].path = root.join("other.mp4");
        write_project(&autosave, &newest);
        write_project(&PathBuf::from(format!("{}.1", autosave.display())), &older);
        write_project(&PathBuf::from(format!("{}.2", autosave.display())), &other);

        let mut library = Library::open(&root.join("projects"));
        let outcome = library.migrate_legacy(&autosave, 2).unwrap();
        assert_eq!(outcome.copied, vec!["aaaa1111".to_string(), "cccc3333".to_string()]);
        assert!(library.entry("bbbb2222").is_none(), "older version not imported");
        assert_eq!(library.entries().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn drafts_stay_isolated_and_a_clash_forks_a_new_identity() {
        let root = temp_root("isolate");
        let mut library = Library::open(&root.join("projects"));
        let mut first = project("", "First");
        library.write_draft(&mut first, None, "clips").unwrap();
        let mut second = project("", "Second");
        library.write_draft(&mut second, None, "shots").unwrap();
        assert_ne!(first.project_id, second.project_id);

        first.name = "First edited".into();
        library.write_draft(&mut first, None, "clips").unwrap();
        assert_eq!(library.read_draft(&second.project_id).unwrap().name, "Second");
        assert_eq!(library.read_draft(&first.project_id).unwrap().name, "First edited");

        // Opening a file whose identity is another draft's, with different content, forks it.
        let file = root.join("other.borncut.json");
        let copy = project(&first.project_id, "Copy file");
        let id = library.import_file(&file, copy).unwrap();
        assert_ne!(id, first.project_id, "a different project must not overwrite the draft");
        assert_eq!(library.read_draft(&first.project_id).unwrap().name, "First edited");
        assert_eq!(library.entry(&id).unwrap().saved_path.as_deref(), Some(file.as_path()));

        // The same content reuses the draft.
        let same = library.read_draft(&second.project_id).unwrap();
        let reused = library
            .import_file(&root.join("second.borncut.json"), same)
            .unwrap();
        assert_eq!(reused, second.project_id);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_index_is_rebuilt_from_the_drafts() {
        let root = temp_root("rebuild");
        let dir = root.join("projects");
        let mut library = Library::open(&dir);
        let mut one = project("", "One");
        library.write_draft(&mut one, None, "clips").unwrap();
        let mut two = project("", "Two");
        library.write_draft(&mut two, None, "export").unwrap();
        drop(library);

        fs::write(dir.join(INDEX_FILE), "{ broken").unwrap();
        let rebuilt = Library::open(&dir);
        assert!(rebuilt.rebuilt);
        assert_eq!(rebuilt.entries().len(), 2);
        let names: Vec<&str> = rebuilt.entries().iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"One") && names.contains(&"Two"));
        assert!(dir.join("index.json.corrupt").is_file(), "the corrupt index is kept");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_entries_missing_their_draft_are_dropped() {
        let root = temp_root("dangling");
        let dir = root.join("projects");
        let mut library = Library::open(&dir);
        let mut one = project("", "One");
        library.write_draft(&mut one, None, "clips").unwrap();
        let id = one.project_id.clone();
        fs::remove_file(library.draft_path(&id)).unwrap();
        drop(library);
        let reopened = Library::open(&dir);
        assert!(reopened.entry(&id).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_removes_only_the_draft_and_never_the_saved_file() {
        let root = temp_root("delete");
        let dir = root.join("projects");
        let saved = root.join("videos-and-saves").join("mine.borncut.json");
        let mut library = Library::open(&dir);
        let mut one = project("", "Saved one");
        write_project(&saved, &one);
        let id = library.import_file(&saved, one.clone()).unwrap();
        one.project_id = id.clone();
        let saved_bytes = fs::read(&saved).unwrap();
        let video = root.join("videos-and-saves").join("clip.mp4");
        fs::write(&video, b"video").unwrap();

        library.remove(&id).unwrap();
        assert!(library.entry(&id).is_none());
        assert!(!library.draft_path(&id).exists());
        assert_eq!(fs::read(&saved).unwrap(), saved_bytes, "the saved file is untouched");
        assert!(video.is_file(), "videos are untouched");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn duplicate_and_rename_keep_the_source_intact() {
        let root = temp_root("dup");
        let mut library = Library::open(&root.join("projects"));
        let mut one = project("", "Original");
        library.write_draft(&mut one, Some(root.join("o.borncut.json")), "shots").unwrap();
        let source_id = one.project_id.clone();

        let copy_id = library.duplicate(&source_id).unwrap();
        assert_ne!(copy_id, source_id);
        let copy = library.read_draft(&copy_id).unwrap();
        assert_eq!(copy.name, "Original copy");
        assert!(library.entry(&copy_id).unwrap().saved_path.is_none(), "a copy has no saved file");
        assert_eq!(library.entry(&copy_id).unwrap().last_tab, "shots");

        library.rename(&copy_id, "  Renamed  ").unwrap();
        assert_eq!(library.read_draft(&copy_id).unwrap().name, "Renamed");
        assert_eq!(library.read_draft(&source_id).unwrap().name, "Original");
        assert_eq!(library.entry(&source_id).unwrap().name, "Original");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_live_lock_blocks_a_second_window_and_a_stale_one_is_taken_over() {
        let root = temp_root("lock");
        let mut library = Library::open(&root.join("projects"));
        let mut one = project("", "Locked");
        library.write_draft(&mut one, None, "clips").unwrap();
        let id = one.project_id.clone();

        let mine = library.lock(&id, "window-a").expect("first window takes it");
        assert!(library.held_by_other(&id, "window-b", now_secs()));
        assert!(library.lock(&id, "window-b").is_err(), "second window is refused");
        assert!(library.lock(&id, "window-a").is_ok(), "the owner may re-take it");
        drop(mine);
        assert!(library.lock(&id, "window-b").is_ok(), "released on drop");

        // A heartbeat older than the stale limit belongs to a window that is gone.
        let stale = LockFile {
            token: "dead-window".into(),
            beat: now_secs() - LOCK_STALE_SECS - 5,
        };
        fs::write(library.lock_path(&id), serde_json::to_string(&stale).unwrap()).unwrap();
        assert!(!library.held_by_other(&id, "window-b", now_secs()));
        assert!(library.lock(&id, "window-b").is_ok(), "a stale lock is taken over");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_ids_never_become_file_names() {
        assert!(valid_id("abc-123_x"));
        assert!(!valid_id(""));
        assert!(!valid_id("../escape"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(&"x".repeat(65)));
    }

    #[test]
    fn saving_keeps_the_last_saved_version_apart_from_the_draft() {
        let root = temp_root("save");
        let mut library = Library::open(&root);
        let mut work = project("save0001", "Ranked night");
        library.write_draft(&mut work, None, "clips").unwrap();
        // As the app holds it: loading settles the id counter.
        let mut work = library.read_draft("save0001").unwrap();
        assert!(!library.has_saved("save0001"), "never saved");

        library.write_saved(&work).unwrap();
        assert_eq!(library.read_saved("save0001").unwrap(), work);
        let first = work.clone();

        // The draft moves on; a crash here leaves both versions as they are.
        work.files[0].duration = 20.0;
        library.write_draft(&mut work, None, "shots").unwrap();
        let mut reopened = Library::open(&root);
        assert_eq!(reopened.read_saved("save0001").unwrap(), first);
        assert_eq!(reopened.read_draft("save0001").unwrap(), work);
        assert_eq!(reopened.entries().len(), 1, "a saved version is not a second project");

        // Save again.
        reopened.write_saved(&work).unwrap();
        assert_eq!(reopened.read_saved("save0001").unwrap(), work);

        // A failed write keeps the saved version and the draft.
        // Held open without delete sharing, so the new file cannot replace it.
        let _held = std::os::windows::fs::OpenOptionsExt::share_mode(fs::OpenOptions::new().read(true), 1)
            .open(root.join("save0001.saved.json"))
            .unwrap();
        let mut more = work.clone();
        more.files[0].duration = 30.0;
        assert!(reopened.write_saved(&more).is_err());
        assert_eq!(reopened.read_saved("save0001").unwrap(), work);
        assert_eq!(reopened.read_draft("save0001").unwrap(), work);

        drop(_held);
        reopened.remove("save0001").unwrap();
        assert!(!reopened.has_saved("save0001"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reopening_an_unchanged_file_gives_the_library_version() {
        let root = temp_root("reimport");
        let file = root.join("night.borncut.json");
        write_project(&file, &project("file0001", "night.borncut.json"));
        let original = fs::read(&file).unwrap();
        let mut library = Library::open(&root.join("projects"));
        let open = |library: &mut Library| {
            let loaded = Project::load(&file).unwrap();
            library.import_file(&file, loaded).unwrap()
        };
        let id = open(&mut library);
        assert_eq!(library.entry(&id).unwrap().name, "night", "endings are dropped");
        assert!(library.has_saved(&id));

        let mut draft = library.read_draft(&id).unwrap();
        draft.files[0].duration = 25.0;
        library.write_draft(&mut draft, Some(file.clone()), "shots").unwrap();
        assert_eq!(open(&mut library), id);
        assert_eq!(library.read_draft(&id).unwrap(), draft, "edits stay");
        assert_eq!(fs::read(&file).unwrap(), original, "the original is never written");

        // A changed file is a separate project with its own name.
        let mut changed = Project::load(&file).unwrap();
        changed.files[0].duration = 40.0;
        write_project(&file, &changed);
        let other = open(&mut library);
        assert_ne!(other, id);
        assert_eq!(library.entry(&other).unwrap().name, "night 2");
        assert_eq!(library.read_draft(&id).unwrap(), draft);
        assert_eq!(open(&mut library), other);
        assert_eq!(library.entries().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn older_entries_with_an_external_file_get_a_copy_of_it() {
        let root = temp_root("adopt");
        let file = root.join("old.borncut.json");
        let saved = project("oldp0001", "old.borncut.json");
        write_project(&file, &saved);
        let original = fs::read(&file).unwrap();
        let mut library = Library::open(&root.join("projects"));
        let mut draft = saved.clone();
        draft.files[0].duration = 15.0;
        library.write_draft(&mut draft, Some(file.clone()), "shots").unwrap();

        library.adopt_external_saves();
        library.adopt_external_saves();
        assert_eq!(library.read_saved("oldp0001").unwrap().files[0].duration, 10.0);
        let kept = library.read_draft("oldp0001").unwrap();
        assert_eq!(kept.files[0].duration, 15.0, "unsaved changes stay");
        assert_eq!(kept.name, "old");
        assert_eq!(library.import_file(&file, saved).unwrap(), "oldp0001");
        assert_eq!(library.entries().len(), 1);

        // Deleting never reaches outside the library.
        library.remove("oldp0001").unwrap();
        assert_eq!(fs::read(&file).unwrap(), original);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn projects_with_the_same_name_stay_separate() {
        let root = temp_root("names");
        let mut library = Library::open(&root);
        for id in ["same0001", "same0002"] {
            let mut work = project(id, "Montage 31 Dec");
            library.write_draft(&mut work, None, "clips").unwrap();
            library.write_saved(&work).unwrap();
        }
        library.remove("same0001").unwrap();
        assert!(library.has_saved("same0002"));
        assert_eq!(library.entries().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn two_windows_keep_each_others_projects() {
        let dir = temp_root("two-windows");
        let mut a = Library::open(&dir);
        let mut b = Library::open(&dir);
        a.write_draft(&mut project("pa", "A"), None, "clips").unwrap();
        b.write_draft(&mut project("pb", "B"), None, "clips").unwrap();
        a.refresh();
        b.rename("pb", "Renamed B").unwrap();
        a.write_draft(&mut project("pa", "A"), None, "clips").unwrap();
        let listed = Library::open(&dir);
        assert!(listed.entry("pa").is_some());
        assert_eq!(listed.entry("pb").unwrap().name, "Renamed B");

        // A delete in one window is not undone by the other's next save.
        b.remove("pb").unwrap();
        // Even if an obsolete copy is found on disk, it is no longer a draft.
        project("pb", "Stale B").save(&b.draft_path("pb")).unwrap();
        assert!(a.lock("pb", "window-a").is_err());
        assert!(a.duplicate("pb").is_err());
        a.write_draft(&mut project("pa", "A"), None, "clips").unwrap();
        assert!(a.entry("pb").is_none() && Library::open(&dir).entry("pb").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_does_not_advance_the_saved_version_until_the_index_is_written() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_root("save-index-error");
        let mut library = Library::open(&dir);
        let mut project = project("pa", "Before");
        library.write_draft(&mut project, None, "clips").unwrap();
        library.write_saved(&project).unwrap();
        let lock = library.lock("pa", "owner").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(1)
            .open(dir.join(INDEX_FILE)).unwrap();
        project.name = "After".into();
        assert!(library.write_open_project(&lock, &mut project, "clips", true).is_err());
        assert_eq!(library.read_saved("pa").unwrap().name, "Before");
        assert_eq!(Library::open(&dir).entry("pa").unwrap().name, "Before");
        drop(held);
        let saved = fs::OpenOptions::new().read(true).share_mode(1)
            .open(library.saved_version_path("pa")).unwrap();
        assert!(library.write_open_project(&lock, &mut project, "clips", true).is_err());
        assert_eq!(Library::open(&dir).entry("pa").unwrap().name, "After");
        assert_eq!(library.read_draft("pa").unwrap().name, "After");
        assert_eq!(library.read_saved("pa").unwrap().name, "Before");
        drop(saved);
        library.write_open_project(&lock, &mut project, "clips", true).unwrap();
        assert_eq!(library.read_saved("pa").unwrap().name, "After");
        drop(lock);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn open_lists_a_draft_the_index_forgot() {
        let dir = temp_root("forgotten");
        let mut library = Library::open(&dir);
        library.write_draft(&mut project("pa", "A"), None, "clips").unwrap();
        fs::write(dir.join(INDEX_FILE), r#"{"version":1,"entries":[]}"#).unwrap();
        assert!(Library::open(&dir).entry("pa").is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_taken_over_lock_stops_beating() {
        let dir = temp_root("takeover");
        let library = Library::open(&dir);
        let first = library.lock("pa", "window-a").expect("free");
        let stale = serde_json::json!({ "token": "window-a", "beat": 0 });
        fs::write(library.lock_path("pa"), stale.to_string()).unwrap();
        let _second = library.lock("pa", "window-b").expect("stale lock");
        assert!(first.beat().is_err());
        drop(first);
        assert!(library.held_by_other("pa", "window-a", now_secs()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unreadable_draft_is_kept_aside_and_the_saved_version_opens() {
        let dir = temp_root("unreadable");
        let mut library = Library::open(&dir);
        let mut kept = project("pa", "A");
        library.write_draft(&mut kept, None, "clips").unwrap();
        library.write_saved(&kept).unwrap();
        fs::write(library.draft_path("pa"), [0u8; 64]).unwrap();
        assert_eq!(library.open_draft("pa").unwrap().name, "A");
        assert!(library.read_draft("pa").is_ok());
        let aside = format!("{}.corrupt", library.draft_path("pa").display());
        assert_eq!(fs::read(aside).unwrap(), [0u8; 64]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn saving_leaves_a_neighbouring_tmp_file_alone() {
        let dir = temp_root("neighbour");
        fs::write(dir.join("Foo.tmp"), "mine").unwrap();
        project("pa", "A").save(&dir.join("Foo.json")).unwrap();
        assert_eq!(fs::read_to_string(dir.join("Foo.tmp")).unwrap(), "mine");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(dir);
    }
}
