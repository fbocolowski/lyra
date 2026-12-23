//! Search ranking, deduplication, instant local library search, and suggestion blending.
//!
//! Keeps Apple Music catalog results clean (collapsing duplicate editions while keeping remixes,
//! live cuts, and other distinct recordings), refines multi-word and artist-intent relevance,
//! provides instant zero-network search over the user's loaded library & smart playlists, and
//! blends local + remote autocomplete suggestions without flicker.

use std::collections::{HashMap, HashSet};

use lyra_core::{Album, Artist, Item, Playlist, SearchResults, SearchSuggestions, Station, Track};

use crate::recommend::{
    Recommender, album_key, normalize_artist, normalize_title, title_artist_key,
};
use crate::smart_playlist::SmartPlaylist;

const MAX_SUGGESTION_TERMS: usize = 5;
const MAX_SUGGESTION_TOP: usize = 6;
const MAX_LIBRARY_QUICK_HITS: usize = 12;
const STRONG_LOCAL_HIT_THRESHOLD: f32 = 76.0;

const STOPWORDS: &[&str] = &[
    "the", "a", "an", "of", "in", "on", "to", "for", "and", "or", "at", "by", "from", "with",
];

const VARIANT_KEYWORDS: &[&str] = &[
    "remix",
    "live",
    "acoustic",
    "instrumental",
    "karaoke",
    "slowed",
    "sped up",
    "speed up",
    "demo",
    "unplugged",
    "extended",
    "radio edit",
    "dub",
    "mixed",
    "orchestral",
    "piano",
    "cover",
    "a cappella",
    "acapella",
    "stripped",
    "reprise",
    "commentary",
    "vip",
];

const EDITION_KEYWORDS: &[&str] = &[
    "deluxe",
    "remaster",
    "remastered",
    "expanded",
    "anniversary",
    "super deluxe",
    "special edition",
    "collector",
    "bonus",
    "platinum",
    "tour edition",
    "taylor s version",
    "taylors version",
    "complete",
    "edition",
    "explicit",
    "clean",
];

fn query_names_edition(norm_q: &str) -> bool {
    !norm_q.is_empty()
        && EDITION_KEYWORDS
            .iter()
            .any(|kw| crate::duplicates::contains_word_or_phrase(norm_q, kw))
}

/// Pre-normalized library text built once per library load so typing and redraws never
/// re-allocate normalized strings across tens of thousands of tracks.
#[derive(Default)]
pub struct LibrarySearchIndex {
    pub songs: Vec<(String, String, String)>,
    pub albums: Vec<(String, String)>,
    pub artists: Vec<String>,
    pub playlists: Vec<(String, String)>,
}

impl LibrarySearchIndex {
    pub fn build(sources: &LocalSearchSources<'_>) -> Self {
        Self {
            songs: sources
                .songs
                .iter()
                .map(|t| {
                    (
                        normalize_query(&t.title),
                        normalize_query(&t.artist),
                        normalize_query(&t.album),
                    )
                })
                .collect(),
            albums: sources
                .albums
                .iter()
                .map(|a| (normalize_query(&a.title), normalize_query(&a.artist)))
                .collect(),
            artists: sources
                .artists
                .iter()
                .map(|a| normalize_query(&a.name))
                .collect(),
            playlists: sources
                .playlists
                .iter()
                .map(|p| (normalize_query(&p.title), normalize_query(&p.curator)))
                .collect(),
        }
    }
}

/// Which corpus the Search page queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchScope {
    #[default]
    AppleMusic,
    Library,
}

impl SearchScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::AppleMusic => "Apple Music",
            Self::Library => "Your Library",
        }
    }
}

/// Active category tab on the Search results page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchFilter {
    #[default]
    All,
    Songs,
    Albums,
    Artists,
    Playlists,
    Stations,
}

impl SearchFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Top Results",
            Self::Songs => "Songs",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Playlists => "Playlists",
            Self::Stations => "Stations",
        }
    }
}

/// Already-loaded local library collections and recent search history used for instant
/// zero-network suggestions and library search.
pub struct LocalSearchSources<'a> {
    pub songs: &'a [Track],
    pub albums: &'a [Album],
    pub artists: &'a [Artist],
    pub playlists: &'a [Playlist],
    pub smart_playlists: &'a [SmartPlaylist],
    pub recent_searches: &'a [String],
    pub favorites: &'a HashSet<String>,
}

/// An item surfaced in the Search page's "In Your Library" shelf or `Your Library` scope.
#[derive(Clone, Debug, PartialEq)]
pub enum LibraryHit {
    Item(Box<Item>),
    SmartPlaylist(SmartPlaylist),
}

/// Complete instant search results computed over the user's loaded library.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibrarySearchResults {
    pub results: SearchResults,
    pub smart_playlists: Vec<SmartPlaylist>,
}

impl LibrarySearchResults {
    pub fn is_empty(&self) -> bool {
        self.smart_playlists.is_empty() && results_empty(&self.results)
    }
}

pub fn results_empty(r: &SearchResults) -> bool {
    r.top.is_empty()
        && r.songs.is_empty()
        && r.albums.is_empty()
        && r.artists.is_empty()
        && r.playlists.is_empty()
        && r.stations.is_empty()
}

// ── Text normalization, tokenization, and fuzzy matching ─────────────────────

/// Normalizes a search query string (lowercase, strips apostrophes, collapses punctuation and
/// whitespace into single spaces).
pub fn normalize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut prev_space = true;
    for ch in query.trim().chars() {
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

fn query_tokens(norm: &str) -> Vec<&str> {
    norm.split_whitespace().collect()
}

fn content_tokens<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
    let filtered: Vec<&'a str> = tokens
        .iter()
        .copied()
        .filter(|t| !STOPWORDS.contains(t))
        .collect();
    if filtered.is_empty() {
        tokens.to_vec()
    } else {
        filtered
    }
}

/// True when `a` and `b` are within Damerau-Levenshtein edit distance 1 (single typo:
/// insertion, deletion, substitution, or adjacent transposition). Only enabled for words of
/// length >= 4 so short strings don't false-match unrelated words.
fn within_edit_distance_one(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len() < 4 || bc.len() < 4 {
        return false;
    }
    let diff = ac.len().abs_diff(bc.len());
    if diff > 1 {
        return false;
    }
    if ac.len() == bc.len() {
        let mut first_diff = None;
        let mut mismatches = 0usize;
        for i in 0..ac.len() {
            if ac[i] != bc[i] {
                mismatches += 1;
                if first_diff.is_none() {
                    first_diff = Some(i);
                }
                if mismatches > 2 {
                    return false;
                }
            }
        }
        if mismatches == 1 {
            return true;
        }
        if mismatches == 2
            && let Some(i) = first_diff
            && i + 1 < ac.len()
        {
            return ac[i] == bc[i + 1] && ac[i + 1] == bc[i];
        }
        return false;
    }
    // Length differs by 1: single insertion/deletion.
    let (short, long) = if ac.len() < bc.len() {
        (&ac, &bc)
    } else {
        (&bc, &ac)
    };
    let (mut i, mut j) = (0, 0);
    let mut skipped = false;
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else if !skipped {
            skipped = true;
            j += 1;
        } else {
            return false;
        }
    }
    true
}

fn token_matches_haystack_word(q_tok: &str, h_tok: &str) -> Option<f32> {
    if h_tok == q_tok {
        return Some(1.0);
    }
    if h_tok.starts_with(q_tok) {
        return Some(0.88);
    }
    if q_tok.len() >= 3 && h_tok.contains(q_tok) {
        return Some(0.55);
    }
    if within_edit_distance_one(q_tok, h_tok) {
        return Some(0.68);
    }
    // Prefix typo tolerance for longer tokens (e.g. "radiohed" vs "radiohead", "blnding" vs "blinding").
    if q_tok.len() >= 5 && h_tok.chars().count() > q_tok.chars().count() {
        let prefix: String = h_tok.chars().take(q_tok.chars().count()).collect();
        if within_edit_distance_one(q_tok, &prefix) {
            return Some(0.60);
        }
    }
    None
}

/// Fast pre-check on an already-normalized haystack against a single normalized token `norm_q`.
/// Never produces false negatives: any exact, prefix, word-boundary, substring, or 1-edit
/// Damerau-Levenshtein match satisfies this check.
#[inline]
fn single_token_may_match(norm_h: &str, norm_q: &str) -> bool {
    if norm_h.is_empty() || norm_q.is_empty() {
        return false;
    }
    if norm_q.len() < 4 {
        return norm_h.contains(norm_q);
    }
    if norm_h.is_ascii() && norm_q.is_ascii() {
        let qb = norm_q.as_bytes();
        let (b0, b1) = (qb[0], qb[1]);
        // Any 1-edit match (insertion, deletion, substitution, or adjacent transposition)
        // must contain at least one of the query's first two bytes.
        return norm_h.as_bytes().iter().any(|&b| b == b0 || b == b1);
    }
    true
}

/// Scores how well already-normalized `norm_h` matches normalized `norm_q`:
/// exact (`100`) > prefix (`82+`) > word-boundary (`58+`) > all-tokens (`50+`) >
/// substring (`32+`) > fuzzy typo (`26+`).
pub fn match_tier_score_norm(norm_h: &str, norm_q: &str) -> Option<f32> {
    if norm_q.is_empty() || norm_h.is_empty() {
        return None;
    }
    if norm_h == norm_q {
        return Some(100.0);
    }
    let extra = norm_h.len().saturating_sub(norm_q.len()) as f32;
    let brevity = 3.0 / (1.0 + extra * 0.08);
    if norm_h.starts_with(norm_q) {
        return Some(82.0 + brevity);
    }
    let single_tok = !norm_q.contains(' ');
    if single_tok && !single_token_may_match(norm_h, norm_q) {
        return None;
    }
    // Word-boundary match: any word in `norm_h` starts with `norm_q`.
    for (byte_idx, _) in norm_h.match_indices(' ') {
        if norm_h[byte_idx + 1..].starts_with(norm_q) {
            return Some(58.0 + brevity);
        }
    }
    // Multi-word / fuzzy token matching.
    if !single_tok {
        let q_toks = query_tokens(norm_q);
        let h_toks = query_tokens(norm_h);
        if q_toks.len() >= 2 && !h_toks.is_empty() {
            let mut total = 0.0f32;
            let mut matched_all = true;
            for &qt in &q_toks {
                if let Some(best) = h_toks
                    .iter()
                    .filter_map(|ht| token_matches_haystack_word(qt, ht))
                    .fold(None, |acc: Option<f32>, v| {
                        Some(acc.map_or(v, |a| a.max(v)))
                    })
                {
                    total += best;
                } else {
                    matched_all = false;
                    break;
                }
            }
            if matched_all {
                let avg = total / q_toks.len() as f32;
                return Some(48.0 + avg * 14.0 + brevity);
            }
        }
    }
    if norm_h.contains(norm_q) {
        return Some(32.0 + brevity);
    }
    // Single-token 1-edit typo match (e.g. "radiohed" -> "Radiohead").
    if single_tok && norm_q.len() >= 4 {
        let best = norm_h
            .split_whitespace()
            .filter_map(|ht| token_matches_haystack_word(norm_q, ht))
            .fold(0.0f32, f32::max);
        if best >= 0.58 {
            return Some(24.0 + best * 12.0 + brevity);
        }
    }
    None
}

/// Scores how well `haystack` matches normalized `norm_q`:
/// exact (`100`) > prefix (`82+`) > word-boundary (`58+`) > all-tokens (`50+`) >
/// substring (`32+`) > fuzzy typo (`26+`).
pub fn match_tier_score(haystack: &str, norm_q: &str) -> Option<f32> {
    if norm_q.is_empty() || haystack.trim().is_empty() {
        return None;
    }
    let norm_h = normalize_query(haystack);
    match_tier_score_norm(&norm_h, norm_q)
}

/// Scores multi-field coverage across already-normalized `(primary, secondary, tertiary)` fields.
fn multi_field_match_score_norm(norm_q: &str, norm_fields: &[&str]) -> Option<f32> {
    let best_single = norm_fields
        .iter()
        .enumerate()
        .filter_map(|(idx, field)| {
            if field.is_empty() {
                return None;
            }
            let weight = match idx {
                0 => 1.0,
                1 => 0.88,
                _ => 0.72,
            };
            match_tier_score_norm(field, norm_q).map(|s| s * weight)
        })
        .fold(None, |acc: Option<f32>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        });

    if !norm_q.contains(' ') {
        return best_single;
    }

    let q_toks = query_tokens(norm_q);
    if q_toks.len() < 2 {
        return best_single;
    }

    let content = content_tokens(&q_toks);
    // Quick bailout: every content token must plausibly appear in at least one field.
    for &qt in &content {
        if !norm_fields.iter().any(|f| single_token_may_match(f, qt)) {
            return best_single;
        }
    }

    let mut matched_fields = 0u32;
    let mut token_sum = 0.0f32;
    for &qt in &content {
        let mut best_for_tok = 0.0f32;
        let mut best_field_bit = 0u32;
        for (fi, &nf) in norm_fields.iter().enumerate() {
            if nf.is_empty() || !single_token_may_match(nf, qt) {
                continue;
            }
            let score = nf
                .split_whitespace()
                .filter_map(|ht| token_matches_haystack_word(qt, ht))
                .fold(0.0f32, f32::max);
            if score > best_for_tok {
                best_for_tok = score;
                best_field_bit = 1u32 << fi.min(30);
            }
        }
        if best_for_tok <= 0.0 {
            return best_single;
        }
        token_sum += best_for_tok;
        matched_fields |= best_field_bit;
    }

    let avg = token_sum / content.len() as f32;
    // Cross-field match (e.g. artist + title both contributed) gets a strong relevance score.
    let cross_bonus = if matched_fields.count_ones() >= 2 {
        16.0
    } else {
        4.0
    };
    let combined = 64.0 + avg * 18.0 + cross_bonus;
    Some(best_single.map_or(combined, |single| single.max(combined)))
}

/// Scores multi-field coverage across `(primary, secondary, tertiary)` — e.g. `(title, artist, album)`
/// — so queries like `"kanye runaway"` or `"frank blonde"` rank above single-field matches.
fn multi_field_match_score(norm_q: &str, fields: &[&str]) -> Option<f32> {
    let norm_storage: Vec<String> = fields.iter().map(|f| normalize_query(f)).collect();
    let refs: Vec<&str> = norm_storage.iter().map(String::as_str).collect();
    multi_field_match_score_norm(norm_q, &refs)
}

// ── Variant-preserving canonical deduplication keys ──────────────────────────

fn variant_signature(title: &str) -> String {
    let lower = title.to_lowercase();
    if !crate::duplicates::contains_recording_variant(&lower)
        && !VARIANT_KEYWORDS
            .iter()
            .any(|kw| crate::duplicates::contains_word_or_phrase(&lower, kw))
    {
        return String::new();
    }
    let mut tags: Vec<&'static str> = VARIANT_KEYWORDS
        .iter()
        .copied()
        .filter(|kw| crate::duplicates::contains_word_or_phrase(&lower, kw))
        .collect();
    if tags.is_empty() {
        // Fallback when `duplicates::contains_recording_variant` saw a rarer variant marker.
        tags.push("variant");
    }
    tags.join("+")
}

fn track_canonical_key_with(track: &Track, keep_editions: bool) -> String {
    if keep_editions {
        let raw = normalize_query(&track.title);
        let artist = normalize_artist(&track.artist);
        if !raw.is_empty() {
            return format!("{raw}::{artist}");
        }
    }
    let base = title_artist_key(&track.title, &track.artist);
    if base.is_empty() {
        return track.id.clone();
    }
    let var = variant_signature(&track.title);
    if var.is_empty() {
        base
    } else {
        format!("{base}::{var}")
    }
}

fn album_canonical_key_with(album: &Album, keep_editions: bool) -> String {
    if keep_editions {
        let raw = normalize_query(&album.title);
        let artist = normalize_artist(&album.artist);
        if !raw.is_empty() {
            return format!("{raw}::{artist}");
        }
    }
    let base = album_key(&album.title, &album.artist);
    if base.is_empty() {
        return album.id.clone();
    }
    let var = variant_signature(&album.title);
    let lower = album.title.to_lowercase();
    let release_kind = if lower.ends_with("- single") || lower.ends_with("— single") {
        "single"
    } else if lower.ends_with("- ep") || lower.ends_with("— ep") {
        "ep"
    } else {
        ""
    };
    match (var.is_empty(), release_kind.is_empty()) {
        (true, true) => base,
        (false, true) => format!("{base}::{var}"),
        (true, false) => format!("{base}::{release_kind}"),
        (false, false) => format!("{base}::{var}::{release_kind}"),
    }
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

fn artist_effective_id(artist: &Artist) -> &str {
    artist
        .catalog_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&artist.id)
}

fn item_canonical_key_with(item: &Item, keep_editions: bool) -> (&'static str, String) {
    let kind = item_kind_tag(item);
    let key = match item {
        Item::Track(t) => track_canonical_key_with(t, keep_editions),
        Item::Album(a) => album_canonical_key_with(a, keep_editions),
        Item::Artist(a) => {
            let eid = artist_effective_id(a);
            if a.artwork.is_some() && !eid.is_empty() && !eid.starts_with("r.") {
                format!("id:{eid}")
            } else {
                normalize_artist(&a.name)
            }
        }
        Item::Playlist(p) => {
            let t = normalize_query(&p.title);
            let c = normalize_query(&p.curator);
            if t.is_empty() {
                p.id.clone()
            } else {
                format!("{t}::{c}")
            }
        }
        Item::Station(s) => {
            let n = normalize_query(&s.name);
            if n.is_empty() { s.id.clone() } else { n }
        }
    };
    (kind, key)
}

fn item_canonical_key(item: &Item) -> (&'static str, String) {
    item_canonical_key_with(item, false)
}

fn is_single_album_name(album: &str) -> bool {
    let lower = album.trim().to_lowercase();
    lower.ends_with("- single") || lower.ends_with("— single") || lower.ends_with("– single")
}

/// Quality score used only when picking the winner between two duplicate copies of the SAME song.
fn track_copy_quality(track: &Track) -> i32 {
    let mut score = 0i32;
    if track.playable() {
        score += 100;
    }
    if track.in_library {
        score += 40;
    }
    if track.explicit {
        score += 12;
    }
    if !track.album.trim().is_empty() && !is_single_album_name(&track.album) {
        score += 10;
    }
    if track.artwork.is_some() {
        score += 8;
    }
    if track.traits.hi_res_lossless {
        score += 4;
    } else if track.traits.lossless {
        score += 2;
    }
    score
}

fn album_copy_quality(album: &Album) -> i32 {
    let mut score = 0i32;
    if album.in_library {
        score += 40;
    }
    if album.artwork.is_some() {
        score += 15;
    }
    if album.explicit {
        score += 10;
    }
    if album.traits.hi_res_lossless {
        score += 4;
    } else if album.traits.lossless {
        score += 2;
    }
    score + (album.tracks.len().min(40) as i32)
}

fn artist_copy_quality(artist: &Artist) -> i32 {
    let mut score = 0i32;
    if artist.artwork.is_some() {
        score += 40;
    }
    if artist.genre.is_some() {
        score += 10;
    }
    score
}

// ── Catalog search refinement (deduplication + relevance polish) ─────────────

fn apple_rank_prior(index: usize) -> f32 {
    40.0 / (1.0 + index as f32 * 0.18)
}

fn dedupe_songs(songs: Vec<Track>, keep_editions: bool) -> Vec<Track> {
    let mut order: Vec<String> = Vec::with_capacity(songs.len());
    let mut winners: HashMap<String, (usize, i32, Track)> = HashMap::with_capacity(songs.len());
    for (idx, track) in songs.into_iter().enumerate() {
        let key = track_canonical_key_with(&track, keep_editions);
        let q = track_copy_quality(&track);
        match winners.get_mut(&key) {
            Some((_first_idx, best_q, best_track)) => {
                if q > *best_q {
                    *best_q = q;
                    *best_track = track;
                }
            }
            None => {
                order.push(key.clone());
                winners.insert(key, (idx, q, track));
            }
        }
    }
    order
        .into_iter()
        .filter_map(|k| winners.remove(&k).map(|(_, _, t)| t))
        .collect()
}

fn dedupe_albums(albums: Vec<Album>, keep_editions: bool) -> Vec<Album> {
    let mut order: Vec<String> = Vec::with_capacity(albums.len());
    let mut winners: HashMap<String, (i32, Album)> = HashMap::with_capacity(albums.len());
    for album in albums {
        let key = album_canonical_key_with(&album, keep_editions);
        let q = album_copy_quality(&album);
        match winners.get_mut(&key) {
            Some((best_q, best_album)) => {
                if q > *best_q {
                    *best_q = q;
                    *best_album = album;
                }
            }
            None => {
                order.push(key.clone());
                winners.insert(key, (q, album));
            }
        }
    }
    order
        .into_iter()
        .filter_map(|k| winners.remove(&k).map(|(_, a)| a))
        .collect()
}

/// Deduplicates artists by exact ID and collapses artwork-less stub/spam entries sharing a name,
/// while preserving distinct real artists who happen to share the same name (both have artwork).
fn dedupe_artists(artists: Vec<Artist>) -> Vec<Artist> {
    let has_artwork: HashSet<String> = artists
        .iter()
        .filter(|a| a.artwork.is_some())
        .map(|a| normalize_artist(&a.name))
        .filter(|k| !k.is_empty())
        .collect();

    let mut seen_ids: HashSet<String> = HashSet::with_capacity(artists.len());
    let mut order: Vec<String> = Vec::with_capacity(artists.len());
    let mut winners: HashMap<String, (i32, Artist)> = HashMap::with_capacity(artists.len());

    for artist in artists {
        let eid = artist_effective_id(&artist).to_string();
        if !eid.is_empty() && !seen_ids.insert(eid.clone()) {
            continue;
        }
        let norm = normalize_artist(&artist.name);
        if artist.artwork.is_none() && !norm.is_empty() && has_artwork.contains(&norm) {
            continue;
        }
        let key = if (artist.artwork.is_some() && !eid.is_empty() && !eid.starts_with("r."))
            || norm.is_empty()
        {
            format!("id:{eid}")
        } else {
            format!("noart:{norm}")
        };
        let q = artist_copy_quality(&artist);
        match winners.get_mut(&key) {
            Some((best_q, best_artist)) => {
                if q > *best_q {
                    *best_q = q;
                    *best_artist = artist;
                }
            }
            None => {
                order.push(key.clone());
                winners.insert(key, (q, artist));
            }
        }
    }
    let mut out: Vec<Artist> = order
        .into_iter()
        .filter_map(|k| winners.remove(&k).map(|(_, a)| a))
        .collect();
    // Keep artwork-bearing artists ahead of artwork-less stub/spam artists, preserving relative order.
    out.sort_by_key(|a| u8::from(a.artwork.is_none()));
    out
}

fn dedupe_playlists(playlists: Vec<Playlist>) -> Vec<Playlist> {
    let mut seen_ids = HashSet::new();
    let mut seen_keys = HashSet::new();
    let mut out = Vec::with_capacity(playlists.len());
    for pl in playlists {
        if !seen_ids.insert(pl.id.clone()) {
            continue;
        }
        let key = format!(
            "{}::{}",
            normalize_query(&pl.title),
            normalize_query(&pl.curator)
        );
        if key != "::" && !seen_keys.insert(key) {
            continue;
        }
        out.push(pl);
    }
    out
}

fn dedupe_stations(stations: Vec<Station>) -> Vec<Station> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::with_capacity(stations.len());
    for st in stations {
        if seen_ids.insert(st.id.clone()) {
            out.push(st);
        }
    }
    out
}

fn dedupe_items_with(items: Vec<Item>, keep_editions: bool) -> Vec<Item> {
    let artist_has_art: HashSet<String> = items
        .iter()
        .filter_map(|it| match it {
            Item::Artist(a) if a.artwork.is_some() => {
                let norm = normalize_artist(&a.name);
                (!norm.is_empty()).then_some(norm)
            }
            _ => None,
        })
        .collect();
    let mut order: Vec<(&'static str, String)> = Vec::with_capacity(items.len());
    let mut winners: HashMap<(&'static str, String), (i32, Item)> =
        HashMap::with_capacity(items.len());
    let mut seen_ids: HashSet<(&'static str, String)> = HashSet::new();
    for item in items {
        let id_key = (item_kind_tag(&item), item.id().to_string());
        if !seen_ids.insert(id_key) {
            continue;
        }
        if let Item::Artist(a) = &item
            && a.artwork.is_none()
            && artist_has_art.contains(&normalize_artist(&a.name))
        {
            continue;
        }
        let key = item_canonical_key_with(&item, keep_editions);
        let quality = match &item {
            Item::Track(t) => track_copy_quality(t),
            Item::Album(a) => album_copy_quality(a),
            Item::Artist(a) => artist_copy_quality(a),
            Item::Playlist(p) => i32::from(p.in_library) * 40 + i32::from(p.artwork.is_some()) * 10,
            Item::Station(s) => i32::from(s.artwork.is_some()) * 10,
        };
        match winners.get_mut(&key) {
            Some((best_q, best_item)) => {
                if quality > *best_q {
                    *best_q = quality;
                    *best_item = item;
                }
            }
            None => {
                order.push(key.clone());
                winners.insert(key, (quality, item));
            }
        }
    }
    order
        .into_iter()
        .filter_map(|k| winners.remove(&k).map(|(_, it)| it))
        .collect()
}

fn dedupe_items(items: Vec<Item>) -> Vec<Item> {
    dedupe_items_with(items, false)
}

fn song_lexical_boost(norm_q: &str, track: &Track) -> f32 {
    if norm_q.is_empty() {
        return 0.0;
    }
    let norm_title = normalize_title(&track.title);
    let raw_title = normalize_query(&track.title);
    let norm_artist = normalize_artist(&track.artist);
    let q_toks = query_tokens(norm_q);
    let content = content_tokens(&q_toks);

    // Exact title match (either raw or edition-stripped).
    if raw_title == norm_q || norm_title == norm_q {
        return 30.0;
    }

    // Multi-word queries (e.g. "kanye runaway", "frank ocean nights", "the end of the world"):
    if q_toks.len() >= 2 {
        let title_toks = query_tokens(&raw_title);
        let artist_toks = query_tokens(&norm_artist);
        let mut title_hits = 0usize;
        let mut artist_hits = 0usize;
        let mut all_covered = true;
        for &qt in &content {
            let in_title = title_toks
                .iter()
                .any(|ht| token_matches_haystack_word(qt, ht).is_some());
            let in_artist = artist_toks
                .iter()
                .any(|ht| token_matches_haystack_word(qt, ht).is_some());
            if in_title {
                title_hits += 1;
            }
            if in_artist {
                artist_hits += 1;
            }
            if !in_title && !in_artist {
                all_covered = false;
            }
        }
        if all_covered {
            // Both title AND artist matched query tokens (e.g. "kanye runaway").
            if title_hits > 0 && artist_hits > 0 {
                return 34.0;
            }
            // All content tokens matched in the title itself (e.g. "the end of the world").
            if raw_title.starts_with(norm_q) || norm_title.starts_with(norm_q) {
                return 26.0;
            }
            if raw_title.contains(norm_q) || norm_title.contains(norm_q) {
                return 22.0;
            }
            if title_hits == content.len() {
                return 18.0;
            }
            // All query tokens matched the artist name (e.g. "tame impala").
            if artist_hits == content.len() {
                return 12.0;
            }
        }
        // Only a fraction of content tokens matched.
        let covered = content
            .iter()
            .filter(|&&qt| {
                title_toks
                    .iter()
                    .chain(artist_toks.iter())
                    .any(|ht| token_matches_haystack_word(qt, ht).is_some())
            })
            .count();
        return (covered as f32 / content.len() as f32) * 8.0;
    }

    // Single-word queries (e.g. "nights", "tame", "loser"):
    if raw_title.starts_with(norm_q) || norm_title.starts_with(norm_q) {
        16.0
    } else if norm_artist == norm_q {
        12.0
    } else if norm_artist.starts_with(norm_q) {
        10.0
    } else if raw_title.contains(norm_q) {
        6.0
    } else {
        0.0
    }
}

fn album_lexical_boost(norm_q: &str, album: &Album) -> f32 {
    if norm_q.is_empty() {
        return 0.0;
    }
    let raw_title = normalize_query(&album.title);
    let stripped_title = normalize_title(&album.title);
    let norm_artist = normalize_artist(&album.artist);
    let mut boost = if raw_title == norm_q || stripped_title == norm_q {
        30.0
    } else if let Some(score) = multi_field_match_score(norm_q, &[&album.title, &album.artist]) {
        (score * 0.28).min(30.0)
    } else if norm_artist.starts_with(norm_q) {
        10.0
    } else {
        0.0
    };
    // Gently prefer full albums over "- Single" releases when otherwise comparable.
    if !is_single_album_name(&album.title) {
        boost += 2.5;
    }
    boost
}

fn artist_lexical_boost(norm_q: &str, artist: &Artist) -> f32 {
    if norm_q.is_empty() {
        return 0.0;
    }
    let norm_name = normalize_artist(&artist.name);
    if norm_name == norm_q {
        30.0
    } else if norm_name.starts_with(norm_q) {
        22.0
    } else if let Some(score) = match_tier_score(&artist.name, norm_q) {
        (score * 0.20).min(18.0)
    } else {
        0.0
    }
}

fn item_lexical_boost(norm_q: &str, item: &Item) -> f32 {
    match item {
        Item::Track(t) => song_lexical_boost(norm_q, t),
        Item::Album(a) => album_lexical_boost(norm_q, a),
        Item::Artist(a) => artist_lexical_boost(norm_q, a),
        Item::Playlist(p) => {
            match_tier_score(&p.title, norm_q).map_or(0.0, |s| (s * 0.22).min(22.0))
        }
        Item::Station(s) => match_tier_score(&s.name, norm_q).map_or(0.0, |s| (s * 0.20).min(20.0)),
    }
}

fn item_in_library(item: &Item, favorites: &HashSet<String>) -> bool {
    match item {
        Item::Track(t) => t.in_library || favorites.contains(&t.id),
        Item::Album(a) => a.in_library,
        Item::Playlist(p) => p.in_library || p.is_library,
        Item::Artist(_) | Item::Station(_) => false,
    }
}

/// Cleans and refines raw Apple Music catalog search results for display:
/// 1. Collapses duplicate song/album/artist/playlist copies while keeping distinct recording variants.
/// 2. Re-ranks multi-token & exact/prefix matches so queries like `"kanye runaway"` or
///    `"the end of the world"` surface the right results immediately.
/// 3. Promotes a strong artist match in Apple's top hits when the user typed an artist name
///    (e.g. `"tame"` -> Tame Impala, `"sidhu"` -> Sidhu Moose Wala, `"arijit"` -> Arijit Singh)
///    without overriding exact song/album queries (like `"nights"` or `"blonde"`).
pub fn refine_catalog_results(
    query: &str,
    raw: SearchResults,
    favorites: &HashSet<String>,
) -> SearchResults {
    let norm_q = normalize_query(query);
    let keep_editions = query_names_edition(&norm_q);

    let mut songs = dedupe_songs(raw.songs, keep_editions);
    let mut albums = dedupe_albums(raw.albums, keep_editions);
    let mut artists = dedupe_artists(raw.artists);
    let playlists = dedupe_playlists(raw.playlists);
    let stations = dedupe_stations(raw.stations);
    let mut top = dedupe_items_with(raw.top, keep_editions);

    if norm_q.is_empty() {
        return SearchResults {
            top,
            songs,
            albums,
            artists,
            playlists,
            stations,
        };
    }

    // Re-rank songs: Apple prior + lexical relevance + light library tie-breaker.
    {
        let mut scored: Vec<(f32, usize, Track)> = songs
            .into_iter()
            .enumerate()
            .map(|(i, tr)| {
                let lib = if tr.in_library || favorites.contains(&tr.id) {
                    4.0
                } else {
                    0.0
                };
                let unplayable = if tr.playable() { 0.0 } else { -25.0 };
                let s = apple_rank_prior(i) + song_lexical_boost(&norm_q, &tr) + lib + unplayable;
                (s, i, tr)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        songs = scored.into_iter().map(|(_, _, tr)| tr).collect();
    }

    // Re-rank albums.
    {
        let mut scored: Vec<(f32, usize, Album)> = albums
            .into_iter()
            .enumerate()
            .map(|(i, al)| {
                let lib = if al.in_library { 4.0 } else { 0.0 };
                let s = apple_rank_prior(i) + album_lexical_boost(&norm_q, &al) + lib;
                (s, i, al)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        albums = scored.into_iter().map(|(_, _, al)| al).collect();
    }

    // Re-rank artists (only lightly; Apple already orders by popularity).
    {
        let mut scored: Vec<(f32, usize, Artist)> = artists
            .into_iter()
            .enumerate()
            .map(|(i, ar)| {
                let art_bonus = if ar.artwork.is_some() { 6.0 } else { -12.0 };
                let s = apple_rank_prior(i) + artist_lexical_boost(&norm_q, &ar) * 0.65 + art_bonus;
                (s, i, ar)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        artists = scored.into_iter().map(|(_, _, ar)| ar).collect();
    }

    // Check whether the user's query strongly intends the top artist:
    // - An artist appears in `top[0..6]` OR is `artists[0]` and dominates the top songs.
    // - Its name is an exact or prefix match to `norm_q`.
    // - No top song or top album has an exact title match to `norm_q` (so "nights" or "blonde"
    //   keeps the song/album as hero).
    let has_exact_non_artist_hit = top.iter().take(4).any(|item| match item {
        Item::Track(t) => {
            normalize_query(&t.title) == norm_q || normalize_title(&t.title) == norm_q
        }
        Item::Album(a) => {
            normalize_query(&a.title) == norm_q || normalize_title(&a.title) == norm_q
        }
        _ => false,
    });

    // If `artists[0]` isn't even inside `top[0..6]` (can happen when signed-in Apple `top`
    // puts a single track first), inject it as a candidate if it matches the query prefix AND
    // at least 2 of the top 4 songs are by that exact artist.
    if let Some(lead_artist) = artists.first() {
        let lead_norm = normalize_artist(&lead_artist.name);
        let matches_query =
            !lead_norm.is_empty() && (lead_norm == norm_q || lead_norm.starts_with(&norm_q));
        let songs_by_lead = songs
            .iter()
            .take(4)
            .filter(|tr| {
                tr.artist_id.as_deref() == Some(lead_artist.id.as_str())
                    || normalize_artist(&tr.artist) == lead_norm
            })
            .count();
        let already_in_top = top.iter().any(|it| {
            matches!(it, Item::Artist(a) if a.id == lead_artist.id || normalize_artist(&a.name) == lead_norm)
        });
        if matches_query && songs_by_lead >= 2 && !already_in_top {
            top.insert(0, Item::Artist(lead_artist.clone()));
        }
    }

    // Re-rank `top` preserving Apple's strong ranking while fixing multi-word mismatches
    // (like "kanye runaway") and artist-prefix queries (like "tame", "sidhu", "arijit").
    {
        let mut scored: Vec<(f32, usize, Item)> = top
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let mut boost = item_lexical_boost(&norm_q, &item);
                if i < 6
                    && !has_exact_non_artist_hit
                    && let Item::Artist(a) = &item
                {
                    let norm_name = normalize_artist(&a.name);
                    let songs_by_artist = songs
                        .iter()
                        .take(5)
                        .filter(|tr| {
                            tr.artist_id.as_deref() == Some(a.id.as_str())
                                || normalize_artist(&tr.artist) == norm_name
                        })
                        .count();
                    if norm_name == norm_q {
                        boost += 22.0;
                    } else if norm_name.starts_with(&norm_q) && songs_by_artist >= 2 {
                        boost += 20.0;
                    } else if norm_name.starts_with(&norm_q) && i <= 3 {
                        boost += 14.0;
                    }
                }
                let lib = if item_in_library(&item, favorites) {
                    4.0
                } else {
                    0.0
                };
                let unplayable = match &item {
                    Item::Track(t) if !t.playable() => -25.0,
                    _ => 0.0,
                };
                let score = apple_rank_prior(i) + boost + lib + unplayable;
                (score, i, item)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        top = scored.into_iter().map(|(_, _, it)| it).collect();
    }

    // Fallback: if Apple sent empty `top` despite having songs/artists/albums, synthesize top.
    if top.is_empty() {
        if let Some(a) = artists.first() {
            top.push(Item::Artist(a.clone()));
        }
        if let Some(t) = songs.first() {
            top.push(Item::Track(t.clone()));
        }
        if let Some(al) = albums.first() {
            top.push(Item::Album(al.clone()));
        }
        if let Some(pl) = playlists.first() {
            top.push(Item::Playlist(pl.clone()));
        }
    }

    SearchResults {
        top,
        songs,
        albums,
        artists,
        playlists,
        stations,
    }
}

// ── Instant local library search ─────────────────────────────────────────────

/// Searches the user's loaded library (songs, albums, artists, playlists, smart playlists)
/// with zero network latency, supporting multi-word tokens and 1-edit typo tolerance.
#[cfg(test)]
pub fn search_library(
    query: &str,
    sources: &LocalSearchSources<'_>,
    recommender: &Recommender,
) -> LibrarySearchResults {
    let index = LibrarySearchIndex::build(sources);
    search_library_indexed(query, sources, &index, recommender)
}

/// Indexed variant of [`search_library`] using a pre-normalized [`LibrarySearchIndex`].
pub fn search_library_indexed(
    query: &str,
    sources: &LocalSearchSources<'_>,
    index: &LibrarySearchIndex,
    recommender: &Recommender,
) -> LibrarySearchResults {
    let norm_q = normalize_query(query);
    if norm_q.is_empty() {
        return LibrarySearchResults::default();
    }

    let mut recent_completed_ids: HashSet<&str> = HashSet::new();
    for play in recommender.recent_plays() {
        if !play.skipped {
            recent_completed_ids.insert(play.track_id.as_str());
        }
    }

    let mut scored_artists: Vec<(f32, &Artist)> = Vec::new();
    for (artist, norm_name) in sources.artists.iter().zip(&index.artists) {
        if let Some(base) = match_tier_score_norm(norm_name, &norm_q) {
            let aff = recommender
                .artist_affinity_score_public(&artist.name)
                .clamp(-3.0, 8.0);
            scored_artists.push((base + aff * 0.6 + 6.0, artist));
        }
    }
    scored_artists.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.name.cmp(&b.1.name))
    });

    let mut scored_albums: Vec<(f32, &Album)> = Vec::new();
    for (album, (norm_title, norm_artist)) in sources.albums.iter().zip(&index.albums) {
        if let Some(base) = multi_field_match_score_norm(&norm_q, &[norm_title, norm_artist]) {
            let aff = recommender
                .artist_affinity_score_public(&album.artist)
                .clamp(-3.0, 8.0);
            scored_albums.push((base + aff * 0.4 + 4.0, album));
        }
    }
    scored_albums.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.title.cmp(&b.1.title))
    });

    let mut scored_playlists: Vec<(f32, &Playlist)> = Vec::new();
    for (pl, (norm_title, norm_curator)) in sources.playlists.iter().zip(&index.playlists) {
        if let Some(base) = multi_field_match_score_norm(&norm_q, &[norm_title, norm_curator]) {
            let mine_boost = if pl.is_library { 6.0 } else { 2.0 };
            scored_playlists.push((base + mine_boost, pl));
        }
    }
    scored_playlists.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.title.cmp(&b.1.title))
    });

    let mut scored_smart: Vec<(f32, &SmartPlaylist)> = Vec::new();
    for sp in sources.smart_playlists {
        if let Some(base) = match_tier_score(&sp.name, &norm_q) {
            scored_smart.push((base + 5.0, sp));
        }
    }
    scored_smart.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.name.cmp(&b.1.name))
    });

    let mut scored_songs: Vec<(f32, &Track)> = Vec::new();
    for (tr, (norm_title, norm_artist, norm_album)) in sources.songs.iter().zip(&index.songs) {
        if let Some(base) =
            multi_field_match_score_norm(&norm_q, &[norm_title, norm_artist, norm_album])
        {
            let fav = if sources.favorites.contains(&tr.id) {
                10.0
            } else {
                0.0
            };
            let recent = if recent_completed_ids.contains(tr.id.as_str()) {
                4.0
            } else {
                0.0
            };
            let playable = if tr.playable() { 0.0 } else { -20.0 };
            scored_songs.push((base + fav + recent + playable, tr));
        }
    }
    scored_songs.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.title.cmp(&b.1.title))
    });

    // Assemble Top Results across all library categories by combined score.
    let mut top_candidates: Vec<(f32, Item)> = Vec::new();
    for &(score, a) in scored_artists.iter().take(4) {
        top_candidates.push((score + 2.0, Item::Artist(a.clone())));
    }
    for &(score, al) in scored_albums.iter().take(4) {
        top_candidates.push((score, Item::Album(al.clone())));
    }
    for &(score, pl) in scored_playlists.iter().take(4) {
        top_candidates.push((score + 1.0, Item::Playlist(pl.clone())));
    }
    for &(score, tr) in scored_songs.iter().take(6) {
        top_candidates.push((score, Item::Track(tr.clone())));
    }
    top_candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    let keep_editions = query_names_edition(&norm_q);
    let top = dedupe_items_with(
        top_candidates.into_iter().map(|(_, it)| it).collect(),
        keep_editions,
    )
    .into_iter()
    .take(12)
    .collect();

    LibrarySearchResults {
        results: SearchResults {
            top,
            songs: scored_songs
                .into_iter()
                .take(100)
                .map(|(_, tr)| tr.clone())
                .collect(),
            albums: scored_albums
                .into_iter()
                .take(50)
                .map(|(_, al)| al.clone())
                .collect(),
            artists: scored_artists
                .into_iter()
                .take(50)
                .map(|(_, ar)| ar.clone())
                .collect(),
            playlists: scored_playlists
                .into_iter()
                .take(50)
                .map(|(_, pl)| pl.clone())
                .collect(),
            stations: Vec::new(),
        },
        smart_playlists: scored_smart
            .into_iter()
            .take(20)
            .map(|(_, sp)| sp.clone())
            .collect(),
    }
}

enum QuickHitRef<'a> {
    Playlist(&'a Playlist),
    SmartPlaylist(&'a SmartPlaylist),
    Album(&'a Album),
    Artist(&'a Artist),
    Track(&'a Track),
}

impl QuickHitRef<'_> {
    fn to_owned_hit(&self) -> LibraryHit {
        match *self {
            Self::Playlist(p) => LibraryHit::Item(Box::new(Item::Playlist(p.clone()))),
            Self::SmartPlaylist(sp) => LibraryHit::SmartPlaylist(sp.clone()),
            Self::Album(al) => LibraryHit::Item(Box::new(Item::Album(al.clone()))),
            Self::Artist(ar) => LibraryHit::Item(Box::new(Item::Artist(ar.clone()))),
            Self::Track(tr) => LibraryHit::Item(Box::new(Item::Track(tr.clone()))),
        }
    }
}

/// Strong library matches surfaced in an "In Your Library" shelf on the Apple Music search page
/// (custom playlists, smart playlists, library albums, artists, and top matching library songs).
pub fn library_quick_hits_indexed(
    query: &str,
    sources: &LocalSearchSources<'_>,
    index: &LibrarySearchIndex,
    recommender: &Recommender,
) -> Vec<LibraryHit> {
    let norm_q = normalize_query(query);
    if norm_q.len() < 2 {
        return Vec::new();
    }

    let mut scored: Vec<(f32, QuickHitRef<'_>)> = Vec::new();
    for (pl, (norm_title, _)) in sources.playlists.iter().zip(&index.playlists) {
        if let Some(score) = match_tier_score_norm(norm_title, &norm_q)
            && score >= 52.0
        {
            let boost = if pl.is_library { 10.0 } else { 4.0 };
            scored.push((score + boost, QuickHitRef::Playlist(pl)));
        }
    }
    for sp in sources.smart_playlists {
        if let Some(score) = match_tier_score(&sp.name, &norm_q)
            && score >= 52.0
        {
            scored.push((score + 8.0, QuickHitRef::SmartPlaylist(sp)));
        }
    }
    for (al, (norm_title, norm_artist)) in sources.albums.iter().zip(&index.albums) {
        if let Some(score) = multi_field_match_score_norm(&norm_q, &[norm_title, norm_artist])
            && score >= 62.0
        {
            scored.push((score + 3.0, QuickHitRef::Album(al)));
        }
    }
    for (ar, norm_name) in sources.artists.iter().zip(&index.artists) {
        if let Some(score) = match_tier_score_norm(norm_name, &norm_q)
            && score >= 62.0
        {
            let aff = recommender
                .artist_affinity_score_public(&ar.name)
                .clamp(0.0, 6.0);
            scored.push((score + aff, QuickHitRef::Artist(ar)));
        }
    }
    for (tr, (norm_title, _, _)) in sources.songs.iter().zip(&index.songs) {
        if !tr.playable() {
            continue;
        }
        if let Some(score) = match_tier_score_norm(norm_title, &norm_q)
            && score >= 76.0
        {
            let fav = if sources.favorites.contains(&tr.id) {
                8.0
            } else {
                0.0
            };
            scored.push((score + fav, QuickHitRef::Track(tr)));
        }
    }

    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    let keep_editions = query_names_edition(&norm_q);
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (_, hit_ref) in scored {
        if out.len() >= MAX_LIBRARY_QUICK_HITS {
            break;
        }
        let hit = hit_ref.to_owned_hit();
        let dedupe = match &hit {
            LibraryHit::Item(it) => {
                let (tag, k) = item_canonical_key_with(it, keep_editions);
                format!("{tag}:{k}")
            }
            LibraryHit::SmartPlaylist(sp) => format!("smart:{}", sp.id),
        };
        if seen_keys.insert(dedupe) {
            out.push(hit);
        }
    }
    out
}

// ── Instant local search suggestions & smooth remote blending ────────────────

enum LocalHitRef<'a> {
    Artist(&'a Artist),
    Album(&'a Album),
    Playlist(&'a Playlist),
    Track(&'a Track),
}

impl LocalHitRef<'_> {
    fn title(&self) -> &str {
        match *self {
            Self::Artist(a) => &a.name,
            Self::Album(al) => &al.title,
            Self::Playlist(p) => &p.title,
            Self::Track(t) => &t.title,
        }
    }

    fn to_item(&self) -> Item {
        match *self {
            Self::Artist(a) => Item::Artist(a.clone()),
            Self::Album(al) => Item::Album(al.clone()),
            Self::Playlist(p) => Item::Playlist(p.clone()),
            Self::Track(t) => Item::Track(t.clone()),
        }
    }
}

/// Computes instant zero-network local search suggestions from loaded library models,
/// smart playlists, favorites, recent plays, and recent searches, using pre-normalized strings
/// and deferred clones.
pub fn local_suggestions_indexed(
    query: &str,
    sources: &LocalSearchSources<'_>,
    index: &LibrarySearchIndex,
    recommender: &Recommender,
) -> SearchSuggestions {
    let norm_q = normalize_query(query);
    if norm_q.is_empty() {
        return SearchSuggestions::default();
    }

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
    let mut add_term = |raw: &str, norm_key: &str, score: f32| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || norm_key.is_empty() || norm_key == norm_q {
            return;
        }
        let seq = order_seq;
        order_seq += 1;
        if let Some((existing, best_score, best_seq)) = term_scores.get_mut(norm_key) {
            if score > *best_score {
                *existing = trimmed.to_string();
                *best_score = score;
                *best_seq = seq;
            }
        } else {
            term_scores.insert(norm_key.to_string(), (trimmed.to_string(), score, seq));
        }
    };

    // 1. Recent searches (strong boost within tier).
    for (idx, saved) in sources.recent_searches.iter().enumerate() {
        let norm_saved = normalize_query(saved);
        if let Some(base) = match_tier_score_norm(&norm_saved, &norm_q) {
            let recency = (10.0 - idx as f32 * 0.7).max(1.0);
            add_term(saved, &norm_saved, base + recency + 8.0);
        }
    }

    let mut hit_candidates: Vec<(f32, LocalHitRef<'_>)> = Vec::new();

    // 2. Library artists.
    for (artist, norm_name) in sources.artists.iter().zip(&index.artists) {
        if let Some(base) = match_tier_score_norm(norm_name, &norm_q) {
            let aff = recommender
                .artist_affinity_score_public(&artist.name)
                .clamp(-3.0, 8.0);
            let score = base + aff * 0.6 + 6.0;
            add_term(&artist.name, norm_name, score);
            hit_candidates.push((score, LocalHitRef::Artist(artist)));
        }
    }

    // 3. Library albums.
    for (album, (norm_title, norm_artist)) in sources.albums.iter().zip(&index.albums) {
        if let Some(base) = multi_field_match_score_norm(&norm_q, &[norm_title, norm_artist]) {
            let aff = recommender
                .artist_affinity_score_public(&album.artist)
                .clamp(-3.0, 8.0);
            let score = base + aff * 0.4 + 3.0;
            if match_tier_score_norm(norm_title, &norm_q).is_some() {
                add_term(&album.title, norm_title, score);
            }
            hit_candidates.push((score, LocalHitRef::Album(album)));
        }
    }

    // 4. Library playlists (user's own playlists are high-intent hits!).
    for (playlist, (norm_title, _)) in sources.playlists.iter().zip(&index.playlists) {
        if let Some(base) = match_tier_score_norm(norm_title, &norm_q) {
            let boost = if playlist.is_library { 8.0 } else { 3.0 };
            let score = base + boost;
            add_term(&playlist.title, norm_title, score);
            hit_candidates.push((score, LocalHitRef::Playlist(playlist)));
        }
    }

    // 5. Smart playlists (as term completions).
    for sp in sources.smart_playlists {
        let norm_name = normalize_query(&sp.name);
        if let Some(base) = match_tier_score_norm(&norm_name, &norm_q) {
            add_term(&sp.name, &norm_name, base + 5.0);
        }
    }

    // 6. Library songs (pre-normalized scan, zero Track clones until top slice).
    for (track, (norm_title, norm_artist, _)) in sources.songs.iter().zip(&index.songs) {
        if !track.playable() {
            continue;
        }
        if let Some(base) = multi_field_match_score_norm(&norm_q, &[norm_title, norm_artist]) {
            let fav = if sources.favorites.contains(&track.id) {
                10.0
            } else {
                0.0
            };
            let recent = if recent_completed_ids.contains(track.id.as_str()) {
                4.0
            } else if recent_skipped_ids.contains(track.id.as_str()) {
                -3.0
            } else {
                0.0
            };
            let score = base + fav + recent;
            if match_tier_score_norm(norm_title, &norm_q).is_some() {
                add_term(&track.title, norm_title, score - 1.0);
            }
            hit_candidates.push((score, LocalHitRef::Track(track)));
        }
    }

    let mut ranked_terms: Vec<(String, f32, usize)> = term_scores.into_values().collect();
    ranked_terms.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.cmp(&b.2))
    });
    let terms = ranked_terms
        .into_iter()
        .take(MAX_SUGGESTION_TERMS)
        .map(|(t, _, _)| t)
        .collect();

    hit_candidates.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.title().cmp(b.1.title()))
    });
    let keep_editions = query_names_edition(&norm_q);
    let top_items: Vec<Item> = hit_candidates
        .into_iter()
        .take(MAX_SUGGESTION_TOP * 4)
        .map(|(_, r)| r.to_item())
        .collect();
    let top = dedupe_items_with(top_items, keep_editions)
        .into_iter()
        .take(MAX_SUGGESTION_TOP)
        .collect();

    SearchSuggestions { terms, top }
}

/// True when a local suggestion hit is a strong exact or prefix match on its own title/name,
/// justifying keeping it anchored ahead of remote catalog hits.
fn is_strong_local_hit(norm_q: &str, item: &Item) -> bool {
    match_tier_score(item.title(), norm_q).is_some_and(|s| s >= STRONG_LOCAL_HIT_THRESHOLD)
}

/// Merges instant local suggestions with async remote Apple Music suggestions:
/// - Deduplicates identical song/album editions from Apple's `search/suggestions` (e.g. multiple
///   copies of "Blinding Lights" no longer crowd out The Weeknd!).
/// - Keeps strong local matches (matching recent searches, your own playlists, exact/prefix
///   library hits) anchored smoothly while letting Apple's top catalog hits shine for general
///   discovery queries.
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

    // Blend terms (max 5):
    // 1. Up to 2 matching recent searches (non-exact)
    // 2. Remote Apple Music terms (best live completions!)
    // 3. Strong local prefix completions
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
        if key.is_empty() || key == norm_q {
            return;
        }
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

    // If remote hasn't arrived yet, fill immediately with strong local prefix terms so the dialog
    // feels instant; when remote arrives, remote completions interleave right after recent hits
    // and strong local prefix matches!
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

    // Deduplicate remote top hits first so duplicate song editions don't waste slots.
    let remote_top: Vec<Item> = remote
        .map(|r| dedupe_items(r.top.clone()))
        .unwrap_or_default();

    // Blend top results (max 6):
    // 1. Up to 2 STRONG local library hits (exact/prefix title match — upgrading missing artwork
    //    from matching remote hit so library items look crisp).
    // 2. Deduplicated remote catalog top hits.
    // 3. Remaining local library hits.
    let mut top = Vec::with_capacity(MAX_SUGGESTION_TOP);
    let mut seen_ids: HashSet<(&'static str, String)> = HashSet::new();
    let mut seen_keys: HashSet<(&'static str, String)> = HashSet::new();
    // Collapse library (`r.*`) <-> catalog artist overlaps by normalized name without merging
    // two distinct artwork-bearing catalog homonym artists (e.g. two bands named "Nirvana").
    let mut seen_lib_artists: HashSet<String> = HashSet::new();
    let mut seen_cat_artists: HashSet<String> = HashSet::new();

    let mut push_item = |item: &Item| -> bool {
        if top.len() >= MAX_SUGGESTION_TOP {
            return false;
        }
        let id_key = (item_kind_tag(item), item.id().to_string());
        let dk = item_canonical_key(item);
        if seen_ids.contains(&id_key) || (!dk.1.is_empty() && seen_keys.contains(&dk)) {
            return false;
        }
        if let Item::Artist(a) = item {
            let norm = normalize_artist(&a.name);
            let is_lib = a.id.starts_with("r.");
            if !norm.is_empty() {
                if is_lib && seen_cat_artists.contains(&norm) {
                    return false;
                }
                if !is_lib && seen_lib_artists.contains(&norm) {
                    return false;
                }
                if is_lib {
                    seen_lib_artists.insert(norm);
                } else {
                    seen_cat_artists.insert(norm);
                }
            }
        }
        seen_ids.insert(id_key);
        if !dk.1.is_empty() {
            seen_keys.insert(dk);
        }
        top.push(item.clone());
        true
    };

    let mut anchored_local = 0usize;
    for item in &local.top {
        if anchored_local >= 2 {
            break;
        }
        if !is_strong_local_hit(&norm_q, item) {
            continue;
        }
        let chosen = if item.artwork().is_none()
            && let Some(matched) = remote_top.iter().find(|r| {
                (item_kind_tag(r) == item_kind_tag(item) && r.id() == item.id())
                    || item_canonical_key(r) == item_canonical_key(item)
                    || matches!(
                        (item, r),
                        (Item::Artist(a), Item::Artist(b))
                            if normalize_artist(&a.name) == normalize_artist(&b.name)
                    )
            })
            && matched.artwork().is_some()
        {
            matched
        } else {
            item
        };
        if push_item(chosen) {
            anchored_local += 1;
        }
    }

    for item in &remote_top {
        push_item(item);
    }

    for item in &local.top {
        push_item(item);
    }

    SearchSuggestions { terms, top }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Artwork, Availability};

    fn mk_track(id: &str, title: &str, artist: &str, album: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            availability: Availability::Available,
            artwork: Some(Artwork {
                url_template: "https://example.test/{w}x{h}.jpg".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn mk_artist(id: &str, name: &str, has_art: bool) -> Artist {
        Artist {
            id: id.into(),
            name: name.into(),
            artwork: has_art.then(|| Artwork {
                url_template: "https://example.test/{w}x{h}.jpg".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn mk_album(id: &str, title: &str, artist: &str) -> Album {
        Album {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            artwork: Some(Artwork {
                url_template: "https://example.test/{w}x{h}.jpg".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn kanye_runaway_promotes_kanye_west_above_aurora() {
        let aurora_song = mk_track("1", "Runaway", "AURORA", "All My Demons");
        let aurora_artist = mk_artist("a1", "AURORA", true);
        let kanye_song = mk_track(
            "2",
            "Runaway (feat. Pusha T)",
            "Kanye West",
            "My Beautiful Dark Twisted Fantasy",
        );
        let kanye_artist = mk_artist("a2", "Kanye West", true);
        let raw = SearchResults {
            top: vec![
                Item::Track(aurora_song.clone()),
                Item::Artist(aurora_artist.clone()),
                Item::Track(kanye_song.clone()),
                Item::Artist(kanye_artist.clone()),
            ],
            songs: vec![aurora_song.clone(), kanye_song.clone(), aurora_song],
            artists: vec![aurora_artist, kanye_artist],
            ..Default::default()
        };
        let refined = refine_catalog_results("kanye runaway", raw, &HashSet::new());
        assert_eq!(refined.top[0].id(), "2", "Kanye's Runaway must lead top");
        assert_eq!(refined.songs[0].id, "2", "Kanye's Runaway must lead songs");
        assert_eq!(refined.songs.len(), 2, "duplicate AURORA copy collapsed");
    }

    #[test]
    fn deduplicates_identical_song_editions_while_keeping_remixes_and_live() {
        let mut clean = mk_track(
            "1",
            "Blinding Lights",
            "The Weeknd",
            "Blinding Lights - Single",
        );
        clean.explicit = false;
        let mut album_ver = mk_track("2", "Blinding Lights", "The Weeknd", "After Hours");
        album_ver.explicit = true;
        let remix = mk_track(
            "3",
            "Blinding Lights (Remix)",
            "The Weeknd",
            "Blinding Lights (Remix) - Single",
        );
        let live = mk_track("4", "Blinding Lights (Live)", "The Weeknd", "Live at SoFi");
        let raw = SearchResults {
            songs: vec![clean, album_ver, remix, live],
            ..Default::default()
        };
        let refined = refine_catalog_results("blinding lights", raw, &HashSet::new());
        let ids: Vec<&str> = refined.songs.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["2", "3", "4"]);
    }

    #[test]
    fn the_end_of_the_world_promotes_exact_matches_over_partial_hits() {
        let s1 = mk_track(
            "1",
            "The End Of The World (From \"Avengers: Doomsday\")",
            "SIENNA SPIRO",
            "Single",
        );
        let s1_dup = mk_track(
            "2",
            "The End Of The World (From \"Avengers: Doomsday\")",
            "SIENNA SPIRO",
            "Single",
        );
        let noise = mk_track("3", "How In The World", "Family Force 5", "Dance Or Die");
        let skeeter = mk_track(
            "4",
            "The End of the World",
            "Skeeter Davis",
            "The Essential",
        );
        let miley = mk_track(
            "5",
            "End of the World",
            "Miley Cyrus",
            "Something Beautiful",
        );
        let raw = SearchResults {
            songs: vec![s1, s1_dup, noise, skeeter, miley],
            ..Default::default()
        };
        let refined = refine_catalog_results("the end of the world", raw, &HashSet::new());
        let pos_skeeter = refined.songs.iter().position(|t| t.id == "4").unwrap();
        let pos_miley = refined.songs.iter().position(|t| t.id == "5").unwrap();
        let pos_noise = refined.songs.iter().position(|t| t.id == "3").unwrap();
        assert_eq!(refined.songs.len(), 4, "duplicate Sienna Spiro collapsed");
        assert!(pos_skeeter < pos_noise);
        assert!(pos_miley < pos_noise);
    }

    #[test]
    fn artist_prefix_query_surfaces_artist_above_single_song_but_exact_song_keeps_hero() {
        let tame = mk_artist("290242959", "Tame Impala", true);
        let loser = mk_track("1", "Loser", "Tame Impala", "Deadbeat");
        let less = mk_track("2", "The Less I Know the Better", "Tame Impala", "Currents");
        let raw = SearchResults {
            top: vec![Item::Track(loser.clone()), Item::Artist(tame.clone())],
            songs: vec![loser, less],
            artists: vec![tame],
            ..Default::default()
        };
        let refined = refine_catalog_results("tame", raw, &HashSet::new());
        assert!(
            matches!(&refined.top[0], Item::Artist(a) if a.name == "Tame Impala"),
            "tame should lead with Tame Impala artist, got {:?}",
            refined.top[0]
        );

        // Exact song match ("nights") keeps song first even when artist is in top.
        let frank = mk_artist("442122051", "Frank Ocean", true);
        let nights = mk_track("10", "Nights", "Frank Ocean", "Blonde");
        let raw_nights = SearchResults {
            top: vec![Item::Track(nights.clone()), Item::Artist(frank.clone())],
            songs: vec![nights],
            artists: vec![frank],
            ..Default::default()
        };
        let refined_nights = refine_catalog_results("nights", raw_nights, &HashSet::new());
        assert!(matches!(&refined_nights.top[0], Item::Track(t) if t.title == "Nights"));
    }

    #[test]
    fn spam_duplicate_artists_are_collapsed_and_artworkless_demoted() {
        let weeknd = mk_artist("1", "The Weeknd", true);
        let spam1 = mk_artist("2", "Blinding Lights", false);
        let spam2 = mk_artist("3", "Blinding Lights", true);
        let spam3 = mk_artist("4", "Blinding Lights", false);
        let raw = SearchResults {
            artists: vec![weeknd, spam1, spam2, spam3],
            ..Default::default()
        };
        let refined = refine_catalog_results("blinding lights", raw, &HashSet::new());
        assert_eq!(refined.artists.len(), 2);
        assert!(refined.artists.iter().any(|a| a.id == "3"));
    }

    #[test]
    fn local_library_search_matches_multi_word_typos_and_smart_playlists() {
        let songs = vec![
            mk_track("s1", "Nights", "Frank Ocean", "Blonde"),
            mk_track("s2", "Creep", "Radiohead", "Pablo Honey"),
        ];
        let albums = vec![mk_album("al1", "Blonde", "Frank Ocean")];
        let artists = vec![
            mk_artist("ar1", "Frank Ocean", true),
            mk_artist("ar2", "Radiohead", true),
        ];
        let playlists = vec![Playlist {
            id: "p.1".into(),
            title: "SANGEET".into(),
            is_library: true,
            in_library: true,
            ..Default::default()
        }];
        let smart = vec![SmartPlaylist {
            id: "sp.1".into(),
            name: "Most Played".into(),
            description: String::new(),
            match_mode: crate::smart_playlist::MatchMode::All,
            rules: Vec::new(),
            limit: None,
        }];
        let sources = LocalSearchSources {
            songs: &songs,
            albums: &albums,
            artists: &artists,
            playlists: &playlists,
            smart_playlists: &smart,
            recent_searches: &[],
            favorites: &HashSet::new(),
        };
        let rec = Recommender::in_memory();

        // Multi-word across artist + album.
        let res = search_library("frank blonde", &sources, &rec);
        assert_eq!(res.results.albums[0].title, "Blonde");
        assert_eq!(res.results.songs[0].title, "Nights");

        // Single-edit typo tolerance.
        let typo = search_library("radiohed", &sources, &rec);
        assert_eq!(typo.results.artists[0].name, "Radiohead");

        // User's own playlist & smart playlist.
        let mine = search_library("sangeet", &sources, &rec);
        assert_eq!(mine.results.playlists[0].title, "SANGEET");
        let sp_res = search_library("most played", &sources, &rec);
        assert_eq!(sp_res.smart_playlists[0].name, "Most Played");
    }

    #[test]
    fn blend_suggestions_deduplicates_remote_and_does_not_let_weak_local_beat_catalog() {
        let weak_local = mk_track("local-1", "Statement Piece", "Other Artist", "Album");
        let local = SearchSuggestions {
            terms: vec!["Statement Piece".into()],
            top: vec![Item::Track(weak_local)],
        };
        let tame = mk_artist("a1", "Tame Impala", true);
        let bl1 = mk_track("b1", "Blinding Lights", "The Weeknd", "Single");
        let bl2 = mk_track("b2", "Blinding Lights", "The Weeknd", "After Hours");
        let remote = SearchSuggestions {
            terms: vec!["tame".into(), "tame impala".into()],
            top: vec![Item::Artist(tame), Item::Track(bl1), Item::Track(bl2)],
        };
        let blended = blend_suggestions("tame", &local, Some(&remote), &[]);
        assert_eq!(
            blended.terms[0], "tame impala",
            "exact echo 'tame' stripped"
        );
        assert!(
            matches!(&blended.top[0], Item::Artist(a) if a.name == "Tame Impala"),
            "weak substring local hit must not outrank Tame Impala"
        );
        // Duplicate Blinding Lights copies collapsed to 1.
        assert_eq!(
            blended
                .top
                .iter()
                .filter(|it| it.title() == "Blinding Lights")
                .count(),
            1
        );
    }

    #[test]
    fn explicit_edition_query_keeps_deluxe_album_and_distinct_homonym_artists_stay_separate() {
        let mut standard = mk_album("a1", "1989", "Taylor Swift");
        standard.in_library = true;
        let deluxe = mk_album("a2", "1989 (Deluxe Edition)", "Taylor Swift");
        let nirvana_us = mk_artist("ar-us", "Nirvana", true);
        let nirvana_uk = mk_artist("ar-uk", "Nirvana", true);
        let nirvana_spam = mk_artist("ar-spam", "Nirvana", false);

        let raw = SearchResults {
            albums: vec![standard, deluxe],
            artists: vec![nirvana_us, nirvana_uk, nirvana_spam],
            ..Default::default()
        };
        let refined = refine_catalog_results("1989 deluxe", raw, &HashSet::new());
        assert!(
            refined.albums.iter().any(|a| a.id == "a2"),
            "searching '1989 deluxe' must keep Deluxe Edition even when standard '1989' is in library"
        );
        assert_eq!(
            refined.artists.len(),
            2,
            "two distinct artwork-bearing 'Nirvana' artists must both survive while artworkless stub merges"
        );
        assert!(refined.artists.iter().any(|a| a.id == "ar-us"));
        assert!(refined.artists.iter().any(|a| a.id == "ar-uk"));
    }

    #[test]
    fn blend_suggestions_collapses_library_artist_with_matching_catalog_artist() {
        let mut lib_with_cat = mk_artist("r.tame1", "Tame Impala", true);
        lib_with_cat.catalog_id = Some("290242959".into());
        let lib_without_cat = mk_artist("r.tame2", "Tame Impala", true);
        let cat = mk_artist("290242959", "Tame Impala", true);

        for local_artist in [lib_with_cat, lib_without_cat] {
            let local = SearchSuggestions {
                terms: vec!["Tame Impala".into()],
                top: vec![Item::Artist(local_artist)],
            };
            let remote = SearchSuggestions {
                terms: vec!["tame impala".into()],
                top: vec![Item::Artist(cat.clone())],
            };
            let blended = blend_suggestions("tame", &local, Some(&remote), &[]);
            assert_eq!(
                blended
                    .top
                    .iter()
                    .filter(|it| matches!(it, Item::Artist(a) if a.name == "Tame Impala"))
                    .count(),
                1,
                "library and catalog copies of the same artist must not duplicate in suggestions"
            );
        }

        // Two distinct catalog homonym artists still stay separate in blended suggestions.
        let nirvana_us = mk_artist("111", "Nirvana", true);
        let nirvana_uk = mk_artist("222", "Nirvana", true);
        let blended_homonym = blend_suggestions(
            "nirvana",
            &SearchSuggestions::default(),
            Some(&SearchSuggestions {
                terms: Vec::new(),
                top: vec![Item::Artist(nirvana_us), Item::Artist(nirvana_uk)],
            }),
            &[],
        );
        assert_eq!(blended_homonym.top.len(), 2);
    }
}
