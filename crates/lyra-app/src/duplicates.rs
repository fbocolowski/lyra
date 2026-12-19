//! Pure, deterministic duplicate track detection, audio quality ranking, and
//! private persistence for hidden Library Songs duplicates.
//!
//! Hidden library duplicate identifiers are persisted to
//! `~/.local/state/lyra/hidden-duplicates.json` using owner-only (`0700` dir / `0600` file)
//! atomic `O_EXCL` temp-file + rename writes. Mock, headless, and unit-test runs use either
//! an explicit temporary path or in-memory mode so they never touch user state.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use lyra_core::{Availability, Track};
use serde::{Deserialize, Serialize};

/// Maximum duration difference (in milliseconds) for two fuzzily matched tracks
/// to be grouped as the same recording.
pub const DURATION_TOLERANCE_MS: u64 = 5_000;

const HIDDEN_STORE_VERSION: u32 = 1;
const HIDDEN_FILE_NAME: &str = "hidden-duplicates.json";

static HIDDEN_WRITE_LOCK: Mutex<()> = Mutex::new(());
static HIDDEN_WRITE_GEN: AtomicU64 = AtomicU64::new(0);

// ── Core types ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuplicateMode {
    #[default]
    ExactAndFuzzy,
    ExactOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    ExactId,
    FuzzyMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DuplicateSource {
    Playlist {
        id: String,
        title: String,
        is_library: bool,
    },
    LibrarySongs,
}

impl DuplicateSource {
    pub fn label(&self) -> &str {
        match self {
            DuplicateSource::Playlist { title, .. } => {
                let trimmed = title.trim();
                if trimmed.is_empty() {
                    "Playlist"
                } else {
                    trimmed
                }
            }
            DuplicateSource::LibrarySongs => "Library Songs",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateEntry {
    pub index: usize,
    pub track: Track,
    pub quality_score: i32,
    pub keep: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateGroup {
    pub key: String,
    pub kind: MatchKind,
    pub entries: Vec<DuplicateEntry>,
}

impl DuplicateGroup {
    pub fn kept_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.keep).count()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateReport {
    pub source: DuplicateSource,
    pub mode: DuplicateMode,
    pub total_tracks: usize,
    pub groups: Vec<DuplicateGroup>,
}

impl DuplicateReport {
    /// Total number of duplicate copies currently marked for removal (`!keep`).
    pub fn redundant_count(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|group| group.entries.iter())
            .filter(|entry| !entry.keep)
            .count()
    }

    /// Indices into the original track list to retain, preserving exact original order.
    pub fn kept_track_indices(&self, total_tracks: usize) -> Vec<usize> {
        let mut removed = vec![false; total_tracks];
        for group in &self.groups {
            for entry in &group.entries {
                if !entry.keep && entry.index < total_tracks {
                    removed[entry.index] = true;
                }
            }
        }
        (0..total_tracks).filter(|&i| !removed[i]).collect()
    }

    /// Toggles `keep` on a single entry inside `group_idx`.
    pub fn toggle_entry(&mut self, group_idx: usize, entry_idx: usize) -> bool {
        let Some(entry) = self
            .groups
            .get_mut(group_idx)
            .and_then(|group| group.entries.get_mut(entry_idx))
        else {
            return false;
        };
        entry.keep = !entry.keep;
        true
    }

    /// Resets every group to keep only the highest-ranked copy (earliest index breaks ties).
    pub fn select_recommended(&mut self) {
        for group in &mut self.groups {
            select_group_recommended(&mut group.entries);
        }
    }
}

fn select_group_recommended(entries: &mut [DuplicateEntry]) {
    let best = entries
        .iter()
        .enumerate()
        .min_by_key(|(_, entry)| (Reverse(entry.quality_score), entry.index))
        .map(|(i, _)| i);
    for (i, entry) in entries.iter_mut().enumerate() {
        entry.keep = Some(i) == best;
    }
}

// ── Diacritic folding & metadata normalization ───────────────────────────────

const EDITION_KEYWORDS: &[&str] = &[
    "remaster",
    "deluxe",
    "explicit",
    "clean",
    "single",
    "radio edit",
    "radio version",
    "radio mix",
    "album version",
    "original version",
    "original mix",
    "bonus",
    "edition",
    "anniversary",
    "expanded",
    "standard",
    "digital",
    "mono",
    "stereo",
    "mastered",
    "feat.",
    "feat ",
    "ft.",
    "ft ",
    "featuring",
];

const DASH_EDITION_KEYWORDS: &[&str] = &[
    "remaster",
    "deluxe",
    "explicit",
    "clean",
    "single",
    "ep",
    "radio edit",
    "radio version",
    "album version",
    "bonus",
    "edition",
    "anniversary",
    "expanded",
    "mono",
    "stereo",
    "mastered",
];

/// Recording variants that represent genuinely different performances/mixes
/// and must NOT be stripped as edition noise.
const RECORDING_VARIANT_KEYWORDS: &[&str] = &[
    "live",
    "acoustic",
    "remix",
    "instrumental",
    "demo",
    "unplugged",
    "karaoke",
    "a cappella",
    "acappella",
    "cover",
    "reprise",
    "extended",
    "club mix",
    "dub",
    "orchestral",
    "stripped",
    "sped up",
    "slowed",
];

const FEATURE_MARKERS: &[&str] = &[
    " feat. ",
    " feat ",
    " ft. ",
    " ft ",
    " featuring ",
    " (feat.",
    " (ft.",
    " (featuring",
    " [feat.",
    " [ft.",
    " [featuring",
    ", feat.",
    ", ft.",
    ", featuring",
];

const COMPILATION_HINTS: &[&str] = &[
    "greatest hits",
    "best of",
    "anthology",
    "essential",
    "collection",
    "compilation",
    "various artists",
    "now that's what i call",
    "now thats what i call",
    " - single",
    "(single)",
    "[single]",
];

fn fold_latin(c: char) -> Option<&'static str> {
    Some(match c {
        'Æ' | 'æ' => "ae",
        'Œ' | 'œ' => "oe",
        'ß' => "ss",
        'À'..='Å' | 'à'..='å' | 'Ā'..='ą' => "a",
        'Ç' | 'ç' | 'Ć'..='č' => "c",
        'Ð' | 'ð' | 'Ď'..='đ' => "d",
        'È'..='Ë' | 'è'..='ë' | 'Ē'..='ě' => "e",
        'Ĝ'..='ģ' => "g",
        'Ĥ'..='ħ' => "h",
        'Ì'..='Ï' | 'ì'..='ï' | 'Ĩ'..='ı' => "i",
        'Ĵ' | 'ĵ' => "j",
        'Ķ' | 'ķ' => "k",
        'Ĺ'..='ł' => "l",
        'Ñ' | 'ñ' | 'Ń'..='ň' => "n",
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' | 'Ō'..='ő' => "o",
        'Ŕ'..='ř' => "r",
        'Ś'..='š' => "s",
        'Þ' | 'þ' | 'Ţ'..='ŧ' => "t",
        'Ù'..='Ü' | 'ù'..='ü' | 'Ũ'..='ų' => "u",
        'Ŵ' | 'ŵ' => "w",
        'Ý' | 'Ÿ' | 'ý' | 'ÿ' | 'Ŷ' | 'ŷ' => "y",
        'Ź'..='ž' => "z",
        _ => return None,
    })
}

/// Lowercases and folds Latin diacritics / combining marks to ASCII.
pub fn fold_diacritics(input: &str) -> String {
    if input.is_ascii() {
        return input.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        if let Some(folded) = fold_latin(ch) {
            out.push_str(folded);
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

fn contains_word_or_phrase(haystack: &str, keyword: &str) -> bool {
    if keyword.ends_with(' ') || keyword.ends_with('.') || keyword.contains(' ') {
        return haystack.contains(keyword);
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(keyword) {
        let abs = start + rel;
        let end = abs + keyword.len();
        let before_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = end;
    }
    false
}

fn contains_any_edition(haystack: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| haystack.contains(kw))
}

fn contains_recording_variant(haystack: &str) -> bool {
    RECORDING_VARIANT_KEYWORDS
        .iter()
        .any(|kw| contains_word_or_phrase(haystack, kw))
}

fn strip_edition_groups(folded: &str) -> String {
    let mut out = String::with_capacity(folded.len());
    let bytes = folded.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let close = match bytes[i] {
            b'(' => Some(')'),
            b'[' => Some(']'),
            _ => None,
        };
        if let Some(close_char) = close
            && let Some(rel_end) = folded[i + 1..].find(close_char)
        {
            let inner = folded[i + 1..i + 1 + rel_end].trim();
            if contains_any_edition(inner, EDITION_KEYWORDS) && !contains_recording_variant(inner) {
                i += rel_end + 2;
                continue;
            }
        }
        let ch = folded[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_edition_dash_suffixes(mut s: &str) -> &str {
    loop {
        let mut stripped = false;
        for sep in [" - ", " — ", " – "] {
            if let Some((head, tail)) = s.rsplit_once(sep) {
                let head_trimmed = head.trim();
                let tail_trimmed = tail.trim();
                if !head_trimmed.is_empty()
                    && contains_any_edition(tail_trimmed, DASH_EDITION_KEYWORDS)
                    && !contains_recording_variant(tail_trimmed)
                {
                    s = head_trimmed;
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            return s;
        }
    }
}

fn strip_feature_suffix(s: &str) -> &str {
    let mut primary = s;
    for marker in FEATURE_MARKERS {
        if let Some((head, _)) = primary.split_once(marker)
            && !head.trim().is_empty()
        {
            primary = head.trim();
        }
    }
    primary
}

fn collapse_alnum(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if matches!(ch, '\'' | '\u{2019}' | '\u{2018}' | '`') {
            continue;
        }
        if ch == '&' {
            if !prev_space {
                out.push(' ');
            }
            out.push_str("and");
            out.push(' ');
            prev_space = true;
            continue;
        }
        if ch.is_alphanumeric() {
            out.push(ch);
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

/// Normalizes a song title: lowercase, diacritic-folded, strips parenthetical/bracketed
/// and dash edition noise (`(Remastered)`, `[Deluxe]`, `[Explicit]`, `(Single Version)`,
/// `(Radio Edit)`, `(feat. ...)`, `- Remastered`, `- Single`), and collapses punctuation.
pub fn normalize_title(title: &str) -> String {
    let folded = fold_diacritics(title.trim());
    if folded.is_empty() {
        return String::new();
    }
    let no_groups = strip_edition_groups(&folded);
    let no_dash = strip_edition_dash_suffixes(no_groups.trim());
    let no_feat = strip_feature_suffix(no_dash);
    let cleaned = collapse_alnum(no_feat);
    if cleaned.is_empty() {
        collapse_alnum(&folded)
    } else {
        cleaned
    }
}

/// Normalizes an artist name: lowercase, diacritic-folded, strips trailing featured credits
/// and leading `"The "`, and collapses punctuation/whitespace.
pub fn normalize_artist(artist: &str) -> String {
    let folded = fold_diacritics(artist.trim());
    if folded.is_empty() {
        return String::new();
    }
    let primary = strip_feature_suffix(&folded);
    let collapsed = collapse_alnum(primary);
    if let Some(rest) = collapsed.strip_prefix("the ")
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    collapsed
}

fn is_compilation_or_single_album(album: &str) -> bool {
    let folded = fold_diacritics(album.trim());
    COMPILATION_HINTS.iter().any(|hint| folded.contains(hint))
}

// ── Quality ranking ──────────────────────────────────────────────────────────

/// Computes a deterministic quality score so the best copy in each duplicate group
/// is automatically selected to keep.
///
/// Ranking hierarchy (each tier strictly dominates all lower tiers):
/// 1. Playable (`Available`) > `Unreleased` > `Unavailable`.
/// 2. Audio quality tier: `Dolby Atmos` / `Hi-Res Lossless` > `Lossless` > standard AAC.
/// 3. Non-music-video > music video.
/// 4. In-library copy > catalog-only copy.
/// 5. Explicit > clean.
/// 6. Standard studio album > compilation / greatest-hits / single > blank album.
pub fn quality_score(track: &Track) -> i32 {
    let playability = match track.availability {
        Availability::Available => 1000,
        Availability::Unreleased => 100,
        Availability::Unavailable => 0,
    };
    let audio = match (
        track.traits.hi_res_lossless,
        track.traits.atmos,
        track.traits.lossless,
    ) {
        (true, true, _) => 320,
        (false, true, true) => 310,
        (true, false, _) => 300,
        (false, true, false) => 280,
        (false, false, true) => 200,
        (false, false, false) => 100,
    };
    let non_video = if track.is_music_video { 0 } else { 40 };
    let library = if track.in_library { 20 } else { 0 };
    let explicit = if track.explicit { 10 } else { 0 };
    let album = if track.album.trim().is_empty() {
        0
    } else if is_compilation_or_single_album(&track.album) {
        2
    } else {
        8
    };
    playability + audio + non_video + library + explicit + album
}

// ── Duplicate scanning ───────────────────────────────────────────────────────

struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

/// Scans `tracks` for duplicate songs according to `mode` and auto-picks the
/// highest-quality copy to keep in every group.
pub fn scan_duplicates(
    source: DuplicateSource,
    tracks: &[Track],
    mode: DuplicateMode,
) -> DuplicateReport {
    let total_tracks = tracks.len();
    if total_tracks < 2 {
        return DuplicateReport {
            source,
            mode,
            total_tracks,
            groups: Vec::new(),
        };
    }

    let mut dsu = DisjointSet::new(total_tracks);

    // Pass 1: Exact ID matching.
    let mut first_by_id: HashMap<&str, usize> = HashMap::with_capacity(total_tracks);
    for (idx, track) in tracks.iter().enumerate() {
        let id = track.id.trim();
        if id.is_empty() {
            continue;
        }
        if let Some(&first) = first_by_id.get(id) {
            dsu.union(first, idx);
        } else {
            first_by_id.insert(id, idx);
        }
    }

    // Pass 2: Fuzzy metadata matching (normalized title + artist + duration tolerance).
    let mut norm_keys: Vec<Option<(String, String)>> = Vec::new();
    if mode == DuplicateMode::ExactAndFuzzy {
        norm_keys.reserve(total_tracks);
        let mut buckets: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for (idx, track) in tracks.iter().enumerate() {
            let title = normalize_title(&track.title);
            let artist = normalize_artist(&track.artist);
            if title.is_empty() || artist.is_empty() {
                norm_keys.push(None);
                continue;
            }
            buckets
                .entry((title.clone(), artist.clone()))
                .or_default()
                .push(idx);
            norm_keys.push(Some((title, artist)));
        }

        for indices in buckets.values() {
            if indices.len() < 2 {
                continue;
            }
            // Cluster non-zero durations first so a 0 ms entry never transitively
            // bridges two genuinely different recordings (e.g. 3 min vs 8 min).
            let mut clusters: Vec<(Option<u64>, Vec<usize>)> = Vec::new();
            let mut zero_indices = Vec::new();
            for &idx in indices {
                let dur = tracks[idx].duration_ms;
                if dur == 0 {
                    zero_indices.push(idx);
                    continue;
                }
                if let Some((_, members)) = clusters.iter_mut().find(|(ref_dur, _)| {
                    ref_dur.is_some_and(|d| d.abs_diff(dur) <= DURATION_TOLERANCE_MS)
                }) {
                    members.push(idx);
                } else {
                    clusters.push((Some(dur), vec![idx]));
                }
            }
            if !zero_indices.is_empty() {
                if let Some((_, first_members)) = clusters.first_mut() {
                    first_members.extend(zero_indices);
                } else {
                    clusters.push((None, zero_indices));
                }
            }
            for (_, members) in clusters {
                if let Some((&first, rest)) = members.split_first() {
                    for &other in rest {
                        dsu.union(first, other);
                    }
                }
            }
        }
    }

    // Collect connected components with >= 2 tracks.
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..total_tracks {
        let root = dsu.find(idx);
        components.entry(root).or_default().push(idx);
    }

    let mut groups = Vec::new();
    for (_, mut indices) in components {
        if indices.len() < 2 {
            continue;
        }
        indices.sort_unstable();

        let first_id = tracks[indices[0]].id.trim();
        let all_same_id =
            !first_id.is_empty() && indices.iter().all(|&idx| tracks[idx].id.trim() == first_id);

        let (kind, key) = if all_same_id {
            (MatchKind::ExactId, format!("id:{first_id}"))
        } else {
            let meta_key = indices
                .iter()
                .find_map(|&idx| norm_keys.get(idx).and_then(|k| k.as_ref()))
                .map(|(t, a)| format!("meta:{t}::{a}@{}", indices[0]))
                .unwrap_or_else(|| format!("meta:group-{}", indices[0]));
            (MatchKind::FuzzyMetadata, meta_key)
        };

        let mut entries: Vec<DuplicateEntry> = indices
            .into_iter()
            .map(|index| {
                let track = tracks[index].clone();
                let score = quality_score(&track);
                DuplicateEntry {
                    index,
                    track,
                    quality_score: score,
                    keep: false,
                }
            })
            .collect();

        entries.sort_by_key(|entry| (Reverse(entry.quality_score), entry.index));
        select_group_recommended(&mut entries);

        groups.push(DuplicateGroup { key, kind, entries });
    }

    // Deterministic order: earliest track position in the source list first.
    groups.sort_by_key(|group| {
        group
            .entries
            .iter()
            .map(|entry| entry.index)
            .min()
            .unwrap_or(usize::MAX)
    });

    DuplicateReport {
        source,
        mode,
        total_tracks,
        groups,
    }
}

// ── Hidden Library Songs persistence ─────────────────────────────────────────

/// Canonical identifier for persisting a hidden Library Song duplicate.
pub fn track_hide_key(track: &Track) -> String {
    if let Some(cloud_id) = track.cloud_id.as_deref() {
        let trimmed = cloud_id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let id = track.id.trim();
    if !id.is_empty() {
        return id.to_string();
    }
    format!(
        "meta:{}::{}::{}",
        normalize_title(&track.title),
        normalize_artist(&track.artist),
        track.duration_ms
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HiddenDuplicatesStore {
    pub version: u32,
    /// Track keys (`cloud_id` when present, otherwise catalog `id`) completely hidden.
    pub hidden_ids: BTreeSet<String>,
    /// Maximum retained copies for keys where at least one copy with the exact same key
    /// is kept (e.g. two identical catalog-ID rows with no distinct `cloud_id`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub max_copies: BTreeMap<String, usize>,
}

impl Default for HiddenDuplicatesStore {
    fn default() -> Self {
        Self {
            version: HIDDEN_STORE_VERSION,
            hidden_ids: BTreeSet::new(),
            max_copies: BTreeMap::new(),
        }
    }
}

/// Default on-disk store path: `~/.local/state/lyra/hidden-duplicates.json`.
pub fn default_hidden_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .map(|d| d.join("lyra").join(HIDDEN_FILE_NAME))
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
        "could not allocate unique temp file for hidden-duplicates.json",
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
pub fn write_hidden_store_atomic(path: &Path, store: &HiddenDuplicatesStore) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
    crate::account::ensure_private_dir(parent)?;
    let bytes = serde_json::to_vec(store)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let (tmp, mut file) = create_private_temp(parent, ".hidden-duplicates.json")?;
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

/// Writes a background snapshot unless a newer generation already superseded it.
pub fn write_hidden_background_snapshot(path: &Path, store: &HiddenDuplicatesStore, epoch: u64) {
    let _guard = HIDDEN_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if epoch < HIDDEN_WRITE_GEN.load(Ordering::Acquire) {
        return;
    }
    if let Err(err) = write_hidden_store_atomic(path, store) {
        log::warn!("duplicates: couldn't save hidden duplicates: {err}");
    }
}

/// Manages hidden Library Songs duplicates both in memory and on disk.
#[derive(Clone, Debug, Default)]
pub struct HiddenDuplicates {
    path: Option<PathBuf>,
    store: HiddenDuplicatesStore,
    /// Tracks hidden during this session (for instant restoration without a network reload).
    stashed: Vec<Track>,
}

impl HiddenDuplicates {
    /// Pure in-memory store (used in headless, mock, and unit tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Loads from `~/.local/state/lyra/hidden-duplicates.json`.
    pub fn load_default() -> Self {
        match default_hidden_path() {
            Some(path) => Self::load_from(path),
            None => Self::in_memory(),
        }
    }

    /// Loads from an explicit file path (and persists updates back to that path).
    pub fn load_from(path: PathBuf) -> Self {
        if let Some(dir) = path.parent() {
            tighten_existing_private(dir, &path);
        }
        let mut store = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<HiddenDuplicatesStore>(&bytes).ok())
            .unwrap_or_default();
        store.version = HIDDEN_STORE_VERSION;
        Self {
            path: Some(path),
            store,
            stashed: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.store.hidden_ids.is_empty() && self.store.max_copies.is_empty()
    }

    pub fn count(&self) -> usize {
        self.store.hidden_ids.len() + self.store.max_copies.len()
    }

    pub fn snapshot_for_save(&self) -> Option<(PathBuf, HiddenDuplicatesStore, u64)> {
        let path = self.path.clone()?;
        let epoch = HIDDEN_WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        Some((path, self.store.clone(), epoch))
    }

    /// Persists synchronously to the configured path (no-op in in-memory mode).
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let epoch = HIDDEN_WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        let _guard = HIDDEN_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if epoch < HIDDEN_WRITE_GEN.load(Ordering::Acquire) {
            return Ok(());
        }
        write_hidden_store_atomic(path, &self.store)
    }

    /// Records every `!entry.keep` entry from `report` into the hidden store.
    /// Returns the number of marked entries recorded.
    pub fn record_report_removals(&mut self, report: &DuplicateReport) -> usize {
        let mut recorded = 0usize;
        for group in &report.groups {
            let mut by_key: HashMap<String, (usize, usize)> = HashMap::new();
            for entry in &group.entries {
                let key = track_hide_key(&entry.track);
                let counts = by_key.entry(key).or_insert((0, 0));
                if entry.keep {
                    counts.0 += 1;
                } else {
                    counts.1 += 1;
                    recorded += 1;
                }
            }
            for (key, (kept, removed)) in by_key {
                if removed == 0 {
                    continue;
                }
                if kept == 0 {
                    self.store.max_copies.remove(&key);
                    self.store.hidden_ids.insert(key);
                } else if !self.store.hidden_ids.contains(&key) {
                    self.store
                        .max_copies
                        .entry(key)
                        .and_modify(|cap| *cap = (*cap).min(kept))
                        .or_insert(kept);
                }
            }
        }
        recorded
    }

    /// Stashes tracks removed directly by index so they can be restored immediately.
    pub fn stash_tracks(&mut self, tracks: impl IntoIterator<Item = Track>) {
        self.stashed.extend(tracks);
    }

    /// Filters `tracks` according to the hidden rules, stashing hidden copies in memory
    /// and returning the visible tracks in their original order.
    pub fn filter_and_stash(&mut self, tracks: Vec<Track>) -> Vec<Track> {
        if self.is_empty() {
            return tracks;
        }
        let mut visible = Vec::with_capacity(tracks.len());
        let mut seen_counts: HashMap<String, usize> = if self.store.max_copies.is_empty() {
            HashMap::new()
        } else {
            HashMap::with_capacity(self.store.max_copies.len())
        };
        let mut hidden_now = Vec::new();
        for track in tracks {
            let key = track_hide_key(&track);
            if self.store.hidden_ids.contains(&key) {
                hidden_now.push(track);
                continue;
            }
            if let Some(&cap) = self.store.max_copies.get(&key) {
                let seen = seen_counts.entry(key).or_insert(0);
                if *seen < cap {
                    *seen += 1;
                    visible.push(track);
                } else {
                    hidden_now.push(track);
                }
                continue;
            }
            visible.push(track);
        }
        if !hidden_now.is_empty() {
            self.stashed = hidden_now;
        }
        visible
    }

    /// Clears all hidden rules and returns any stashed tracks for immediate restoration.
    pub fn clear_and_take_stashed(&mut self) -> Vec<Track> {
        self.store.hidden_ids.clear();
        self.store.max_copies.clear();
        std::mem::take(&mut self.stashed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::AudioTraits;

    fn make_track(
        id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
        traits: AudioTraits,
    ) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration_ms,
            traits,
            availability: Availability::Available,
            ..Track::default()
        }
    }

    fn aac() -> AudioTraits {
        AudioTraits::default()
    }

    fn lossless() -> AudioTraits {
        AudioTraits {
            lossless: true,
            hi_res_lossless: false,
            atmos: false,
        }
    }

    fn hi_res() -> AudioTraits {
        AudioTraits {
            lossless: true,
            hi_res_lossless: true,
            atmos: false,
        }
    }

    fn atmos() -> AudioTraits {
        AudioTraits {
            lossless: false,
            hi_res_lossless: false,
            atmos: true,
        }
    }

    #[test]
    fn exact_id_detection_groups_three_or_more_copies() {
        let tracks = vec![
            make_track("100", "Signal", "Neon Tides", "Midnight", 200_000, aac()),
            make_track("200", "Halo", "Sable", "Afterglow", 210_000, lossless()),
            make_track("100", "Signal", "Neon Tides", "Midnight", 200_000, aac()),
            make_track("100", "Signal", "Neon Tides", "Midnight", 200_000, aac()),
        ];
        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &tracks,
            DuplicateMode::ExactOnly,
        );
        assert_eq!(report.total_tracks, 4);
        assert_eq!(report.groups.len(), 1);
        let group = &report.groups[0];
        assert_eq!(group.kind, MatchKind::ExactId);
        assert_eq!(group.entries.len(), 3);
        assert_eq!(report.redundant_count(), 2);
        // Earliest copy (index 0) is kept as deterministic tie-breaker.
        assert_eq!(group.entries[0].index, 0);
        assert!(group.entries[0].keep);
        assert!(!group.entries[1].keep);
        assert!(!group.entries[2].keep);
        assert_eq!(report.kept_track_indices(tracks.len()), vec![0, 1]);
    }

    #[test]
    fn fuzzy_matching_normalizes_editions_diacritics_articles_and_rejects_different_durations() {
        assert_eq!(normalize_title("Song (2023 Remaster)"), "song");
        assert_eq!(normalize_title("Song [Deluxe Edition]"), "song");
        assert_eq!(normalize_title("Song [Explicit] (Radio Edit)"), "song");
        assert_eq!(normalize_title("Song - Remastered 2015"), "song");
        assert_eq!(normalize_title("Song - Single"), "song");
        assert_eq!(normalize_title("Café Naïve (feat. Guest)"), "cafe naive");
        assert_eq!(normalize_title("Song (Live) (2023 Remaster)"), "song live");
        assert_eq!(normalize_artist("The Beatles"), "beatles");
        assert_eq!(normalize_artist("Beatles"), "beatles");
        assert_eq!(normalize_artist("Beyoncé feat. Jay-Z"), "beyonce");
        assert_eq!(normalize_artist("The Weeknd (ft. Daft Punk)"), "weeknd");

        let tracks = vec![
            // Pair 1: Remaster vs Deluxe within 3s -> fuzzy duplicate.
            make_track(
                "1",
                "Here Comes the Sun (2023 Remaster)",
                "The Beatles",
                "Abbey Road",
                185_000,
                lossless(),
            ),
            make_track(
                "2",
                "Here Comes the Sun [Deluxe]",
                "Beatles",
                "Abbey Road (Deluxe)",
                188_000,
                hi_res(),
            ),
            // Different recording: 8-minute live jam with same normalized title/artist -> NOT collapsed!
            make_track(
                "3",
                "Here Comes the Sun",
                "The Beatles",
                "Live Anthology",
                480_000,
                lossless(),
            ),
            // Pair 2: Diacritics + feature credit + 0ms unknown duration -> fuzzy duplicate.
            make_track(
                "4",
                "Café del Mar (Single Version)",
                "Beyoncé feat. Guest",
                "Standard",
                210_000,
                aac(),
            ),
            make_track(
                "5",
                "Cafe del Mar - Remastered",
                "Beyonce",
                "Greatest Hits",
                0,
                lossless(),
            ),
        ];

        let exact_only = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &tracks,
            DuplicateMode::ExactOnly,
        );
        assert!(exact_only.groups.is_empty());

        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &tracks,
            DuplicateMode::ExactAndFuzzy,
        );
        assert_eq!(report.groups.len(), 2);

        // Group 0: indices 0 & 1 (index 2 at 480s must NOT be in the group).
        let g0 = &report.groups[0];
        assert_eq!(g0.kind, MatchKind::FuzzyMetadata);
        let g0_indices: Vec<usize> = g0.entries.iter().map(|e| e.index).collect();
        assert_eq!(g0_indices, vec![1, 0]); // Hi-Res (index 1) ranked above Lossless (index 0)
        assert!(g0.entries[0].keep);
        assert!(!g0.entries[1].keep);

        // Group 1: indices 3 & 4 (Lossless beats AAC).
        let g1 = &report.groups[1];
        assert_eq!(g1.kind, MatchKind::FuzzyMetadata);
        let g1_indices: Vec<usize> = g1.entries.iter().map(|e| e.index).collect();
        assert_eq!(g1_indices, vec![4, 3]);
        assert!(g1.entries[0].keep);
        assert!(!g1.entries[1].keep);

        // Index 2 (8-minute recording) is untouched and preserved in exact original order!
        assert_eq!(report.kept_track_indices(tracks.len()), vec![1, 2, 4]);
    }

    #[test]
    fn quality_ranking_prefers_playable_then_hires_atmos_then_lossless_then_aac() {
        let mut unavailable_hires = make_track("1", "Track", "Artist", "Studio", 200_000, hi_res());
        unavailable_hires.availability = Availability::Unavailable;
        unavailable_hires.traits.atmos = true;

        let playable_aac = make_track("2", "Track", "Artist", "Studio", 200_000, aac());
        let playable_lossless = make_track("3", "Track", "Artist", "Studio", 200_000, lossless());
        let playable_atmos = make_track("4", "Track", "Artist", "Studio", 200_000, atmos());
        let playable_hires = make_track("5", "Track", "Artist", "Studio", 200_000, hi_res());

        let mut music_video = make_track("6", "Track", "Artist", "Studio", 200_000, lossless());
        music_video.is_music_video = true;

        let mut compilation =
            make_track("7", "Track", "Artist", "Greatest Hits", 200_000, lossless());
        compilation.in_library = false;

        let mut studio_in_lib = make_track("8", "Track", "Artist", "Studio", 200_000, lossless());
        studio_in_lib.in_library = true;
        studio_in_lib.explicit = true;

        assert!(quality_score(&playable_aac) > quality_score(&unavailable_hires));
        assert!(quality_score(&playable_lossless) > quality_score(&playable_aac));
        assert!(quality_score(&playable_atmos) > quality_score(&playable_lossless));
        assert!(quality_score(&playable_hires) > quality_score(&playable_lossless));
        assert!(quality_score(&playable_lossless) > quality_score(&music_video));
        assert!(quality_score(&studio_in_lib) > quality_score(&compilation));
    }

    #[test]
    fn kept_track_indices_preserves_original_order_and_toggle_and_reset_work() {
        let tracks = vec![
            make_track("a", "Alpha", "Band", "Album", 180_000, aac()),
            make_track("b", "Beta", "Band", "Album", 200_000, lossless()),
            make_track("a2", "Alpha (Remaster)", "Band", "Album", 181_000, hi_res()),
            make_track("c", "Gamma", "Band", "Album", 190_000, aac()),
            make_track("b", "Beta", "Band", "Album", 200_000, lossless()),
        ];
        let mut report = scan_duplicates(
            DuplicateSource::Playlist {
                id: "pl-1".into(),
                title: "Mix".into(),
                is_library: true,
            },
            &tracks,
            DuplicateMode::ExactAndFuzzy,
        );
        // Group 0: Alpha (keeps index 2 hi-res, removes index 0 aac)
        // Group 1: Beta (keeps index 1 earliest, removes index 4)
        assert_eq!(report.kept_track_indices(tracks.len()), vec![1, 2, 3]);
        assert_eq!(report.redundant_count(), 2);

        // Toggle entry 1 (index 0) in group 0 to Keep, and entry 0 (index 2) to Remove.
        assert!(report.toggle_entry(0, 1));
        assert!(report.toggle_entry(0, 0));
        assert_eq!(report.kept_track_indices(tracks.len()), vec![0, 1, 3]);

        // Reset to recommended restores original recommendation.
        report.select_recommended();
        assert_eq!(report.kept_track_indices(tracks.len()), vec![1, 2, 3]);
    }

    #[test]
    fn hidden_duplicates_persist_with_strict_permissions_and_filter_across_reloads() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("lyra");
        let path = dir.join(HIDDEN_FILE_NAME);

        let tracks = vec![
            make_track("10", "Signal", "Neon Tides", "Midnight", 200_000, hi_res()),
            make_track(
                "11",
                "Signal (Deluxe)",
                "Neon Tides",
                "Midnight",
                201_000,
                aac(),
            ),
            make_track("20", "Halo", "Sable", "Afterglow", 190_000, lossless()),
            make_track("20", "Halo", "Sable", "Afterglow", 190_000, lossless()),
        ];
        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &tracks,
            DuplicateMode::ExactAndFuzzy,
        );
        assert_eq!(report.redundant_count(), 2);

        let mut store = HiddenDuplicates::load_from(path.clone());
        assert!(store.is_empty());
        assert_eq!(store.record_report_removals(&report), 2);
        store.save().unwrap();

        // Atomic write must leave no temp files behind.
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![HIDDEN_FILE_NAME.to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "state directory must be 0700");
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "hidden-duplicates.json must be 0600");
        }

        // Reload from disk and verify both fuzzy (id "11") and exact extra copy (second "20")
        // stay hidden while keeping "10" and the first "20".
        let mut reloaded = HiddenDuplicates::load_from(path);
        assert!(!reloaded.is_empty());
        let visible = reloaded.filter_and_stash(tracks);
        let visible_ids: Vec<&str> = visible.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(visible_ids, vec!["10", "20"]);

        // Clearing returns the stashed hidden songs and empties the persisted store.
        let restored = reloaded.clear_and_take_stashed();
        assert_eq!(restored.len(), 2);
        assert!(reloaded.is_empty());
        reloaded.save().unwrap();

        let reloaded_again = HiddenDuplicates::load_from(dir.join(HIDDEN_FILE_NAME));
        assert!(reloaded_again.is_empty());
    }

    #[test]
    fn duration_boundary_and_nfd_diacritics_and_zero_duration_non_bridging() {
        assert_eq!(normalize_title("Cafe\u{0301}"), "cafe");
        assert_eq!(normalize_title("Café"), "cafe");

        // Exact 5_000 ms difference matches; 5_001 ms difference does not.
        let boundary = vec![
            make_track("1", "Signal", "Neon Tides", "A", 180_000, lossless()),
            make_track("2", "Signal", "Neon Tides", "B", 185_000, aac()),
            make_track("3", "Signal", "Neon Tides", "C", 185_001, aac()),
        ];
        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &boundary,
            DuplicateMode::ExactAndFuzzy,
        );
        assert_eq!(report.groups.len(), 1);
        let indices: Vec<usize> = report.groups[0].entries.iter().map(|e| e.index).collect();
        assert_eq!(indices, vec![0, 1]);

        // A 0ms track must never transitively merge a 3-min track with an 8-min recording.
        let non_bridge = vec![
            make_track("1", "Echoes", "Sable", "Studio", 180_000, hi_res()),
            make_track("2", "Echoes", "Sable", "Unknown", 0, aac()),
            make_track("3", "Echoes", "Sable", "Live", 480_000, lossless()),
        ];
        let report2 = scan_duplicates(
            DuplicateSource::LibrarySongs,
            &non_bridge,
            DuplicateMode::ExactAndFuzzy,
        );
        assert_eq!(report2.groups.len(), 1);
        let group_indices: Vec<usize> = report2.groups[0].entries.iter().map(|e| e.index).collect();
        assert_eq!(group_indices, vec![0, 1]);
        assert_eq!(report2.kept_track_indices(non_bridge.len()), vec![0, 2]);
    }
}
