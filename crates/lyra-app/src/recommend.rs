//! Local recommendation, recently-heard deduplication, diversity re-ranking,
//! skip-triggered re-seeding, and instant local search suggestions.
//!
//! Persists play history and lightweight artist/genre affinity to
//! `~/.local/state/lyra/recent-plays.json` using owner-only (`0700` dir / `0600` file)
//! atomic `O_EXCL` temp-file + rename writes. Tests and headless runs use either an
//! explicit temporary path or in-memory mode so they never touch user state.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lyra_core::{Album, Artist, Item, Playlist, SearchSuggestions, Track};
use serde::{Deserialize, Serialize};

/// Maximum entries retained in the recently-heard ring buffer.
pub const MAX_RECENT_PLAYS: usize = 500;
/// Entries older than 7 days are pruned from the AutoPlay dedupe history.
pub const RECENT_PLAY_TTL_SECS: u64 = 7 * 24 * 3600;
/// Default cooldown window (24 hours) during which recently-heard tracks are suppressed.
pub const DEFAULT_RECENT_COOLDOWN_SECS: u64 = 24 * 3600;
/// Cooldown duration (45 minutes) applied to an artist after a rapid skip.
pub const ARTIST_SKIP_COOLDOWN_SECS: u64 = 45 * 60;
/// Skips under 30 seconds (or under 25% of duration) count as rapid negative feedback.
pub const FAST_SKIP_MAX_MS: u64 = 30_000;
/// Consecutive rapid skips of AutoPlay picks before resetting and re-seeding the station.
pub const RESEED_SKIP_THRESHOLD: u8 = 2;
/// Maximum recent search queries remembered.
pub const RECENT_SEARCH_LIMIT: usize = 12;

const STORE_VERSION: u32 = 1;
const MAX_ARTIST_AFFINITY: usize = 300;
const MAX_GENRE_AFFINITY: usize = 100;
const MAX_POSITIVE_SEEDS: usize = 12;
const ARTIST_DIVERSITY_GAP: usize = 3;
const ALBUM_DIVERSITY_GAP: usize = 2;
const MAX_SUGGESTION_TERMS: usize = 6;
const MAX_SUGGESTION_TOP: usize = 5;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());
static STORE_WRITE_GEN: AtomicU64 = AtomicU64::new(0);

// ── Text normalization ───────────────────────────────────────────────────────

const EDITION_KEYWORDS: &[&str] = &[
    "deluxe",
    "remaster",
    "remastered",
    "remasters",
    "single",
    "bonus",
    "explicit",
    "clean",
    "edition",
    "anniversary",
    "expanded",
    "radio edit",
    "album version",
    "mono",
    "stereo",
    "feat.",
    "feat",
    "ft.",
    "ft",
    "featuring",
    "digital",
    "standard",
    "original",
    "mastered",
];

const DASH_EDITION_KEYWORDS: &[&str] = &[
    "single",
    "ep",
    "deluxe",
    "remaster",
    "remastered",
    "remasters",
    "bonus",
    "radio edit",
    "album version",
    "explicit",
    "clean",
    "edition",
    "anniversary",
    "expanded",
    "mono",
    "stereo",
];

fn contains_any_keyword(haystack: &str, keywords: &[&str]) -> bool {
    keywords
        .iter()
        .any(|kw| crate::duplicates::contains_word_or_phrase(haystack, kw))
}

fn collapse_alnum(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if matches!(ch, '\'' | '\u{2019}' | '\u{2018}' | '`') {
            continue;
        }
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn strip_edition_groups(lower: &str) -> String {
    let mut out = String::with_capacity(lower.len());
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let open = bytes[i];
        let close = match open {
            b'(' => Some(b')'),
            b'[' => Some(b']'),
            _ => None,
        };
        if let Some(close_byte) = close
            && let Some(rel_end) = lower[i + 1..].find(close_byte as char)
        {
            let inner = &lower[i + 1..i + 1 + rel_end];
            if contains_any_keyword(inner, EDITION_KEYWORDS)
                && !crate::duplicates::contains_recording_variant(inner)
            {
                i += rel_end + 2;
                continue;
            }
        }
        let ch = lower[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_edition_dash_suffix(s: &str) -> &str {
    for sep in [" - ", " — ", " – "] {
        if let Some((head, tail)) = s.rsplit_once(sep)
            && !head.trim().is_empty()
            && crate::duplicates::has_balanced_groups(head.trim())
            && contains_any_keyword(tail, DASH_EDITION_KEYWORDS)
            && !crate::duplicates::contains_recording_variant(tail)
        {
            return head;
        }
    }
    s
}

/// Normalizes a track or album title by stripping common deluxe/remaster/single edition
/// markers and normalizing case, punctuation, and whitespace.
pub fn normalize_title(title: &str) -> String {
    let lower = title.trim().to_lowercase();
    let stripped = strip_edition_groups(&lower);
    let trimmed = strip_edition_dash_suffix(stripped.trim());
    collapse_alnum(trimmed)
}

/// Normalizes an artist name into a canonical primary-artist key, stripping featured-guest
/// suffixes and normalizing `&` to `and`.
pub fn normalize_artist(artist: &str) -> String {
    let lower = artist.trim().to_lowercase();
    let mut primary = lower.as_str();
    for marker in [
        " feat. ",
        " feat ",
        " ft. ",
        " ft ",
        " featuring ",
        " (feat.",
        " (ft.",
        " [feat.",
        " [ft.",
    ] {
        if let Some((head, _)) = primary.split_once(marker)
            && !head.trim().is_empty()
        {
            primary = head;
        }
    }
    let expanded = primary.replace('&', " and ");
    collapse_alnum(&expanded)
}

/// Normalized `(title, artist)` deduplication key (catches deluxe, remaster, and single copies).
pub fn title_artist_key(title: &str, artist: &str) -> String {
    let t = normalize_title(title);
    if t.is_empty() {
        return String::new();
    }
    let a = normalize_artist(artist);
    format!("{t}::{a}")
}

/// Normalized `(album, artist)` key for album-diversity spacing. Empty when album is blank.
pub fn album_key(album: &str, artist: &str) -> String {
    let al = normalize_title(album);
    if al.is_empty() {
        return String::new();
    }
    let a = normalize_artist(artist);
    format!("{al}::{a}")
}

/// Normalizes a genre string into a canonical lowercase key.
pub fn normalize_genre(genre: &str) -> String {
    collapse_alnum(genre)
}

/// Normalizes a search query string (lowercase, collapsed whitespace).
pub fn normalize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut prev_space = true;
    for ch in query.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Updates a bounded recent-search list (newest first, case-insensitive deduplication).
pub fn remember_recent_search(recent: &mut Vec<String>, query: &str, limit: usize) -> bool {
    let query = query.trim();
    if query.is_empty() || limit == 0 || recent.first().is_some_and(|first| first == query) {
        return false;
    }
    recent.retain(|saved| !saved.eq_ignore_ascii_case(query));
    recent.insert(0, query.to_string());
    recent.truncate(limit);
    true
}

/// Current unix timestamp in seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ── Persisted store ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RecentPlay {
    pub track_id: String,
    pub title_artist_key: String,
    pub artist_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre_key: Option<String>,
    pub played_unix_secs: u64,
    pub skipped: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ArtistAffinity {
    pub score: f32,
    pub last_updated_unix_secs: u64,
    #[serde(default)]
    pub cooldown_until_unix_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecentPlaysStore {
    pub version: u32,
    pub plays: VecDeque<RecentPlay>,
    pub artist_affinity: HashMap<String, ArtistAffinity>,
    pub genre_affinity: HashMap<String, f32>,
}

impl Default for RecentPlaysStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            plays: VecDeque::new(),
            artist_affinity: HashMap::new(),
            genre_affinity: HashMap::new(),
        }
    }
}

impl RecentPlaysStore {
    /// Drops entries older than `RECENT_PLAY_TTL_SECS` and enforces ring-buffer bounds.
    pub fn prune(&mut self, now_unix_secs: u64) {
        let cutoff = now_unix_secs.saturating_sub(RECENT_PLAY_TTL_SECS);
        self.plays.retain(|entry| entry.played_unix_secs >= cutoff);
        while self.plays.len() > MAX_RECENT_PLAYS {
            self.plays.pop_front();
        }
        if self.artist_affinity.len() > MAX_ARTIST_AFFINITY {
            let mut keys: Vec<(String, u64, f32)> = self
                .artist_affinity
                .iter()
                .map(|(k, v)| (k.clone(), v.last_updated_unix_secs, v.score.abs()))
                .collect();
            keys.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
            });
            let drop_n = self.artist_affinity.len() - MAX_ARTIST_AFFINITY;
            for (k, _, _) in keys.into_iter().take(drop_n) {
                self.artist_affinity.remove(&k);
            }
        }
        if self.genre_affinity.len() > MAX_GENRE_AFFINITY {
            let mut keys: Vec<(String, f32)> = self
                .genre_affinity
                .iter()
                .map(|(k, v)| (k.clone(), v.abs()))
                .collect();
            keys.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            let drop_n = self.genre_affinity.len() - MAX_GENRE_AFFINITY;
            for (k, _) in keys.into_iter().take(drop_n) {
                self.genre_affinity.remove(&k);
            }
        }
    }
}

/// Default on-disk store path: `~/.local/state/lyra/recent-plays.json`.
pub fn default_store_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .map(|d| d.join("lyra").join("recent-plays.json"))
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
        "could not allocate unique temp file for recent-plays.json",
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
pub fn write_store_atomic(path: &Path, store: &RecentPlaysStore) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
    crate::account::ensure_private_dir(parent)?;
    let bytes = serde_json::to_vec(store)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let (tmp, mut file) = create_private_temp(parent, ".recent-plays.json")?;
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
pub fn write_background_snapshot(path: &Path, store: &RecentPlaysStore, epoch: u64) {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if epoch < STORE_WRITE_GEN.load(Ordering::Acquire) {
        return;
    }
    if let Err(err) = write_store_atomic(path, store) {
        log::warn!("recommend: couldn't save recent plays: {err}");
    }
}

/// Waits for any in-flight background store write to complete before exit.
pub fn flush_background_writes() {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
}

// ── Recommender engine ───────────────────────────────────────────────────────

/// Classification of a playback outcome for affinity and skip-reseed tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayOutcome {
    Completed,
    FastSkip,
    NeutralSkip,
}

/// Classifies a playback transition into completed, rapid skip, or neutral skip.
///
/// Rapid skips are manual skips with `< 30s` or `< 25%` of duration played (unless >= 80% of
/// a short track was played, which counts as completed).
pub fn classify_outcome(listened_ms: u64, duration_ms: u64, skipped: bool) -> PlayOutcome {
    if !skipped {
        return PlayOutcome::Completed;
    }
    if duration_ms > 0 && listened_ms.saturating_mul(10) >= duration_ms.saturating_mul(8) {
        return PlayOutcome::Completed;
    }
    let under_time = listened_ms < FAST_SKIP_MAX_MS;
    let under_quarter = duration_ms > 0 && listened_ms.saturating_mul(4) < duration_ms;
    if under_time || under_quarter {
        return PlayOutcome::FastSkip;
    }
    if (duration_ms > 0 && listened_ms.saturating_mul(10) >= duration_ms.saturating_mul(6))
        || (duration_ms == 0 && listened_ms >= FAST_SKIP_MAX_MS)
    {
        return PlayOutcome::Completed;
    }
    PlayOutcome::NeutralSkip
}

/// In-memory recommendation & history engine backed by `recent-plays.json`.
#[derive(Clone, Debug, Default)]
pub struct Recommender {
    path: Option<PathBuf>,
    store: RecentPlaysStore,
    dirty: bool,
    consecutive_autoplay_skips: u8,
    reseed_avoid_artists: HashSet<String>,
    positive_seeds: VecDeque<Track>,
}

impl Recommender {
    /// Creates a pure in-memory recommender (used in headless, mock, and unit tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Loads from the default XDG state path (`~/.local/state/lyra/recent-plays.json`).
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

    /// Loads from `path`, pruning entries older than 7 days relative to `now_unix_secs`.
    /// On corrupt JSON, backs up the file to `recent-plays.json.bak` without overwriting it.
    pub fn load_from_at(path: PathBuf, now_unix_secs: u64) -> Self {
        if let Some(dir) = path.parent() {
            tighten_existing_private(dir, &path);
        }
        let mut store = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<RecentPlaysStore>(&bytes) {
                Ok(loaded) => loaded,
                Err(err) => {
                    let bak = crate::duplicates::backup_corrupt_file(&path, true);
                    log::warn!(
                        "recommend: could not parse {}: {err} (backup: {:?})",
                        path.display(),
                        bak
                    );
                    RecentPlaysStore::default()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => RecentPlaysStore::default(),
            Err(err) => {
                log::warn!("recommend: could not read {}: {err}", path.display());
                RecentPlaysStore::default()
            }
        };
        store.version = STORE_VERSION;
        store.prune(now_unix_secs);
        Self {
            path: Some(path),
            store,
            dirty: false,
            consecutive_autoplay_skips: 0,
            reseed_avoid_artists: HashSet::new(),
            positive_seeds: VecDeque::new(),
        }
    }

    /// Persists the store synchronously to its configured path (no-op for in-memory mode).
    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            self.dirty = false;
            return Ok(());
        };
        let epoch = STORE_WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = epoch;
        write_store_atomic(path, &self.store)?;
        self.dirty = false;
        Ok(())
    }

    /// Takes a snapshot for off-UI-thread persistence if there are unsaved changes.
    pub fn take_background_save(&mut self) -> Option<(PathBuf, RecentPlaysStore, u64)> {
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
            log::warn!("recommend: couldn't flush recent plays: {err}");
        }
        flush_background_writes();
    }

    pub fn recent_plays(&self) -> &VecDeque<RecentPlay> {
        &self.store.plays
    }

    pub fn artist_affinity_score(&self, artist: &str) -> f32 {
        let key = normalize_artist(artist);
        self.store
            .artist_affinity
            .get(&key)
            .map_or(0.0, |entry| entry.score)
    }

    #[cfg(test)]
    pub fn genre_affinity_score(&self, genre: &str) -> f32 {
        let key = normalize_genre(genre);
        self.store.genre_affinity.get(&key).copied().unwrap_or(0.0)
    }

    #[cfg(test)]
    pub fn is_artist_in_cooldown(&self, artist: &str, now_unix_secs: u64) -> bool {
        let key = normalize_artist(artist);
        self.store
            .artist_affinity
            .get(&key)
            .is_some_and(|entry| entry.cooldown_until_unix_secs > now_unix_secs)
    }

    pub fn avoid_artists(&self) -> &HashSet<String> {
        &self.reseed_avoid_artists
    }

    pub fn positive_seeds(&self) -> &VecDeque<Track> {
        &self.positive_seeds
    }

    #[cfg(test)]
    pub fn consecutive_autoplay_skips(&self) -> u8 {
        self.consecutive_autoplay_skips
    }

    /// True once consecutive fast skips of AutoPlay picks cross [`RESEED_SKIP_THRESHOLD`].
    pub fn should_reseed(&self) -> bool {
        self.consecutive_autoplay_skips >= RESEED_SKIP_THRESHOLD
    }

    /// Acknowledges a triggered re-seed: resets the consecutive skip streak and returns
    /// fresh positive seed track IDs and tracks rotated away from disliked artists.
    pub fn consume_reseed(&mut self) -> (Vec<String>, Vec<Track>) {
        self.consecutive_autoplay_skips = 0;
        let preferred: Vec<Track> = self
            .positive_seeds
            .iter()
            .filter(|tr| {
                let ak = normalize_artist(&tr.artist);
                ak.is_empty() || !self.reseed_avoid_artists.contains(&ak)
            })
            .cloned()
            .collect();
        let chosen = if !preferred.is_empty() {
            preferred
        } else {
            self.positive_seeds.iter().cloned().collect()
        };
        let ids: Vec<String> = chosen.iter().map(|t| t.id.clone()).collect();
        (ids, chosen)
    }

    /// Records an explicit user play selection, anchoring positive seeds and clearing any
    /// prior AutoPlay skip-avoidance streak.
    pub fn note_explicit_play(&mut self, track: &Track) {
        self.consecutive_autoplay_skips = 0;
        self.reseed_avoid_artists.clear();
        self.push_positive_seed(track);
    }

    /// Boosts artist/genre affinity and positive seeds when the user favorites a track.
    pub fn note_favorite(&mut self, track: &Track, favorited: bool) {
        self.note_favorite_at(track, favorited, now_unix_secs());
    }

    pub fn note_favorite_at(&mut self, track: &Track, favorited: bool, now_unix_secs: u64) {
        if !favorited {
            return;
        }
        let ak = normalize_artist(&track.artist);
        if !ak.is_empty() {
            let entry = self.store.artist_affinity.entry(ak.clone()).or_default();
            entry.score = (entry.score + 3.0).clamp(-10.0, 20.0);
            entry.last_updated_unix_secs = now_unix_secs;
            entry.cooldown_until_unix_secs = 0;
            self.reseed_avoid_artists.remove(&ak);
        }
        if let Some(genre) = track.genre.as_deref() {
            let gk = normalize_genre(genre);
            if !gk.is_empty() {
                let score = self.store.genre_affinity.entry(gk).or_default();
                *score = (*score + 1.5).clamp(-5.0, 10.0);
            }
        }
        self.push_positive_seed(track);
        self.store.prune(now_unix_secs);
        self.dirty = true;
    }

    /// Records the outcome of playing a track (completion or skip).
    pub fn record_outcome(
        &mut self,
        track: &Track,
        listened_ms: u64,
        skipped: bool,
        from_autoplay: bool,
    ) -> PlayOutcome {
        self.record_outcome_at(track, listened_ms, skipped, from_autoplay, now_unix_secs())
    }

    pub fn record_outcome_at(
        &mut self,
        track: &Track,
        listened_ms: u64,
        skipped: bool,
        from_autoplay: bool,
        now_unix_secs: u64,
    ) -> PlayOutcome {
        let outcome = classify_outcome(listened_ms, track.duration_ms, skipped);
        if track.id.trim().is_empty() {
            return outcome;
        }
        let ak = normalize_artist(&track.artist);
        let tak = title_artist_key(&track.title, &track.artist);
        let gk = track
            .genre
            .as_deref()
            .map(normalize_genre)
            .filter(|g| !g.is_empty());

        let is_fast_skip = outcome == PlayOutcome::FastSkip;
        self.store.plays.push_back(RecentPlay {
            track_id: track.id.clone(),
            title_artist_key: tak,
            artist_key: ak.clone(),
            genre_key: gk.clone(),
            played_unix_secs: now_unix_secs,
            skipped: is_fast_skip,
        });

        match outcome {
            PlayOutcome::Completed => {
                if !ak.is_empty() {
                    let entry = self.store.artist_affinity.entry(ak.clone()).or_default();
                    entry.score = (entry.score + 1.5).clamp(-10.0, 20.0);
                    entry.last_updated_unix_secs = now_unix_secs;
                    entry.cooldown_until_unix_secs = 0;
                    self.reseed_avoid_artists.remove(&ak);
                }
                if let Some(gk) = gk {
                    let score = self.store.genre_affinity.entry(gk).or_default();
                    *score = (*score + 0.8).clamp(-5.0, 10.0);
                }
                self.consecutive_autoplay_skips = 0;
                self.push_positive_seed(track);
            }
            PlayOutcome::FastSkip => {
                if !ak.is_empty() {
                    let entry = self.store.artist_affinity.entry(ak.clone()).or_default();
                    entry.score = (entry.score - 2.0).clamp(-10.0, 20.0);
                    entry.last_updated_unix_secs = now_unix_secs;
                    entry.cooldown_until_unix_secs =
                        now_unix_secs.saturating_add(ARTIST_SKIP_COOLDOWN_SECS);
                }
                if let Some(gk) = gk {
                    let score = self.store.genre_affinity.entry(gk).or_default();
                    *score = (*score - 0.35).clamp(-5.0, 10.0);
                }
                if from_autoplay {
                    self.consecutive_autoplay_skips =
                        self.consecutive_autoplay_skips.saturating_add(1);
                    if !ak.is_empty() {
                        self.reseed_avoid_artists.insert(ak);
                    }
                }
            }
            PlayOutcome::NeutralSkip => {
                if !ak.is_empty() {
                    let entry = self.store.artist_affinity.entry(ak).or_default();
                    entry.score = (entry.score + 0.25).clamp(-10.0, 20.0);
                    entry.last_updated_unix_secs = now_unix_secs;
                }
                self.consecutive_autoplay_skips = 0;
            }
        }

        self.store.prune(now_unix_secs);
        self.dirty = true;
        outcome
    }

    fn push_positive_seed(&mut self, track: &Track) {
        if !track.playable() || track.id.trim().is_empty() || track.is_music_video {
            return;
        }
        self.positive_seeds.retain(|t| t.id != track.id);
        self.positive_seeds.push_front(track.clone());
        while self.positive_seeds.len() > MAX_POSITIVE_SEEDS {
            self.positive_seeds.pop_back();
        }
    }

    /// Populates `ctx` with this recommender's persisted play history, affinities, and
    /// active skip-avoidance artists, then delegates to [`rank_candidates`].
    pub fn rank_candidates(&self, candidates: Vec<Track>, ctx: &RankContext) -> Vec<Track> {
        let mut merged = ctx.clone();
        merged.recent_plays.extend(self.store.plays.iter().cloned());
        for (k, v) in &self.store.artist_affinity {
            merged
                .artist_affinity
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
        for (k, v) in &self.store.genre_affinity {
            merged.genre_affinity.entry(k.clone()).or_insert(*v);
        }
        merged
            .avoid_artists
            .extend(self.reseed_avoid_artists.iter().cloned());
        rank_candidates(candidates, &merged)
    }
}

// ── Candidate filtering, scoring & diversity re-ranking ──────────────────────

/// Context supplied to [`rank_candidates`] for deduplication, personal scoring, and diversity.
#[derive(Clone, Debug)]
pub struct RankContext {
    pub current_track_id: Option<String>,
    pub current_title_artist: Option<String>,
    pub current_artist_key: Option<String>,
    pub current_album_key: Option<String>,
    /// Exact IDs already in the queue (manual, history, or already suggested).
    pub excluded_ids: HashSet<String>,
    /// Normalized `(title, artist)` keys currently playing or in the upcoming queue.
    pub upcoming_title_artists: HashSet<String>,
    /// Last few normalized artist keys at the tail of the queue before new suggestions attach.
    pub tail_artists: Vec<String>,
    /// Last few normalized album keys at the tail of the queue before new suggestions attach.
    pub tail_albums: Vec<String>,
    /// Normalized artist keys of the active positive seeds.
    pub seed_artists: HashSet<String>,
    /// Normalized genre keys of the active positive seeds.
    pub seed_genres: HashSet<String>,
    /// Catalog IDs favorited by the user.
    pub favorite_ids: HashSet<String>,
    /// Normalized artist keys from favorited tracks.
    pub favorite_artists: HashSet<String>,
    /// Normalized genre keys from favorited tracks.
    pub favorite_genres: HashSet<String>,
    /// Track IDs present in the user's library.
    pub library_ids: HashSet<String>,
    /// Normalized artist keys present in the user's library.
    pub library_artists: HashSet<String>,
    /// Normalized artist keys to actively rotate away from (e.g. skip-triggered re-seeding).
    pub avoid_artists: HashSet<String>,
    /// Optional standalone recent-play history (used when calling free [`rank_candidates`]).
    pub recent_plays: Vec<RecentPlay>,
    /// Optional standalone artist affinity map.
    pub artist_affinity: HashMap<String, ArtistAffinity>,
    /// Optional standalone genre affinity map.
    pub genre_affinity: HashMap<String, f32>,
    /// Suppression window for recently-heard tracks in seconds (default 24h).
    pub recent_cooldown_secs: u64,
    /// Reference timestamp in unix seconds.
    pub now_unix_secs: u64,
    /// Maximum ranked candidates to return (`0` = return all surviving candidates).
    pub limit: usize,
}

impl Default for RankContext {
    fn default() -> Self {
        Self {
            current_track_id: None,
            current_title_artist: None,
            current_artist_key: None,
            current_album_key: None,
            excluded_ids: HashSet::new(),
            upcoming_title_artists: HashSet::new(),
            tail_artists: Vec::new(),
            tail_albums: Vec::new(),
            seed_artists: HashSet::new(),
            seed_genres: HashSet::new(),
            favorite_ids: HashSet::new(),
            favorite_artists: HashSet::new(),
            favorite_genres: HashSet::new(),
            library_ids: HashSet::new(),
            library_artists: HashSet::new(),
            avoid_artists: HashSet::new(),
            recent_plays: Vec::new(),
            artist_affinity: HashMap::new(),
            genre_affinity: HashMap::new(),
            recent_cooldown_secs: DEFAULT_RECENT_COOLDOWN_SECS,
            now_unix_secs: now_unix_secs(),
            limit: 0,
        }
    }
}

struct CandidateMeta {
    track: Track,
    orig_idx: usize,
    artist_key: String,
    album_key: String,
    score: f32,
    matches_active_title_artist: bool,
    recently_heard: bool,
    recently_skipped: bool,
    artist_cooled_down: bool,
    artist_avoided: bool,
}

struct PlayHistoryLookup<'a> {
    by_id: HashMap<&'a str, (u64, bool)>,
    by_title_artist: HashMap<&'a str, (u64, bool)>,
    heard_artists: HashSet<&'a str>,
}

impl<'a> PlayHistoryLookup<'a> {
    fn build(plays: &'a [RecentPlay], now_unix_secs: u64) -> Self {
        let cutoff = now_unix_secs.saturating_sub(RECENT_PLAY_TTL_SECS);
        let mut by_id: HashMap<&'a str, (u64, bool)> = HashMap::new();
        let mut by_title_artist: HashMap<&'a str, (u64, bool)> = HashMap::new();
        let mut heard_artists: HashSet<&'a str> = HashSet::new();

        for play in plays {
            if play.played_unix_secs < cutoff {
                continue;
            }
            if !play.artist_key.is_empty() {
                heard_artists.insert(play.artist_key.as_str());
            }
            by_id
                .entry(play.track_id.as_str())
                .and_modify(|(ts, skipped)| {
                    if play.played_unix_secs >= *ts {
                        *ts = play.played_unix_secs;
                        *skipped = play.skipped;
                    }
                })
                .or_insert((play.played_unix_secs, play.skipped));
            if !play.title_artist_key.is_empty() {
                by_title_artist
                    .entry(play.title_artist_key.as_str())
                    .and_modify(|(ts, skipped)| {
                        if play.played_unix_secs >= *ts {
                            *ts = play.played_unix_secs;
                            *skipped = play.skipped;
                        }
                    })
                    .or_insert((play.played_unix_secs, play.skipped));
            }
        }
        Self {
            by_id,
            by_title_artist,
            heard_artists,
        }
    }

    fn latest_play(&self, id: &str, title_artist: &str) -> Option<(u64, bool)> {
        let by_id = self.by_id.get(id).copied();
        let by_ta = (!title_artist.is_empty())
            .then(|| self.by_title_artist.get(title_artist).copied())
            .flatten();
        match (by_id, by_ta) {
            (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }
}

/// Deduplicates, filters, scores, and diversity-spaces AutoPlay candidates.
pub fn rank_candidates(candidates: Vec<Track>, ctx: &RankContext) -> Vec<Track> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let now = ctx.now_unix_secs;
    let cooldown_cutoff = now.saturating_sub(ctx.recent_cooldown_secs);
    let history = PlayHistoryLookup::build(&ctx.recent_plays, now);

    // Step 1: Hard filter (playability, non-video, exact ID not already active/queued) and
    // within-batch deduplication by exact ID AND normalized `(title, artist)`.
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(candidates.len());
    let mut by_title_artist: HashMap<String, usize> = HashMap::with_capacity(candidates.len());
    let mut metas: Vec<CandidateMeta> = Vec::with_capacity(candidates.len());

    for (orig_idx, track) in candidates.into_iter().enumerate() {
        if !track.playable() || track.id.trim().is_empty() || track.is_music_video {
            continue;
        }
        if ctx.current_track_id.as_deref() == Some(track.id.as_str())
            || ctx.excluded_ids.contains(&track.id)
        {
            continue;
        }
        if !seen_ids.insert(track.id.clone()) {
            continue;
        }

        let tak = title_artist_key(&track.title, &track.artist);
        let ak = normalize_artist(&track.artist);
        let alb_key = album_key(&track.album, &track.artist);
        let gk = track
            .genre
            .as_deref()
            .map(normalize_genre)
            .filter(|g| !g.is_empty());

        let matches_active_ta = !tak.is_empty()
            && (ctx.current_title_artist.as_deref() == Some(tak.as_str())
                || ctx.upcoming_title_artists.contains(&tak));

        let latest_play = history.latest_play(&track.id, &tak);
        let recently_skipped = latest_play.is_some_and(|(_, skipped)| skipped);
        let recently_heard = ctx.recent_cooldown_secs > 0
            && latest_play.is_some_and(|(ts, _)| ts >= cooldown_cutoff);

        let artist_aff = ctx.artist_affinity.get(&ak);
        let artist_cooled_down = artist_aff.is_some_and(|a| a.cooldown_until_unix_secs > now);
        let artist_avoided = !ak.is_empty() && ctx.avoid_artists.contains(&ak);

        // Compute relevance + affinity + freshness score.
        let mut score = 1.0 / (1.0 + orig_idx as f32 * 0.08);

        if let Some(ref g) = gk {
            if ctx.seed_genres.contains(g) {
                score += 0.8;
            }
            if ctx.favorite_genres.contains(g) {
                score += 0.5;
            }
            let g_aff = ctx.genre_affinity.get(g).copied().unwrap_or(0.0);
            score += g_aff.clamp(-5.0, 10.0) * 0.12;
        }

        if !ak.is_empty() {
            if ctx.seed_artists.contains(&ak) {
                score += 0.4;
            }
            if ctx.favorite_artists.contains(&ak) {
                score += 1.1;
            }
            if ctx.library_artists.contains(&ak) {
                score += 0.5;
            }
            if let Some(aff) = artist_aff {
                if aff.score > 0.0 {
                    score += aff.score.min(10.0) * 0.22;
                } else if aff.score < 0.0 {
                    score += aff.score.max(-10.0) * 0.45;
                }
            }
            if artist_cooled_down {
                score -= 3.0;
            }
            if artist_avoided {
                score -= 6.0;
            }
        }

        if ctx.favorite_ids.contains(&track.id) {
            score += 0.6;
        }

        let in_library = track.in_library || ctx.library_ids.contains(&track.id);
        match latest_play {
            None => {
                if !in_library {
                    score += 0.9;
                    if !ak.is_empty()
                        && !ctx.library_artists.contains(&ak)
                        && !history.heard_artists.contains(ak.as_str())
                    {
                        score += 0.35;
                    }
                } else {
                    score += 0.25;
                }
            }
            Some((_, true)) => {
                score -= 5.0;
            }
            Some((ts, false)) => {
                let age_hours = now.saturating_sub(ts) as f32 / 3600.0;
                score -= 1.5 * (-age_hours / 36.0).exp();
            }
        }

        if track.artwork.is_some() && track.artist_id.is_some() {
            score += 0.05;
        }

        // Deduplicate normalized `(title, artist)` within the candidate batch (prefer cleaner
        // studio title / higher score).
        if !tak.is_empty()
            && let Some(&existing_idx) = by_title_artist.get(&tak)
        {
            let existing = &metas[existing_idx];
            let replace = score > existing.score + 0.01
                || ((score - existing.score).abs() <= 0.01
                    && track.title.len() < existing.track.title.len());
            if replace {
                metas[existing_idx] = CandidateMeta {
                    track,
                    orig_idx,
                    artist_key: ak,
                    album_key: alb_key,
                    score,
                    matches_active_title_artist: matches_active_ta,
                    recently_heard,
                    recently_skipped,
                    artist_cooled_down,
                    artist_avoided,
                };
            }
            continue;
        }

        let idx = metas.len();
        if !tak.is_empty() {
            by_title_artist.insert(tak, idx);
        }
        metas.push(CandidateMeta {
            track,
            orig_idx,
            artist_key: ak,
            album_key: alb_key,
            score,
            matches_active_title_artist: matches_active_ta,
            recently_heard,
            recently_skipped,
            artist_cooled_down,
            artist_avoided,
        });
    }

    if metas.is_empty() {
        return Vec::new();
    }

    // Step 2: Soft filtering with graceful relaxation if strict filtering would empty the list.
    // Strict: exclude active (title, artist) dupes, recently heard, recently skipped, avoided/cooled artists.
    let filter_pass = |allow_cooled: bool,
                       allow_recent: bool,
                       allow_skipped: bool,
                       allow_active_ta: bool|
     -> Vec<usize> {
        metas
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                (allow_active_ta || !m.matches_active_title_artist)
                    && (allow_skipped || !m.recently_skipped)
                    && (allow_recent || !m.recently_heard)
                    && (allow_cooled || (!m.artist_cooled_down && !m.artist_avoided))
            })
            .map(|(i, _)| i)
            .collect()
    };

    let selected_indices = [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (true, true, true, false),
        (true, true, true, true),
    ]
    .into_iter()
    .find_map(|(cooled, recent, skipped, active_ta)| {
        let indices = filter_pass(cooled, recent, skipped, active_ta);
        (!indices.is_empty()).then_some(indices)
    })
    .unwrap_or_default();

    let mut pool: Vec<Option<CandidateMeta>> = metas.into_iter().map(Some).collect();
    let mut active: Vec<CandidateMeta> = selected_indices
        .into_iter()
        .filter_map(|i| pool[i].take())
        .collect();

    // Sort initially by descending score, breaking ties by original relevance order.
    active.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.orig_idx.cmp(&b.orig_idx))
    });

    // Step 3: Greedy artist & album diversity spacing.
    let target_len = if ctx.limit > 0 {
        ctx.limit.min(active.len())
    } else {
        active.len()
    };

    let mut recent_artists: VecDeque<String> = VecDeque::with_capacity(ARTIST_DIVERSITY_GAP + 1);
    if !ctx.tail_artists.is_empty() {
        for ak in ctx
            .tail_artists
            .iter()
            .rev()
            .take(ARTIST_DIVERSITY_GAP)
            .rev()
        {
            if !ak.is_empty() {
                recent_artists.push_back(ak.clone());
            }
        }
    } else if let Some(cur_a) = ctx.current_artist_key.as_deref()
        && !cur_a.is_empty()
    {
        recent_artists.push_back(cur_a.to_string());
    }

    let mut recent_albums: VecDeque<String> = VecDeque::with_capacity(ALBUM_DIVERSITY_GAP + 1);
    if !ctx.tail_albums.is_empty() {
        for alb in ctx.tail_albums.iter().rev().take(ALBUM_DIVERSITY_GAP).rev() {
            if !alb.is_empty() {
                recent_albums.push_back(alb.clone());
            }
        }
    } else if let Some(cur_alb) = ctx.current_album_key.as_deref()
        && !cur_alb.is_empty()
    {
        recent_albums.push_back(cur_alb.to_string());
    }

    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    let mut ordered = Vec::with_capacity(target_len);

    while ordered.len() < target_len && !active.is_empty() {
        let mut remaining_by_artist: HashMap<&str, usize> = HashMap::new();
        for cand in &active {
            if !cand.artist_key.is_empty() {
                *remaining_by_artist
                    .entry(cand.artist_key.as_str())
                    .or_default() += 1;
            }
        }
        let rem_slots = target_len - ordered.len();
        let active_len = active.len();

        let mut best_pos = 0usize;
        let mut best_tier = 0u8;
        let mut best_eff = f32::NEG_INFINITY;

        for (pos, cand) in active.iter().enumerate() {
            let artist_dist = recency_distance(&recent_artists, &cand.artist_key);
            let album_dist = recency_distance(&recent_albums, &cand.album_key);
            let artist_rem = remaining_by_artist
                .get(cand.artist_key.as_str())
                .copied()
                .unwrap_or(0);
            // Pigeonhole lookahead: if placing any other artist now would leave more than half
            // of the remaining picks belonging to this artist, schedule this artist now whenever
            // it is not consecutive so we never paint ourselves into a same-artist tail.
            let must_schedule = !cand.artist_key.is_empty()
                && artist_dist != Some(0)
                && artist_rem * 2 > active_len.min(rem_slots);

            let tier = if must_schedule {
                if album_dist != Some(0) { 7 } else { 6 }
            } else {
                match (artist_dist, album_dist) {
                    (None, None) => 5,
                    (Some(a), None) if a >= ARTIST_DIVERSITY_GAP => 5,
                    (None, Some(al)) if al >= ALBUM_DIVERSITY_GAP => 5,
                    (Some(a), Some(al))
                        if a >= ARTIST_DIVERSITY_GAP && al >= ALBUM_DIVERSITY_GAP =>
                    {
                        5
                    }
                    (None, Some(al)) if al >= 1 => 4,
                    (Some(a), None) if a >= 2 => 4,
                    (Some(a), Some(al)) if a >= 2 && al >= 1 => 4,
                    (None, _) | (Some(1..), None) => 3,
                    (Some(a), Some(al)) if a >= 1 && al >= 1 => 3,
                    (Some(a), _) if a >= 1 => 2,
                    // Consecutive same artist (artist_dist == Some(0)): prefer different album.
                    (Some(0), None) => 1,
                    (Some(0), Some(al)) if al >= 1 => 1,
                    _ => 0,
                }
            };

            let repeated = artist_counts.get(&cand.artist_key).copied().unwrap_or(0);
            let eff = cand.score - 0.65 * (repeated as f32);

            if tier > best_tier || (tier == best_tier && eff > best_eff) {
                best_tier = tier;
                best_eff = eff;
                best_pos = pos;
            }
        }

        let chosen = active.remove(best_pos);
        if !chosen.artist_key.is_empty() {
            *artist_counts.entry(chosen.artist_key.clone()).or_default() += 1;
            recent_artists.push_back(chosen.artist_key);
            while recent_artists.len() > ARTIST_DIVERSITY_GAP {
                recent_artists.pop_front();
            }
        }
        if !chosen.album_key.is_empty() {
            recent_albums.push_back(chosen.album_key);
            while recent_albums.len() > ALBUM_DIVERSITY_GAP {
                recent_albums.pop_front();
            }
        }
        ordered.push(chosen.track);
    }

    ordered
}

/// Returns how many tracks ago `key` appeared (`Some(0)` = immediately previous track,
/// `Some(1)` = one track ago, etc.), or `None` when absent or empty.
fn recency_distance(recent: &VecDeque<String>, key: &str) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    recent.iter().rev().position(|item| item == key)
}

// ── Instant local search suggestions & blending ──────────────────────────────

/// Already-loaded local library collections and recent search history used for instant
/// zero-network suggestions.
pub struct LocalSearchSources<'a> {
    pub songs: &'a [Track],
    pub albums: &'a [Album],
    pub artists: &'a [Artist],
    pub playlists: &'a [Playlist],
    pub recent_searches: &'a [String],
    pub favorites: &'a HashSet<String>,
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|win| win.eq_ignore_ascii_case(needle))
}

fn is_word_sep(ch: char) -> bool {
    !ch.is_alphanumeric()
}

/// Scores how well `haystack` matches normalized `norm_q`:
/// exact (`100`) > prefix (`80+`) > word-boundary (`55+`) > substring (`30+`).
fn match_tier_score(haystack: &str, norm_q: &str) -> Option<f32> {
    if norm_q.is_empty() || haystack.trim().is_empty() {
        return None;
    }
    // Fast zero-allocation reject for ASCII strings.
    if haystack.is_ascii()
        && norm_q.is_ascii()
        && !norm_q.contains(' ')
        && !contains_ascii_ci(haystack.as_bytes(), norm_q.as_bytes())
    {
        return None;
    }
    let norm_h = normalize_query(haystack);
    if norm_h.is_empty() {
        return None;
    }
    if norm_h == norm_q {
        return Some(100.0);
    }
    let extra = norm_h.len().saturating_sub(norm_q.len()) as f32;
    let brevity = 3.0 / (1.0 + extra * 0.08);
    if norm_h.starts_with(norm_q) {
        return Some(80.0 + brevity);
    }
    // Word-boundary match: any token starting after a separator matches `norm_q`.
    let mut prev_sep = false;
    for (byte_idx, ch) in norm_h.char_indices() {
        if prev_sep && norm_h[byte_idx..].starts_with(norm_q) {
            return Some(55.0 + brevity);
        }
        prev_sep = is_word_sep(ch);
    }
    if norm_h.contains(norm_q) {
        return Some(30.0 + brevity);
    }
    None
}

fn item_kind_tag(item: &Item) -> &'static str {
    match item {
        Item::Track(_) => "track",
        Item::Album(_) => "album",
        Item::Artist(_) => "artist",
        Item::Playlist(_) => "playlist",
        Item::Station(_) => "station",
    }
}

fn item_dedupe_key(item: &Item) -> (&'static str, String) {
    let kind = item_kind_tag(item);
    let key = match item {
        Item::Track(t) => title_artist_key(&t.title, &t.artist),
        Item::Album(a) => album_key(&a.title, &a.artist),
        Item::Artist(a) => normalize_artist(&a.name),
        Item::Playlist(p) => normalize_query(&p.title),
        Item::Station(s) => normalize_query(&s.name),
    };
    (kind, key)
}

/// Computes instant zero-network local search suggestions from loaded library models,
/// favorites, recent plays, and recent searches.
pub fn local_suggestions(
    query: &str,
    sources: &LocalSearchSources<'_>,
    recommender: &Recommender,
) -> SearchSuggestions {
    let norm_q = normalize_query(query);
    if norm_q.is_empty() {
        return SearchSuggestions::default();
    }

    // Build quick lookup of recently played & skipped track IDs from the recommender.
    let mut recent_completed_ids: HashSet<&str> = HashSet::new();
    let mut recent_skipped_ids: HashSet<&str> = HashSet::new();
    for play in recommender.recent_plays() {
        if play.skipped {
            recent_skipped_ids.insert(play.track_id.as_str());
        } else {
            recent_completed_ids.insert(play.track_id.as_str());
        }
    }

    let mut term_scores: HashMap<String, (String, f32, usize)> = HashMap::new();
    let mut order_seq = 0usize;
    let mut add_term = |raw: &str, score: f32| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = normalize_query(trimmed);
        let seq = order_seq;
        order_seq += 1;
        term_scores
            .entry(key)
            .and_modify(|(existing, best_score, best_seq)| {
                if score > *best_score {
                    *existing = trimmed.to_string();
                    *best_score = score;
                    *best_seq = seq;
                }
            })
            .or_insert_with(|| (trimmed.to_string(), score, seq));
    };

    // 1. Recent searches (strong within-tier boost so prefix > word > substring stays intact).
    for (idx, saved) in sources.recent_searches.iter().enumerate() {
        if let Some(base) = match_tier_score(saved, &norm_q) {
            let recency = 4.0 + (RECENT_SEARCH_LIMIT.saturating_sub(idx) as f32 * 0.6);
            add_term(saved, base + recency);
        }
    }

    let mut scored_items: Vec<(Item, f32, usize)> = Vec::new();
    let mut item_seq = 0usize;
    let mut push_item = |item: Item, score: f32| {
        let seq = item_seq;
        item_seq += 1;
        scored_items.push((item, score, seq));
    };

    // 2. Artists
    for artist in sources.artists {
        if let Some(base) = match_tier_score(&artist.name, &norm_q) {
            let aff = recommender
                .artist_affinity_score(&artist.name)
                .clamp(0.0, 6.0);
            add_term(&artist.name, base + 1.5 + aff * 0.5);
            push_item(Item::Artist(artist.clone()), base + 3.0 + aff * 0.8);
        }
    }

    // 3. Albums
    for album in sources.albums {
        let title_hit = match_tier_score(&album.title, &norm_q);
        let artist_hit = if title_hit.is_none() {
            match_tier_score(&album.artist, &norm_q).map(|s| s * 0.72)
        } else {
            None
        };
        if let Some(base) = title_hit.or(artist_hit) {
            let aff = recommender
                .artist_affinity_score(&album.artist)
                .clamp(0.0, 6.0);
            if title_hit.is_some() {
                add_term(&album.title, base + 1.0 + aff * 0.35);
            }
            push_item(Item::Album(album.clone()), base + 1.8 + aff * 0.6);
        }
    }

    // 4. Playlists
    for playlist in sources.playlists {
        if let Some(base) = match_tier_score(&playlist.title, &norm_q) {
            add_term(&playlist.title, base + 1.0);
            push_item(Item::Playlist(playlist.clone()), base + 1.5);
        }
    }

    // 5. Songs
    for song in sources.songs {
        if !song.playable() || song.is_music_video {
            continue;
        }
        let title_hit = match_tier_score(&song.title, &norm_q);
        let artist_hit = if title_hit.is_none() {
            match_tier_score(&song.artist, &norm_q).map(|s| s * 0.68)
        } else {
            None
        };
        if let Some(base) = title_hit.or(artist_hit) {
            let mut boost = 0.0f32;
            if sources.favorites.contains(&song.id) {
                boost += 7.0;
            }
            if recent_completed_ids.contains(song.id.as_str()) {
                boost += 4.0;
            } else if recent_skipped_ids.contains(song.id.as_str()) {
                boost -= 5.0;
            }
            boost += recommender
                .artist_affinity_score(&song.artist)
                .clamp(-3.0, 6.0)
                * 0.5;
            if title_hit.is_some() {
                add_term(&song.title, base + boost * 0.5);
            }
            push_item(Item::Track(song.clone()), base + boost);
        }
    }

    let mut terms_vec: Vec<(String, f32, usize)> = term_scores.into_values().collect();
    terms_vec.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.cmp(&b.2))
    });
    let terms: Vec<String> = terms_vec
        .into_iter()
        .take(MAX_SUGGESTION_TERMS)
        .map(|(t, _, _)| t)
        .collect();

    scored_items.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut seen_ids: HashSet<(&'static str, String)> = HashSet::new();
    let mut seen_keys: HashSet<(&'static str, String)> = HashSet::new();
    let mut top: Vec<Item> = Vec::with_capacity(MAX_SUGGESTION_TOP);
    for (item, _, _) in scored_items {
        let id_key = (item_kind_tag(&item), item.id().to_string());
        let dk = item_dedupe_key(&item);
        if !seen_ids.insert(id_key) {
            continue;
        }
        if !dk.1.is_empty() && !seen_keys.insert(dk) {
            continue;
        }
        top.push(item);
        if top.len() >= MAX_SUGGESTION_TOP {
            break;
        }
    }

    SearchSuggestions { terms, top }
}

/// Blends instant local suggestions with optional async remote catalog suggestions.
///
/// Anchors high-confidence local matches (matching recent searches and top prefix/library hits)
/// so remote responses merge smoothly without jarring reorder/flicker, deduplicating all terms
/// and items cleanly.
pub fn blend_suggestions(
    query: &str,
    local: &SearchSuggestions,
    remote: Option<&SearchSuggestions>,
    recent_searches: &[String],
) -> SearchSuggestions {
    let norm_q = normalize_query(query);
    if norm_q.is_empty() {
        return SearchSuggestions::default();
    }

    let is_recent = |term: &str| {
        recent_searches
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(term))
    };
    let is_prefix = |term: &str| normalize_query(term).starts_with(&norm_q);

    // Blend terms (max 6):
    // 1. Up to 2 matching recent searches
    // 2. Up to 2 local prefix completions
    // 3. Remote Apple Music terms
    // 4. Remaining local terms
    let mut terms = Vec::with_capacity(MAX_SUGGESTION_TERMS);
    let mut seen_terms: HashSet<String> = HashSet::new();
    let push_term = |out: &mut Vec<String>, seen: &mut HashSet<String>, term: &str| {
        if out.len() >= MAX_SUGGESTION_TERMS {
            return;
        }
        let trimmed = term.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = normalize_query(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    };

    let mut recent_added = 0usize;
    for term in &local.terms {
        if recent_added >= 2 {
            break;
        }
        if is_recent(term) {
            let before = terms.len();
            push_term(&mut terms, &mut seen_terms, term);
            if terms.len() > before {
                recent_added += 1;
            }
        }
    }

    let mut local_prefix_added = 0usize;
    for term in &local.terms {
        if local_prefix_added >= 2 {
            break;
        }
        if is_prefix(term) && !is_recent(term) {
            let before = terms.len();
            push_term(&mut terms, &mut seen_terms, term);
            if terms.len() > before {
                local_prefix_added += 1;
            }
        }
    }

    if let Some(remote) = remote {
        for term in &remote.terms {
            push_term(&mut terms, &mut seen_terms, term);
        }
    }
    for term in &local.terms {
        push_term(&mut terms, &mut seen_terms, term);
    }

    // Blend top results (max 5):
    // 1. Anchor up to 2 top local library hits (upgrading missing artwork from matching remote hit)
    // 2. Remote top hits (deduplicated by kind+id and kind+normalized title/subtitle)
    // 3. Remaining local hits
    let mut top = Vec::with_capacity(MAX_SUGGESTION_TOP);
    let mut seen_ids: HashSet<(&'static str, String)> = HashSet::new();
    let mut seen_keys: HashSet<(&'static str, String)> = HashSet::new();

    let push_item = |out: &mut Vec<Item>,
                     ids: &mut HashSet<(&'static str, String)>,
                     keys: &mut HashSet<(&'static str, String)>,
                     item: &Item| {
        if out.len() >= MAX_SUGGESTION_TOP {
            return;
        }
        let id_key = (item_kind_tag(item), item.id().to_string());
        let dk = item_dedupe_key(item);
        if ids.contains(&id_key) || (!dk.1.is_empty() && keys.contains(&dk)) {
            return;
        }
        ids.insert(id_key);
        if !dk.1.is_empty() {
            keys.insert(dk);
        }
        out.push(item.clone());
    };

    for item in local.top.iter().take(2) {
        let chosen = if item.artwork().is_none()
            && let Some(remote_list) = remote
            && let Some(matched) = remote_list.top.iter().find(|r| {
                (item_kind_tag(r) == item_kind_tag(item) && r.id() == item.id())
                    || item_dedupe_key(r) == item_dedupe_key(item)
            })
            && matched.artwork().is_some()
        {
            matched
        } else {
            item
        };
        push_item(&mut top, &mut seen_ids, &mut seen_keys, chosen);
    }

    if let Some(remote) = remote {
        for item in &remote.top {
            push_item(&mut top, &mut seen_ids, &mut seen_keys, item);
        }
    }

    for item in local.top.iter().skip(2) {
        push_item(&mut top, &mut seen_ids, &mut seen_keys, item);
    }

    SearchSuggestions { terms, top }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(id: &str, title: &str, artist: &str, album: &str, genre: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genre: Some(genre.into()),
            duration_ms: 200_000,
            ..Track::default()
        }
    }

    #[test]
    fn persisted_store_round_trips_prunes_old_entries_and_enforces_0600_permissions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("lyra");
        let path = dir.join("recent-plays.json");
        let base_time = 1_750_000_000u64;

        let mut rec = Recommender::load_from_at(path.clone(), base_time);
        // Push an entry that will be older than 7 days on reload.
        rec.record_outcome_at(
            &mk_track("old", "Old Song", "Old Artist", "Old Album", "Rock"),
            200_000,
            false,
            false,
            base_time - RECENT_PLAY_TTL_SECS - 60,
        );
        // Push > MAX_RECENT_PLAYS fresh entries to exercise ring-buffer bounding.
        for i in 0..(MAX_RECENT_PLAYS + 25) {
            rec.record_outcome_at(
                &mk_track(
                    &format!("t-{i}"),
                    &format!("Song {i}"),
                    &format!("Artist {}", i % 10),
                    "Album",
                    "Electronic",
                ),
                180_000,
                false,
                false,
                base_time + i as u64,
            );
        }
        rec.save().unwrap();

        // Atomic write must leave no temporary files behind.
        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec!["recent-plays.json".to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "state dir must be 0700");
            assert_eq!(file_mode, 0o600, "recent-plays.json must be 0600");
        }

        // Reloading prunes expired entries and keeps the latest MAX_RECENT_PLAYS entries.
        let reloaded = Recommender::load_from_at(path, base_time + 600);
        assert_eq!(reloaded.recent_plays().len(), MAX_RECENT_PLAYS);
        assert!(!reloaded.recent_plays().iter().any(|p| p.track_id == "old"));
        assert!(
            reloaded
                .recent_plays()
                .back()
                .is_some_and(|p| p.track_id == format!("t-{}", MAX_RECENT_PLAYS + 24))
        );
        assert!(reloaded.artist_affinity_score("Artist 0") > 0.0);
        assert!(reloaded.genre_affinity_score("Electronic") > 0.0);
    }

    #[test]
    fn dedupes_exact_and_normalized_deluxe_single_and_relaxes_when_all_heard() {
        let now = 1_750_000_000u64;
        let mut rec = Recommender::in_memory();

        let heard = mk_track(
            "heard-1",
            "Midnight Signal",
            "Neon Tides",
            "Arcade",
            "Electronic",
        );
        rec.record_outcome_at(&heard, 200_000, false, false, now - 3600);

        let deluxe_dup = mk_track(
            "heard-deluxe",
            "Midnight Signal (Deluxe Edition)",
            "Neon Tides",
            "Arcade (Deluxe)",
            "Electronic",
        );
        let single_dup = mk_track(
            "fresh-single",
            "Starlight - Single",
            "Kairo",
            "Starlight - Single",
            "Electronic",
        );
        let studio = mk_track("fresh-studio", "Starlight", "Kairo", "Velvet", "Electronic");
        let remaster_dup = mk_track(
            "fresh-remaster",
            "Starlight (2024 Remaster)",
            "Kairo feat. Guest",
            "Velvet",
            "Electronic",
        );
        let another = mk_track("fresh-2", "Drift", "Sable", "Afterglow", "Electronic");

        let ctx = RankContext {
            now_unix_secs: now,
            recent_cooldown_secs: DEFAULT_RECENT_COOLDOWN_SECS,
            ..RankContext::default()
        };

        let ranked = rec.rank_candidates(
            vec![
                heard.clone(),
                deluxe_dup.clone(),
                single_dup,
                studio.clone(),
                remaster_dup,
                another.clone(),
            ],
            &ctx,
        );

        let ids: Vec<&str> = ranked.iter().map(|t| t.id.as_str()).collect();
        // Recently heard exact track AND its deluxe copy are suppressed.
        assert!(!ids.contains(&"heard-1"), "{ids:?}");
        assert!(!ids.contains(&"heard-deluxe"), "{ids:?}");
        // Single/studio/remaster copies of Starlight collapse into a single pick.
        let starlight_count = ranked
            .iter()
            .filter(|t| normalize_title(&t.title) == "starlight")
            .count();
        assert_eq!(starlight_count, 1, "deluxe/single/remaster must dedupe");
        assert!(ids.contains(&"fresh-2"));
        assert_eq!(ranked.len(), 2);

        // Graceful relaxation: when ALL candidates were recently heard, return them instead of empty.
        let relaxed = rec.rank_candidates(vec![heard, deluxe_dup], &ctx);
        assert_eq!(
            relaxed.len(),
            1,
            "still deduped by normalized title+artist, but relaxed instead of empty"
        );
    }

    #[test]
    fn artist_and_album_diversity_spacing_prevents_consecutive_repeats() {
        let candidates = vec![
            mk_track("a1", "One", "Alpha", "Alb A1", "Pop"),
            mk_track("a2", "Two", "Alpha", "Alb A1", "Pop"),
            mk_track("a3", "Three", "Alpha", "Alb A2", "Pop"),
            mk_track("b1", "Four", "Beta", "Alb B1", "Pop"),
            mk_track("b2", "Five", "Beta", "Alb B1", "Pop"),
            mk_track("c1", "Six", "Gamma", "Alb C1", "Pop"),
            mk_track("c2", "Seven", "Gamma", "Alb C2", "Pop"),
            mk_track("d1", "Eight", "Delta", "Alb D1", "Pop"),
            mk_track("d2", "Nine", "Delta", "Alb D1", "Pop"),
        ];
        let ctx = RankContext {
            current_artist_key: Some(normalize_artist("Alpha")),
            current_album_key: Some(album_key("Alb A1", "Alpha")),
            ..RankContext::default()
        };
        let ranked = rank_candidates(candidates, &ctx);
        assert_eq!(ranked.len(), 9);
        // First pick avoids immediately repeating the currently playing artist "Alpha".
        assert_ne!(normalize_artist(&ranked[0].artist), "alpha");
        // No two consecutive tracks share an artist or an album.
        for pair in ranked.windows(2) {
            assert_ne!(
                normalize_artist(&pair[0].artist),
                normalize_artist(&pair[1].artist),
                "consecutive same-artist tracks: {} -> {}",
                pair[0].artist,
                pair[1].artist
            );
            assert_ne!(
                album_key(&pair[0].album, &pair[0].artist),
                album_key(&pair[1].album, &pair[1].artist),
                "back-to-back same-album tracks: {} -> {}",
                pair[0].album,
                pair[1].album
            );
        }
        // With 4 distinct artists (even skewed 3/2/2/2), repeats stay spaced by >= 2 positions.
        let mut last_seen: HashMap<String, usize> = HashMap::new();
        for (i, tr) in ranked.iter().enumerate() {
            let ak = normalize_artist(&tr.artist);
            if let Some(prev) = last_seen.insert(ak.clone(), i) {
                assert!(
                    i - prev >= 2,
                    "artist {ak} repeated too soon at {prev} and {i}"
                );
            }
        }

        // Balanced 4-artist pool guarantees a gap of >= 3 tracks between same-artist picks.
        let balanced = vec![
            mk_track("ba1", "One", "Alpha", "Alb A1", "Pop"),
            mk_track("ba2", "Two", "Alpha", "Alb A2", "Pop"),
            mk_track("bb1", "Three", "Beta", "Alb B1", "Pop"),
            mk_track("bb2", "Four", "Beta", "Alb B2", "Pop"),
            mk_track("bc1", "Five", "Gamma", "Alb C1", "Pop"),
            mk_track("bc2", "Six", "Gamma", "Alb C2", "Pop"),
            mk_track("bd1", "Seven", "Delta", "Alb D1", "Pop"),
            mk_track("bd2", "Eight", "Delta", "Alb D2", "Pop"),
        ];
        let ranked_balanced = rank_candidates(balanced, &RankContext::default());
        let mut last_bal: HashMap<String, usize> = HashMap::new();
        for (i, tr) in ranked_balanced.iter().enumerate() {
            let ak = normalize_artist(&tr.artist);
            if let Some(prev) = last_bal.insert(ak.clone(), i) {
                assert!(
                    i - prev >= 4,
                    "expected >= 3 tracks between {ak} picks, got {prev} and {i}"
                );
            }
        }
    }

    #[test]
    fn fast_skip_penalizes_affinity_and_triggers_reseed_after_two_autoplay_skips() {
        let now = 1_750_000_000u64;
        let mut rec = Recommender::in_memory();

        let loved = mk_track(
            "fav-1",
            "Golden Hour",
            "Aurelie Vance",
            "Gardens",
            "Ambient",
        );
        rec.note_explicit_play(&loved);
        rec.record_outcome_at(&loved, 195_000, false, false, now);
        assert!(rec.artist_affinity_score("Aurelie Vance") > 0.0);
        assert!(!rec.should_reseed());

        // Fast skip 1 of AutoPlay suggestion (< 30s).
        let bad1 = mk_track("ap-1", "Noise 1", "Loud Band", "Vol 1", "Metal");
        assert_eq!(
            rec.record_outcome_at(&bad1, 8_000, true, true, now + 10),
            PlayOutcome::FastSkip
        );
        assert!(rec.artist_affinity_score("Loud Band") < 0.0);
        assert!(rec.is_artist_in_cooldown("Loud Band", now + 60));
        assert!(!rec.should_reseed());

        // Fast skip 2 of AutoPlay suggestion (< 25% of 200s = 50s -> 40s is fast skip).
        let bad2 = mk_track("ap-2", "Noise 2", "Loud Band", "Vol 2", "Metal");
        assert_eq!(
            rec.record_outcome_at(&bad2, 40_000, true, true, now + 50),
            PlayOutcome::FastSkip
        );
        assert!(rec.should_reseed());

        // Re-seeding returns the positive seed (rotated away from the skipped artist) and clears streak.
        let (seed_ids, _) = rec.consume_reseed();
        assert_eq!(seed_ids, vec!["fav-1".to_string()]);
        assert!(!rec.should_reseed());
        assert!(rec.avoid_artists().contains("loud band"));

        // Ranking candidates suppresses/penalizes the skipped artist in favor of fresh ones.
        let good = mk_track("good-1", "Quiet", "Fjord Signal", "Wires", "Ambient");
        let more_loud = mk_track("ap-3", "Noise 3", "Loud Band", "Vol 3", "Metal");
        let ctx = RankContext {
            now_unix_secs: now + 60,
            ..RankContext::default()
        };
        let ranked = rec.rank_candidates(vec![more_loud, good], &ctx);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, "good-1");
    }

    #[test]
    fn local_search_suggestions_rank_prefix_word_substring_and_boost_recent_and_favorites() {
        let mut rec = Recommender::in_memory();
        let fav_song = mk_track("s-fav", "Neon Rain", "Kairo", "Velvet", "Electronic");
        let recent_song = mk_track("s-rec", "City Neon", "Sable", "Afterglow", "Electronic");
        let sub_song = mk_track("s-sub", "Pheonix", "Oto", "Soft", "Electronic");
        rec.record_outcome_at(&recent_song, 200_000, false, false, 1_750_000_000);

        let artists = vec![
            Artist {
                id: "ar-1".into(),
                name: "Neon Tides".into(),
                ..Artist::default()
            },
            Artist {
                id: "ar-2".into(),
                name: "The Neon Syndicate".into(),
                ..Artist::default()
            },
            Artist {
                id: "ar-3".into(),
                name: "Stereoneon".into(),
                ..Artist::default()
            },
        ];
        let albums = vec![Album {
            id: "al-1".into(),
            title: "Neon Dreams".into(),
            artist: "Neon Tides".into(),
            ..Album::default()
        }];
        let playlists = vec![Playlist {
            id: "pl-1".into(),
            title: "Neon Night Drive".into(),
            curator: "You".into(),
            ..Playlist::default()
        }];
        let songs = vec![fav_song, recent_song, sub_song];
        let recent_searches = vec!["neon tides".into(), "midnight neon".into()];
        let favorites: HashSet<String> = ["s-fav".to_string()].into_iter().collect();

        let sources = LocalSearchSources {
            songs: &songs,
            albums: &albums,
            artists: &artists,
            playlists: &playlists,
            recent_searches: &recent_searches,
            favorites: &favorites,
        };

        let sug = local_suggestions("neon", &sources, &rec);
        assert!(!sug.terms.is_empty());
        // Recent prefix search "neon tides" ranks #1 (prefix + recent boost) and is deduped against "Neon Tides".
        assert!(
            sug.terms[0].eq_ignore_ascii_case("neon tides"),
            "{:?}",
            sug.terms
        );
        assert_eq!(
            sug.terms
                .iter()
                .filter(|t| t.eq_ignore_ascii_case("neon tides"))
                .count(),
            1,
            "terms must be case-insensitively deduplicated"
        );

        // Prefix matches precede word-boundary matches, which precede substring matches.
        let tier_sources = LocalSearchSources {
            songs: &[],
            albums: &[],
            artists: &[
                Artist {
                    id: "sub".into(),
                    name: "Stereoneon".into(),
                    ..Artist::default()
                },
                Artist {
                    id: "word".into(),
                    name: "The Neon Band".into(),
                    ..Artist::default()
                },
                Artist {
                    id: "pref".into(),
                    name: "Neon Future".into(),
                    ..Artist::default()
                },
            ],
            playlists: &[],
            recent_searches: &[],
            favorites: &HashSet::new(),
        };
        let tiered = local_suggestions("neon", &tier_sources, &Recommender::in_memory());
        let pos_prefix = tiered
            .terms
            .iter()
            .position(|t| t == "Neon Future")
            .expect("prefix match");
        let pos_word = tiered
            .terms
            .iter()
            .position(|t| t == "The Neon Band")
            .expect("word-boundary match");
        let pos_sub = tiered
            .terms
            .iter()
            .position(|t| t == "Stereoneon")
            .expect("substring match");
        assert!(
            pos_prefix < pos_word && pos_word < pos_sub,
            "expected prefix ({pos_prefix}) < word ({pos_word}) < substring ({pos_sub}): {:?}",
            tiered.terms
        );

        // Favorite prefix song appears in top items ahead of word-boundary/substring hits.
        assert!(sug.top.iter().any(|it| it.id() == "s-fav"));
        assert!(sug.top.iter().any(|it| it.id() == "ar-1"));
        let fav_idx = sug.top.iter().position(|it| it.id() == "s-fav").unwrap();
        let word_idx = sug.top.iter().position(|it| it.id() == "s-rec").unwrap();
        assert!(
            fav_idx < word_idx,
            "prefix favorite must rank above word-boundary song"
        );
    }

    #[test]
    fn blend_suggestions_merges_and_deduplicates_local_and_remote_without_flicker() {
        let local = SearchSuggestions {
            terms: vec!["Neon Tides".into(), "Neon Rain".into(), "City Neon".into()],
            top: vec![
                Item::Artist(Artist {
                    id: "ar-1".into(),
                    name: "Neon Tides".into(),
                    ..Artist::default()
                }),
                Item::Track(mk_track("s-1", "Neon Rain", "Neon Tides", "Arcade", "Pop")),
            ],
        };
        let remote = SearchSuggestions {
            terms: vec![
                "neon tides".into(),
                "Neon Trees".into(),
                "Neon Genesis".into(),
            ],
            top: vec![
                Item::Artist(Artist {
                    id: "ar-1".into(),
                    name: "Neon Tides".into(),
                    ..Artist::default()
                }),
                Item::Artist(Artist {
                    id: "ar-remote".into(),
                    name: "Neon Trees".into(),
                    ..Artist::default()
                }),
            ],
        };
        let recent = vec!["Neon Tides".into()];

        let local_only = blend_suggestions("ne", &local, None, &recent);
        let blended = blend_suggestions("ne", &local, Some(&remote), &recent);

        // Top local entries remain anchored at the same indices when remote arrives.
        assert_eq!(local_only.terms[0], blended.terms[0]);
        assert_eq!(local_only.terms[1], blended.terms[1]);
        assert_eq!(local_only.top[0].id(), blended.top[0].id());
        assert_eq!(local_only.top[1].id(), blended.top[1].id());

        // Remote terms & hits are appended and deduplicated.
        assert!(blended.terms.iter().any(|t| t == "Neon Trees"));
        assert!(blended.terms.iter().any(|t| t == "Neon Genesis"));
        assert_eq!(
            blended
                .terms
                .iter()
                .filter(|t| t.eq_ignore_ascii_case("neon tides"))
                .count(),
            1
        );
        assert!(blended.top.iter().any(|it| it.id() == "ar-remote"));
        assert_eq!(blended.top.iter().filter(|it| it.id() == "ar-1").count(), 1);
    }

    #[test]
    fn normalization_uses_word_boundaries_and_corrupt_recent_plays_backs_up() {
        assert_eq!(normalize_title("Show - Episode 1"), "show episode 1");
        assert_eq!(normalize_title("Show - Episode 2"), "show episode 2");
        assert_eq!(normalize_title("Theme - EP"), "theme");
        assert_eq!(
            normalize_title("Nocturne (Left Hand)"),
            "nocturne left hand"
        );
        assert_eq!(normalize_title("Act I (Monologue)"), "act i monologue");
        assert_eq!(normalize_title("Act I (Mono)"), "act i");
        assert_eq!(normalize_title("Starlight (2023 Remastered)"), "starlight");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent-plays.json");
        let corrupt = b"{corrupt recent plays";
        std::fs::write(&path, corrupt).unwrap();

        let rec = Recommender::load_from_at(path.clone(), 1_767_225_600);
        assert!(rec.recent_plays().is_empty());
        let bak = dir.path().join("recent-plays.json.bak");
        assert!(
            bak.exists(),
            "corrupt recent-plays.json must back up to .bak"
        );
        assert_eq!(std::fs::read(&bak).unwrap(), corrupt);
    }
}
