//! Persistent LRU cache of measured EBU R128 loudness (`(integrated_lufs, peak, coverage)`)
//! per track ID.
//!
//! Stored at `~/.local/state/lyra/loudness-cache.json` with owner-only `0700` directory and
//! atomic `O_EXCL` `0600` file writes, bounded to [`DEFAULT_CAPACITY`] entries.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Maximum number of track loudness measurements retained on disk.
pub const DEFAULT_CAPACITY: usize = 5_000;
/// On-disk schema version. Legacy v0/v1 files (which could contain partial-seek snippets) are
/// ignored on load and rebuilt cleanly with full-track measurements.
pub const CACHE_SCHEMA_VERSION: u32 = 2;

fn default_coverage() -> f32 {
    1.0
}

/// One cached track measurement.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct LoudnessEntry {
    /// EBU R128 integrated loudness in LUFS.
    pub integrated_lufs: f32,
    /// Maximum linear sample peak amplitude (`1.0` = 0 dBFS).
    pub peak: f32,
    /// Fraction of track duration covered by this measurement (`0.0..=1.0`).
    #[serde(default = "default_coverage")]
    pub coverage: f32,
    /// Monotonic access tick used for LRU eviction.
    #[serde(default)]
    pub last_used: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: HashMap<String, LoudnessEntry>,
}

/// Default on-disk location: `$XDG_STATE_HOME/lyra/loudness-cache.json` (or
/// `~/.local/state/lyra/loudness-cache.json`).
pub fn default_cache_path() -> PathBuf {
    let base = dirs::state_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    base.join("lyra").join("loudness-cache.json")
}

/// Serializes sync and async loudness cache writes so concurrent threads cannot reorder
/// renames, and preserves dirty state across write failures so subsequent calls retry.
#[derive(Default)]
pub struct CacheSaver {
    io_lock: Mutex<()>,
    in_flight: AtomicBool,
}

impl CacheSaver {
    /// Persists any unsaved mutations synchronously under the serialized I/O lock.
    /// On error, the cache remains dirty so a later save retries cleanly.
    pub fn save_sync(&self, cache: &Mutex<LoudnessCache>) -> std::io::Result<()> {
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let snapshot = {
                let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.snapshot_for_save()
            };
            let Some((path, bytes, rev)) = snapshot else {
                return Ok(());
            };
            write_private_atomic(&path, &bytes)?;
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.mark_saved(rev);
            if !guard.is_dirty() {
                return Ok(());
            }
        }
    }

    /// Triggers at most one background writer thread to flush unsaved mutations in order.
    pub fn save_async(self: &Arc<Self>, cache: &Arc<Mutex<LoudnessCache>>) {
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.is_dirty() {
                return;
            }
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let saver = self.clone();
        let cache = cache.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("lyra-loudness-save".into())
            .spawn(move || saver.run_async_loop(&cache))
        {
            self.in_flight.store(false, Ordering::Release);
            log::warn!("loudness cache save thread spawn failed: {e}");
        }
    }

    fn run_async_loop(&self, cache: &Mutex<LoudnessCache>) {
        loop {
            if let Err(e) = self.save_sync(cache) {
                log::warn!("loudness cache save failed: {e}");
                self.in_flight.store(false, Ordering::Release);
                return;
            }
            self.in_flight.store(false, Ordering::Release);
            let still_dirty = cache.lock().unwrap_or_else(|e| e.into_inner()).is_dirty();
            if !still_dirty
                || self
                    .in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                return;
            }
        }
    }
}

/// Bounded LRU store mapping track IDs to measured `(integrated_lufs, peak)`.
pub struct LoudnessCache {
    path: Option<PathBuf>,
    capacity: usize,
    clock: u64,
    entries: HashMap<String, LoudnessEntry>,
    revision: u64,
    saved_revision: u64,
}

impl Default for LoudnessCache {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl LoudnessCache {
    /// Creates an in-memory-only cache (no disk I/O), useful for unit tests.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            capacity: DEFAULT_CAPACITY,
            clock: 0,
            entries: HashMap::new(),
            revision: 0,
            saved_revision: 0,
        }
    }

    /// Loads the default system loudness cache from `~/.local/state/lyra/loudness-cache.json`.
    pub fn system() -> Self {
        Self::open(default_cache_path())
    }

    /// Loads a cache backed by `path` with [`DEFAULT_CAPACITY`].
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_capacity(path, DEFAULT_CAPACITY)
    }

    /// Loads a cache backed by `path` bounded to `capacity` entries.
    pub fn open_with_capacity(path: PathBuf, capacity: usize) -> Self {
        let capacity = capacity.max(1);
        tighten_private_file(&path);
        let loaded = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<CacheFile>(&bytes) {
                Ok(file) if file.version == CACHE_SCHEMA_VERSION => file.entries,
                Ok(file) => {
                    log::info!(
                        "ignoring legacy loudness cache schema v{} (expected v{}); rebuilding cleanly",
                        file.version,
                        CACHE_SCHEMA_VERSION
                    );
                    HashMap::new()
                }
                Err(e) => {
                    log::warn!("loudness cache corrupt, starting fresh: {e}");
                    HashMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => {
                log::warn!("loudness cache unreadable, starting fresh: {e}");
                HashMap::new()
            }
        };
        let mut cache = Self {
            path: Some(path),
            capacity,
            clock: 0,
            entries: HashMap::with_capacity(loaded.len().min(capacity)),
            revision: 0,
            saved_revision: 0,
        };
        for (id, entry) in loaded {
            if !id.is_empty() && valid_measurement(entry.integrated_lufs, entry.peak) {
                cache.clock = cache.clock.max(entry.last_used);
                let coverage = if entry.coverage.is_finite() {
                    entry.coverage.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                cache.entries.insert(
                    id,
                    LoudnessEntry {
                        integrated_lufs: entry.integrated_lufs,
                        peak: entry.peak.clamp(0.0, 4.0),
                        coverage,
                        last_used: entry.last_used,
                    },
                );
            }
        }
        cache.evict_excess();
        cache
    }

    /// Looks up `(integrated_lufs, peak)` for `track_id`, bumping its LRU recency.
    pub fn get(&mut self, track_id: &str) -> Option<(f32, f32)> {
        let entry = self.entries.get_mut(track_id)?;
        self.clock = self.clock.saturating_add(1);
        entry.last_used = self.clock;
        Some((entry.integrated_lufs, entry.peak))
    }

    /// Returns the stored coverage ratio (`0.0..=1.0`) for `track_id`, if present.
    pub fn coverage(&self, track_id: &str) -> Option<f32> {
        self.entries.get(track_id).map(|e| e.coverage)
    }

    /// Returns whether `track_id` already has a cached measurement without mutating LRU order.
    pub fn contains(&self, track_id: &str) -> bool {
        self.entries.contains_key(track_id)
    }

    /// Number of entries currently stored in the cache.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when in-memory mutations have not yet been durably flushed to disk.
    pub fn is_dirty(&self) -> bool {
        self.path.is_some() && self.revision > self.saved_revision
    }

    /// Records or updates a full-coverage `(integrated_lufs, peak)` measurement for `track_id`.
    pub fn record(&mut self, track_id: impl Into<String>, integrated_lufs: f32, peak: f32) -> bool {
        self.record_with_coverage(track_id, integrated_lufs, peak, 1.0)
    }

    /// Records or updates `(integrated_lufs, peak)` with its measured duration coverage ratio
    /// (`0.0..=1.0`). Never overwrites an existing higher-coverage measurement with a lower-coverage
    /// snippet. Returns `true` if the measurement was accepted.
    pub fn record_with_coverage(
        &mut self,
        track_id: impl Into<String>,
        integrated_lufs: f32,
        peak: f32,
        coverage: f32,
    ) -> bool {
        let id = track_id.into();
        if id.is_empty() || !valid_measurement(integrated_lufs, peak) || !coverage.is_finite() {
            return false;
        }
        let coverage = coverage.clamp(0.0, 1.0);
        if let Some(existing) = self.entries.get(&id)
            && existing.coverage > coverage + 1e-3
        {
            return false;
        }
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            id,
            LoudnessEntry {
                integrated_lufs,
                peak: peak.clamp(0.0, 4.0),
                coverage,
                last_used: self.clock,
            },
        );
        self.evict_excess();
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Atomically persists the cache to disk with `0700` dir and `O_EXCL` `0600` temp file.
    /// Keeps the cache dirty on error so a later save retries cleanly.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            self.saved_revision = self.revision;
            return Ok(());
        };
        if !self.is_dirty() && path.exists() {
            return Ok(());
        }
        let payload = CacheFile {
            version: CACHE_SCHEMA_VERSION,
            entries: self.entries.clone(),
        };
        let json = serde_json::to_vec(&payload)
            .map_err(|e| std::io::Error::other(format!("loudness cache encode: {e}")))?;
        write_private_atomic(path, &json)?;
        self.saved_revision = self.revision;
        Ok(())
    }

    /// Builds an immutable snapshot `(path, bytes, revision)` for writing off the mutex without
    /// clearing dirty state until [`Self::mark_saved`] confirms the disk write succeeded.
    pub fn snapshot_for_save(&self) -> Option<(PathBuf, Vec<u8>, u64)> {
        let path = self.path.clone()?;
        if self.revision <= self.saved_revision {
            return None;
        }
        let payload = CacheFile {
            version: CACHE_SCHEMA_VERSION,
            entries: self.entries.clone(),
        };
        let json = serde_json::to_vec(&payload).ok()?;
        Some((path, json, self.revision))
    }

    /// Marks `revision` as durably saved on disk after [`write_private_atomic`] succeeds.
    pub fn mark_saved(&mut self, revision: u64) {
        self.saved_revision = self.saved_revision.max(revision);
    }

    fn evict_excess(&mut self) {
        if self.entries.len() <= self.capacity {
            return;
        }
        let excess = self.entries.len() - self.capacity;
        let mut order: Vec<(u64, String)> = self
            .entries
            .iter()
            .map(|(id, e)| (e.last_used, id.clone()))
            .collect();
        order.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, id) in order.into_iter().take(excess) {
            self.entries.remove(&id);
        }
    }
}

fn valid_measurement(lufs: f32, peak: f32) -> bool {
    lufs.is_finite()
        && (-70.0..=10.0).contains(&lufs)
        && peak.is_finite()
        && (0.0..=4.0).contains(&peak)
}

pub(crate) fn write_private_atomic(path: &Path, json: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_private_dir(dir)?;
    let (tmp, mut file) = create_private_temp(dir)?;
    let res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(json)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = std::fs::metadata(dir)?;
        if (meta.permissions().mode() & 0o777) != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn tighten_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_file()
        && (meta.permissions().mode() & 0o777) != 0o600
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn tighten_private_file(_path: &Path) {}

fn create_private_temp(dir: &Path) -> std::io::Result<(PathBuf, File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".loudness-cache.{pid}.{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique loudness cache temp file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lyra-loudness-cache-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn save_load_round_trip_and_unix_permissions() {
        let dir = temp_cache_dir("roundtrip");
        let path = dir.join("nested").join("loudness-cache.json");

        let mut cache = LoudnessCache::open(path.clone());
        assert!(cache.is_empty());
        assert!(cache.record("track-1", -14.2, 0.98));
        assert!(cache.record("track-2", -19.5, 0.65));
        assert!(!cache.record("", -14.0, 0.5));
        assert!(!cache.record("nan", f32::NAN, 0.5));
        assert!(!cache.record("quiet", -85.0, 0.01));
        assert_eq!(cache.len(), 2);

        cache.save().expect("save loudness cache");
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let parent_mode = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(parent_mode, 0o700, "dir must be 0700");
            assert_eq!(file_mode, 0o600, "cache file must be 0600");
        }

        let mut reloaded = LoudnessCache::open(path.clone());
        assert_eq!(reloaded.len(), 2);
        let (l1, p1) = reloaded.get("track-1").expect("track-1 present");
        assert!((l1 - (-14.2)).abs() < 1e-4);
        assert!((p1 - 0.98).abs() < 1e-4);
        let (l2, p2) = reloaded.get("track-2").expect("track-2 present");
        assert!((l2 - (-19.5)).abs() < 1e-4);
        assert!((p2 - 0.65).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_eviction_keeps_recently_used_entries_within_capacity() {
        let dir = temp_cache_dir("lru");
        let path = dir.join("loudness-cache.json");

        let mut cache = LoudnessCache::open_with_capacity(path.clone(), 3);
        cache.record("a", -14.0, 0.9);
        cache.record("b", -15.0, 0.8);
        cache.record("c", -16.0, 0.7);
        // Touch "a" so "b" becomes the least-recently used entry.
        assert!(cache.get("a").is_some());
        cache.record("d", -17.0, 0.6);

        assert_eq!(cache.len(), 3);
        assert!(cache.contains("a"), "recently touched 'a' should remain");
        assert!(!cache.contains("b"), "oldest unused 'b' should be evicted");
        assert!(cache.contains("c"));
        assert!(cache.contains("d"));

        cache.save().unwrap();
        let reloaded = LoudnessCache::open_with_capacity(path.clone(), 3);
        assert_eq!(reloaded.len(), 3);
        assert!(!reloaded.contains("b"));
        assert!(reloaded.contains("a"));
        assert!(reloaded.contains("c"));
        assert!(reloaded.contains("d"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_unversioned_cache_is_ignored_and_rebuilt_as_schema_v2() {
        let dir = temp_cache_dir("v1-ignore");
        let path = dir.join("loudness-cache.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Legacy v0/v1 format with poisoned entry and no `version: 2`.
        let legacy = r#"{"entries":{"poison":{"integrated_lufs":-32.0,"peak":0.1,"last_used":1}}}"#;
        std::fs::write(&path, legacy).unwrap();

        let mut cache = LoudnessCache::open(path.clone());
        assert!(cache.is_empty(), "legacy cache entries must be ignored");

        assert!(cache.record_with_coverage("clean", -14.0, 0.95, 0.96));
        cache.save().unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.contains("\"version\":2"),
            "saved cache must include version: 2: {raw}"
        );

        let mut reloaded = LoudnessCache::open(path);
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded.get("clean"), Some((-14.0, 0.95)));
        assert!((reloaded.coverage("clean").unwrap() - 0.96).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn higher_coverage_entry_is_never_downgraded_by_lower_coverage_snippet() {
        let mut cache = LoudnessCache::in_memory();
        assert!(cache.record_with_coverage("t1", -14.0, 0.9, 0.98));
        // Lower-coverage snippet must be rejected.
        assert!(!cache.record_with_coverage("t1", -28.0, 0.2, 0.90));
        assert_eq!(cache.get("t1"), Some((-14.0, 0.9)));
        // Full 1.00 coverage can refine 0.98.
        assert!(cache.record_with_coverage("t1", -14.3, 0.92, 1.0));
        assert_eq!(cache.get("t1"), Some((-14.3, 0.92)));
    }

    #[test]
    fn failed_save_remains_dirty_and_retries_cleanly() {
        let dir = temp_cache_dir("retry");
        // Create a directory at the target file path so rename() fails with EISDIR/EEXIST.
        let path = dir.join("loudness-cache.json");
        std::fs::create_dir_all(&path).unwrap();

        let cache = Arc::new(Mutex::new(LoudnessCache::open(path.clone())));
        let saver = CacheSaver::default();
        assert!(cache.lock().unwrap().record("track-retry", -15.5, 0.85));
        assert!(cache.lock().unwrap().is_dirty());

        // First save fails, but MUST keep cache dirty for retry!
        assert!(saver.save_sync(&cache).is_err());
        assert!(cache.lock().unwrap().is_dirty());

        // Remove obstructing directory; retry succeeds and persists cleanly.
        std::fs::remove_dir(&path).unwrap();
        saver.save_sync(&cache).expect("retry save succeeds");
        assert!(!cache.lock().unwrap().is_dirty());

        let mut reloaded = LoudnessCache::open(path);
        assert_eq!(reloaded.get("track-retry"), Some((-15.5, 0.85)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_recovers_to_empty_cache() {
        let dir = temp_cache_dir("corrupt");
        let path = dir.join("loudness-cache.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{ not valid json").unwrap();

        let cache = LoudnessCache::open(path);
        assert!(cache.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
