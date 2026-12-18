//! Apple Music JSON → [`lyra_core`] types.
//!
//! Field names follow the Apple Music API (`amp-api.music.apple.com`) resource schemas.

use lyra_core::{
    Album, Artist, Artwork, AudioTraits, Availability, Item, Playlist, SearchResults, Shelf, Track,
};
use serde_json::Value;

use crate::text::{normalize_display, strip_html};

#[derive(Clone, Copy, Default)]
struct Inherited<'a> {
    album: &'a str,
    album_id: &'a str,
    artist: &'a str,
    artist_id: &'a str,
    genre: Option<&'a str>,
    release_date: Option<&'a str>,
}

#[cfg(test)]
pub(crate) fn album_from_response(value: &Value) -> Option<Album> {
    value
        .get("data")?
        .as_array()?
        .first()
        .and_then(map_album_resource)
}

#[cfg(test)]
pub(crate) fn library_tracks_from_response(value: &Value) -> Vec<Track> {
    map_collected_tracks(
        value
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    )
}

pub(crate) fn map_collected_tracks(items: &[Value]) -> Vec<Track> {
    items.iter().filter_map(map_track).collect()
}

#[cfg(test)]
pub(crate) fn search_from_response(value: &Value) -> SearchResults {
    map_search(value)
}

pub(crate) fn map_search(value: &Value) -> SearchResults {
    let results = value.get("results").unwrap_or(value);
    SearchResults {
        top: map_item_list(section_data(&results["topResults"])),
        songs: map_track_list(section_data(&results["songs"])),
        albums: map_album_list(section_data(&results["albums"])),
        artists: map_artist_list(section_data(&results["artists"])),
        playlists: map_playlist_list(section_data(&results["playlists"])),
    }
}

pub(crate) fn map_charts(value: &Value) -> Vec<Shelf> {
    let Some(results) = value.get("results").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut shelves = Vec::new();
    for (key, charts) in results {
        let groups: Vec<&Value> = match charts {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for (index, chart) in groups.into_iter().enumerate() {
            let items = map_item_list(&chart["data"]);
            if items.is_empty() {
                continue;
            }
            let title = display_str(&chart["name"]).unwrap_or_else(|| title_from_key(key));
            let id = json_str(&chart["chart"])
                .map(|chart_id| format!("{key}-{chart_id}"))
                .unwrap_or_else(|| format!("{key}-{index}"));
            shelves.push(Shelf { id, title, items });
        }
    }
    shelves
}

#[cfg(test)]
pub(crate) fn map_recommendations(value: &Value) -> Vec<Shelf> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    map_recommendation_list(items)
}

pub(crate) fn dedupe_recommendations(recs: &mut Vec<Value>) {
    let mut seen = std::collections::HashSet::with_capacity(recs.len());
    recs.retain(|rec| match rec.get("id").and_then(json_str) {
        Some(id) => seen.insert(id),
        None => true,
    });
}

pub(crate) fn map_recommendation_list(recs: &[Value]) -> Vec<Shelf> {
    let mut shelves = Vec::new();
    let mut seen_rec_ids = std::collections::HashSet::with_capacity(recs.len());
    for rec in recs {
        push_recommendation(rec, &mut shelves, &mut seen_rec_ids, 0);
    }
    dedupe_shelf_ids(&mut shelves);
    shelves
}

pub(crate) fn is_personal_recommendation(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("personal-recommendation")
}

/// Returns the recommendation id of the leading "Top Picks for You" shelf when Apple marks
/// it as a `MusicNotesHeroShelf` (works regardless of storefront language).
pub(crate) fn top_picks_recommendation_id(recs: &[Value]) -> Option<String> {
    let first = recs.first()?;
    let is_notes_hero = first
        .pointer("/attributes/display/kind")
        .and_then(Value::as_str)
        == Some("MusicNotesHeroShelf");
    if is_notes_hero {
        return Some(recommendation_id(first, 0));
    }
    None
}

fn push_recommendation(
    rec: &Value,
    shelves: &mut Vec<Shelf>,
    seen_rec_ids: &mut std::collections::HashSet<String>,
    depth: u8,
) {
    if depth > 4 {
        return;
    }
    if let Some(id) = rec.get("id").and_then(json_str)
        && !seen_rec_ids.insert(id)
    {
        return;
    }
    let own_title = recommendation_title(rec);
    let is_group = rec["attributes"]["isGroupRecommendation"].as_bool() == Some(true);
    let contents = rec["relationships"]["contents"]["data"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let nested_recs = rec["relationships"]["recommendations"]["data"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // `name=listen-now` group recommendations can place nested `personal-recommendation`
    // children inside `relationships.contents.data` as well as `relationships.recommendations.data`.
    let mut items = Vec::new();
    let mut nested: Vec<&Value> = Vec::with_capacity(nested_recs.len());
    for entry in contents {
        if is_personal_recommendation(entry) {
            nested.push(entry);
        } else if let Some(item) = map_item(entry) {
            items.push(item);
        }
    }
    nested.extend(nested_recs.iter());

    if !nested.is_empty() {
        let children_untitled = nested
            .iter()
            .all(|child| recommendation_title(child).is_none());
        if own_title.is_some() && (is_group || children_untitled) {
            for child in nested {
                collect_recommendation_items(child, &mut items, depth + 1);
            }
            dedupe_items(&mut items);
            if !items.is_empty() {
                let title = own_title.unwrap_or_else(|| "Recommended".into());
                let id = recommendation_id(rec, shelves.len());
                shelves.push(Shelf { id, title, items });
            }
            return;
        }
    }

    dedupe_items(&mut items);
    if !items.is_empty() {
        let title = own_title.unwrap_or_else(|| "Recommended".into());
        let id = recommendation_id(rec, shelves.len());
        shelves.push(Shelf { id, title, items });
    }
    for child in nested {
        push_recommendation(child, shelves, seen_rec_ids, depth + 1);
    }
}

fn collect_recommendation_items(rec: &Value, out: &mut Vec<Item>, depth: u8) {
    if depth > 4 {
        return;
    }
    if let Some(contents) = rec["relationships"]["contents"]["data"].as_array() {
        for entry in contents {
            if is_personal_recommendation(entry) {
                collect_recommendation_items(entry, out, depth + 1);
            } else if let Some(item) = map_item(entry) {
                out.push(item);
            }
        }
    }
    if let Some(nested) = rec["relationships"]["recommendations"]["data"].as_array() {
        for child in nested {
            collect_recommendation_items(child, out, depth + 1);
        }
    }
}

pub(crate) fn recommendation_title(rec: &Value) -> Option<String> {
    display_str(&rec["attributes"]["title"]["stringForDisplay"])
        .or_else(|| display_str(&rec["attributes"]["title"]))
        .or_else(|| {
            let prefix = display_str(&rec["attributes"]["titleWithoutName"]["stringForDisplay"])
                .or_else(|| display_str(&rec["attributes"]["titleWithoutName"]))?;
            let primary_name = rec
                .pointer("/relationships/primary-content/data/0/attributes/name")
                .and_then(display_str);
            Some(match primary_name {
                Some(name) if !prefix.to_lowercase().contains(&name.to_lowercase()) => {
                    format!("{prefix} {name}")
                }
                _ => prefix,
            })
        })
        .or_else(|| display_str(&rec["attributes"]["reason"]["stringForDisplay"]))
        .or_else(|| display_str(&rec["attributes"]["reason"]))
}

fn recommendation_id(rec: &Value, index: usize) -> String {
    rec.get("id")
        .and_then(json_str)
        .unwrap_or_else(|| format!("rec-{index}"))
}

pub(crate) fn dedupe_items(items: &mut Vec<Item>) {
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert((std::mem::discriminant(item), item.id().to_string())));
}

fn dedupe_shelf_ids(shelves: &mut [Shelf]) {
    let mut seen = std::collections::HashSet::with_capacity(shelves.len());
    for (i, shelf) in shelves.iter_mut().enumerate() {
        if shelf.id.is_empty() {
            shelf.id = format!("shelf-{i}");
        }
        if !seen.insert(shelf.id.clone()) {
            let base = shelf.id.clone();
            let mut n = 2usize;
            while !seen.insert(format!("{base}-{n}")) {
                n += 1;
            }
            shelf.id = format!("{base}-{n}");
        }
    }
}

pub(crate) fn map_item_list(value: &Value) -> Vec<Item> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(map_item).collect())
        .unwrap_or_default()
}

pub(crate) fn map_item(value: &Value) -> Option<Item> {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "songs" | "library-songs" => map_track(value).map(Item::Track),
        "music-videos" | "library-music-videos" | "music-video" => {
            map_track(value).map(Item::Track)
        }
        "albums" | "library-albums" => map_album_resource(value).map(Item::Album),
        "playlists" | "library-playlists" => {
            map_playlist_resource(value, Vec::new()).map(Item::Playlist)
        }
        "artists" => map_artist_resource(value).map(Item::Artist),
        "library-artists" => map_library_artist_item(value).map(Item::Artist),
        "stations" => crate::radio::map_station(value).map(Item::Station),
        _ => {
            if value["attributes"]["playParams"]["kind"].as_str() == Some("musicVideo") {
                map_track(value).map(Item::Track)
            } else {
                None
            }
        }
    }
}

fn map_library_artist_item(value: &Value) -> Option<Artist> {
    if let Some(catalog) = value.pointer("/relationships/catalog/data/0") {
        if catalog.get("attributes").is_some()
            && let Some(artist) = map_artist_resource(catalog)
        {
            return Some(artist);
        }
        if let Some(id) = catalog.get("id").and_then(json_str)
            && let Some(mut artist) = crate::library_artists::map_artist(value)
        {
            artist.id = id;
            return Some(artist);
        }
    }
    crate::library_artists::map_artist(value)
}

pub(crate) fn map_album_resource(value: &Value) -> Option<Album> {
    map_album_resource_inner(value, true)
}

/// Summary-only album mapping (no tracks, no nested views). Used for relationship
/// views (`related-albums`, `other-versions`, artist shelves) without cloning JSON.
pub(crate) fn map_album_summary(value: &Value) -> Option<Album> {
    map_album_resource_inner(value, false)
}

fn map_album_resource_inner(value: &Value, include_full: bool) -> Option<Album> {
    if value.get("type").and_then(Value::as_str) == Some("library-albums")
        && let Some(catalog) = value.pointer("/relationships/catalog/data/0")
    {
        if catalog.get("attributes").is_some()
            && let Some(mut album) = map_album_resource_inner(catalog, include_full)
        {
            album.in_library = true;
            // The catalog object is what we play, but `dateAdded` and library
            // `tracks` live on the library album.
            if include_full {
                merge_library_album(&mut album, value);
            } else if album.date_added.is_none() {
                album.date_added = json_str(&value["attributes"]["dateAdded"]);
            }
            return Some(album);
        } else if let Some(id) = catalog.get("id").and_then(json_str) {
            let mut album = map_album_body(value, include_full)?;
            album.id = id;
            album.in_library = true;
            return Some(album);
        }
    }
    map_album_body(value, include_full)
}

/// `relationships.library.data` is non-empty only when the signed-in user has
/// this catalog resource. Library resources are already in the library.
/// <https://developer.apple.com/documentation/applemusicapi/song/relationships-data.dictionary>
fn library_membership(value: &Value) -> bool {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if kind.starts_with("library-") {
        return true;
    }
    value
        .pointer("/relationships/library/data")
        .and_then(Value::as_array)
        .is_some_and(|data| !data.is_empty())
}

/// Catalog stand-ins omit library-only `dateAdded` and often the library track list.
fn merge_library_album(album: &mut Album, library: &Value) {
    if album.date_added.is_none() {
        album.date_added = json_str(&library["attributes"]["dateAdded"]);
    }
    if album.tracks.is_empty() {
        album.tracks = library
            .pointer("/relationships/tracks/data")
            .map(map_track_list)
            .unwrap_or_default();
    }
}

fn map_album_body(value: &Value, include_full: bool) -> Option<Album> {
    let id = json_str(value.get("id")?)?;
    let attrs = &value["attributes"];
    let title = display_or_empty(&attrs["name"]);
    let artist = display_or_empty(&attrs["artistName"]);
    let artist_id = relationship_id(value, "artists");
    let genre = first_genre(attrs);
    let release = release_date(attrs);
    let tracks = if include_full {
        let inherited = Inherited {
            album: &title,
            album_id: &id,
            artist: &artist,
            artist_id: artist_id.as_deref().unwrap_or(""),
            genre: genre.as_deref(),
            release_date: release.as_deref(),
        };
        value
            .pointer("/relationships/tracks/data")
            .map(|data| map_track_list_in(data, inherited))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut album = Album {
        id,
        title,
        artist,
        artist_id,
        release_year: release_year(attrs),
        release_date: release,
        date_added: json_str(&attrs["dateAdded"]),
        genre,
        editorial_notes: notes(attrs),
        copyright: json_str(&attrs["copyright"]),
        artwork: artwork_from_attrs(attrs),
        traits: map_traits(&attrs["audioTraits"]),
        tracks,
        explicit: attrs["contentRating"]
            .as_str()
            .is_some_and(|rating| rating.eq_ignore_ascii_case("explicit")),
        in_library: library_membership(value),
        ..Album::default()
    };
    if include_full {
        crate::album_views::apply(&mut album, value);
    }
    Some(album)
}

pub(crate) fn map_playlist_resource(value: &Value, extra_tracks: Vec<Track>) -> Option<Playlist> {
    let id = json_str(value.get("id")?)?;
    let attrs = &value["attributes"];
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let inherited = Inherited::default();
    let mut tracks = value
        .pointer("/relationships/tracks/data")
        .map(|data| map_track_list_in(data, inherited))
        .unwrap_or_default();
    tracks.extend(extra_tracks);
    let curator = display_str(&attrs["curatorName"])
        .or_else(|| relationship_name(value, "curator"))
        .or_else(|| relationship_name(value, "curators"))
        .unwrap_or_default();
    let is_library = kind.starts_with("library-") || id.starts_with("p.");
    Some(Playlist {
        id,
        title: display_or_empty(&attrs["name"]),
        curator,
        description: playlist_description(attrs),
        artwork: artwork_from_attrs(attrs),
        is_library,
        in_library: is_library || library_membership(value),
        can_edit: attrs
            .get("canEdit")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        date_added: json_str(&attrs["dateAdded"]),
        tracks,
    })
}

pub(crate) fn map_artist_resource(value: &Value) -> Option<Artist> {
    let id = json_str(value.get("id")?)?;
    let attrs = &value["attributes"];
    let name = display_or_empty(&attrs["name"]);
    let inherited = Inherited {
        artist: &name,
        artist_id: &id,
        ..Inherited::default()
    };
    let mut artist = Artist {
        id: id.clone(),
        genre: first_genre(attrs),
        bio: artist_bio(attrs),
        artwork: artwork_from_attrs(attrs),
        top_songs: map_track_list_in(
            value
                .pointer("/views/top-songs/data")
                .unwrap_or(&Value::Null),
            inherited,
        ),
        albums: artist_albums(value, &name, &id),
        name,
        ..Artist::default()
    };
    crate::artist_views::apply(&mut artist, value);
    for track in &mut artist.top_songs {
        track.source = Some(lyra_core::PlaySource::Artist);
    }
    Some(artist)
}

/// Lightweight artist-albums mapper for the "More by {Artist}" shelf, skipping bio,
/// artwork, top songs, and all secondary artist views.
pub(crate) fn map_artist_albums_only(value: &Value) -> Option<Vec<Album>> {
    let id = json_str(value.get("id")?)?;
    let name = display_or_empty(&value["attributes"]["name"]);
    Some(artist_albums(value, &name, &id))
}

pub(crate) fn map_track(value: &Value) -> Option<Track> {
    map_track_in(value, Inherited::default())
}

fn map_track_list(value: &Value) -> Vec<Track> {
    map_track_list_in(value, Inherited::default())
}

fn map_track_list_in(value: &Value, inherited: Inherited<'_>) -> Vec<Track> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| map_track_in(item, inherited))
                .collect()
        })
        .unwrap_or_default()
}

fn map_track_in(value: &Value, inherited: Inherited<'_>) -> Option<Track> {
    let id = track_id(value)?;
    let attrs = &value["attributes"];
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let play_kind = attrs["playParams"]["kind"].as_str().unwrap_or("");
    let is_music_video = matches!(
        kind,
        "music-videos" | "library-music-videos" | "music-video"
    ) || play_kind == "musicVideo";
    let album = display_str(&attrs["albumName"]).unwrap_or_else(|| inherited.album.to_string());
    let artist = display_str(&attrs["artistName"])
        .or_else(|| relationship_name(value, "artists"))
        .unwrap_or_else(|| inherited.artist.to_string());
    let artist_id =
        track_relationship_id(value, "artists").or_else(|| inherited_artist_id(&artist, inherited));
    let release_date = release_date(attrs).or_else(|| inherited.release_date.map(str::to_string));
    Some(Track {
        cloud_id: json_str(&attrs["playParams"]["id"])
            .or_else(|| json_str(&value["id"]))
            .filter(|id| id.starts_with("i.")),
        source: None,
        availability: availability(attrs["playParams"].is_object(), release_date.as_deref()),
        id,
        title: display_or_empty(&attrs["name"]),
        artist,
        album,
        album_id: track_relationship_id(value, "albums").or_else(|| non_empty(inherited.album_id)),
        artist_id,
        duration_ms: json_u64(&attrs["durationInMillis"]).unwrap_or(0),
        date_added: json_str(&attrs["dateAdded"]),
        track_number: json_u32(&attrs["trackNumber"]),
        disc_number: json_u32(&attrs["discNumber"]),
        explicit: attrs["contentRating"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case("explicit")),
        artwork: artwork_from_attrs(attrs),
        traits: map_traits(&attrs["audioTraits"]),
        is_music_video,
        composer: track_composer(value),
        genre: first_genre(attrs).or_else(|| inherited.genre.map(str::to_string)),
        release_date,
        isrc: json_str(&attrs["isrc"]),
        in_library: library_membership(value),
    })
}

/// MusicKit's MediaItem.isPlayable checks playParams for songs. A catalog id
/// survives removal, and singles can already play on a forthcoming album.
/// <https://developer.apple.com/documentation/applemusicapi/songs/attributes-data.dictionary>
fn availability(playable: bool, release: Option<&str>) -> Availability {
    if playable {
        return Availability::Available;
    }
    if release
        .and_then(release_day)
        .is_some_and(|day| day > (crate::unix_secs() / 86_400) as i64)
    {
        Availability::Unreleased
    } else {
        Availability::Unavailable
    }
}

// Apple also sends year-only dates. Only label them upcoming before that year begins.
fn release_day(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next().unwrap_or("1").parse().ok()?;
    let day = parts.next().unwrap_or("1").parse().ok()?;
    if month == 0 || parts.next().is_some() {
        return None;
    }
    crate::days_from_civil(year, month, day)
}

/// `composerName` wins over the composers relationship. The relationship is only
/// a fallback: including it often returns identifiers without names, while
/// `composerName` is the credit string on the song.
fn track_composer(value: &Value) -> Option<String> {
    if let Some(name) = display_str(&value["attributes"]["composerName"]) {
        return Some(name);
    }
    let names: Vec<String> = value
        .pointer("/relationships/composers/data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| display_str(&item["attributes"]["name"]))
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

/// Library songs are played by catalog id: `playParams.reportingId` when it is one,
/// else `playParams.catalogId`, else the `catalog` relationship, else `playParams.id`
/// (an `i.…` id for songs uploaded to iCloud Music Library with no catalog match).
///
/// `catalogId` is the id the song had when it was added to the library and is never
/// updated. When a label re-releases an album, the old id stops existing in the catalog
/// and `GET /v1/catalog/{storefront}/songs/{id}` answers 404, while `reportingId` names
/// the current release (the one Apple Music on the web plays and reports). The
/// `catalog` relationship does not help here: Apple returns it empty for such songs.
fn track_id(value: &Value) -> Option<String> {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if kind.starts_with("library-") {
        let params = &value["attributes"]["playParams"];
        if let Some(id) = json_str(&params["reportingId"]).filter(|id| is_catalog_id(id)) {
            return Some(id);
        }
        if let Some(id) = json_str(&params["catalogId"]) {
            return Some(id);
        }
        // Before `playParams.id`: a playable library song has one (`i.…`), so a song that only
        // has its catalog match in the relationship would otherwise never reach it.
        if let Some(id) = value
            .pointer("/relationships/catalog/data/0/id")
            .and_then(json_str)
        {
            return Some(id);
        }
        if let Some(id) = json_str(&params["id"]) {
            return Some(id);
        }
    }
    json_str(value.get("id")?)
}

/// Catalog adamIds are all digits; library ids (`i.…`) and others are not.
fn is_catalog_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

fn map_album_list(value: &Value) -> Vec<Album> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(map_album_resource).collect())
        .unwrap_or_default()
}

fn map_artist_list(value: &Value) -> Vec<Artist> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(map_artist_resource).collect())
        .unwrap_or_default()
}

fn map_playlist_list(value: &Value) -> Vec<Playlist> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| map_playlist_resource(item, Vec::new()))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn map_traits(value: &Value) -> AudioTraits {
    let mut traits = AudioTraits::default();
    let Some(items) = value.as_array() else {
        return traits;
    };
    for item in items {
        match item.as_str().unwrap_or("") {
            "lossless" => traits.lossless = true,
            "hi-res-lossless" => traits.hi_res_lossless = true,
            "atmos" | "spatial" | "dolby-atmos" => traits.atmos = true,
            _ => {}
        }
    }
    traits
}

pub(crate) fn map_artwork(value: &Value) -> Option<Artwork> {
    let url = json_str(&value["url"])?;
    Some(Artwork {
        url_template: url,
        width: json_u64(&value["width"])
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        height: json_u64(&value["height"])
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        bg_color: color(value, "bgColor"),
        text_color1: color(value, "textColor1"),
        text_color2: color(value, "textColor2"),
    })
}

/// Wide editorial crop for the artist hero. Named banner keys beat a square
/// `artwork` image, which is what the round shelf and the avatar fallback use.
pub(crate) fn banner_artwork(attrs: &Value) -> Option<Artwork> {
    let editorial = attrs.get("editorialArtwork")?;
    const KEYS: &[&str] = &[
        "bannerUber",
        "subscriptionHero",
        "storeFlowcase",
        "centeredFullscreenBackground",
    ];
    for key in KEYS {
        if let Some(art) = editorial.get(*key).and_then(map_artwork) {
            return Some(art);
        }
    }
    None
}

fn artwork_from_attrs(attrs: &Value) -> Option<Artwork> {
    attrs
        .get("artwork")
        .and_then(map_artwork)
        .or_else(|| editorial_artwork(attrs.get("editorialArtwork")?))
}

/// Prefer a square crop. Object key order is not a ranking: the first editorial
/// image is often a wide banner (`bannerUber`), which becomes a blank circle.
fn editorial_artwork(value: &Value) -> Option<Artwork> {
    let mut best: Option<(i64, Artwork)> = None;
    for (key, item) in value.as_object()? {
        let Some(art) = map_artwork(item) else {
            continue;
        };
        let rank = editorial_rank(key, art.width, art.height);
        if best.as_ref().is_none_or(|(score, _)| rank > *score) {
            best = Some((rank, art));
        }
    }
    best.map(|(_, art)| art)
}

fn editorial_rank(key: &str, width: u32, height: u32) -> i64 {
    if width == 0 || height == 0 {
        return i64::MIN;
    }
    let width = i64::from(width);
    let height = i64::from(height);
    let short = width.min(height);
    let long = width.max(height);
    let mut rank = 1000 * short / long;
    if key.to_ascii_lowercase().contains("square") {
        rank += 100;
    }
    rank + short / 50
}

fn color(value: &Value, key: &str) -> Option<String> {
    let raw = value.get(key)?.as_str()?.trim().trim_start_matches('#');
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

fn json_str_ref(value: &Value) -> Option<&str> {
    let trimmed = value.as_str()?.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn notes(attrs: &Value) -> Option<String> {
    let notes = attrs.get("editorialNotes")?;
    let raw = json_str_ref(&notes["standard"]).or_else(|| json_str_ref(&notes["short"]))?;
    non_empty_owned(strip_html(raw))
}

fn playlist_description(attrs: &Value) -> Option<String> {
    let description = &attrs["description"];
    if let Some(raw) = json_str_ref(description)
        .or_else(|| json_str_ref(&description["standard"]))
        .or_else(|| json_str_ref(&description["short"]))
    {
        return non_empty_owned(strip_html(raw));
    }
    notes(attrs)
}

fn artist_bio(attrs: &Value) -> Option<String> {
    match attrs.get("artistBio") {
        Some(Value::String(text)) => non_empty_owned(strip_html(text)),
        Some(Value::Object(_)) => notes_object(&attrs["artistBio"]).or_else(|| notes(attrs)),
        _ => notes(attrs),
    }
}

fn notes_object(value: &Value) -> Option<String> {
    let raw = json_str_ref(&value["standard"])
        .or_else(|| json_str_ref(&value["short"]))
        .or_else(|| json_str_ref(&value["text"]))?;
    non_empty_owned(strip_html(raw))
}

fn first_genre(attrs: &Value) -> Option<String> {
    attrs
        .get("genreNames")?
        .as_array()?
        .first()
        .and_then(json_str)
}

fn release_year(attrs: &Value) -> Option<u32> {
    let date = release_date(attrs)?;
    let year: u32 = date.get(..4)?.parse().ok()?;
    (1000..=2999).contains(&year).then_some(year)
}

fn release_date(attrs: &Value) -> Option<String> {
    let date = attrs.get("releaseDate")?.as_str()?.trim();
    let date = date.split('T').next().unwrap_or(date).trim();
    if date.len() >= 4 && date.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        Some(date.to_string())
    } else {
        None
    }
}

fn relationship_id(value: &Value, name: &str) -> Option<String> {
    value
        .get("relationships")?
        .get(name)?
        .get("data")?
        .as_array()?
        .first()?
        .get("id")
        .and_then(json_str)
}

/// Checks direct track relationships first, then falls back to a nested `catalog`
/// relationship on `library-songs` when present.
fn track_relationship_id(value: &Value, name: &str) -> Option<String> {
    relationship_id(value, name).or_else(|| {
        value
            .pointer("/relationships/catalog/data/0")
            .and_then(|catalog| relationship_id(catalog, name))
    })
}

fn relationship_name(value: &Value, name: &str) -> Option<String> {
    value
        .get("relationships")?
        .get(name)?
        .get("data")?
        .as_array()?
        .first()?
        .pointer("/attributes/name")
        .and_then(display_str)
}

fn section_data(value: &Value) -> &Value {
    if value.get("data").is_some() {
        &value["data"]
    } else {
        value
    }
}

fn display_str(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let normalized = normalize_display(text);
            (!normalized.is_empty()).then_some(normalized)
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn has_display_text(value: &Value) -> bool {
    match value {
        Value::String(text) => text
            .chars()
            .any(|ch| !ch.is_whitespace() && ch != '\u{00A0}' && ch != '\u{FEFF}'),
        Value::Number(_) => true,
        _ => false,
    }
}

fn display_or_empty(value: &Value) -> String {
    display_str(value).unwrap_or_default()
}

/// Album artist id is only safe to copy onto a track that is actually by that artist.
/// Compilation tracks otherwise all link to "Various Artists" (or whoever is listed first).
fn inherited_artist_id(track_artist: &str, inherited: Inherited<'_>) -> Option<String> {
    if inherited.artist_id.is_empty() {
        return None;
    }
    if track_artist.is_empty() || primary_artist_match(track_artist, inherited.artist) {
        non_empty(inherited.artist_id)
    } else {
        None
    }
}

fn primary_artist_match(credited: &str, artist: &str) -> bool {
    let credited = normalize_display(credited).to_lowercase();
    let artist = normalize_display(artist).to_lowercase();
    if artist.is_empty() || credited.is_empty() {
        return false;
    }
    if credited == artist {
        return true;
    }
    let Some(rest) = credited.strip_prefix(&artist) else {
        return false;
    };
    let rest = rest.trim_start();
    rest.starts_with(',')
        || rest.starts_with('&')
        || rest.starts_with("and ")
        || rest.starts_with("feat")
        || rest.starts_with("ft.")
}

/// `views.full-albums` is a short, oddly ordered slice (Daft Punk starts at a remix
/// and omits Homework). `relationships.albums` is the discography, but for composers
/// it is a firehose of other people's recent recordings. Prefer albums the artist
/// actually owns; otherwise Apple's Essential Albums view.
fn artist_albums(value: &Value, name: &str, id: &str) -> Vec<Album> {
    let owned = value
        .pointer("/relationships/albums/data")
        .map(|data| owned_albums(data, name, id))
        .unwrap_or_default();
    if !owned.is_empty() {
        return owned;
    }
    let featured = map_album_list(
        value
            .pointer("/views/featured-albums/data")
            .unwrap_or(&Value::Null),
    );
    if !featured.is_empty() {
        return featured;
    }
    map_album_list(
        value
            .pointer("/views/full-albums/data")
            .unwrap_or(&Value::Null),
    )
}

fn owned_albums(data: &Value, name: &str, id: &str) -> Vec<Album> {
    let Some(items) = data.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if item["attributes"]["isSingle"].as_bool() == Some(true) {
            continue;
        }
        if !has_display_text(&item["attributes"]["name"]) {
            continue;
        }
        if !album_owned_by(item, name, id) {
            continue;
        }
        if let Some(album) = map_album_summary(item)
            && !out.iter().any(|have: &Album| have.id == album.id)
        {
            out.push(album);
        }
    }
    out
}

fn album_owned_by(value: &Value, artist_name: &str, artist_id: &str) -> bool {
    if !artist_id.is_empty()
        && value
            .pointer("/relationships/artists/data")
            .and_then(Value::as_array)
            .is_some_and(|artists| {
                artists
                    .iter()
                    .any(|artist| artist.get("id").and_then(json_str).as_deref() == Some(artist_id))
            })
    {
        return true;
    }
    display_str(&value["attributes"]["artistName"])
        .is_some_and(|credited| primary_artist_match(&credited, artist_name))
}

pub(crate) fn json_str(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn json_u32(value: &Value) -> Option<u32> {
    let n = json_u64(value)?;
    if n == 0 { None } else { u32::try_from(n).ok() }
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub(crate) fn inherit_album(
    tracks: &mut [Track],
    album_id: &str,
    title: &str,
    artist: &str,
    artist_id: Option<&str>,
    genre: Option<&str>,
    release_date: Option<&str>,
) {
    for track in tracks {
        if track.album.is_empty() {
            track.album = title.to_string();
        }
        if track.album_id.is_none() {
            track.album_id = Some(album_id.to_string());
        }
        if track.artist.is_empty() {
            track.artist = artist.to_string();
        }
        if track.artist_id.is_none()
            && artist_id.is_some_and(|id| !id.is_empty())
            && (track.artist.is_empty() || primary_artist_match(&track.artist, artist))
        {
            track.artist_id = artist_id.map(str::to_string);
        }
        if track.genre.is_none() {
            track.genre = genre.map(str::to_string);
        }
        if track.release_date.is_none() {
            track.release_date = release_date.map(str::to_string);
            track.availability = availability(track.playable(), release_date);
        }
    }
}

fn non_empty_owned(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

fn title_from_key(key: &str) -> String {
    let mut out = String::new();
    for (index, word) in key.split(['-', '_']).filter(|w| !w.is_empty()).enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() { "Charts".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::Item;

    #[test]
    fn storefront_availability_is_independent_of_track_identity() {
        let album = map_album_resource(&serde_json::json!({
            "id":"a", "attributes":{"releaseDate":"2999-02-03"},
            "relationships":{"tracks":{"data":[
                {"id":"1","type":"songs","attributes":{"playParams":{"id":"1","kind":"song"},"contentRating":"explicit"}},
                {"id":"2","type":"songs","attributes":{"releaseDate":"2998-03-01","isAppleDigitalMaster":true}},
                {"id":"3","type":"songs","attributes":{"releaseDate":"2000","previews":[{"url":"preview"}]}},
                {"id":"4","type":"songs","attributes":{}}
            ]}}
        })).unwrap();
        let songs = album.tracks;
        assert!(songs[0].playable());
        assert_eq!(songs[1].availability, Availability::Unreleased);
        assert_eq!(songs[1].release_date.as_deref(), Some("2998-03-01"));
        assert_eq!(songs[2].availability, Availability::Unavailable);
        assert_eq!(songs[3].availability, Availability::Unreleased);
        assert_eq!(songs[3].release_date.as_deref(), Some("2999-02-03"));

        let mut library = serde_json::json!({
            "id":"i.test","type":"library-songs","attributes":{},
            "relationships":{"catalog":{"data":[{"id":"5"}]}}
        });
        let song = map_track(&library).unwrap();
        assert_eq!(song.id, "5");
        assert_eq!(song.availability, Availability::Unavailable);
        library["attributes"]["playParams"] = serde_json::json!({"id":"i.test","reportingId":"6"});
        let song = map_track(&library).unwrap();
        assert_eq!(song.id, "6");
        assert!(song.playable());

        let mut old = serde_json::to_value(song).unwrap();
        old.as_object_mut().unwrap().remove("availability");
        assert!(serde_json::from_value::<Track>(old).unwrap().playable());
    }

    fn load(name: &str) -> Value {
        serde_json::from_str(&crate::fixture(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    }

    #[test]
    fn album_mapping() {
        let album = album_from_response(&load("album.json")).expect("album");
        assert_eq!(album.id, "697194953");
        assert_eq!(album.title, "Discovery");
        assert_eq!(album.artist, "Daft Punk");
        assert_eq!(album.artist_id.as_deref(), Some("5468295"));
        assert_eq!(album.release_year, Some(2001));
        assert_eq!(album.release_date.as_deref(), Some("2001-03-12"));
        assert_eq!(album.release_label().as_deref(), Some("March 12, 2001"));
        assert!(!album.explicit);
        assert_eq!(album.genre.as_deref(), Some("Dance"));
        assert_eq!(
            album.editorial_notes.as_deref(),
            Some("100 Best A record & a film.")
        );
        assert_eq!(album.copyright.as_deref(), Some("℗ 2001 Daft Life Limited"));
        let art = album.artwork.expect("artwork");
        assert_eq!(art.url_template, "https://example.test/art/{w}x{h}bb.{f}");
        assert_eq!(art.width, 3000);
        assert_eq!(art.bg_color.as_deref(), Some("1a1a2e"));
        assert_eq!(art.text_color1.as_deref(), Some("f72585"));
        assert!(album.traits.lossless);
        assert!(album.traits.hi_res_lossless);
        assert!(!album.traits.atmos);
        assert_eq!(album.tracks.len(), 3);
        assert!(album.tracks.iter().all(|track| track.playable()));
        assert_eq!(album.tracks[0].title, "One More Time");
        assert_eq!(album.tracks[0].duration_ms, 320_357);
        assert_eq!(album.tracks[0].track_number, Some(1));
        assert_eq!(album.tracks[0].album_id.as_deref(), Some("697194953"));
        assert_eq!(album.tracks[0].artist_id.as_deref(), Some("5468295"));
        assert!(!album.tracks[0].explicit);
        assert!(album.tracks[0].traits.lossless);
        assert!(album.tracks[1].explicit);
        assert!(album.tracks[2].is_music_video);
        assert!(album.tracks[2].explicit);
        assert_eq!(album.tracks[2].album, "Discovery");
    }

    #[test]
    fn explicit_album_keeps_the_content_rating() {
        let album = map_album_resource(&serde_json::json!({
            "id": "1",
            "type": "albums",
            "attributes": {
                "name": "Yeezus",
                "artistName": "Kanye West",
                "releaseDate": "2013-06-18",
                "contentRating": "explicit"
            }
        }))
        .unwrap();
        assert!(album.explicit);
        assert_eq!(album.release_label().as_deref(), Some("June 18, 2013"));
        assert!(!album.in_library);
    }

    #[test]
    fn catalog_library_relationship_marks_only_a_non_empty_data_array() {
        let in_library = map_album_resource(&serde_json::json!({
            "id": "1440935467",
            "type": "albums",
            "attributes": { "name": "1989", "artistName": "Taylor Swift" },
            "relationships": {
                "library": { "data": [{ "id": "l.abc", "type": "library-albums" }] },
                "tracks": { "data": [{
                    "id": "1440935470",
                    "type": "songs",
                    "attributes": { "name": "Blank Space", "artistName": "Taylor Swift" },
                    "relationships": { "library": { "data": [{ "id": "l.song", "type": "library-songs" }] } }
                }, {
                    "id": "1440935471",
                    "type": "songs",
                    "attributes": { "name": "Style", "artistName": "Taylor Swift" },
                    "relationships": { "library": { "data": [] } }
                }] }
            }
        }))
        .unwrap();
        assert!(in_library.in_library);
        assert!(in_library.tracks[0].in_library);
        assert!(!in_library.tracks[1].in_library);

        let playlist = map_playlist_resource(
            &serde_json::json!({
                "id": "pl.u",
                "type": "playlists",
                "attributes": { "name": "Guest" },
                "relationships": { "library": { "data": [] } }
            }),
            Vec::new(),
        )
        .unwrap();
        assert!(!playlist.is_library);
        assert!(!playlist.in_library);

        let owned = map_playlist_resource(
            &serde_json::json!({
                "id": "p.mine",
                "type": "library-playlists",
                "attributes": { "name": "Mine" }
            }),
            Vec::new(),
        )
        .unwrap();
        assert!(owned.is_library);
        assert!(owned.in_library);
    }

    #[test]
    fn track_maps_composer_isrc_genre_and_release_date() {
        let track = map_track(&serde_json::json!({
            "id": "697195462",
            "type": "songs",
            "attributes": {
                "name": "One More Time",
                "artistName": "Daft Punk",
                "albumName": "Discovery",
                "composerName": "Thomas Bangalter, Guy-Manuel de Homem-Christo & Anthony Moore",
                "genreNames": ["Dance", "Music"],
                "releaseDate": "2000-11-30",
                "isrc": "GBDUW0000053",
                "trackNumber": 1,
                "discNumber": 1,
                "durationInMillis": 320357
            }
        }))
        .unwrap();
        assert_eq!(
            track.composer.as_deref(),
            Some("Thomas Bangalter, Guy-Manuel de Homem-Christo & Anthony Moore")
        );
        assert_eq!(track.genre.as_deref(), Some("Dance"));
        assert_eq!(track.release_date.as_deref(), Some("2000-11-30"));
        assert_eq!(track.isrc.as_deref(), Some("GBDUW0000053"));
        assert_eq!(track.track_number, Some(1));
        assert_eq!(track.disc_number, Some(1));
    }

    #[test]
    fn library_song_plays_its_catalog_id() {
        let tracks = library_tracks_from_response(&load("library_song.json"));
        assert_eq!(tracks.len(), 6);
        assert_eq!(tracks[0].id, "617154367");
        assert_ne!(tracks[0].id, "i.librarySong");
        assert!(tracks[0].in_library);
        assert!(tracks[1].in_library);
        assert_eq!(tracks[0].title, "Get Lucky");
        assert_eq!(tracks[0].track_number, Some(8));
        assert_eq!(tracks[1].id, "999000111");
        assert_ne!(tracks[1].id, "i.other");
    }

    #[test]
    fn library_song_prefers_reporting_id_over_stale_catalog_id() {
        let tracks = library_tracks_from_response(&load("library_song.json"));
        // A re-released song keeps its old `catalogId`, which now answers 404.
        assert_eq!(tracks[2].id, "1887716036");
        // A reportingId that is not a catalog id is ignored.
        assert_eq!(tracks[3].id, "123456789");
    }

    #[test]
    fn library_song_without_catalog_id_uses_its_catalog_match_then_its_library_id() {
        let tracks = library_tracks_from_response(&load("library_song.json"));
        // Matched by Apple Music: play the catalog stream, not the uploaded file.
        assert_eq!(tracks[4].id, "1440857781");
        // Uploaded with no match: the library id is all there is to play.
        assert_eq!(tracks[5].id, "i.upload");
    }

    #[test]
    fn search_top_results() {
        let results = search_from_response(&load("search.json"));
        assert_eq!(results.top.len(), 2);
        match &results.top[0] {
            Item::Artist(artist) => {
                assert_eq!(artist.name, "Daft Punk");
                assert_eq!(artist.id, "5468295");
            }
            other => panic!("expected artist, got {other:?}"),
        }
        match &results.top[1] {
            Item::Track(track) => {
                assert_eq!(track.title, "One More Time");
                assert_eq!(track.id, "697195462");
                assert!(track.playable());
            }
            other => panic!("expected track, got {other:?}"),
        }
        assert_eq!(results.songs[0].artist, "Daft Punk");
        assert!(results.songs[0].playable());
        assert_eq!(results.albums[0].title, "Discovery");
        assert_eq!(results.artists[0].genre.as_deref(), Some("Dance"));
        assert_eq!(results.playlists[0].curator, "Apple Music");
        assert!(!results.playlists[0].is_library);
    }

    #[test]
    fn artwork_traits() {
        let track = map_track(&load("artwork_traits.json")).expect("track");
        assert!(track.playable());
        assert!(!track.traits.lossless);
        assert!(track.traits.hi_res_lossless);
        assert!(track.traits.atmos, "spatial maps to atmos");
        let art = track.artwork.expect("artwork");
        assert_eq!(art.bg_color.as_deref(), Some("aabbcc"));
        assert_eq!(art.text_color1.as_deref(), Some("ffffff"));
        assert_eq!(art.text_color2, None);
        assert_eq!(art.width, 1400);
        assert_eq!(art.height, 1400);
    }

    #[test]
    fn search_songs_keep_album_and_artist_ids() {
        let raw = r#"{
            "results": {
                "songs": { "data": [{
                    "id": "697195462",
                    "type": "songs",
                    "attributes": { "name": "One More Time", "artistName": "Daft Punk", "albumName": "Discovery" },
                    "relationships": {
                        "albums": { "data": [{ "id": "697194953", "type": "albums", "attributes": { "name": "Discovery" } }] },
                        "artists": { "data": [{ "id": "5468295", "type": "artists", "attributes": { "name": "Daft Punk" } }] }
                    }
                }] }
            }
        }"#;
        let results = search_from_response(&serde_json::from_str(raw).unwrap());
        assert_eq!(results.songs[0].album_id.as_deref(), Some("697194953"));
        assert_eq!(results.songs[0].artist_id.as_deref(), Some("5468295"));
    }

    #[test]
    fn compilation_tracks_do_not_inherit_a_different_artist() {
        let raw = r#"{
            "id": "1440812619",
            "type": "albums",
            "attributes": { "name": "NOW That's What I Call Disney 3", "artistName": "Various Artists" },
            "relationships": {
                "artists": { "data": [{ "id": "various", "type": "artists" }] },
                "tracks": { "data": [
                    {
                        "id": "1",
                        "type": "songs",
                        "attributes": { "name": "When Can I See You Again?", "artistName": "Owl City" },
                        "relationships": { "artists": { "data": [{ "id": "264481094", "type": "artists" }] } }
                    },
                    {
                        "id": "2",
                        "type": "songs",
                        "attributes": { "name": "Friend Like Me", "artistName": "Robin Williams" }
                    }
                ] }
            }
        }"#;
        let mut album = map_album_resource(&serde_json::from_str(raw).unwrap()).unwrap();
        inherit_album(
            &mut album.tracks,
            &album.id,
            &album.title,
            &album.artist,
            album.artist_id.as_deref(),
            album.genre.as_deref(),
            album.release_date.as_deref(),
        );
        assert_eq!(album.tracks[0].artist_id.as_deref(), Some("264481094"));
        assert_eq!(album.tracks[1].artist, "Robin Williams");
        assert_eq!(album.tracks[1].artist_id, None);
    }

    #[test]
    fn artist_discography_skips_singles_and_unrelated_views() {
        let raw = r#"{
            "id": "5468295",
            "type": "artists",
            "attributes": { "name": "Daft Punk", "genreNames": ["Dance"] },
            "relationships": { "albums": { "data": [
                { "id": "697194953", "type": "albums", "attributes": { "name": "Discovery", "artistName": "Daft Punk", "isSingle": false } },
                { "id": "single", "type": "albums", "attributes": { "name": "Robot Rock - Single", "artistName": "Daft Punk", "isSingle": true } },
                { "id": "696884422", "type": "albums", "attributes": { "name": "Homework", "artistName": "Daft Punk", "isSingle": false } }
            ] } },
            "views": { "full-albums": { "data": [
                { "id": "1708115055", "type": "albums", "attributes": { "name": "Random Access Memories (Drumless Edition)", "artistName": "Daft Punk" } }
            ] } }
        }"#;
        let artist = map_artist_resource(&serde_json::from_str(raw).unwrap()).unwrap();
        assert_eq!(
            artist
                .albums
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["697194953", "696884422"]
        );
    }

    #[test]
    fn composer_without_owned_albums_uses_essential_albums() {
        let raw = r#"{
            "id": "12374",
            "type": "artists",
            "attributes": { "name": "Wolfgang Amadeus\u00a0Mozart" },
            "relationships": { "albums": { "data": [
                { "id": "other", "type": "albums", "attributes": { "name": "Corelli: Christmas Concerto", "artistName": "Humbert Lucarelli", "isSingle": false } }
            ] } },
            "views": {
                "featured-albums": { "data": [
                    { "id": "1535767041", "type": "albums", "attributes": { "name": "Mozart: Symphonies Nos. 38-41", "artistName": "Scottish Chamber Orchestra" } }
                ] },
                "full-albums": { "data": [
                    { "id": "junk", "type": "albums", "attributes": { "name": "Would You Keep a Secret?", "artistName": "Tabea Debus" } }
                ] }
            }
        }"#;
        let artist = map_artist_resource(&serde_json::from_str(raw).unwrap()).unwrap();
        assert_eq!(artist.name, "Wolfgang Amadeus Mozart");
        assert_eq!(artist.albums.len(), 1);
        assert_eq!(artist.albums[0].id, "1535767041");
    }

    #[test]
    fn editorial_artwork_prefers_a_square_crop_over_the_first_banner() {
        let raw = r#"{
            "id": "1",
            "type": "artists",
            "attributes": {
                "name": "Banner Only",
                "editorialArtwork": {
                    "bannerUber": { "url": "https://example.test/banner/{w}x{h}bb.jpg", "width": 4320, "height": 1080 },
                    "vipSquare": { "url": "https://example.test/square/{w}x{h}bb.jpg", "width": 2000, "height": 2000 }
                }
            }
        }"#;
        let artist = map_artist_resource(&serde_json::from_str(raw).unwrap()).unwrap();
        assert_eq!(
            artist.artwork.unwrap().url_template,
            "https://example.test/square/{w}x{h}bb.jpg"
        );
    }

    #[test]
    fn recommendations_flatten_groups_use_reason_titles_and_keep_stations() {
        let raw = serde_json::json!({
            "data": [
                {
                    "id": "rec-top-picks",
                    "type": "personal-recommendation",
                    "attributes": {
                        "title": { "stringForDisplay": "Top Picks for You" },
                        "isGroupRecommendation": true
                    },
                    "relationships": {
                        "recommendations": {
                            "data": [
                                {
                                    "id": "rec-child-1",
                                    "type": "personal-recommendation",
                                    "attributes": { "reason": { "stringForDisplay": "New Release" } },
                                    "relationships": {
                                        "contents": {
                                            "data": [{
                                                "id": "100",
                                                "type": "albums",
                                                "attributes": { "name": "Discovery", "artistName": "Daft Punk" }
                                            }]
                                        }
                                    }
                                },
                                {
                                    "id": "rec-child-2",
                                    "type": "personal-recommendation",
                                    "attributes": { "reason": { "stringForDisplay": "Station" } },
                                    "relationships": {
                                        "contents": {
                                            "data": [
                                                {
                                                    "id": "100",
                                                    "type": "albums",
                                                    "attributes": { "name": "Discovery", "artistName": "Daft Punk" }
                                                },
                                                {
                                                    "id": "ra.u-discovery",
                                                    "type": "stations",
                                                    "attributes": {
                                                        "name": "Discovery Station",
                                                        "isLive": false,
                                                        "playParams": { "format": "tracks" }
                                                    }
                                                }
                                            ]
                                        }
                                    }
                                }
                            ]
                        }
                    }
                },
                {
                    "id": "rec-reason-only",
                    "type": "personal-recommendation",
                    "attributes": {
                        "isGroupRecommendation": false,
                        "reason": { "stringForDisplay": "Because you listened to Daft Punk" }
                    },
                    "relationships": {
                        "contents": {
                            "data": [{
                                "id": "200",
                                "type": "albums",
                                "attributes": { "name": "Cross", "artistName": "Justice" }
                            }]
                        }
                    }
                },
                {
                    "id": "rec-stations",
                    "type": "personal-recommendation",
                    "attributes": {
                        "title": { "stringForDisplay": "Stations for You" },
                        "isGroupRecommendation": false
                    },
                    "relationships": {
                        "contents": {
                            "data": [{
                                "id": "ra.u-personal",
                                "type": "stations",
                                "attributes": {
                                    "name": "My Station",
                                    "isLive": false,
                                    "playParams": { "format": "tracks" }
                                }
                            }]
                        }
                    }
                }
            ]
        });
        let shelves = map_recommendations(&raw);
        assert_eq!(shelves.len(), 3);
        assert_eq!(shelves[0].title, "Top Picks for You");
        assert_eq!(shelves[0].items.len(), 2, "duplicates within group dropped");
        assert!(matches!(&shelves[0].items[0], Item::Album(a) if a.id == "100"));
        assert!(matches!(&shelves[0].items[1], Item::Station(st) if st.id == "ra.u-discovery"));
        assert_eq!(shelves[1].title, "Because you listened to Daft Punk");
        assert_eq!(shelves[2].title, "Stations for You");
        assert!(matches!(&shelves[2].items[0], Item::Station(st) if st.name == "My Station"));
    }

    #[test]
    fn library_artist_item_prefers_catalog_id() {
        let with_catalog = serde_json::json!({
            "id": "r.123",
            "type": "library-artists",
            "attributes": { "name": "Daft Punk" },
            "relationships": {
                "catalog": {
                    "data": [{
                        "id": "5468295",
                        "type": "artists",
                        "attributes": { "name": "Daft Punk" }
                    }]
                }
            }
        });
        assert!(matches!(map_item(&with_catalog), Some(Item::Artist(a)) if a.id == "5468295"));

        let library_only = serde_json::json!({
            "id": "r.local",
            "type": "library-artists",
            "attributes": { "name": "Local Band" }
        });
        assert!(matches!(map_item(&library_only), Some(Item::Artist(a)) if a.id == "r.local"));
    }

    #[test]
    fn duplicate_recommendation_ids_from_pagination_are_dropped() {
        let dup = serde_json::json!({
            "id": "rec-dup",
            "type": "personal-recommendation",
            "attributes": { "title": { "stringForDisplay": "More from Pink Floyd" } },
            "relationships": {
                "contents": {
                    "data": [{
                        "id": "100",
                        "type": "albums",
                        "attributes": { "name": "Animals", "artistName": "Pink Floyd" }
                    }]
                }
            }
        });
        let mut recs = vec![dup.clone(), dup.clone()];
        dedupe_recommendations(&mut recs);
        assert_eq!(recs.len(), 1);

        let shelves = map_recommendation_list(&[dup.clone(), dup]);
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0].id, "rec-dup");
    }

    #[test]
    fn listen_now_group_contents_and_title_without_name_are_mapped() {
        let raw = serde_json::json!({
            "data": [
                {
                    "id": "rec-top-picks",
                    "type": "personal-recommendation",
                    "attributes": {
                        "title": { "stringForDisplay": "Top Picks for You" },
                        "isGroupRecommendation": true,
                        "display": { "kind": "MusicNotesHeroShelf" }
                    },
                    "relationships": {
                        "contents": {
                            "data": [
                                {
                                    "id": "rec-inner-1",
                                    "type": "personal-recommendation",
                                    "attributes": { "reason": { "stringForDisplay": "New Release" } },
                                    "relationships": {
                                        "contents": {
                                            "data": [{
                                                "id": "101",
                                                "type": "albums",
                                                "attributes": { "name": "Homework", "artistName": "Daft Punk" }
                                            }]
                                        }
                                    }
                                },
                                {
                                    "id": "pl.top",
                                    "type": "playlists",
                                    "attributes": { "name": "New Music Mix", "curatorName": "Apple Music" }
                                }
                            ]
                        }
                    }
                },
                {
                    "id": "rec-more-like",
                    "type": "personal-recommendation",
                    "attributes": {
                        "titleWithoutName": { "stringForDisplay": "More Like" }
                    },
                    "relationships": {
                        "primary-content": {
                            "data": [{
                                "id": "5468295",
                                "type": "artists",
                                "attributes": { "name": "Daft Punk" }
                            }]
                        },
                        "contents": {
                            "data": [{
                                "id": "202",
                                "type": "albums",
                                "attributes": { "name": "Cross", "artistName": "Justice" }
                            }]
                        }
                    }
                }
            ]
        });
        let recs = raw["data"].as_array().unwrap();
        assert_eq!(
            top_picks_recommendation_id(recs).as_deref(),
            Some("rec-top-picks")
        );
        let shelves = map_recommendations(&raw);
        assert_eq!(shelves.len(), 2);
        assert_eq!(shelves[0].title, "Top Picks for You");
        assert_eq!(shelves[0].items.len(), 2);
        assert!(matches!(&shelves[0].items[0], Item::Playlist(p) if p.id == "pl.top"));
        assert!(matches!(&shelves[0].items[1], Item::Album(a) if a.id == "101"));
        assert_eq!(shelves[1].title, "More Like Daft Punk");
    }

    #[test]
    fn library_track_reads_nested_catalog_relationships_and_artist_top_songs_inherit_id() {
        let library_track = serde_json::json!({
            "id": "i.lib1",
            "type": "library-songs",
            "attributes": {
                "name": "Apocalypse",
                "artistName": "Cigarettes After Sex",
                "albumName": "Cigarettes After Sex",
                "playParams": { "id": "i.lib1", "catalogId": "1234567" }
            },
            "relationships": {
                "catalog": {
                    "data": [{
                        "id": "1234567",
                        "type": "songs",
                        "relationships": {
                            "artists": { "data": [{ "id": "998877", "type": "artists" }] },
                            "albums": { "data": [{ "id": "445566", "type": "albums" }] }
                        }
                    }]
                }
            }
        });
        let mapped = map_track(&library_track).expect("library track");
        assert_eq!(mapped.id, "1234567");
        assert_eq!(mapped.artist_id.as_deref(), Some("998877"));
        assert_eq!(mapped.album_id.as_deref(), Some("445566"));

        let artist_json = serde_json::json!({
            "id": "998877",
            "type": "artists",
            "attributes": { "name": "Cigarettes After Sex" },
            "views": {
                "top-songs": {
                    "data": [{
                        "id": "1234567",
                        "type": "songs",
                        "attributes": {
                            "name": "Apocalypse",
                            "artistName": "Cigarettes After Sex",
                            "albumName": "Cigarettes After Sex",
                            "playParams": { "id": "1234567", "kind": "song" }
                        }
                    }]
                }
            }
        });
        let artist = map_artist_resource(&artist_json).expect("artist");
        assert_eq!(artist.top_songs.len(), 1);
        assert_eq!(artist.top_songs[0].artist_id.as_deref(), Some("998877"));
    }
}
