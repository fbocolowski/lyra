//! Library artists and the Made for You shelf.
//!
//! Artists: `GET /v1/me/library/artists` (paginated via `next`), with `include=catalog`
//! so a library artist that has no artwork still gets the catalog artist's image.
//! <https://developer.apple.com/documentation/applemusicapi/get-all-library-artists>
//!
//! An artist's albums: `GET /v1/me/library/artists/{id}/albums`.
//! <https://developer.apple.com/documentation/applemusicapi/get-a-library-artist-s-relationship-directly-by-name>
//! Album `tracks` is a documented library-album relationship
//! (<https://developer.apple.com/documentation/applemusicapi/get-a-library-album>).
//!
//! Made for You is the personal-recommendation group whose title is "Made for You"
//! (`attributes.title.stringForDisplay`), plus the personal mixes and Replay playlists.
//! Replay is a library playlist (name `Replay` / `Replay 2025`); Apple documents no
//! separate Replay endpoint.
//! <https://developer.apple.com/documentation/applemusicapi/get-a-recommendation>
//! <https://developer.apple.com/documentation/applemusicapi/get-all-library-playlists>

use std::collections::HashSet;

use lyra_core::{Artist, Playlist};
use serde_json::Value;

use crate::map;

pub(crate) fn map_artists(items: &[Value]) -> Vec<Artist> {
    items.iter().filter_map(map_artist).collect()
}

/// Library id stays the library id (so `/v1/me/library/artists/{id}/albums` still works).
/// Artwork falls back to the `catalog` relationship when the library artist has none.
pub(crate) fn map_artist(value: &Value) -> Option<Artist> {
    let mut artist = map::map_artist_resource(value)?;
    if artist.artwork.is_none()
        && let Some(catalog) = value.pointer("/relationships/catalog/data/0")
        && let Some(artwork) = catalog
            .pointer("/attributes/artwork")
            .and_then(map::map_artwork)
    {
        artist.artwork = Some(artwork);
    }
    if artist.name.is_empty() {
        return None;
    }
    Some(artist)
}

pub(crate) fn made_for_you_playlists(
    recommendations: &[Value],
    library: &[Playlist],
) -> Vec<Playlist> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_titles = HashSet::new();
    for rec in recommendations {
        walk(rec, false, &mut out, &mut seen_ids, &mut seen_titles, 0);
    }
    for playlist in library {
        if is_personal_playlist(&playlist.title) {
            push(playlist.clone(), &mut out, &mut seen_ids, &mut seen_titles);
        }
    }
    out
}

fn walk(
    rec: &Value,
    in_made: bool,
    out: &mut Vec<Playlist>,
    seen_ids: &mut HashSet<String>,
    seen_titles: &mut HashSet<String>,
    depth: u8,
) {
    if depth > 4 {
        return;
    }
    let made = in_made || is_made_for_you_title(&group_title(rec));
    if let Some(items) = rec
        .pointer("/relationships/contents/data")
        .and_then(Value::as_array)
    {
        for item in items {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "personal-recommendation" {
                walk(item, made, out, seen_ids, seen_titles, depth + 1);
                continue;
            }
            if !matches!(kind, "playlists" | "library-playlists") {
                continue;
            }
            let Some(playlist) = map::map_playlist_resource(item, Vec::new()) else {
                continue;
            };
            if playlist.title.is_empty() {
                continue;
            }
            let is_personal_mix = item["attributes"]["playlistType"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case("personal-mix"));
            if made || is_personal_mix || is_personal_playlist(&playlist.title) {
                push(playlist, out, seen_ids, seen_titles);
            }
        }
    }
    if let Some(nested) = rec
        .pointer("/relationships/recommendations/data")
        .and_then(Value::as_array)
    {
        for child in nested {
            walk(child, made, out, seen_ids, seen_titles, depth + 1);
        }
    }
}

fn push(
    playlist: Playlist,
    out: &mut Vec<Playlist>,
    seen_ids: &mut HashSet<String>,
    seen_titles: &mut HashSet<String>,
) {
    if playlist.id.is_empty() || seen_ids.contains(&playlist.id) {
        return;
    }
    let title_key = playlist.title.to_lowercase();
    if is_personal_playlist(&playlist.title) && seen_titles.contains(&title_key) {
        return;
    }
    seen_ids.insert(playlist.id.clone());
    if is_personal_playlist(&playlist.title) {
        seen_titles.insert(title_key);
    }
    out.push(playlist);
}

fn group_title(rec: &Value) -> String {
    map::json_str(&rec["attributes"]["title"]["stringForDisplay"])
        .or_else(|| map::json_str(&rec["attributes"]["title"]))
        .unwrap_or_default()
}

fn is_made_for_you_title(title: &str) -> bool {
    let title = title.trim();
    title.eq_ignore_ascii_case("made for you")
        || title.eq_ignore_ascii_case("playlists made for you")
}

fn is_personal_playlist(name: &str) -> bool {
    const MIXES: &[&str] = &[
        "favourites mix",
        "favorites mix",
        "heavy rotation mix",
        "new music mix",
        "chill mix",
        "get up! mix",
        "get up mix",
        "friends mix",
    ];
    let name = name.trim();
    MIXES.iter().any(|mix| name.eq_ignore_ascii_case(mix)) || is_replay(name)
}

fn is_replay(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name == "replay" || name.starts_with("replay ") || name.starts_with("replay'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Catalog, Credentials};
    use serde_json::json;

    #[test]
    fn library_artists_parse_catalog_art_and_follow_next() {
        let page1: Value =
            serde_json::from_str(&crate::fixture("library_artists.json")).expect("fixture");
        let page2 = json!({
            "data": [{
                "id": "r.bjork",
                "type": "library-artists",
                "attributes": {
                    "name": "Björk",
                    "artwork": {
                        "url": "https://example.test/bjork/{w}x{h}bb.jpg",
                        "width": 600,
                        "height": 600
                    }
                },
                "relationships": {
                    "catalog": {
                        "data": [{
                            "id": "999",
                            "type": "artists",
                            "attributes": {
                                "name": "Björk",
                                "artwork": {
                                    "url": "https://example.test/catalog-should-not-win/{w}x{h}bb.jpg",
                                    "width": 100,
                                    "height": 100
                                }
                            }
                        }]
                    }
                }
            }]
        });
        let pages = crate::paginate("/v1/me/library/artists?limit=100", |url| {
            if url.contains("offset=100") {
                Ok(page2.clone())
            } else {
                Ok(page1.clone())
            }
        })
        .unwrap();
        let artists = map_artists(&pages);
        assert_eq!(artists.len(), 2);
        assert_eq!(artists[0].id, "r.noart");
        assert_eq!(artists[0].name, "The Beatles");
        let art = artists[0].artwork.as_ref().expect("catalog artwork");
        assert!(art.url_template.contains("beatles"));
        assert_ne!(artists[0].id, "136975");
        assert_eq!(artists[1].id, "r.bjork");
        let own = artists[1].artwork.as_ref().expect("library artwork");
        assert!(own.url_template.contains("bjork"));
        assert!(!own.url_template.contains("should-not-win"));
    }

    #[test]
    fn library_album_keeps_date_added_and_tracks_beside_catalog() {
        let album = map::map_album_resource(&json!({
            "id": "l.1",
            "type": "library-albums",
            "attributes": {
                "name": "Library Name",
                "artistName": "Daft Punk",
                "dateAdded": "2024-01-02T00:00:00Z"
            },
            "relationships": {
                "catalog": {
                    "data": [{
                        "id": "99",
                        "type": "albums",
                        "attributes": {
                            "name": "Homework",
                            "artistName": "Daft Punk",
                            "releaseDate": "1997-01-20"
                        }
                    }]
                },
                "tracks": {
                    "data": [{
                        "id": "i.t",
                        "type": "library-songs",
                        "attributes": {
                            "name": "Da Funk",
                            "artistName": "Daft Punk",
                            "albumName": "Homework",
                            "durationInMillis": 329000,
                            "dateAdded": "2024-01-02T00:00:00Z",
                            "playParams": { "catalogId": "55" }
                        }
                    }]
                }
            }
        }))
        .unwrap();
        assert_eq!(album.id, "99");
        assert_eq!(album.title, "Homework");
        assert_eq!(album.release_date.as_deref(), Some("1997-01-20"));
        assert_eq!(album.date_added.as_deref(), Some("2024-01-02T00:00:00Z"));
        assert_eq!(album.tracks.len(), 1);
        assert_eq!(album.tracks[0].id, "55");
        assert_eq!(album.tracks[0].title, "Da Funk");
        assert_eq!(
            album.tracks[0].date_added.as_deref(),
            Some("2024-01-02T00:00:00Z")
        );
    }

    #[test]
    fn made_for_you_keeps_the_group_personal_mixes_and_replay() {
        let value: Value =
            serde_json::from_str(&crate::fixture("recommendations_made_for_you.json"))
                .expect("fixture");
        let recs = value["data"].as_array().unwrap();
        let library = vec![
            Playlist {
                id: "p.replay".into(),
                title: "Replay 2025".into(),
                is_library: true,
                ..Playlist::default()
            },
            Playlist {
                id: "p.chill-dup".into(),
                title: "Chill Mix".into(),
                is_library: true,
                ..Playlist::default()
            },
            Playlist {
                id: "p.mine".into(),
                title: "Road Trip".into(),
                is_library: true,
                ..Playlist::default()
            },
        ];
        let mixes = made_for_you_playlists(recs, &library);
        let titles: Vec<_> = mixes.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Favourites Mix",
                "My Mix",
                "Get Up! Mix",
                "Chill Mix",
                "Replay 2025",
            ]
        );
        assert!(mixes.iter().all(|p| p.title != "Heavy Rotation Weekly"));
        assert!(mixes.iter().all(|p| p.id != "p.mine"));
        assert_eq!(mixes.iter().filter(|p| p.title == "Chill Mix").count(), 1);
    }

    #[test]
    fn library_artists_and_made_for_you_need_a_user() {
        let client = crate::AppleMusic::new(Credentials::default());
        assert!(matches!(
            Catalog::library_artists(&client).unwrap_err(),
            lyra_core::Error::Unauthorized
        ));
        assert!(matches!(
            Catalog::library_artist(&client, "r.1").unwrap_err(),
            lyra_core::Error::Unauthorized
        ));
        assert!(matches!(
            Catalog::made_for_you(&client).unwrap_err(),
            lyra_core::Error::Unauthorized
        ));
    }

    #[test]
    fn made_for_you_skips_non_playlists_and_keeps_personal_mix_types() {
        let recs = vec![
            json!({
                "id": "rec-mfy",
                "type": "personal-recommendation",
                "attributes": { "title": { "stringForDisplay": "Made for You" } },
                "relationships": {
                    "contents": {
                        "data": [
                            {
                                "id": "ra.u-personal",
                                "type": "stations",
                                "attributes": { "name": "My Station" }
                            },
                            {
                                "id": "alb.1",
                                "type": "albums",
                                "attributes": { "name": "Homework" }
                            },
                            {
                                "id": "pl.heavy",
                                "type": "playlists",
                                "attributes": { "name": "Heavy Rotation Mix" }
                            }
                        ]
                    }
                }
            }),
            json!({
                "id": "rec-localized",
                "type": "personal-recommendation",
                "attributes": { "title": { "stringForDisplay": "Für dich" } },
                "relationships": {
                    "contents": {
                        "data": [{
                            "id": "pl.pm-de",
                            "type": "playlists",
                            "attributes": {
                                "name": "Favoriten-Mix",
                                "playlistType": "personal-mix"
                            }
                        }]
                    }
                }
            }),
            json!({
                "id": "rec-playlists-mfy",
                "type": "personal-recommendation",
                "attributes": { "title": { "stringForDisplay": "Playlists Made for You" } },
                "relationships": {
                    "contents": {
                        "data": [{
                            "id": "pl.essentials",
                            "type": "playlists",
                            "attributes": { "name": "Your Essentials" }
                        }]
                    }
                }
            }),
        ];
        let mixes = made_for_you_playlists(&recs, &[]);
        let ids: Vec<_> = mixes.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["pl.heavy", "pl.pm-de", "pl.essentials"]);
    }

    #[test]
    fn made_for_you_walks_nested_recommendations_inside_contents() {
        let recs = vec![json!({
            "id": "rec-mfy-group",
            "type": "personal-recommendation",
            "attributes": {
                "title": { "stringForDisplay": "Made for You" },
                "isGroupRecommendation": true
            },
            "relationships": {
                "contents": {
                    "data": [{
                        "id": "rec-mfy-child",
                        "type": "personal-recommendation",
                        "relationships": {
                            "contents": {
                                "data": [{
                                    "id": "pl.chill",
                                    "type": "playlists",
                                    "attributes": { "name": "Chill Mix" }
                                }]
                            }
                        }
                    }]
                }
            }
        })];
        let mixes = made_for_you_playlists(&recs, &[]);
        assert_eq!(mixes.len(), 1);
        assert_eq!(mixes[0].id, "pl.chill");
    }
}
