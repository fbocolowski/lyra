//! App state, rule-builder editor mutations, evaluation, playback, and Apple Music export
//! for Smart Playlists.

use std::collections::HashSet;

use lyra_core::Track;
use rune::TextEdit;

use super::{Load, Lyra, Page};
use crate::queue::Start;
use crate::smart_playlist::{
    EvalContext, MatchMode, RuleField, RuleOp, SmartLimit, SmartPlaylist, SmartRule, SmartSort,
    save_smart_playlists,
};

/// Which inline picker tray is currently expanded inside the rule-builder modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RulePicker {
    Field(usize),
    Op(usize),
    Sort,
}

/// Editable draft for one rule row in [`SmartPlaylistEditor`].
#[derive(Clone, Debug)]
pub struct SmartRuleDraft {
    pub field: RuleField,
    pub op: RuleOp,
    pub value: TextEdit,
}

impl SmartRuleDraft {
    pub fn new(field: RuleField) -> Self {
        Self {
            field,
            op: field.default_op(),
            value: TextEdit::new(""),
        }
    }

    pub fn from_rule(rule: &SmartRule) -> Self {
        Self {
            field: rule.field,
            op: rule.op,
            value: TextEdit::new(&rule.value),
        }
    }

    pub fn to_rule(&self) -> SmartRule {
        SmartRule {
            field: self.field,
            op: self.op,
            value: if self.op.needs_value() {
                self.value.text.trim().to_string()
            } else {
                String::new()
            },
        }
    }
}

/// Modal editor state for creating or updating a [`SmartPlaylist`].
#[derive(Clone, Debug)]
pub struct SmartPlaylistEditor {
    /// `None` when creating a new smart playlist; `Some(id)` when editing an existing one.
    pub editing_id: Option<String>,
    pub name: TextEdit,
    pub description: TextEdit,
    pub match_mode: MatchMode,
    pub rules: Vec<SmartRuleDraft>,
    pub limit_enabled: bool,
    pub limit_max: TextEdit,
    pub limit_sort: SmartSort,
    pub limit_desc: bool,
    pub open_picker: Option<RulePicker>,
    pub error: Option<String>,
}

impl SmartPlaylistEditor {
    pub fn new_empty() -> Self {
        Self {
            editing_id: None,
            name: TextEdit::new(""),
            description: TextEdit::new(""),
            match_mode: MatchMode::All,
            rules: vec![SmartRuleDraft::new(RuleField::Genre)],
            limit_enabled: false,
            limit_max: TextEdit::new("100"),
            limit_sort: SmartSort::DateAdded,
            limit_desc: true,
            open_picker: None,
            error: None,
        }
    }

    pub fn from_playlist(sp: &SmartPlaylist) -> Self {
        let (limit_enabled, limit_max, limit_sort, limit_desc) = match &sp.limit {
            Some(lim) => (
                true,
                TextEdit::new(lim.max_tracks.to_string()),
                lim.sort_by,
                lim.descending,
            ),
            None => (false, TextEdit::new("100"), SmartSort::DateAdded, true),
        };
        Self {
            editing_id: Some(sp.id.clone()),
            name: TextEdit::new(&sp.name),
            description: TextEdit::new(&sp.description),
            match_mode: sp.match_mode,
            rules: sp.rules.iter().map(SmartRuleDraft::from_rule).collect(),
            limit_enabled,
            limit_max,
            limit_sort,
            limit_desc,
            open_picker: None,
            error: None,
        }
    }

    /// Converts the current draft into a [`SmartPlaylist`] for live preview or saving.
    pub fn to_smart_playlist(&self, id: String) -> SmartPlaylist {
        let limit = self.limit_enabled.then(|| {
            let max_tracks = self
                .limit_max
                .text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .unwrap_or(100);
            SmartLimit {
                max_tracks,
                sort_by: self.limit_sort,
                descending: self.limit_desc,
            }
        });
        SmartPlaylist {
            id,
            name: self.name.text.trim().to_string(),
            description: self.description.text.trim().to_string(),
            match_mode: self.match_mode,
            rules: self.rules.iter().map(SmartRuleDraft::to_rule).collect(),
            limit,
        }
    }
}

fn smart_playlist_uses_favorites(sp: &SmartPlaylist) -> bool {
    sp.rules.iter().any(|r| r.field == RuleField::Favorite)
}

impl Lyra {
    pub fn smart_playlist(&self, id: &str) -> Option<&SmartPlaylist> {
        self.smart_playlists.iter().find(|sp| sp.id == id)
    }

    pub(super) fn ensure_smart_playlist_sources(&mut self, id: &str) {
        self.load_library_songs();
        self.backfill_song_dates_from_albums();
        self.backfill_song_traits_from_albums();
        if let Some(sp) = self.smart_playlist(id).cloned() {
            self.ensure_favorites_for_smart_playlist(&sp);
        }
    }

    pub(super) fn ensure_favorites_for_smart_playlist(&mut self, sp: &SmartPlaylist) {
        if smart_playlist_uses_favorites(sp) && self.favorites.is_empty() {
            self.ensure_favorites_seeded();
        }
    }

    /// Evaluates `sp` against loaded library songs plus any session-favorited tracks in memory,
    /// using live [`crate::play_stats::PlayStats`] counts (including cross-ID catalog/library matches).
    pub fn evaluate_smart_playlist(&self, sp: &SmartPlaylist) -> Vec<Track> {
        let pool = self.smart_playlist_track_pool();
        let mut play_counts = self.play_stats.play_counts_snapshot();
        for tr in &pool {
            let id = tr.id.trim();
            if !id.is_empty() {
                let count = self.play_stats.play_count(tr);
                if count > 0 {
                    play_counts
                        .entry(id.to_string())
                        .and_modify(|existing| *existing = (*existing).max(count))
                        .or_insert(count);
                }
            }
        }
        let extra_favs: Vec<String> = if self.favorites.is_empty() {
            Vec::new()
        } else {
            pool.iter()
                .filter(|tr| {
                    let id = tr.id.trim();
                    !id.is_empty()
                        && !self.favorites.contains(id)
                        && tr
                            .cloud_id
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|cid| !cid.is_empty() && self.favorites.contains(cid))
                })
                .map(|tr| tr.id.trim().to_string())
                .collect()
        };
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if extra_favs.is_empty() {
            let ctx = EvalContext {
                favorites: &self.favorites,
                play_counts: &play_counts,
                now_unix,
            };
            sp.evaluate(&pool, &ctx)
        } else {
            let mut merged = self.favorites.clone();
            merged.extend(extra_favs);
            let ctx = EvalContext {
                favorites: &merged,
                play_counts: &play_counts,
                now_unix,
            };
            sp.evaluate(&pool, &ctx)
        }
    }

    fn smart_playlist_track_pool(&self) -> Vec<Track> {
        let mut pool = Vec::new();
        let mut seen = HashSet::new();
        if let Some(songs) = self.lib_songs.ready() {
            pool.reserve(songs.len());
            for tr in songs {
                if tr.id.is_empty() || seen.insert(tr.id.as_str()) {
                    pool.push(tr.clone());
                }
            }
        }
        // Include any tracks favorited during this session that may not yet be in `lib_songs`.
        if !self.favorites.is_empty() {
            let extras = self
                .now
                .iter()
                .chain(
                    self.playlists
                        .values()
                        .filter_map(Load::ready)
                        .flat_map(|pl| pl.tracks.iter()),
                )
                .chain(
                    self.albums
                        .values()
                        .filter_map(Load::ready)
                        .flat_map(|alb| alb.tracks.iter()),
                );
            for tr in extras {
                let is_fav = self.favorites.contains(tr.id.trim())
                    || tr
                        .cloud_id
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|cid| !cid.is_empty() && self.favorites.contains(cid));
                if !tr.id.is_empty() && is_fav && seen.insert(tr.id.as_str()) {
                    pool.push(tr.clone());
                }
            }
        }
        pool
    }

    // ── Editor lifecycle & mutations ────────────────────────────────────────

    pub fn open_new_smart_playlist_editor(&mut self) {
        self.menu = None;
        self.add_playlist = None;
        self.playlist_menu = None;
        self.new_playlist = None;
        self.fullscreen = false;
        self.load_library_songs();
        self.smart_playlist_editor = Some(SmartPlaylistEditor::new_empty());
    }

    pub fn open_edit_smart_playlist_editor(&mut self, id: &str) {
        let Some(sp) = self.smart_playlist(id).cloned() else {
            return;
        };
        self.menu = None;
        self.add_playlist = None;
        self.playlist_menu = None;
        self.new_playlist = None;
        self.fullscreen = false;
        self.load_library_songs();
        self.ensure_favorites_for_smart_playlist(&sp);
        self.smart_playlist_editor = Some(SmartPlaylistEditor::from_playlist(&sp));
    }

    pub fn close_smart_playlist_editor(&mut self) {
        self.smart_playlist_editor = None;
    }

    pub fn smart_editor_add_rule(&mut self) {
        if let Some(ed) = &mut self.smart_playlist_editor {
            ed.rules.push(SmartRuleDraft::new(RuleField::Title));
            ed.open_picker = None;
            ed.error = None;
        }
    }

    pub fn smart_editor_remove_rule(&mut self, idx: usize) {
        if let Some(ed) = &mut self.smart_playlist_editor
            && idx < ed.rules.len()
        {
            ed.rules.remove(idx);
            ed.open_picker = None;
            ed.error = None;
        }
    }

    pub fn smart_editor_set_field(&mut self, idx: usize, field: RuleField) {
        if let Some(ed) = &mut self.smart_playlist_editor
            && let Some(rule) = ed.rules.get_mut(idx)
        {
            rule.field = field;
            if !field.valid_ops().contains(&rule.op) {
                rule.op = field.default_op();
            }
            if field.is_boolean() {
                rule.value = TextEdit::new("");
            }
            ed.open_picker = None;
            ed.error = None;
        }
    }

    pub fn smart_editor_set_op(&mut self, idx: usize, op: RuleOp) {
        if let Some(ed) = &mut self.smart_playlist_editor
            && let Some(rule) = ed.rules.get_mut(idx)
        {
            if rule.field.valid_ops().contains(&op) {
                rule.op = op;
                if !op.needs_value() {
                    rule.value = TextEdit::new("");
                }
            }
            ed.open_picker = None;
            ed.error = None;
        }
    }

    pub fn smart_editor_set_match_mode(&mut self, mode: MatchMode) {
        if let Some(ed) = &mut self.smart_playlist_editor {
            ed.match_mode = mode;
            ed.open_picker = None;
        }
    }

    pub fn smart_editor_toggle_limit(&mut self) {
        if let Some(ed) = &mut self.smart_playlist_editor {
            ed.limit_enabled = !ed.limit_enabled;
            ed.open_picker = None;
            ed.error = None;
        }
    }

    pub fn smart_editor_set_sort(&mut self, sort: SmartSort, desc: bool) {
        if let Some(ed) = &mut self.smart_playlist_editor {
            ed.limit_sort = sort;
            ed.limit_desc = desc;
            ed.open_picker = None;
        }
    }

    pub fn smart_editor_toggle_picker(&mut self, picker: RulePicker) {
        if let Some(ed) = &mut self.smart_playlist_editor {
            ed.open_picker = if ed.open_picker == Some(picker) {
                None
            } else {
                Some(picker)
            };
        }
    }

    // ── CRUD, playback & export ─────────────────────────────────────────────

    pub fn save_smart_playlist_editor(&mut self) {
        let Some(ed) = self.smart_playlist_editor.as_mut() else {
            return;
        };
        let name = ed.name.text.trim().to_string();
        if name.is_empty() {
            ed.error = Some("Enter a smart playlist name.".into());
            return;
        }
        if ed.limit_enabled {
            let valid = ed
                .limit_max
                .text
                .trim()
                .parse::<usize>()
                .ok()
                .is_some_and(|n| n > 0);
            if !valid {
                ed.error = Some("Max songs must be a positive number.".into());
                return;
            }
        }
        let ed = self
            .smart_playlist_editor
            .take()
            .expect("editor verified above");
        let is_edit = ed.editing_id.is_some();
        let id = ed
            .editing_id
            .clone()
            .unwrap_or_else(|| self.next_smart_playlist_id(&name));
        let playlist = ed.to_smart_playlist(id.clone());

        if let Some(existing) = self.smart_playlists.iter_mut().find(|sp| sp.id == id) {
            *existing = playlist;
        } else {
            self.smart_playlists.push(playlist);
        }
        self.persist_smart_playlists();
        self.go(Page::SmartPlaylist(id));
        self.show_toast(if is_edit {
            format!("Updated \u{201c}{name}\u{201d}")
        } else {
            format!("Created \u{201c}{name}\u{201d}")
        });
    }

    pub fn delete_smart_playlist(&mut self, id: &str) {
        let Some(pos) = self.smart_playlists.iter().position(|sp| sp.id == id) else {
            return;
        };
        let removed = self.smart_playlists.remove(pos);
        self.persist_smart_playlists();
        self.back
            .retain(|p| !matches!(p, Page::SmartPlaylist(have) if have == id));
        self.fwd
            .retain(|p| !matches!(p, Page::SmartPlaylist(have) if have == id));
        if matches!(&self.page, Page::SmartPlaylist(have) if have == id) {
            self.page = self.back.pop().unwrap_or(Page::Home);
            let next = self.page.clone();
            self.ensure_page(&next);
        }
        self.show_toast(format!("Deleted \u{201c}{}\u{201d}", removed.name));
    }

    pub fn play_smart_playlist(&mut self, id: &str, start: Start) {
        let Some(sp) = self.smart_playlist(id).cloned() else {
            return;
        };
        self.ensure_favorites_for_smart_playlist(&sp);
        let tracks = self.evaluate_smart_playlist(&sp);
        if tracks.is_empty() {
            self.show_toast("No library songs match these rules.");
            return;
        }
        self.play_tracks(tracks, start);
    }

    /// Exports the currently evaluated tracks of smart playlist `id` to a real Apple Music
    /// library playlist, then reloads library playlists and confirms via toast.
    pub fn export_smart_playlist_to_apple(&mut self, id: &str) {
        let Some(sp) = self.smart_playlist(id).cloned() else {
            return;
        };
        self.ensure_favorites_for_smart_playlist(&sp);
        let tracks = self.evaluate_smart_playlist(&sp);
        if tracks.is_empty() {
            self.show_toast("No matching songs to export.");
            return;
        }
        let name = sp.name.clone();
        let desc = if sp.description.trim().is_empty() {
            Some(sp.summary())
        } else {
            Some(sp.description.clone())
        };
        let title = name.clone();
        let count = tracks.len();
        self.spawn(
            "export smart playlist",
            move |be| {
                be.catalog
                    .create_library_playlist(&name, desc.as_deref(), &tracks)
                    .map_err(|e| e.to_string())
            },
            move |s, res| {
                match res {
                    Ok(created) => {
                        s.playlists
                            .insert(created.id.clone(), Load::Ready(created.clone()));
                        s.session_playlists.retain(|p| p.id != created.id);
                        s.session_playlists.insert(0, created.clone());
                        if let Load::Ready(list) = &mut s.lib_playlists {
                            list.retain(|p| p.id != created.id);
                            list.insert(0, created);
                            s.playlist_order_cache.get_mut().clear();
                        }
                        s.lib_playlists = Load::Idle;
                        s.load_library_playlists();
                        let noun = if count == 1 { "song" } else { "songs" };
                        s.show_toast(format!(
                            "Saved \u{201c}{title}\u{201d} ({count} {noun}) to Apple Music"
                        ));
                    }
                    Err(err) => {
                        log::warn!("smart playlist export failed: {err}");
                        s.show_toast(format!("Could not export playlist: {err}"));
                    }
                }
                true
            },
        );
    }

    fn next_smart_playlist_id(&mut self, name: &str) -> String {
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug = slug
            .split('-')
            .filter(|part| !part.is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("-");
        let base = if slug.is_empty() {
            "smart-custom".to_string()
        } else {
            format!("smart-{slug}")
        };
        if !self.smart_playlists.iter().any(|sp| sp.id == base) {
            return base;
        }
        loop {
            self.smart_playlist_seq += 1;
            let candidate = format!("{base}-{}", self.smart_playlist_seq);
            if !self.smart_playlists.iter().any(|sp| sp.id == candidate) {
                return candidate;
            }
        }
    }

    fn persist_smart_playlists(&self) {
        if let Some(path) = &self.smart_playlist_path
            && let Err(err) = save_smart_playlists(path, &self.smart_playlists)
        {
            log::warn!("smart playlists: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;

    #[test]
    fn crud_playback_and_export_work_end_to_end() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();

        // Starter presets exist immediately.
        assert_eq!(app.smart_playlists.len(), 4);

        // Open editor, add rule, save, verify navigation and evaluation.
        app.open_new_smart_playlist_editor();
        assert!(app.lib_songs.ready().is_some());
        {
            let ed = app.smart_playlist_editor.as_mut().unwrap();
            ed.name = TextEdit::new("Electronic Hits");
            ed.rules[0].value = TextEdit::new("Electronic");
        }
        app.smart_editor_add_rule();
        app.smart_editor_set_field(1, RuleField::DolbyAtmos);
        app.smart_editor_set_op(1, RuleOp::IsTrue);
        app.smart_editor_toggle_limit();
        app.smart_editor_set_sort(SmartSort::Title, false);
        app.save_smart_playlist_editor();

        assert!(app.smart_playlist_editor.is_none());
        let Page::SmartPlaylist(id) = app.page.clone() else {
            panic!("expected Page::SmartPlaylist, got {:?}", app.page);
        };
        let sp = app.smart_playlist(&id).unwrap().clone();
        assert_eq!(sp.name, "Electronic Hits");
        let tracks = app.evaluate_smart_playlist(&sp);
        assert!(!tracks.is_empty());
        assert!(
            tracks
                .iter()
                .all(|t| t.genre.as_deref() == Some("Electronic") && t.traits.atmos)
        );

        // Playback queues evaluated playable tracks.
        let first_playable = tracks.iter().find(|t| t.playable()).unwrap().id.clone();
        app.play_smart_playlist(&id, Start::Play);
        assert_eq!(
            app.now.as_ref().map(|t| t.id.as_str()),
            Some(first_playable.as_str())
        );

        // Export creates a real library playlist and refreshes lib_playlists.
        let playlists_before = app.lib_playlists.ready().unwrap().len();
        app.export_smart_playlist_to_apple(&id);
        let playlists_after = app.lib_playlists.ready().unwrap();
        assert_eq!(playlists_after.len(), playlists_before + 1);
        assert!(playlists_after.iter().any(|p| p.title == "Electronic Hits"));

        // Deleting removes it and leaves the deleted page.
        app.delete_smart_playlist(&id);
        assert!(app.smart_playlist(&id).is_none());
        assert!(!matches!(&app.page, Page::SmartPlaylist(cur) if cur == &id));
    }

    #[test]
    fn blank_name_and_invalid_limit_keep_editor_open() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.open_new_smart_playlist_editor();
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_some());
        assert!(app.smart_playlist_editor.as_ref().unwrap().error.is_some());

        app.smart_playlist_editor.as_mut().unwrap().name = TextEdit::new("Valid");
        app.smart_editor_toggle_limit();
        app.smart_playlist_editor.as_mut().unwrap().limit_max = TextEdit::new("0");
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_some());
        assert!(app.smart_playlist_editor.as_ref().unwrap().error.is_some());
    }

    #[test]
    fn play_stats_sink_feeds_smart_playlist_play_count_rules() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.load_library_songs();

        let songs = app.lib_songs.ready().unwrap().clone();
        assert!(songs.len() >= 2);
        let played = songs[0].clone();

        let most_played = SmartPlaylist {
            id: "smart-played".into(),
            name: "Played At Least Once".into(),
            description: String::new(),
            match_mode: MatchMode::All,
            rules: vec![SmartRule {
                field: RuleField::PlayCount,
                op: RuleOp::GreaterThan,
                value: "0".into(),
            }],
            limit: Some(SmartLimit {
                max_tracks: 25,
                sort_by: SmartSort::PlayCount,
                descending: true,
            }),
        };

        assert!(app.evaluate_smart_playlist(&most_played).is_empty());

        app.play_stats.record_play(&played, 1_750_000_000);
        let matched = app.evaluate_smart_playlist(&most_played);
        assert!(
            matched.iter().any(|t| t.id == played.id),
            "SmartPlaylist PlayCount rule must reflect live PlayStats counts"
        );
    }

    #[test]
    fn favorite_songs_playlist_seeds_favorites_and_populates_smart_favorites() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use lyra_core::{
            Album, Artist, BrowseHome, Catalog, Genre, GenreDetail, Item, LibraryAdd, Lyrics,
            Playlist, RadioHome, SearchResults, Shelf,
        };

        struct FavTestCatalog {
            inner: lyra_core::mock::MockCatalog,
            fav_playlist: Playlist,
            library_songs: Vec<Track>,
            fav_fetches: AtomicUsize,
        }

        impl Catalog for FavTestCatalog {
            fn home(&self) -> lyra_core::Result<Vec<Shelf>> {
                self.inner.home()
            }
            fn browse(&self) -> lyra_core::Result<BrowseHome> {
                self.inner.browse()
            }
            fn genres(&self) -> lyra_core::Result<Vec<Genre>> {
                self.inner.genres()
            }
            fn genre(&self, id: &str) -> lyra_core::Result<GenreDetail> {
                self.inner.genre(id)
            }
            fn search(&self, q: &str) -> lyra_core::Result<SearchResults> {
                self.inner.search(q)
            }
            fn suggestions(&self, q: &str) -> lyra_core::Result<Vec<String>> {
                self.inner.suggestions(q)
            }
            fn add_to_library(&self, kind: LibraryAdd, id: &str) -> lyra_core::Result<()> {
                self.inner.add_to_library(kind, id)
            }
            fn image(&self, url: &str) -> lyra_core::Result<Vec<u8>> {
                self.inner.image(url)
            }
            fn album(&self, id: &str) -> lyra_core::Result<Album> {
                self.inner.album(id)
            }
            fn playlist(&self, id: &str) -> lyra_core::Result<Playlist> {
                if id == self.fav_playlist.id {
                    self.fav_fetches.fetch_add(1, Ordering::SeqCst);
                    return Ok(self.fav_playlist.clone());
                }
                self.inner.playlist(id)
            }
            fn artist(&self, id: &str) -> lyra_core::Result<Artist> {
                self.inner.artist(id)
            }
            fn lyrics(&self, track_id: &str) -> lyra_core::Result<Lyrics> {
                self.inner.lyrics(track_id)
            }
            fn library_playlists(&self) -> lyra_core::Result<Vec<Playlist>> {
                let mut list = self.inner.library_playlists()?;
                list.retain(|p| p.id != "pl-fav");
                // Header without embedded tracks, matching Apple's /v1/me/library/playlists.
                let mut header = self.fav_playlist.clone();
                header.tracks.clear();
                list.push(header);
                Ok(list)
            }
            fn library_albums(&self) -> lyra_core::Result<Vec<Album>> {
                self.inner.library_albums()
            }
            fn library_songs(&self, offset: usize) -> lyra_core::Result<Vec<Track>> {
                if offset == 0 && !self.library_songs.is_empty() {
                    return Ok(self.library_songs.clone());
                }
                self.inner.library_songs(offset)
            }
            fn recently_played(&self) -> lyra_core::Result<Vec<Item>> {
                self.inner.recently_played()
            }
            fn recently_added(&self) -> lyra_core::Result<Vec<Item>> {
                self.inner.recently_added()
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
            fn heavy_rotation(&self) -> lyra_core::Result<Vec<Item>> {
                self.inner.heavy_rotation()
            }
            fn radio(&self) -> lyra_core::Result<RadioHome> {
                self.inner.radio()
            }
        }

        // 1. Mock-shaped Favorite Songs playlist (`pl-fav`, "Favorite Songs") seeds favorites
        //    automatically when `lib_playlists` loads and guards against redundant fetches.
        let mock_cat = lyra_core::mock::MockCatalog::default();
        let mock_songs = mock_cat.library_songs(0).unwrap();
        let mock_fav_tracks = vec![mock_songs[0].clone(), mock_songs[1].clone()];
        let cat1 = Arc::new(FavTestCatalog {
            inner: mock_cat,
            fav_playlist: Playlist {
                id: "pl-fav".into(),
                title: "Favorite Songs".into(),
                is_library: true,
                in_library: true,
                tracks: mock_fav_tracks.clone(),
                ..Playlist::default()
            },
            library_songs: Vec::new(),
            fav_fetches: AtomicUsize::new(0),
        });
        let mut be1 = Backend::mock();
        be1.catalog = cat1.clone();
        let mut app1 = Lyra::new(be1, Saved::default());
        app1.sync = true;
        app1.load_library_songs();
        app1.load_library_playlists();

        assert_eq!(cat1.fav_fetches.load(Ordering::SeqCst), 1);
        assert!(app1.favorites.contains(&mock_fav_tracks[0].id));
        assert!(app1.favorites.contains(&mock_fav_tracks[1].id));

        // Calling again when already Load::Ready must not redundantly re-fetch.
        app1.maybe_load_favorite_songs_playlist();
        assert_eq!(cat1.fav_fetches.load(Ordering::SeqCst), 1);

        let sp = app1.smart_playlist("smart-favorites").unwrap().clone();
        let matched = app1.evaluate_smart_playlist(&sp);
        assert_eq!(matched.len(), 2);
        assert!(matched.iter().any(|t| t.id == mock_fav_tracks[0].id));
        assert!(matched.iter().any(|t| t.id == mock_fav_tracks[1].id));

        // 2. Live-shaped UK "Favourite Songs" playlist (`p.06aW...`) with catalog + cloud IDs
        //    is loaded on demand when opening `Page::SmartPlaylist("smart-favorites")`.
        let live_track_a = Track {
            id: "617154367".into(),
            cloud_id: Some("i.libFav1".into()),
            title: "Get Lucky".into(),
            artist: "Daft Punk".into(),
            in_library: true,
            ..Track::default()
        };
        let live_track_b = Track {
            id: "617154368".into(),
            cloud_id: Some("i.libFav2".into()),
            title: "Instant Crush".into(),
            artist: "Daft Punk".into(),
            in_library: true,
            ..Track::default()
        };
        let unfav_track = Track {
            id: "617154369".into(),
            title: "Touch".into(),
            artist: "Daft Punk".into(),
            in_library: true,
            ..Track::default()
        };
        let cat2 = Arc::new(FavTestCatalog {
            inner: lyra_core::mock::MockCatalog::default(),
            fav_playlist: Playlist {
                id: "p.06aW3b8".into(),
                title: "Favourite Songs".into(),
                is_library: true,
                in_library: true,
                tracks: vec![live_track_a.clone(), live_track_b.clone()],
                ..Playlist::default()
            },
            library_songs: vec![
                live_track_a.clone(),
                live_track_b.clone(),
                unfav_track.clone(),
            ],
            fav_fetches: AtomicUsize::new(0),
        });
        let mut be2 = Backend::mock();
        be2.catalog = cat2.clone();
        let mut app2 = Lyra::new(be2, Saved::default());
        app2.sync = true;
        // Pre-populate startup snapshot header in lib_playlists (no tracks yet).
        app2.lib_playlists = Load::Ready(vec![Playlist {
            id: "p.06aW3b8".into(),
            title: "Favourite Songs".into(),
            is_library: true,
            in_library: true,
            ..Playlist::default()
        }]);
        assert!(app2.favorites.is_empty());

        app2.go(Page::SmartPlaylist("smart-favorites".into()));
        assert_eq!(cat2.fav_fetches.load(Ordering::SeqCst), 1);
        assert!(app2.favorites.contains("617154367"));
        assert!(app2.favorites.contains("i.libFav1"));
        assert!(app2.favorites.contains("617154368"));
        assert!(app2.favorites.contains("i.libFav2"));

        let sp2 = app2.smart_playlist("smart-favorites").unwrap().clone();
        let matched2 = app2.evaluate_smart_playlist(&sp2);
        assert_eq!(matched2.len(), 2);
        assert!(matched2.iter().any(|t| t.id == "617154367"));
        assert!(matched2.iter().any(|t| t.id == "617154368"));
        assert!(!matched2.iter().any(|t| t.id == "617154369"));

        // 3. `p.favorites` ID also seeds favorites even with a localized title.
        let mut app3 = Lyra::new(Backend::mock(), Saved::default());
        app3.sync = true;
        app3.seed_favorites_from_playlist(&Playlist {
            id: "p.favorites".into(),
            title: "Canciones favoritas".into(),
            is_library: true,
            tracks: vec![Track {
                id: "999111".into(),
                cloud_id: Some("i.esFav".into()),
                ..Track::default()
            }],
            ..Playlist::default()
        });
        assert!(app3.favorites.contains("999111"));
        assert!(app3.favorites.contains("i.esFav"));
    }
}
