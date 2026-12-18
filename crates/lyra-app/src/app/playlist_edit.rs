//! Creating a library playlist and appending songs.
//!
//! Apple documents two writes and no others for library playlists: create
//! (`POST /v1/me/library/playlists`) and append
//! (`POST /v1/me/library/playlists/{id}/tracks`, which adds at the end).
//! The Playlists API has no update and no delete, so a playlist is not renamed,
//! its description is not edited after creation, and it is not deleted here.
//! <https://developer.apple.com/documentation/applemusicapi/playlists-api>
//!
//! Local track order (`track_order`) is unchanged: songs appended to a playlist
//! Lyra has reordered stay at the end, which is where `apply_track_order` puts
//! ids it has not seen.

use std::collections::HashSet;

use lyra_core::{Playlist, Track};
use rune::TextEdit;

use super::{Load, Lyra, Page};
use crate::ui::add_playlist::{AddPlaylistMenu, can_add};
use crate::ui::new_playlist::NewPlaylistEditor;

const PENDING_PREFIX: &str = "pending-playlist-";

impl Lyra {
    /// Opens the new-playlist sheet. `tracks` are attached on Create
    /// (one song, or every song of an album).
    pub fn open_new_playlist(&mut self, tracks: Vec<Track>) {
        self.menu = None;
        self.add_playlist = None;
        self.playlist_menu = None;
        self.fullscreen = false;
        self.new_playlist = Some(NewPlaylistEditor {
            name: TextEdit::new(""),
            description: TextEdit::new(""),
            tracks,
        });
    }

    pub fn cancel_new_playlist(&mut self) {
        self.new_playlist = None;
    }

    /// Puts the playlist in the sidebar immediately, opens it, then replaces
    /// the temporary id with the one the catalog returns. A failed call removes
    /// the row and brings the sheet back with the same name.
    pub fn submit_new_playlist(&mut self) {
        let Some(editor) = self.new_playlist.take() else {
            return;
        };
        let name = editor.name.text.trim().to_string();
        if name.is_empty() {
            self.new_playlist = Some(editor);
            return;
        }
        let description = {
            let text = editor.description.text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        };
        let tracks = editor.tracks;
        let pending = format!("{PENDING_PREFIX}{}", self.playlist_seq);
        self.playlist_seq += 1;
        let artwork = tracks.iter().find_map(|track| track.artwork.clone());
        let optimistic = Playlist {
            id: pending.clone(),
            title: name.clone(),
            curator: String::new(),
            description: description.clone(),
            artwork,
            is_library: true,
            in_library: true,
            can_edit: true,
            date_added: None,
            tracks: tracks.clone(),
        };
        self.playlists
            .insert(pending.clone(), Load::Ready(optimistic.clone()));
        if let Load::Ready(list) = &mut self.lib_playlists {
            list.insert(0, optimistic);
        }
        self.reveal_playlist(&pending);
        self.go(Page::Playlist(pending.clone()));
        let desc_for_call = description.clone();
        self.spawn(
            "create playlist",
            move |be| {
                be.catalog
                    .create_library_playlist(&name, desc_for_call.as_deref(), &tracks)
                    .map_err(|err| err.to_string())
            },
            move |s, result| {
                match result {
                    Ok(created) => s.reconcile_created(&pending, created),
                    Err(err) => s.revert_created(&pending, &err),
                }
                true
            },
        );
    }

    pub fn open_add_playlist(&mut self, anchor: String, tracks: Vec<Track>) {
        self.menu = None;
        self.playlist_menu = None;
        self.new_playlist = None;
        self.add_playlist = Some(AddPlaylistMenu { anchor, tracks });
    }

    pub fn close_add_playlist(&mut self) {
        self.add_playlist = None;
    }

    /// Appends `tracks` to library playlist `id` when that playlist can be edited.
    /// The songs show up at the end immediately. A failed call takes them back off.
    pub fn add_tracks_to_playlist(&mut self, id: &str, tracks: Vec<Track>) {
        let id = id.trim();
        if id.is_empty() {
            return;
        }
        let tracks: Vec<Track> = tracks
            .into_iter()
            .filter(|track| !track.id.trim().is_empty())
            .collect();
        if tracks.is_empty() {
            return;
        }
        let allowed = self
            .lib_playlists
            .ready()
            .and_then(|list| list.iter().find(|playlist| playlist.id == id))
            .is_some_and(can_add);
        if !allowed {
            return;
        }
        let before = self.append_tracks(id, &tracks);
        let id = id.to_string();
        let added = tracks;
        self.spawn(
            "add to playlist",
            {
                let id = id.clone();
                let added = added.clone();
                move |be| {
                    be.catalog
                        .add_playlist_tracks(&id, &added)
                        .map_err(|err| err.to_string())
                }
            },
            move |s, result| {
                if let Err(err) = result {
                    log::warn!("could not add to playlist: {err}");
                    s.revert_added(&id, &added, before);
                }
                true
            },
        );
    }

    /// Replaces the library list and keeps playlists this session created that
    /// Apple has not listed yet. Create's response notes that delay.
    pub(crate) fn store_library_playlists(&mut self, result: lyra_core::Result<Vec<Playlist>>) {
        if let Ok(list) = &result {
            for playlist in list.iter().take(24) {
                self.want_art(playlist.artwork.as_ref(), crate::art::SMALL);
            }
        }
        let pending = pending_playlists(self);
        self.lib_playlists = self.catalog_load(result);
        let session = self.session_playlists.clone();
        let Load::Ready(list) = &mut self.lib_playlists else {
            return;
        };
        for playlist in session.into_iter().rev() {
            if !list.iter().any(|have| have.id == playlist.id) {
                list.insert(0, playlist);
            }
        }
        for playlist in pending.into_iter().rev() {
            if !list.iter().any(|have| have.id == playlist.id) {
                list.insert(0, playlist);
            }
        }
    }

    fn reveal_playlist(&mut self, id: &str) {
        if id.is_empty() || self.playlist_order.iter().any(|have| have == id) {
            return;
        }
        let at = self
            .playlist_order
            .iter()
            .position(|have| !self.is_playlist_pinned(have))
            .unwrap_or(self.playlist_order.len());
        self.playlist_order.insert(at, id.to_string());
        self.save_soon();
    }

    fn reconcile_created(&mut self, pending: &str, mut created: Playlist) {
        if created.id.trim().is_empty() {
            self.revert_created(pending, "the new playlist had no id");
            return;
        }
        let optimistic = self.playlists.get(pending).and_then(Load::ready).cloned();
        if let Some(optimistic) = &optimistic {
            if created.tracks.is_empty() {
                created.tracks.clone_from(&optimistic.tracks);
            }
            if created.title.trim().is_empty() {
                created.title.clone_from(&optimistic.title);
            }
            if created.description.is_none() {
                created.description.clone_from(&optimistic.description);
            }
            if created.artwork.is_none() {
                created.artwork.clone_from(&optimistic.artwork);
            }
        }
        created.is_library = true;
        for track in &mut created.tracks {
            track.source = Some(lyra_core::PlaySource::Playlist(created.id.clone()));
        }
        self.want_art(created.artwork.as_ref(), crate::art::LARGE);
        for track in created.tracks.iter().take(20) {
            self.want_art(track.artwork.as_ref(), crate::art::SMALL);
        }
        self.rename_playlist(pending, &created.id);
        if pending != created.id {
            self.playlists.remove(pending);
        }
        self.playlists
            .insert(created.id.clone(), Load::Ready(created.clone()));
        if let Load::Ready(list) = &mut self.lib_playlists {
            list.retain(|playlist| playlist.id != pending || playlist.id == created.id);
            if let Some(slot) = list.iter_mut().find(|playlist| playlist.id == created.id) {
                *slot = created.clone();
            } else {
                list.insert(0, created.clone());
            }
        }
        if let Some(slot) = self
            .session_playlists
            .iter_mut()
            .find(|playlist| playlist.id == created.id)
        {
            *slot = created;
        } else {
            self.session_playlists.insert(0, created);
        }
    }

    fn revert_created(&mut self, pending: &str, err: &str) {
        log::warn!("could not create playlist: {err}");
        let saved = self.playlists.get(pending).and_then(Load::ready).cloned();
        self.forget_playlist(pending);
        if let Some(playlist) = saved {
            self.new_playlist = Some(NewPlaylistEditor {
                name: TextEdit::new(&playlist.title),
                description: TextEdit::new(playlist.description.as_deref().unwrap_or("")),
                tracks: playlist.tracks,
            });
        }
    }

    fn forget_playlist(&mut self, id: &str) {
        self.playlists.remove(id);
        if let Load::Ready(list) = &mut self.lib_playlists {
            list.retain(|playlist| playlist.id != id);
        }
        self.playlist_order.retain(|have| have != id);
        self.pinned_playlists.retain(|have| have != id);
        self.track_order.remove(id);
        self.session_playlists.retain(|playlist| playlist.id != id);
        self.back.retain(|page| !is_playlist_page(page, id));
        self.fwd.retain(|page| !is_playlist_page(page, id));
        if is_playlist_page(&self.page, id) {
            if let Some(prev) = self.back.pop() {
                self.page = prev;
            } else {
                self.page = Page::Home;
            }
            let page = self.page.clone();
            self.ensure_page(&page);
        }
        self.save_soon();
    }

    fn rename_playlist(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        let rewrite = |ids: &mut Vec<String>| {
            for id in ids.iter_mut() {
                if id == from {
                    *id = to.to_string();
                }
            }
            let mut seen = HashSet::new();
            ids.retain(|id| seen.insert(id.clone()));
        };
        rewrite(&mut self.playlist_order);
        rewrite(&mut self.pinned_playlists);
        if let Some(order) = self.track_order.remove(from) {
            self.track_order.entry(to.to_string()).or_insert(order);
        }
        let rewrite_page = |page: &mut Page| {
            if let Page::Playlist(id) = page
                && id == from
            {
                *id = to.to_string();
            }
        };
        rewrite_page(&mut self.page);
        for page in &mut self.back {
            rewrite_page(page);
        }
        for page in &mut self.fwd {
            rewrite_page(page);
        }
    }

    /// Appends to the open playlist and, when Lyra has a custom order, to that
    /// order. Returns how many songs were there before, when the playlist is open.
    fn append_tracks(&mut self, id: &str, tracks: &[Track]) -> Option<usize> {
        let Some(Load::Ready(playlist)) = self.playlists.get_mut(id) else {
            return None;
        };
        let before = playlist.tracks.len();
        playlist
            .tracks
            .extend(tracks.iter().cloned().map(|mut track| {
                track.source = Some(lyra_core::PlaySource::Playlist(id.into()));
                track
            }));
        if let Some(order) = self.track_order.get_mut(id) {
            order.extend(tracks.iter().map(|track| track.id.clone()));
            self.save_soon();
        }
        Some(before)
    }

    fn revert_added(&mut self, id: &str, added: &[Track], before: Option<usize>) {
        let Some(Load::Ready(playlist)) = self.playlists.get_mut(id) else {
            return;
        };
        if let Some(before) = before
            && playlist.tracks.len() >= before + added.len()
            && playlist.tracks[before..before + added.len()]
                .iter()
                .zip(added)
                .all(|(have, want)| have.id == want.id)
        {
            playlist.tracks.truncate(before);
        } else {
            for track in added.iter().rev() {
                if let Some(index) = playlist.tracks.iter().rposition(|row| row.id == track.id) {
                    playlist.tracks.remove(index);
                }
            }
        }
        if let Some(order) = self.track_order.get_mut(id) {
            for track in added.iter().rev() {
                if let Some(index) = order.iter().rposition(|row| row == &track.id) {
                    order.remove(index);
                }
            }
            self.save_soon();
        }
    }
}

fn pending_playlists(s: &Lyra) -> Vec<Playlist> {
    let mut ids: Vec<_> = s
        .playlists
        .keys()
        .filter(|id| id.starts_with(PENDING_PREFIX))
        .cloned()
        .collect();
    ids.sort();
    ids.into_iter()
        .filter_map(|id| s.playlists.get(&id).and_then(Load::ready).cloned())
        .collect()
}

fn is_playlist_page(page: &Page, id: &str) -> bool {
    matches!(page, Page::Playlist(have) if have == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;
    use lyra_core::Track;

    fn song(id: &str) -> Track {
        Track {
            id: id.into(),
            title: "Halo".into(),
            ..Track::default()
        }
    }

    #[test]
    fn create_reconciles_the_optimistic_playlist() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.boot();
        let before = lyra.lib_playlists.ready().unwrap().len();
        lyra.open_new_playlist(vec![song("42")]);
        lyra.new_playlist.as_mut().unwrap().name = TextEdit::new("  Harbour Lights  ");
        lyra.new_playlist.as_mut().unwrap().description = TextEdit::new("  Night  ");
        lyra.submit_new_playlist();
        assert!(lyra.new_playlist.is_none());
        let Page::Playlist(id) = &lyra.page else {
            panic!("expected the new playlist, got {:?}", lyra.page);
        };
        let id = id.clone();
        assert!(id.starts_with("p.mock-"), "{id}");
        assert!(
            !lyra
                .playlists
                .keys()
                .any(|key| key.starts_with(PENDING_PREFIX))
        );
        let playlist = lyra.playlists[&id].ready().unwrap();
        assert_eq!(playlist.title, "Harbour Lights");
        assert_eq!(playlist.description.as_deref(), Some("Night"));
        assert_eq!(playlist.tracks.len(), 1);
        assert!(playlist.can_edit);
        assert_eq!(lyra.lib_playlists.ready().unwrap().len(), before + 1);
        assert_eq!(lyra.ordered_playlists()[0].id, id);
    }

    #[test]
    fn create_reverts_when_the_catalog_refuses() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.boot();
        let page = lyra.page.clone();
        let before = lyra.lib_playlists.ready().unwrap().len();
        lyra.open_new_playlist(vec![song("42")]);
        lyra.new_playlist.as_mut().unwrap().name = TextEdit::new("fail-create");
        lyra.submit_new_playlist();
        assert_eq!(lyra.page, page);
        assert_eq!(lyra.lib_playlists.ready().unwrap().len(), before);
        assert!(
            lyra.playlists
                .keys()
                .all(|id| !id.starts_with(PENDING_PREFIX))
        );
        assert!(
            !lyra
                .lib_playlists
                .ready()
                .unwrap()
                .iter()
                .any(|playlist| playlist.title == "fail-create")
        );
        let editor = lyra.new_playlist.as_ref().expect("the sheet comes back");
        assert_eq!(editor.name.text, "fail-create");
        assert_eq!(editor.tracks.len(), 1);
    }

    #[test]
    fn blank_name_keeps_the_sheet_open() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.open_new_playlist(Vec::new());
        lyra.new_playlist.as_mut().unwrap().name = TextEdit::new("   ");
        lyra.submit_new_playlist();
        assert!(lyra.new_playlist.is_some());
        assert!(!matches!(lyra.page, Page::Playlist(_)));
    }

    #[test]
    fn add_appends_for_editable_playlists_and_reverts() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.boot();
        lyra.load_playlist("pl-0");
        let before = lyra.playlists["pl-0"].ready().unwrap().tracks.len();
        lyra.add_tracks_to_playlist("pl-0", vec![song("99")]);
        let tracks = &lyra.playlists["pl-0"].ready().unwrap().tracks;
        assert_eq!(tracks.len(), before + 1);
        assert_eq!(tracks.last().unwrap().id, "99");

        lyra.load_playlist("pl-3");
        let curated = lyra.playlists["pl-3"].ready().unwrap().tracks.len();
        lyra.add_tracks_to_playlist("pl-3", vec![song("99")]);
        assert_eq!(
            lyra.playlists["pl-3"].ready().unwrap().tracks.len(),
            curated,
            "New Music Mix is not editable"
        );
        lyra.add_tracks_to_playlist("pl-fav", vec![song("99")]);

        lyra.add_tracks_to_playlist("pl-0", vec![song("fail-track")]);
        let tracks = &lyra.playlists["pl-0"].ready().unwrap().tracks;
        assert_eq!(tracks.len(), before + 1);
        assert!(tracks.iter().all(|track| track.id != "fail-track"));
    }

    #[test]
    fn add_follows_a_custom_order_and_undoes_it() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.boot();
        lyra.load_playlist("pl-0");
        if let Some(Load::Ready(playlist)) = lyra.playlists.get_mut("pl-0") {
            playlist.is_library = true;
        }
        let count = lyra.playlists["pl-0"].ready().unwrap().tracks.len();
        assert!(count > 1);
        lyra.move_playlist_track("pl-0", 0, count - 1);
        lyra.add_tracks_to_playlist("pl-0", vec![song("77")]);
        assert_eq!(
            lyra.playlists["pl-0"]
                .ready()
                .unwrap()
                .tracks
                .last()
                .unwrap()
                .id,
            "77"
        );
        assert_eq!(lyra.track_order["pl-0"].last().unwrap(), "77");
        lyra.add_tracks_to_playlist("pl-0", vec![song("fail-track")]);
        assert!(
            lyra.playlists["pl-0"]
                .ready()
                .unwrap()
                .tracks
                .iter()
                .all(|track| track.id != "fail-track")
        );
        assert!(lyra.track_order["pl-0"].iter().all(|id| id != "fail-track"));
        assert_eq!(lyra.track_order["pl-0"].last().unwrap(), "77");
    }
}
