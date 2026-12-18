//! Offline stand-ins for [`Catalog`] and [`Playback`], for headless UI work and tests.
//! `image` returns procedurally generated record-sleeve PNG covers keyed by artwork index.

use crate::mock_art;
use crate::*;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

fn art(i: usize) -> Option<Artwork> {
    let (bg, fg, ink) = mock_art::palette_hex(i);
    Some(Artwork {
        url_template: format!("mock://art/{i}/{{w}}x{{h}}"),
        width: 3000,
        height: 3000,
        bg_color: Some(bg),
        text_color1: Some(fg),
        text_color2: Some(ink),
    })
}

const ALBUMS: &[(&str, &str, u32)] = &[
    ("Midnight Arcade", "Neon Tides", 2026),
    ("Glass Gardens", "Aurelie Vance", 2025),
    ("Low Orbit", "The Satellites", 2024),
    ("Velvet Static", "Kairo", 2026),
    ("Paper Moons", "Lune & The Fold", 2023),
    ("Afterglow Theory", "Sable", 2025),
    ("Chromatic", "Iris Hale", 2026),
    ("Northern Wires", "Fjord Signal", 2022),
    ("Heat Mirage", "Dune Society", 2024),
    ("Soft Machines", "Oto", 2025),
];

const EDITORIAL_NOTES: &[&str] = &[
    "Recorded between Reykjavik and Berlin, ten tightly arranged tracks pairing analogue synthesizers with live acoustic percussion.",
    "Chamber strings, prepared piano, and field recordings recorded in a single autumn week in Montreal.",
    "Sparse basslines and widescreen guitars built around unhurried tempos and dry studio drums.",
    "Late-night tape loops and close-mic vocals shaped over two years in south London.",
    "Acoustic sketches and warm brass arrangements recorded straight to quarter-inch tape.",
    "Layered vocal harmonies over minimalist drum machines and Rhodes electric piano.",
    "Bright, rhythm-forward pop built from modular percussion and crisp guitar hooks.",
    "Quiet Nordic electronica balancing glassy synth pads with hand-played cello.",
    "Dry desert percussion and fuzz bass recorded live in a single room in Joshua Tree.",
    "Precision-tooled ambient and motorik rhythms inspired by 1970s industrial design.",
];

const PLAYLIST_TITLES: &[&str] = &[
    "Midnight Sessions",
    "Focus Flow",
    "Chill Mix",
    "New Music Mix",
    "Favourites Mix",
    "Get Up! Mix",
    "Replay",
];

/// Apple's music-category ids (parent genre 34). Offline stand-in for
/// `GET /v1/catalog/{storefront}/genres`.
const MOCK_GENRES: &[(&str, &str)] = &[
    ("14", "Pop"),
    ("18", "Hip-Hop/Rap"),
    ("21", "Rock"),
    ("7", "Electronic"),
    ("11", "Jazz"),
    ("5", "Classical"),
    ("15", "R&B/Soul"),
    ("6", "Country"),
    ("20", "Alternative"),
    ("17", "Dance"),
];

const SONG_WORDS: &[&str] = &[
    "Signal",
    "Halo",
    "Drift",
    "Neon Rain",
    "Undertow",
    "Satellite Heart",
    "Golden Hour",
    "Static Bloom",
    "Night Drive",
    "Echoes",
    "Cascade",
    "Wildfire",
];

const MOCK_GENRE_NAMES: [&str; 4] = ["Electronic", "Alternative", "Pop", "R&B/Soul"];

const MOCK_COMPOSERS: [&str; 5] = [
    "Soren Lindqvist & Mara Kovacs",
    "Aurelie Vance",
    "Theo Halvorsen, Clara Osei",
    "Kairo Mensah",
    "Lune Alverez",
];

fn album_track(i: usize, n: usize) -> Track {
    let (title, artist, year) = ALBUMS[i % ALBUMS.len()];
    let genre = MOCK_GENRE_NAMES[i % MOCK_GENRE_NAMES.len()];
    let availability = match (i, n) {
        (0, 2) => Availability::Unavailable,
        (0, 3) => Availability::Unreleased,
        _ => Availability::Available,
    };
    Track {
        id: format!("{}{:02}", 1_700_000_000 + i * 100, n),
        title: SONG_WORDS[(i + n) % SONG_WORDS.len()].into(),
        artist: artist.into(),
        album: title.into(),
        album_id: Some(format!("album-{i}")),
        artist_id: Some(format!("artist-{i}")),
        duration_ms: 150_000 + ((i * 7 + n * 13) % 120) as u64 * 1000,
        date_added: Some(format!(
            "2024-{:02}-{:02}T12:00:00Z",
            (i % 9) + 1,
            (n % 27) + 1
        )),
        track_number: Some(n as u32 + 1),
        disc_number: Some(1),
        explicit: n % 4 == 3,
        artwork: art(i),
        traits: AudioTraits {
            lossless: true,
            hi_res_lossless: i.is_multiple_of(2),
            atmos: i.is_multiple_of(3),
        },
        availability,
        is_music_video: false,
        composer: if i == 0 {
            Some(["Juniper Hale", "Juniper Hale & N. Okonkwo", "Mara Voss"][n % 3].to_string())
        } else {
            Some(MOCK_COMPOSERS[(i + n) % MOCK_COMPOSERS.len()].into())
        },
        genre: Some(genre.into()),
        release_date: Some(if availability == Availability::Unreleased {
            "2027-01-22".into()
        } else {
            format!("{year}-06-15")
        }),
        isrc: Some(format!("USLYR{:02}{:02}{:03}", year % 100, i % 99, n + 1)),
        cloud_id: None,
        source: None,
        in_library: false,
    }
}

fn album_summary(i: usize) -> Album {
    let (title, artist, year) = ALBUMS[i % ALBUMS.len()];
    let genre = MOCK_GENRE_NAMES[i % MOCK_GENRE_NAMES.len()];
    Album {
        id: format!("album-{i}"),
        title: title.into(),
        artist: artist.into(),
        artist_id: Some(format!("artist-{i}")),
        release_year: Some(year),
        release_date: Some(format!("{year}-06-15")),
        date_added: Some(format!("2024-{:02}-15T12:00:00Z", (i % 12) + 1)),
        genre: Some(genre.into()),
        editorial_notes: Some(EDITORIAL_NOTES[i % EDITORIAL_NOTES.len()].into()),
        copyright: Some(format!("℗ {year} Lyra Demo Records")),
        artwork: art(i),
        traits: AudioTraits {
            lossless: true,
            hi_res_lossless: i.is_multiple_of(2),
            atmos: i.is_multiple_of(3),
        },
        tracks: Vec::new(),
        explicit: i.is_multiple_of(4),
        in_library: false,
        more_by: Vec::new(),
        related: Vec::new(),
        other_versions: Vec::new(),
    }
}

pub fn album(i: usize) -> Album {
    let (_, artist, year) = ALBUMS[i % ALBUMS.len()];
    let mut record = album_summary(i);
    record.tracks = (0..10).map(|n| album_track(i, n)).collect();
    if i == 0 {
        record.more_by = vec![
            shelf_album("album-0-b", "After Hours", artist, "artist-0", 1, 2024),
            shelf_album("album-0-c", "City Static", artist, "artist-0", 4, 2022),
            shelf_album("album-0-d", "Palm Circuit", artist, "artist-0", 6, 2019),
        ];
        record.related = (1..4).map(album_summary).collect();
        record.other_versions = vec![shelf_album(
            "album-0-deluxe",
            "Midnight Arcade (Deluxe)",
            artist,
            "artist-0",
            0,
            year,
        )];
    }
    record
}

fn shelf_album(
    id: &str,
    title: &str,
    artist: &str,
    artist_id: &str,
    art_i: usize,
    year: u32,
) -> Album {
    Album {
        id: id.into(),
        title: title.into(),
        artist: artist.into(),
        artist_id: Some(artist_id.into()),
        release_year: Some(year),
        release_date: Some(format!("{year}-04-12")),
        genre: Some("Electronic".into()),
        artwork: art(art_i % ALBUMS.len()),
        ..Album::default()
    }
}

fn made_for_you_list() -> Vec<Playlist> {
    // Artwork index matches `PLAYLIST_TITLES`, so the mock cover reads the mix name.
    const MIXES: &[(&str, &str, usize)] = &[
        ("mfy-fav", "Favourites Mix", 4),
        ("mfy-new", "New Music Mix", 3),
        ("mfy-chill", "Chill Mix", 2),
        ("mfy-getup", "Get Up! Mix", 5),
        ("mfy-replay", "Replay", 6),
    ];
    MIXES
        .iter()
        .map(|(id, title, art_i)| {
            let mut mix = playlist(*art_i);
            mix.id = (*id).into();
            mix.title = (*title).into();
            mix.curator = "Apple Music".into();
            mix.description = Some("Made for You".into());
            mix.is_library = true;
            mix.in_library = true;
            mix.artwork = art(ALBUMS.len() + *art_i);
            mix
        })
        .collect()
}

fn mock_artist(i: usize) -> Artist {
    let primary = album_summary(i);
    let name = primary.artist.clone();
    let id = format!("artist-{i}");
    let genre = primary.genre.clone();
    let cities = [
        "Reykjavík, Iceland",
        "Montreal, Canada",
        "Glasgow, Scotland",
        "London, England",
        "Lisbon, Portugal",
        "Los Angeles, United States",
        "Seoul, South Korea",
        "Oslo, Norway",
        "Joshua Tree, United States",
        "Berlin, Germany",
    ];
    let formed = [
        "1998", "1986", "2014", "2003", "1991", "2011", "2008", "1979", "2016", "2001",
    ];
    let group = i % 3 != 1;
    let primary_title = primary.title.clone();
    Artist {
        id: id.clone(),
        name: name.clone(),
        genre: genre.clone(),
        genres: genre.into_iter().collect(),
        bio: Some(format!(
            "{name} works between the studio and the road, pairing live instruments with carefully edited electronics. The catalog notes were written in {}.",
            cities[i % cities.len()]
        )),
        artwork: art(i),
        banner: art(i),
        origin: Some(cities[i % cities.len()].into()),
        born_or_formed: Some(formed[i % formed.len()].into()),
        is_group: group,
        top_songs: (0..6).map(|n| album_track(i, n)).collect(),
        latest_release: Some(Box::new(primary.clone())),
        albums: vec![
            primary,
            shelf_album(
                &format!("album-{i}-lp2"),
                &format!("{name} — Northwater"),
                &name,
                &id,
                i + 1,
                2019,
            ),
            shelf_album(
                &format!("album-{i}-lp3"),
                "Open Channel",
                &name,
                &id,
                i + 2,
                2016,
            ),
        ],
        singles: vec![
            shelf_album(
                &format!("single-{i}-0"),
                &format!("{} - Single", SONG_WORDS[i % SONG_WORDS.len()]),
                &name,
                &id,
                i + 3,
                2024,
            ),
            shelf_album(
                &format!("single-{i}-1"),
                &format!("{} - EP", SONG_WORDS[(i + 2) % SONG_WORDS.len()]),
                &name,
                &id,
                i + 4,
                2021,
            ),
        ],
        compilations: vec![shelf_album(
            &format!("comp-{i}"),
            &format!("{name}: Collected"),
            &name,
            &id,
            i + 5,
            2018,
        )],
        appears_on: vec![
            shelf_album(
                &format!("appear-{i}-0"),
                "Night Market",
                ALBUMS[(i + 3) % ALBUMS.len()].1,
                &format!("artist-{}", (i + 3) % ALBUMS.len()),
                i + 6,
                2020,
            ),
            shelf_album(
                &format!("appear-{i}-1"),
                "Guest Room",
                ALBUMS[(i + 5) % ALBUMS.len()].1,
                &format!("artist-{}", (i + 5) % ALBUMS.len()),
                i + 7,
                2017,
            ),
        ],
        playlists: vec![
            Playlist {
                id: format!("pl-artist-{i}-0"),
                title: format!("{name} Essentials"),
                curator: "Apple Music".into(),
                artwork: art((i + 2) % ALBUMS.len()),
                ..Playlist::default()
            },
            Playlist {
                id: format!("pl-artist-{i}-1"),
                title: format!("{name}: Influences"),
                curator: "Apple Music".into(),
                artwork: art((i + 4) % ALBUMS.len()),
                ..Playlist::default()
            },
        ],
        music_videos: (0..3)
            .map(|n| Track {
                id: format!("mv-{i}-{n}"),
                title: format!("{} (Video)", SONG_WORDS[(i + n) % SONG_WORDS.len()]),
                artist: name.clone(),
                album: primary_title.clone(),
                artist_id: Some(id.clone()),
                duration_ms: 180_000 + n as u64 * 15_000,
                artwork: art((i + n) % ALBUMS.len()),
                is_music_video: true,
                ..Track::default()
            })
            .collect(),
        similar_artists: (1..5)
            .map(|k| {
                let j = (i + k) % ALBUMS.len();
                Artist {
                    id: format!("artist-{j}"),
                    name: ALBUMS[j].1.into(),
                    genre: Some(MOCK_GENRE_NAMES[j % MOCK_GENRE_NAMES.len()].into()),
                    artwork: art(j),
                    ..Artist::default()
                }
            })
            .collect(),
    }
}

pub fn playlist(i: usize) -> Playlist {
    Playlist {
        id: format!("pl-{i}"),
        title: PLAYLIST_TITLES[i % PLAYLIST_TITLES.len()].into(),
        curator: "Lyra Mixes".into(),
        description: Some("Updated weekly based on your listening.".into()),
        artwork: art(ALBUMS.len() + (i % PLAYLIST_TITLES.len())),
        is_library: false,
        in_library: false,
        can_edit: false,
        date_added: None,
        tracks: (0..3)
            .flat_map(|k| (0..5).map(move |n| album_track(i + k, n)))
            .collect(),
    }
}

/// A name the mock refuses, so the UI can test reverting an optimistic create.
const FAIL_CREATE: &str = "fail-create";
/// A track id the mock refuses, so the UI can test reverting an optimistic add.
const FAIL_TRACK: &str = "fail-track";

fn library_playlist(i: usize) -> Playlist {
    let mut playlist = playlist(i);
    playlist.is_library = true;
    playlist.in_library = true;
    // "New Music Mix" and "Favourites Mix" stand in for Apple-curated library
    // playlists, which report `canEdit: false`.
    let curated = matches!(playlist.title.as_str(), "New Music Mix" | "Favourites Mix");
    playlist.can_edit = !curated;
    playlist.date_added = Some(if curated {
        format!("2020-01-0{}T00:00:00Z", (i % 8) + 1)
    } else {
        format!("2026-06-{:02}T00:00:00Z", 10 + i)
    });
    playlist
}

/// Apple's Favorite Songs playlist: library, not editable, drawn with a star.
fn favorite_songs() -> Playlist {
    Playlist {
        id: "pl-fav".into(),
        title: "Favorite Songs".into(),
        curator: "Apple Music".into(),
        description: Some("Songs you love.".into()),
        artwork: None,
        is_library: true,
        in_library: true,
        can_edit: false,
        date_added: Some("2019-01-01T00:00:00Z".into()),
        tracks: Vec::new(),
    }
}

#[derive(Default)]
struct LibraryEdits {
    next: u64,
    created: Vec<Playlist>,
    appended: HashMap<String, Vec<Track>>,
}

const STATION_PAGE: usize = 8;
/// Finite so a test can drain the queue. A real track station would keep going.
const STATION_CAP: usize = 24;

fn station(id: &str, name: &str, tagline: &str, art_i: usize, live: bool) -> Station {
    Station {
        id: id.into(),
        name: name.into(),
        tagline: Some(tagline.into()),
        editorial_notes: Some(tagline.into()),
        artwork: art(art_i),
        is_live: live,
        format: if live {
            StationFormat::Stream
        } else {
            StationFormat::Tracks
        },
        url: None,
    }
}

fn radio_home() -> RadioHome {
    RadioHome {
        live: vec![
            station(
                "ra.am1",
                "Apple Music 1",
                "The new music that matters.",
                0,
                true,
            ),
            station(
                "ra.hits",
                "Apple Music Hits",
                "Songs you know and love.",
                1,
                true,
            ),
            station(
                "ra.country",
                "Apple Music Country",
                "Where it sounds like home.",
                2,
                true,
            ),
        ],
        personal: Some(station(
            "ra.personal",
            "My Station",
            "Made from what you play.",
            3,
            false,
        )),
        recent: vec![
            station("ra.pop", "Pop Station", "If it's hot, it's here.", 4, false),
            station(
                "ra.alt",
                "Alternative Station",
                "Left of the dial.",
                5,
                false,
            ),
        ],
        genres: vec![
            StationGenre {
                id: "sg.pop".into(),
                name: "Pop".into(),
                stations: vec![
                    station("ra.pop", "Pop Station", "If it's hot, it's here.", 4, false),
                    station(
                        "ra.pure-pop",
                        "Pure Pop",
                        "Hooks and nothing else.",
                        6,
                        false,
                    ),
                    station(
                        "ra.indie-pop",
                        "Indie Pop",
                        "Small rooms, big choruses.",
                        7,
                        false,
                    ),
                    station(
                        "ra.alt",
                        "Alternative Station",
                        "Left of the dial.",
                        5,
                        false,
                    ),
                ],
            },
            StationGenre {
                id: "sg.focus".into(),
                name: "Focus".into(),
                stations: vec![
                    station(
                        "ra.focus",
                        "Focus Station",
                        "Low voices, steady pulse.",
                        8,
                        false,
                    ),
                    station(
                        "ra.ambient",
                        "Ambient Station",
                        "Room tone and soft pads.",
                        9,
                        false,
                    ),
                    station(
                        "ra.piano",
                        "Piano Station",
                        "Solo piano, no rush.",
                        2,
                        false,
                    ),
                    station(
                        "ra.jazz",
                        "Jazz Station",
                        "Late sets and brushed drums.",
                        1,
                        false,
                    ),
                ],
            },
        ],
    }
}

fn stations_in(home: &RadioHome) -> Vec<Station> {
    let mut out = home.live.clone();
    if let Some(personal) = &home.personal {
        out.push(personal.clone());
    }
    out.extend(home.recent.clone());
    for genre in &home.genres {
        out.extend(genre.stations.clone());
    }
    out
}

fn mock_track(id: &str) -> Option<Track> {
    let raw: u64 = id.parse().ok()?;
    let delta = raw.checked_sub(170_000_000_000)?;
    let n = (delta % 100) as usize;
    let rest = delta / 100;
    if !rest.is_multiple_of(100) {
        return None;
    }
    let i = (rest / 100) as usize;
    if i < ALBUMS.len() && n < 10 {
        Some(album_track(i, n))
    } else {
        None
    }
}

fn song_station(track: &Track) -> Station {
    Station {
        id: format!("station-song-{}", track.id),
        name: format!("{} Radio", track.artist),
        tagline: Some(format!("Started from {}", track.title)),
        editorial_notes: None,
        artwork: track.artwork.clone(),
        is_live: false,
        format: StationFormat::Tracks,
        url: None,
    }
}

fn station_song(station_id: &str, index: usize) -> Track {
    let album_i = index % ALBUMS.len();
    let mut track = album_track(album_i, index % 10);
    track.id = format!("{station_id}-{index}");
    track.title = format!("{} {}", track.title, index + 1);
    track
}

struct AddedRecord {
    kind: LibraryAdd,
    id: String,
}

/// Offline catalog. Adds are remembered on this instance so a refresh of
/// Recently Added / Albums / Songs / Playlists includes them.
#[derive(Default)]
pub struct MockCatalog {
    added: Mutex<Vec<AddedRecord>>,
    library: Mutex<LibraryEdits>,
    art_cache: Mutex<HashMap<(usize, u32), Vec<u8>>>,
}

impl MockCatalog {
    fn edits(&self) -> MutexGuard<'_, LibraryEdits> {
        self.library.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn ids(&self, kind: LibraryAdd) -> Vec<String> {
        self.added
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .filter(|row| row.kind == kind)
            .map(|row| row.id.clone())
            .collect()
    }

    fn added_items(&self) -> Vec<Item> {
        self.added
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .rev()
            .map(|row| match row.kind {
                LibraryAdd::Album => Item::Album(added_album(&row.id)),
                LibraryAdd::Playlist => Item::Playlist(added_playlist(&row.id)),
                LibraryAdd::Song => Item::Track(added_track(&row.id, false)),
                LibraryAdd::MusicVideo => Item::Track(added_track(&row.id, true)),
            })
            .collect()
    }
}

fn added_album(id: &str) -> Album {
    if let Some(i) = id.strip_prefix("album-").and_then(|n| n.parse().ok()) {
        let mut album = album_summary(i);
        album.in_library = true;
        return album;
    }
    Album {
        id: id.into(),
        title: "Added to Library".into(),
        artist: "Apple Music".into(),
        in_library: true,
        ..Album::default()
    }
}

fn added_playlist(id: &str) -> Playlist {
    if let Some(i) = id.strip_prefix("pl-").and_then(|n| n.parse().ok()) {
        return Playlist {
            is_library: true,
            in_library: true,
            ..playlist(i)
        };
    }
    Playlist {
        id: id.into(),
        title: "Added Playlist".into(),
        curator: "Apple Music".into(),
        is_library: true,
        in_library: true,
        ..Playlist::default()
    }
}

fn added_track(id: &str, video: bool) -> Track {
    if let Some(mut track) = mock_track(id) {
        track.in_library = true;
        track.is_music_video = video;
        return track;
    }
    Track {
        id: id.into(),
        title: if video {
            "Added Video".into()
        } else {
            "Added Song".into()
        },
        artist: "Apple Music".into(),
        is_music_video: video,
        in_library: true,
        ..Track::default()
    }
}

impl Catalog for MockCatalog {
    fn home(&self) -> Result<Vec<Shelf>> {
        Ok(vec![
            Shelf {
                id: "recent".into(),
                title: "Recently played".into(),
                items: (0..10).map(|i| Item::Album(album_summary(i))).collect(),
            },
            Shelf {
                id: "made-for-you".into(),
                title: "Made for you".into(),
                items: (0..5).map(|i| Item::Playlist(playlist(i))).collect(),
            },
            Shelf {
                id: "new".into(),
                title: "New releases".into(),
                items: (3..10)
                    .rev()
                    .map(|i| Item::Album(album_summary(i)))
                    .collect(),
            },
        ])
    }
    fn search(&self, q: &str) -> Result<SearchResults> {
        let q = q.to_lowercase();
        let matched: Vec<usize> = (0..ALBUMS.len())
            .filter(|&i| {
                let (title, artist, _) = ALBUMS[i];
                title.to_lowercase().contains(&q) || artist.to_lowercase().contains(&q)
            })
            .collect();
        let albums: Vec<Album> = matched.iter().copied().map(album_summary).collect();
        let songs = matched
            .iter()
            .copied()
            .flat_map(|i| (0..3).map(move |n| album_track(i, n)))
            .collect();
        let artists: Vec<Artist> = (0..ALBUMS.len())
            .filter(|&i| ALBUMS[i].1.to_lowercase().contains(&q))
            .map(mock_artist)
            .collect();
        let playlists: Vec<Playlist> = (0..PLAYLIST_TITLES.len())
            .filter(|&i| PLAYLIST_TITLES[i].to_lowercase().contains(&q))
            .map(playlist)
            .collect();
        let top = matched
            .first()
            .map(|&i| vec![Item::Album(album(i))])
            .unwrap_or_default();
        Ok(SearchResults {
            top,
            songs,
            albums,
            artists,
            playlists,
        })
    }
    fn suggestions(&self, q: &str) -> Result<Vec<String>> {
        let q = q.to_lowercase();
        Ok(ALBUMS
            .iter()
            .map(|a| a.1.to_string())
            .filter(|a| a.to_lowercase().starts_with(&q))
            .collect())
    }
    fn suggest(&self, q: &str) -> Result<SearchSuggestions> {
        let terms = Catalog::suggestions(self, q)?;
        let q = q.to_lowercase();
        let mut top = Vec::new();
        for (i, &(title, artist, _)) in ALBUMS.iter().enumerate() {
            let artist_hit = artist.to_lowercase().starts_with(&q);
            let title_hit = title.to_lowercase().starts_with(&q);
            if !artist_hit && !title_hit {
                continue;
            }
            if artist_hit {
                top.push(Item::Artist(mock_artist(i)));
            }
            top.push(Item::Track(album_track(i, 0)));
            top.push(Item::Album(album_summary(i)));
            if top.len() >= 4 {
                break;
            }
        }
        Ok(SearchSuggestions { terms, top })
    }
    fn genres(&self) -> Result<Vec<Genre>> {
        Ok(MOCK_GENRES
            .iter()
            .map(|(id, name)| Genre {
                id: (*id).to_string(),
                name: (*name).to_string(),
                parent_id: Some("34".into()),
                parent_name: Some("Music".into()),
            })
            .collect())
    }
    fn genre(&self, id: &str) -> Result<GenreDetail> {
        let genre = self
            .genres()?
            .into_iter()
            .find(|genre| genre.id == id)
            .ok_or(Error::NotFound)?;
        let n: usize = id.parse().unwrap_or(0);
        let mut songs = Vec::with_capacity(6);
        let mut albums = Vec::with_capacity(6);
        for k in 0..6 {
            let idx = (n + k) % ALBUMS.len();
            songs.push(Item::Track(album_track(idx, 0)));
            albums.push(Item::Album(album_summary(idx)));
        }
        let playlists = (0..4)
            .map(|k| Item::Playlist(playlist((n + k) % PLAYLIST_TITLES.len())))
            .collect();
        Ok(GenreDetail {
            genre,
            shelves: vec![
                Shelf {
                    id: format!("songs-{id}"),
                    title: "Top Songs".into(),
                    items: songs,
                },
                Shelf {
                    id: format!("albums-{id}"),
                    title: "Top Albums".into(),
                    items: albums,
                },
                Shelf {
                    id: format!("playlists-{id}"),
                    title: "Top Playlists".into(),
                    items: playlists,
                },
            ],
        })
    }
    fn browse(&self) -> Result<BrowseHome> {
        let mut songs = Vec::with_capacity(8);
        let mut albums = Vec::with_capacity(8);
        for i in 0..8 {
            songs.push(Item::Track(album_track(i, 0)));
            albums.push(Item::Album(album_summary(i)));
        }
        Ok(BrowseHome {
            charts: vec![
                Shelf {
                    id: "songs-most-played".into(),
                    title: "Top Songs".into(),
                    items: songs,
                },
                Shelf {
                    id: "albums-most-played".into(),
                    title: "Top Albums".into(),
                    items: albums,
                },
                Shelf {
                    id: "playlists-most-played".into(),
                    title: "Top Playlists".into(),
                    items: (0..PLAYLIST_TITLES.len())
                        .map(|i| Item::Playlist(playlist(i)))
                        .collect(),
                },
            ],
            genres: self.genres()?,
        })
    }
    fn album(&self, id: &str) -> Result<Album> {
        let i = id
            .trim_start_matches("album-")
            .parse()
            .map_err(|_| Error::NotFound)?;
        Ok(album(i))
    }
    fn playlist(&self, id: &str) -> Result<Playlist> {
        if let Some(playlist) = made_for_you_list().into_iter().find(|p| p.id == id) {
            return Ok(playlist);
        }
        {
            let edits = self.edits();
            if let Some(playlist) = edits.created.iter().find(|playlist| playlist.id == id) {
                return Ok(playlist.clone());
            }
        }
        let mut playlist = if id == "pl-fav" {
            favorite_songs()
        } else {
            let i = id
                .trim_start_matches("pl-")
                .parse()
                .map_err(|_| Error::NotFound)?;
            playlist(i)
        };
        if let Some(extra) = self.edits().appended.get(id) {
            playlist.tracks.extend(extra.iter().cloned());
        }
        Ok(playlist)
    }
    fn artist(&self, id: &str) -> Result<Artist> {
        let i: usize = id
            .trim_start_matches("artist-")
            .parse()
            .map_err(|_| Error::NotFound)?;
        Ok(mock_artist(i))
    }
    fn lyrics(&self, _: &str) -> Result<Lyrics> {
        let lines = [
            "City lights in the rearview",
            "We were electric, we were new",
            "",
            "Hold the signal, hold it close",
            "Every frequency we chose",
            "Across the bridge before the dawn",
            "Static fading on the lawn",
            "Leave the tape running till it clears",
            "Nothing left to keep us here",
            "Through the glass the harbour wakes",
            "Quiet water as it breaks",
        ];
        Ok(Lyrics {
            synced: true,
            lines: lines
                .iter()
                .enumerate()
                .map(|(i, t)| LyricLine {
                    start_ms: i as u64 * 4000,
                    end_ms: i as u64 * 4000 + 3800,
                    text: t.to_string(),
                    agent: None,
                    words: {
                        let parts: Vec<&str> = t.split_inclusive(' ').collect();
                        let n = parts.len().max(1) as u64;
                        let base = i as u64 * 4000;
                        parts
                            .into_iter()
                            .enumerate()
                            .map(|(k, w)| crate::LyricWord {
                                start_ms: base + k as u64 * 3400 / n,
                                end_ms: base + (k as u64 + 1) * 3400 / n,
                                text: w.to_string(),
                                background: false,
                            })
                            .collect()
                    },
                })
                .collect(),
        })
    }
    fn library_playlists(&self) -> Result<Vec<Playlist>> {
        let mut list = self.edits().created.clone();
        for id in self.ids(LibraryAdd::Playlist) {
            if list.iter().any(|p| p.id == id) {
                continue;
            }
            list.push(added_playlist(&id));
        }
        list.extend((0..5).map(library_playlist));
        list.push(favorite_songs());
        let edits = self.edits();
        for playlist in &mut list {
            if let Some(extra) = edits.appended.get(&playlist.id) {
                playlist.tracks.extend(extra.iter().cloned());
            }
        }
        Ok(list)
    }
    fn create_library_playlist(
        &self,
        name: &str,
        description: Option<&str>,
        tracks: &[Track],
    ) -> Result<Playlist> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Other("playlist name is empty".into()));
        }
        if name == FAIL_CREATE {
            return Err(Error::Other("playlist was not created".into()));
        }
        let description = description
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        let mut edits = self.edits();
        edits.next += 1;
        let seq = edits.next;
        let playlist = Playlist {
            id: format!("p.mock-{seq}"),
            title: name.to_string(),
            curator: "You".into(),
            description,
            artwork: tracks.iter().find_map(|track| track.artwork.clone()),
            is_library: true,
            in_library: true,
            can_edit: true,
            date_added: Some(format!("2026-12-14T18:{:02}:00Z", seq.min(59))),
            tracks: tracks.to_vec(),
        };
        edits.created.insert(0, playlist.clone());
        Ok(playlist)
    }
    fn add_playlist_tracks(&self, id: &str, tracks: &[Track]) -> Result<()> {
        let tracks: Vec<Track> = tracks
            .iter()
            .filter(|track| !track.id.trim().is_empty())
            .cloned()
            .collect();
        if id.trim().is_empty() || tracks.is_empty() {
            return Ok(());
        }
        if tracks.iter().any(|track| track.id == FAIL_TRACK) {
            return Err(Error::Other("playlist tracks were not added".into()));
        }
        {
            let mut edits = self.edits();
            if let Some(playlist) = edits.created.iter_mut().find(|playlist| playlist.id == id) {
                if !playlist.can_edit {
                    return Err(Error::Other("this playlist cannot be edited".into()));
                }
                playlist.tracks.extend(tracks);
                return Ok(());
            }
        }
        let target = if id == "pl-fav" {
            favorite_songs()
        } else {
            let i = id
                .strip_prefix("pl-")
                .and_then(|rest| rest.parse::<usize>().ok())
                .filter(|i| *i < 5)
                .ok_or(Error::NotFound)?;
            library_playlist(i)
        };
        if !target.can_edit {
            return Err(Error::Other("this playlist cannot be edited".into()));
        }
        self.edits()
            .appended
            .entry(id.to_string())
            .or_default()
            .extend(tracks);
        Ok(())
    }
    fn library_albums(&self) -> Result<Vec<Album>> {
        let mut albums: Vec<Album> = (0..ALBUMS.len())
            .map(|i| {
                let mut album = album_summary(i);
                album.in_library = true;
                album
            })
            .collect();
        for id in self.ids(LibraryAdd::Album) {
            if albums.iter().any(|a| a.id == id) {
                continue;
            }
            albums.insert(0, added_album(&id));
        }
        Ok(albums)
    }
    fn library_songs(&self, offset: usize) -> Result<Vec<Track>> {
        if offset > 0 {
            return Ok(vec![]);
        }
        let mut songs: Vec<Track> = (0..ALBUMS.len())
            .flat_map(|i| (0..10).map(move |n| album_track(i, n)))
            .map(|mut track| {
                track.in_library = true;
                track
            })
            .collect();
        for id in self.ids(LibraryAdd::Song) {
            if songs.iter().any(|t| t.id == id && !t.is_music_video) {
                continue;
            }
            songs.insert(0, added_track(&id, false));
        }
        for id in self.ids(LibraryAdd::MusicVideo) {
            if songs.iter().any(|t| t.id == id && t.is_music_video) {
                continue;
            }
            songs.insert(0, added_track(&id, true));
        }
        Ok(songs)
    }
    fn recently_played(&self) -> Result<Vec<Item>> {
        Ok((0..6).map(|i| Item::Album(album_summary(i))).collect())
    }
    fn recently_added(&self) -> Result<Vec<Item>> {
        let mut items = self.added_items();
        let known: HashSet<String> = items.iter().map(|item| item.id().to_string()).collect();
        items.extend(
            (6..ALBUMS.len())
                .rev()
                .map(|i| Item::Album(album_summary(i)))
                .filter(|item| !known.contains(item.id())),
        );
        Ok(items)
    }
    fn add_to_library(&self, kind: LibraryAdd, id: &str) -> Result<()> {
        let id = id.trim();
        if id.is_empty() {
            return Err(Error::NotFound);
        }
        if id == "fail-library" {
            return Err(Error::Other("mock library add failed".into()));
        }
        let mut added = self.added.lock().unwrap_or_else(|err| err.into_inner());
        if added.iter().any(|row| row.kind == kind && row.id == id) {
            return Ok(());
        }
        added.push(AddedRecord {
            kind,
            id: id.to_string(),
        });
        Ok(())
    }
    fn library_artists(&self) -> Result<Vec<Artist>> {
        let mut seen = HashSet::with_capacity(ALBUMS.len());
        let mut out = Vec::with_capacity(ALBUMS.len());
        for (i, &(_, artist, _)) in ALBUMS.iter().enumerate() {
            if !seen.insert(artist) {
                continue;
            }
            out.push(Artist {
                id: format!("artist-{i}"),
                name: artist.into(),
                genre: Some(MOCK_GENRE_NAMES[i % MOCK_GENRE_NAMES.len()].into()),
                bio: None,
                artwork: art(i),
                top_songs: Vec::new(),
                albums: Vec::new(),
                ..Artist::default()
            });
        }
        Ok(out)
    }
    fn library_artist(&self, id: &str) -> Result<Artist> {
        let i: usize = id
            .trim_start_matches("artist-")
            .parse()
            .map_err(|_| Error::NotFound)?;
        let mut artist = mock_artist(i);
        let primary = album_summary(i);
        let mut extra = album_summary(i + 3);
        extra.id = format!("album-{i}-extra");
        extra.artist.clone_from(&primary.artist);
        extra.artist_id = Some(id.to_string());
        extra.title = format!("{} Sessions", extra.title);
        let mut songs: Vec<Track> = (0..10).map(|n| album_track(i, n)).collect();
        songs.extend((0..4).map(|n| album_track(i + 3, n)));
        artist.top_songs = songs;
        artist.albums = vec![primary, extra];
        Ok(artist)
    }
    fn made_for_you(&self) -> Result<Vec<Playlist>> {
        Ok(made_for_you_list())
    }
    fn heavy_rotation(&self) -> Result<Vec<Item>> {
        Ok([2, 7, 4, 9, 0, 5]
            .into_iter()
            .map(|i| Item::Album(album_summary(i)))
            .collect())
    }
    fn image(&self, url: &str) -> Result<Vec<u8>> {
        let rest = url.strip_prefix("mock://art/").ok_or(Error::NotFound)?;
        let mut parts = rest.split('/');
        let idx: usize = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::NotFound)?;
        let side: u32 = parts
            .next()
            .and_then(|dim| dim.split('x').next())
            .and_then(|w| w.parse().ok())
            .unwrap_or(320)
            .clamp(64, 360);
        if let Some(hit) = self
            .art_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&(idx, side))
        {
            return Ok(hit.clone());
        }
        let (title, artist) = if idx < ALBUMS.len() {
            (ALBUMS[idx].0, ALBUMS[idx].1)
        } else {
            let p = (idx - ALBUMS.len()) % PLAYLIST_TITLES.len();
            (PLAYLIST_TITLES[p], "Playlist")
        };
        let bytes = mock_art::render_cover_png(idx, title, artist, side);
        self.art_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert((idx, side), bytes.clone());
        Ok(bytes)
    }
    fn song(&self, id: &str) -> Result<Track> {
        mock_track(id).ok_or(Error::NotFound)
    }

    fn radio(&self) -> Result<RadioHome> {
        Ok(radio_home())
    }

    fn station(&self, id: &str) -> Result<Station> {
        if let Some(found) = stations_in(&radio_home()).into_iter().find(|s| s.id == id) {
            return Ok(found);
        }
        if let Some(song_id) = id.strip_prefix("station-song-") {
            return mock_track(song_id)
                .map(|track| song_station(&track))
                .ok_or(Error::NotFound);
        }
        if let Some(artist_id) = id.strip_prefix("station-artist-") {
            let artist = self.artist(artist_id)?;
            return Ok(Station {
                id: id.into(),
                name: format!("{} Radio", artist.name),
                tagline: Some("From this artist".into()),
                editorial_notes: artist.bio,
                artwork: artist.artwork,
                is_live: false,
                format: StationFormat::Tracks,
                url: None,
            });
        }
        Err(Error::NotFound)
    }

    fn station_for_song(&self, id: &str) -> Result<Station> {
        mock_track(id)
            .map(|track| song_station(&track))
            .ok_or(Error::NotFound)
    }

    fn station_for_artist(&self, id: &str) -> Result<Station> {
        self.station(&format!("station-artist-{id}"))
    }

    fn autoplay_station(&self, ids: &[String]) -> Result<String> {
        self.station_for_song(ids.last().ok_or(Error::NotFound)?)
            .map(|s| s.id)
    }

    fn station_tracks(&self, id: &str, offset: usize) -> Result<StationTracks> {
        let station = self.station(id)?;
        if station.is_stream() {
            return Err(Error::Other("live stations are not a list of songs".into()));
        }
        if offset >= STATION_CAP {
            return Ok(StationTracks {
                tracks: Vec::new(),
                has_more: false,
            });
        }
        let end = (offset + STATION_PAGE).min(STATION_CAP);
        Ok(StationTracks {
            tracks: (offset..end).map(|i| station_song(id, i)).collect(),
            has_more: end < STATION_CAP,
        })
    }
}

struct MockTransport {
    track: Option<Track>,
    started: Option<Instant>,
    offset: Duration,
    paused: bool,
    output_device: String,
    equalizer: EqualizerSettings,
}

/// A clock that pretends to play.
pub struct MockPlayback {
    t: Mutex<MockTransport>,
}

impl Default for MockPlayback {
    fn default() -> Self {
        Self {
            t: Mutex::new(MockTransport {
                track: None,
                started: None,
                offset: Duration::ZERO,
                paused: true,
                output_device: String::new(),
                equalizer: EqualizerSettings::default(),
            }),
        }
    }
}

impl MockPlayback {
    fn pos(t: &MockTransport) -> Duration {
        t.offset
            + t.started
                .filter(|_| !t.paused)
                .map(|s| s.elapsed())
                .unwrap_or_default()
    }

    /// Moves the transport clock without sleeping. Paused time does not advance the playhead.
    #[cfg(test)]
    pub fn advance(&self, by: Duration) {
        let mut t = self.t.lock().unwrap();
        if let Some(earlier) = t.started.and_then(|started| started.checked_sub(by)) {
            t.started = Some(earlier);
        }
    }
}

impl Playback for MockPlayback {
    fn play(&self, track: &Track, pref: PlaybackPref, start_ms: u64) -> Result<StreamQuality> {
        let mut t = self.t.lock().unwrap();
        let start_ms = if track.duration_ms > 0 {
            start_ms.min(track.duration_ms)
        } else {
            start_ms
        };
        t.track = Some(track.clone());
        t.offset = Duration::from_millis(start_ms);
        t.started = Some(Instant::now());
        t.paused = false;
        if pref.dolby_atmos && track.traits.atmos {
            let spatial = match pref.spatial {
                SpatialMode::On => true,
                SpatialMode::Off => false,
                SpatialMode::Auto => {
                    t.output_device.contains("headphones")
                        || t.output_device.contains("bluetooth")
                        || t.output_device.contains("usb")
                }
            };
            return Ok(StreamQuality {
                codec: "atmos".into(),
                sample_rate: Some(48_000),
                bit_depth: None,
                bitrate_kbps: Some(768),
                channels: Some(2),
                spatial,
            });
        }
        Ok(match pref.quality {
            QualityPref::High => StreamQuality {
                codec: "aac".into(),
                bitrate_kbps: Some(256),
                channels: Some(2),
                ..Default::default()
            },
            QualityPref::Lossless => StreamQuality {
                codec: "alac".into(),
                sample_rate: Some(48_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            },
            QualityPref::HiResLossless => StreamQuality {
                codec: "alac".into(),
                sample_rate: Some(192_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            },
        })
    }
    fn pause(&self) -> Result<()> {
        let mut t = self.t.lock().unwrap();
        if t.track.is_none() {
            return Ok(());
        }
        t.offset = Self::pos(&t);
        t.started = None;
        t.paused = true;
        Ok(())
    }
    fn resume(&self) -> Result<()> {
        let mut t = self.t.lock().unwrap();
        // Already playing: resetting `started` would rewind to the last pause or seek.
        if t.track.is_none() || !t.paused {
            return Ok(());
        }
        t.started = Some(Instant::now());
        t.paused = false;
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        let mut t = self.t.lock().unwrap();
        t.track = None;
        t.started = None;
        t.offset = Duration::ZERO;
        t.paused = true;
        Ok(())
    }
    fn seek(&self, ms: u64) -> Result<()> {
        let mut t = self.t.lock().unwrap();
        let ms = match t.track.as_ref() {
            Some(tr) if tr.duration_ms > 0 => ms.min(tr.duration_ms),
            _ => ms,
        };
        t.offset = Duration::from_millis(ms);
        // Seeking while paused must not start the clock or clear the pause.
        if !t.paused {
            t.started = Some(Instant::now());
        }
        Ok(())
    }
    fn set_volume(&self, _: u8) -> Result<()> {
        Ok(())
    }
    fn status(&self) -> Result<PlayerStatus> {
        let t = self.t.lock().unwrap();
        let Some(track) = &t.track else {
            return Ok(PlayerStatus::default());
        };
        let duration = Duration::from_millis(track.duration_ms);
        let raw = Self::pos(&t);
        // A missing duration is not the end of the song. Ending on `0 >= 0` skips the track.
        let position = if duration.is_zero() {
            raw
        } else {
            raw.min(duration)
        };
        let state = if t.paused {
            PlayerState::Paused
        } else if !duration.is_zero() && position >= duration {
            PlayerState::Ended
        } else {
            PlayerState::Playing
        };
        Ok(PlayerStatus {
            state,
            position,
            duration,
            disconnected_output: None,
            quality: None,
        })
    }
    fn prefetch(&self, _: &[Track], _: PlaybackPref) -> Result<()> {
        Ok(())
    }
    fn lossless_status(&self) -> Result<LosslessStatus> {
        Ok(LosslessStatus {
            available: true,
            active: true,
            restoring: false,
            detail: "mock".into(),
        })
    }
    fn drm_sign_in(&self, _: &str, _: &str) -> Result<DrmAuthStep> {
        Ok(DrmAuthStep::NeedsCode)
    }
    fn drm_submit_code(&self, _: &str) -> Result<DrmAuthStep> {
        Ok(DrmAuthStep::Done)
    }
    fn drm_resend_code(&self) -> Result<DrmAuthStep> {
        Ok(DrmAuthStep::NeedsCode)
    }
    fn drm_cancel_sign_in(&self) -> Result<()> {
        Ok(())
    }
    fn drm_sign_out(&self) -> Result<()> {
        Ok(())
    }
    fn drm_account(&self) -> Result<DrmAccount> {
        Ok(DrmAccount {
            media_user_token: "mock".into(),
            storefront_id: "143441".into(),
        })
    }
    fn set_credentials(&self, _: &Credentials) -> Result<()> {
        Ok(())
    }
    fn output_devices(&self) -> Result<Vec<AudioOutputDevice>> {
        let current = self.t.lock().unwrap().output_device.clone();
        let sinks = [
            (
                "alsa_output.pci-0000_00_1f.3.analog-stereo",
                "Built-in Speaker",
                OutputKind::Speaker,
                true,
            ),
            (
                "alsa_output.usb-Apple_USB-C_to_3.5mm-00.analog-stereo",
                "USB-C Hi-Res DAC",
                OutputKind::Usb,
                false,
            ),
            (
                "alsa_output.pci-0000_01_00.1.hdmi-stereo",
                "Studio Display Audio",
                OutputKind::Display,
                false,
            ),
            (
                "bluez_output.00_1B_66_A1_B2_C3.1",
                "Wireless Headphones",
                OutputKind::Bluetooth,
                false,
            ),
        ];
        Ok(sinks
            .into_iter()
            .map(|(id, name, kind, system_default)| AudioOutputDevice {
                id: id.into(),
                name: name.into(),
                detail: String::new(),
                active: if current.is_empty() {
                    system_default
                } else {
                    current == id
                },
                kind,
                system_default,
            })
            .collect())
    }
    fn set_output_device(&self, device_id: &str) -> Result<()> {
        self.t.lock().unwrap().output_device = device_id.to_string();
        Ok(())
    }
    fn set_equalizer(&self, eq: &EqualizerSettings) -> Result<()> {
        self.t.lock().unwrap().equalizer = eq.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recently_added_is_a_different_list_from_play_history() {
        let cat = MockCatalog::default();
        let added: Vec<_> = cat
            .recently_added()
            .unwrap()
            .iter()
            .map(|item| item.id().to_string())
            .collect();
        let played: Vec<_> = cat
            .recently_played()
            .unwrap()
            .iter()
            .map(|item| item.id().to_string())
            .collect();
        assert_eq!(added, ["album-9", "album-8", "album-7", "album-6"]);
        assert!(added.iter().all(|id| !played.contains(id)));
    }

    #[test]
    fn browse_genres_and_suggestions_are_populated() {
        let cat = MockCatalog::default();
        let home = cat.browse().unwrap();
        assert!(home.charts.iter().any(|shelf| shelf.title == "Top Albums"));
        assert!(home.genres.iter().any(|genre| genre.id == "14"));
        let pop = cat.genre("14").unwrap();
        assert_eq!(pop.genre.name, "Pop");
        assert_eq!(pop.shelves.len(), 3);
        assert!(cat.genre("nope").is_err());
        let hits = cat.suggest("ne").unwrap();
        assert!(hits.terms.iter().any(|term| term == "Neon Tides"));
        assert!(hits.top.iter().any(|item| item.title() == "Neon Tides"));
    }

    #[test]
    fn mock_image_returns_valid_png() {
        let cat = MockCatalog::default();
        let bytes = cat.image("mock://art/0/400x400").expect("cover png");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(bytes.len() > 1000);
        // Repeat request hits the in-memory cover cache and returns identical bytes.
        let cached = cat.image("mock://art/0/360x360").expect("cached cover png");
        assert_eq!(bytes, cached);
        assert!(cat.image("https://example.com/nope.jpg").is_err());
    }

    #[test]
    fn radio_pages_track_stations_and_refuses_live() {
        let cat = MockCatalog::default();
        let home = cat.radio().unwrap();
        assert_eq!(home.live.len(), 3);
        assert!(home.live.iter().all(Station::is_stream));
        assert!(home.personal.as_ref().is_some_and(|s| !s.is_stream()));
        assert!(home.genres.iter().any(|g| g.name == "Pop"));

        let err = cat.station_tracks("ra.am1", 0).unwrap_err();
        assert!(err.to_string().contains("not a list of songs"));

        let first = cat.station_tracks("ra.pop", 0).unwrap();
        assert_eq!(first.tracks.len(), STATION_PAGE);
        assert!(first.has_more);
        let next = cat.station_tracks("ra.pop", first.tracks.len()).unwrap();
        assert!(next.tracks.iter().all(|t| t.id.starts_with("ra.pop-")));
        assert!(
            first
                .tracks
                .iter()
                .all(|a| next.tracks.iter().all(|b| a.id != b.id))
        );

        let song = cat.station_for_song("170000000000").unwrap();
        assert_eq!(song.name, "Neon Tides Radio");
        assert!(!song.is_stream());
        let artist = cat.station_for_artist("artist-0").unwrap();
        assert_eq!(artist.name, "Neon Tides Radio");
    }

    #[test]
    fn album_and_artist_scenes_carry_the_extra_shelves() {
        let cat = MockCatalog::default();
        let album = cat.album("album-0").unwrap();
        assert_eq!(album.more_by.len(), 3);
        assert!(album.more_by.iter().all(|a| a.artist == "Neon Tides"));
        assert_eq!(album.related.len(), 3);
        assert_eq!(album.other_versions.len(), 1);
        assert!(album.tracks[0].composer.is_some());
        assert!(cat.album("album-1").unwrap().more_by.is_empty());

        let artist = cat.artist("artist-2").unwrap();
        assert!(artist.latest_release.is_some());
        assert!(!artist.top_songs.is_empty());
        assert!(!artist.albums.is_empty());
        assert!(!artist.singles.is_empty());
        assert!(!artist.compilations.is_empty());
        assert!(!artist.appears_on.is_empty());
        assert!(!artist.playlists.is_empty());
        assert!(artist.music_videos.iter().all(|t| t.is_music_video));
        assert!(!artist.similar_artists.is_empty());
        assert!(artist.bio.is_some());
        assert!(artist.origin.is_some());
        assert!(artist.born_or_formed.is_some());
        let bare = Artist {
            id: "empty".into(),
            name: "Empty".into(),
            ..Artist::default()
        };
        assert!(bare.singles.is_empty());
        assert!(bare.latest_release.is_none());
    }

    fn song(dur: u64) -> Track {
        Track {
            id: "song".into(),
            title: "Song".into(),
            duration_ms: dur,
            ..Default::default()
        }
    }

    #[test]
    fn paused_seek_to_the_end_stays_paused() {
        let pb = MockPlayback::default();
        let track = song(180_000);
        pb.play(&track, QualityPref::High.into(), 0).unwrap();
        pb.pause().unwrap();
        pb.seek(track.duration_ms).unwrap();
        pb.advance(Duration::from_secs(3));
        let st = pb.status().unwrap();
        assert_eq!(
            st.state,
            PlayerState::Paused,
            "scrubbing to the end while paused ended the song"
        );
        assert_eq!(st.position, Duration::from_millis(track.duration_ms));
    }

    #[test]
    fn playing_to_the_end_still_ends() {
        let pb = MockPlayback::default();
        let track = song(30_000);
        pb.play(&track, QualityPref::High.into(), 0).unwrap();
        pb.advance(Duration::from_millis(track.duration_ms + 1_000));
        assert_eq!(pb.status().unwrap().state, PlayerState::Ended);
    }

    #[test]
    fn resume_while_playing_does_not_rewind() {
        let pb = MockPlayback::default();
        let track = song(180_000);
        pb.play(&track, QualityPref::High.into(), 0).unwrap();
        pb.advance(Duration::from_secs(5));
        pb.pause().unwrap();
        let paused_at = pb.status().unwrap().position;
        assert!(
            paused_at >= Duration::from_secs(5) && paused_at < Duration::from_secs(6),
            "pause did not freeze near 5s: {paused_at:?}"
        );
        pb.resume().unwrap();
        pb.advance(Duration::from_secs(2));
        pb.resume().unwrap();
        let pos = pb.status().unwrap().position;
        assert!(
            pos >= Duration::from_secs(7),
            "resume while playing rewound to {pos:?}"
        );
        assert_eq!(pb.status().unwrap().state, PlayerState::Playing);
    }

    #[test]
    fn unknown_duration_does_not_end_immediately() {
        let pb = MockPlayback::default();
        pb.play(&song(0), QualityPref::Lossless.into(), 0).unwrap();
        let st = pb.status().unwrap();
        assert_eq!(st.state, PlayerState::Playing);
        assert!(
            st.position < Duration::from_secs(1),
            "unknown duration looked finished at {:?}",
            st.position
        );
        pb.advance(Duration::from_secs(4));
        let st = pb.status().unwrap();
        assert_eq!(st.state, PlayerState::Playing);
        assert!(st.position >= Duration::from_secs(4));
    }

    #[test]
    fn library_add_shows_up_on_refresh_and_a_failed_id_does_not() {
        let cat = MockCatalog::default();
        assert!(cat.add_to_library(LibraryAdd::Album, "  ").is_err());
        let err = cat
            .add_to_library(LibraryAdd::Song, "fail-library")
            .unwrap_err();
        assert!(err.to_string().contains("failed"));
        assert!(
            cat.recently_added()
                .unwrap()
                .iter()
                .all(|item| item.id() != "fail-library")
        );

        cat.add_to_library(LibraryAdd::Album, "4242").unwrap();
        cat.add_to_library(LibraryAdd::Album, "4242").unwrap();
        cat.add_to_library(LibraryAdd::Song, "9001").unwrap();
        cat.add_to_library(LibraryAdd::MusicVideo, "9002").unwrap();
        cat.add_to_library(LibraryAdd::Playlist, "pl.new").unwrap();

        let recent = cat.recently_added().unwrap();
        assert_eq!(
            recent.iter().map(Item::id).take(4).collect::<Vec<_>>(),
            ["pl.new", "9002", "9001", "4242"]
        );
        assert!(recent.iter().any(|item| item.id() == "album-9"));

        let albums = cat.library_albums().unwrap();
        assert_eq!(albums.iter().filter(|a| a.id == "4242").count(), 1);
        assert!(albums.iter().any(|a| a.id == "4242" && a.in_library));

        let songs = cat.library_songs(0).unwrap();
        assert!(
            songs
                .iter()
                .any(|t| t.id == "9001" && t.in_library && !t.is_music_video)
        );
        assert!(
            songs
                .iter()
                .any(|t| t.id == "9002" && t.in_library && t.is_music_video)
        );

        let playlists = cat.library_playlists().unwrap();
        assert!(
            playlists
                .iter()
                .any(|p| p.id == "pl.new" && p.in_library && p.is_library)
        );
    }

    #[test]
    fn library_playlists_mark_curated_and_favorite_songs_uneditable() {
        let cat = MockCatalog::default();
        let list = cat.library_playlists().unwrap();
        let editable: Vec<_> = list
            .iter()
            .filter(|playlist| playlist.can_edit)
            .map(|playlist| playlist.title.as_str())
            .collect();
        assert_eq!(editable, ["Midnight Sessions", "Focus Flow", "Chill Mix"]);
        let fav = list
            .iter()
            .find(|playlist| playlist.id == "pl-fav")
            .unwrap();
        assert_eq!(fav.title, "Favorite Songs");
        assert!(!fav.can_edit);
        assert!(
            list.iter()
                .any(|playlist| { playlist.title == "New Music Mix" && !playlist.can_edit })
        );
    }

    #[test]
    fn create_and_add_persist_and_failures_do_not() {
        let cat = MockCatalog::default();
        let song = Track {
            id: "42".into(),
            title: "Halo".into(),
            ..Track::default()
        };
        let err = cat
            .create_library_playlist(FAIL_CREATE, None, &[])
            .unwrap_err();
        assert!(err.to_string().contains("not created"));
        assert!(
            !cat.library_playlists()
                .unwrap()
                .iter()
                .any(|playlist| playlist.title == FAIL_CREATE)
        );

        let made = cat
            .create_library_playlist(
                "  Harbour Lights  ",
                Some("  Night  "),
                std::slice::from_ref(&song),
            )
            .unwrap();
        assert_eq!(made.id, "p.mock-1");
        assert_eq!(made.title, "Harbour Lights");
        assert_eq!(made.description.as_deref(), Some("Night"));
        assert!(made.can_edit);
        assert_eq!(cat.playlist(&made.id).unwrap().tracks.len(), 1);
        assert_eq!(
            cat.library_playlists().unwrap()[0].id,
            made.id,
            "a playlist created just now leads the library list"
        );

        cat.add_playlist_tracks(
            &made.id,
            &[Track {
                id: "43".into(),
                ..Track::default()
            }],
        )
        .unwrap();
        assert_eq!(cat.playlist(&made.id).unwrap().tracks.len(), 2);

        let before = cat.playlist("pl-0").unwrap().tracks.len();
        cat.add_playlist_tracks(
            "pl-0",
            &[Track {
                id: FAIL_TRACK.into(),
                ..Track::default()
            }],
        )
        .unwrap_err();
        assert_eq!(cat.playlist("pl-0").unwrap().tracks.len(), before);
        cat.add_playlist_tracks("pl-0", std::slice::from_ref(&song))
            .unwrap();
        assert_eq!(cat.playlist("pl-0").unwrap().tracks.len(), before + 1);
        assert_eq!(
            cat.library_playlists()
                .unwrap()
                .iter()
                .find(|playlist| playlist.id == "pl-0")
                .unwrap()
                .tracks
                .len(),
            before + 1
        );
        assert!(
            cat.add_playlist_tracks("pl-3", std::slice::from_ref(&song))
                .is_err()
        );
        assert!(cat.add_playlist_tracks("pl-fav", &[song]).is_err());
    }
}
