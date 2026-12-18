//! Catalog artist views and About fields.

use std::collections::HashSet;

use lyra_core::{Artist, Playlist, Track};

use crate::album_views;
use crate::map;
use crate::text::normalize_display;
use crate::wire::{RawAttrs, RawResource, RawViews};

/// `views` query for the artist page. `featured-music-videos` backs up
/// `top-music-videos` when that list is empty.
pub(crate) const VIEWS: &str = "latest-release,top-songs,full-albums,singles,compilation-albums,appears-on-albums,featured-playlists,similar-artists,top-music-videos,featured-music-videos";

/// Attribute extensions requested on Get a Catalog Artist.
pub(crate) const EXTEND: &str =
    "artistBio,editorialArtwork,editorialNotes,origin,bornOrFormed,isGroup,plainEditorialNotes";

pub(crate) fn apply(artist: &mut Artist, attrs: &mut RawAttrs, views: Option<RawViews>) {
    artist.genres = normalize_genres(std::mem::take(&mut attrs.genre_names));
    artist.origin = attrs.origin.take();
    artist.born_or_formed = attrs.born_or_formed.take();
    artist.is_group = attrs.is_group;
    artist.banner = map::banner_artwork(&attrs.editorial_artwork);

    let Some(views) = views else {
        return;
    };
    artist.latest_release = album_views::albums_from_vec(views.latest_release.data, "")
        .into_iter()
        .next()
        .map(Box::new);
    artist.singles = album_views::albums_from_vec(views.singles.data, "");
    artist.compilations = album_views::albums_from_vec(views.compilation_albums.data, "");
    artist.appears_on = album_views::albums_from_vec(views.appears_on_albums.data, "");
    artist.playlists = playlists_from_vec(views.featured_playlists.data);
    artist.similar_artists = similar_from_vec(views.similar_artists.data, &artist.id);
    artist.music_videos = videos_from_vec(views.top_music_videos.data);
    if artist.music_videos.is_empty() {
        artist.music_videos = videos_from_vec(views.featured_music_videos.data);
    }

    let shelf_ids: HashSet<&str> = artist
        .singles
        .iter()
        .chain(&artist.compilations)
        .map(|a| a.id.as_str())
        .collect();
    if !shelf_ids.is_empty() {
        artist.albums.retain(|a| !shelf_ids.contains(a.id.as_str()));
    }
    let own: HashSet<&str> = artist
        .albums
        .iter()
        .chain(&artist.singles)
        .chain(&artist.compilations)
        .map(|a| a.id.as_str())
        .collect();
    artist.appears_on.retain(|a| !own.contains(a.id.as_str()));
}

fn normalize_genres(raw: Vec<String>) -> Vec<String> {
    raw.into_iter()
        .map(|name| normalize_display(&name))
        .filter(|name| !name.is_empty())
        .collect()
}

fn playlists_from_vec(items: Vec<RawResource>) -> Vec<Playlist> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(mut playlist) = map::into_playlist(item, Vec::new()) else {
            continue;
        };
        if playlist.id.is_empty() || playlist.title.is_empty() {
            continue;
        }
        if seen.insert(playlist.id.clone()) {
            playlist.tracks.clear();
            out.push(playlist);
        }
    }
    out
}

fn videos_from_vec(items: Vec<RawResource>) -> Vec<Track> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(mut track) = map::into_track(item) else {
            continue;
        };
        if track.id.is_empty() || track.title.is_empty() {
            continue;
        }
        if seen.insert(track.id.clone()) {
            track.is_music_video = true;
            out.push(track);
        }
    }
    out
}

/// Summary-only artist mapper so nested shelves stay empty.
fn similar_from_vec(items: Vec<RawResource>, self_id: &str) -> Vec<Artist> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.id else { continue };
        let Some(mut attrs) = item.attributes else {
            continue;
        };
        let Some(name) = attrs.name.take() else {
            continue;
        };
        if id.is_empty() || id == self_id || name.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let genres = normalize_genres(std::mem::take(&mut attrs.genre_names));
        let genre = genres
            .iter()
            .find(|g| g.as_str() != "Music")
            .cloned()
            .or_else(|| genres.into_iter().next());
        out.push(Artist {
            id,
            name,
            genre,
            artwork: attrs.artwork.and_then(map::into_artwork),
            ..Artist::default()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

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
        assert_eq!(artist.latest_release.expect("latest").id, "1708115055");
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
