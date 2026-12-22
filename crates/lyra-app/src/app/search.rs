//! Search queries, instant local + async remote suggestions, and recent search history.

use lyra_core::{Item, SearchResults, SearchSuggestions};
use rune::TextEdit;

use super::{Load, Lyra, Page};
use crate::recommend::{
    LocalSearchSources, RECENT_SEARCH_LIMIT, blend_suggestions, local_suggestions,
    remember_recent_search,
};

/// Newest query first. Blank input is ignored. A repeat moves to the front.
fn remember_search(recent: &mut Vec<String>, query: &str) -> bool {
    remember_recent_search(recent, query, RECENT_SEARCH_LIMIT)
}

impl Lyra {
    // ── Search ──────────────────────────────────────────────────────────────

    fn local_search_suggestions(&self, query: &str) -> SearchSuggestions {
        let sources = LocalSearchSources {
            songs: self.lib_songs.ready().map_or(&[], Vec::as_slice),
            albums: self.lib_albums.ready().map_or(&[], Vec::as_slice),
            artists: self.lib_artists.ready().map_or(&[], Vec::as_slice),
            playlists: self.lib_playlists.ready().map_or(&[], Vec::as_slice),
            recent_searches: &self.recent_searches,
            favorites: &self.favorites,
        };
        local_suggestions(query, &sources, &self.recommender)
    }

    /// The field changed: instant local suggestions immediately, async catalog suggestions
    /// (debounced), and full results (debounced longer).
    pub fn on_query_changed(&mut self) {
        self.suggestions_dismissed = false;
        let q = self.query.text.trim().to_string();
        if q.is_empty() {
            self.suggestions = SearchSuggestions::default();
            self.results = Load::Idle;
            self.results_for.clear();
            self.suggest.cancel();
            self.searcher.cancel();
            return;
        }
        let local = self.local_search_suggestions(&q);
        if self.offline_mode {
            let instant = blend_suggestions(&q, &local, None, &self.recent_searches);
            self.store_suggestions(instant);
            self.suggest.cancel();
            self.searcher.cancel();
            return;
        }
        if self.sync {
            let remote = self.be.catalog.suggest(&q).unwrap_or_default();
            let blended = blend_suggestions(&q, &local, Some(&remote), &self.recent_searches);
            self.store_suggestions(blended);
            self.apply_results(
                q.clone(),
                self.be.catalog.search(&q).map_err(|e| e.to_string()),
            );
            return;
        }
        // Populate instant zero-network local suggestions right away while remote loads.
        let instant = blend_suggestions(&q, &local, None, &self.recent_searches);
        self.store_suggestions(instant);
        let epoch = self.catalog_gen;
        let cat = self.be.catalog.clone();
        self.suggest.request(q.clone(), move |q| {
            let list = cat.suggest(&q).unwrap_or_default();
            (epoch, q, list)
        });
        self.search_now(false);
    }

    pub fn search_now(&mut self, immediate: bool) {
        let q = self.query.text.trim().to_string();
        if q.is_empty() {
            return;
        }
        if self.offline_mode {
            self.suggest.cancel();
            self.searcher.cancel();
            if immediate {
                self.suggestions = SearchSuggestions::default();
                self.suggestions_dismissed = true;
                self.search_focused = false;
                self.results =
                    Load::Failed("Offline Mode is on. Turn it off to search Apple Music.".into());
            }
            return;
        }
        if immediate {
            self.note_search(&q);
            self.suggest.cancel();
            self.suggestions = SearchSuggestions::default();
            self.suggestions_dismissed = true;
            self.search_focused = false;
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
        if !q.is_empty() && self.results_for == q {
            self.note_search(&q);
        }
    }

    /// Remembers a submitted query. Live typing does not call this.
    fn note_search(&mut self, query: &str) {
        if remember_search(&mut self.recent_searches, query) {
            self.save_soon();
        }
    }

    pub fn pick_suggestion(&mut self, text: &str) {
        self.query = TextEdit::new(text);
        self.query.set_caret(text.len());
        self.suggestions = SearchSuggestions::default();
        self.search_focused = false;
        self.search_now(true);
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
        self.search_focused = false;
        self.suggestions_dismissed = true;
    }

    /// Open or play a top-result row from the suggestion dropdown.
    pub fn open_suggestion(&mut self, item: &Item) {
        let q = self.query.text.trim().to_string();
        self.note_search(&q);
        self.suggest.cancel();
        self.suggestions = SearchSuggestions::default();
        self.suggestions_dismissed = true;
        self.search_focused = false;
        let matched = format!("art:suggest:{}", item.id());
        self.open_item(item, matched);
    }

    fn store_suggestions(&mut self, list: SearchSuggestions) {
        for item in &list.top {
            self.want_art(item.artwork(), crate::art::SMALL);
        }
        self.suggestions = list;
    }

    fn accept_remote_suggestions(&mut self, q: &str, remote: SearchSuggestions) -> bool {
        if self.suggestions_dismissed {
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

    pub fn apply_results(&mut self, q: String, r: Result<SearchResults, String>) {
        if q != self.query.text.trim() {
            return;
        }
        match r {
            Ok(res) => {
                self.record_popular_search(&res);
                let arts = res
                    .top
                    .iter()
                    .map(Item::artwork)
                    .chain(res.albums.iter().map(|a| a.artwork.as_ref()))
                    .chain(res.songs.iter().take(5).map(|t| t.artwork.as_ref()))
                    .chain(res.playlists.iter().map(|p| p.artwork.as_ref()))
                    .chain(res.artists.iter().map(|a| a.artwork.as_ref()));
                self.want_arts(arts, crate::art::SMALL, 20);
                self.results = Load::Ready(res);
                self.results_for = q;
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
            && q == self.query.text.trim()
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
    use lyra_core::{Album, Artist, EqualizerPreset, Playlist, Track};
    use rune::TextEdit;

    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;

    fn player() -> Lyra {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app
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
    fn instant_local_suggestions_blend_cleanly_with_remote_suggestions() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = false;
        app.recent_searches = vec!["Neon Tides".into(), "Ambient Focus".into()];
        app.lib_artists = Load::Ready(vec![Artist {
            id: "artist-0".into(),
            name: "Neon Tides".into(),
            ..Artist::default()
        }]);
        app.lib_albums = Load::Ready(vec![Album {
            id: "album-local".into(),
            title: "Neon Skyline".into(),
            artist: "Neon Tides".into(),
            in_library: true,
            ..Album::default()
        }]);
        app.lib_playlists = Load::Ready(vec![Playlist {
            id: "p.neon".into(),
            title: "Neon Mix".into(),
            curator: "You".into(),
            is_library: true,
            ..Playlist::default()
        }]);
        app.lib_songs = Load::Ready(vec![Track {
            id: "song-local-1".into(),
            title: "Neon Drift".into(),
            artist: "Neon Tides".into(),
            album: "Neon Skyline".into(),
            in_library: true,
            ..Track::default()
        }]);
        app.favorites.insert("song-local-1".into());

        // Typing populates instant local suggestions synchronously before any network response.
        app.query = TextEdit::new("Neo");
        app.on_query_changed();
        assert!(
            !app.suggestions.terms.is_empty(),
            "local suggestions must populate immediately without waiting for network"
        );
        assert_eq!(app.suggestions.terms[0], "Neon Tides");
        assert!(
            app.suggestions
                .top
                .iter()
                .any(|item| item.id() == "artist-0")
        );

        let before_first_term = app.suggestions.terms[0].clone();
        let before_first_hit = app.suggestions.top[0].id().to_string();

        // Remote Apple Music suggestions arrive and merge without duplicates or flickering order.
        let remote = SearchSuggestions {
            terms: vec![
                "neon tides".into(),
                "Neon Trees".into(),
                "Neoclassical".into(),
            ],
            top: vec![
                Item::Artist(Artist {
                    id: "artist-0".into(),
                    name: "Neon Tides".into(),
                    ..Artist::default()
                }),
                Item::Artist(Artist {
                    id: "artist-remote".into(),
                    name: "Neon Trees".into(),
                    ..Artist::default()
                }),
            ],
        };
        assert!(app.accept_remote_suggestions("Neo", remote.clone()));
        assert_eq!(app.suggestions.terms[0], before_first_term);
        assert_eq!(app.suggestions.top[0].id(), before_first_hit);
        assert!(app.suggestions.terms.iter().any(|t| t == "Neon Trees"));
        assert_eq!(
            app.suggestions
                .terms
                .iter()
                .filter(|t| t.eq_ignore_ascii_case("neon tides"))
                .count(),
            1
        );
        assert!(
            app.suggestions
                .top
                .iter()
                .any(|item| item.id() == "artist-remote")
        );
        assert_eq!(
            app.suggestions
                .top
                .iter()
                .filter(|item| item.id() == "artist-0")
                .count(),
            1
        );

        // Re-applying identical remote payload reports no UI change (no flicker).
        assert!(!app.accept_remote_suggestions("Neo", remote));
    }

    #[test]
    fn focused_empty_search_shows_recent_searches_panel_with_clear_button() {
        use rune::{Env, Runtime};

        let mut app = player();
        app.boot();
        app.recent_searches = vec!["Daft Punk".into(), "Neon Tides".into()];
        app.go(Page::Search);
        app.search_focused = true;

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        assert!(
            rt.find("recent-suggestions").is_some(),
            "focused empty search must render recent searches panel"
        );
        assert!(
            rt.find("recent-suggestions-clear").is_some(),
            "focused empty search must include Clear button"
        );

        rt.click("recent-suggestions-clear");
        rt.frame(0.1);
        assert!(rt.state.recent_searches.is_empty());
        assert!(rt.find("recent-suggestions").is_none());
    }

    #[test]
    fn submitting_search_dismisses_floating_suggestions_without_shifting_results() {
        use rune::{Env, Runtime};

        let mut app = player();
        app.boot();
        app.go(Page::Search);
        app.query = TextEdit::new("neon");
        app.search_focused = true;
        app.on_query_changed();
        // Inject an exact-match suggestion term alongside a distinct one to verify deduplication.
        app.suggestions.terms.insert(0, "neon".into());
        app.suggestions.terms.push("Neon Arcade Live".into());

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(
            rt.find("suggestions").is_some(),
            "focused typing should show floating suggestions overlay"
        );
        assert!(
            !rt.elements().iter().any(|e| {
                e.key.as_deref().is_some_and(|k| k.starts_with("sug-term-"))
                    && e.label.as_deref() == Some("neon")
            }),
            "exact query term must not be echoed redundantly in suggestions"
        );
        let results_y_open = rt.presented("top-results").expect("search results").0[1];

        // Pressing Enter submits immediately, dismisses suggestions, and keeps results y-position stable.
        rt.update(|s, _| s.search_now(true));
        rt.frame(0.1);
        assert!(rt.state.suggestions_dismissed);
        assert!(!rt.state.search_focused);
        assert!(rt.find("suggestions").is_none());
        let results_y_closed = rt
            .presented("top-results")
            .expect("search results after submit")
            .0[1];
        assert!(
            (results_y_open - results_y_closed).abs() < 0.5,
            "floating suggestions overlay must never shift search results: open={results_y_open}, closed={results_y_closed}"
        );

        // Late remote suggestions arriving after submit are ignored.
        let late = SearchSuggestions {
            terms: vec!["Neon Late".into()],
            top: Vec::new(),
        };
        assert!(!rt.state.accept_remote_suggestions("neon", late));
        assert!(rt.find("suggestions").is_none());

        // Quick Play button on Top result card starts playback.
        assert!(rt.find("top-card-play").is_some());
        rt.click("top-card-play");
        rt.frame(0.1);
        assert!(rt.state.now.is_some());
    }
}
