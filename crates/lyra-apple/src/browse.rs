//! Catalog genres, genre charts, the New page, and search suggestions.

use lyra_core::{BrowseHome, Genre, GenreDetail, Item, SearchSuggestions};

use crate::wire::{ApiPage, RawChartsEnvelope, RawResource, RawSuggestionsEnvelope};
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
    let page: ApiPage<RawResource> =
        client.get_catalog_typed(&format!("/v1/catalog/{storefront}/genres"), &[])?;
    let list = top_level_genres(page.data.into_iter().filter_map(into_genre).collect());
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
    if let Some(cached_genre) = client.cached_genre(&storefront, &tag, id) {
        let charts: RawChartsEnvelope = client.get_catalog_typed(&charts_path, &charts_query)?;
        return Ok(GenreDetail {
            genre: cached_genre,
            shelves: map::into_charts(charts),
        });
    }
    // Cold path: fetch genre metadata and genre charts in parallel (1 RTT instead of 2).
    let (genre_res, charts_res) = std::thread::scope(|s| {
        let genre_path = format!("/v1/catalog/{storefront}/genres/{id}");
        let genre_h = spawn_inheriting(s, move || {
            client.get_catalog_typed::<ApiPage<RawResource>>(&genre_path, &[])
        });
        let charts_res = client.get_catalog_typed::<RawChartsEnvelope>(&charts_path, &charts_query);
        let genre_res = genre_h
            .join()
            .unwrap_or_else(|_| Err(lyra_core::Error::Other("genre worker panicked".into())));
        (genre_res, charts_res)
    });
    let genre = genre_res?
        .data
        .into_iter()
        .next()
        .and_then(into_genre)
        .ok_or(lyra_core::Error::NotFound)?;
    Ok(GenreDetail {
        genre,
        shelves: map::into_charts(charts_res?),
    })
}

pub(crate) fn browse_home(client: &AppleMusic) -> lyra_core::Result<BrowseHome> {
    let storefront = client.storefront()?;
    let _ = client.locale_tag()?;
    let (charts, genres) = std::thread::scope(|s| {
        let genres_h = spawn_inheriting(s, || genres(client));
        let charts = client.get_catalog_typed::<RawChartsEnvelope>(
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
        (charts, genres) => Ok(BrowseHome {
            charts: match charts {
                Ok(env) => map::into_charts(env),
                Err(err) => {
                    log::warn!("browse charts unavailable: {err}");
                    Vec::new()
                }
            },
            genres: match genres {
                Ok(list) => list,
                Err(err) => {
                    log::warn!("browse genres unavailable: {err}");
                    Vec::new()
                }
            },
        }),
    }
}

pub(crate) fn search_suggestions(
    client: &AppleMusic,
    query: &str,
) -> lyra_core::Result<SearchSuggestions> {
    let storefront = client.storefront()?;
    let env: RawSuggestionsEnvelope = client.get_catalog_typed(
        &format!("/v1/catalog/{storefront}/search/suggestions"),
        &[
            ("term", query),
            ("kinds", SUGGESTION_KINDS),
            ("types", "songs,albums,artists,playlists,stations"),
            ("limit", "10"),
            ("platform", "web"),
            ("include[songs]", "albums,artists,library"),
            ("include[albums]", "library"),
            ("include[playlists]", "library"),
        ],
    )?;
    Ok(into_search_suggestions(env))
}

pub(crate) fn top_level_genres(genres: Vec<Genre>) -> Vec<Genre> {
    if genres
        .iter()
        .any(|g| is_music_child(g) && !g.name.is_empty())
    {
        return genres
            .into_iter()
            .filter(|g| is_music_child(g) && !g.name.is_empty())
            .collect();
    }
    genres
        .into_iter()
        .filter(|g| g.parent_id.is_none() && g.id != MUSIC_GENRE_ID && !g.name.is_empty())
        .collect()
}

fn is_music_child(genre: &Genre) -> bool {
    genre.parent_id.as_deref() == Some(MUSIC_GENRE_ID)
        || genre
            .parent_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("Music"))
}

pub(crate) fn into_genre(res: RawResource) -> Option<Genre> {
    if !res.kind.is_empty() && res.kind != "genres" {
        return None;
    }
    let id = res.id?;
    let attrs = res.attributes?;
    Some(Genre {
        id,
        name: attrs.name?,
        parent_id: attrs.parent_id,
        parent_name: attrs.parent_name,
    })
}

pub(crate) fn into_search_suggestions(env: RawSuggestionsEnvelope) -> SearchSuggestions {
    let items = env.results.map_or(env.suggestions, |r| r.suggestions);
    let mut terms = Vec::new();
    let mut top = Vec::new();
    for item in items {
        if item.kind == "topResults" || (item.kind.is_empty() && item.content.is_some()) {
            if let Some(content) = item.content {
                for hit in content.items.into_iter().filter_map(map::into_item) {
                    if !top.iter().any(|have| same_hit(have, &hit)) {
                        top.push(hit);
                    }
                }
            }
            continue;
        }
        if (item.kind == "terms" || item.kind.is_empty())
            && let Some(term) = item.term
            && !terms.iter().any(|have| have == &term)
        {
            terms.push(term);
        }
    }
    SearchSuggestions { terms, top }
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

    fn load<T: serde::de::DeserializeOwned>(name: &str) -> T {
        serde_json::from_str(&crate::fixture(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    }

    #[test]
    fn genres_fixture_keeps_music_children_only() {
        let page: ApiPage<RawResource> = load("genres.json");
        let genres = top_level_genres(page.data.into_iter().filter_map(into_genre).collect());
        let names: Vec<&str> = genres.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Pop", "Hip-Hop/Rap", "Rock"]);
        assert!(genres.iter().all(|g| g.parent_id.as_deref() == Some("34")));
        assert!(catalog_id("../us").is_err());
        assert_eq!(catalog_id("14").unwrap(), "14");
    }

    #[test]
    fn genre_fixture_reads_the_genre_resource() {
        let page: ApiPage<RawResource> = load("genre.json");
        let genre = page
            .data
            .into_iter()
            .next()
            .and_then(into_genre)
            .expect("genre");
        assert_eq!(genre.id, "14");
        assert_eq!(genre.name, "Pop");
        assert_eq!(genre.parent_name.as_deref(), Some("Music"));
    }

    #[test]
    fn genre_charts_fixture_builds_song_album_and_playlist_shelves() {
        let shelves = map::into_charts(load("charts_genre.json"));
        let songs = shelves.iter().find(|s| s.title == "Top Songs").unwrap();
        let albums = shelves.iter().find(|s| s.title == "Top Albums").unwrap();
        let playlists = shelves.iter().find(|s| s.title == "Top Playlists").unwrap();
        assert!(
            matches!(&songs.items[0], Item::Track(t) if t.title == "Blinding Lights" && t.playable())
        );
        assert!(matches!(&albums.items[0], Item::Album(a) if a.title == "After Hours"));
        assert!(matches!(&playlists.items[0], Item::Playlist(p) if p.curator == "Apple Music"));
        assert_eq!(CHART_TYPES, "songs,albums,playlists");
    }

    #[test]
    fn suggestions_fixture_keeps_terms_and_top_results() {
        let parsed = into_search_suggestions(load("suggestions.json"));
        assert_eq!(parsed.terms, ["daft punk", "daft punk alive"]);
        assert_eq!(parsed.top.len(), 2);
        assert!(matches!(
            &parsed.top[0],
            Item::Artist(a) if a.name == "Daft Punk"
                && a.artwork.as_ref().map(|art| art.url_template.as_str()) == Some("https://example.test/art/{w}x{h}bb.jpg")
        ));
        assert!(
            matches!(&parsed.top[1], Item::Album(a) if a.title == "Discovery" && a.artist == "Daft Punk")
        );
        assert_eq!(SUGGESTION_KINDS, "terms,topResults");
        let terms_only: RawSuggestionsEnvelope =
            serde_json::from_str(r#"{"results":{"suggestions":[{"searchTerm":"weeknd"}]}}"#)
                .unwrap();
        let parsed = into_search_suggestions(terms_only);
        assert_eq!(parsed.terms, ["weeknd"]);
        assert!(parsed.top.is_empty());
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
