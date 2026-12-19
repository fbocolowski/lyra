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

impl Lyra {
    pub fn smart_playlist(&self, id: &str) -> Option<&SmartPlaylist> {
        self.smart_playlists.iter().find(|sp| sp.id == id)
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
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ctx = EvalContext {
            favorites: &self.favorites,
            play_counts: &play_counts,
            now_unix,
        };
        sp.evaluate(&pool, &ctx)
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
                if !tr.id.is_empty()
                    && self.favorites.contains(tr.id.trim())
                    && seen.insert(tr.id.as_str())
                {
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
}
