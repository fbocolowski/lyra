//! Apple Music JSON → [`lyra_core`] types.
//!
//! Operates directly on typed [`crate::wire`] structs (deserialized straight from HTTP bytes
//! without intermediate `serde_json::Value` trees), with zero-clone `&Value` adapters for
//! hydrated recommendations and unit tests.

use std::collections::HashSet;

use lyra_core::{
    Album, Artist, Artwork, AudioTraits, Availability, Item, Playlist, SearchResults, Shelf, Track,
};
use serde::Deserialize;
use serde_json::Value;

use crate::text::{contains_ignore_ascii_case, normalize_display, strip_html};
use crate::wire::{
    RawArtwork, RawAttrs, RawChartsEnvelope, RawNotes, RawRef, RawRelationships, RawResource,
    RawSearchEnvelope, RawSearchSections,
};

#[derive(Clone, Copy, Default)]
struct Inherited<'a> {
    album: &'a str,
    album_id: &'a str,
    artist: &'a str,
    artist_id: &'a str,
    genre: Option<&'a str>,
    release_date: Option<&'a str>,
}

fn from_value<T: for<'de> Deserialize<'de>>(value: &Value) -> Option<T> {
    T::deserialize(value).ok()
}

// ── Typed top-level mappers ──────────────────────────────────────────────────

pub(crate) fn into_search(env: RawSearchEnvelope) -> SearchResults {
    let sections = env.results.unwrap_or(RawSearchSections {
        top_results: env.top_results,
        songs: env.songs,
        albums: env.albums,
        artists: env.artists,
        playlists: env.playlists,
        stations: env.stations,
    });
    SearchResults {
        top: sections
            .top_results
            .data
            .into_iter()
            .filter_map(into_item)
            .collect(),
        songs: sections
            .songs
            .data
            .into_iter()
            .filter_map(into_track)
            .collect(),
        albums: sections
            .albums
            .data
            .into_iter()
            .filter_map(|r| into_album(r, true))
            .collect(),
        artists: sections
            .artists
            .data
            .into_iter()
            .filter_map(into_artist)
            .collect(),
        playlists: sections
            .playlists
            .data
            .into_iter()
            .filter_map(|r| into_playlist(r, Vec::new()))
            .collect(),
        stations: sections
            .stations
            .data
            .into_iter()
            .filter_map(crate::radio::into_station)
            .collect(),
    }
}

pub(crate) fn into_charts(env: RawChartsEnvelope) -> Vec<Shelf> {
    let mut shelves = Vec::new();
    for (key, groups) in env.results {
        for (index, chart) in groups.into_iter().enumerate() {
            let items: Vec<Item> = chart.data.into_iter().filter_map(into_item).collect();
            if items.is_empty() {
                continue;
            }
            let title = chart.name.unwrap_or_else(|| title_from_key(&key));
            let id = chart
                .chart
                .map(|chart_id| format!("{key}-{chart_id}"))
                .unwrap_or_else(|| format!("{key}-{index}"));
            shelves.push(Shelf { id, title, items });
        }
    }
    shelves
}

pub(crate) fn into_item(res: RawResource) -> Option<Item> {
    match res.kind.as_str() {
        "songs" | "library-songs" | "music-videos" | "library-music-videos" | "music-video" => {
            into_track(res).map(Item::Track)
        }
        "albums" | "library-albums" => into_album(res, true).map(Item::Album),
        "playlists" | "library-playlists" => into_playlist(res, Vec::new()).map(Item::Playlist),
        "artists" => into_artist(res).map(Item::Artist),
        "library-artists" => into_library_artist_item(res).map(Item::Artist),
        "stations" => crate::radio::into_station(res).map(Item::Station),
        _ => {
            if res
                .attributes
                .as_ref()
                .and_then(|a| a.play_params.as_ref())
                .is_some_and(|p| p.kind == "musicVideo")
            {
                into_track(res).map(Item::Track)
            } else {
                None
            }
        }
    }
}

fn into_library_artist_item(mut res: RawResource) -> Option<Artist> {
    if let Some(catalog) = res
        .relationships
        .as_mut()
        .and_then(|r| r.catalog.data.drain(..).next())
    {
        if catalog.attributes.is_some() {
            if let Some(artist) = into_artist(catalog) {
                return Some(artist);
            }
        } else if let Some(id) = catalog.id {
            let mut artist = crate::library_artists::into_artist(res)?;
            artist.id = id;
            return Some(artist);
        }
    }
    crate::library_artists::into_artist(res)
}

pub(crate) fn into_album(mut res: RawResource, include_full: bool) -> Option<Album> {
    if res.kind == "library-albums" {
        let has_catalog_id = res
            .relationships
            .as_deref()
            .and_then(|r| r.catalog.data.first())
            .is_some_and(|c| c.id.is_some());
        if has_catalog_id
            && let Some(catalog) = res
                .relationships
                .as_mut()
                .and_then(|r| r.catalog.data.drain(..).next())
        {
            if catalog.attributes.is_some() {
                if let Some(mut album) = into_album(catalog, include_full) {
                    album.in_library = true;
                    if let Some(outer_attrs) = res.attributes.as_mut() {
                        if album.date_added.is_none() {
                            album.date_added = outer_attrs.date_added.take();
                        }
                        if album.title.is_empty()
                            && let Some(name) = outer_attrs.name.take()
                        {
                            album.title = name;
                        }
                        if album.artist.is_empty()
                            && let Some(artist) = outer_attrs.artist_name.take()
                        {
                            album.artist = artist;
                        }
                        if !album.traits.lossless
                            && !album.traits.hi_res_lossless
                            && !album.traits.atmos
                            && !outer_attrs.audio_traits.is_empty()
                        {
                            album.traits = map_traits_slice(&outer_attrs.audio_traits);
                        }
                    }
                    if include_full
                        && album.tracks.is_empty()
                        && let Some(rels) = res.relationships
                    {
                        album.tracks = rels
                            .tracks
                            .data
                            .into_iter()
                            .filter_map(into_track)
                            .collect();
                    }
                    return Some(album);
                }
            } else if let Some(id) = catalog.id {
                let mut album = into_album_body(res, include_full)?;
                album.id = id;
                album.in_library = true;
                return Some(album);
            }
        }
    }
    into_album_body(res, include_full)
}

fn library_membership(kind: &str, rels: Option<&RawRelationships>) -> bool {
    kind.starts_with("library-") || rels.is_some_and(|r| r.library.non_empty)
}

fn into_album_body(res: RawResource, include_full: bool) -> Option<Album> {
    let id = res.id?;
    let in_library = library_membership(&res.kind, res.relationships.as_deref());
    let mut attrs = res.attributes.unwrap_or_default();
    let title = attrs.name.take().unwrap_or_default();
    let artist = attrs.artist_name.take().unwrap_or_default();
    let mut rels = res.relationships.map(|b| *b);
    let artist_id = rels
        .as_mut()
        .and_then(|r| first_ref_id(&mut r.artists.data));
    let traits = if !attrs.audio_traits.is_empty() {
        map_traits_slice(&attrs.audio_traits)
    } else if let Some(cat_traits) = rels
        .as_ref()
        .and_then(|r| r.catalog.data.first())
        .and_then(|c| c.attributes.as_ref())
        .map(|a| &a.audio_traits)
    {
        map_traits_slice(cat_traits)
    } else {
        AudioTraits::default()
    };
    let genre = attrs.genre_names.first().cloned();
    let release = clean_release_date(attrs.release_date.take());
    let release_year = release.as_deref().and_then(parse_release_year);
    let tracks = if include_full {
        let inherited = Inherited {
            album: &title,
            album_id: &id,
            artist: &artist,
            artist_id: artist_id.as_deref().unwrap_or(""),
            genre: genre.as_deref(),
            release_date: release.as_deref(),
        };
        rels.map(|r| {
            r.tracks
                .data
                .into_iter()
                .filter_map(|t| into_track_in(t, inherited))
                .collect()
        })
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut album = Album {
        id,
        title,
        artist,
        artist_id,
        release_year,
        release_date: release,
        date_added: attrs.date_added.take(),
        genre,
        editorial_notes: notes_html(attrs.editorial_notes.take()),
        copyright: attrs.copyright.take(),
        artwork: artwork_from_attrs(&mut attrs),
        traits,
        tracks,
        explicit: attrs
            .content_rating
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("explicit")),
        in_library,
        ..Album::default()
    };
    if include_full && let Some(views) = res.views {
        crate::album_views::apply(&mut album, *views);
    }
    Some(album)
}

pub(crate) fn into_playlist(res: RawResource, extra_tracks: Vec<Track>) -> Option<Playlist> {
    let id = res.id?;
    let is_library = res.kind.starts_with("library-") || id.starts_with("p.");
    let in_library = is_library || library_membership(&res.kind, res.relationships.as_deref());
    let mut attrs = res.attributes.unwrap_or_default();
    let mut rels = res.relationships.map(|b| *b);
    let mut tracks: Vec<Track> = rels
        .as_mut()
        .map(|r| {
            std::mem::take(&mut r.tracks.data)
                .into_iter()
                .filter_map(into_track)
                .collect()
        })
        .unwrap_or_default();
    tracks.extend(extra_tracks);
    let curator = attrs
        .curator_name
        .take()
        .or_else(|| {
            rels.as_mut()
                .and_then(|r| first_ref_name(&mut r.curator.data))
        })
        .or_else(|| {
            rels.as_mut()
                .and_then(|r| first_ref_name(&mut r.curators.data))
        })
        .unwrap_or_default();
    Some(Playlist {
        id,
        title: attrs.name.take().unwrap_or_default(),
        curator,
        description: description_html(attrs.description.take())
            .or_else(|| notes_html(attrs.editorial_notes.take())),
        artwork: artwork_from_attrs(&mut attrs),
        is_library,
        in_library,
        can_edit: attrs.can_edit,
        date_added: attrs.date_added.take(),
        tracks,
    })
}

pub(crate) fn into_artist(res: RawResource) -> Option<Artist> {
    let id = res.id?;
    let mut attrs = res.attributes.unwrap_or_default();
    let name = attrs.name.take().unwrap_or_default();
    let mut views = res.views.map(|b| *b);
    let inherited = Inherited {
        artist: &name,
        artist_id: &id,
        ..Inherited::default()
    };
    let top_songs: Vec<Track> = views
        .as_mut()
        .map(|v| {
            std::mem::take(&mut v.top_songs.data)
                .into_iter()
                .filter_map(|t| into_track_in(t, inherited))
                .map(|mut t| {
                    t.source = Some(lyra_core::PlaySource::Artist);
                    t.popular = true;
                    t
                })
                .collect()
        })
        .unwrap_or_default();
    let rel_albums = res.relationships.map(|r| r.albums.data).unwrap_or_default();
    let albums = select_artist_albums(
        rel_albums,
        views
            .as_mut()
            .map(|v| std::mem::take(&mut v.featured_albums.data)),
        views
            .as_mut()
            .map(|v| std::mem::take(&mut v.full_albums.data)),
        &name,
        &id,
    );
    let mut artist = Artist {
        id,
        genre: attrs.genre_names.first().cloned(),
        bio: bio_html(attrs.artist_bio.take()).or_else(|| notes_html(attrs.editorial_notes.take())),
        artwork: artwork_from_attrs(&mut attrs),
        top_songs,
        albums,
        name,
        ..Artist::default()
    };
    crate::artist_views::apply(&mut artist, &mut attrs, views);
    Some(artist)
}

/// Lightweight artist mapper for album pages ("More by {Artist}" + popular-track matching),
/// skipping bio, editorial notes, and unrelated views.
pub(crate) fn into_artist_albums_and_top_songs(
    res: RawResource,
) -> Option<(Vec<Album>, Vec<Track>)> {
    let id = res.id?;
    let name = res.attributes.and_then(|a| a.name).unwrap_or_default();
    let rel_albums = res.relationships.map(|r| r.albums.data).unwrap_or_default();
    let inherited = Inherited {
        artist: &name,
        artist_id: &id,
        ..Inherited::default()
    };
    let (featured, full, top_songs) = match res.views {
        Some(v) => {
            let v = *v;
            let top = v
                .top_songs
                .data
                .into_iter()
                .filter_map(|t| into_track_in(t, inherited))
                .map(|mut t| {
                    t.source = Some(lyra_core::PlaySource::Artist);
                    t.popular = true;
                    t
                })
                .collect();
            (Some(v.featured_albums.data), Some(v.full_albums.data), top)
        }
        None => (None, None, Vec::new()),
    };
    let albums = select_artist_albums(rel_albums, featured, full, &name, &id);
    Some((albums, top_songs))
}

pub(crate) fn into_track(res: RawResource) -> Option<Track> {
    into_track_in(res, Inherited::default())
}

fn into_track_in(res: RawResource, inherited: Inherited<'_>) -> Option<Track> {
    let id = resolve_track_id(&res)?;
    let in_library = library_membership(&res.kind, res.relationships.as_deref());
    let mut attrs = res.attributes.unwrap_or_default();
    let play_params = attrs.play_params.take();
    let playable = play_params.is_some();
    let cloud_id = play_params
        .as_ref()
        .and_then(|p| p.id.as_deref())
        .or(res.id.as_deref())
        .filter(|s| s.starts_with("i."))
        .map(str::to_string);
    let is_music_video = matches!(
        res.kind.as_str(),
        "music-videos" | "library-music-videos" | "music-video"
    ) || play_params.as_ref().is_some_and(|p| p.kind == "musicVideo");
    let mut rels = res.relationships.map(|b| *b);
    let date_added = attrs
        .date_added
        .take()
        .or_else(|| track_album_date_added(rels.as_mut()));
    let album = attrs
        .album_name
        .take()
        .unwrap_or_else(|| inherited.album.to_string());
    let artist = attrs
        .artist_name
        .take()
        .or_else(|| {
            rels.as_mut()
                .and_then(|r| first_ref_name(&mut r.artists.data))
        })
        .unwrap_or_else(|| inherited.artist.to_string());
    let artist_id =
        track_artist_id(rels.as_mut()).or_else(|| inherited_artist_id(&artist, inherited));
    let album_id = track_album_id(rels.as_mut(), &id).or_else(|| non_empty(inherited.album_id));
    let mut catalog_attrs = rels
        .as_mut()
        .and_then(|r| r.catalog.data.first_mut())
        .and_then(|c| c.attributes.take());
    let traits = if !attrs.audio_traits.is_empty() {
        map_traits_slice(&attrs.audio_traits)
    } else if let Some(cat) = catalog_attrs.as_ref() {
        map_traits_slice(&cat.audio_traits)
    } else {
        AudioTraits::default()
    };
    let composer = attrs
        .composer_name
        .take()
        .or_else(|| {
            let names: Vec<String> = rels
                .as_mut()?
                .composers
                .data
                .drain(..)
                .filter_map(|c| c.attributes.name)
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        })
        .or_else(|| catalog_attrs.as_mut().and_then(|c| c.composer_name.take()));
    let release_date = clean_release_date(attrs.release_date.take())
        .or_else(|| {
            catalog_attrs
                .as_mut()
                .and_then(|c| clean_release_date(c.release_date.take()))
        })
        .or_else(|| inherited.release_date.map(str::to_string));
    let explicit = attrs
        .content_rating
        .as_deref()
        .or_else(|| {
            catalog_attrs
                .as_ref()
                .and_then(|c| c.content_rating.as_deref())
        })
        .is_some_and(|r| r.eq_ignore_ascii_case("explicit"));
    let genre = attrs
        .genre_names
        .drain(..)
        .next()
        .or_else(|| {
            catalog_attrs
                .as_mut()
                .and_then(|c| c.genre_names.drain(..).next())
        })
        .or_else(|| inherited.genre.map(str::to_string));
    let isrc = attrs
        .isrc
        .take()
        .or_else(|| catalog_attrs.as_mut().and_then(|c| c.isrc.take()));
    Some(Track {
        cloud_id,
        source: None,
        availability: availability(playable, release_date.as_deref()),
        id,
        title: attrs.name.take().unwrap_or_default(),
        artist,
        album,
        album_id,
        artist_id,
        duration_ms: attrs.duration_in_millis.unwrap_or(0),
        date_added,
        track_number: positive_u32(attrs.track_number),
        disc_number: positive_u32(attrs.disc_number),
        explicit,
        artwork: artwork_from_attrs(&mut attrs),
        traits,
        is_music_video,
        composer,
        genre,
        release_date,
        isrc,
        in_library,
        popular: attrs.is_popular,
    })
}

/// Library songs play by catalog id: `reportingId` (if catalog), else `catalogId`,
/// else `relationships.catalog.data[0].id`, else `playParams.id`, else `id`.
fn resolve_track_id(res: &RawResource) -> Option<String> {
    if res.kind.starts_with("library-") {
        if let Some(params) = res.attributes.as_ref().and_then(|a| a.play_params.as_ref()) {
            if let Some(id) = params
                .reporting_id
                .as_deref()
                .filter(|id| is_catalog_id(id))
            {
                return Some(id.to_string());
            }
            if let Some(id) = params.catalog_id.as_deref() {
                return Some(id.to_string());
            }
        }
        if let Some(id) = res
            .relationships
            .as_deref()
            .and_then(|r| r.catalog.data.first())
            .and_then(|c| c.id.as_deref())
        {
            return Some(id.to_string());
        }
        if let Some(id) = res
            .attributes
            .as_ref()
            .and_then(|a| a.play_params.as_ref())
            .and_then(|p| p.id.as_deref())
        {
            return Some(id.to_string());
        }
    }
    res.id.clone()
}

fn is_catalog_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

// ── Value adapters (used by recommendations & tests; zero Value cloning) ────

pub(crate) fn map_item(value: &Value) -> Option<Item> {
    into_item(from_value(value)?)
}

#[cfg(test)]
pub(crate) fn map_track(value: &Value) -> Option<Track> {
    into_track(from_value(value)?)
}

#[cfg(test)]
pub(crate) fn map_album_resource(value: &Value) -> Option<Album> {
    into_album(from_value(value)?, true)
}

pub(crate) fn map_playlist_resource(value: &Value, extra_tracks: Vec<Track>) -> Option<Playlist> {
    into_playlist(from_value(value)?, extra_tracks)
}

#[cfg(test)]
pub(crate) fn map_artist_resource(value: &Value) -> Option<Artist> {
    into_artist(from_value(value)?)
}

#[cfg(test)]
pub(crate) fn map_search(value: &Value) -> SearchResults {
    from_value::<RawSearchEnvelope>(value)
        .map(into_search)
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn map_collected_tracks(items: &[Value]) -> Vec<Track> {
    items.iter().filter_map(map_track).collect()
}

// ── Recommendations (hydrated Value trees) ───────────────────────────────────

pub(crate) fn dedupe_recommendations(recs: &mut Vec<Value>) {
    let mut seen = HashSet::with_capacity(recs.len());
    let keep: Vec<bool> = recs
        .iter()
        .map(|rec| {
            match rec
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(id) => seen.insert(id),
                None => true,
            }
        })
        .collect();
    let mut idx = 0;
    recs.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

pub(crate) fn map_recommendation_list(recs: &[Value]) -> Vec<Shelf> {
    let mut shelves = Vec::new();
    let mut seen_rec_ids = HashSet::with_capacity(recs.len());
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
    (first
        .pointer("/attributes/display/kind")
        .and_then(Value::as_str)
        == Some("MusicNotesHeroShelf"))
    .then(|| recommendation_id(first, 0))
}

fn push_recommendation(
    rec: &Value,
    shelves: &mut Vec<Shelf>,
    seen_rec_ids: &mut HashSet<String>,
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

    if !nested.is_empty()
        && own_title.is_some()
        && (is_group || nested.iter().all(|c| recommendation_title(c).is_none()))
    {
        for child in nested {
            collect_recommendation_items(child, &mut items, depth + 1);
        }
        dedupe_items(&mut items);
        if !items.is_empty() {
            shelves.push(Shelf {
                id: recommendation_id(rec, shelves.len()),
                title: own_title.unwrap_or_else(|| "Recommended".into()),
                items,
            });
        }
        return;
    }

    dedupe_items(&mut items);
    if !items.is_empty() {
        shelves.push(Shelf {
            id: recommendation_id(rec, shelves.len()),
            title: own_title.unwrap_or_else(|| "Recommended".into()),
            items,
        });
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
                Some(name) if !contains_ignore_ascii_case(&prefix, &name) => {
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
    let mut seen = HashSet::with_capacity(items.len());
    let keep: Vec<bool> = items
        .iter()
        .map(|item| seen.insert((std::mem::discriminant(item), item.id())))
        .collect();
    let mut idx = 0;
    items.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

fn dedupe_shelf_ids(shelves: &mut [Shelf]) {
    let mut seen = HashSet::with_capacity(shelves.len());
    for (i, shelf) in shelves.iter_mut().enumerate() {
        if shelf.id.is_empty() {
            shelf.id = format!("shelf-{i}");
        }
        if !seen.insert(shelf.id.clone()) {
            let base = shelf.id.clone();
            let mut n = 2usize;
            loop {
                let candidate = format!("{base}-{n}");
                if seen.insert(candidate.clone()) {
                    shelf.id = candidate;
                    break;
                }
                n += 1;
            }
        }
    }
}

// ── Shared field helpers ─────────────────────────────────────────────────────

fn map_traits_slice(items: &[String]) -> AudioTraits {
    let mut traits = AudioTraits::default();
    for item in items {
        match item.as_str() {
            "lossless" => traits.lossless = true,
            "hi-res-lossless" => traits.hi_res_lossless = true,
            "atmos" | "spatial" | "dolby-atmos" => traits.atmos = true,
            _ => {}
        }
    }
    traits
}

pub(crate) fn into_artwork(art: RawArtwork) -> Option<Artwork> {
    Some(Artwork {
        url_template: art.url?,
        width: art.width.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
        height: art.height.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
        bg_color: clean_color(art.bg_color),
        text_color1: clean_color(art.text_color1),
        text_color2: clean_color(art.text_color2),
    })
}

fn clean_color(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let trimmed = raw.trim_start_matches('#');
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == raw.len() {
        Some(raw)
    } else {
        Some(trimmed.to_string())
    }
}

/// Wide editorial crop for the artist hero.
pub(crate) fn banner_artwork(entries: &[(String, RawArtwork)]) -> Option<Artwork> {
    const KEYS: &[&str] = &[
        "bannerUber",
        "subscriptionHero",
        "storeFlowcase",
        "centeredFullscreenBackground",
    ];
    for key in KEYS {
        if let Some((_, raw)) = entries.iter().find(|(k, _)| k == key)
            && let Some(art) = into_artwork(raw.clone())
        {
            return Some(art);
        }
    }
    None
}

fn artwork_from_attrs(attrs: &mut RawAttrs) -> Option<Artwork> {
    attrs.artwork.take().and_then(into_artwork).or_else(|| {
        let mut best: Option<(i64, Artwork)> = None;
        for (key, item) in &attrs.editorial_artwork {
            let Some(art) = into_artwork(item.clone()) else {
                continue;
            };
            let rank = editorial_rank(key, art.width, art.height);
            if best.as_ref().is_none_or(|(score, _)| rank > *score) {
                best = Some((rank, art));
            }
        }
        best.map(|(_, art)| art)
    })
}

fn editorial_rank(key: &str, width: u32, height: u32) -> i64 {
    if width == 0 || height == 0 {
        return i64::MIN;
    }
    let (w, h) = (i64::from(width), i64::from(height));
    let (short, long) = (w.min(h), w.max(h));
    let mut rank = 1000 * short / long + short / 50;
    if contains_ignore_ascii_case(key, "square") {
        rank += 100;
    }
    rank
}

fn notes_html(notes: Option<RawNotes>) -> Option<String> {
    let n = notes?;
    let raw = n.standard.or(n.short)?;
    non_empty_owned(strip_html(&raw))
}

fn description_html(notes: Option<RawNotes>) -> Option<String> {
    let n = notes?;
    let raw = n.raw.or(n.standard).or(n.short)?;
    non_empty_owned(strip_html(&raw))
}

fn bio_html(notes: Option<RawNotes>) -> Option<String> {
    let n = notes?;
    let raw = n.raw.or(n.standard).or(n.short).or(n.text)?;
    non_empty_owned(strip_html(&raw))
}

fn clean_release_date(raw: Option<String>) -> Option<String> {
    let date = raw?;
    let trimmed = date.split('T').next().unwrap_or(&date).trim();
    if trimmed.len() >= 4 && trimmed.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        if trimmed.len() == date.len() {
            Some(date)
        } else {
            Some(trimmed.to_string())
        }
    } else {
        None
    }
}

fn parse_release_year(date: &str) -> Option<u32> {
    let year: u32 = date.get(..4)?.parse().ok()?;
    (1000..=2999).contains(&year).then_some(year)
}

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

fn first_ref_id(refs: &mut [RawRef]) -> Option<String> {
    refs.first_mut().and_then(|r| r.id.take())
}

fn first_ref_name(refs: &mut [RawRef]) -> Option<String> {
    refs.first_mut().and_then(|r| r.attributes.name.take())
}

fn positive_u32(n: Option<u64>) -> Option<u32> {
    n.filter(|&v| v > 0).and_then(|v| u32::try_from(v).ok())
}

/// Checks direct track `artists` first, then falls back to a nested `catalog`
/// relationship on `library-songs` when present.
fn track_artist_id(rels: Option<&mut RawRelationships>) -> Option<String> {
    let rels = rels?;
    first_ref_id(&mut rels.artists.data).or_else(|| {
        rels.catalog
            .data
            .first_mut()
            .and_then(|c| c.relationships.as_deref_mut())
            .and_then(|r| first_ref_id(&mut r.artists.data))
    })
}

fn is_library_album(res: &RawResource) -> bool {
    res.kind == "library-albums" || res.id.as_deref().is_some_and(|id| id.starts_with("l."))
}

/// Reads `dateAdded` from a song's included `library-albums` relationship when Apple
/// omits `dateAdded` on `library-songs` attributes.
fn track_album_date_added(rels: Option<&mut RawRelationships>) -> Option<String> {
    rels?
        .albums
        .data
        .iter_mut()
        .find_map(|a| a.attributes.as_mut()?.date_added.take())
}

/// Checks direct catalog track `albums` first, then falls back to a nested `catalog`
/// relationship on `library-songs`. A `library-albums` (`l.*`) ID is used only for
/// library-only uploads without a catalog song ID so catalog-matched library songs do
/// not inherit private `l.*` album IDs (which would break share links).
fn track_album_id(rels: Option<&mut RawRelationships>, track_id: &str) -> Option<String> {
    let rels = rels?;
    if let Some(id) = rels
        .albums
        .data
        .first_mut()
        .filter(|a| !is_library_album(a))
        .and_then(|a| a.id.take())
    {
        return Some(id);
    }
    if let Some(id) = rels
        .catalog
        .data
        .first_mut()
        .and_then(|c| c.relationships.as_deref_mut())
        .and_then(|r| r.albums.data.first_mut())
        .and_then(|a| a.id.take())
    {
        return Some(id);
    }
    lyra_core::is_library_song_id(track_id)
        .then(|| rels.albums.data.first_mut().and_then(|a| a.id.take()))
        .flatten()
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
    if artist.is_empty() || credited.is_empty() {
        return false;
    }
    // Zero-allocation fast path: handles ~99% of album tracks & artist discographies.
    if credited.eq_ignore_ascii_case(artist) {
        return true;
    }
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
    rest.starts_with([',', '&'])
        || rest.starts_with("and ")
        || rest.starts_with("feat")
        || rest.starts_with("ft.")
}

fn select_artist_albums(
    rel_albums: Vec<RawResource>,
    featured: Option<Vec<RawResource>>,
    full: Option<Vec<RawResource>>,
    name: &str,
    id: &str,
) -> Vec<Album> {
    let owned = owned_albums(rel_albums, name, id);
    if !owned.is_empty() {
        return owned;
    }
    if let Some(items) = featured {
        let list: Vec<Album> = items
            .into_iter()
            .filter_map(|r| into_album(r, true))
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    full.map(|items| {
        items
            .into_iter()
            .filter_map(|r| into_album(r, true))
            .collect()
    })
    .unwrap_or_default()
}

fn owned_albums(items: Vec<RawResource>, name: &str, id: &str) -> Vec<Album> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(attrs) = item.attributes.as_ref() else {
            continue;
        };
        if attrs.is_single || attrs.name.is_none() {
            continue;
        }
        let owned = (!id.is_empty()
            && item
                .relationships
                .as_deref()
                .is_some_and(|r| r.artists.data.iter().any(|a| a.id.as_deref() == Some(id))))
            || attrs
                .artist_name
                .as_deref()
                .is_some_and(|credited| primary_artist_match(credited, name));
        if !owned {
            continue;
        }
        if let Some(album) = into_album(item, false)
            && seen.insert(album.id.clone())
        {
            out.push(album);
        }
    }
    out
}

pub(crate) fn json_str(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn display_str(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => non_empty_owned(normalize_display(text)),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

fn non_empty_owned(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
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

const POPULAR_EDITION_KEYWORDS: &[&str] = &[
    "deluxe",
    "remaster",
    "remastered",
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
    "feat",
    "ft",
    "featuring",
    "digital",
    "standard",
    "original",
    "mastered",
];

const POPULAR_DASH_KEYWORDS: &[&str] = &[
    "single",
    "ep",
    "deluxe",
    "remaster",
    "remastered",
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

fn has_whole_phrase(normalized: &str, phrase: &str) -> bool {
    if phrase.is_empty() || normalized.len() < phrase.len() {
        return false;
    }
    let bytes = normalized.as_bytes();
    let mut offset = 0;
    while let Some(rel) = normalized[offset..].find(phrase) {
        let start = offset + rel;
        let end = start + phrase.len();
        let left_ok = start == 0 || bytes[start - 1] == b' ';
        let right_ok = end == bytes.len() || bytes[end] == b' ';
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
        while offset < bytes.len() && !normalized.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

fn contains_edition_keyword(text: &str, keywords: &[&str]) -> bool {
    let normalized = collapse_alnum(text);
    keywords.iter().any(|kw| has_whole_phrase(&normalized, kw))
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

fn strip_popular_edition_groups(lower: &str) -> String {
    let mut out = String::with_capacity(lower.len());
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let close = match bytes[i] {
            b'(' => Some(b')'),
            b'[' => Some(b']'),
            _ => None,
        };
        if let Some(close_byte) = close
            && let Some(rel_end) = lower[i + 1..].find(close_byte as char)
        {
            let inner = &lower[i + 1..i + 1 + rel_end];
            if contains_edition_keyword(inner, POPULAR_EDITION_KEYWORDS) {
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

fn normalize_popular_title(title: &str) -> String {
    let lower = normalize_display(title).to_lowercase();
    let stripped = strip_popular_edition_groups(&lower);
    let mut trimmed = stripped.trim();
    for sep in [" - ", " — ", " – "] {
        if let Some((head, tail)) = trimmed.rsplit_once(sep)
            && !head.trim().is_empty()
            && contains_edition_keyword(tail, POPULAR_DASH_KEYWORDS)
        {
            trimmed = head;
            break;
        }
    }
    collapse_alnum(trimmed)
}

fn normalize_popular_artist(artist: &str) -> String {
    let lower = normalize_display(artist).to_lowercase();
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
    collapse_alnum(&primary.replace('&', " and "))
}

fn normalized_popular_key(title: &str, artist: &str) -> Option<(String, String)> {
    let t = normalize_popular_title(title);
    let a = normalize_popular_artist(artist);
    (!t.is_empty() && !a.is_empty()).then_some((t, a))
}

/// Marks tracks on `album` that appear in `top_songs` as `popular = true`, matching by
/// catalog track ID or normalized `(title, artist)`. Existing `popular = true` flags are
/// preserved, and non-matching tracks are left unchanged.
pub fn mark_popular_tracks(album: &mut Album, top_songs: &[Track]) {
    if top_songs.is_empty() || album.tracks.is_empty() {
        return;
    }
    let mut ids: HashSet<&str> = HashSet::with_capacity(top_songs.len());
    let mut keys: HashSet<(String, String)> = HashSet::with_capacity(top_songs.len());
    for song in top_songs {
        let id = song.id.trim();
        if !id.is_empty() {
            ids.insert(id);
        }
        if !song.is_music_video
            && let Some(key) = normalized_popular_key(&song.title, &song.artist)
        {
            keys.insert(key);
        }
    }
    for track in &mut album.tracks {
        if track.popular {
            continue;
        }
        let id = track.id.trim();
        if (!id.is_empty() && ids.contains(id))
            || (!track.is_music_video
                && normalized_popular_key(&track.title, &track.artist)
                    .is_some_and(|key| keys.contains(&key)))
        {
            track.popular = true;
        }
    }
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

    fn album_from_response(value: &Value) -> Option<Album> {
        value
            .get("data")?
            .as_array()?
            .first()
            .and_then(map_album_resource)
    }

    fn library_tracks_from_response(value: &Value) -> Vec<Track> {
        map_collected_tracks(
            value
                .get("data")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        )
    }

    fn map_recommendations(value: &Value) -> Vec<Shelf> {
        map_recommendation_list(
            value
                .get("data")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        )
    }

    fn load(name: &str) -> Value {
        serde_json::from_str(&crate::fixture(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    }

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
        assert_eq!(tracks[2].id, "1887716036");
        assert_eq!(tracks[3].id, "123456789");
    }

    #[test]
    fn library_song_without_catalog_id_uses_its_catalog_match_then_its_library_id() {
        let tracks = library_tracks_from_response(&load("library_song.json"));
        assert_eq!(tracks[4].id, "1440857781");
        assert_eq!(tracks[5].id, "i.upload");
    }

    #[test]
    fn search_sections_are_read_under_the_web_players_names() {
        let section = |kind: &str, name: &str| {
            serde_json::json!({"data": [{"id": "1", "type": kind, "attributes": {
                "name": name, "artistName": "A", "playParams": {"id": "1", "kind": "song"}
            }}]})
        };
        let found = map_search(&serde_json::json!({"results": {
            "top": section("artists", "Top"),
            "song": section("songs", "Song"),
            "album": section("albums", "Album"),
            "artist": section("artists", "Artist"),
            "playlist": section("playlists", "Playlist"),
            "station": section("stations", "Station"),
        }}));
        assert_eq!(found.top[0].title(), "Top");
        assert_eq!(found.songs[0].title, "Song");
        assert_eq!(found.albums[0].title, "Album");
        assert_eq!(found.artists[0].name, "Artist");
        assert_eq!(found.playlists[0].title, "Playlist");
        assert_eq!(found.stations[0].name, "Station");
    }

    #[test]
    fn search_top_results() {
        let results = map_search(&load("search.json"));
        assert_eq!(results.top.len(), 2);
        assert!(
            matches!(&results.top[0], Item::Artist(a) if a.name == "Daft Punk" && a.id == "5468295")
        );
        assert!(
            matches!(&results.top[1], Item::Track(t) if t.title == "One More Time" && t.id == "697195462" && t.playable())
        );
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
        let results = map_search(&serde_json::from_str(raw).unwrap());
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
                                            "data": [{ "id": "100", "type": "albums", "attributes": { "name": "Discovery", "artistName": "Daft Punk" } }]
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
                                                { "id": "100", "type": "albums", "attributes": { "name": "Discovery", "artistName": "Daft Punk" } },
                                                { "id": "ra.u-discovery", "type": "stations", "attributes": { "name": "Discovery Station", "isLive": false, "playParams": { "format": "tracks" } } }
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
                            "data": [{ "id": "200", "type": "albums", "attributes": { "name": "Cross", "artistName": "Justice" } }]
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
                            "data": [{ "id": "ra.u-personal", "type": "stations", "attributes": { "name": "My Station", "isLive": false, "playParams": { "format": "tracks" } } }]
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
                "catalog": { "data": [{ "id": "5468295", "type": "artists", "attributes": { "name": "Daft Punk" } }] }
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
                    "data": [{ "id": "100", "type": "albums", "attributes": { "name": "Animals", "artistName": "Pink Floyd" } }]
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
                                            "data": [{ "id": "101", "type": "albums", "attributes": { "name": "Homework", "artistName": "Daft Punk" } }]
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
                    "attributes": { "titleWithoutName": { "stringForDisplay": "More Like" } },
                    "relationships": {
                        "primary-content": {
                            "data": [{ "id": "5468295", "type": "artists", "attributes": { "name": "Daft Punk" } }]
                        },
                        "contents": {
                            "data": [{ "id": "202", "type": "albums", "attributes": { "name": "Cross", "artistName": "Justice" } }]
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
        assert!(artist.top_songs[0].popular);
    }

    #[test]
    fn mark_popular_tracks_matches_by_id_and_normalized_title_artist() {
        let mut album = album_from_response(&load("album_views.json")).expect("album");
        album.tracks.push(Track {
            id: "697199999".into(),
            title: "Aerodynamic".into(),
            artist: "Daft Punk".into(),
            ..Track::default()
        });
        album.tracks.push(Track {
            id: "697199998".into(),
            title: "Harder, Better, Faster, Stronger (2021 Remaster)".into(),
            artist: "Daft Punk".into(),
            ..Track::default()
        });
        album.tracks.push(Track {
            id: "697199997".into(),
            title: "One More Time".into(),
            artist: "Daft Punk".into(),
            is_music_video: true,
            ..Track::default()
        });

        let artist_val = load("artist_views.json");
        let artist = map_artist_resource(artist_val.pointer("/data/0").unwrap()).expect("artist");
        let mut top_songs = artist.top_songs;
        top_songs.push(Track {
            id: "different-single-id".into(),
            title: "Harder Better Faster Stronger - Single".into(),
            artist: "Daft Punk feat. Robot".into(),
            ..Track::default()
        });

        mark_popular_tracks(&mut album, &top_songs);
        assert!(album.tracks[0].popular, "One More Time matched by ID");
        assert!(album.tracks[1].popular, "Digital Love matched by ID");
        assert!(
            !album.tracks[2].popular,
            "Aerodynamic is not in top_songs and must stay non-popular"
        );
        assert!(
            album.tracks[3].popular,
            "Harder Better Faster Stronger matched by normalized (title, artist)"
        );
        assert!(
            !album.tracks[4].popular,
            "music video with different ID must not match song by title/artist"
        );
    }

    #[test]
    fn popular_title_normalization_uses_whole_word_edition_boundaries() {
        // Regression: "ep" must not match substrings inside "Deep" or "September".
        assert_eq!(
            normalize_popular_title("Midnight - Deep House Remix"),
            "midnight deep house remix"
        );
        assert_eq!(
            normalize_popular_title("Midnight - Live in September"),
            "midnight live in september"
        );
        // Substrings inside parenthetical titles must not trigger edition stripping.
        assert_eq!(
            normalize_popular_title("Midnight (Monologue)"),
            "midnight monologue"
        );
        assert_eq!(
            normalize_popular_title("Midnight (Cleanse)"),
            "midnight cleanse"
        );
        assert_eq!(
            normalize_popular_title("Midnight (Left Behind)"),
            "midnight left behind"
        );

        // Legitimate whole-word edition tokens still strip cleanly.
        assert_eq!(normalize_popular_title("Midnight - EP"), "midnight");
        assert_eq!(normalize_popular_title("Midnight - Single"), "midnight");
        assert_eq!(
            normalize_popular_title("Midnight (2021 Remastered)"),
            "midnight"
        );
        assert_eq!(
            normalize_popular_title("Midnight (Deluxe Edition)"),
            "midnight"
        );
        assert_eq!(
            normalize_popular_title("Midnight (feat. Guest)"),
            "midnight"
        );
        assert_eq!(normalize_popular_title("Midnight (ft. Guest)"), "midnight");

        // End-to-end mark_popular_tracks must NOT star a remix or live cut when only the studio
        // track is popular.
        let mut album = Album {
            id: "alb-1".into(),
            title: "Midnight".into(),
            artist: "Artist".into(),
            tracks: vec![
                Track {
                    id: "t-remix".into(),
                    title: "Midnight - Deep House Remix".into(),
                    artist: "Artist".into(),
                    ..Track::default()
                },
                Track {
                    id: "t-live".into(),
                    title: "Midnight - Live in September".into(),
                    artist: "Artist".into(),
                    ..Track::default()
                },
                Track {
                    id: "t-ep".into(),
                    title: "Midnight - EP".into(),
                    artist: "Artist".into(),
                    ..Track::default()
                },
            ],
            ..Album::default()
        };
        let top_songs = vec![Track {
            id: "t-studio".into(),
            title: "Midnight".into(),
            artist: "Artist".into(),
            ..Track::default()
        }];
        mark_popular_tracks(&mut album, &top_songs);
        assert!(
            !album.tracks[0].popular,
            "Deep House Remix must not match EP"
        );
        assert!(
            !album.tracks[1].popular,
            "Live in September must not match EP"
        );
        assert!(album.tracks[2].popular, "whole-word EP suffix should match");
    }

    #[test]
    fn track_preserves_popularity_attribute_hint() {
        let track = map_track(&serde_json::json!({
            "id": "101",
            "type": "songs",
            "attributes": {
                "name": "Star Track",
                "artistName": "Artist",
                "isPopular": true,
                "playParams": { "id": "101", "kind": "song" }
            }
        }))
        .unwrap();
        assert!(track.popular);

        let plain = map_track(&serde_json::json!({
            "id": "102",
            "type": "songs",
            "attributes": {
                "name": "Deep Cut",
                "artistName": "Artist",
                "playParams": { "id": "102", "kind": "song" }
            }
        }))
        .unwrap();
        assert!(!plain.popular);
    }

    #[test]
    fn library_song_inherits_date_added_from_library_album_without_leaking_library_album_id() {
        let with_lib_album = map_track(&serde_json::json!({
            "id": "i.lib1",
            "type": "library-songs",
            "attributes": {
                "name": "Get Lucky",
                "artistName": "Daft Punk",
                "albumName": "Random Access Memories",
                "playParams": { "id": "i.lib1", "catalogId": "617154367" }
            },
            "relationships": {
                "albums": {
                    "data": [{
                        "id": "l.alb1",
                        "type": "library-albums",
                        "attributes": { "dateAdded": "2026-03-10T12:00:00Z" }
                    }]
                }
            }
        }))
        .unwrap();
        assert_eq!(with_lib_album.id, "617154367");
        assert_eq!(
            with_lib_album.date_added.as_deref(),
            Some("2026-03-10T12:00:00Z")
        );
        assert_eq!(
            with_lib_album.album_id, None,
            "catalog-matched library song must not inherit private l.* album id"
        );

        let with_nested_catalog_album = map_track(&serde_json::json!({
            "id": "i.lib2",
            "type": "library-songs",
            "attributes": {
                "name": "Instant Crush",
                "artistName": "Daft Punk",
                "dateAdded": "2026-04-01T00:00:00Z",
                "playParams": { "id": "i.lib2", "catalogId": "617154368" }
            },
            "relationships": {
                "albums": {
                    "data": [{
                        "id": "l.alb2",
                        "type": "library-albums",
                        "attributes": { "dateAdded": "2024-01-01T00:00:00Z" }
                    }]
                },
                "catalog": {
                    "data": [{
                        "id": "617154368",
                        "type": "songs",
                        "relationships": {
                            "albums": { "data": [{ "id": "617154241", "type": "albums" }] }
                        }
                    }]
                }
            }
        }))
        .unwrap();
        assert_eq!(
            with_nested_catalog_album.date_added.as_deref(),
            Some("2026-04-01T00:00:00Z"),
            "song-level dateAdded takes precedence over album dateAdded"
        );
        assert_eq!(
            with_nested_catalog_album.album_id.as_deref(),
            Some("617154241"),
            "nested catalog album id wins over library-albums id"
        );

        let upload = map_track(&serde_json::json!({
            "id": "i.upload1",
            "type": "library-songs",
            "attributes": {
                "name": "Home Demo",
                "artistName": "Me",
                "playParams": { "id": "i.upload1" }
            },
            "relationships": {
                "albums": {
                    "data": [{
                        "id": "l.uploadAlb",
                        "type": "library-albums",
                        "attributes": { "dateAdded": "2025-11-01T00:00:00Z" }
                    }]
                }
            }
        }))
        .unwrap();
        assert_eq!(upload.id, "i.upload1");
        assert_eq!(upload.date_added.as_deref(), Some("2025-11-01T00:00:00Z"));
        assert_eq!(upload.album_id.as_deref(), Some("l.uploadAlb"));
    }

    #[test]
    fn library_song_inherits_audio_traits_and_metadata_from_catalog_relationship() {
        let live_library_song = serde_json::json!({
            "id": "i.libSong1",
            "type": "library-songs",
            "attributes": {
                "name": "Random Access",
                "artistName": "Daft Punk",
                "albumName": "Random Access Memories",
                "durationInMillis": 250000,
                "trackNumber": 3,
                "playParams": {
                    "id": "i.libSong1",
                    "kind": "song",
                    "catalogId": "617154367"
                }
            },
            "relationships": {
                "albums": {
                    "data": [{
                        "id": "l.alb1",
                        "type": "library-albums",
                        "attributes": { "dateAdded": "2026-04-10T10:00:00Z" }
                    }]
                },
                "catalog": {
                    "data": [{
                        "id": "617154367",
                        "type": "songs",
                        "attributes": {
                            "audioTraits": ["lossless", "hi-res-lossless", "atmos"],
                            "composerName": "Thomas Bangalter & Guy-Manuel de Homem-Christo",
                            "isrc": "USQX91300108",
                            "releaseDate": "2013-05-17",
                            "contentRating": "explicit",
                            "genreNames": ["Electronic", "Music"]
                        }
                    }]
                }
            }
        });
        let mapped = map_track(&live_library_song).expect("library song");
        assert_eq!(mapped.id, "617154367");
        assert_eq!(mapped.cloud_id.as_deref(), Some("i.libSong1"));
        assert!(mapped.traits.lossless);
        assert!(mapped.traits.hi_res_lossless);
        assert!(mapped.traits.atmos);
        assert_eq!(
            mapped.composer.as_deref(),
            Some("Thomas Bangalter & Guy-Manuel de Homem-Christo")
        );
        assert_eq!(mapped.isrc.as_deref(), Some("USQX91300108"));
        assert_eq!(mapped.release_date.as_deref(), Some("2013-05-17"));
        assert!(mapped.explicit);
        assert_eq!(mapped.genre.as_deref(), Some("Electronic"));
        assert_eq!(mapped.date_added.as_deref(), Some("2026-04-10T10:00:00Z"));

        // Explicit empty outer audioTraits also falls back to catalog traits,
        // while present outer metadata fields take precedence over catalog values.
        let with_empty_outer_traits = serde_json::json!({
            "id": "i.libSong2",
            "type": "library-songs",
            "attributes": {
                "name": "Clean Cut",
                "artistName": "Artist",
                "audioTraits": [],
                "contentRating": "clean",
                "genreNames": ["Jazz"],
                "playParams": { "id": "i.libSong2", "catalogId": "999888777" }
            },
            "relationships": {
                "catalog": {
                    "data": [{
                        "id": "999888777",
                        "type": "songs",
                        "attributes": {
                            "audioTraits": ["lossless", "spatial"],
                            "contentRating": "explicit",
                            "genreNames": ["Pop"]
                        }
                    }]
                }
            }
        });
        let mapped2 = map_track(&with_empty_outer_traits).expect("library song 2");
        assert!(mapped2.traits.lossless);
        assert!(!mapped2.traits.hi_res_lossless);
        assert!(mapped2.traits.atmos);
        assert!(
            !mapped2.explicit,
            "outer contentRating must win over catalog"
        );
        assert_eq!(mapped2.genre.as_deref(), Some("Jazz"));
    }

    #[test]
    fn library_album_inherits_audio_traits_from_catalog_relationship() {
        let full_catalog_rel = serde_json::json!({
            "id": "l.libAlb1",
            "type": "library-albums",
            "attributes": {
                "name": "Random Access Memories",
                "artistName": "Daft Punk",
                "dateAdded": "2026-04-12T08:30:00Z",
                "audioTraits": []
            },
            "relationships": {
                "catalog": {
                    "data": [{
                        "id": "617154241",
                        "type": "albums",
                        "attributes": {
                            "name": "Random Access Memories",
                            "artistName": "Daft Punk",
                            "audioTraits": ["lossless", "hi-res-lossless", "atmos"]
                        }
                    }]
                }
            }
        });
        let album = map_album_resource(&full_catalog_rel).expect("library album");
        assert_eq!(album.id, "617154241");
        assert!(album.in_library);
        assert_eq!(album.date_added.as_deref(), Some("2026-04-12T08:30:00Z"));
        assert!(album.traits.lossless);
        assert!(album.traits.hi_res_lossless);
        assert!(album.traits.atmos);

        // Partial catalog entry without id still feeds audioTraits into into_album_body.
        let catalog_traits_only = serde_json::json!({
            "id": "l.libAlb2",
            "type": "library-albums",
            "attributes": {
                "name": "Discovery",
                "artistName": "Daft Punk",
                "dateAdded": "2026-04-13T09:00:00Z"
            },
            "relationships": {
                "catalog": {
                    "data": [{
                        "type": "albums",
                        "attributes": {
                            "audioTraits": ["lossless", "hi-res-lossless", "atmos"]
                        }
                    }]
                }
            }
        });
        let album2 = map_album_resource(&catalog_traits_only).expect("library album 2");
        assert_eq!(album2.id, "l.libAlb2");
        assert!(album2.in_library);
        assert!(album2.traits.lossless);
        assert!(album2.traits.hi_res_lossless);
        assert!(album2.traits.atmos);
    }
}
