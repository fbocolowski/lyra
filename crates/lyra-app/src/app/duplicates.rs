//! Duplicate Finder app state and actions: scanning playlists or Library Songs,
//! toggling Keep/Remove per copy, hiding selected Library Songs duplicates locally
//! with Undo support, restoring hidden library songs, and saving deduplicated
//! Apple Music playlists in safe <= 100-track chunks.

use lyra_core::{PlaySource, Playlist, Track};

use super::{Load, Lyra, Page};
use crate::duplicates::{
    DuplicateMode, DuplicateReport, DuplicateSource, scan_duplicates, track_hide_key,
};

/// Maximum tracks sent per Apple Music playlist create/append request.
pub(super) const PLAYLIST_TRACK_BATCH: usize = 100;

/// Snapshot identity of the scanned track list so stale positional indices
/// can never be applied after a background reload or edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackListSnapshot {
    pub keys: Vec<String>,
    pub library_epoch: u64,
}

impl TrackListSnapshot {
    fn from_tracks(tracks: &[Track], library_epoch: u64) -> Self {
        Self {
            keys: tracks.iter().map(track_hide_key).collect(),
            library_epoch,
        }
    }

    fn matches(&self, tracks: &[Track]) -> bool {
        self.keys.len() == tracks.len()
            && self
                .keys
                .iter()
                .zip(tracks)
                .all(|(k, tr)| *k == track_hide_key(tr))
    }
}

/// Active Duplicate Finder modal state.
#[derive(Clone, Debug)]
pub struct DuplicateState {
    pub report: DuplicateReport,
    pub snapshot: TrackListSnapshot,
    /// True while creating a deduplicated library playlist in the background.
    pub busy: bool,
}

/// Creates an Apple Music library playlist with `tracks`, chunking track additions
/// into batches of at most [`PLAYLIST_TRACK_BATCH`] (`100`) tracks so large playlists
/// don't fail in a single request. Validates that the returned playlist ID is non-empty.
pub(super) fn create_library_playlist_chunked(
    be: &crate::backend::Backend,
    name: &str,
    description: Option<&str>,
    tracks: &[Track],
) -> Result<Playlist, String> {
    let first_end = tracks.len().min(PLAYLIST_TRACK_BATCH);
    let mut created = be
        .catalog
        .create_library_playlist(name, description, &tracks[..first_end])
        .map_err(|err| err.to_string())?;
    if created.id.trim().is_empty() {
        return Err("missing playlist id".into());
    }
    if tracks.len() > first_end {
        for chunk in tracks[first_end..].chunks(PLAYLIST_TRACK_BATCH) {
            be.catalog
                .add_playlist_tracks(&created.id, chunk)
                .map_err(|err| err.to_string())?;
        }
        created.tracks = tracks.to_vec();
    }
    Ok(created)
}

impl Lyra {
    /// Opens the Duplicate Finder for playlist `playlist_id`.
    pub fn open_playlist_duplicates(&mut self, playlist_id: &str) {
        self.dismiss_popovers_for_duplicates();
        if self
            .playlists
            .get(playlist_id)
            .and_then(Load::ready)
            .is_none()
        {
            self.load_playlist(playlist_id);
        }
        let Some(playlist) = self
            .playlists
            .get(playlist_id)
            .and_then(Load::ready)
            .cloned()
        else {
            if matches!(self.playlists.get(playlist_id), Some(Load::Failed(_))) {
                self.show_error_toast("Could not load playlist tracks.");
            } else {
                self.show_info_toast(
                    "Loading playlist tracks — try Find Duplicates again shortly.",
                );
            }
            return;
        };
        let source = DuplicateSource::Playlist {
            id: playlist.id.clone(),
            title: playlist.title.clone(),
            is_library: playlist.is_library,
        };
        let snapshot = TrackListSnapshot::from_tracks(&playlist.tracks, self.library_epoch);
        let report = scan_duplicates(source, &playlist.tracks, DuplicateMode::ExactAndFuzzy);
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
            snapshot,
            busy: false,
        });
    }

    /// Opens the Duplicate Finder for Library Songs.
    pub fn open_library_duplicates(&mut self) {
        self.dismiss_popovers_for_duplicates();
        if self.lib_songs.is_idle() {
            self.load_library_songs();
        }
        let Some(tracks) = self.lib_songs.ready() else {
            if matches!(self.lib_songs, Load::Failed(_)) {
                self.show_error_toast("Could not load Library Songs.");
            } else {
                self.show_info_toast("Library Songs are still loading — try again in a moment.");
            }
            return;
        };
        let snapshot = TrackListSnapshot::from_tracks(tracks, self.library_epoch);
        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            tracks,
            DuplicateMode::ExactAndFuzzy,
        );
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
            snapshot,
            busy: false,
        });
    }

    pub fn close_duplicates(&mut self) {
        self.duplicates = None;
    }

    /// Switches between `Exact + Fuzzy` and `Exact IDs only` and re-scans immediately.
    pub fn set_duplicate_mode(&mut self, mode: DuplicateMode) {
        let Some(state) = self.duplicates.as_ref() else {
            return;
        };
        if state.busy || state.report.mode == mode {
            return;
        }
        let source = state.report.source.clone();
        self.rescan_duplicates(source, mode);
    }

    /// Toggles the Keep/Remove flag for one entry in a duplicate group.
    /// Always keeps at least one copy per group.
    pub fn toggle_duplicate_keep(&mut self, group_idx: usize, entry_idx: usize) {
        let mut blocked_last_kept = false;
        if let Some(state) = &mut self.duplicates
            && !state.busy
        {
            let was_kept = state
                .report
                .groups
                .get(group_idx)
                .and_then(|g| g.entries.get(entry_idx))
                .is_some_and(|e| e.keep);
            if !state.report.toggle_entry(group_idx, entry_idx) && was_kept {
                blocked_last_kept = true;
            }
        }
        if blocked_last_kept {
            self.show_info_toast("Keep at least one copy of each song.");
        }
    }

    /// Resets every duplicate group to keep only the top quality-ranked copy.
    pub fn duplicates_select_recommended(&mut self) {
        if let Some(state) = &mut self.duplicates
            && !state.busy
        {
            state.report.select_recommended();
        }
    }

    /// Hides marked duplicate copies locally in Library Songs (never mutating Apple Music),
    /// verifying the library snapshot before applying so a background reload can never
    /// apply stale positional indices. Supports one-step Undo via [`Self::undo_hide_duplicates`].
    pub fn hide_selected_duplicates(&mut self) {
        let Some(state) = self.duplicates.as_ref() else {
            return;
        };
        if state.busy {
            return;
        }
        if state.report.source != DuplicateSource::LibrarySongs {
            self.show_info_toast(
                "Apple Music playlists can't be edited in place — use Save Deduplicated Playlist.",
            );
            return;
        }
        let report = state.report.clone();
        let snapshot = state.snapshot.clone();
        if report.redundant_count() == 0 {
            self.show_info_toast("No duplicates marked to hide.");
            return;
        }

        let Some(current_songs) = self.lib_songs.ready() else {
            self.show_error_toast("Library Songs are no longer loaded.");
            return;
        };
        if !snapshot.matches(current_songs) {
            self.rescan_duplicates(DuplicateSource::LibrarySongs, report.mode);
            self.show_info_toast(
                "Library Songs changed while Duplicate Finder was open — rescanned. Review and try again.",
            );
            return;
        }

        let prev_store = self.hidden_duplicates.store_snapshot();
        self.hidden_duplicates.record_report_removals(&report);

        let mut hidden_keys = Vec::new();
        let mut hidden_indexed = Vec::new();
        let removed = if let Load::Ready(songs) = &mut self.lib_songs {
            let total = songs.len();
            let kept_indices = report.kept_track_indices(total);
            let mut keep_flags = vec![false; total];
            for idx in kept_indices {
                if idx < total {
                    keep_flags[idx] = true;
                }
            }
            let mut kept = Vec::with_capacity(total);
            let mut hidden = Vec::new();
            for (idx, track) in std::mem::take(songs).into_iter().enumerate() {
                if keep_flags[idx] {
                    kept.push(track);
                } else {
                    hidden_keys.push(track_hide_key(&track));
                    hidden_indexed.push((idx, track.clone()));
                    hidden.push(track);
                }
            }
            let removed = hidden.len();
            *songs = kept;
            self.hidden_duplicates.stash_tracks(hidden);
            self.lib_view_cache.get_mut().clear();
            removed
        } else {
            0
        };

        if removed > 0 {
            self.last_hidden_duplicates = Some(hidden_keys);
            self.last_hidden_undo = Some((prev_store, hidden_indexed));
        }

        self.persist_hidden_duplicates();
        self.rescan_duplicates(DuplicateSource::LibrarySongs, report.mode);
        let msg = if removed == 1 {
            "Hid 1 duplicate in Lyra. Your Apple Music library isn't changed.".to_string()
        } else {
            format!("Hid {removed} duplicates in Lyra. Your Apple Music library isn't changed.")
        };
        if removed > 0 {
            self.show_undo_toast(msg, super::ToastAction::UndoHideDuplicates);
        } else {
            self.show_toast(msg);
        }
    }

    /// Reverses the most recent [`Self::hide_selected_duplicates`] action, restoring those
    /// hidden Library Songs duplicates without disturbing earlier hidden entries.
    pub fn undo_hide_duplicates(&mut self) -> bool {
        let Some(keys) = self.last_hidden_duplicates.take() else {
            return false;
        };
        let undo_snapshot = self.last_hidden_undo.take();
        let restored_count = if let Some((prev_store, indexed_tracks)) = undo_snapshot {
            self.hidden_duplicates
                .restore_store_snapshot(prev_store, &keys);
            let count = indexed_tracks.len();
            if let Load::Ready(songs) = &mut self.lib_songs {
                for (idx, track) in indexed_tracks {
                    let pos = idx.min(songs.len());
                    songs.insert(pos, track);
                }
                self.lib_view_cache.get_mut().clear();
            }
            count
        } else {
            self.hidden_duplicates.remove_hidden_keys(&keys);
            keys.len()
        };

        self.persist_hidden_duplicates();
        if let Some(mode) = self
            .duplicates
            .as_ref()
            .filter(|st| st.report.source == DuplicateSource::LibrarySongs)
            .map(|st| st.report.mode)
        {
            self.rescan_duplicates(DuplicateSource::LibrarySongs, mode);
        }
        let msg = if restored_count == 1 {
            "Restored 1 hidden duplicate.".to_string()
        } else {
            format!("Restored {restored_count} hidden duplicates.")
        };
        self.show_toast(msg);
        true
    }

    /// Creates a new Apple Music library playlist containing only the kept tracks
    /// in their original order (chunked in batches of `<= 100` tracks), refreshes
    /// library playlists, opens it, and toasts.
    pub fn save_deduplicated_playlist(&mut self) {
        let Some(state) = self.duplicates.as_ref() else {
            return;
        };
        if state.busy {
            return;
        }
        if self.offline_mode {
            self.show_error_toast("Turn off Offline Mode to save a playlist to Apple Music.");
            return;
        }
        let report = state.report.clone();
        let snapshot = state.snapshot.clone();
        let (name, description, kept_tracks) = match &report.source {
            DuplicateSource::Playlist { id, title, .. } => {
                let Some(playlist) = self.playlists.get(id).and_then(Load::ready) else {
                    self.show_error_toast("Playlist is no longer loaded.");
                    return;
                };
                if !snapshot.matches(&playlist.tracks) {
                    let source = report.source.clone();
                    let mode = report.mode;
                    self.rescan_duplicates(source, mode);
                    self.show_info_toast(
                        "Playlist changed while Duplicate Finder was open — rescanned. Review and try again.",
                    );
                    return;
                }
                let kept_indices = report.kept_track_indices(playlist.tracks.len());
                let tracks: Vec<Track> = kept_indices
                    .into_iter()
                    .filter_map(|i| playlist.tracks.get(i).cloned())
                    .collect();
                let base = title.trim();
                let name = if base.is_empty() {
                    "Deduplicated Playlist".to_string()
                } else if base.ends_with("(Deduplicated)") {
                    base.to_string()
                } else {
                    format!("{base} (Deduplicated)")
                };
                let desc = (!base.is_empty()).then(|| format!("Deduplicated copy of {base}"));
                (name, desc, tracks)
            }
            DuplicateSource::LibrarySongs => {
                let Some(songs) = self.lib_songs.ready() else {
                    self.show_error_toast("Library Songs are not loaded.");
                    return;
                };
                if !snapshot.matches(songs) {
                    let mode = report.mode;
                    self.rescan_duplicates(DuplicateSource::LibrarySongs, mode);
                    self.show_info_toast(
                        "Library Songs changed while Duplicate Finder was open — rescanned. Review and try again.",
                    );
                    return;
                }
                let kept_indices = report.kept_track_indices(songs.len());
                let tracks: Vec<Track> = kept_indices
                    .into_iter()
                    .filter_map(|i| songs.get(i).cloned())
                    .collect();
                (
                    "Library Songs (Clean)".to_string(),
                    Some("Deduplicated copy of Library Songs".to_string()),
                    tracks,
                )
            }
        };

        if kept_tracks.is_empty() {
            self.show_info_toast("Keep at least one song to save a clean playlist.");
            return;
        }
        if !self.can_spawn() {
            self.show_error_toast("Could not create playlist right now.");
            return;
        }

        if let Some(st) = &mut self.duplicates {
            st.busy = true;
        }

        let work_name = name.clone();
        let work_desc = description.clone();
        let work_tracks = kept_tracks.clone();
        self.spawn(
            "create deduplicated playlist",
            move |be| {
                create_library_playlist_chunked(be, &work_name, work_desc.as_deref(), &work_tracks)
            },
            move |s, result| {
                match result {
                    Ok(created) => {
                        s.finish_clean_playlist_created(created, name, description, kept_tracks);
                    }
                    Err(err) => {
                        s.note_session_text(&err);
                        if let Some(st) = &mut s.duplicates {
                            st.busy = false;
                        }
                        log::warn!("could not create deduplicated playlist: {err}");
                        s.show_error_toast(format!("Could not create playlist: {err}"));
                    }
                }
                true
            },
        );
    }

    /// Clears all hidden Library Songs duplicate rules and restores hidden songs.
    pub fn restore_hidden_library_duplicates(&mut self) {
        if self.hidden_duplicates.is_empty() {
            return;
        }
        self.last_hidden_duplicates = None;
        self.last_hidden_undo = None;
        let restored = self.hidden_duplicates.clear_and_take_stashed();
        let restored_count = restored.len();
        self.persist_hidden_duplicates();

        if !restored.is_empty() {
            if let Load::Ready(songs) = &mut self.lib_songs {
                songs.extend(restored);
                self.lib_view_cache.get_mut().clear();
            }
        } else if self.lib_songs.ready().is_some() && !self.offline_mode {
            self.library_epoch = self.library_epoch.wrapping_add(1);
            self.startup.force_refresh = true;
            self.load_library_songs();
            self.startup.force_refresh = false;
        }

        if let Some(mode) = self
            .duplicates
            .as_ref()
            .filter(|st| st.report.source == DuplicateSource::LibrarySongs)
            .map(|st| st.report.mode)
        {
            self.rescan_duplicates(DuplicateSource::LibrarySongs, mode);
        }

        let msg = match restored_count {
            0 => "Restored hidden library songs".to_string(),
            1 => "Restored 1 hidden library song".to_string(),
            n => format!("Restored {n} hidden library songs"),
        };
        self.show_toast(msg);
    }

    /// Filters any persisted hidden library duplicates out of `self.lib_songs`.
    pub(super) fn apply_hidden_library_duplicates(&mut self) {
        if self.hidden_duplicates.is_empty() {
            return;
        }
        if let Load::Ready(songs) = &mut self.lib_songs {
            let current = std::mem::take(songs);
            *songs = self.hidden_duplicates.filter_and_stash(current);
        }
    }

    fn finish_clean_playlist_created(
        &mut self,
        mut created: Playlist,
        fallback_name: String,
        fallback_desc: Option<String>,
        fallback_tracks: Vec<Track>,
    ) {
        if created.id.trim().is_empty() {
            if let Some(st) = &mut self.duplicates {
                st.busy = false;
            }
            self.show_error_toast("Could not create playlist: missing playlist id.");
            return;
        }
        if created.title.trim().is_empty() {
            created.title = fallback_name;
        }
        if created.tracks.is_empty() {
            created.tracks = fallback_tracks;
        }
        created.description = created.description.or(fallback_desc);
        created.artwork = created
            .artwork
            .or_else(|| created.tracks.iter().find_map(|t| t.artwork.clone()));
        created.is_library = true;
        created.in_library = true;
        created.can_edit = true;
        for track in &mut created.tracks {
            track.source = Some(PlaySource::Playlist(created.id.clone()));
        }

        self.want_art(created.artwork.as_ref(), crate::art::LARGE);
        self.want_arts(
            created.tracks.iter().map(|t| t.artwork.as_ref()),
            crate::art::SMALL,
            16,
        );

        let id = created.id.clone();
        let title = created.title.clone();
        self.playlists
            .insert(id.clone(), Load::Ready(created.clone()));
        upsert_playlist_front(&mut self.session_playlists, created.clone());
        if let Load::Ready(list) = &mut self.lib_playlists {
            upsert_playlist_front(list, created);
            self.playlist_order_cache.get_mut().clear();
        }
        self.reveal_clean_playlist(&id);

        // Reload library playlists cleanly (session_playlists keeps the new item visible
        // even if Apple's library endpoint has not indexed it yet).
        self.library_epoch = self.library_epoch.wrapping_add(1);
        self.startup.force_refresh = true;
        self.load_library_playlists();
        self.startup.force_refresh = false;

        self.duplicates = None;
        self.go(Page::Playlist(id));
        self.show_toast(format!("Created \"{title}\""));
    }

    fn reveal_clean_playlist(&mut self, id: &str) {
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

    fn rescan_duplicates(&mut self, source: DuplicateSource, mode: DuplicateMode) {
        let (report, snapshot) = match &source {
            DuplicateSource::Playlist { id, .. } => {
                let Some(playlist) = self.playlists.get(id).and_then(Load::ready) else {
                    self.duplicates = None;
                    return;
                };
                let snap = TrackListSnapshot::from_tracks(&playlist.tracks, self.library_epoch);
                (scan_duplicates(source, &playlist.tracks, mode), snap)
            }
            DuplicateSource::LibrarySongs => {
                let Some(songs) = self.lib_songs.ready() else {
                    self.duplicates = None;
                    return;
                };
                let snap = TrackListSnapshot::from_tracks(songs, self.library_epoch);
                (scan_duplicates(source, songs, mode), snap)
            }
        };
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
            snapshot,
            busy: false,
        });
    }

    fn prefetch_duplicate_art(&mut self, report: &DuplicateReport) {
        self.want_arts(
            report
                .groups
                .iter()
                .flat_map(|group| group.entries.iter())
                .map(|entry| entry.track.artwork.as_ref()),
            crate::art::SMALL,
            24,
        );
    }

    fn dismiss_popovers_for_duplicates(&mut self) {
        self.menu = None;
        self.playlist_menu = None;
        self.add_playlist = None;
        self.sort_menu = None;
        self.fullscreen = false;
    }

    fn persist_hidden_duplicates(&mut self) {
        if self.sync {
            if let Err(err) = self.hidden_duplicates.save() {
                log::warn!("duplicates: couldn't save hidden duplicates: {err}");
            }
            return;
        }
        let Some((path, store, epoch)) = self.hidden_duplicates.snapshot_for_save() else {
            return;
        };
        if let Err(err) = rune::task::spawn("save hidden duplicates", move || {
            crate::duplicates::write_hidden_background_snapshot(&path, &store, epoch);
        }) {
            log::warn!("duplicates: could not spawn save worker: {err}");
        }
    }
}

fn upsert_playlist_front(list: &mut Vec<Playlist>, playlist: Playlist) {
    if let Some(slot) = list.iter_mut().find(|have| have.id == playlist.id) {
        *slot = playlist;
    } else {
        list.insert(0, playlist);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;
    use lyra_core::{AudioTraits, Availability};

    fn sample_track(id: &str, title: &str, artist: &str, duration_ms: u64, hi_res: bool) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: "Studio Album".into(),
            duration_ms,
            availability: Availability::Available,
            traits: AudioTraits {
                lossless: hi_res,
                hi_res_lossless: hi_res,
                atmos: false,
            },
            ..Track::default()
        }
    }

    #[test]
    fn playlist_deduplication_saves_persistent_copy_without_misleading_in_memory_removal() {
        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.boot();

        let pl = Playlist {
            id: "p.custom".into(),
            title: "Road Trip".into(),
            is_library: true,
            can_edit: true,
            tracks: vec![
                sample_track("1", "Signal", "Neon Tides", 200_000, false),
                sample_track("2", "Halo", "Sable", 190_000, true),
                sample_track("1", "Signal", "Neon Tides", 200_000, false),
                sample_track("3", "Halo (2023 Remaster)", "Sable", 191_000, false),
            ],
            ..Playlist::default()
        };
        s.playlists.insert(pl.id.clone(), Load::Ready(pl));

        // Open: exact group is auto-selected, fuzzy group starts unchecked until reviewed.
        s.open_playlist_duplicates("p.custom");
        let st = s.duplicates.as_ref().expect("modal open");
        assert_eq!(st.report.groups.len(), 2);
        assert_eq!(st.report.redundant_count(), 1);

        // User explicitly marks the lower-quality fuzzy copy ("3") for removal too.
        s.toggle_duplicate_keep(1, 1);
        assert_eq!(s.duplicates.as_ref().unwrap().report.redundant_count(), 2);

        // Attempting local removal on a playlist does NOT silently mutate in-memory tracks.
        s.hide_selected_duplicates();
        assert_eq!(s.playlists["p.custom"].ready().unwrap().tracks.len(), 4);

        // Save Deduplicated Playlist persists a clean copy to Apple Music.
        s.save_deduplicated_playlist();
        assert!(s.duplicates.is_none());
        let Page::Playlist(new_id) = s.page.clone() else {
            panic!("expected navigation to new playlist, got {:?}", s.page);
        };
        let created = s.playlists[&new_id].ready().expect("created playlist");
        assert_eq!(created.title, "Road Trip (Deduplicated)");
        let created_ids: Vec<&str> = created.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(created_ids, vec!["1", "2"]);
        assert!(
            s.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("Road Trip (Deduplicated)"))
        );
    }

    #[test]
    fn library_duplicates_hide_persist_undo_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hidden-duplicates.json");

        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.hidden_duplicates = crate::duplicates::HiddenDuplicates::load_from(path.clone());
        s.lib_songs = Load::Ready(vec![
            sample_track("10", "Drift", "The Beatles", 180_000, true),
            sample_track("11", "Drift [Deluxe]", "Beatles", 181_000, false),
            sample_track("12", "Echoes", "Kairo", 210_000, true),
        ]);

        s.open_library_duplicates();
        // Fuzzy match starts unchecked; user explicitly toggles entry 1 ("11") to hide.
        assert_eq!(s.duplicates.as_ref().unwrap().report.groups.len(), 1);
        assert_eq!(s.duplicates.as_ref().unwrap().report.redundant_count(), 0);
        s.toggle_duplicate_keep(0, 1);
        s.hide_selected_duplicates();

        let visible: Vec<&str> = s
            .lib_songs
            .ready()
            .unwrap()
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(visible, vec!["10", "12"]);
        assert_eq!(s.hidden_duplicates.count(), 1);
        assert!(path.exists());
        assert_eq!(
            s.toast.as_ref().map(|t| t.text.as_str()),
            Some("Hid 1 duplicate in Lyra. Your Apple Music library isn't changed.")
        );
        assert_eq!(s.last_hidden_duplicates, Some(vec!["11".to_string()]));

        // Undo brings track "11" right back in its original position.
        assert!(s.undo_hide_duplicates());
        assert!(s.last_hidden_duplicates.is_none());
        let after_undo: Vec<&str> = s
            .lib_songs
            .ready()
            .unwrap()
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(after_undo, vec!["10", "11", "12"]);
        assert!(s.hidden_duplicates.is_empty());

        // Hide again and test full restore_hidden_library_duplicates.
        s.toggle_duplicate_keep(0, 1);
        s.hide_selected_duplicates();
        assert_eq!(s.lib_songs.ready().unwrap().len(), 2);
        s.restore_hidden_library_duplicates();
        assert!(s.hidden_duplicates.is_empty());
        assert_eq!(s.lib_songs.ready().unwrap().len(), 3);
        assert_eq!(s.duplicates.as_ref().unwrap().report.groups.len(), 1);
    }

    #[test]
    fn list_reload_while_modal_open_prevents_stale_index_drift() {
        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.lib_songs = Load::Ready(vec![
            sample_track("a", "Alpha", "Band", 180_000, true),
            sample_track("b", "Beta", "Band", 190_000, false),
            sample_track("a", "Alpha", "Band", 180_000, true),
        ]);

        // Scan captures snapshot [a, b, a] with removal index 2 ("a").
        s.open_library_duplicates();
        assert_eq!(s.duplicates.as_ref().unwrap().report.redundant_count(), 1);

        // Background reload inserts "c" at index 0, shifting "b" to index 2!
        s.lib_songs = Load::Ready(vec![
            sample_track("c", "Gamma", "Band", 200_000, false),
            sample_track("a", "Alpha", "Band", 180_000, true),
            sample_track("b", "Beta", "Band", 190_000, false),
            sample_track("a", "Alpha", "Band", 180_000, true),
        ]);

        // Applying must detect snapshot mismatch, rescan, warn, and NEVER hide "b" at index 2!
        s.hide_selected_duplicates();
        let ids: Vec<&str> = s
            .lib_songs
            .ready()
            .unwrap()
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ids, vec!["c", "a", "b", "a"]);
        assert!(s.hidden_duplicates.is_empty());
        assert!(
            s.toast
                .as_ref()
                .is_some_and(|t| t.text.contains("rescanned"))
        );

        // Now that the modal rescanned the new snapshot, hiding removes the duplicate "a" safely.
        s.hide_selected_duplicates();
        let after: Vec<&str> = s
            .lib_songs
            .ready()
            .unwrap()
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(after, vec!["c", "a", "b"]);
    }

    #[test]
    fn save_deduplicated_playlist_chunks_large_playlists_in_batches_of_100() {
        use lyra_core::{
            Album, Artist, Catalog, Item, LibraryAdd, Lyrics, Playlist, SearchResults, Shelf,
        };
        use std::sync::{Arc, Mutex};

        struct BatchSpyCatalog {
            inner: lyra_core::mock::MockCatalog,
            create_sizes: Mutex<Vec<usize>>,
            append_sizes: Mutex<Vec<usize>>,
        }

        impl Catalog for BatchSpyCatalog {
            fn home(&self) -> lyra_core::Result<Vec<Shelf>> {
                self.inner.home()
            }
            fn search(&self, q: &str) -> lyra_core::Result<SearchResults> {
                self.inner.search(q)
            }
            fn suggestions(&self, q: &str) -> lyra_core::Result<Vec<String>> {
                self.inner.suggestions(q)
            }
            fn album(&self, id: &str) -> lyra_core::Result<Album> {
                self.inner.album(id)
            }
            fn playlist(&self, id: &str) -> lyra_core::Result<Playlist> {
                self.inner.playlist(id)
            }
            fn artist(&self, id: &str) -> lyra_core::Result<Artist> {
                self.inner.artist(id)
            }
            fn lyrics(&self, id: &str) -> lyra_core::Result<Lyrics> {
                self.inner.lyrics(id)
            }
            fn library_playlists(&self) -> lyra_core::Result<Vec<Playlist>> {
                self.inner.library_playlists()
            }
            fn library_albums(&self) -> lyra_core::Result<Vec<Album>> {
                self.inner.library_albums()
            }
            fn library_songs(&self, offset: usize) -> lyra_core::Result<Vec<Track>> {
                self.inner.library_songs(offset)
            }
            fn recently_played(&self) -> lyra_core::Result<Vec<Item>> {
                self.inner.recently_played()
            }
            fn recently_added(&self) -> lyra_core::Result<Vec<Item>> {
                self.inner.recently_added()
            }
            fn add_to_library(&self, kind: LibraryAdd, id: &str) -> lyra_core::Result<()> {
                self.inner.add_to_library(kind, id)
            }
            fn library_artists(&self) -> lyra_core::Result<Vec<Artist>> {
                self.inner.library_artists()
            }
            fn library_artist(&self, id: &str) -> lyra_core::Result<Artist> {
                self.inner.library_artist(id)
            }
            fn made_for_you(&self) -> lyra_core::Result<Vec<Playlist>> {
                self.inner.made_for_you()
            }
            fn image(&self, url: &str) -> lyra_core::Result<Vec<u8>> {
                self.inner.image(url)
            }
            fn create_library_playlist(
                &self,
                name: &str,
                desc: Option<&str>,
                tracks: &[Track],
            ) -> lyra_core::Result<Playlist> {
                self.create_sizes.lock().unwrap().push(tracks.len());
                self.inner.create_library_playlist(name, desc, tracks)
            }
            fn add_playlist_tracks(&self, id: &str, tracks: &[Track]) -> lyra_core::Result<()> {
                self.append_sizes.lock().unwrap().push(tracks.len());
                self.inner.add_playlist_tracks(id, tracks)
            }
        }

        let spy = Arc::new(BatchSpyCatalog {
            inner: lyra_core::mock::MockCatalog::default(),
            create_sizes: Mutex::new(Vec::new()),
            append_sizes: Mutex::new(Vec::new()),
        });
        let mut be = Backend::mock();
        be.catalog = spy.clone();
        let mut s = Lyra::new(be, Saved::default());
        s.sync = true;
        s.boot();

        // 235 unique tracks + 1 exact duplicate -> 235 kept tracks -> batches [100], [100, 35].
        let mut tracks: Vec<Track> = (0..235)
            .map(|i| {
                sample_track(
                    &format!("t{i}"),
                    &format!("Song {i}"),
                    "Band",
                    180_000,
                    false,
                )
            })
            .collect();
        tracks.push(tracks[0].clone());
        s.playlists.insert(
            "p.big".into(),
            Load::Ready(Playlist {
                id: "p.big".into(),
                title: "Big Mix".into(),
                is_library: true,
                tracks,
                ..Playlist::default()
            }),
        );

        s.open_playlist_duplicates("p.big");
        s.save_deduplicated_playlist();

        assert_eq!(spy.create_sizes.lock().unwrap().as_slice(), &[100]);
        assert_eq!(spy.append_sizes.lock().unwrap().as_slice(), &[100, 35]);
        let Page::Playlist(new_id) = s.page.clone() else {
            panic!("expected new playlist page");
        };
        assert_eq!(s.playlists[&new_id].ready().unwrap().tracks.len(), 235);
    }

    #[test]
    fn loading_library_shows_toast_and_cannot_remove_last_kept_copy() {
        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.lib_songs = Load::Loading;
        s.open_library_duplicates();
        assert!(s.duplicates.is_none());
        assert!(
            s.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("loading"))
        );

        s.lib_songs = Load::Ready(vec![
            sample_track("a", "Alpha", "Band", 180_000, true),
            sample_track("a", "Alpha", "Band", 180_000, true),
        ]);
        s.open_library_duplicates();
        // Entry 0 is the only kept copy; toggling it off is refused.
        s.toggle_duplicate_keep(0, 0);
        assert_eq!(
            s.duplicates.as_ref().unwrap().report.groups[0].kept_count(),
            1
        );
        assert!(
            s.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("at least one"))
        );
    }
}
