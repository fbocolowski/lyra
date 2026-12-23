//! Search queries, instant local + async catalog suggestions, keyboard navigation,
//! in-memory query caching, and instant local library search.

use lyra_core::{Item, SearchResults, SearchSuggestions};
use rune::{Key, KeyEvent, TextEdit, Tx};

use super::{Load, Lyra, Page};
use crate::queue::Start;
use crate::recommend::{RECENT_SEARCH_LIMIT, remember_recent_search};
use crate::search::{
    LibraryHit, LibrarySearchIndex, LibrarySearchResults, LocalSearchSources, SearchFilter,
    SearchScope, blend_suggestions, library_quick_hits_indexed, local_suggestions_indexed,
    normalize_query, refine_catalog_results, search_library_indexed,
};

const SEARCH_CACHE_CAP: usize = 32;
const SUGGEST_CACHE_CAP: usize = 48;
const MAX_VISIBLE_SUGGESTION_TERMS: usize = 5;
const MAX_VISIBLE_SUGGESTION_HITS: usize = 6;

/// Exact-symbol-preserving cache key so queries like `"÷"`, `"+"`, `"="`, `"C++"`, and `"C"`
/// never collide inside `search_cache` or `suggest_cache`.
fn cache_key(query: &str) -> String {
    query.trim().to_lowercase()
}

type LibraryIndexKey = (u64, usize, usize, usize, usize, usize, usize, usize, usize);
type LibraryQueryKey = (String, LibraryIndexKey, u64, usize, usize, u64, usize);

#[derive(Default)]
pub(super) struct SearchEvalCache {
    index_key: Option<LibraryIndexKey>,
    index: LibrarySearchIndex,
    library_results: Option<(LibraryQueryKey, LibrarySearchResults)>,
    quick_hits: Option<(LibraryQueryKey, Vec<LibraryHit>)>,
    local_suggest: Option<(LibraryQueryKey, Vec<String>, SearchSuggestions)>,
}

/// Newest query first. Blank input is ignored. A repeat moves to the front.
fn remember_search(recent: &mut Vec<String>, query: &str) -> bool {
    remember_recent_search(recent, query, RECENT_SEARCH_LIMIT)
}

fn cache_get<T: Clone>(cache: &std::collections::VecDeque<(String, T)>, key: &str) -> Option<T> {
    cache
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

fn cache_put<T>(
    cache: &mut std::collections::VecDeque<(String, T)>,
    cap: usize,
    key: String,
    val: T,
) {
    cache.retain(|(k, _)| k != &key);
    cache.push_back((key, val));
    while cache.len() > cap {
        cache.pop_front();
    }
}

/// If `candidate` starts with `typed` case-insensitively on valid UTF-8 character boundaries
/// and has at least one non-whitespace character remaining, returns the remaining suffix slice
/// of `candidate`. Walks characters in lockstep so multi-byte Unicode case folds never panic.
fn case_insensitive_suffix<'a>(typed: &str, candidate: &'a str) -> Option<&'a str> {
    if typed.is_empty() {
        return None;
    }
    let mut cand_chars = candidate.char_indices();
    for tc in typed.chars() {
        let (_, cc) = cand_chars.next()?;
        if !tc.to_lowercase().eq(cc.to_lowercase()) {
            return None;
        }
    }
    let (next_byte, _) = cand_chars.next()?;
    let suffix = &candidate[next_byte..];
    (!suffix.trim().is_empty()).then_some(suffix)
}

impl Lyra {
    // ── Search ──────────────────────────────────────────────────────────────

    pub(crate) fn local_search_sources(&self) -> LocalSearchSources<'_> {
        LocalSearchSources {
            songs: self.lib_songs.ready().map_or(&[], Vec::as_slice),
            albums: self.lib_albums.ready().map_or(&[], Vec::as_slice),
            artists: self.lib_artists.ready().map_or(&[], Vec::as_slice),
            playlists: self.lib_playlists.ready().map_or(&[], Vec::as_slice),
            smart_playlists: &self.smart_playlists,
            recent_searches: &self.recent_searches,
            favorites: &self.favorites,
        }
    }

    fn library_index_key(&self, sources: &LocalSearchSources<'_>) -> LibraryIndexKey {
        (
            self.library_epoch,
            sources.songs.as_ptr() as usize,
            sources.songs.len(),
            sources.albums.as_ptr() as usize,
            sources.albums.len(),
            sources.artists.as_ptr() as usize,
            sources.artists.len(),
            sources.playlists.as_ptr() as usize,
            sources.playlists.len(),
        )
    }

    fn library_query_key(&self, query: &str, index_key: LibraryIndexKey) -> LibraryQueryKey {
        let fav_gen_sum: u64 = self.favorite_gen.values().copied().sum();
        (
            cache_key(query),
            index_key,
            self.smart_playlist_seq,
            self.smart_playlists.len(),
            self.favorites.len(),
            fav_gen_sum,
            self.recommender.recent_plays().len(),
        )
    }

    fn ensure_search_index<'a>(
        cache: &'a mut SearchEvalCache,
        index_key: LibraryIndexKey,
        sources: &LocalSearchSources<'_>,
    ) -> &'a LibrarySearchIndex {
        if cache.index_key != Some(index_key) {
            cache.index = LibrarySearchIndex::build(sources);
            cache.index_key = Some(index_key);
            cache.library_results = None;
            cache.quick_hits = None;
            cache.local_suggest = None;
        }
        &cache.index
    }

    fn local_search_suggestions(&self, query: &str) -> SearchSuggestions {
        let sources = self.local_search_sources();
        let index_key = self.library_index_key(&sources);
        let qkey = self.library_query_key(query, index_key);
        let mut cache = self.search_eval_cache.borrow_mut();
        if let Some((ref k, ref recent, ref cached)) = cache.local_suggest
            && *k == qkey
            && *recent == self.recent_searches
        {
            return cached.clone();
        }
        let result = {
            let index = Self::ensure_search_index(&mut cache, index_key, &sources);
            local_suggestions_indexed(query, &sources, index, &self.recommender)
        };
        cache.local_suggest = Some((qkey, self.recent_searches.clone(), result.clone()));
        result
    }

    /// Instant zero-network search over all loaded library songs, albums, artists, playlists,
    /// and smart playlists (memoized per query + library state so redraws are O(1)).
    pub fn library_search_results(&self, query: &str) -> LibrarySearchResults {
        let sources = self.local_search_sources();
        let index_key = self.library_index_key(&sources);
        let qkey = self.library_query_key(query, index_key);
        let mut cache = self.search_eval_cache.borrow_mut();
        if let Some((ref k, ref cached)) = cache.library_results
            && *k == qkey
        {
            return cached.clone();
        }
        let result = {
            let index = Self::ensure_search_index(&mut cache, index_key, &sources);
            search_library_indexed(query, &sources, index, &self.recommender)
        };
        cache.library_results = Some((qkey, result.clone()));
        result
    }

    /// High-signal library matches surfaced in the "In Your Library" shelf during Apple Music
    /// catalog search (memoized per query + library state so redraws are O(1)).
    pub fn library_quick_hits(&self, query: &str) -> Vec<LibraryHit> {
        let sources = self.local_search_sources();
        let index_key = self.library_index_key(&sources);
        let qkey = self.library_query_key(query, index_key);
        let mut cache = self.search_eval_cache.borrow_mut();
        if let Some((ref k, ref cached)) = cache.quick_hits
            && *k == qkey
        {
            return cached.clone();
        }
        let result = {
            let index = Self::ensure_search_index(&mut cache, index_key, &sources);
            library_quick_hits_indexed(query, &sources, index, &self.recommender)
        };
        cache.quick_hits = Some((qkey, result.clone()));
        result
    }

    /// Visible suggestion terms (up to 5, never echoing the exact typed query).
    pub fn visible_suggestion_terms(&self) -> Vec<&str> {
        let current = normalize_query(&self.query.text);
        self.suggestions
            .terms
            .iter()
            .map(String::as_str)
            .filter(|term| normalize_query(term) != current)
            .take(MAX_VISIBLE_SUGGESTION_TERMS)
            .collect()
    }

    /// Visible suggestion top hits (up to 6).
    pub fn visible_suggestion_hits(&self) -> &[Item] {
        let n = self.suggestions.top.len().min(MAX_VISIBLE_SUGGESTION_HITS);
        &self.suggestions.top[..n]
    }

    /// Total interactive rows in the suggestions dialog (terms followed by top hits).
    pub fn visible_suggestion_count(&self) -> usize {
        self.visible_suggestion_terms().len() + self.visible_suggestion_hits().len()
    }

    /// True when the optional floating suggestions dialog is enabled in Settings, has at least
    /// one row to show, and has not been dismissed for the current query.
    pub fn suggestions_visible(&self) -> bool {
        self.search_suggestions_popup
            && !self.suggestions_dismissed
            && !self.query.text.trim().is_empty()
            && self.visible_suggestion_count() > 0
    }

    /// Toggles the optional floating suggestions dialog in Settings and saves preferences.
    pub fn toggle_search_suggestions_popup(&mut self) {
        self.search_suggestions_popup = !self.search_suggestions_popup;
        self.suggestion_cursor = None;
        self.suggestions_dismissed = false;
        if self.search_suggestions_popup {
            let arts: Vec<_> = self
                .suggestions
                .top
                .iter()
                .filter_map(|item| item.artwork().cloned())
                .collect();
            for art in &arts {
                self.want_art(Some(art), crate::art::SMALL);
            }
        }
        self.save_soon();
    }

    /// Best inline Tab-complete candidate `(ghost_suffix, full_completion)` for the current
    /// search input, when focused with the caret at the end of a non-empty query.
    pub fn inline_completion(&self) -> Option<(String, String)> {
        if !self.search_focused || self.suggestions_dismissed {
            return None;
        }
        let raw = self.query.text.as_str();
        if raw.trim().is_empty()
            || self.query.anchor != self.query.focus
            || self.query.focus != raw.len()
            || self.query.is_composing()
        {
            return None;
        }

        // Candidate priority:
        // 1. Highlighted term in the open popup (when enabled & navigated with Up/Down)
        // 2. Blended suggestion terms (local strong matches, recent searches, Apple terms)
        // 3. Top suggestion hit titles (artists, albums, songs, playlists, stations)
        // 4. Currently displayed catalog Top result title (immediate fallback if loaded first)
        let terms = self.visible_suggestion_terms();
        if self.search_suggestions_popup
            && let Some(idx) = self.suggestion_cursor
            && let Some(&term) = terms.get(idx)
            && let Some(suffix) = case_insensitive_suffix(raw, term)
        {
            return Some((suffix.to_string(), term.to_string()));
        }

        for &term in &terms {
            if let Some(suffix) = case_insensitive_suffix(raw, term) {
                return Some((suffix.to_string(), term.to_string()));
            }
        }
        for item in self.visible_suggestion_hits() {
            let title = item.title();
            if let Some(suffix) = case_insensitive_suffix(raw, title) {
                return Some((suffix.to_string(), title.to_string()));
            }
        }
        if let Load::Ready(res) = &self.results
            && self.results_for.eq_ignore_ascii_case(raw.trim())
            && let Some(first) = res.top.first()
            && let Some(suffix) = case_insensitive_suffix(raw, first.title())
        {
            return Some((suffix.to_string(), first.title().to_string()));
        }
        None
    }

    /// Ghost-text suffix displayed after the caret inside the focused search box, if any.
    pub fn inline_completion_suffix(&self) -> Option<String> {
        self.inline_completion().map(|(suffix, _)| suffix)
    }

    /// Accepts the active inline Tab-complete suggestion into the search field while keeping
    /// focus so the user can keep typing or press Enter.
    pub fn accept_inline_completion(&mut self) -> bool {
        let Some((_, full)) = self.inline_completion() else {
            return false;
        };
        let was_focused = self.query.focused;
        self.query = TextEdit::new(&full);
        self.query.focused = was_focused;
        self.query.set_caret(full.len());
        self.on_query_changed();
        true
    }

    /// Key-preview handler attached directly to the search input box so Tab (and Right at
    /// end-of-line) accept inline ghost completions even when the suggestions dialog is off.
    pub fn on_search_input_key(&mut self, e: &KeyEvent, _tx: &mut Tx) -> bool {
        if !self.search_focused || e.mods.ctrl || e.mods.cmd || e.mods.alt || e.mods.shift {
            return false;
        }
        match &e.key {
            Key::Tab => self.accept_inline_completion(),
            Key::Right
                if self.query.anchor == self.query.focus
                    && self.query.focus == self.query.text.len() =>
            {
                self.accept_inline_completion()
            }
            _ => false,
        }
    }

    pub fn dismiss_suggestions(&mut self) {
        self.suggestions_dismissed = true;
        self.suggestion_cursor = None;
    }

    /// Handles focus gain/loss on the search text input without prematurely discarding clicks
    /// on suggestion rows (which preserve input focus on pointer down).
    pub fn on_search_focus_change(&mut self, focused: bool) {
        self.search_focused = focused;
        self.suggestion_cursor = None;
        if focused {
            let q = self.query.text.trim().to_string();
            if !q.is_empty() {
                self.suggestions_dismissed = false;
                if self.suggestions.terms.is_empty() && self.suggestions.top.is_empty() {
                    self.request_suggestions(&q);
                }
            }
        }
    }

    /// Switches between Apple Music catalog search and instant local Your Library search.
    pub fn set_search_scope(&mut self, scope: SearchScope) {
        if self.search_scope == scope {
            return;
        }
        self.search_scope = scope;
        self.search_filter = SearchFilter::All;
        self.expanded_shelf = None;
        match scope {
            SearchScope::Library => {
                self.ensure_library_loaded_for_search();
                let q = self.query.text.trim().to_string();
                if !q.is_empty() {
                    let lib = self.library_search_results(&q);
                    self.prefetch_results_art(&lib.results);
                }
            }
            SearchScope::AppleMusic => {
                let q = self.query.text.trim().to_string();
                if !q.is_empty()
                    && (self.results_for != q || !matches!(self.results, Load::Ready(_)))
                {
                    self.search_now(false);
                }
            }
        }
    }

    pub fn set_search_filter(&mut self, filter: SearchFilter) {
        if self.search_filter == filter {
            return;
        }
        self.search_filter = filter;
        self.expanded_shelf = None;
    }

    fn ensure_library_loaded_for_search(&mut self) {
        if self.offline_mode {
            return;
        }
        if self.lib_albums.is_idle() {
            self.load_library_albums();
        }
        if self.lib_songs.is_idle() {
            self.load_library_songs();
        }
        if self.lib_artists.is_idle() {
            self.load_library_artists();
        }
        if self.lib_playlists.is_idle() {
            self.load_library_playlists();
        }
    }

    /// The field changed: instant local suggestions immediately, fast async catalog suggestions,
    /// and live results as typing pauses (or 0 ms from cache / local library).
    pub fn on_query_changed(&mut self) {
        self.suggestions_dismissed = false;
        self.suggestion_cursor = None;
        self.search_filter = SearchFilter::All;
        self.expanded_shelf = None;
        let q = self.query.text.trim().to_string();
        if q.is_empty() {
            self.suggestions = SearchSuggestions::default();
            self.results = Load::Idle;
            self.results_for.clear();
            self.suggest.cancel();
            self.searcher.cancel();
            return;
        }

        self.request_suggestions(&q);

        if self.search_scope == SearchScope::Library {
            self.searcher.cancel();
            self.ensure_library_loaded_for_search();
            let lib = self.library_search_results(&q);
            self.prefetch_results_art(&lib.results);
            return;
        }

        if self.offline_mode {
            self.searcher.cancel();
            self.results = Load::Failed(
                "Offline Mode is on. Turn it off to search Apple Music, or switch to Your Library."
                    .into(),
            );
            return;
        }

        self.search_now(false);
    }

    fn request_suggestions(&mut self, q: &str) {
        let local = self.local_search_suggestions(q);
        if self.offline_mode || self.search_scope == SearchScope::Library {
            let instant = blend_suggestions(q, &local, None, &self.recent_searches);
            self.store_suggestions(instant);
            self.suggest.cancel();
            return;
        }

        let key = cache_key(q);
        if let Some(cached_remote) = cache_get(&self.suggest_cache, &key) {
            let blended = blend_suggestions(q, &local, Some(&cached_remote), &self.recent_searches);
            self.store_suggestions(blended);
            self.suggest.cancel();
            return;
        }

        if self.sync {
            match self.be.catalog.suggest(q) {
                Ok(remote) => {
                    cache_put(
                        &mut self.suggest_cache,
                        SUGGEST_CACHE_CAP,
                        key,
                        remote.clone(),
                    );
                    let blended =
                        blend_suggestions(q, &local, Some(&remote), &self.recent_searches);
                    self.store_suggestions(blended);
                }
                Err(err) => {
                    log::debug!("search suggestions unavailable for {q:?}: {err}");
                    let instant = blend_suggestions(q, &local, None, &self.recent_searches);
                    self.store_suggestions(instant);
                }
            }
            return;
        }

        // Populate instant zero-network local suggestions right away while remote loads.
        let instant = blend_suggestions(q, &local, None, &self.recent_searches);
        self.store_suggestions(instant);
        let epoch = self.catalog_gen;
        let cat = self.be.catalog.clone();
        self.suggest.request(q.to_string(), move |q| {
            let res = cat.suggest(&q).map_err(|e| e.to_string());
            (epoch, q, res)
        });
    }

    pub fn search_now(&mut self, immediate: bool) {
        let q = self.query.text.trim().to_string();
        if q.is_empty() {
            return;
        }
        if immediate {
            self.note_search(&q);
            self.suggest.cancel();
            self.suggestions = SearchSuggestions::default();
            self.suggestions_dismissed = true;
            self.suggestion_cursor = None;
            self.search_focused = false;
        }
        if self.search_scope == SearchScope::Library {
            self.searcher.cancel();
            self.ensure_library_loaded_for_search();
            let lib = self.library_search_results(&q);
            self.prefetch_results_art(&lib.results);
            return;
        }
        if self.offline_mode {
            self.suggest.cancel();
            self.searcher.cancel();
            self.results = Load::Failed(
                "Offline Mode is on. Turn it off to search Apple Music, or switch to Your Library."
                    .into(),
            );
            return;
        }

        // Serve instant cached results on backspace, repeated query, or scope switch.
        let key = cache_key(&q);
        if let Some(cached) = cache_get(&self.search_cache, &key) {
            self.searcher.cancel();
            self.install_ready_results(q, cached);
            return;
        }

        if matches!(self.results, Load::Idle) || immediate {
            self.results = Load::Loading;
        }
        if self.sync || immediate {
            let r = self.be.catalog.clone();
            let epoch = self.catalog_gen;
            self.spawn(
                "search",
                move |_| {
                    let res = r.search(&q).map_err(|e| e.to_string());
                    (epoch, q, res)
                },
                |s, (epoch, q, res)| s.accept_search(epoch, q, res),
            );
            return;
        }
        let epoch = self.catalog_gen;
        let cat = self.be.catalog.clone();
        self.searcher.request(q, move |q| {
            let r = cat.search(&q).map_err(|e| e.to_string());
            (epoch, q, r)
        });
    }

    /// Keyboard navigation inside the open suggestions dialog (mounted via `El::key_layer`).
    pub fn on_suggestion_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if e.mods.ctrl || e.mods.cmd || e.mods.alt {
            return false;
        }
        let count = self.visible_suggestion_count();
        if count == 0 {
            return false;
        }
        match &e.key {
            Key::Down => {
                self.suggestion_cursor = Some(match self.suggestion_cursor {
                    None => 0,
                    Some(i) if i + 1 < count => i + 1,
                    _ => 0,
                });
                true
            }
            Key::Up => {
                self.suggestion_cursor = match self.suggestion_cursor {
                    None => Some(count - 1),
                    Some(0) => None,
                    Some(i) => Some(i - 1),
                };
                true
            }
            Key::Enter => {
                let Some(idx) = self.suggestion_cursor else {
                    return false;
                };
                let terms: Vec<String> = self
                    .visible_suggestion_terms()
                    .into_iter()
                    .map(str::to_string)
                    .collect();
                if let Some(term) = terms.get(idx) {
                    self.pick_suggestion_tx(term, tx);
                    return true;
                }
                let hit_idx = idx.saturating_sub(terms.len());
                if let Some(item) = self.visible_suggestion_hits().get(hit_idx).cloned() {
                    self.open_suggestion_tx(&item, tx);
                    return true;
                }
                false
            }
            Key::Tab if !e.mods.shift => {
                let term = self
                    .suggestion_cursor
                    .and_then(|idx| self.visible_suggestion_terms().get(idx).copied())
                    .map(str::to_string)
                    .or_else(|| self.inline_completion().map(|(_, full)| full));
                if let Some(term) = term {
                    let was_focused = self.query.focused;
                    self.query = TextEdit::new(&term);
                    self.query.focused = was_focused;
                    self.query.set_caret(term.len());
                    self.on_query_changed();
                    true
                } else {
                    false
                }
            }
            Key::Escape => {
                self.dismiss_suggestions();
                true
            }
            _ => false,
        }
    }

    pub fn clear_recent_searches(&mut self) {
        if self.recent_searches.is_empty() {
            return;
        }
        self.recent_searches.clear();
        self.save_soon();
    }

    pub fn remove_recent_search(&mut self, query: &str) {
        let before = self.recent_searches.len();
        self.recent_searches.retain(|saved| saved != query);
        if self.recent_searches.len() != before {
            self.save_soon();
        }
    }

    /// Remembers the query on the Search page once the user acts on its results: opens or
    /// plays one, or leaves the page with them on screen. Half-typed queries whose results
    /// never arrived are not kept.
    pub(super) fn note_search_in_use(&mut self) {
        if self.page != Page::Search {
            return;
        }
        let q = self.query.text.trim().to_string();
        if !q.is_empty() && (self.results_for == q || self.search_scope == SearchScope::Library) {
            self.note_search(&q);
        }
    }

    /// Remembers a submitted query. Live typing does not call this.
    fn note_search(&mut self, query: &str) {
        if remember_search(&mut self.recent_searches, query) {
            self.save_soon();
        }
    }

    /// Searches for `text`, as if it had been typed and submitted.
    pub fn search_for(&mut self, text: &str) {
        self.query = TextEdit::new(text);
        self.query.set_caret(text.len());
        self.search_filter = SearchFilter::All;
        self.expanded_shelf = None;
        self.suggestions = SearchSuggestions::default();
        self.suggestions_dismissed = true;
        self.suggestion_cursor = None;
        self.search_focused = false;
        self.search_now(true);
    }

    /// Picks a suggested search term from the suggestions dialog and blurs the input.
    pub fn pick_suggestion_tx(&mut self, text: &str, tx: &mut Tx) {
        self.search_for(text);
        tx.blur();
    }

    /// Opens or plays a suggested top hit from the suggestions dialog and blurs the input.
    pub fn open_suggestion_tx(&mut self, item: &Item, tx: &mut Tx) {
        let q = self.query.text.trim().to_string();
        if !q.is_empty() {
            self.note_search(&q);
        } else {
            self.note_search(item.title());
        }
        self.suggest.cancel();
        self.suggestions = SearchSuggestions::default();
        self.suggestions_dismissed = true;
        self.suggestion_cursor = None;
        self.search_focused = false;
        tx.blur();
        let matched = format!("art:suggest:{}", item.id());
        self.open_item(item, matched);
    }

    /// Directly starts playing a suggested top hit from its inline Play button.
    pub fn play_suggestion_tx(&mut self, item: &Item, tx: &mut Tx) {
        let q = self.query.text.trim().to_string();
        if !q.is_empty() {
            self.note_search(&q);
        }
        self.suggest.cancel();
        self.suggestions = SearchSuggestions::default();
        self.suggestions_dismissed = true;
        self.suggestion_cursor = None;
        self.search_focused = false;
        tx.blur();
        match item {
            Item::Track(tr) => self.play_tracks(vec![tr.clone()], Start::Track(0)),
            Item::Album(a) => self.play_album(&a.id, Start::Play),
            Item::Playlist(p) => self.play_playlist(&p.id, Start::Play),
            Item::Station(st) => self.open_station(st.clone()),
            Item::Artist(a) => {
                if self
                    .artists
                    .get(&a.id)
                    .and_then(Load::ready)
                    .is_some_and(|ar| !ar.top_songs.is_empty())
                {
                    self.play_artist_top_songs(&a.id, false, Start::Play);
                } else {
                    self.create_station_from_artist(&a.id);
                }
            }
        }
    }

    fn accept_search(&mut self, epoch: u64, q: String, r: Result<SearchResults, String>) -> bool {
        if epoch != self.catalog_gen {
            return false;
        }
        self.apply_results(q, r);
        true
    }

    /// Clears the search field and pending search work without changing the current page.
    pub fn clear_search_query(&mut self) {
        self.query = TextEdit::new("");
        self.suggestions = SearchSuggestions::default();
        self.results = Load::Idle;
        self.results_for.clear();
        self.suggest.cancel();
        self.searcher.cancel();
        self.suggestion_cursor = None;
        self.suggestions_dismissed = false;
        self.search_filter = SearchFilter::All;
        self.expanded_shelf = None;
    }

    fn store_suggestions(&mut self, list: SearchSuggestions) {
        if self.search_suggestions_popup {
            for item in &list.top {
                self.want_art(item.artwork(), crate::art::SMALL);
            }
        }
        self.suggestions = list;
        if let Some(cur) = self.suggestion_cursor {
            let count = self.visible_suggestion_count();
            if count == 0 {
                self.suggestion_cursor = None;
            } else if cur >= count {
                self.suggestion_cursor = Some(count - 1);
            }
        }
    }

    fn accept_remote_suggestions(
        &mut self,
        q: &str,
        remote: Result<SearchSuggestions, String>,
    ) -> bool {
        let remote = match remote {
            Ok(list) => list,
            Err(err) => {
                log::debug!("search suggestions unavailable for {q:?}: {err}");
                return false;
            }
        };
        let key = cache_key(q);
        cache_put(
            &mut self.suggest_cache,
            SUGGEST_CACHE_CAP,
            key,
            remote.clone(),
        );
        if self.suggestions_dismissed || q != self.query.text.trim() {
            return false;
        }
        let local = self.local_search_suggestions(q);
        let blended = blend_suggestions(q, &local, Some(&remote), &self.recent_searches);
        if blended == self.suggestions {
            return false;
        }
        self.store_suggestions(blended);
        true
    }

    fn prefetch_results_art(&mut self, res: &SearchResults) {
        let arts = res
            .top
            .iter()
            .take(6)
            .map(Item::artwork)
            .chain(res.albums.iter().take(10).map(|a| a.artwork.as_ref()))
            .chain(res.songs.iter().take(8).map(|t| t.artwork.as_ref()))
            .chain(res.playlists.iter().take(8).map(|p| p.artwork.as_ref()))
            .chain(res.artists.iter().take(8).map(|a| a.artwork.as_ref()))
            .chain(res.stations.iter().take(6).map(|st| st.artwork.as_ref()));
        self.want_arts(arts, crate::art::SMALL, 24);
    }

    fn install_ready_results(&mut self, q: String, res: SearchResults) {
        self.record_popular_search(&res);
        self.prefetch_results_art(&res);
        self.results = Load::Ready(res);
        self.results_for = q;
    }

    pub fn apply_results(&mut self, q: String, r: Result<SearchResults, String>) {
        if q != self.query.text.trim() {
            return;
        }
        match r {
            Ok(raw) => {
                let res = refine_catalog_results(&q, raw, &self.favorites);
                let key = cache_key(&q);
                cache_put(&mut self.search_cache, SEARCH_CACHE_CAP, key, res.clone());
                self.install_ready_results(q, res);
            }
            Err(e) => {
                self.note_session_text(&e);
                self.results = Load::Failed(e);
            }
        }
    }

    /// Drains `Latest` answers; true when the view changed.
    pub fn drain_search(&mut self) -> bool {
        if self.offline_mode {
            let _ = self.suggest.take();
            let _ = self.searcher.take();
            return false;
        }
        let mut changed = false;
        if let Some((epoch, q, list)) = self.suggest.take()
            && epoch == self.catalog_gen
        {
            changed |= self.accept_remote_suggestions(&q, list);
        }
        if let Some((epoch, q, r)) = self.searcher.take()
            && epoch == self.catalog_gen
        {
            self.apply_results(q, r);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use lyra_core::{EqualizerPreset, Playlist};
    use rune::{Env, Key, KeyEvent, Mods, Runtime, TextEdit};

    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;

    fn player() -> Lyra {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app
    }

    /// Simulates a real human mouse click with a full frame rendered between pointer down and up.
    /// This catches focus-loss bugs that synthetic single-step clicks miss.
    fn real_click(rt: &mut Runtime<Lyra>, key: &str) {
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("element `{key}` not found"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn type_text(rt: &mut Runtime<Lyra>, text: &str) {
        for ch in text.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
        }
        rt.frame(1.0 / 60.0);
    }

    fn key_ev(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods::default(),
        }
    }

    #[test]
    fn recent_searches_keep_the_latest_twelve_and_move_repeats_forward() {
        let mut recent = Vec::new();
        remember_search(&mut recent, "  Daft Punk ");
        remember_search(&mut recent, "daft punk");
        assert_eq!(recent, ["daft punk"]);
        for i in 0..15 {
            remember_search(&mut recent, &format!("q{i}"));
        }
        assert_eq!(recent.len(), RECENT_SEARCH_LIMIT);
        assert_eq!(recent[0], "q14");
        assert!(!recent.iter().any(|query| query == "daft punk"));
        remember_search(&mut recent, " ");
        assert_eq!(recent[0], "q14");
    }

    #[test]
    fn submitted_search_is_remembered_and_typing_is_not() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.sync = true;
        lyra.query = TextEdit::new("neon");
        lyra.search_now(false);
        assert!(lyra.recent_searches.is_empty());
        lyra.search_now(true);
        assert_eq!(lyra.recent_searches, ["neon"]);
        let bare: Saved = serde_json::from_str("{}").unwrap();
        assert!(bare.recent_searches.is_empty());
        assert!(bare.output_device.is_none());
        assert!(!bare.equalizer.enabled);
        assert_eq!(bare.equalizer.preset, EqualizerPreset::Flat);
    }

    #[test]
    fn opening_a_result_remembers_the_query_but_half_typed_text_is_not_kept() {
        let mut app = player();
        app.go(Page::Search);
        app.query = TextEdit::new("dua");
        app.results_for = "du".into();
        app.go(Page::Home);
        assert!(
            app.recent_searches.is_empty(),
            "results for the query never showed"
        );

        app.go(Page::Search);
        app.query = TextEdit::new("dua lipa");
        app.on_query_changed();
        assert_eq!(app.results_for, "dua lipa");
        app.go(Page::Album("album-0".into()));
        assert_eq!(app.recent_searches, ["dua lipa"]);

        app.remove_recent_search("dua lipa");
        assert!(app.recent_searches.is_empty());
    }

    #[test]
    fn a_late_search_failure_does_not_clobber_another_query() {
        let mut app = player();
        app.query = TextEdit::new("daft");
        app.results = Load::Loading;
        assert!(!app.accept_search(
            app.catalog_gen.wrapping_add(1),
            "daft".into(),
            Err("offline".into())
        ));
        assert!(matches!(app.results, Load::Loading));
        assert!(app.accept_search(app.catalog_gen, "other".into(), Err("offline".into())));
        assert!(
            matches!(app.results, Load::Loading),
            "a failure for a query the field no longer shows replaced the results"
        );
        assert!(app.accept_search(app.catalog_gen, "daft".into(), Err("offline".into())));
        assert!(matches!(app.results, Load::Failed(_)));
    }

    #[test]
    fn clicking_suggestion_term_and_hit_works_across_real_pointer_down_and_up() {
        let mut app = player();
        app.search_suggestions_popup = true;
        app.boot();
        app.go(Page::Search);
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.0);

        // Focus search input and type "ne" using real keystrokes.
        real_click(&mut rt, "search-input");
        type_text(&mut rt, "ne");
        assert!(rt.state.search_focused, "search input should be focused");
        assert!(
            rt.find("suggestions").is_some(),
            "suggestions dialog must mount while focused and typing"
        );
        assert!(
            rt.find("sug-term-0").is_some(),
            "suggested search term row must render"
        );

        // Real human click (down -> frame -> up -> frame) on the first suggested term!
        let picked_label = rt
            .state
            .visible_suggestion_terms()
            .first()
            .copied()
            .unwrap()
            .to_string();
        real_click(&mut rt, "sug-term-0");
        assert_eq!(
            rt.state.query.text, picked_label,
            "clicking suggested term must fill the search field and execute search"
        );
        assert_eq!(rt.state.results_for, picked_label);
        assert!(
            rt.find("suggestions").is_none(),
            "suggestions dialog must close after picking a term"
        );
        assert!(
            !rt.state.search_focused,
            "picking a suggestion should cleanly blur the field"
        );

        // Re-focus, clear, type "ne", and real-click a suggested top hit (Artist/Album/Track).
        real_click(&mut rt, "sidebar-search-clear");
        type_text(&mut rt, "ne");
        assert!(rt.find("sug-hit-0").is_some(), "top hit row must render");
        real_click(&mut rt, "sug-hit-0");
        assert!(
            rt.state.page != Page::Search || rt.state.now.is_some(),
            "clicking a top hit must open the destination page or start playback"
        );
        assert!(rt.find("suggestions").is_none());
    }

    #[test]
    fn keyboard_navigation_walks_suggestions_and_activates_on_return() {
        let mut app = player();
        app.search_suggestions_popup = true;
        app.boot();
        app.go(Page::Search);
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.0);

        real_click(&mut rt, "search-input");
        type_text(&mut rt, "ne");
        assert!(rt.find("suggestions").is_some());
        assert_eq!(rt.state.suggestion_cursor, None);

        // Down selects row 0, Down again selects row 1, Up goes back to row 0.
        rt.key(key_ev(Key::Down));
        rt.frame(0.05);
        assert_eq!(rt.state.suggestion_cursor, Some(0));

        rt.key(key_ev(Key::Down));
        rt.frame(0.05);
        assert_eq!(rt.state.suggestion_cursor, Some(1));

        rt.key(key_ev(Key::Up));
        rt.frame(0.05);
        assert_eq!(rt.state.suggestion_cursor, Some(0));

        let expected = rt
            .state
            .visible_suggestion_terms()
            .first()
            .copied()
            .unwrap()
            .to_string();
        rt.key(key_ev(Key::Enter));
        rt.frame(0.1);
        assert_eq!(rt.state.query.text, expected);
        assert!(rt.find("suggestions").is_none());

        // Escape dismisses suggestions without losing the query text.
        real_click(&mut rt, "sidebar-search-clear");
        type_text(&mut rt, "ne");
        assert!(rt.find("suggestions").is_some());
        rt.key(key_ev(Key::Escape));
        rt.frame(0.1);
        assert!(rt.find("suggestions").is_none());
        assert_eq!(rt.state.query.text, "ne");
    }

    #[test]
    fn scope_switcher_and_category_filter_pills_work_cleanly() {
        let mut app = player();
        app.boot();
        app.lib_playlists = Load::Ready(vec![Playlist {
            id: "p.mine".into(),
            title: "Neon Drive".into(),
            is_library: true,
            in_library: true,
            ..Default::default()
        }]);
        app.go(Page::Search);
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.1);

        rt.update(|s, _| {
            s.query = TextEdit::new("neon");
            s.on_query_changed();
        });
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("top-results").is_some());
        assert!(rt.find("search-scope-library").is_some());
        assert!(rt.find("search-filter-songs").is_some());

        // Switch to Songs filter tab.
        real_click(&mut rt, "search-filter-songs");
        rt.frame(0.1);
        assert_eq!(rt.state.search_filter, SearchFilter::Songs);
        assert!(rt.find("search-all-songs").is_some());

        // Switch to Your Library scope: finds local playlist immediately.
        real_click(&mut rt, "search-scope-library");
        rt.frame(0.1);
        assert_eq!(rt.state.search_scope, SearchScope::Library);
        assert_eq!(rt.state.search_filter, SearchFilter::All);
    }

    #[test]
    fn suggestions_dialog_is_off_by_default_while_inline_tab_complete_works() {
        // Default persisted setting is off, and older prefs JSON without the key stays off.
        let bare: Saved = serde_json::from_str("{}").unwrap();
        assert!(!bare.search_suggestions_popup);

        let mut app = player();
        app.boot();
        app.recent_searches = vec!["Neon Tides".into()];
        app.go(Page::Search);
        assert!(!app.search_suggestions_popup);

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.0);

        // Focus search box and type "ne": no floating dialog, results update unobstructed,
        // and inline ghost text offers a prefix completion inside the box itself.
        real_click(&mut rt, "search-input");
        type_text(&mut rt, "ne");
        assert!(rt.state.search_focused);
        assert!(
            rt.find("suggestions").is_none(),
            "floating suggestions dialog must stay hidden by default"
        );
        assert!(
            rt.find("top-results").is_some(),
            "live results must appear unobstructed directly on the page"
        );
        let (suffix, full) = rt
            .state
            .inline_completion()
            .expect("inline ghost completion should match prefix");
        assert!(!suffix.is_empty());
        assert!(full.to_lowercase().starts_with("ne"));
        assert!(
            rt.find("search-ghost").is_some(),
            "inline ghost text must render inside the search box"
        );

        // Moving caret left hides ghost text (cannot insert mid-word).
        rt.key(key_ev(Key::Left));
        rt.frame(0.05);
        assert!(rt.state.inline_completion().is_none());
        assert!(rt.find("search-ghost").is_none());

        // Moving caret back to end restores ghost text without accepting it mid-word.
        rt.key(key_ev(Key::Right));
        rt.frame(0.05);
        assert!(rt.state.inline_completion().is_some());

        // Pressing Tab accepts the inline completion, keeps focus, and updates live results.
        rt.key(key_ev(Key::Tab));
        rt.frame(0.05);
        assert_eq!(rt.state.query.text, full);
        assert_eq!(rt.state.results_for, full);
        assert!(
            rt.state.search_focused,
            "Tab completion should keep focus inside the search box"
        );
        assert!(rt.find("suggestions").is_none());

        // Pressing Right at end-of-line also accepts inline completion.
        real_click(&mut rt, "sidebar-search-clear");
        type_text(&mut rt, "ne");
        let (_, full2) = rt.state.inline_completion().unwrap();
        rt.key(key_ev(Key::Right));
        rt.frame(0.05);
        assert_eq!(rt.state.query.text, full2);
        assert_eq!(rt.state.results_for, full2);

        // Enabling the optional Settings toggle turns the floating suggestions dialog back on.
        rt.state.go(Page::Settings);
        rt.frame(0.1);
        let mut settings_rt = Runtime::new(
            Lyra::new(Backend::mock(), Saved::default()),
            crate::ui::view,
            (1060.0, 3400.0),
            Env::default(),
        );
        settings_rt.state.sync = true;
        settings_rt.state.boot();
        settings_rt.state.go(Page::Settings);
        settings_rt.frame(0.0);
        settings_rt.frame(0.5);
        assert!(!settings_rt.state.search_suggestions_popup);
        settings_rt.click("search-suggestions-popup-switch");
        settings_rt.frame(0.2);
        assert!(settings_rt.state.search_suggestions_popup);
        settings_rt.click("search-suggestions-popup-switch");
        settings_rt.frame(0.2);
        assert!(!settings_rt.state.search_suggestions_popup);
    }

    #[test]
    fn case_insensitive_suffix_handles_unicode_without_panicking() {
        assert_eq!(
            case_insensitive_suffix("tame", "Tame Impala"),
            Some(" Impala")
        );
        assert_eq!(
            case_insensitive_suffix("TAME", "tame impala"),
            Some(" impala")
        );
        assert_eq!(case_insensitive_suffix("björ", "Björk"), Some("k"));
        assert_eq!(case_insensitive_suffix("tame", "Tame"), None);
        assert_eq!(case_insensitive_suffix("tame", "Tame   "), None);
        assert_eq!(case_insensitive_suffix("impala", "Tame Impala"), None);
        assert_eq!(case_insensitive_suffix("", "Tame Impala"), None);
    }

    #[test]
    fn symbol_queries_do_not_collide_in_search_or_suggest_caches() {
        let mut app = player();
        app.query = TextEdit::new("÷");
        app.apply_results(
            "÷".into(),
            Ok(SearchResults {
                albums: vec![lyra_core::Album {
                    id: "div".into(),
                    title: "÷".into(),
                    artist: "Ed Sheeran".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        app.query = TextEdit::new("+");
        assert!(
            cache_get(&app.search_cache, &cache_key("+")).is_none(),
            "symbol query '+' must not hit cached results for '÷'"
        );
        assert_ne!(cache_key("C++"), cache_key("C"));
        assert_ne!(cache_key("÷"), cache_key("+"));
    }

    #[test]
    fn failed_remote_suggestions_are_not_cached_and_tab_skips_unrelated_terms() {
        let mut app = player();
        app.search_suggestions_popup = true;
        app.search_focused = true;
        app.query = TextEdit::new("xyz");
        app.query.set_caret(3);

        // Failed remote response must NOT poison `suggest_cache`.
        assert!(!app.accept_remote_suggestions("xyz", Err("network timeout".into())));
        assert!(cache_get(&app.suggest_cache, &cache_key("xyz")).is_none());

        // Tab with popup open and no cursor / no prefix match must not replace typed text
        // with an unrelated suggestion term.
        app.suggestions = SearchSuggestions {
            terms: vec!["completely unrelated".into()],
            top: Vec::new(),
        };
        let mut rt = Runtime::new(app, crate::ui::view, (1200.0, 800.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.1);
        rt.key(key_ev(Key::Tab));
        rt.frame(0.05);
        assert_eq!(rt.state.query.text, "xyz");
    }
}
