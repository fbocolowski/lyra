//! Catalog genres, genre charts, the New page, and search suggestions.
//!
//! Documented Apple Music API routes. This client calls them on
//! `amp-api.music.apple.com`, the same `/v1/catalog` paths as `api.music.apple.com`.
//!
//! - Get Multiple Catalog Genres — `GET /v1/catalog/{storefront}/genres`
//!   <https://developer.apple.com/documentation/applemusicapi/get-multiple-catalog-genres>
//! - Get a Catalog Genre — `GET /v1/catalog/{storefront}/genres/{id}`
//!   <https://developer.apple.com/documentation/applemusicapi/get-a-catalog-genre>
//! - Get Catalog Charts — `GET /v1/catalog/{storefront}/charts`
//!   <https://developer.apple.com/documentation/applemusicapi/get-catalog-charts>
//!   Genre pages add the documented `genre` query. Types: songs, albums, playlists.
//! - Get Catalog Search Suggestions — `GET /v1/catalog/{storefront}/search/suggestions`
//!   <https://developer.apple.com/documentation/applemusicapi/get-catalog-search-suggestions>
//!   `kinds=terms,topResults`.
//!
//! Apple's chart reference does not document a `new-releases` chart or a catalog
//! new-releases collection. The New page is the charts response (top songs, albums,
//! and playlist charts) plus genre categories. Playlist charts are the documented
//! editorial playlists. Undocumented editorial room/grouping routes are not called.

use lyra_core::{BrowseHome, Genre, GenreDetail, Item, SearchSuggestions};
use serde_json::Value;

use crate::{AppleMusic, map, spawn_inheriting};

/// Apple's "Music" genre. Its children are the category tiles.
const MUSIC_GENRE_ID: &str = "34";

pub(crate) const CHART_TYPES: &str = "songs,albums,playlists";
pub(crate) const SUGGESTION_KINDS: &str = "terms,topResults";

pub(crate) fn genres(client: &AppleMusic) -> lyra_core::Result<Vec<Genre>> {
    let storefront = client.storefront()?;
    let tag = client.locale_tag()?;
    if let Some(cached) = client.cached_genres(&storefront, &tag) {
        return Ok(cached);
    }
    let value = client.get_catalog(&format!("/v1/catalog/{storefront}/genres"), &[])?;
    let list = top_level_genres(genres_from_page(&value));
    if !list.is_empty() {
        client.cache_genres(&storefront, &tag, &list);
    }
    Ok(list)
}

pub(crate) fn genre_detail(client: &AppleMusic, id: &str) -> lyra_core::Result<GenreDetail> {
    let storefront = client.storefront()?;
    let tag = client.locale_tag()?;
    let id = catalog_id(id)?;
    let charts_path = format!("/v1/catalog/{storefront}/charts");
    let charts_query = [
        ("types", CHART_TYPES),
        ("genre", id),
        ("limit", "20"),
        ("include[songs]", "albums,artists"),
    ];
    // Fast path: when Browse already loaded genres, skip the redundant GET /genres/{id}.
    if let Some(cached_genre) = client
        .cached_genres(&storefront, &tag)
        .and_then(|list| list.into_iter().find(|g| g.id == id))
    {
        let charts = client.get_catalog(&charts_path, &charts_query)?;
        return Ok(GenreDetail {
            genre: cached_genre,
            shelves: map::map_charts(&charts),
        });
    }
    // Cold path: fetch genre metadata and genre charts in parallel (1 RTT instead of 2).
    let (genre_res, charts_res) = std::thread::scope(|s| {
        let genre_path = format!("/v1/catalog/{storefront}/genres/{id}");
        let genre_h = spawn_inheriting(s, move || client.get_catalog(&genre_path, &[]));
        let charts_res = client.get_catalog(&charts_path, &charts_query);
        let genre_res = genre_h
            .join()
            .unwrap_or_else(|_| Err(lyra_core::Error::Other("genre worker panicked".into())));
        (genre_res, charts_res)
    });
    let value = genre_res?;
    let genre = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(map_genre)
        .ok_or(lyra_core::Error::NotFound)?;
    let charts = charts_res?;
    Ok(GenreDetail {
        genre,
        shelves: map::map_charts(&charts),
    })
}

pub(crate) fn browse_home(client: &AppleMusic) -> lyra_core::Result<BrowseHome> {
    let storefront = client.storefront()?;
    // Prime locale tag once before fanning out so both requests reuse it.
    let _ = client.locale_tag()?;
    let (charts, genres) = std::thread::scope(|s| {
        let genres_h = spawn_inheriting(s, || genres(client));
        let charts = client.get_catalog(
            &format!("/v1/catalog/{storefront}/charts"),
            &[
                ("types", CHART_TYPES),
                ("limit", "20"),
                ("include[songs]", "albums,artists"),
            ],
        );
        let genres = genres_h
            .join()
            .unwrap_or_else(|_| Err(lyra_core::Error::Other("genres worker panicked".into())));
        (charts, genres)
    });
    match (charts, genres) {
        (Err(lyra_core::Error::SessionExpired), _) | (_, Err(lyra_core::Error::SessionExpired)) => {
            Err(lyra_core::Error::SessionExpired)
        }
        (Err(charts_err), Err(_)) => Err(charts_err),
        (charts, genres) => {
            let charts = match charts {
                Ok(value) => map::map_charts(&value),
                Err(err) => {
                    log::warn!("browse charts unavailable: {err}");
                    Vec::new()
                }
            };
            let genres = match genres {
                Ok(list) => list,
                Err(err) => {
                    log::warn!("browse genres unavailable: {err}");
                    Vec::new()
                }
            };
            Ok(BrowseHome { charts, genres })
        }
    }
}

pub(crate) fn search_suggestions(
    client: &AppleMusic,
    query: &str,
) -> lyra_core::Result<SearchSuggestions> {
    let storefront = client.storefront()?;
    let value = client.get_catalog(
        &format!("/v1/catalog/{storefront}/search/suggestions"),
        &[
            ("term", query),
            ("kinds", SUGGESTION_KINDS),
            ("types", "songs,albums,artists,playlists"),
        ],
    )?;
    Ok(map_search_suggestions(&value))
}

pub(crate) fn top_level_genres(genres: Vec<Genre>) -> Vec<Genre> {
    let children: Vec<Genre> = genres
        .iter()
        .filter(|genre| is_music_child(genre) && !genre.name.is_empty())
        .cloned()
        .collect();
    if !children.is_empty() {
        return children;
    }
    genres
        .into_iter()
        .filter(|genre| {
            genre.parent_id.is_none() && genre.id != MUSIC_GENRE_ID && !genre.name.is_empty()
        })
        .collect()
}

fn is_music_child(genre: &Genre) -> bool {
    genre.parent_id.as_deref() == Some(MUSIC_GENRE_ID)
        || genre
            .parent_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("Music"))
}

fn genres_from_page(value: &Value) -> Vec<Genre> {
    value
        .get("data")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(map_genre).collect())
        .unwrap_or_default()
}

pub(crate) fn map_genre(value: &Value) -> Option<Genre> {
    match value.get("type").and_then(Value::as_str) {
        Some("genres") | None => {}
        Some(_) => return None,
    }
    let id = map::json_str(value.get("id")?)?;
    let name = map::json_str(&value["attributes"]["name"])?;
    Some(Genre {
        id,
        name,
        parent_id: map::json_str(&value["attributes"]["parentId"]),
        parent_name: map::json_str(&value["attributes"]["parentName"]),
    })
}

pub(crate) fn map_search_suggestions(value: &Value) -> SearchSuggestions {
    let Some(items) = value
        .pointer("/results/suggestions")
        .or_else(|| value.get("suggestions"))
        .and_then(Value::as_array)
    else {
        return SearchSuggestions::default();
    };
    let mut terms = Vec::new();
    let mut top = Vec::new();
    for item in items {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        let content = item.get("content");
        if kind == "topResults" || (kind.is_empty() && content.is_some()) {
            if let Some(content) = content {
                for hit in suggestion_content(content) {
                    if !top.iter().any(|have| same_hit(have, &hit)) {
                        top.push(hit);
                    }
                }
            }
            continue;
        }
        if (kind == "terms" || kind.is_empty())
            && let Some(term) = suggestion_term(item)
            && !terms.iter().any(|have| have == &term)
        {
            terms.push(term);
        }
    }
    SearchSuggestions { terms, top }
}

fn suggestion_term(item: &Value) -> Option<String> {
    map::json_str(&item["searchTerm"])
        .or_else(|| map::json_str(&item["displayTerm"]))
        .or_else(|| map::json_str(&item["term"]))
        .or_else(|| map::json_str(item))
}

fn suggestion_content(content: &Value) -> Vec<Item> {
    if let Some(data) = content.get("data") {
        return map::map_item_list(data);
    }
    if let Some(items) = content.as_array() {
        return items.iter().filter_map(map::map_item).collect();
    }
    map::map_item(content).into_iter().collect()
}

fn same_hit(left: &Item, right: &Item) -> bool {
    left.id() == right.id() && std::mem::discriminant(left) == std::mem::discriminant(right)
}

fn catalog_id(id: &str) -> lyra_core::Result<&str> {
    if id.is_empty()
        || id.len() > 64
        || id.contains("..")
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Err(lyra_core::Error::NotFound)
    } else {
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::Item;

    fn load(name: &str) -> Value {
        serde_json::from_str(&crate::fixture(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    }

    #[test]
    fn genres_fixture_keeps_music_children_only() {
        let genres = top_level_genres(genres_from_page(&load("genres.json")));
        let names: Vec<&str> = genres.iter().map(|genre| genre.name.as_str()).collect();
        assert_eq!(names, ["Pop", "Hip-Hop/Rap", "Rock"]);
        assert!(
            genres
                .iter()
                .all(|genre| genre.parent_id.as_deref() == Some("34"))
        );
        assert!(catalog_id("../us").is_err());
        assert_eq!(catalog_id("14").unwrap(), "14");
    }

    #[test]
    fn genre_fixture_reads_the_genre_resource() {
        let genre = load("genre.json")
            .get("data")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(map_genre)
            .expect("genre");
        assert_eq!(genre.id, "14");
        assert_eq!(genre.name, "Pop");
        assert_eq!(genre.parent_name.as_deref(), Some("Music"));
    }

    #[test]
    fn genre_charts_fixture_builds_song_album_and_playlist_shelves() {
        let shelves = map::map_charts(&load("charts_genre.json"));
        let songs = shelves
            .iter()
            .find(|shelf| shelf.title == "Top Songs")
            .unwrap();
        let albums = shelves
            .iter()
            .find(|shelf| shelf.title == "Top Albums")
            .unwrap();
        let playlists = shelves
            .iter()
            .find(|shelf| shelf.title == "Top Playlists")
            .unwrap();
        assert!(matches!(&songs.items[0], Item::Track(track) if track.title == "Blinding Lights"));
        assert!(matches!(&songs.items[0], Item::Track(track) if track.playable()));
        assert!(matches!(&albums.items[0], Item::Album(album) if album.title == "After Hours"));
        assert!(
            matches!(&playlists.items[0], Item::Playlist(playlist) if playlist.curator == "Apple Music")
        );
        assert_eq!(CHART_TYPES, "songs,albums,playlists");
    }

    #[test]
    fn suggestions_fixture_keeps_terms_and_top_results() {
        let parsed = map_search_suggestions(&load("suggestions.json"));
        assert_eq!(parsed.terms, ["daft punk", "daft punk alive"]);
        assert_eq!(parsed.top.len(), 2);
        match &parsed.top[0] {
            Item::Artist(artist) => {
                assert_eq!(artist.name, "Daft Punk");
                assert_eq!(
                    artist.artwork.as_ref().map(|art| art.url_template.as_str()),
                    Some("https://example.test/art/{w}x{h}bb.jpg")
                );
            }
            other => panic!("expected artist, got {other:?}"),
        }
        match &parsed.top[1] {
            Item::Album(album) => {
                assert_eq!(album.title, "Discovery");
                assert_eq!(album.artist, "Daft Punk");
            }
            other => panic!("expected album, got {other:?}"),
        }
        assert_eq!(SUGGESTION_KINDS, "terms,topResults");
        let terms_only = map_search_suggestions(&serde_json::json!({
            "results": { "suggestions": [{ "searchTerm": "weeknd" }] }
        }));
        assert_eq!(terms_only.terms, ["weeknd"]);
        assert!(terms_only.top.is_empty());
    }

    #[test]
    fn genres_without_parents_stay_a_category_list() {
        let genres = top_level_genres(vec![
            Genre {
                id: "34".into(),
                name: "Music".into(),
                parent_id: None,
                parent_name: None,
            },
            Genre {
                id: "14".into(),
                name: "Pop".into(),
                parent_id: None,
                parent_name: None,
            },
        ]);
        assert_eq!(genres.len(), 1);
        assert_eq!(genres[0].name, "Pop");
    }
}
