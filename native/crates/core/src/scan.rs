//! Turns chosen files and folders into project files: filters by extension, reads metadata with
//! FFmpeg, and classifies each file by name first, then by a cheap HUD check.

use std::path::{Path, PathBuf};

use crate::classify::classify_file;
use crate::model::Project;
use crate::{CancelFlag, VIDEO_EXTENSIONS, probe_media};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpandedInputs {
    /// Video files to consider, in input order (folder contents sorted by name).
    pub files: Vec<PathBuf>,
    /// Explicitly chosen files that are not video files.
    pub unsupported: usize,
    /// Explicitly chosen paths that no longer exist.
    pub missing: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanProgress {
    pub index: usize,
    pub total: usize,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanSummary {
    pub added: usize,
    pub skipped_existing: usize,
    pub unsupported: usize,
    pub failed: Vec<(String, String)>,
    pub cancelled: bool,
}

pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .is_some_and(|extension| VIDEO_EXTENSIONS.contains(&extension.as_str()))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Expands chosen files and folders (one level: the folder's own files, sorted by name).
pub fn expand_inputs(inputs: &[PathBuf]) -> ExpandedInputs {
    let mut expanded = ExpandedInputs::default();
    for input in inputs {
        if input.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(input)
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok())
                        .map(|entry| entry.path())
                        .filter(|path| path.is_file() && is_video_path(path))
                        .collect()
                })
                .unwrap_or_default();
            files.sort_by_key(|path| file_name(path).to_lowercase());
            expanded.files.extend(files);
        } else if input.is_file() {
            if is_video_path(input) {
                expanded.files.push(input.clone());
            } else {
                expanded.unsupported += 1;
            }
        } else {
            expanded.missing.push(input.clone());
        }
    }
    expanded
}

/// Probes and classifies every new video file into `project`. Existing files are left untouched;
/// duplicates inside the same selection are only added once.
pub fn scan_into(
    project: &mut Project,
    ffmpeg: &Path,
    inputs: &[PathBuf],
    cancel: &CancelFlag,
    mut progress: impl FnMut(ScanProgress),
) -> ScanSummary {
    let expanded = expand_inputs(inputs);
    let total = expanded.files.len();
    let mut summary = ScanSummary {
        unsupported: expanded.unsupported,
        ..ScanSummary::default()
    };
    for missing in &expanded.missing {
        summary
            .failed
            .push((missing.display().to_string(), "File not found.".to_string()));
    }
    for (index, path) in expanded.files.iter().enumerate() {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        progress(ScanProgress {
            index: index + 1,
            total,
            name: file_name(path),
        });
        if project.has_file_path(path) {
            summary.skipped_existing += 1;
            continue;
        }
        match probe_media(ffmpeg, path) {
            Ok(info) => {
                let (game, source) = classify_file(ffmpeg, path, Some(&info));
                project.add_file(path, &info, game, source);
                summary.added += 1;
            }
            Err(error) => summary.failed.push((file_name(path), error.to_string())),
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("borncut-scan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn video_extensions_are_case_insensitive() {
        for name in [
            "a.mp4", "b.MKV", "c.mov", "d.webm", "e.ts", "f.M2TS", "g.ogv",
        ] {
            assert!(is_video_path(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "b.jpg", "c.mp3", "d", "e.mp4.tmp", "f.mp4 "] {
            assert!(!is_video_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn expands_folders_without_recursing_and_sorts_by_name() {
        let dir = temp_dir("expand");
        std::fs::write(dir.join("b Valorant clip.mp4"), b"x").unwrap();
        std::fs::write(dir.join("a Apex clip.mp4"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("deep.mp4"), b"x").unwrap();
        let more = dir.join("more");
        std::fs::create_dir_all(&more).unwrap();
        let single = more.join("single.mov");
        std::fs::write(&single, b"x").unwrap();
        let text = dir.join("notes.txt");
        let gone = dir.join("gone.mp4");
        let expanded = expand_inputs(&[dir.clone(), single.clone(), text.clone(), gone.clone()]);
        let names: Vec<String> = expanded
            .files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["a Apex clip.mp4", "b Valorant clip.mp4", "single.mov"]
        );
        assert_eq!(expanded.unsupported, 1);
        assert_eq!(expanded.missing, vec![gone]);
        // A folder with no videos expands to nothing, not an error.
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(expand_inputs(&[empty]).files.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
