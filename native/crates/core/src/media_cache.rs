//! Bounded, thread-safe disk cache for the timeline editor's media helpers (waveforms,
//! thumbnails and future proxies).
//!
//! Entries are `<key>.<ext>` files under the cache root. Keys come from [`cache_key`]: a
//! sanitized namespace plus the first 32 hex characters of SHA-256 over length-prefixed parts,
//! so callers derive them from the media identity and the requested parameters. Inserts are
//! atomic (temp file + rename) and every successful insert evicts least-recently-used entries
//! until the root fits `max_bytes`. The root directory is created lazily on the first insert.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::{CoreError, local_data_dir};

/// Default cache budget: 256 MiB.
pub const DEFAULT_MEDIA_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Environment override for the cache budget in (possibly fractional) MiB.
pub const CACHE_ENV_VAR: &str = "BORNCUT_TIMELINE_CACHE_MB";

const MIB: f64 = 1_048_576.0;
const STALE_TEMP_SECONDS: u64 = 3600;
const TEMP_PREFIX: &str = ".tmp-";

/// A bounded disk cache shared by timeline media helpers. Clones point at the same root and
/// limit; inserts and eviction are serialized process-wide.
#[derive(Clone, Debug)]
pub struct MediaCache {
    root: PathBuf,
    max_bytes: u64,
}

impl MediaCache {
    /// Creates a cache at `root` with the given byte budget. The directory is created lazily.
    pub fn new(root: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            root: root.into(),
            max_bytes,
        }
    }

    /// Default cache root with the budget from `BORNCUT_TIMELINE_CACHE_MB` (or the default).
    pub fn from_env() -> Self {
        Self::new(default_root(), max_bytes_from_env())
    }

    /// Alias for [`MediaCache::from_env`].
    pub fn default_cache() -> Self {
        Self::from_env()
    }

    /// Folder holding the cache entries.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Maximum number of bytes of entries kept in the cache.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Returns the existing entry for `(key, ext)`, touching its modified time for LRU. `None`
    /// when the entry is missing or not a regular file.
    pub fn get(&self, key: &str, ext: &str) -> Option<PathBuf> {
        let path = self.entry_path(key, ext);
        if !path.is_file() {
            return None;
        }
        touch(&path);
        Some(path)
    }

    /// Writes `bytes` as the entry for `(key, ext)` and runs eviction. Returns `None` when the
    /// entry is larger than `max_bytes` or cannot be written.
    pub fn put_bytes(&self, key: &str, ext: &str, bytes: &[u8]) -> Option<PathBuf> {
        let size = bytes.len() as u64;
        if size > self.max_bytes {
            return None;
        }
        fs::create_dir_all(&self.root).ok()?;
        let _guard = eviction_lock();
        let entry = self.entry_path(key, ext);
        let temp = self.temp_path("bytes");
        if fs::write(&temp, bytes).is_err() {
            let _ = fs::remove_file(&temp);
            return None;
        }
        let stored = match fs::rename(&temp, &entry) {
            Ok(()) => true,
            Err(_) => {
                // Windows cannot rename over an existing file; replace it instead.
                entry.is_file()
                    && fs::remove_file(&entry).is_ok()
                    && fs::rename(&temp, &entry).is_ok()
            }
        };
        if !stored {
            let _ = fs::remove_file(&temp);
            return entry.is_file().then_some(entry);
        }
        self.evict_locked(Some(&entry));
        Some(entry)
    }

    /// Atomically moves `temp_path` into the entry for `(key, ext)` and runs eviction. When a
    /// valid entry already exists, the temp file is dropped and the existing entry returned. On
    /// any failure the temp file is removed and the error returned; an entry larger than
    /// `max_bytes` is rejected with [`CoreError::Invalid`].
    pub fn put_temp_file(
        &self,
        key: &str,
        ext: &str,
        temp_path: &Path,
    ) -> Result<PathBuf, CoreError> {
        let result = self.put_existing_temp(key, ext, temp_path);
        // After a successful rename the temp path no longer exists; on existing-entry and error
        // paths this drops the temp file.
        let _ = fs::remove_file(temp_path);
        result
    }

    fn put_existing_temp(
        &self,
        key: &str,
        ext: &str,
        temp_path: &Path,
    ) -> Result<PathBuf, CoreError> {
        let meta = fs::metadata(temp_path).map_err(|error| {
            CoreError::Io(format!("Cache temp file {}: {error}", temp_path.display()))
        })?;
        if !meta.is_file() {
            return Err(CoreError::Invalid(
                "Cache temp path is not a file.".to_string(),
            ));
        }
        let size = meta.len();
        if size > self.max_bytes {
            return Err(CoreError::Invalid(format!(
                "Cache entry of {size} bytes exceeds the {} byte limit.",
                self.max_bytes
            )));
        }
        fs::create_dir_all(&self.root)?;
        let _guard = eviction_lock();
        let entry = self.entry_path(key, ext);
        if entry.is_file() {
            touch(&entry);
            self.evict_locked(Some(&entry));
            return Ok(entry);
        }
        match fs::rename(temp_path, &entry) {
            Ok(()) => {
                self.evict_locked(Some(&entry));
                Ok(entry)
            }
            Err(error) => {
                if entry.is_file() {
                    touch(&entry);
                    self.evict_locked(Some(&entry));
                    Ok(entry)
                } else {
                    Err(CoreError::Io(format!(
                        "Could not store cache entry at {}: {error}",
                        entry.display()
                    )))
                }
            }
        }
    }

    /// Removes stale temp files and evicts least-recently-used entries until the cache fits
    /// `max_bytes`.
    pub fn sweep(&self) {
        let _guard = eviction_lock();
        self.evict_locked(None);
    }

    /// Sum of the sizes of all cache entries (temp files excluded).
    pub fn total_bytes(&self) -> u64 {
        let _guard = eviction_lock();
        self.entry_files().iter().map(|entry| entry.len).sum()
    }

    /// Number of cache entries (temp files excluded).
    pub fn entry_count(&self) -> usize {
        let _guard = eviction_lock();
        self.entry_files().len()
    }

    /// Unique temp path under the cache root, named `.tmp-<label>-<pid>-<serial>` so eviction
    /// recognizes it as an in-progress temp file. Callers create the root before writing.
    pub fn temp_path(&self, label: &str) -> PathBuf {
        static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(24)
            .collect();
        let label = if label.is_empty() {
            "tmp".to_string()
        } else {
            label
        };
        self.root.join(format!(
            "{TEMP_PREFIX}{label}-{}-{serial}",
            std::process::id()
        ))
    }

    fn entry_path(&self, key: &str, ext: &str) -> PathBuf {
        self.root
            .join(format!("{}.{}", sanitize_key(key), sanitize_ext(ext)))
    }

    fn entry_files(&self) -> Vec<EntryFile> {
        let mut entries = Vec::new();
        let Ok(read_dir) = fs::read_dir(&self.root) else {
            return entries;
        };
        for item in read_dir.flatten() {
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if item.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                continue;
            }
            entries.push(EntryFile {
                path: item.path(),
                len: meta.len(),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
            });
        }
        entries
    }

    /// Scans the root, cleans `.tmp-*` leftovers older than one hour, then deletes the oldest
    /// entries by modified time until the total fits `max_bytes`. `keep` is never evicted.
    fn evict_locked(&self, keep: Option<&Path>) {
        let Ok(read_dir) = fs::read_dir(&self.root) else {
            return;
        };
        let now = SystemTime::now();
        let stale_age = Duration::from_secs(STALE_TEMP_SECONDS);
        let mut entries: Vec<EntryFile> = Vec::new();
        let mut total: u64 = 0;
        for item in read_dir.flatten() {
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let path = item.path();
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            if item.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                let stale = now
                    .duration_since(modified)
                    .is_ok_and(|age| age > stale_age);
                if stale {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            total = total.saturating_add(meta.len());
            entries.push(EntryFile {
                path,
                len: meta.len(),
                modified,
            });
        }
        if total <= self.max_bytes {
            return;
        }
        entries.sort_by(|left, right| {
            left.modified
                .cmp(&right.modified)
                .then_with(|| left.path.cmp(&right.path))
        });
        for entry in entries {
            if total <= self.max_bytes {
                break;
            }
            if keep.is_some_and(|keep| keep == entry.path.as_path()) {
                continue;
            }
            match fs::remove_file(&entry.path) {
                Ok(()) => total = total.saturating_sub(entry.len),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    total = total.saturating_sub(entry.len);
                }
                Err(_) => {}
            }
        }
    }
}

impl Default for MediaCache {
    fn default() -> Self {
        Self::default_cache()
    }
}

struct EntryFile {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

/// Process-wide mutex serializing inserts, eviction and scans so concurrent helpers cannot
/// race on temp cleanup or evict freshly inserted entries.
fn eviction_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Default timeline cache root: `%LOCALAPPDATA%\BornCut\cache\timeline`.
pub fn default_root() -> PathBuf {
    local_data_dir().join("cache").join("timeline")
}

/// Parses a MiB budget (`f64`, finite and >= 0, decimals allowed) into bytes, rounded to the
/// nearest byte. Returns `None` for invalid, negative, non-finite or overflowing input.
pub fn parse_max_bytes_mb(text: &str) -> Option<u64> {
    let mb: f64 = text.trim().parse().ok()?;
    if !mb.is_finite() || mb < 0.0 {
        return None;
    }
    let bytes = (mb * MIB).round();
    if !bytes.is_finite() || bytes < 0.0 || bytes >= u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

/// Cache budget from `BORNCUT_TIMELINE_CACHE_MB`, falling back to [`DEFAULT_MEDIA_CACHE_BYTES`]
/// when unset or invalid.
pub fn max_bytes_from_env() -> u64 {
    std::env::var(CACHE_ENV_VAR)
        .ok()
        .and_then(|text| parse_max_bytes_mb(&text))
        .unwrap_or(DEFAULT_MEDIA_CACHE_BYTES)
}

/// Canonical absolute path string, file size and mtime in nanoseconds since the epoch. `None`
/// when the path is missing, not a regular file, or its metadata cannot be read.
pub fn media_identity(path: &Path) -> Option<(String, u64, u64)> {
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

/// Deterministic safe filename stem: `<sanitized namespace>-<first 32 hex of sha256>`.
/// Each namespace and part is hashed with its length prefix, so different part splits never
/// collide.
pub fn cache_key(namespace: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update((namespace.len() as u64).to_le_bytes());
    hasher.update(namespace.as_bytes());
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{}-{hex}", sanitize_namespace(namespace))
}

fn sanitize_namespace(namespace: &str) -> String {
    let sanitized: String = namespace
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    if sanitized.is_empty() {
        "cache".to_string()
    } else {
        sanitized
    }
}

fn sanitize_key(key: &str) -> String {
    let sanitized: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if sanitized.is_empty() {
        "entry".to_string()
    } else {
        sanitized
    }
}

fn sanitize_ext(ext: &str) -> String {
    let sanitized: String = ext.chars().filter(char::is_ascii_alphanumeric).collect();
    if sanitized.is_empty() {
        "bin".to_string()
    } else {
        sanitized
    }
}

fn touch(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "borncut-media-cache-{name}-{}-{serial}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn cache_keys_are_deterministic_and_unambiguous() {
        let first = cache_key("wave-v1", &["C:/clip.mp4", "100", "200", "0", "60", "64"]);
        let second = cache_key("wave-v1", &["C:/clip.mp4", "100", "200", "0", "60", "64"]);
        assert_eq!(first, second);
        let prefix = "wave-v1-";
        assert!(first.starts_with(prefix), "{first}");
        assert_eq!(first.len(), prefix.len() + 32);
        assert!(
            first[prefix.len()..].chars().all(|c| c.is_ascii_hexdigit()),
            "{first}"
        );

        // Different parameters change the key.
        assert_ne!(
            first,
            cache_key("wave-v1", &["C:/clip.mp4", "100", "200", "0", "61", "64"])
        );
        assert_ne!(first, cache_key("thumb-v1", &["C:/clip.mp4", "100"]));

        // Length prefixes prevent separator ambiguity between namespace and parts.
        assert_ne!(cache_key("a", &["bc"]), cache_key("ab", &["c"]));
        assert_ne!(cache_key("a", &["b", "c"]), cache_key("a", &["bc"]));
        assert_ne!(cache_key("a", &["a-b", "c"]), cache_key("a", &["a", "b-c"]));
        assert_ne!(cache_key("a", &["b"]), cache_key("a", &["b", ""]));

        // Unsafe namespace characters are sanitized and a namespace never escapes the root.
        let unsafe_key = cache_key("../we ird/name", &["x"]);
        assert!(unsafe_key.starts_with("___we_ird_name-"), "{unsafe_key}");
        assert!(!unsafe_key.contains('/'));
        assert!(!unsafe_key.contains(' '));
        assert!(cache_key("", &["x"]).starts_with("cache-"));
    }

    #[test]
    fn put_and_get_round_trip_with_lazy_root() {
        let dir = temp_dir("roundtrip");
        let root = dir.join("nested").join("cache");
        let cache = MediaCache::new(&root, 1024);
        assert_eq!(cache.root(), root.as_path());
        assert_eq!(cache.max_bytes(), 1024);
        assert!(!root.exists(), "root is created lazily");
        assert_eq!(cache.get("missing", "json"), None);
        assert!(!root.exists());

        let path = cache
            .put_bytes("wave-abc", "json", br#"{"ok":true}"#)
            .expect("small entry is stored");
        assert!(root.is_dir());
        assert_eq!(path, root.join("wave-abc.json"));
        assert_eq!(fs::read(&path).unwrap(), br#"{"ok":true}"#);
        assert_eq!(cache.get("wave-abc", "json"), Some(path.clone()));
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 11);

        // Overwriting the same entry replaces its contents.
        let replaced = cache.put_bytes("wave-abc", "json", b"new").unwrap();
        assert_eq!(replaced, path);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 3);

        // Clones share the same root and limit.
        let clone = cache.clone();
        assert_eq!(clone.root(), cache.root());
        assert_eq!(clone.max_bytes(), cache.max_bytes());
        assert!(clone.get("wave-abc", "json").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_temp_file_moves_or_keeps_existing_and_cleans_up() {
        let dir = temp_dir("tempfile");
        let cache = MediaCache::new(dir.join("cache"), 1024);

        let incoming = dir.join("incoming.json");
        fs::write(&incoming, b"payload").unwrap();
        let stored = cache.put_temp_file("t1", "json", &incoming).unwrap();
        assert!(!incoming.exists(), "temp is moved into the cache");
        assert_eq!(stored, cache.root().join("t1.json"));
        assert_eq!(fs::read(&stored).unwrap(), b"payload");

        // Existing entry wins; the newer temp file is dropped.
        let duplicate = dir.join("duplicate.json");
        fs::write(&duplicate, b"other").unwrap();
        let again = cache.put_temp_file("t1", "json", &duplicate).unwrap();
        assert_eq!(again, stored);
        assert!(!duplicate.exists());
        assert_eq!(fs::read(&stored).unwrap(), b"payload");

        // Oversized temp files are rejected and removed; existing entries are untouched.
        let big = dir.join("big.bin");
        fs::write(&big, vec![0u8; 1025]).unwrap();
        let error = cache.put_temp_file("big", "bin", &big).unwrap_err();
        assert!(matches!(error, CoreError::Invalid(_)), "{error:?}");
        assert!(!big.exists());
        assert_eq!(cache.get("big", "bin"), None);
        assert!(cache.get("t1", "json").is_some());

        // Missing temp file is an error and does not create an entry.
        let missing = dir.join("missing.bin");
        let error = cache.put_temp_file("missing", "bin", &missing).unwrap_err();
        assert!(matches!(error, CoreError::Io(_)), "{error:?}");
        assert_eq!(cache.get("missing", "bin"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn touch_keeps_recently_used_entry_alive() {
        let dir = temp_dir("lru-touch");
        let cache = MediaCache::new(dir.join("cache"), 250);
        let a = cache.put_bytes("a", "bin", &[1u8; 100]).unwrap();
        let b = cache.put_bytes("b", "bin", &[2u8; 100]).unwrap();
        assert!(a.is_file() && b.is_file());

        let now = SystemTime::now();
        set_mtime(&b, now - Duration::from_secs(5));
        set_mtime(&a, now - Duration::from_secs(10));
        // Reading `a` touches its mtime, making it newer than `b`.
        assert_eq!(cache.get("a", "bin"), Some(a.clone()));

        let c = cache.put_bytes("c", "bin", &[3u8; 100]).unwrap();
        assert!(c.is_file());
        assert!(a.is_file(), "touched entry survives eviction");
        assert!(!b.exists(), "oldest untouched entry is evicted");
        assert!(c.is_file(), "just-inserted entry survives eviction");
        assert_eq!(cache.entry_count(), 2);
        assert_eq!(cache.total_bytes(), 200);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn many_inserts_stay_under_the_byte_limit() {
        let dir = temp_dir("lru-many");
        let root = dir.join("cache");
        let cache = MediaCache::new(&root, 1000);
        for index in 0..50 {
            let key = format!("entry-{index:02}");
            cache
                .put_bytes(&key, "bin", &[index as u8; 100])
                .unwrap_or_else(|| panic!("entry {index} fits the budget"));
            assert!(cache.total_bytes() <= 1000);
            assert!(cache.entry_count() <= 10);
            assert!(
                cache.get(&key, "bin").is_some(),
                "just-inserted entry {index} stays cached"
            );
        }
        assert_eq!(cache.entry_count(), 10);
        assert_eq!(cache.total_bytes(), 1000);
        assert_eq!(
            cache.get("entry-00", "bin"),
            None,
            "oldest entry was evicted"
        );
        assert!(cache.get("entry-49", "bin").is_some());
        let files = fs::read_dir(&root).unwrap().count();
        assert_eq!(files, 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_entries_are_rejected_without_touching_others() {
        let dir = temp_dir("oversized");
        let cache = MediaCache::new(dir.join("cache"), 100);
        let small = cache.put_bytes("small", "bin", &[7u8; 40]).unwrap();
        assert_eq!(cache.put_bytes("large", "bin", &[0u8; 101]), None);
        assert_eq!(cache.get("large", "bin"), None);
        assert_eq!(cache.get("small", "bin"), Some(small.clone()));
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 40);

        // Exactly at the limit is allowed.
        let exact = cache.put_bytes("exact", "bin", &[1u8; 100]).unwrap();
        assert!(exact.is_file());
        assert_eq!(cache.entry_count(), 1, "small was evicted to fit exact");
        assert_eq!(cache.total_bytes(), 100);
        assert!(cache.get("exact", "bin").is_some());
        assert!(cache.get("small", "bin").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_budget_only_accepts_empty_entries() {
        let dir = temp_dir("zero-budget");
        let cache = MediaCache::new(dir.join("cache"), 0);
        assert_eq!(cache.put_bytes("one", "bin", b"x"), None);
        assert!(cache.put_bytes("empty", "bin", b"").is_some());
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 0);

        let incoming = dir.join("temp.bin");
        fs::write(&incoming, b"x").unwrap();
        assert!(matches!(
            cache.put_temp_file("temp", "bin", &incoming),
            Err(CoreError::Invalid(_))
        ));
        assert!(!incoming.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_and_empty_extensions_or_keys_are_sanitized() {
        let dir = temp_dir("sanitize");
        let cache = MediaCache::new(dir.join("cache"), 1024);

        let weird_ext = cache.put_bytes("plain", "../j>s on!", b"x").unwrap();
        assert_eq!(weird_ext.parent(), Some(cache.root()));
        assert_eq!(weird_ext.file_name().unwrap(), "plain.json");

        let empty_ext = cache.put_bytes("empty-ext", "", b"y").unwrap();
        assert_eq!(empty_ext.file_name().unwrap(), "empty-ext.bin");
        let dots_ext = cache.put_bytes("dots-ext", "...", b"y").unwrap();
        assert_eq!(dots_ext.file_name().unwrap(), "dots-ext.bin");

        let traversal = cache.put_bytes("../evil key", "bin", b"z").unwrap();
        assert_eq!(traversal.parent(), Some(cache.root()));
        assert_eq!(traversal.file_name().unwrap(), "___evil_key.bin");
        assert_eq!(cache.get("../evil key", "bin"), Some(traversal));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_cleans_only_stale_temp_files() {
        let dir = temp_dir("temps");
        let cache = MediaCache::new(dir.join("cache"), 10_000);
        let entry = cache.put_bytes("keep", "bin", b"entry").unwrap();

        let stale = cache.root().join(".tmp-stale-0");
        let fresh = cache.root().join(".tmp-fresh-1");
        fs::write(&stale, vec![0u8; 500]).unwrap();
        fs::write(&fresh, vec![0u8; 600]).unwrap();
        let now = SystemTime::now();
        set_mtime(&stale, now - Duration::from_secs(2 * 3600));
        set_mtime(&fresh, now - Duration::from_secs(30));

        // Fresh temps are neither counted nor removed.
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 5);

        cache.sweep();
        assert!(!stale.exists(), "stale temp is cleaned");
        assert!(fresh.exists(), "fresh in-progress temp stays");
        assert!(entry.is_file());
        assert_eq!(cache.entry_count(), 1);

        // Inserts also clean stale temps without deleting fresh ones.
        let stale_two = cache.root().join(".tmp-stale-2");
        fs::write(&stale_two, b"leftover").unwrap();
        set_mtime(&stale_two, now - Duration::from_secs(2 * 3600));
        cache.put_bytes("keep2", "bin", b"entry2").unwrap();
        assert!(!stale_two.exists());
        assert!(fresh.exists());
        assert_eq!(cache.entry_count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_env_megabyte_budget() {
        assert_eq!(DEFAULT_MEDIA_CACHE_BYTES, 268_435_456);
        assert_eq!(parse_max_bytes_mb("256"), Some(268_435_456));
        assert_eq!(parse_max_bytes_mb(" 256 "), Some(268_435_456));
        assert_eq!(parse_max_bytes_mb("0"), Some(0));
        assert_eq!(parse_max_bytes_mb("0.5"), Some(524_288));
        assert_eq!(parse_max_bytes_mb("0.1"), Some(104_858));
        assert_eq!(parse_max_bytes_mb("0.000001"), Some(1));
        assert_eq!(parse_max_bytes_mb("12.25"), Some(12_845_056));

        assert_eq!(parse_max_bytes_mb(""), None);
        assert_eq!(parse_max_bytes_mb("   "), None);
        assert_eq!(parse_max_bytes_mb("abc"), None);
        assert_eq!(parse_max_bytes_mb("12MB"), None);
        assert_eq!(parse_max_bytes_mb("-1"), None);
        assert_eq!(parse_max_bytes_mb("-0.5"), None);
        assert_eq!(parse_max_bytes_mb("NaN"), None);
        assert_eq!(parse_max_bytes_mb("inf"), None);
        assert_eq!(parse_max_bytes_mb("-inf"), None);
        assert_eq!(parse_max_bytes_mb("1e999"), None);
        assert_eq!(parse_max_bytes_mb("1e300"), None);
    }

    #[test]
    fn media_identity_reports_canonical_path_size_and_mtime() {
        let dir = temp_dir("identity");
        assert_eq!(media_identity(&dir.join("missing.mp4")), None);
        assert_eq!(
            media_identity(&dir),
            None,
            "directories are not media files"
        );
        let clip = dir.join("clip.mp4");
        fs::write(&clip, b"12345").unwrap();
        let (path, size, mtime_ns) = media_identity(&clip).unwrap();
        assert_eq!(size, 5);
        assert!(mtime_ns > 0);
        assert_eq!(Path::new(&path).file_name().unwrap(), "clip.mp4");
        assert!(Path::new(&path).is_absolute());
        assert_eq!(media_identity(&clip).unwrap().0, path);

        fs::write(&clip, b"1234567890").unwrap();
        let (_, new_size, _) = media_identity(&clip).unwrap();
        assert_eq!(new_size, 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_cache_uses_local_cache_timeline_root() {
        let cache = MediaCache::default_cache();
        assert!(cache.root().ends_with(Path::new("cache").join("timeline")));
        assert_eq!(cache.max_bytes(), max_bytes_from_env());
    }
}
