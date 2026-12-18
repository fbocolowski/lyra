//! Catalog artist views and the About fields around them.
//!
//! View names are the `views` parameter on
//! [Get a Catalog Artist](https://developer.apple.com/documentation/applemusicapi/get-a-catalog-artist)
//! and [Artists.Views](https://developer.apple.com/documentation/applemusicapi/artists/views-data.dictionary):
//! `appears-on-albums`, `compilation-albums`, `featured-albums`, `featured-music-videos`,
//! `featured-playlists`, `full-albums`, `latest-release`, `live-albums`, `similar-artists`,
//! `singles`, `top-music-videos`, `top-songs`.
//!
//! The public [artist attributes](https://developer.apple.com/documentation/applemusicapi/artists/attributes-data.dictionary)
//! object lists `editorialNotes`, `genreNames`, `name`, `artwork`, and `url`.
//! `artistBio`, `origin`, `bornOrFormed`, and `isGroup` are requested with `extend`
//! and shown only when the response actually carries them.

use lyra_core::{Artist, Track};
use serde_json::Value;

use crate::album_views;
use crate::map;
use crate::text::normalize_display;

/// `views` query for the artist page. `featured-music-videos` backs up
/// `top-music-videos` when that list is empty.
pub(crate) const VIEWS: &str = "latest-release,top-songs,full-albums,singles,compilation-albums,appears-on-albums,featured-playlists,similar-artists,top-music-videos,featured-music-videos";

/// Attribute extensions. `editorialNotes` and `genreNames` are ordinary attributes;
/// the rest are extensions the catalog fills in when it has them.
pub(crate) const EXTEND: &str =
    "artistBio,editorialArtwork,editorialNotes,origin,bornOrFormed,isGroup,plainEditorialNotes";

pub(crate) fn apply(artist: &mut Artist, value: &Value) {
    let attrs = &value["attributes"];
    artist.genres = genre_names(attrs);
    artist.origin = text_attr(attrs, "origin");
    artist.born_or_formed = text_attr(attrs, "bornOrFormed");
    artist.is_group = attrs
        .get("isGroup")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    artist.banner = map::banner_artwork(attrs);
    artist.latest_release = album_views::albums_from_view(value, "latest-release", "")
        .into_iter()
        .next()
        .map(Box::new);
    artist.singles = album_views::albums_from_view(value, "singles", "");
    artist.compilations = album_views::albums_from_view(value, "compilation-albums", "");
    artist.appears_on = album_views::albums_from_view(value, "appears-on-albums", "");
    artist.playlists = playlists_from_view(value, "featured-playlists");
    artist.similar_artists = similar_from_view(value, &artist.id);
    artist.music_videos = videos_from_view(value, "top-music-videos");
    if artist.music_videos.is_empty() {
        artist.music_videos = videos_from_view(value, "featured-music-videos");
    }

    let shelf_ids: std::collections::HashSet<&str> = artist
        .singles
        .iter()
        .chain(&artist.compilations)
        .map(|album| album.id.as_str())
        .collect();
    if !shelf_ids.is_empty() {
        artist
            .albums
            .retain(|album| !shelf_ids.contains(album.id.as_str()));
    }
    let own: std::collections::HashSet<&str> = artist
        .albums
        .iter()
        .chain(&artist.singles)
        .chain(&artist.compilations)
        .map(|album| album.id.as_str())
        .collect();
    artist
        .appears_on
        .retain(|album| !own.contains(album.id.as_str()));
}

fn genre_names(attrs: &Value) -> Vec<String> {
    attrs
        .get("genreNames")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(map::json_str)
                .map(|name| normalize_display(&name))
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn text_attr(attrs: &Value, key: &str) -> Option<String> {
    attrs
        .get(key)
        .and_then(map::json_str)
        .map(|text| normalize_display(&text))
        .filter(|text| !text.is_empty())
}

fn playlists_from_view(root: &Value, view: &str) -> Vec<lyra_core::Playlist> {
    let Some(items) = album_views::pointer_data(root, view).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(mut playlist) = map::map_playlist_resource(item, Vec::new()) else {
            continue;
        };
        if playlist.id.is_empty() || playlist.title.is_empty() {
            continue;
        }
        if out
            .iter()
            .any(|have: &lyra_core::Playlist| have.id == playlist.id)
        {
            continue;
        }
        playlist.tracks.clear();
        out.push(playlist);
    }
    out
}

fn videos_from_view(root: &Value, view: &str) -> Vec<Track> {
    let Some(items) = album_views::pointer_data(root, view).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(mut track) = map::map_track(item) else {
            continue;
        };
        if track.id.is_empty() || track.title.is_empty() {
            continue;
        }
        if out.iter().any(|have: &Track| have.id == track.id) {
            continue;
        }
        track.is_music_video = true;
        out.push(track);
    }
    out
}

/// A shelf summary. Does not call [`map::map_artist_resource`], which would
/// walk this artist's views again.
fn similar_from_view(root: &Value, self_id: &str) -> Vec<Artist> {
    let Some(items) = album_views::pointer_data(root, "similar-artists").and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(artist) = artist_summary(item) else {
            continue;
        };
        if artist.id.is_empty() || artist.id == self_id || artist.name.is_empty() {
            continue;
        }
        if out.iter().any(|have: &Artist| have.id == artist.id) {
            continue;
        }
        out.push(artist);
    }
    out
}

fn artist_summary(value: &Value) -> Option<Artist> {
    let id = map::json_str(value.get("id")?)?;
    let attrs = &value["attributes"];
    let name = map::json_str(&attrs["name"])
        .map(|text| normalize_display(&text))
        .filter(|text| !text.is_empty())?;
    let genres = genre_names(attrs);
    let genre = genres
        .iter()
        .find(|name| name.as_str() != "Music")
        .cloned()
        .or_else(|| genres.first().cloned());
    Some(Artist {
        id,
        name,
        genre,
        artwork: attrs.get("artwork").and_then(map::map_artwork),
        ..Artist::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(name: &str) -> Value {
        let value: Value = serde_json::from_str(&crate::fixture(name)).unwrap();
        value.pointer("/data/0").cloned().unwrap_or(value)
    }

    #[test]
    fn artist_views_fill_every_shelf_and_the_about_fields() {
        let artist = map::map_artist_resource(&resource("artist_views.json")).unwrap();
        assert_eq!(artist.name, "Daft Punk");
        assert_eq!(artist.genre.as_deref(), Some("Dance"));
        assert_eq!(
            artist.genres,
            vec!["Dance".to_string(), "Music".to_string()]
        );
        assert_eq!(artist.origin.as_deref(), Some("Paris, France"));
        assert_eq!(artist.born_or_formed.as_deref(), Some("1993"));
        assert!(artist.is_group);
        assert_eq!(
            artist.bio.as_deref(),
            Some("French duo of Thomas Bangalter and Guy-Manuel de Homem-Christo.")
        );
        let banner = artist.banner.expect("banner");
        assert_eq!(banner.width, 4320);
        assert_eq!(banner.height, 1080);
        assert!(banner.width > artist.artwork.as_ref().unwrap().width);
        assert_eq!(artist.top_songs.len(), 2);
        assert!(artist.top_songs.iter().all(|track| track.playable()));
        assert_eq!(artist.top_songs[0].title, "One More Time");
        assert_eq!(
            artist
                .albums
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["697194953"]
        );
        let latest = artist.latest_release.expect("latest");
        assert_eq!(latest.id, "1708115055");
        assert_eq!(
            artist
                .singles
                .iter()
                .map(|a| a.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Robot Rock - Single"]
        );
        assert_eq!(artist.compilations.len(), 1);
        assert_eq!(artist.compilations[0].title, "Musique Vol. 1");
        assert_eq!(artist.appears_on.len(), 1);
        assert_eq!(artist.appears_on[0].artist, "The Weeknd");
        assert_eq!(artist.playlists.len(), 1);
        assert_eq!(artist.playlists[0].title, "Daft Punk Essentials");
        assert_eq!(artist.music_videos.len(), 1);
        assert!(artist.music_videos[0].is_music_video);
        assert_eq!(artist.music_videos[0].title, "One More Time");
        assert_eq!(artist.similar_artists.len(), 1);
        assert_eq!(artist.similar_artists[0].name, "Justice");
        assert!(artist.similar_artists[0].albums.is_empty());
        assert!(artist.similar_artists[0].similar_artists.is_empty());
    }

    #[test]
    fn older_artist_json_omits_the_new_fields() {
        let artist: Artist = serde_json::from_str(
            r#"{"id":"1","name":"A","genre":null,"bio":null,"artwork":null,"top_songs":[],"albums":[]}"#,
        )
        .unwrap();
        assert!(artist.singles.is_empty());
        assert!(artist.latest_release.is_none());
        assert!(artist.music_videos.is_empty());
        assert!(artist.similar_artists.is_empty());
        assert!(!artist.is_group);

        let album: lyra_core::Album = serde_json::from_str(
            r#"{"id":"1","title":"T","artist":"A","artist_id":null,"release_year":null,"genre":null,"editorial_notes":null,"copyright":null,"artwork":null,"traits":{"lossless":false,"hi_res_lossless":false,"atmos":false},"tracks":[]}"#,
        )
        .unwrap();
        assert!(album.related.is_empty());
        assert!(album.other_versions.is_empty());
        assert!(album.more_by.is_empty());

        let track: lyra_core::Track = serde_json::from_str(
            r#"{"id":"1","title":"T","artist":"A","album":"L","album_id":null,"artist_id":null,"duration_ms":1,"track_number":null,"disc_number":null,"explicit":false,"artwork":null,"traits":{"lossless":false,"hi_res_lossless":false,"atmos":false},"is_music_video":false}"#,
        )
        .unwrap();
        assert!(track.composer.is_none());
    }

    #[test]
    fn missing_views_leave_the_shelves_empty() {
        let artist = map::map_artist_resource(&resource("artist_sparse.json")).unwrap();
        assert_eq!(artist.name, "Sparse");
        assert_eq!(artist.genre.as_deref(), Some("Jazz"));
        assert!(artist.top_songs.is_empty());
        assert!(artist.albums.is_empty());
        assert!(artist.latest_release.is_none());
        assert!(artist.singles.is_empty());
        assert!(artist.compilations.is_empty());
        assert!(artist.appears_on.is_empty());
        assert!(artist.playlists.is_empty());
        assert!(artist.music_videos.is_empty());
        assert!(artist.similar_artists.is_empty());
        assert!(artist.banner.is_none());
        assert!(artist.origin.is_none());
        assert!(artist.born_or_formed.is_none());
        assert!(artist.bio.is_none());
    }

    #[test]
    fn empty_view_arrays_and_a_missing_views_object_do_not_panic() {
        let bare = serde_json::json!({
            "id": "9",
            "type": "artists",
            "attributes": { "name": "No Views" }
        });
        let artist = map::map_artist_resource(&bare).unwrap();
        assert!(artist.singles.is_empty());
        assert!(artist.latest_release.is_none());

        let empty = serde_json::json!({
            "id": "9",
            "type": "artists",
            "attributes": { "name": "Empty Views", "origin": "   " },
            "views": {
                "singles": { "data": [] },
                "top-songs": {},
                "latest-release": { "data": [] },
                "featured-music-videos": { "data": [
                    { "id": "mv", "type": "music-videos", "attributes": { "name": "Clip", "artistName": "Empty Views" } }
                ]}
            }
        });
        let artist = map::map_artist_resource(&empty).unwrap();
        assert!(artist.singles.is_empty());
        assert!(artist.top_songs.is_empty());
        assert!(artist.latest_release.is_none());
        assert!(artist.origin.is_none());
        assert_eq!(artist.music_videos.len(), 1);
        assert!(artist.music_videos[0].is_music_video);
    }
}
