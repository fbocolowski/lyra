//! Duplicate Finder app state and actions: scanning playlists or Library Songs,
//! toggling Keep/Remove per copy, removing/hiding selected duplicates, restoring
//! hidden library songs, and saving deduplicated Apple Music playlists.

use lyra_core::{PlaySource, Playlist, Track};

use super::{Load, Lyra, Page};
use crate::duplicates::{DuplicateMode, DuplicateReport, DuplicateSource, scan_duplicates};

/// Active Duplicate Finder modal state.
#[derive(Clone, Debug)]
pub struct DuplicateState {
    pub report: DuplicateReport,
    /// True while creating a deduplicated library playlist in the background.
    pub busy: bool,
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
                self.show_toast("Could not load playlist tracks.");
            } else {
                self.show_toast("Loading playlist tracks — try Find Duplicates again shortly.");
            }
            return;
        };
        let source = DuplicateSource::Playlist {
            id: playlist.id.clone(),
            title: playlist.title.clone(),
            is_library: playlist.is_library,
        };
        let report = scan_duplicates(source, &playlist.tracks, DuplicateMode::ExactAndFuzzy);
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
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
                self.show_toast("Could not load Library Songs.");
            } else {
                self.show_toast("Library Songs are still loading — try again in a moment.");
            }
            return;
        };
        let report = scan_duplicates(
            DuplicateSource::LibrarySongs,
            tracks,
            DuplicateMode::ExactAndFuzzy,
        );
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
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
    pub fn toggle_duplicate_keep(&mut self, group_idx: usize, entry_idx: usize) {
        if let Some(state) = &mut self.duplicates
            && !state.busy
        {
            state.report.toggle_entry(group_idx, entry_idx);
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

    /// Removes (or hides, for Library Songs) all duplicate copies marked for removal.
    pub fn duplicates_remove_selected(&mut self) {
        let Some(state) = self.duplicates.as_ref() else {
            return;
        };
        if state.busy {
            return;
        }
        let report = state.report.clone();
        if report.redundant_count() == 0 {
            self.show_toast("No duplicates marked for removal");
            return;
        }

        match report.source.clone() {
            DuplicateSource::Playlist {
                id,
                title,
                is_library,
            } => {
                let Some(Load::Ready(playlist)) = self.playlists.get_mut(&id) else {
                    self.show_toast("Playlist is no longer loaded.");
                    return;
                };
                let before = playlist.tracks.len();
                let kept_indices = report.kept_track_indices(before);
                let mut slots: Vec<Option<Track>> = std::mem::take(&mut playlist.tracks)
                    .into_iter()
                    .map(Some)
                    .collect();
                let kept_tracks: Vec<Track> = kept_indices
                    .into_iter()
                    .filter_map(|idx| slots.get_mut(idx).and_then(Option::take))
                    .collect();
                let removed = before.saturating_sub(kept_tracks.len());
                playlist.tracks = kept_tracks.clone();

                if let Load::Ready(lib_list) = &mut self.lib_playlists
                    && let Some(entry) = lib_list.iter_mut().find(|pl| pl.id == id)
                    && !entry.tracks.is_empty()
                {
                    entry.tracks = kept_tracks.clone();
                }

                if self.track_order.contains_key(&id) {
                    let order = kept_tracks.iter().map(|tr| tr.id.clone()).collect();
                    self.track_order.insert(id.clone(), order);
                    self.save_soon();
                }

                self.rescan_duplicates(
                    DuplicateSource::Playlist {
                        id,
                        title,
                        is_library,
                    },
                    report.mode,
                );
                let msg = if removed == 1 {
                    "Removed 1 duplicate song".to_string()
                } else {
                    format!("Removed {removed} duplicate songs")
                };
                self.show_toast(msg);
            }
            DuplicateSource::LibrarySongs => {
                self.hidden_duplicates.record_report_removals(&report);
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
                self.persist_hidden_duplicates();
                self.rescan_duplicates(DuplicateSource::LibrarySongs, report.mode);
                let msg = if removed == 1 {
                    "Removed 1 duplicate song".to_string()
                } else {
                    format!("Removed {removed} duplicate songs")
                };
                self.show_toast(msg);
            }
        }
    }

    /// Creates a new Apple Music library playlist containing only the kept tracks
    /// in their original order, refreshes library playlists, opens it, and toasts.
    pub fn duplicates_create_clean_playlist(&mut self) {
        let Some(state) = self.duplicates.as_ref() else {
            return;
        };
        if state.busy {
            return;
        }
        let report = state.report.clone();
        let (name, description, kept_tracks) = match &report.source {
            DuplicateSource::Playlist { id, title, .. } => {
                let Some(playlist) = self.playlists.get(id).and_then(Load::ready) else {
                    self.show_toast("Playlist is no longer loaded.");
                    return;
                };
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
                    self.show_toast("Library Songs are not loaded.");
                    return;
                };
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
            self.show_toast("Keep at least one song to save a clean playlist.");
            return;
        }
        if !self.sync && self.handle.is_none() {
            self.show_toast("Could not create playlist right now.");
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
                be.catalog
                    .create_library_playlist(&work_name, work_desc.as_deref(), &work_tracks)
                    .map_err(|err| err.to_string())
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
                        s.show_toast(format!("Could not create playlist: {err}"));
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
        let restored = self.hidden_duplicates.clear_and_take_stashed();
        let restored_count = restored.len();
        self.persist_hidden_duplicates();

        if !restored.is_empty() {
            if let Load::Ready(songs) = &mut self.lib_songs {
                songs.extend(restored);
                self.lib_view_cache.get_mut().clear();
            }
        } else if self.lib_songs.ready().is_some() {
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
            self.show_toast("Could not create playlist: missing playlist id.");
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
        let report = match &source {
            DuplicateSource::Playlist { id, .. } => {
                let Some(playlist) = self.playlists.get(id).and_then(Load::ready) else {
                    self.duplicates = None;
                    return;
                };
                scan_duplicates(source, &playlist.tracks, mode)
            }
            DuplicateSource::LibrarySongs => {
                let Some(songs) = self.lib_songs.ready() else {
                    self.duplicates = None;
                    return;
                };
                scan_duplicates(source, songs, mode)
            }
        };
        self.prefetch_duplicate_art(&report);
        self.duplicates = Some(DuplicateState {
            report,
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
    fn playlist_deduplication_removes_locally_and_creates_clean_playlist() {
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

        // Open and verify both exact and fuzzy groups are detected.
        s.open_playlist_duplicates("p.custom");
        let st = s.duplicates.as_ref().expect("modal open");
        assert_eq!(st.report.groups.len(), 2);
        assert_eq!(st.report.redundant_count(), 2);

        // Save a deduplicated Apple Music playlist first.
        s.duplicates_create_clean_playlist();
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

        // Re-open original playlist and remove selected duplicates locally.
        s.open_playlist_duplicates("p.custom");
        s.duplicates_remove_selected();
        let remaining_ids: Vec<&str> = s.playlists["p.custom"]
            .ready()
            .unwrap()
            .tracks
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(remaining_ids, vec!["1", "2"]);
        assert_eq!(
            s.toast.as_ref().map(|toast| toast.text.as_str()),
            Some("Removed 2 duplicate songs")
        );
        assert!(s.duplicates.as_ref().unwrap().report.groups.is_empty());
    }

    #[test]
    fn library_duplicates_hide_persist_and_restore() {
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
        assert_eq!(s.duplicates.as_ref().unwrap().report.groups.len(), 1);
        s.duplicates_remove_selected();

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

        // Restoring hidden songs brings track "11" right back.
        s.restore_hidden_library_duplicates();
        assert!(s.hidden_duplicates.is_empty());
        assert_eq!(s.lib_songs.ready().unwrap().len(), 3);
        assert_eq!(s.duplicates.as_ref().unwrap().report.groups.len(), 1);
    }

    #[test]
    fn custom_track_order_updates_on_removal_and_loading_library_shows_toast() {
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

        let pl = Playlist {
            id: "p.ordered".into(),
            title: "Ordered".into(),
            is_library: true,
            tracks: vec![
                sample_track("a", "Alpha", "Band", 180_000, true),
                sample_track("b", "Beta", "Band", 190_000, false),
                sample_track("a", "Alpha", "Band", 180_000, true),
            ],
            ..Playlist::default()
        };
        s.playlists.insert(pl.id.clone(), Load::Ready(pl));
        s.track_order
            .insert("p.ordered".into(), vec!["a".into(), "b".into(), "a".into()]);
        s.open_playlist_duplicates("p.ordered");
        s.duplicates_remove_selected();
        assert_eq!(s.track_order["p.ordered"], vec!["a", "b"]);
    }
}
