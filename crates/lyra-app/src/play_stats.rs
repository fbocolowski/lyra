//! Local play-statistics and unplayed-song tracking.
//!
//! Persists play counts, timestamps, and library-addition tracking to
//! `~/.local/state/lyra/play-stats.json` using owner-only (`0700` dir / `0600` file)
//! atomic `O_EXCL` temp-file + rename writes. Tests, `--mock`, and headless runs use
//! either an explicit temporary path or in-memory mode so they never touch user state.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use lyra_core::play::{PlayEvent, PlaySink};
use lyra_core::{PlayerStatus, Track};
use serde::{Deserialize, Serialize};

use crate::recommend::{normalize_artist, normalize_title, now_unix_secs};

const STORE_VERSION: u32 = 1;
/// Default first-run lookback window (14 days) so recently added unplayed tracks show the
/// unplayed dot immediately without cluttering older legacy library songs.
pub const FIRST_RUN_BASELINE_WINDOW_SECS: u64 = 14 * 86_400;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());
static STORE_WRITE_GEN: AtomicU64 = AtomicU64::new(0);

/// Normalized `(title, artist)` tuple used to match catalog vs library copies of the same track.
pub(crate) fn normalized_track_key(title: &str, artist: &str) -> Option<(String, String)> {
    let t = normalize_title(title);
    let a = normalize_artist(artist);
    (!t.is_empty() && !a.is_empty()).then_some((t, a))
}

fn title_artist_index_key(track: &Track) -> Option<String> {
    let (t, a) = normalized_track_key(&track.title, &track.artist)?;
    Some(format!("{t}::{a}"))
}

// ── ISO-8601 UTC parser ──────────────────────────────────────────────────────

/// Parses an ISO-8601 / RFC-3339 timestamp (e.g. `"2026-04-15T18:30:45Z"`,
/// `"2026-04-15T18:30:45.123+02:00"`, or `"2026-04-15"`) into Unix seconds.
pub fn parse_iso8601_unix(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let days = days_from_civil(year, month, day)?;

    let rest = &s[10..];
    if rest.is_empty() {
        return u64::try_from(days.checked_mul(86_400)?).ok();
    }

    let first = *rest.as_bytes().first()?;
    if !matches!(first, b'T' | b't' | b' ') {
        return None;
    }
    let time_and_tz = &rest[1..];
    if time_and_tz.len() < 8 {
        return None;
    }
    let tb = time_and_tz.as_bytes();
    if tb[2] != b':' || tb[5] != b':' {
        return None;
    }
    let hour: u32 = time_and_tz.get(0..2)?.parse().ok()?;
    let min: u32 = time_and_tz.get(3..5)?.parse().ok()?;
    let sec: u32 = time_and_tz.get(6..8)?.parse().ok()?;
    if hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let sec = sec.min(59);

    let mut tz = &time_and_tz[8..];
    if let Some(after_dot) = tz.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        tz = &after_dot[digits..];
    }

    let offset_secs: i64 = if tz.is_empty() || tz.eq_ignore_ascii_case("Z") {
        0
    } else {
        let sign = match tz.as_bytes().first()? {
            b'+' => 1_i64,
            b'-' => -1_i64,
            _ => return None,
        };
        let mag = &tz[1..];
        let (oh, om) = if let Some((h, m)) = mag.split_once(':') {
            if h.len() != 2 || m.len() != 2 {
                return None;
            }
            (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?)
        } else if mag.len() == 4 {
            (
                mag.get(0..2)?.parse::<u32>().ok()?,
                mag.get(2..4)?.parse::<u32>().ok()?,
            )
        } else if mag.len() == 2 {
            (mag.parse::<u32>().ok()?, 0)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (i64::from(oh) * 3_600 + i64::from(om) * 60)
    };

    let day_secs = days.checked_mul(86_400)?;
    let tod_secs = i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec);
    let utc = day_secs.checked_add(tod_secs)?.checked_sub(offset_secs)?;
    u64::try_from(utc).ok()
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

// ── Persisted store ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlayStatEntry {
    pub play_count: u32,
    pub first_played_unix: u64,
    pub last_played_unix: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlayStatsStore {
    pub version: u32,
    /// First-launch cutoff timestamp: library tracks added before this are pre-existing and
    /// do not trigger unplayed dots.
    pub baseline_unix: u64,
    /// Play counts keyed by track ID (catalog ID or `i.*` library ID).
    pub entries: HashMap<String, PlayStatEntry>,
    /// Fallback index keyed by normalized `"title::artist"` so catalog vs `i.*` library
    /// copies of the same track share play state.
    pub title_artist_entries: HashMap<String, PlayStatEntry>,
    /// Track IDs explicitly added to the user's library during Lyra sessions.
    pub added_ids: HashMap<String, u64>,
    /// Fallback index of explicitly-added tracks keyed by normalized `"title::artist"`.
    pub added_keys: HashMap<String, u64>,
}

impl Default for PlayStatsStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            baseline_unix: 0,
            entries: HashMap::new(),
            title_artist_entries: HashMap::new(),
            added_ids: HashMap::new(),
            added_keys: HashMap::new(),
        }
    }
}

/// Default on-disk store path: `~/.local/state/lyra/play-stats.json`.
pub fn default_store_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .map(|d| d.join("lyra").join("play-stats.json"))
}

fn create_private_temp(dir: &Path, prefix: &str) -> io::Result<(PathBuf, std::fs::File)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{prefix}.{pid}.{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file for play-stats.json",
    ))
}

#[cfg(unix)]
fn tighten_existing_private(dir: &Path, file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(file)
        && meta.is_file()
        && (meta.permissions().mode() & 0o777) != 0o600
    {
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
    }
    if let Ok(meta) = std::fs::metadata(dir)
        && meta.is_dir()
        && (meta.permissions().mode() & 0o077) != 0
    {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
}

#[cfg(not(unix))]
fn tighten_existing_private(_dir: &Path, _file: &Path) {}

/// Atomically writes `store` to `path` with `0700` parent directory and `0600` `O_EXCL` temp file.
pub fn write_store_atomic(path: &Path, store: &PlayStatsStore) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
    crate::account::ensure_private_dir(parent)?;
    let bytes = serde_json::to_vec(store)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let (tmp, mut file) = create_private_temp(parent, ".play-stats.json")?;
    let res = (|| -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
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

/// Writes a background snapshot unless a newer snapshot generation already superseded it.
pub fn write_background_snapshot(path: &Path, store: &PlayStatsStore, epoch: u64) {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if epoch < STORE_WRITE_GEN.load(Ordering::Acquire) {
        return;
    }
    if let Err(err) = write_store_atomic(path, store) {
        log::warn!("play_stats: couldn't save play stats: {err}");
    }
}

/// Waits for any in-flight background store write to complete before exit.
pub fn flush_background_writes() {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
}

// ── Engine ───────────────────────────────────────────────────────────────────

/// Persisted play-count and unplayed-song engine implementing [`PlaySink`].
#[derive(Clone, Debug)]
pub struct PlayStats {
    path: Option<PathBuf>,
    store: PlayStatsStore,
    dirty: bool,
    revision: u64,
}

impl Default for PlayStats {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PlayStats {
    /// Creates an in-memory engine (used for `--mock`, headless renders, and unit tests),
    /// initializing the first-run baseline to 14 days prior to now.
    pub fn in_memory() -> Self {
        Self::in_memory_at(now_unix_secs().saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS))
    }

    /// Creates an in-memory engine with an explicit baseline timestamp.
    pub fn in_memory_at(baseline_unix: u64) -> Self {
        Self {
            path: None,
            store: PlayStatsStore {
                version: STORE_VERSION,
                baseline_unix,
                ..PlayStatsStore::default()
            },
            dirty: false,
            revision: 0,
        }
    }

    /// Loads from the default XDG state path (`~/.local/state/lyra/play-stats.json`).
    pub fn load_default() -> Self {
        match default_store_path() {
            Some(path) => Self::load_from(path),
            None => Self::in_memory(),
        }
    }

    /// Loads from a custom file path (and saves back to that path).
    pub fn load_from(path: PathBuf) -> Self {
        Self::load_from_at(path, now_unix_secs())
    }

    /// Loads from `path`, initializing `baseline_unix` to 14 days before `now_unix` on first launch.
    pub fn load_from_at(path: PathBuf, now_unix: u64) -> Self {
        if let Some(dir) = path.parent() {
            tighten_existing_private(dir, &path);
        }
        let mut dirty = false;
        let mut corrupt = false;
        let mut store = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<PlayStatsStore>(&bytes) {
                Ok(loaded) => loaded,
                Err(err) => {
                    let bak = crate::duplicates::backup_corrupt_file(&path, true);
                    log::warn!(
                        "play_stats: could not parse {}: {err} (backup: {:?})",
                        path.display(),
                        bak
                    );
                    corrupt = true;
                    PlayStatsStore::default()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                dirty = true;
                PlayStatsStore::default()
            }
            Err(err) => {
                log::warn!("play_stats: could not read {}: {err}", path.display());
                PlayStatsStore::default()
            }
        };
        store.version = STORE_VERSION;
        if store.baseline_unix == 0 {
            store.baseline_unix = now_unix.saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS);
            if !corrupt {
                dirty = true;
            }
        }
        Self {
            path: Some(path),
            store,
            dirty,
            revision: 0,
        }
    }

    /// Persists the store synchronously to its configured path (no-op for in-memory mode).
    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            self.dirty = false;
            return Ok(());
        };
        let _epoch = STORE_WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        write_store_atomic(path, &self.store)?;
        self.dirty = false;
        Ok(())
    }

    /// Takes a snapshot for off-UI-thread persistence if there are unsaved changes.
    pub fn take_background_save(&mut self) -> Option<(PathBuf, PlayStatsStore, u64)> {
        if !self.dirty {
            return None;
        }
        let path = self.path.clone()?;
        self.dirty = false;
        let epoch = STORE_WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        Some((path, self.store.clone(), epoch))
    }

    /// Synchronously flushes any dirty state and waits for pending background writes.
    pub fn flush(&mut self) {
        if self.dirty
            && let Err(err) = self.save()
        {
            log::warn!("play_stats: couldn't flush play stats: {err}");
        }
        flush_background_writes();
    }

    /// First-launch cutoff timestamp in Unix seconds.
    #[allow(dead_code)]
    pub fn baseline_unix(&self) -> u64 {
        self.store.baseline_unix
    }

    /// Monotonically increasing counter bumped whenever play stats mutate.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Records one completed/qualified play of `track` at `unix` seconds since epoch.
    pub fn record_play(&mut self, track: &Track, unix: u64) {
        let id = track.id.trim();
        let cloud_id = track
            .cloud_id
            .as_deref()
            .map(str::trim)
            .filter(|cid| !cid.is_empty() && *cid != id);
        let key = title_artist_index_key(track);
        if id.is_empty() && cloud_id.is_none() && key.is_none() {
            return;
        }
        if !id.is_empty() {
            bump_entry(self.store.entries.entry(id.to_string()).or_default(), unix);
        }
        if let Some(cid) = cloud_id {
            bump_entry(self.store.entries.entry(cid.to_string()).or_default(), unix);
        }
        if let Some(k) = key {
            bump_entry(self.store.title_artist_entries.entry(k).or_default(), unix);
        }
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
    }

    /// Seeds play stats from Apple's `recently_played` so tracks played on other devices
    /// immediately report `play_count >= 1` without inflating counts across refreshes.
    pub fn seed_recently_played(&mut self, tracks: &[Track], now_unix: u64) -> bool {
        let mut changed = false;
        for track in tracks {
            let id = track.id.trim();
            if !id.is_empty() {
                changed |= seed_entry(&mut self.store.entries, id, now_unix);
            }
            if let Some(cid) = track
                .cloud_id
                .as_deref()
                .map(str::trim)
                .filter(|cid| !cid.is_empty() && *cid != id)
            {
                changed |= seed_entry(&mut self.store.entries, cid, now_unix);
            }
            if let Some(k) = title_artist_index_key(track) {
                changed |= seed_entry(&mut self.store.title_artist_entries, &k, now_unix);
            }
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
            self.dirty = true;
        }
        changed
    }

    /// Notes that the user explicitly added `track` to their library during a Lyra session,
    /// so it shows as unplayed until played even if the cached `Track` lacks a fresh `date_added`.
    pub fn note_added_to_library(&mut self, track: &Track, now_unix: u64) -> bool {
        let ts = now_unix.max(self.store.baseline_unix);
        let id = track.id.trim();
        let cloud_id = track
            .cloud_id
            .as_deref()
            .map(str::trim)
            .filter(|cid| !cid.is_empty() && *cid != id);
        let key = title_artist_index_key(track);
        let mut changed = false;
        if !id.is_empty() && !self.store.added_ids.contains_key(id) {
            self.store.added_ids.insert(id.to_string(), ts);
            changed = true;
        }
        if let Some(cid) = cloud_id
            && !self.store.added_ids.contains_key(cid)
        {
            self.store.added_ids.insert(cid.to_string(), ts);
            changed = true;
        }
        if let Some(k) = key
            && !self.store.added_keys.contains_key(&k)
        {
            self.store.added_keys.insert(k, ts);
            changed = true;
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
            self.dirty = true;
        }
        changed
    }

    fn was_added_to_library(&self, track: &Track) -> bool {
        let id = track.id.trim();
        if !id.is_empty() && self.store.added_ids.contains_key(id) {
            return true;
        }
        if let Some(cid) = track.cloud_id.as_deref().map(str::trim)
            && !cid.is_empty()
            && self.store.added_ids.contains_key(cid)
        {
            return true;
        }
        if let Some(k) = title_artist_index_key(track)
            && self.store.added_keys.contains_key(&k)
        {
            return true;
        }
        false
    }

    /// Total recorded play count for `track` across track ID, cloud ID, and normalized `(title, artist)`.
    pub fn play_count(&self, track: &Track) -> u32 {
        let mut count = 0u32;
        let id = track.id.trim();
        if !id.is_empty()
            && let Some(entry) = self.store.entries.get(id)
        {
            count = count.max(entry.play_count);
        }
        if let Some(cid) = track.cloud_id.as_deref().map(str::trim)
            && !cid.is_empty()
            && let Some(entry) = self.store.entries.get(cid)
        {
            count = count.max(entry.play_count);
        }
        if let Some(k) = title_artist_index_key(track)
            && let Some(entry) = self.store.title_artist_entries.get(&k)
        {
            count = count.max(entry.play_count);
        }
        count
    }

    /// Most recent recorded play timestamp (Unix seconds) for `track`, if ever played.
    #[allow(dead_code)]
    pub fn last_played(&self, track: &Track) -> Option<u64> {
        let mut latest = 0u64;
        let id = track.id.trim();
        if !id.is_empty()
            && let Some(entry) = self.store.entries.get(id)
        {
            latest = latest.max(entry.last_played_unix);
        }
        if let Some(cid) = track.cloud_id.as_deref().map(str::trim)
            && !cid.is_empty()
            && let Some(entry) = self.store.entries.get(cid)
        {
            latest = latest.max(entry.last_played_unix);
        }
        if let Some(k) = title_artist_index_key(track)
            && let Some(entry) = self.store.title_artist_entries.get(&k)
        {
            latest = latest.max(entry.last_played_unix);
        }
        (latest > 0).then_some(latest)
    }

    /// Snapshot of track ID → play count for Smart Playlists and library views.
    #[allow(dead_code)]
    pub fn play_counts_snapshot(&self) -> HashMap<String, u32> {
        self.store
            .entries
            .iter()
            .filter(|(_, entry)| entry.play_count > 0)
            .map(|(id, entry)| (id.clone(), entry.play_count))
            .collect()
    }

    /// True ONLY when:
    /// 1. `track` is in the user's library (via `in_library`, `date_added`, `i.*` library ID, or
    ///    explicit Lyra library addition), AND
    /// 2. `track` has never been played (`play_count == 0` across ID and normalized `(title, artist)`), AND
    /// 3. `track.date_added` is `>= baseline_unix` OR it was explicitly added via [`Self::note_added_to_library`].
    pub fn is_unplayed(&self, track: &Track) -> bool {
        let id = track.id.trim();
        let key_present = title_artist_index_key(track).is_some();
        if id.is_empty() && !key_present {
            return false;
        }
        if self.play_count(track) > 0 {
            return false;
        }
        let explicitly_added = self.was_added_to_library(track);
        let in_library = explicitly_added
            || track.in_library
            || track.date_added.is_some()
            || lyra_core::is_library_song_id(id)
            || track
                .cloud_id
                .as_deref()
                .is_some_and(lyra_core::is_library_song_id);
        if !in_library {
            return false;
        }
        if explicitly_added {
            return true;
        }
        track
            .date_added
            .as_deref()
            .and_then(parse_iso8601_unix)
            .is_some_and(|added_unix| added_unix >= self.store.baseline_unix)
    }
}

fn bump_entry(entry: &mut PlayStatEntry, unix_secs: u64) {
    entry.play_count = entry.play_count.saturating_add(1);
    if entry.first_played_unix == 0 || (unix_secs > 0 && unix_secs < entry.first_played_unix) {
        entry.first_played_unix = unix_secs;
    }
    entry.last_played_unix = entry.last_played_unix.max(unix_secs);
}

fn seed_entry(map: &mut HashMap<String, PlayStatEntry>, key: &str, now_unix: u64) -> bool {
    if let Some(existing) = map.get(key)
        && existing.play_count > 0
    {
        return false;
    }
    map.insert(
        key.to_string(),
        PlayStatEntry {
            play_count: 1,
            first_played_unix: now_unix,
            last_played_unix: now_unix,
        },
    );
    true
}

impl PlaySink for PlayStats {
    fn on_play_events(
        &mut self,
        track: &Track,
        _status: &PlayerStatus,
        at_ms: u64,
        events: &[PlayEvent],
    ) {
        let unix_secs = if at_ms > 0 {
            at_ms / 1_000
        } else {
            now_unix_secs()
        };
        for event in events {
            if matches!(event, PlayEvent::HistoryDue) {
                self.record_play(track, unix_secs);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use lyra_core::PlayerState;
    use lyra_core::play::PlayTracker;

    use super::*;

    fn sample_track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            duration_ms: 180_000,
            ..Track::default()
        }
    }

    #[test]
    fn iso8601_parser_handles_utc_offsets_fractions_dates_and_invalid_inputs() {
        assert_eq!(parse_iso8601_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601_unix("2026-01-01T00:00:00Z"),
            Some(1_767_225_600)
        );
        assert_eq!(
            parse_iso8601_unix("2026-01-01T02:00:00+02:00"),
            Some(1_767_225_600)
        );
        assert_eq!(
            parse_iso8601_unix("2025-12-31T19:00:00-05:00"),
            Some(1_767_225_600)
        );
        assert_eq!(
            parse_iso8601_unix("2026-01-01T00:00:00.987Z"),
            Some(1_767_225_600)
        );
        assert_eq!(parse_iso8601_unix("2026-01-01"), Some(1_767_225_600));
        assert_eq!(
            parse_iso8601_unix("2024-02-29T12:00:00Z"),
            Some(1_709_208_000)
        );
        assert_eq!(parse_iso8601_unix("2025-02-29T12:00:00Z"), None);
        assert_eq!(parse_iso8601_unix("not-a-date"), None);
        assert_eq!(parse_iso8601_unix("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn persistence_round_trips_with_strict_unix_permissions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("lyra");
        let path = dir.join("play-stats.json");

        let first_launch: u64 = 1_767_225_600; // 2026-01-01T00:00:00Z
        let expected_baseline = first_launch.saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS);
        let mut stats = PlayStats::load_from_at(path.clone(), first_launch);
        assert_eq!(stats.baseline_unix(), expected_baseline);

        let played = sample_track("697195462", "One More Time", "Daft Punk");
        let added = sample_track("697195738", "Digital Love", "Daft Punk");
        stats.record_play(&played, first_launch + 100);
        stats.record_play(&played, first_launch + 500);
        stats.note_added_to_library(&added, first_launch + 200);
        stats.save().unwrap();

        // Atomic write left no temporary files behind.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["play-stats.json".to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "state directory must be 0700");
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "play-stats.json must be 0600");
        }

        // Reloading later preserves original baseline, play counts, timestamps, and added marks.
        let reloaded = PlayStats::load_from_at(path, first_launch + 999_999);
        assert_eq!(reloaded.baseline_unix(), expected_baseline);
        assert_eq!(reloaded.play_count(&played), 2);
        assert_eq!(reloaded.last_played(&played), Some(first_launch + 500));
        assert!(!reloaded.is_unplayed(&played));
        assert!(reloaded.is_unplayed(&added));
        assert_eq!(reloaded.play_counts_snapshot().get("697195462"), Some(&2));
    }

    #[test]
    fn corrupt_play_stats_json_backs_up_to_bak_and_does_not_immediately_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("play-stats.json");
        let corrupt = b"{corrupt play stats";
        std::fs::write(&path, corrupt).unwrap();

        let mut stats = PlayStats::load_from_at(path.clone(), 1_767_225_600);
        let bak = root.path().join("play-stats.json.bak");
        assert!(bak.exists(), "corrupt play-stats.json must back up to .bak");
        assert_eq!(std::fs::read(&bak).unwrap(), corrupt);
        assert!(
            stats.take_background_save().is_none(),
            "corrupt load must not immediately schedule an empty overwrite"
        );
    }

    #[test]
    fn baseline_cutoff_and_play_sink_and_recently_played_seeding() {
        let baseline = parse_iso8601_unix("2026-06-01T00:00:00Z").unwrap();
        let mut stats = PlayStats::in_memory_at(baseline);

        // Catalog track (not in library): never unplayed.
        let catalog_only = sample_track("cat-1", "Signal", "Neon Tides");
        assert!(!stats.is_unplayed(&catalog_only));

        // Pre-existing library song added BEFORE baseline: NOT unplayed.
        let old_library = Track {
            in_library: true,
            date_added: Some("2025-12-15T10:00:00Z".into()),
            ..sample_track("lib-old", "Halo", "Neon Tides")
        };
        assert!(!stats.is_unplayed(&old_library));

        // Library song added AFTER baseline: unplayed until played via PlaySink!
        let new_library = Track {
            in_library: true,
            date_added: Some("2026-06-02T12:00:00Z".into()),
            ..sample_track("lib-new", "Drift", "Neon Tides")
        };
        assert!(stats.is_unplayed(&new_library));

        // Brief 1-second preview does NOT clear unplayed dot.
        let mut tracker = PlayTracker::default();
        let t0 = Instant::now();
        let unix_ms = (baseline + 86_400) * 1_000;
        let tick = |tracker: &mut PlayTracker, stats: &mut PlayStats, sec: u64| {
            let st = PlayerStatus {
                state: PlayerState::Playing,
                position: Duration::from_secs(sec),
                duration: Duration::from_millis(new_library.duration_ms),
                ..PlayerStatus::default()
            };
            let events = tracker.observe(
                &new_library,
                &st,
                t0 + Duration::from_secs(sec),
                unix_ms + sec * 1_000,
            );
            if !events.is_empty() {
                stats.on_play_events(&new_library, &st, unix_ms + sec * 1_000, &events);
            }
        };
        tick(&mut tracker, &mut stats, 0);
        tick(&mut tracker, &mut stats, 5);
        assert!(stats.is_unplayed(&new_library));
        assert_eq!(stats.play_count(&new_library), 0);

        // Reaching 30 seconds triggers HistoryDue and marks the song played.
        tick(&mut tracker, &mut stats, 30);
        assert!(!stats.is_unplayed(&new_library));
        assert_eq!(stats.play_count(&new_library), 1);
        assert_eq!(stats.last_played(&new_library), Some(baseline + 86_430));

        // Explicitly added track is unplayed until seeded via recently_played.
        let added = sample_track("added-1", "Golden Hour", "Aurelie Vance");
        assert!(stats.note_added_to_library(&added, baseline + 200));
        assert!(stats.is_unplayed(&added));

        assert!(stats.seed_recently_played(std::slice::from_ref(&added), baseline + 300));
        assert!(!stats.is_unplayed(&added));
        assert_eq!(stats.play_count(&added), 1);
        // Repeated seeding is idempotent and does not inflate play_count.
        assert!(!stats.seed_recently_played(std::slice::from_ref(&added), baseline + 400));
        assert_eq!(stats.play_count(&added), 1);
    }

    #[test]
    fn normalized_title_artist_shares_play_state_between_catalog_and_library_ids() {
        let baseline = parse_iso8601_unix("2026-06-01T00:00:00Z").unwrap();
        let mut stats = PlayStats::in_memory_at(baseline);

        let catalog_copy = sample_track(
            "697195462",
            "One More Time (2021 Remaster)",
            "Daft Punk feat. Romanthony",
        );
        let library_copy = Track {
            id: "i.libCopy99".into(),
            title: "One More Time".into(),
            artist: "Daft Punk".into(),
            in_library: true,
            date_added: Some("2026-06-05T08:00:00Z".into()),
            duration_ms: 320_000,
            ..Track::default()
        };

        assert!(stats.is_unplayed(&library_copy));
        stats.record_play(&catalog_copy, baseline + 500);
        assert!(!stats.is_unplayed(&library_copy));
        assert_eq!(stats.play_count(&library_copy), 1);
        assert_eq!(stats.last_played(&library_copy), Some(baseline + 500));

        // Playing the library copy increments the shared normalized count too.
        stats.record_play(&library_copy, baseline + 900);
        assert_eq!(stats.play_count(&catalog_copy), 2);
        assert_eq!(stats.play_count(&library_copy), 2);
    }

    #[test]
    fn first_run_baseline_covers_recent_fourteen_days_and_excludes_legacy_tracks() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("lyra").join("play-stats.json");
        let now = parse_iso8601_unix("2026-06-15T12:00:00Z").unwrap();
        let mut stats = PlayStats::load_from_at(path, now);
        assert_eq!(
            stats.baseline_unix(),
            now.saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS)
        );

        let added_7d_ago = Track {
            in_library: true,
            date_added: Some("2026-06-08T12:00:00Z".into()),
            ..sample_track("recent-7d", "Recent Track", "Artist")
        };
        let added_14d_ago = Track {
            in_library: true,
            date_added: Some("2026-06-01T12:00:00Z".into()),
            ..sample_track("recent-14d", "Boundary Track", "Artist")
        };
        let added_15d_ago = Track {
            in_library: true,
            date_added: Some("2026-05-31T11:59:59Z".into()),
            ..sample_track("legacy-15d", "Legacy Track", "Artist")
        };

        assert!(stats.is_unplayed(&added_7d_ago));
        assert!(stats.is_unplayed(&added_14d_ago));
        assert!(!stats.is_unplayed(&added_15d_ago));

        // Recently-played seeding and direct playback clear the unplayed dot cleanly.
        assert!(stats.seed_recently_played(std::slice::from_ref(&added_7d_ago), now));
        assert!(!stats.is_unplayed(&added_7d_ago));
        assert_eq!(stats.play_count(&added_7d_ago), 1);

        stats.record_play(&added_14d_ago, now + 30);
        assert!(!stats.is_unplayed(&added_14d_ago));
        assert_eq!(stats.play_count(&added_14d_ago), 1);

        // Default in_memory() also applies the 14-day first-run window.
        let before = now_unix_secs().saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS);
        let mem = PlayStats::in_memory();
        let after = now_unix_secs().saturating_sub(FIRST_RUN_BASELINE_WINDOW_SECS);
        assert!(mem.baseline_unix() >= before && mem.baseline_unix() <= after);
    }
}
