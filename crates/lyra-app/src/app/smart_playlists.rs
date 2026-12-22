//! App state, rule-builder editor mutations, evaluation, playback, and Apple Music export
//! for Smart Playlists.

use std::collections::{HashSet, VecDeque};

use lyra_core::Track;
use rune::TextEdit;

use super::{Load, Lyra, Page};
use crate::queue::Start;
use crate::smart_playlist::{
    EvalContext, MatchMode, RuleField, RuleOp, SmartLimit, SmartPlaylist, SmartRule, SmartSort,
    save_smart_playlists,
};

const EVAL_CACHE_CAP: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SmartEvalKey {
    playlist: SmartPlaylist,
    lib_ptr: usize,
    lib_len: usize,
    lib_first_id: String,
    lib_mid_id: String,
    lib_last_id: String,
    lib_gen: u64,
    library_epoch: u64,
    play_stats_rev: u64,
    favorites: Option<Vec<String>>,
    extra_sig: (Option<String>, usize, usize),
    now_bucket: u64,
}

#[derive(Clone, Debug)]
enum SmartEvalSlot {
    Library(usize),
    Extra(Box<Track>),
}

#[derive(Default)]
pub(crate) struct SmartPlaylistEvalCache {
    entries: VecDeque<(SmartEvalKey, Vec<SmartEvalSlot>)>,
    #[cfg(test)]
    pub hits: u64,
    #[cfg(test)]
    pub misses: u64,
}

impl SmartPlaylistEvalCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn get(&mut self, key: &SmartEvalKey) -> Option<&[SmartEvalSlot]> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        #[cfg(test)]
        {
            self.hits += 1;
        }
        if pos + 1 < self.entries.len()
            && let Some(item) = self.entries.remove(pos)
        {
            self.entries.push_back(item);
        }
        self.entries.back().map(|(_, slots)| slots.as_slice())
    }

    fn insert(&mut self, key: SmartEvalKey, slots: Vec<SmartEvalSlot>) {
        #[cfg(test)]
        {
            self.misses += 1;
        }
        self.entries.retain(|(k, _)| k != &key);
        if self.entries.len() >= EVAL_CACHE_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back((key, slots));
    }
}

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
    pub validation_error: Option<String>,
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
            validation_error: None,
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
            validation_error: None,
        }
    }

    /// Validates every draft rule before saving. Returns `Some(message)` on the first invalid rule.
    pub fn validate_rules(&self) -> Option<String> {
        for (idx, draft) in self.rules.iter().enumerate() {
            let rule = draft.to_rule();
            if let Some(msg) = rule.validate() {
                return Some(format!("Rule {}: {msg}", idx + 1));
            }
        }
        None
    }

    fn set_error(&mut self, msg: String) {
        self.error = Some(msg.clone());
        self.validation_error = Some(msg);
    }

    fn clear_error(&mut self) {
        self.error = None;
        self.validation_error = None;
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

fn smart_playlist_uses_date_added(sp: &SmartPlaylist) -> bool {
    sp.rules.iter().any(|r| r.field == RuleField::DateAddedDays)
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

    fn smart_eval_cache_key(&self, sp: &SmartPlaylist, now_unix: u64) -> SmartEvalKey {
        let songs = self.lib_songs.ready().map_or(&[][..], Vec::as_slice);
        let uses_fav = smart_playlist_uses_favorites(sp);
        let favorites = uses_fav.then(|| {
            let mut list: Vec<String> = self.favorites.iter().cloned().collect();
            list.sort_unstable();
            list
        });
        let extra_sig = if uses_fav && !self.favorites.is_empty() {
            let pl_tracks: usize = self
                .playlists
                .values()
                .filter_map(Load::ready)
                .map(|p| p.tracks.len())
                .sum();
            let alb_tracks: usize = self
                .albums
                .values()
                .filter_map(Load::ready)
                .map(|a| a.tracks.len())
                .sum();
            (
                self.now.as_ref().map(|t| t.id.clone()),
                pl_tracks,
                alb_tracks,
            )
        } else {
            (None, 0, 0)
        };
        let now_bucket = if smart_playlist_uses_date_added(sp) {
            now_unix / 60
        } else {
            0
        };
        SmartEvalKey {
            playlist: sp.clone(),
            lib_ptr: songs.as_ptr() as usize,
            lib_len: songs.len(),
            lib_first_id: songs.first().map_or_else(String::new, |t| t.id.clone()),
            lib_mid_id: songs
                .get(songs.len() / 2)
                .map_or_else(String::new, |t| t.id.clone()),
            lib_last_id: songs.last().map_or_else(String::new, |t| t.id.clone()),
            lib_gen: self.lib_view_cache.borrow().generation(),
            library_epoch: self.library_epoch,
            play_stats_rev: self.play_stats.revision(),
            favorites,
            extra_sig,
            now_bucket,
        }
    }

    /// Evaluates `sp` against loaded library songs plus any session-favorited tracks in memory,
    /// using live [`crate::play_stats::PlayStats`] counts (including cross-ID catalog/library matches).
    /// Results are cached by `(playlist definition, library revision, play_stats revision, favorites)`
    /// so UI rebuilds do not re-scan the entire library every frame.
    pub fn evaluate_smart_playlist(&self, sp: &SmartPlaylist) -> Vec<Track> {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = self.smart_eval_cache_key(sp, now_unix);
        let songs = self.lib_songs.ready().map_or(&[][..], Vec::as_slice);
        if let Some(slots) = self.smart_playlist_cache.borrow_mut().get(&key) {
            return slots
                .iter()
                .filter_map(|slot| match slot {
                    SmartEvalSlot::Library(idx) => songs.get(*idx).cloned(),
                    SmartEvalSlot::Extra(track) => Some((**track).clone()),
                })
                .collect();
        }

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
        let evaluated = if extra_favs.is_empty() {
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
        };

        let mut lib_index_by_id: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(songs.len());
        for (i, tr) in songs.iter().enumerate() {
            if !tr.id.is_empty() {
                lib_index_by_id.entry(tr.id.as_str()).or_insert(i);
            }
        }
        let slots: Vec<SmartEvalSlot> = evaluated
            .iter()
            .map(|tr| {
                if !tr.id.is_empty()
                    && let Some(&idx) = lib_index_by_id.get(tr.id.as_str())
                {
                    SmartEvalSlot::Library(idx)
                } else {
                    SmartEvalSlot::Extra(Box::new(tr.clone()))
                }
            })
            .collect();
        self.smart_playlist_cache.borrow_mut().insert(key, slots);
        evaluated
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
            ed.clear_error();
        }
    }

    pub fn smart_editor_remove_rule(&mut self, idx: usize) {
        if let Some(ed) = &mut self.smart_playlist_editor
            && idx < ed.rules.len()
        {
            ed.rules.remove(idx);
            ed.open_picker = None;
            ed.clear_error();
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
            ed.clear_error();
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
            ed.clear_error();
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
            ed.clear_error();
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
            ed.set_error("Enter a smart playlist name.".into());
            return;
        }
        if let Some(rule_err) = ed.validate_rules() {
            ed.set_error(rule_err);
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
                ed.set_error("Max songs must be a positive number.".into());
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
        self.smart_playlist_cache.get_mut().clear();
        match self.persist_smart_playlists() {
            Ok(()) => {
                self.go(Page::SmartPlaylist(id));
                self.show_toast(if is_edit {
                    format!("Updated \u{201c}{name}\u{201d}")
                } else {
                    format!("Created \u{201c}{name}\u{201d}")
                });
            }
            Err(err) => {
                log::warn!("smart playlists: {err}");
                self.go(Page::SmartPlaylist(id));
                self.show_error_toast(format!("Couldn't save \u{201c}{name}\u{201d}: {err}"));
            }
        }
    }

    pub fn delete_smart_playlist(&mut self, id: &str) {
        let Some(pos) = self.smart_playlists.iter().position(|sp| sp.id == id) else {
            return;
        };
        let removed = self.smart_playlists.remove(pos);
        self.last_deleted_smart_playlist = Some((pos, removed.clone()));
        self.smart_playlist_cache.get_mut().clear();
        let save_res = self.persist_smart_playlists();
        self.back
            .retain(|p| !matches!(p, Page::SmartPlaylist(have) if have == id));
        self.fwd
            .retain(|p| !matches!(p, Page::SmartPlaylist(have) if have == id));
        if matches!(&self.page, Page::SmartPlaylist(have) if have == id) {
            self.page = self.back.pop().unwrap_or(Page::Home);
            let next = self.page.clone();
            self.ensure_page(&next);
        }
        match save_res {
            Ok(()) => self.show_undo_toast(
                format!("Deleted \u{201c}{}\u{201d}", removed.name),
                super::ToastAction::UndoDeleteSmartPlaylist,
            ),
            Err(err) => {
                log::warn!("smart playlists: {err}");
                self.show_error_toast(format!(
                    "Deleted \u{201c}{}\u{201d}, but couldn't save changes: {err}",
                    removed.name
                ));
            }
        }
    }

    /// Restores the most recently deleted Smart Playlist at its original index.
    pub fn undo_delete_smart_playlist(&mut self) -> bool {
        let Some((pos, sp)) = self.last_deleted_smart_playlist.take() else {
            return false;
        };
        if self
            .smart_playlists
            .iter()
            .any(|existing| existing.id == sp.id)
        {
            return false;
        }
        let idx = pos.min(self.smart_playlists.len());
        let id = sp.id.clone();
        let name = sp.name.clone();
        self.smart_playlists.insert(idx, sp);
        self.smart_playlist_cache.get_mut().clear();
        match self.persist_smart_playlists() {
            Ok(()) => self.show_toast(format!("Restored \u{201c}{name}\u{201d}")),
            Err(err) => {
                log::warn!("smart playlists: {err}");
                self.show_error_toast(format!(
                    "Restored \u{201c}{name}\u{201d}, but couldn't save changes: {err}"
                ));
            }
        }
        self.go(Page::SmartPlaylist(id));
        true
    }

    pub fn play_smart_playlist(&mut self, id: &str, start: Start) {
        let Some(sp) = self.smart_playlist(id).cloned() else {
            return;
        };
        self.ensure_favorites_for_smart_playlist(&sp);
        let tracks = self.evaluate_smart_playlist(&sp);
        if tracks.is_empty() {
            self.show_info_toast("No library songs match these rules.");
            return;
        }
        self.play_tracks(tracks, start);
    }

    /// Exports the currently evaluated tracks of smart playlist `id` to a real Apple Music
    /// library playlist (chunked in batches of `<= 100` tracks), guarding against concurrent
    /// double-click exports and validating a non-empty returned playlist ID.
    pub fn export_smart_playlist_to_apple(&mut self, id: &str) {
        if self.export_busy {
            return;
        }
        if self.offline_mode {
            self.show_error_toast("Turn off Offline Mode to export playlists to Apple Music.");
            return;
        }
        let Some(sp) = self.smart_playlist(id).cloned() else {
            return;
        };
        self.ensure_favorites_for_smart_playlist(&sp);
        let tracks = self.evaluate_smart_playlist(&sp);
        if tracks.is_empty() {
            self.show_info_toast("No matching songs to export.");
            return;
        }
        if !self.can_spawn() {
            self.show_error_toast("Could not export playlist right now.");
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
        self.export_busy = true;
        self.spawn(
            "export smart playlist",
            move |be| {
                super::duplicates::create_library_playlist_chunked(
                    be,
                    &name,
                    desc.as_deref(),
                    &tracks,
                )
            },
            move |s, res| {
                s.export_busy = false;
                match res {
                    Ok(created) => {
                        if created.id.trim().is_empty() {
                            s.show_error_toast("Could not export playlist: missing playlist id.");
                            return true;
                        }
                        s.playlists
                            .insert(created.id.clone(), Load::Ready(created.clone()));
                        s.session_playlists.retain(|p| p.id != created.id);
                        s.session_playlists.insert(0, created.clone());
                        if let Load::Ready(list) = &mut s.lib_playlists {
                            list.retain(|p| p.id != created.id);
                            list.insert(0, created);
                            s.playlist_order_cache.get_mut().clear();
                        }
                        s.library_epoch = s.library_epoch.wrapping_add(1);
                        s.startup.force_refresh = true;
                        s.load_library_playlists();
                        s.startup.force_refresh = false;
                        let noun = if count == 1 { "song" } else { "songs" };
                        s.show_toast(format!(
                            "Saved \u{201c}{title}\u{201d} ({count} {noun}) to Apple Music"
                        ));
                    }
                    Err(err) => {
                        s.note_session_text(&err);
                        log::warn!("smart playlist export failed: {err}");
                        s.show_error_toast(format!("Could not export playlist: {err}"));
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

    fn persist_smart_playlists(&self) -> Result<(), String> {
        if let Some(path) = &self.smart_playlist_path {
            save_smart_playlists(path, &self.smart_playlists)
        } else {
            Ok(())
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
        app.smart_playlist_editor.as_mut().unwrap().rules[0].value = TextEdit::new("Pop");
        app.smart_editor_toggle_limit();
        app.smart_playlist_editor.as_mut().unwrap().limit_max = TextEdit::new("0");
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_some());
        assert!(app.smart_playlist_editor.as_ref().unwrap().error.is_some());
    }

    #[test]
    fn blank_rule_validation_double_export_guard_delete_undo_and_eval_cache() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.load_library_songs();

        // 1. Blank text rule and invalid numeric rule keep editor open with validation_error.
        app.open_new_smart_playlist_editor();
        app.smart_playlist_editor.as_mut().unwrap().name = TextEdit::new("Strict");
        // Rule 0 is Genre with blank value -> rejected!
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_some());
        assert!(
            app.smart_playlist_editor
                .as_ref()
                .unwrap()
                .validation_error
                .is_some()
        );

        app.smart_editor_set_field(0, RuleField::ReleaseYear);
        app.smart_playlist_editor.as_mut().unwrap().rules[0].value = TextEdit::new("not-a-year");
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_some());
        assert!(
            app.smart_playlist_editor
                .as_ref()
                .unwrap()
                .validation_error
                .is_some()
        );

        // Fix rule and save cleanly.
        app.smart_playlist_editor.as_mut().unwrap().rules[0].value = TextEdit::new("2020");
        app.save_smart_playlist_editor();
        assert!(app.smart_playlist_editor.is_none());
        let Page::SmartPlaylist(id) = app.page.clone() else {
            panic!("expected SmartPlaylist page");
        };

        // 2. Delete and Undo restores at original position.
        let pos_before = app
            .smart_playlists
            .iter()
            .position(|sp| sp.id == id)
            .unwrap();
        app.delete_smart_playlist(&id);
        assert!(app.smart_playlist(&id).is_none());
        assert!(app.last_deleted_smart_playlist.is_some());
        assert!(app.undo_delete_smart_playlist());
        assert_eq!(
            app.smart_playlists.iter().position(|sp| sp.id == id),
            Some(pos_before)
        );
        assert!(app.last_deleted_smart_playlist.is_none());

        // 3. Double-export guard blocks overlapping exports while export_busy is true.
        app.sync = false;
        app.defer_spawns = true;
        app.export_smart_playlist_to_apple("smart-atmos");
        assert!(app.export_busy);
        assert_eq!(app.deferred_spawns.len(), 1);
        app.export_smart_playlist_to_apple("smart-atmos");
        assert_eq!(
            app.deferred_spawns.len(),
            1,
            "second export click while busy must be ignored"
        );
        let cb = app.deferred_spawns.remove(0);
        cb(&mut app);
        assert!(!app.export_busy);

        // 4. Persistence failure does NOT show "Created" toast.
        app.sync = true;
        app.defer_spawns = false;
        let dir = tempfile::tempdir().unwrap();
        // Point smart_playlist_path to a directory path so rename/save fails.
        app.smart_playlist_path = Some(dir.path().to_path_buf());
        app.open_new_smart_playlist_editor();
        {
            let ed = app.smart_playlist_editor.as_mut().unwrap();
            ed.name = TextEdit::new("Unwritable");
            ed.rules[0].value = TextEdit::new("Pop");
        }
        app.save_smart_playlist_editor();
        assert_eq!(
            app.toast.as_ref().map(|t| t.kind),
            Some(crate::app::ToastKind::Error)
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|t| !t.text.starts_with("Created")),
            "failed persist must not show Created toast"
        );

        // 5. Evaluation cache hits on repeated frames and invalidates on play_stats change.
        app.smart_playlist_cache.get_mut().clear();
        let sp = app.smart_playlist("smart-atmos").unwrap().clone();
        let first = app.evaluate_smart_playlist(&sp);
        let misses_1 = app.smart_playlist_cache.borrow().misses;
        let hits_1 = app.smart_playlist_cache.borrow().hits;
        let second = app.evaluate_smart_playlist(&sp);
        assert_eq!(first, second);
        assert_eq!(app.smart_playlist_cache.borrow().misses, misses_1);
        assert_eq!(app.smart_playlist_cache.borrow().hits, hits_1 + 1);

        let song0 = app.lib_songs.ready().unwrap()[0].clone();
        app.play_stats.record_play(&song0, 1_750_000_000);
        let _ = app.evaluate_smart_playlist(&sp);
        assert_eq!(
            app.smart_playlist_cache.borrow().misses,
            misses_1 + 1,
            "play_stats mutation must invalidate Smart Playlist eval cache"
        );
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
