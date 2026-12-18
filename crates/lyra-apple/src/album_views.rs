//! Album relationship views (`related-albums`, `other-versions`).

use std::collections::HashSet;

use lyra_core::Album;

use crate::map;
use crate::wire::{RawResource, RawViews};

/// `views` query for [`crate::AppleMusic`]'s album fetch.
pub(crate) const VIEWS: &str = "related-albums,other-versions";

pub(crate) fn apply(album: &mut Album, views: RawViews) {
    album.related = albums_from_vec(views.related_albums.data, &album.id);
    album.other_versions = albums_from_vec(views.other_versions.data, &album.id);
}

/// Summary-maps albums from one relationship view, skipping `skip_id` and duplicates in O(N).
pub(crate) fn albums_from_vec(items: Vec<RawResource>, skip_id: &str) -> Vec<Album> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !item.kind.is_empty() && item.kind != "albums" && item.kind != "library-albums" {
            continue;
        }
        let Some(album) = map::into_album(item, false) else {
            continue;
        };
        if album.id.is_empty() || album.title.is_empty() || album.id == skip_id {
            continue;
        }
        if seen.insert(album.id.clone()) {
            out.push(album);
        }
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
