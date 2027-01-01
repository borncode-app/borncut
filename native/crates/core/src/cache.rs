//! Persistent per-file detection cache.
//!
//! An entry is keyed by the absolute file path, its size, its mtime in nanoseconds and the
//! detector id + raw version (`GameProfile::raw_version`), so a re-encoded/replaced file, a
//! moved file or a new raw detector version is always a miss. Detectors whose selection rules
//! change while the raw scan stays the same still hit and re-derive their output through
//! `GameProfile::derive_cached`; Apex caches its raw detection (samples, gunfire, grouped
//! events) and rebuilds shots from it without rescanning. Re-adding the same unchanged clips
//! reuses the stored detection instantly.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::local_data_dir;
use crate::model::MediaFile;
use crate::profile::{DetectOutput, GameProfile};

/// Detection result cache stored as JSON files under `root`.
#[derive(Clone, Debug)]
pub struct DetectCache {
    root: PathBuf,
}

/// Identity fields plus the stored result. On load every identity field must match the current
/// profile's raw version and file metadata, and `derive_cached` must accept the payload;
/// anything else (missing, corrupt, old schema without `raw_version`, stale raw payload) is a
/// cache miss.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct CacheEntry {
    path: String,
    size: u64,
    mtime_ns: u64,
    profile_id: String,
    raw_version: String,
    output: DetectOutput,
}

impl DetectCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Folder holding the `<profile_id>-<hash>.json` entries.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the cached detection re-derived under the current rules when the raw version
    /// and file identity are unchanged. `None` is a miss.
    pub fn load(&self, profile: &dyn GameProfile, file: &MediaFile) -> Option<DetectOutput> {
        let (path, size, mtime_ns) = file_identity(&file.path)?;
        if file.size != size {
            return None;
        }
        let entry_path = self.entry_path(profile, &path, size, mtime_ns);
        let raw = fs::read_to_string(&entry_path).ok()?;
        let entry: CacheEntry = serde_json::from_str(&raw).ok()?;
        if entry.path != path
            || entry.size != size
            || entry.mtime_ns != mtime_ns
            || entry.profile_id != profile.id()
            || entry.raw_version != profile.raw_version()
        {
            return None;
        }
        profile.derive_cached(entry.output)
    }

    /// Stores `output` atomically (temp file + rename). Write errors are ignored: the cache is
    /// only a speed-up and must never fail an analysis.
    pub fn store(&self, profile: &dyn GameProfile, file: &MediaFile, output: &DetectOutput) {
        let Some((path, size, mtime_ns)) = file_identity(&file.path) else {
            return;
        };
        if file.size != size {
            return;
        }
        let entry = CacheEntry {
            path: path.clone(),
            size,
            mtime_ns,
            profile_id: profile.id().to_string(),
            raw_version: profile.raw_version().to_string(),
            output: output.clone(),
        };
        let Ok(json) = serde_json::to_string_pretty(&entry) else {
            return;
        };
        if fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let entry_path = self.entry_path(profile, &path, size, mtime_ns);
        static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = entry_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry.json".to_string());
        let temp_path = self
            .root
            .join(format!(".{file_name}.{}-{serial}.tmp", std::process::id()));
        if fs::write(&temp_path, json).is_err() {
            let _ = fs::remove_file(&temp_path);
            return;
        }
        if fs::rename(&temp_path, &entry_path).is_err() {
            let _ = fs::remove_file(&temp_path);
        }
    }

    fn entry_path(
        &self,
        profile: &dyn GameProfile,
        path: &str,
        size: u64,
        mtime_ns: u64,
    ) -> PathBuf {
        self.root
            .join(entry_file_name(profile, path, size, mtime_ns))
    }
}

impl Default for DetectCache {
    fn default() -> Self {
        Self::new(local_data_dir().join("cache").join("detect"))
    }
}

/// `<profile_id>-<first 32 hex of sha256(path, size, mtime_ns, profile id, raw version)>.json`
fn entry_file_name(profile: &dyn GameProfile, path: &str, size: u64, mtime_ns: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update([0u8]);
    hasher.update(size.to_le_bytes());
    hasher.update(mtime_ns.to_le_bytes());
    hasher.update(profile.id().as_bytes());
    hasher.update([0u8]);
    hasher.update(profile.raw_version().as_bytes());
    let digest = hasher.finalize();
    let mut key = String::with_capacity(32);
    for byte in &digest[..16] {
        key.push_str(&format!("{byte:02x}"));
    }
    let profile_part: String = profile
        .id()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{profile_part}-{key}.json")
}

/// Canonical-ish absolute path string, file size and mtime in nanoseconds since the epoch.
fn file_identity(path: &Path) -> Option<(String, u64, u64)> {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let absolute = if resolved.is_absolute() {
        resolved
    } else {
        std::env::current_dir().ok()?.join(resolved)
    };
    let path_text = absolute.to_string_lossy().into_owned();
    let meta = fs::metadata(&absolute).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let modified = meta.modified().ok()?;
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let mtime_ns = u64::try_from(nanos).unwrap_or(u64::MAX);
    Some((path_text, size, mtime_ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EventKind, GameId, ShotKind};
    use crate::profile::{NewEvent, NewShot, TestProfile};
    use std::time::Duration;

    struct WrappedProfile {
        id: &'static str,
        version: &'static str,
        raw_version: &'static str,
    }

    impl GameProfile for WrappedProfile {
        fn id(&self) -> &'static str {
            self.id
        }

        fn game(&self) -> GameId {
            GameId::Apex
        }

        fn version(&self) -> &'static str {
            self.version
        }

        fn raw_version(&self) -> &'static str {
            self.raw_version
        }

        fn detect(
            &self,
            ffmpeg: &Path,
            file: &MediaFile,
            cancel: &crate::CancelFlag,
            progress: &mut dyn FnMut(f64),
        ) -> Result<DetectOutput, crate::DetectError> {
            TestProfile { delay_ms: 0 }.detect(ffmpeg, file, cancel, progress)
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("borncut-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn media_file(path: &Path) -> MediaFile {
        let meta = fs::metadata(path).unwrap();
        MediaFile {
            id: "f1".into(),
            path: path.to_path_buf(),
            name: "clip.mp4".into(),
            duration: 40.0,
            size: meta.len(),
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio: true,
            game: GameId::Apex,
            game_source: crate::GameSource::Filename,
            analyzed_by: None,
        }
    }

    fn sample_output() -> DetectOutput {
        DetectOutput {
            events: vec![NewEvent {
                kind: EventKind::Fight,
                start: 1.0,
                end: 2.5,
                label: "Fight".into(),
                score: 0.9,
            }],
            shots: vec![NewShot {
                start: 1.0,
                end: 2.5,
                kind: ShotKind::Fight,
                reason: "Fight".into(),
                score: 0.9,
                enabled: true,
            }],
            raw: None,
        }
    }

    fn entry_files(cache: &DetectCache) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(cache.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn stores_and_loads_identity_checked_entries() {
        let dir = temp_dir("roundtrip");
        let clip = dir.join("clip.mp4");
        fs::write(&clip, b"x").unwrap();
        let file = media_file(&clip);
        let output = sample_output();
        let profile = TestProfile { delay_ms: 0 };
        let cache = DetectCache::new(dir.join("cache"));

        assert_eq!(cache.load(&profile, &file), None, "empty cache misses");
        cache.store(&profile, &file, &output);
        assert_eq!(cache.load(&profile, &file), Some(output.clone()));

        // Entry file is `<profile_id>-<32 hex>.json`; no temp files are left behind.
        let entries = entry_files(&cache);
        assert_eq!(entries.len(), 1, "{entries:?}");
        let name = &entries[0];
        assert!(name.starts_with("test-"), "{name}");
        assert_eq!(name.len(), "test-".len() + 32 + ".json".len(), "{name}");
        assert!(name.ends_with(".json"));
        assert!(
            name["test-".len()..name.len() - ".json".len()]
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        // Readable JSON envelope with identity fields and the output.
        let raw = fs::read_to_string(cache.root().join(name)).unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        for key in [
            "path",
            "size",
            "mtime_ns",
            "profile_id",
            "raw_version",
            "output",
        ] {
            assert!(json.get(key).is_some(), "missing {key} in {raw}");
        }
        assert_eq!(json["profile_id"], "test");
        assert_eq!(json["raw_version"], "1");
        assert_eq!(json["output"]["shots"][0]["kind"], "fight");
        assert_eq!(json["output"]["events"][0]["kind"], "fight");

        // A selection-rule-only version bump keeps the same raw version: the entry still
        // hits and the default `derive_cached` returns the stored output unchanged.
        let newer = WrappedProfile {
            id: "test",
            version: "2",
            raw_version: "1",
        };
        assert_eq!(cache.load(&newer, &file), Some(output.clone()));
        cache.store(&newer, &file, &output);
        assert_eq!(cache.load(&newer, &file), Some(output.clone()));
        assert_eq!(cache.load(&profile, &file), Some(output.clone()));
        assert_eq!(entry_files(&cache).len(), 1);

        // A different raw version misses and stores under its own key.
        let raw_newer = WrappedProfile {
            id: "test",
            version: "1",
            raw_version: "2",
        };
        assert_eq!(cache.load(&raw_newer, &file), None);
        cache.store(&raw_newer, &file, &output);
        assert_eq!(cache.load(&raw_newer, &file), Some(output.clone()));
        assert_eq!(cache.load(&profile, &file), Some(output.clone()));
        assert_eq!(entry_files(&cache).len(), 2);

        // A different detector id misses.
        let other = WrappedProfile {
            id: "other",
            version: "1",
            raw_version: "1",
        };
        assert_eq!(cache.load(&other, &file), None);

        // An old-style entry without `raw_version` (round-2 cache format) misses.
        let (path_text, size, mtime_ns) = file_identity(&clip).unwrap();
        let original_entry = cache
            .root()
            .join(entry_file_name(&profile, &path_text, size, mtime_ns));
        let original_json = fs::read_to_string(&original_entry).unwrap();
        let mut old_style: serde_json::Value = serde_json::from_str(&original_json).unwrap();
        let raw_version = old_style
            .as_object_mut()
            .unwrap()
            .remove("raw_version")
            .unwrap();
        old_style["profile_version"] = raw_version;
        fs::write(&original_entry, serde_json::to_string(&old_style).unwrap()).unwrap();
        assert_eq!(cache.load(&profile, &file), None);
        fs::write(&original_entry, original_json).unwrap();
        assert_eq!(cache.load(&profile, &file), Some(output.clone()));

        // Identical file content at another path misses (path is in the key).
        let copy = dir.join("copy.mp4");
        fs::write(&copy, b"x").unwrap();
        let copy_file = media_file(&copy);
        assert_eq!(cache.load(&profile, &copy_file), None);
        cache.store(&profile, &copy_file, &output);
        assert_eq!(cache.load(&profile, &copy_file), Some(output));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_file_or_corrupt_entry_misses() {
        let dir = temp_dir("changed");
        let clip = dir.join("clip.mp4");
        fs::write(&clip, b"x").unwrap();
        let file = media_file(&clip);
        let output = sample_output();
        let profile = TestProfile { delay_ms: 0 };
        let cache = DetectCache::new(dir.join("cache"));
        cache.store(&profile, &file, &output);
        assert!(cache.load(&profile, &file).is_some());

        // Same size, new mtime -> miss.
        let handle = fs::OpenOptions::new().write(true).open(&clip).unwrap();
        handle
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        drop(handle);
        let moved_mtime = media_file(&clip);
        assert_eq!(cache.load(&profile, &moved_mtime), None);
        cache.store(&profile, &moved_mtime, &output);
        assert!(cache.load(&profile, &moved_mtime).is_some());

        // Changed size (re-encoded/replaced file) -> miss.
        fs::write(&clip, b"rewritten!").unwrap();
        let resized = media_file(&clip);
        assert_eq!(cache.load(&profile, &resized), None);
        cache.store(&profile, &resized, &output);
        assert!(cache.load(&profile, &resized).is_some());

        // Stale project metadata (size changed in project but not on disk) -> miss.
        let mut stale = resized.clone();
        stale.size += 1;
        assert_eq!(cache.load(&profile, &stale), None);
        cache.store(&profile, &stale, &output);

        // Corrupt / wrong-identity entries are ignored (treat as miss).
        let (path_text, size, mtime_ns) = file_identity(&clip).unwrap();
        let entry = cache
            .root()
            .join(entry_file_name(&profile, &path_text, size, mtime_ns));
        assert!(entry.is_file(), "expected entry at {}", entry.display());
        let valid = fs::read_to_string(&entry).unwrap();
        fs::write(&entry, b"{not json").unwrap();
        assert_eq!(cache.load(&profile, &resized), None);
        fs::write(&entry, b"{}").unwrap();
        assert_eq!(cache.load(&profile, &resized), None);
        // Valid JSON whose identity fields do not match the file is rejected too.
        let mut value: serde_json::Value = serde_json::from_str(&valid).unwrap();
        value["path"] = serde_json::json!("C:/elsewhere/clip.mp4");
        fs::write(&entry, serde_json::to_string(&value).unwrap()).unwrap();
        assert_eq!(cache.load(&profile, &resized), None);
        value["path"] = serde_json::json!(path_text);
        value["mtime_ns"] = serde_json::json!(1u64);
        fs::write(&entry, serde_json::to_string(&value).unwrap()).unwrap();
        assert_eq!(cache.load(&profile, &resized), None);
        value["mtime_ns"] = serde_json::json!(mtime_ns);
        value["raw_version"] = serde_json::json!("9");
        fs::write(&entry, serde_json::to_string(&value).unwrap()).unwrap();
        assert_eq!(cache.load(&profile, &resized), None);
        fs::write(&entry, &valid).unwrap();
        assert!(cache.load(&profile, &resized).is_some());

        // Missing source file: load misses and store is a no-op (no panic, no new entry).
        fs::remove_file(&clip).unwrap();
        let before = entry_files(&cache).len();
        assert_eq!(cache.load(&profile, &resized), None);
        cache.store(&profile, &resized, &output);
        assert_eq!(entry_files(&cache).len(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apex_cache_rederives_shots_from_raw_and_rejects_raw_less_entries() {
        use crate::apex::detect::{Event as RawEvent, EventKind as RawEventKind};
        use crate::apex::{RAW_VERSION, RawDetection};
        use crate::profile::detector_for;

        fn sample_raw() -> RawDetection {
            RawDetection {
                version: RAW_VERSION.to_string(),
                duration: 20.0,
                events: vec![RawEvent {
                    kind: RawEventKind::KnockedDown,
                    onset: 10.0,
                    end: 10.75,
                    peak_kd: 0.92,
                    peak_elim: 0.1,
                    assist_score: 0.0,
                    x: 350,
                    y: 383,
                }],
                samples: Vec::new(),
                gunfire: Vec::new(),
            }
        }

        let dir = temp_dir("apex-raw");
        let clip = dir.join("clip.mp4");
        fs::write(&clip, b"x").unwrap();
        let mut file = media_file(&clip);
        file.duration = 20.0;
        let raw = sample_raw();
        let mut derived = crate::apex::build_detection(&raw).unwrap();
        assert!(derived.raw.is_none());
        assert_eq!(derived.shots.len(), 1);
        assert_eq!(derived.events.len(), 1);
        derived.raw = Some(Box::new(raw));

        let cache = DetectCache::new(dir.join("cache"));
        let profile = detector_for(GameId::Apex).unwrap();
        cache.store(profile, &file, &derived);

        let entries = entry_files(&cache);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(entries[0].starts_with("apex-"), "{entries:?}");
        let entry = cache.root().join(&entries[0]);
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&entry).unwrap()).unwrap();
        assert_eq!(json["profile_id"], "apex");
        assert_eq!(json["raw_version"], "raw1");
        assert_eq!(json["output"]["raw"]["version"], "raw1");
        assert_eq!(json["output"]["raw"]["duration"], 20.0);
        assert_eq!(json["output"]["raw"]["events"][0]["kind"], "KnockedDown");
        assert_eq!(
            json["output"]["raw"]["samples"].as_array().unwrap().len(),
            0
        );
        assert_eq!(
            json["output"]["raw"]["gunfire"].as_array().unwrap().len(),
            0
        );
        assert_eq!(json["output"]["shots"].as_array().unwrap().len(), 1);

        // Tamper the stored shots/events away: load must ignore them and re-derive the
        // output from `output.raw` under the current rules.
        let mut tampered = json.clone();
        tampered["output"]["shots"] = serde_json::json!([]);
        tampered["output"]["events"] = serde_json::json!([]);
        fs::write(&entry, serde_json::to_string(&tampered).unwrap()).unwrap();
        let loaded = cache
            .load(profile, &file)
            .expect("cached raw payload re-derives the output");
        assert!(loaded.raw.is_none());
        assert_eq!(loaded.shots.len(), 1);
        assert_eq!(loaded.shots[0].kind, ShotKind::KnockedDown);
        assert_eq!(loaded.events.len(), 1);
        assert_eq!(loaded.events[0].kind, EventKind::KnockedDown);

        // A raw-less (round-2 style) cached output is a miss.
        let mut raw_less = json;
        raw_less["output"]
            .as_object_mut()
            .unwrap()
            .remove("raw")
            .expect("stored output carries raw");
        fs::write(&entry, serde_json::to_string(&raw_less).unwrap()).unwrap();
        assert_eq!(cache.load(profile, &file), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
