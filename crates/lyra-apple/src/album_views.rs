//! Album relationship views.
//!
//! Documented on
//! [Albums.Views](https://developer.apple.com/documentation/applemusicapi/albums/views-data.dictionary):
//! `appears-on`, `other-versions`, `related-albums`, `related-videos`.
//! `related-albums` is the "You Might Also Like" shelf. `other-versions` is deluxe,
//! remaster, and the other editions. "More by {Artist}" is not an album view; the
//! client loads it from the artist's albums relationship.
//!
//! Song credits use `attributes.composerName` (present on
//! [Get a Catalog Song](https://developer.apple.com/documentation/applemusicapi/get-a-catalog-song))
//! and, when that is missing, the names on the `composers` relationship
//! ([Songs.Relationships](https://developer.apple.com/documentation/applemusicapi/songs/relationships-data.dictionary)).
//! Apple documents no credits view and no songwriter attribute.

use lyra_core::Album;
use serde_json::Value;

use crate::map;

/// `views` query for [`crate::AppleMusic`]'s album fetch.
pub(crate) const VIEWS: &str = "related-albums,other-versions";

pub(crate) fn apply(album: &mut Album, value: &Value) {
    album.related = albums_from_view(value, "related-albums", &album.id);
    album.other_versions = albums_from_view(value, "other-versions", &album.id);
}

/// Albums in one relationship view. Uses summary mapping so nested `views` and
/// tracks are skipped directly without cloning JSON trees.
pub(crate) fn albums_from_view(root: &Value, view: &str, skip_id: &str) -> Vec<Album> {
    let Some(items) = pointer_data(root, view).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("albums");
        if kind != "albums" && kind != "library-albums" {
            continue;
        }
        let Some(album) = map::map_album_summary(item) else {
            continue;
        };
        if album.id.is_empty() || album.title.is_empty() || album.id == skip_id {
            continue;
        }
        if out.iter().any(|have: &Album| have.id == album.id) {
            continue;
        }
        out.push(album);
    }
    out
}

pub(crate) fn pointer_data<'a>(root: &'a Value, view: &str) -> Option<&'a Value> {
    root.get("views")?.get(view)?.get("data")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(name: &str) -> Value {
        let value: Value = serde_json::from_str(&crate::fixture(name)).unwrap();
        value.pointer("/data/0").cloned().unwrap_or(value)
    }

    #[test]
    fn album_views_map_related_and_other_versions_and_credits() {
        let album = map::map_album_resource(&resource("album_views.json")).unwrap();
        assert!(album.tracks.iter().all(|track| track.playable()));
        assert_eq!(
            album
                .related
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["1708115055"]
        );
        assert_eq!(album.related[0].title, "Homework");
        assert!(album.related[0].tracks.is_empty());
        assert_eq!(album.other_versions.len(), 1);
        assert_eq!(album.other_versions[0].id, "deluxe");
        assert_eq!(album.other_versions[0].title, "Discovery (Remixes)");
        assert_eq!(
            album.tracks[0].composer.as_deref(),
            Some("Thomas Bangalter, Guy-Manuel de Homem-Christo")
        );
        assert_eq!(
            album.tracks[1].composer.as_deref(),
            Some("Thomas Bangalter, Guy-Manuel de Homem-Christo")
        );
    }

    #[test]
    fn missing_album_views_stay_empty() {
        let album = map::map_album_resource(&resource("album.json")).unwrap();
        assert!(album.tracks.iter().all(|track| track.playable()));
        assert!(album.related.is_empty());
        assert!(album.other_versions.is_empty());
        assert!(album.more_by.is_empty());
        assert!(album.tracks[0].composer.is_none());
    }
}
