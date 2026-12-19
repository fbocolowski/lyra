//! Persistent LRU cache of measured EBU R128 loudness (`(integrated_lufs, peak)`) per track ID.
//!
//! Stored at `~/.local/state/lyra/loudness-cache.json` with owner-only `0700` directory and
//! atomic `O_EXCL` `0600` file writes, bounded to [`DEFAULT_CAPACITY`] entries.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Maximum number of track loudness measurements retained on disk.
pub const DEFAULT_CAPACITY: usize = 5_000;

/// One cached track measurement.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct LoudnessEntry {
    /// EBU R128 integrated loudness in LUFS.
    pub integrated_lufs: f32,
    /// Maximum linear sample peak amplitude (`1.0` = 0 dBFS).
    pub peak: f32,
    /// Monotonic access tick used for LRU eviction.
    #[serde(default)]
    pub last_used: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheFile {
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

/// Bounded LRU store mapping track IDs to measured `(integrated_lufs, peak)`.
pub struct LoudnessCache {
    path: Option<PathBuf>,
    capacity: usize,
    clock: u64,
    entries: HashMap<String, LoudnessEntry>,
    dirty: bool,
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
            dirty: false,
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
                Ok(file) => file.entries,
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
            dirty: false,
        };
        for (id, entry) in loaded {
            if !id.is_empty() && valid_measurement(entry.integrated_lufs, entry.peak) {
                cache.clock = cache.clock.max(entry.last_used);
                cache.entries.insert(
                    id,
                    LoudnessEntry {
                        integrated_lufs: entry.integrated_lufs,
                        peak: entry.peak.clamp(0.0, 4.0),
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

    /// Records or updates `(integrated_lufs, peak)` for `track_id`, evicting the least-recently
    /// used entry if over capacity. Returns `true` if the measurement was accepted.
    pub fn record(&mut self, track_id: impl Into<String>, integrated_lufs: f32, peak: f32) -> bool {
        let id = track_id.into();
        if id.is_empty() || !valid_measurement(integrated_lufs, peak) {
            return false;
        }
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            id,
            LoudnessEntry {
                integrated_lufs,
                peak: peak.clamp(0.0, 4.0),
                last_used: self.clock,
            },
        );
        self.evict_excess();
        self.dirty = true;
        true
    }

    /// Atomically persists the cache to disk with `0700` dir and `O_EXCL` `0600` temp file.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            self.dirty = false;
            return Ok(());
        };
        if !self.dirty && path.exists() {
            return Ok(());
        }
        let payload = CacheFile {
            entries: self.entries.clone(),
        };
        let json = serde_json::to_vec(&payload)
            .map_err(|e| std::io::Error::other(format!("loudness cache encode: {e}")))?;
        write_private_atomic(path, &json)?;
        self.dirty = false;
        Ok(())
    }

    /// Takes a snapshot payload `(path, bytes)` for writing off the calling thread while holding
    /// the mutex only for serialization. Returns `None` if clean or in-memory only.
    pub fn prepare_save(&mut self) -> Option<(PathBuf, Vec<u8>)> {
        let path = self.path.clone()?;
        if !self.dirty {
            return None;
        }
        let payload = CacheFile {
            entries: self.entries.clone(),
        };
        let json = serde_json::to_vec(&payload).ok()?;
        self.dirty = false;
        Some((path, json))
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
