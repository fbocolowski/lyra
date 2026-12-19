//! Client-side library ordering and filtering.
//!
//! Apple's public API docs omit `dateAdded` on `library-songs` attributes, so `lyra-apple`
//! requests library songs with Apple Music Web's `sort=-dateAdded` and reads parent
//! `library-albums.dateAdded` as well; all other sorts run client-side on the loaded lists.
//!
//! Comparisons follow the Music app: case- and diacritic-insensitive, and a leading
//! article (`The `, `A `, `An `) is ignored so "The Beatles" sorts with B.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;

use lyra_core::{Album, Artist, Playlist, Track};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlbumSort {
    #[default]
    Title,
    Artist,
    RecentlyAdded,
    ReleaseDate,
}

impl AlbumSort {
    pub fn label(self) -> &'static str {
        match self {
            AlbumSort::Title => "Title",
            AlbumSort::Artist => "Artist",
            AlbumSort::RecentlyAdded => "Recently Added",
            AlbumSort::ReleaseDate => "Release Date",
        }
    }

    /// Dates start newest-first, the way Music opens Recently Added.
    pub fn starts_descending(self) -> bool {
        matches!(self, AlbumSort::RecentlyAdded)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SongSort {
    #[default]
    Title,
    Artist,
    Album,
    Duration,
    DateAdded,
}

impl SongSort {
    pub fn label(self) -> &'static str {
        match self {
            SongSort::Title => "Title",
            SongSort::Artist => "Artist",
            SongSort::Album => "Album",
            SongSort::Duration => "Duration",
            SongSort::DateAdded => "Date Added",
        }
    }

    pub fn starts_descending(self) -> bool {
        matches!(self, SongSort::DateAdded)
    }
}

/// Library artists are alphabetical. Direction flips the same name key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtistSort {
    #[default]
    Name,
}

impl ArtistSort {
    pub fn label(self) -> &'static str {
        match self {
            ArtistSort::Name => "Name",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistSort {
    #[default]
    Manual,
    Title,
    Artist,
    Album,
    Duration,
    DateAdded,
}

impl PlaylistSort {
    pub fn label(self) -> &'static str {
        match self {
            PlaylistSort::Manual => "Playlist Order",
            PlaylistSort::Title => "Title",
            PlaylistSort::Artist => "Artist",
            PlaylistSort::Album => "Album",
            PlaylistSort::Duration => "Duration",
            PlaylistSort::DateAdded => "Date Added",
        }
    }

    pub fn starts_descending(self) -> bool {
        matches!(self, PlaylistSort::DateAdded)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistsSort {
    #[default]
    Default,
    Title,
    Curator,
}

impl PlaylistsSort {
    pub fn label(self) -> &'static str {
        match self {
            PlaylistsSort::Default => "Default",
            PlaylistsSort::Title => "Title",
            PlaylistsSort::Curator => "Curator",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistsViewMode {
    #[default]
    Grid,
    List,
}

/// Persisted library sort. Missing fields (and a missing object in older prefs) stay
/// at these defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySort {
    pub albums: AlbumSort,
    pub songs: SongSort,
    pub artists: ArtistSort,
    pub albums_desc: bool,
    pub songs_desc: bool,
    pub artists_desc: bool,
    pub playlist_tracks: PlaylistSort,
    pub playlist_tracks_desc: bool,
    pub playlists: PlaylistsSort,
    pub playlists_desc: bool,
    pub playlists_view: PlaylistsViewMode,
}

#[cfg(test)]
fn gather<T: Clone>(items: &[T], idx: Vec<usize>) -> Vec<T> {
    idx.into_iter().map(|i| items[i].clone()).collect()
}

#[cfg(test)]
pub fn prepare_albums(albums: &[Album], sort: AlbumSort, desc: bool, query: &str) -> Vec<Album> {
    gather(albums, prepare_album_indices(albums, sort, desc, query))
}

#[cfg(test)]
pub fn prepare_tracks(tracks: &[Track], sort: SongSort, desc: bool, query: &str) -> Vec<Track> {
    gather(tracks, prepare_track_indices(tracks, sort, desc, query))
}

#[cfg(test)]
pub fn prepare_artists(
    artists: &[Artist],
    sort: ArtistSort,
    desc: bool,
    query: &str,
) -> Vec<Artist> {
    gather(artists, prepare_artist_indices(artists, sort, desc, query))
}

fn filter_indices<T>(
    items: &[T],
    query: &str,
    matches: impl Fn(&FoldedQuery, &T) -> bool,
) -> Vec<usize> {
    let q = FoldedQuery::new(query);
    (0..items.len())
        .filter(|&i| matches(&q, &items[i]))
        .collect()
}

/// Returns filtered and sorted indices into `albums` without cloning any `Album`.
pub fn prepare_album_indices(
    albums: &[Album],
    sort: AlbumSort,
    desc: bool,
    query: &str,
) -> Vec<usize> {
    let mut indices = filter_indices(albums, query, |q, a| q.matches_any(&[&a.title, &a.artist]));
    sort_album_indices(&mut indices, albums, sort, desc);
    indices
}

/// Returns filtered and sorted indices into `tracks` without cloning any `Track`.
pub fn prepare_track_indices(
    tracks: &[Track],
    sort: SongSort,
    desc: bool,
    query: &str,
) -> Vec<usize> {
    let mut indices = filter_indices(tracks, query, |q, t| {
        q.matches_any(&[&t.title, &t.artist, &t.album])
    });
    sort_track_indices(&mut indices, tracks, sort, desc);
    indices
}

/// Returns filtered and sorted indices into `artists` without cloning any `Artist`.
pub fn prepare_artist_indices(
    artists: &[Artist],
    sort: ArtistSort,
    desc: bool,
    query: &str,
) -> Vec<usize> {
    let mut indices = filter_indices(artists, query, |q, a| q.matches_any(&[&a.name]));
    sort_artist_indices(&mut indices, artists, sort, desc);
    indices
}

/// Returns filtered and sorted indices into a playlist's `tracks` without cloning any `Track`.
///
/// Filters case- and diacritic-insensitively across `title`, `artist`, and `album`.
/// [`PlaylistSort::Manual`] preserves playlist order (reversed when `desc` is true);
/// all other sorts reuse Music-style leading-article-ignoring comparisons.
pub fn prepare_playlist_track_indices(
    tracks: &[Track],
    sort: PlaylistSort,
    desc: bool,
    query: &str,
) -> Vec<usize> {
    let mut indices = filter_indices(tracks, query, |q, t| {
        q.matches_any(&[&t.title, &t.artist, &t.album])
    });
    match sort {
        PlaylistSort::Manual => {
            if desc {
                indices.reverse();
            }
        }
        PlaylistSort::Title => sort_track_indices(&mut indices, tracks, SongSort::Title, desc),
        PlaylistSort::Artist => sort_track_indices(&mut indices, tracks, SongSort::Artist, desc),
        PlaylistSort::Album => sort_track_indices(&mut indices, tracks, SongSort::Album, desc),
        PlaylistSort::Duration => {
            sort_track_indices(&mut indices, tracks, SongSort::Duration, desc)
        }
        PlaylistSort::DateAdded => {
            sort_tracks_by_date_added(&mut indices, tracks, desc, false);
        }
    }
    indices
}

/// Returns filtered and sorted indices into `playlists` without cloning any `Playlist`.
pub fn prepare_playlist_indices(
    playlists: &[Playlist],
    sort: PlaylistsSort,
    desc: bool,
    query: &str,
) -> Vec<usize> {
    let mut indices = filter_indices(playlists, query, |q, p| {
        q.matches_any(&[&p.title, &p.curator])
    });
    match sort {
        PlaylistsSort::Default => {
            if desc {
                indices.reverse();
            }
        }
        PlaylistsSort::Title => sort_by_text(&mut indices, playlists, desc, |p| &p.title, None),
        PlaylistsSort::Curator => sort_by_text(
            &mut indices,
            playlists,
            desc,
            |p| &p.curator,
            Some(|p| &p.title),
        ),
    }
    indices
}

/// Returns the ID of the artist that sorts first under `(sort, desc)` in O(N) without cloning.
pub fn first_artist_id(artists: &[Artist], sort: ArtistSort, desc: bool) -> Option<&str> {
    match sort {
        ArtistSort::Name => artists
            .iter()
            .min_by(|a, b| cmp_text(&a.name, &b.name, desc))
            .map(|a| a.id.as_str()),
    }
}

fn sort_by_text<T>(
    indices: &mut [usize],
    items: &[T],
    desc: bool,
    key: impl Fn(&T) -> &str,
    tie: Option<fn(&T) -> &str>,
) {
    let mut keyed: Vec<(usize, String)> = indices
        .iter()
        .map(|&i| (i, music_sort_key(key(&items[i]))))
        .collect();
    keyed.sort_by(|a, b| {
        let primary = orient(a.1.cmp(&b.1), desc);
        match tie {
            Some(tie) => primary.then_with(|| cmp_text(tie(&items[a.0]), tie(&items[b.0]), false)),
            None => primary,
        }
    });
    for (dst, (idx, _)) in indices.iter_mut().zip(keyed) {
        *dst = idx;
    }
}

fn sort_album_indices(indices: &mut [usize], albums: &[Album], sort: AlbumSort, desc: bool) {
    match sort {
        AlbumSort::Title => sort_by_text(indices, albums, desc, |a| &a.title, None),
        AlbumSort::Artist => {
            sort_by_text(indices, albums, desc, |a| &a.artist, Some(|a| &a.title));
        }
        AlbumSort::RecentlyAdded => {
            indices.sort_by(|&a, &b| {
                cmp_date(
                    albums[a].date_added.as_deref(),
                    albums[b].date_added.as_deref(),
                    desc,
                )
                .then_with(|| cmp_text(&albums[a].title, &albums[b].title, false))
            });
        }
        AlbumSort::ReleaseDate => {
            let mut keyed: Vec<(usize, Option<Cow<'_, str>>)> = indices
                .iter()
                .map(|&i| (i, release_key(&albums[i])))
                .collect();
            keyed.sort_by(|a, b| {
                cmp_date(a.1.as_deref(), b.1.as_deref(), desc)
                    .then_with(|| cmp_text(&albums[a.0].title, &albums[b.0].title, false))
            });
            for (dst, (idx, _)) in indices.iter_mut().zip(keyed) {
                *dst = idx;
            }
        }
    }
}

fn sort_track_indices(indices: &mut [usize], tracks: &[Track], sort: SongSort, desc: bool) {
    match sort {
        SongSort::Title => sort_by_text(indices, tracks, desc, |t| &t.title, None),
        SongSort::Artist => sort_by_text(indices, tracks, desc, |t| &t.artist, Some(|t| &t.title)),
        SongSort::Album => sort_by_text(indices, tracks, desc, |t| &t.album, Some(|t| &t.title)),
        SongSort::Duration => {
            indices.sort_by(|&a, &b| {
                orient(tracks[a].duration_ms.cmp(&tracks[b].duration_ms), desc)
                    .then_with(|| cmp_text(&tracks[a].title, &tracks[b].title, false))
            });
        }
        SongSort::DateAdded => {
            sort_tracks_by_date_added(indices, tracks, desc, true);
        }
    }
}

/// Sorts `indices` by [`Track::date_added`].
///
/// When dates are equal or absent (e.g., multiple songs from the same library album, or
/// undated tracks when Apple omits `dateAdded`), falls back to arrival order rather than
/// alphabetical title order so `DateAdded` still honors server-side `sort=-dateAdded` (for
/// library songs, `newest_first_arrival = true`) or playlist append order (for playlists,
/// `newest_first_arrival = false`) and toggling direction visibly flips the list.
fn sort_tracks_by_date_added(
    indices: &mut [usize],
    tracks: &[Track],
    desc: bool,
    newest_first_arrival: bool,
) {
    let reverse_arrival = desc != newest_first_arrival;
    indices.sort_by(|&a, &b| {
        cmp_date(
            tracks[a].date_added.as_deref(),
            tracks[b].date_added.as_deref(),
            desc,
        )
        .then_with(|| orient(a.cmp(&b), reverse_arrival))
    });
}

fn sort_artist_indices(indices: &mut [usize], artists: &[Artist], sort: ArtistSort, desc: bool) {
    match sort {
        ArtistSort::Name => sort_by_text(indices, artists, desc, |a| &a.name, None),
    }
}

/// Per-window cache of sorted/filtered library indices so unchanged views do O(1) work per frame.
/// A slot is reused while the slice keeps its address, length and end ids, so call
/// [`clear`](Self::clear) whenever a library list is replaced: a new list can land at the old
/// one's address with the same ends and a different middle.
#[derive(Default)]
pub struct LibraryViewCache {
    generation: u64,
    albums: Option<MemoSlot<AlbumSort>>,
    songs: Option<MemoSlot<SongSort>>,
    artists: Option<MemoSlot<ArtistSort>>,
    playlists: Option<MemoSlot<PlaylistsSort>>,
    playlist_tracks: Option<PlaylistTracksSlot>,
}

struct PlaylistTracksSlot {
    playlist_id: String,
    slot: Option<MemoSlot<PlaylistSort>>,
}

struct MemoSlot<S> {
    ptr: usize,
    len: usize,
    first_id: String,
    last_id: String,
    sort: S,
    desc: bool,
    query: String,
    indices: Arc<[usize]>,
}

impl<S: Copy + Eq> MemoSlot<S> {
    fn get_or_build<T>(
        slot: &mut Option<Self>,
        items: &[T],
        id_of: impl Fn(&T) -> &str,
        (sort, desc, query): (S, bool, &str),
        build: impl FnOnce() -> Vec<usize>,
    ) -> Arc<[usize]> {
        let (ptr, len) = (items.as_ptr() as usize, items.len());
        let (first_id, last_id) = (
            items.first().map_or("", &id_of),
            items.last().map_or("", &id_of),
        );
        if let Some(s) = slot.as_ref()
            && s.ptr == ptr
            && s.len == len
            && s.sort == sort
            && s.desc == desc
            && s.query == query
            && s.first_id == first_id
            && s.last_id == last_id
        {
            return Arc::clone(&s.indices);
        }
        let indices: Arc<[usize]> = build().into();
        *slot = Some(Self {
            ptr,
            len,
            first_id: first_id.to_string(),
            last_id: last_id.to_string(),
            sort,
            desc,
            query: query.to_string(),
            indices: Arc::clone(&indices),
        });
        indices
    }
}

impl LibraryViewCache {
    /// Forgets every cached view; the next frame sorts again.
    pub fn clear(&mut self) {
        let next = self.generation.wrapping_add(1);
        *self = Self {
            generation: next,
            ..Self::default()
        };
    }

    /// Monotonic counter bumped on every [`clear`](Self::clear) so virtualized list
    /// version keys invalidate even when an allocator reuses a slice or `Arc` address.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn albums(&mut self, a: &[Album], s: AlbumSort, d: bool, q: &str) -> Arc<[usize]> {
        MemoSlot::get_or_build(
            &mut self.albums,
            a,
            |x| &x.id,
            (s, d, q),
            || prepare_album_indices(a, s, d, q),
        )
    }

    pub fn tracks(&mut self, t: &[Track], s: SongSort, d: bool, q: &str) -> Arc<[usize]> {
        MemoSlot::get_or_build(
            &mut self.songs,
            t,
            |x| &x.id,
            (s, d, q),
            || prepare_track_indices(t, s, d, q),
        )
    }

    pub fn artists(&mut self, a: &[Artist], s: ArtistSort, d: bool, q: &str) -> Arc<[usize]> {
        MemoSlot::get_or_build(
            &mut self.artists,
            a,
            |x| &x.id,
            (s, d, q),
            || prepare_artist_indices(a, s, d, q),
        )
    }

    pub fn playlists(
        &mut self,
        p: &[Playlist],
        s: PlaylistsSort,
        d: bool,
        q: &str,
    ) -> Arc<[usize]> {
        MemoSlot::get_or_build(
            &mut self.playlists,
            p,
            |x| &x.id,
            (s, d, q),
            || prepare_playlist_indices(p, s, d, q),
        )
    }

    pub fn playlist_tracks(
        &mut self,
        playlist_id: &str,
        t: &[Track],
        s: PlaylistSort,
        d: bool,
        q: &str,
    ) -> Arc<[usize]> {
        if self
            .playlist_tracks
            .as_ref()
            .is_some_and(|cached| cached.playlist_id != playlist_id)
        {
            self.playlist_tracks = None;
        }
        let entry = self
            .playlist_tracks
            .get_or_insert_with(|| PlaylistTracksSlot {
                playlist_id: playlist_id.to_string(),
                slot: None,
            });
        MemoSlot::get_or_build(
            &mut entry.slot,
            t,
            |x| &x.id,
            (s, d, q),
            || prepare_playlist_track_indices(t, s, d, q),
        )
    }
}

#[cfg(test)]
pub fn album_matches(album: &Album, query: &str) -> bool {
    FoldedQuery::new(query).matches_any(&[&album.title, &album.artist])
}

#[cfg(test)]
pub fn track_matches(track: &Track, query: &str) -> bool {
    FoldedQuery::new(query).matches_any(&[&track.title, &track.artist, &track.album])
}

const LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

/// Zero-allocation section index letter after article and diacritic folding. Digits and symbols are `#`.
pub fn section_letter_str(name: &str) -> &'static str {
    for ch in strip_article(name.trim()).chars() {
        let folded = if ch.is_ascii() {
            ch.is_ascii_alphanumeric().then(|| ch.to_ascii_lowercase())
        } else if ('\u{0300}'..='\u{036F}').contains(&ch) {
            None
        } else if let Some(s) = fold_latin(ch) {
            s.chars().find(|c| c.is_ascii_alphanumeric())
        } else {
            ch.to_lowercase().find(|c| c.is_ascii_alphanumeric())
        };
        if let Some(c) = folded {
            return if c.is_ascii_alphabetic() {
                LETTERS[(c as u8 - b'a') as usize]
            } else {
                "#"
            };
        }
    }
    "#"
}

/// Sort key: articles stripped, case and diacritics folded.
pub fn music_sort_key(value: &str) -> String {
    music_fold(strip_article(value.trim()))
}

/// Filter key: case and diacritics folded. Articles stay, so typing "the" still hits them.
pub fn music_fold(value: &str) -> String {
    if value.is_ascii() {
        return value.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        push_folded(&mut out, ch);
    }
    out
}

/// Pre-folded search query so filtering an entire library folds the needle once.
struct FoldedQuery {
    folded: String,
    ascii: bool,
}

impl FoldedQuery {
    fn new(query: &str) -> Self {
        let folded = music_fold(query.trim());
        let ascii = folded.is_ascii();
        Self { folded, ascii }
    }

    fn matches_any(&self, fields: &[&str]) -> bool {
        if self.folded.is_empty() {
            return true;
        }
        if self.ascii {
            let needle = self.folded.as_bytes();
            return fields.iter().any(|field| {
                if field.is_ascii() {
                    ascii_contains_ci(field.as_bytes(), needle)
                } else {
                    music_fold(field).contains(&self.folded)
                }
            });
        }
        fields
            .iter()
            .any(|field| music_fold(field).contains(&self.folded))
    }
}

/// Zero-allocation case-insensitive ASCII substring check where `needle` is already lowercase.
fn ascii_contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let first = needle[0];
    let limit = haystack.len() - needle.len();
    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i + 1..i + needle.len()]
                .iter()
                .zip(&needle[1..])
                .all(|(h, &n)| h.to_ascii_lowercase() == n)
        {
            return true;
        }
    }
    false
}

fn strip_article(value: &str) -> &str {
    let bytes = value.as_bytes();
    for prefix in [b"the ".as_slice(), b"a ", b"an "] {
        if bytes.len() > prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return &value[prefix.len()..];
        }
    }
    value
}

fn fold_latin(c: char) -> Option<&'static str> {
    Some(match c {
        'Æ' | 'æ' => "ae",
        'Œ' | 'œ' => "oe",
        'ß' => "ss",
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => "a",
        'Ç' | 'ç' => "c",
        'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' => "e",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' => "i",
        'Ð' | 'ð' => "d",
        'Ñ' | 'ñ' => "n",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' => "u",
        'Ý' | 'Ÿ' | 'ý' | 'ÿ' => "y",
        'Þ' | 'þ' => "t",
        'Ł' | 'ł' => "l",
        _ => return None,
    })
}

fn push_folded(out: &mut String, c: char) {
    if ('\u{0300}'..='\u{036F}').contains(&c) {
        return;
    }
    if let Some(s) = fold_latin(c) {
        out.push_str(s);
    } else {
        for lower in c.to_lowercase() {
            out.push(lower);
        }
    }
}

fn cmp_text(a: &str, b: &str, desc: bool) -> Ordering {
    let sa = strip_article(a.trim());
    let sb = strip_article(b.trim());
    let ord = if sa.is_ascii() && sb.is_ascii() {
        sa.bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(sb.bytes().map(|b| b.to_ascii_lowercase()))
    } else {
        music_fold(sa).cmp(&music_fold(sb))
    };
    orient(ord, desc)
}

/// ISO-8601 strings sort lexicographically. A missing date stays last in either direction.
fn cmp_date(a: Option<&str>, b: Option<&str>, desc: bool) -> Ordering {
    match (nonempty(a), nonempty(b)) {
        (Some(a), Some(b)) => orient(a.cmp(b), desc),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

fn release_key(album: &Album) -> Option<Cow<'_, str>> {
    if let Some(date) = album
        .release_date
        .as_deref()
        .filter(|date| !date.is_empty())
    {
        return Some(Cow::Borrowed(date));
    }
    album
        .release_year
        .filter(|year| *year > 0)
        .map(|year| Cow::Owned(format!("{year:04}-00-00")))
}

fn orient(order: Ordering, desc: bool) -> Ordering {
    if desc { order.reverse() } else { order }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
        added: Option<&str>,
    ) -> Track {
        Track {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration_ms,
            date_added: added.map(str::to_string),
            ..Track::default()
        }
    }

    fn album(title: &str, artist: &str, release: Option<&str>, added: Option<&str>) -> Album {
        Album {
            title: title.into(),
            artist: artist.into(),
            release_date: release.map(str::to_string),
            date_added: added.map(str::to_string),
            ..Album::default()
        }
    }

    #[test]
    fn sort_ignores_case_diacritics_and_english_articles() {
        assert_eq!(music_sort_key("The Beatles"), music_sort_key("beatles"));
        assert_eq!(
            music_sort_key("A Tribe Called Quest"),
            music_sort_key("tribe called quest")
        );
        assert_eq!(music_sort_key("An Echo"), music_sort_key("echo"));
        assert_eq!(
            music_sort_key("THE SATELLITES"),
            music_sort_key("satellites")
        );
        assert_eq!(music_sort_key("The"), "the");
        assert_eq!(music_sort_key("A"), "a");
        assert_eq!(music_sort_key("Another"), "another");
        assert_eq!(music_sort_key("NAÏVE"), music_sort_key("naive"));
        assert_eq!(music_sort_key("Björk"), "bjork");
        assert_eq!(music_sort_key("Édith Piaf"), "edith piaf");

        assert_eq!(section_letter_str("The Satellites"), "S");
        assert_eq!(section_letter_str("Édith Piaf"), "E");
        assert_eq!(section_letter_str("10cc"), "#");
        assert_eq!(section_letter_str("Æon"), "A");

        let mut names = ["The Satellites", "Sable", "Édith Piaf", "björk"];
        names.sort_by_key(|name| music_sort_key(name));
        assert_eq!(names, ["björk", "Édith Piaf", "Sable", "The Satellites"]);
    }

    #[test]
    fn song_sort_and_filter() {
        let tracks = vec![
            track(
                "The Zephyr",
                "Édith",
                "Album",
                100,
                Some("2020-01-01T00:00:00Z"),
            ),
            track("alpha", "björk", "Naïve", 300, None),
            track(
                "Alpha",
                "Aurelie",
                "the Glow",
                200,
                Some("2024-05-01T00:00:00Z"),
            ),
        ];

        let by_title = prepare_tracks(&tracks, SongSort::Title, false, "");
        assert_eq!(
            by_title
                .iter()
                .map(|t| t.title.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "Alpha", "The Zephyr"]
        );

        let by_artist = prepare_tracks(&tracks, SongSort::Artist, false, "");
        assert_eq!(
            by_artist
                .iter()
                .map(|t| t.artist.as_str())
                .collect::<Vec<_>>(),
            ["Aurelie", "björk", "Édith"]
        );

        let by_album = prepare_tracks(&tracks, SongSort::Album, false, "");
        assert_eq!(
            by_album
                .iter()
                .map(|t| t.album.as_str())
                .collect::<Vec<_>>(),
            ["Album", "the Glow", "Naïve"]
        );

        let by_time = prepare_tracks(&tracks, SongSort::Duration, true, "");
        assert_eq!(
            by_time.iter().map(|t| t.duration_ms).collect::<Vec<_>>(),
            [300, 200, 100]
        );

        let by_added = prepare_tracks(&tracks, SongSort::DateAdded, true, "");
        assert_eq!(
            by_added
                .iter()
                .map(|t| t.date_added.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("2024-05-01T00:00:00Z"),
                Some("2020-01-01T00:00:00Z"),
                None
            ]
        );
        let by_added_asc = prepare_tracks(&tracks, SongSort::DateAdded, false, "");
        assert_eq!(
            by_added_asc[0].date_added.as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
        assert!(by_added_asc[2].date_added.is_none());

        assert!(track_matches(&tracks[1], "naive"));
        assert!(track_matches(&tracks[0], "the"));
        assert!(!track_matches(&tracks[2], "edith"));
        assert!(track_matches(&tracks[0], "edith"));
        assert!(track_matches(&tracks[2], "  GLOW "));
        assert!(track_matches(&tracks[0], "   "));
        let filtered = prepare_tracks(&tracks, SongSort::Title, false, "bjork");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].artist, "björk");
    }

    #[test]
    fn album_sort_uses_added_and_release_dates() {
        let albums = vec![
            album(
                "Midnight",
                "Neon",
                Some("2026-06-15"),
                Some("2024-01-01T00:00:00Z"),
            ),
            album("Glass", "Aurelie", Some("1999-03-02"), None),
            album("Zebra", "Sable", None, Some("2025-08-01T00:00:00Z")),
        ];
        let recent = prepare_albums(&albums, AlbumSort::RecentlyAdded, true, "");
        assert_eq!(
            recent.iter().map(|a| a.title.as_str()).collect::<Vec<_>>(),
            ["Zebra", "Midnight", "Glass"]
        );
        let released = prepare_albums(&albums, AlbumSort::ReleaseDate, false, "");
        assert_eq!(released[0].title, "Glass");
        assert_eq!(released[1].title, "Midnight");
        assert!(album_matches(&albums[0], "NEON"));
        assert!(!album_matches(&albums[1], "midnight"));

        let year_only = Album {
            title: "Early".into(),
            release_year: Some(1990),
            ..Album::default()
        };
        let dated = album("Later", "A", Some("2001-01-01"), None);
        let pair = prepare_albums(&[dated, year_only], AlbumSort::ReleaseDate, false, "");
        assert_eq!(pair[0].title, "Early");
    }

    #[test]
    fn artist_sort_and_filter_follow_the_name_key() {
        let artists = vec![
            Artist {
                name: "The Satellites".into(),
                ..Artist::default()
            },
            Artist {
                name: "Sable".into(),
                ..Artist::default()
            },
            Artist {
                name: "Édith Piaf".into(),
                ..Artist::default()
            },
        ];
        let shown = prepare_artists(&artists, ArtistSort::Name, false, "");
        assert_eq!(
            shown.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["Édith Piaf", "Sable", "The Satellites"]
        );
        assert_eq!(
            first_artist_id(&artists, ArtistSort::Name, false),
            Some(shown[0].id.as_str())
        );
        assert_eq!(section_letter_str(&shown[2].name), "S");
        let filtered = prepare_artists(&artists, ArtistSort::Name, false, "edith");
        assert_eq!(filtered.len(), 1);
        assert!(prepare_artists(&artists, ArtistSort::Name, false, "satellites").len() == 1);
    }

    #[test]
    fn library_sort_defaults_round_trip() {
        let defaults = LibrarySort::default();
        assert_eq!(defaults.albums, AlbumSort::Title);
        assert_eq!(defaults.songs, SongSort::Title);
        assert_eq!(defaults.artists, ArtistSort::Name);
        assert!(!defaults.albums_desc && !defaults.songs_desc && !defaults.artists_desc);
        assert!(AlbumSort::RecentlyAdded.starts_descending());
        assert!(SongSort::DateAdded.starts_descending());
        assert!(!SongSort::Title.starts_descending());

        let bare: LibrarySort = serde_json::from_str("{}").unwrap();
        assert_eq!(bare, defaults);
        let stored = LibrarySort {
            songs: SongSort::Artist,
            songs_desc: true,
            ..LibrarySort::default()
        };
        let json = serde_json::to_string(&stored).unwrap();
        assert!(json.contains("artist"));
        assert_eq!(serde_json::from_str::<LibrarySort>(&json).unwrap(), stored);
    }

    #[test]
    fn library_view_cache_reuses_and_invalidates_indices() {
        let mut albums = vec![
            Album {
                id: "1".into(),
                ..album("Zebra", "A", None, None)
            },
            Album {
                id: "2".into(),
                ..album("Alpha", "B", None, None)
            },
        ];
        assert_eq!(
            prepare_albums(&albums, AlbumSort::Title, false, "")
                .iter()
                .map(|a| a.title.as_str())
                .collect::<Vec<_>>(),
            ["Alpha", "Zebra"]
        );
        let mut cache = LibraryViewCache::default();
        let a = cache.albums(&albums, AlbumSort::Title, false, "");
        let b = cache.albums(&albums, AlbumSort::Title, false, "");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(&*a, &[1, 0]);
        let c = cache.albums(&albums, AlbumSort::Title, true, "");
        assert_eq!(&*c, &[0, 1]);
        let d = cache.albums(&albums, AlbumSort::Title, false, "alp");
        assert_eq!(&*d, &[1]);

        // Same address, length and ends, new contents: only a clear shows them.
        albums[1].title = "Zulu".into();
        cache.clear();
        let e = cache.albums(&albums, AlbumSort::Title, false, "");
        assert_eq!(&*e, &[0, 1]);
    }

    #[test]
    fn playlist_track_sort_and_filter_covers_manual_all_sorts_and_diacritics() {
        let tracks = vec![
            Track {
                id: "t0".into(),
                ..track(
                    "The Zephyr",
                    "Édith Piaf",
                    "Chansons",
                    180_000,
                    Some("2022-01-10T00:00:00Z"),
                )
            },
            Track {
                id: "t1".into(),
                ..track("Alpha", "Björk", "Naïve", 320_000, None)
            },
            Track {
                id: "t2".into(),
                ..track(
                    "A Beacon",
                    "Aurelie",
                    "The Glow",
                    120_000,
                    Some("2025-05-01T00:00:00Z"),
                )
            },
        ];

        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, ""),
            vec![0, 1, 2]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, true, ""),
            vec![2, 1, 0]
        );
        // Leading articles ignored: Alpha < Beacon < Zephyr
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Title, false, ""),
            vec![1, 2, 0]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Title, true, ""),
            vec![0, 2, 1]
        );
        // Artist: Aurelie < Björk < Édith Piaf
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Artist, false, ""),
            vec![2, 1, 0]
        );
        // Album: Chansons < The Glow < Naïve
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Album, false, ""),
            vec![0, 2, 1]
        );
        // Duration asc / desc
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Duration, false, ""),
            vec![2, 0, 1]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Duration, true, ""),
            vec![1, 0, 2]
        );
        // DateAdded: starts_descending, missing dates stay last in both directions
        assert!(PlaylistSort::DateAdded.starts_descending());
        assert!(!PlaylistSort::Manual.starts_descending());
        assert!(!PlaylistSort::Title.starts_descending());
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::DateAdded, true, ""),
            vec![2, 0, 1]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::DateAdded, false, ""),
            vec![0, 2, 1]
        );

        // Diacritic- and case-insensitive filtering across title, artist, album
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, "EDITH"),
            vec![0]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, "naive"),
            vec![1]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, "bjork"),
            vec![1]
        );
        assert_eq!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, "glow"),
            vec![2]
        );
        assert!(
            prepare_playlist_track_indices(&tracks, PlaylistSort::Manual, false, "no-such-song")
                .is_empty()
        );

        // Cache reuses for same playlist and invalidates when playlist_id changes
        let mut cache = LibraryViewCache::default();
        let first = cache.playlist_tracks("pl.a", &tracks, PlaylistSort::Title, false, "");
        let second = cache.playlist_tracks("pl.a", &tracks, PlaylistSort::Title, false, "");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(&*first, &[1, 2, 0]);
        let other = cache.playlist_tracks("pl.b", &tracks, PlaylistSort::Title, false, "");
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(&*other, &[1, 2, 0]);
    }

    #[test]
    fn playlists_sort_and_filter_covers_default_title_curator_and_cache() {
        let playlists = vec![
            Playlist {
                id: "p1".into(),
                title: "The Late Shift".into(),
                curator: "Édith".into(),
                ..Playlist::default()
            },
            Playlist {
                id: "p2".into(),
                title: "Ambient Study".into(),
                curator: "Apple Music".into(),
                ..Playlist::default()
            },
            Playlist {
                id: "p3".into(),
                title: "Midnight Run".into(),
                curator: "Björk".into(),
                ..Playlist::default()
            },
        ];

        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, false, ""),
            vec![0, 1, 2]
        );
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, true, ""),
            vec![2, 1, 0]
        );
        // Title ignoring leading article: Ambient Study < The Late Shift < Midnight Run
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Title, false, ""),
            vec![1, 0, 2]
        );
        // Curator: Apple Music < Björk < Édith
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Curator, false, ""),
            vec![1, 2, 0]
        );
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Curator, true, ""),
            vec![0, 2, 1]
        );
        // Filter by title or curator (case/diacritic-insensitive)
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, false, "edith"),
            vec![0]
        );
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, false, "AMBIENT"),
            vec![1]
        );
        assert_eq!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, false, "bjork"),
            vec![2]
        );
        assert!(
            prepare_playlist_indices(&playlists, PlaylistsSort::Default, false, "missing")
                .is_empty()
        );

        let mut cache = LibraryViewCache::default();
        let g0 = cache.generation();
        let a = cache.playlists(&playlists, PlaylistsSort::Title, false, "");
        let b = cache.playlists(&playlists, PlaylistsSort::Title, false, "");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(&*a, &[1, 0, 2]);
        cache.clear();
        assert_eq!(cache.generation(), g0 + 1);
    }

    #[test]
    fn date_added_sort_honors_arrival_order_when_dates_are_missing_or_tied() {
        // Library songs arriving newest-first from Apple `sort=-dateAdded` with no `date_added`:
        // DateAdded must NOT collapse to ascending Title order and must flip when direction toggles.
        let undated_songs = vec![
            track("Zebra", "Artist", "Album", 100, None),
            track("Middle", "Artist", "Album", 100, None),
            track("Alpha", "Artist", "Album", 100, None),
        ];
        assert_eq!(
            prepare_track_indices(&undated_songs, SongSort::Title, false, ""),
            vec![2, 1, 0]
        );
        assert_eq!(
            prepare_track_indices(&undated_songs, SongSort::DateAdded, true, ""),
            vec![0, 1, 2]
        );
        assert_eq!(
            prepare_track_indices(&undated_songs, SongSort::DateAdded, false, ""),
            vec![2, 1, 0]
        );

        // Equal album timestamps preserve newest-first arrival order on desc and reverse on asc.
        let tied_songs = vec![
            track("Zebra", "A", "Alb", 100, Some("2025-05-01T00:00:00Z")),
            track("Alpha", "A", "Alb", 100, Some("2025-05-01T00:00:00Z")),
            track("Older", "A", "Old", 100, Some("2024-01-01T00:00:00Z")),
        ];
        assert_eq!(
            prepare_track_indices(&tied_songs, SongSort::DateAdded, true, ""),
            vec![0, 1, 2]
        );
        assert_eq!(
            prepare_track_indices(&tied_songs, SongSort::DateAdded, false, ""),
            vec![2, 1, 0]
        );

        // Undated playlist tracks arrive oldest-first (playlist append order), so desc puts the
        // most recently appended track first and asc keeps original order.
        let undated_playlist = vec![
            track("Zebra", "Artist", "Album", 100, None),
            track("Middle", "Artist", "Album", 100, None),
            track("Alpha", "Artist", "Album", 100, None),
        ];
        assert_eq!(
            prepare_playlist_track_indices(&undated_playlist, PlaylistSort::DateAdded, true, ""),
            vec![2, 1, 0]
        );
        assert_eq!(
            prepare_playlist_track_indices(&undated_playlist, PlaylistSort::DateAdded, false, ""),
            vec![0, 1, 2]
        );
    }
}
