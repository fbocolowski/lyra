//! Apple Music continuous AutoPlay suggestions follow the user's queue without taking it over.
//!
//! This follows `SerialPlaybackController` in MusicKit, the player behind music.apple.com
//! (<https://js-cdn.music.apple.com/musickit/v3/musickit.js>). Each new queue gets one station,
//! made from its last ten songs and the album or playlist they were played from. Apple's picks
//! are queued as they come. Unlike MusicKit, a failed request is tried again.

use std::time::Duration;

use lyra_core::{AutoplayContainer, PlaySource, PlayerState, Track};
use rune::Tx;

use super::{Load, Lyra};
use crate::queue::Repeat;

/// MusicKit's `maxUpcomingTracksToMaintain`.
const TARGET: usize = 10;
/// MusicKit's `maxQueueSizeForAutoplay`, which counts the current song.
const MAX_QUEUE: usize = 50;
const RETRY_MIN_SECS: f64 = 5.0;
const RETRY_MAX_SECS: f64 = 120.0;
/// After this many failures in a row, a late answer no longer restarts a queue that ran out.
const MAX_ADVANCE_FAILURES: u8 = 5;

#[derive(Default)]
pub struct Recommendations {
    generation: u64,
    station: Option<String>,
    offset: usize,
    pub loading: bool,
    /// Failed requests in a row. Each one doubles the wait before the next try.
    failures: u8,
    /// `Lyra::clock` time of the next try after a failure. Zero when none is waiting.
    retry_at: f64,
    pub cleared: bool,
    advance_pending: bool,
}

fn retry_delay_secs(failures: u8) -> f64 {
    let doublings = i32::from(failures.saturating_sub(1).min(8));
    (RETRY_MIN_SECS * 2f64.powi(doublings)).min(RETRY_MAX_SECS)
}

impl Lyra {
    pub(super) fn persist_recommender(&mut self) {
        if self.sync {
            return;
        }
        if let Some((path, store, epoch)) = self.recommender.take_background_save() {
            let _ = rune::task::spawn("save recent plays", move || {
                crate::recommend::write_background_snapshot(&path, &store, epoch);
            });
        }
    }

    pub(super) fn flush_recommender(&mut self) {
        if !self.sync {
            self.recommender.flush();
        }
    }

    /// Records a finished or skipped song in the listening history that Search ranks with.
    pub(super) fn note_playback_outcome(&mut self, track: &Track, listened_ms: u64, skipped: bool) {
        self.recommender.record_outcome(track, listened_ms, skipped);
        self.persist_recommender();
    }

    pub(super) fn reset_recommendations(&mut self) {
        self.queue.clear_suggestions();
        self.recommendations = Recommendations {
            generation: self.recommendations.generation.wrapping_add(1),
            ..Default::default()
        };
    }

    pub fn toggle_autoplay(&mut self) {
        self.autoplay = !self.autoplay;
        self.reset_recommendations();
        self.save_soon();
        self.sync_mpris();
        self.refill_recommendations();
    }

    pub(super) fn refill_recommendations(&mut self) {
        if !self.autoplay
            || self.offline_mode
            || self.queue.station().is_some()
            || self.repeat() != Repeat::Off
            || self.recommendations.cleared
            || self.recommendations.loading
            || self.clock < self.recommendations.retry_at
            || (!self.be.mock && !self.settings.creds.signed_in())
        {
            return;
        }
        // A long queue still gets its station now, but no picks until it is short enough.
        let missing = if self.queue.remaining() < MAX_QUEUE {
            TARGET.saturating_sub(self.queue.suggestion_count())
        } else {
            0
        };
        let station = self.recommendations.station.clone();
        if missing == 0 && station.is_some() {
            return;
        }
        let seeds = self.queue.autoplay_seeds();
        if seeds.is_empty() {
            return;
        }
        let container = self.autoplay_container();
        let feed = &mut self.recommendations;
        let generation = feed.generation;
        let offset = feed.offset;
        feed.loading = true;
        self.spawn(
            "autoplay",
            move |be| {
                let id = match station {
                    Some(id) => id,
                    None => match be.catalog.autoplay_station(&seeds, container.as_ref()) {
                        Ok(id) => id,
                        Err(err) => return (None, Err(err)),
                    },
                };
                // Every song Apple returns moves its station forward, so ask only for the
                // songs that will be queued.
                let picks = if missing == 0 {
                    Ok(Vec::new())
                } else {
                    let page = be.catalog.autoplay_tracks(&id, offset, missing);
                    page.map(|page| page.tracks)
                };
                (Some(id), picks)
            },
            move |s, (station, picks)| s.apply_recommendations(generation, station, picks),
        );
    }

    /// Where the last song the user added was played from.
    fn autoplay_container(&self) -> Option<AutoplayContainer> {
        let last = self.queue.last_added()?;
        let (id, kind) = match &last.source {
            Some(PlaySource::Playlist(id)) if id.starts_with("p.") => (id, "library-playlists"),
            Some(PlaySource::Playlist(id)) if id.starts_with("pl.") => (id, "playlists"),
            Some(_) => return None,
            None => {
                let queued = self.queue.track_ids();
                // Songs do not say whether they were played as part of their album, so look
                // for the whole album in the queue.
                let album = self.albums.values().filter_map(Load::ready).find(|album| {
                    let mut songs = album.tracks.iter().filter(|t| t.playable()).peekable();
                    songs.peek().is_some()
                        && album.tracks.iter().any(|t| t.id == last.id)
                        && songs.all(|t| queued.contains(&t.id))
                });
                match album {
                    Some(album) if album.id.starts_with("l.") => (&album.id, "library-albums"),
                    Some(album) => (&album.id, "albums"),
                    None => {
                        return Some(AutoplayContainer {
                            id: last.id.clone(),
                            kind: None,
                        });
                    }
                }
            }
        };
        Some(AutoplayContainer {
            id: id.clone(),
            kind: Some(kind),
        })
    }

    fn apply_recommendations(
        &mut self,
        generation: u64,
        station: Option<String>,
        picks: lyra_core::Result<Vec<Track>>,
    ) -> bool {
        if generation != self.recommendations.generation {
            return false;
        }
        self.recommendations.loading = false;
        if station.is_some() {
            self.recommendations.station = station;
        }
        let picks = match picks {
            Ok(picks) => picks,
            Err(err) => {
                log::warn!("Autoplay unavailable: {err}");
                self.note_session_error(&err);
                let feed = &mut self.recommendations;
                feed.failures = feed.failures.saturating_add(1);
                feed.retry_at = self.clock + retry_delay_secs(feed.failures);
                feed.advance_pending &= feed.failures < MAX_ADVANCE_FAILURES;
                return true;
            }
        };
        let feed = &mut self.recommendations;
        let advance = std::mem::take(&mut feed.advance_pending);
        feed.failures = 0;
        feed.retry_at = 0.0;
        feed.offset += picks.len();
        // An empty answer is asked again at the next track change, as in MusicKit.
        if self.queue.suggest(picks) > 0 {
            let upcoming: Vec<_> = self
                .queue
                .upcoming_refs(8)
                .into_iter()
                .filter_map(|tr| tr.artwork.clone())
                .collect();
            self.want_arts(upcoming.iter().map(Some), crate::art::SMALL, 8);
            self.sync_mpris();
            if advance && self.status.state == PlayerState::Ended {
                self.next();
            } else {
                self.prefetch();
            }
        }
        true
    }

    /// Tries a failed AutoPlay request again once its wait is over, while music plays or a
    /// queue that ran out is waiting for the answer. A song that is still opening goes first.
    pub(super) fn retry_recommendations(&mut self, tx: &mut Tx) -> bool {
        let at = self.recommendations.retry_at;
        let wanted = match self.status.state {
            PlayerState::Playing => true,
            PlayerState::Ended => self.recommendations.advance_pending,
            _ => false,
        };
        if at <= 0.0 || !wanted {
            return false;
        }
        if self.clock < at {
            tx.wake_after(Duration::from_secs_f64((at - self.clock).max(0.05)));
            return false;
        }
        self.recommendations.retry_at = 0.0;
        self.refill_recommendations();
        true
    }

    pub(super) fn wait_for_recommendations(&mut self) {
        self.recommendations.advance_pending =
            self.recommendations.loading || self.recommendations.retry_at > 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Start;
    use crate::{app::Saved, backend::Backend};
    use lyra_core::{
        Album, Artist, Availability, Catalog, Error, Item, LibraryAdd, Lyrics, Playlist,
        SearchResults, Shelf, StationTracks,
    };
    use std::sync::{Arc, Mutex};

    fn player() -> Lyra {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app
    }

    fn seed() -> Track {
        Backend::mock().catalog.song("170000000000").unwrap()
    }

    #[test]
    fn search_row_and_infinity_button_manage_only_suggestions() {
        use crate::app::{Load, Page, Panel};
        use rune::{Env, Runtime, TextEdit};
        let mut app = player();
        app.boot();
        app.page = Page::Search;
        app.panel = Panel::Queue;
        app.query = TextEdit::new("song");
        app.results_for = "song".into();
        let selected = seed();
        let other = Track {
            id: "other-result".into(),
            ..seed()
        };
        app.results = Load::Ready(lyra_core::SearchResults {
            songs: vec![selected.clone(), other],
            ..Default::default()
        });
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        rt.click(&format!("row-{}-0", selected.id));
        assert_eq!(rt.state.now.as_ref().unwrap().id, selected.id);
        assert_eq!(rt.state.queue.remaining(), 0);
        assert!(rt.state.queue.suggestion_count() > 0);
        assert!(
            rt.state
                .queue
                .upcoming(30)
                .iter()
                .all(|t| t.id != "other-result")
        );
        rt.frame(0.1);
        rt.click("autoplay");
        assert!(!rt.state.autoplay);
        assert!(rt.state.queue.upcoming(30).is_empty());
        rt.frame(0.1);
        rt.click("autoplay");
        assert!(rt.state.queue.can_next());
    }

    #[test]
    fn queue_drag_moves_a_song_without_starting_it() {
        use crate::app::Panel;
        use rune::{Env, Runtime};
        let mut app = player();
        app.boot();
        app.panel = Panel::Queue;
        app.autoplay = false;
        let songs: Vec<_> = (0..5)
            .map(|i| Track {
                id: i.to_string(),
                ..seed()
            })
            .collect();
        app.play_tracks(songs.clone(), Start::Play);
        let seq = app.play_seq;
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        for (from, to, cancel) in [(0, 3, true), (0, 3, false), (3, 0, false)] {
            let (x, y) = rt.find(&format!("q-1-{from}")).unwrap();
            let (_, dest) = rt
                .find(&format!("q-{}-{to}", if to == 3 { 4 } else { 2 }))
                .unwrap();
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.frame(0.1);
            rt.pointer_move(x, dest);
            rt.frame(0.1);
            assert_eq!(rt.state.queue_drag.as_ref().unwrap().to, to);
            assert_eq!(rt.state.queue.upcoming(4)[from], songs[1]);
            if cancel {
                rt.cancel_pointer();
            } else {
                rt.pointer_up(x, dest);
            }
            rt.frame(0.1);
            assert!(rt.state.queue_drag.is_none());
            assert_eq!(rt.state.play_seq, seq);
            assert_eq!(
                rt.state.queue.upcoming(4)[if cancel { from } else { to }],
                songs[1]
            );
        }
        assert_eq!(rt.state.queue.upcoming(4), songs[1..]);
        rt.click("q-2-1");
        assert_eq!(rt.state.queue.current(), Some(&songs[2]));
    }

    #[test]
    fn queue_controls_edit_suggestions_without_skipping_playback() {
        use crate::app::Panel;
        use rune::{Env, Runtime};
        let mut app = player();
        app.boot();
        app.panel = Panel::Queue;
        app.play_tracks(vec![seed()], Start::Play);
        let seq = app.play_seq;
        let first = app.queue.upcoming(1).remove(0);
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        rt.click("queue-more-0");
        rt.frame(0.1);
        rt.click("menu-remove");
        assert_ne!(rt.state.queue.upcoming(1)[0], first);
        rt.frame(0.1);
        rt.click("clear-queue");
        assert_eq!(rt.state.play_seq, seq);
        assert!(!rt.state.queue.can_next());
        assert!(rt.state.autoplay);
        rt.state.play_last(vec![first]);
        assert!(rt.state.queue.can_next());
        assert!(!rt.state.recommendations.cleared);
    }

    #[test]
    fn late_page_advances_an_ended_song() {
        let mut app = player();
        app.play_tracks(vec![seed()], Start::Track(0));
        app.reset_recommendations();
        app.recommendations.loading = true;
        app.status.state = PlayerState::Ended;
        app.wait_for_recommendations();
        let next = Track {
            id: "unique".into(),
            ..seed()
        };
        deliver(&mut app, Ok(vec![next, Track::default()]));
        assert_eq!(app.now.as_ref().unwrap().id, "unique");
        assert!(!app.queue.can_next());
    }

    #[test]
    fn late_suggestions_replace_a_rejected_seed_unless_stopped() {
        for stop in [false, true] {
            let mut app = player();
            app.play_tracks(vec![seed()], Start::Track(0));
            app.reset_recommendations();
            app.recommendations.loading = true;
            app.finish_play(app.play_seq, 0, Err(lyra_core::Error::SongUnavailable));
            if stop {
                app.stop_playback();
            }
            let next = Track {
                id: "next".into(),
                ..seed()
            };
            deliver(&mut app, Ok(vec![next]));
            assert_eq!(
                app.now.as_ref().map(|t| t.id.as_str()),
                (!stop).then_some("next")
            );
        }
    }

    #[test]
    fn single_song_refills_and_manual_choices_go_first() {
        let mut app = player();
        app.play_tracks(vec![seed()], Start::Track(0));
        let initial = app.queue.upcoming(30);
        assert!(initial.len() > 2);
        assert!(initial.iter().all(|t| t.id != seed().id));
        let original_station = app.recommendations.station.clone();
        app.jump_upcoming(initial.len() - 2);
        assert_eq!(app.recommendations.station, original_station);
        assert_eq!(app.queue.upcoming(1)[0], *initial.last().unwrap());
        assert_eq!(app.now.as_ref().unwrap().id, initial[initial.len() - 2].id);
        assert!(app.queue.upcoming(30).len() > 1);
        app.play_last(vec![Track {
            id: "manual".into(),
            ..seed()
        }]);
        assert_eq!(app.queue.upcoming(1)[0].id, "manual");
        assert!(app.queue.suggestion_count() > 0);
        app.toggle_autoplay();
        assert_eq!(app.queue.upcoming(30).len(), 1);
        app.next();
        assert_eq!(app.now.as_ref().unwrap().id, "manual");
        assert!(!app.queue.can_next());
    }

    #[test]
    fn disabled_autoplay_and_stale_responses_cannot_extend_a_new_queue() {
        let mut app = player();
        app.play_tracks(vec![seed()], Start::Track(0));
        let old = app.recommendations.generation;
        app.toggle_autoplay();
        app.play_tracks(vec![seed()], Start::Track(0));
        assert!(!app.apply_recommendations(
            old,
            Some("old".into()),
            Ok(vec![Track {
                id: "late".into(),
                ..seed()
            }])
        ));
        assert!(!app.queue.can_next());
        app.toggle_autoplay();
        assert!(app.queue.can_next());
        app.cycle_repeat();
        assert_eq!(app.queue.upcoming(30), vec![seed()]);
    }

    fn song(id: &str, title: &str, artist: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            duration_ms: 200_000,
            ..Track::default()
        }
    }

    fn upcoming_ids(app: &Lyra) -> Vec<String> {
        app.queue.upcoming(60).into_iter().map(|t| t.id).collect()
    }

    /// Plays `playing` and `queued` with no AutoPlay picks yet, ready for one response.
    fn waiting(playing: Track, queued: Vec<Track>) -> Lyra {
        let mut app = player();
        app.autoplay = false;
        let mut tracks = vec![playing];
        tracks.extend(queued);
        app.play_tracks(tracks, Start::Track(0));
        app.autoplay = true;
        app
    }

    fn deliver(app: &mut Lyra, picks: lyra_core::Result<Vec<Track>>) {
        let generation = app.recommendations.generation;
        assert!(app.apply_recommendations(generation, Some("feed".into()), picks));
    }

    /// An endless station like Apple's: each request returns the next `limit` songs. Any
    /// catalog call other than the two AutoPlay ones is recorded as unexpected.
    #[derive(Default)]
    struct StationCatalog {
        failing: Mutex<bool>,
        failing_songs: Mutex<bool>,
        /// The seeds and container of each station request.
        created: Mutex<Vec<(Vec<String>, Option<AutoplayContainer>)>>,
        /// `(station, offset, limit)` of each song request.
        requests: Mutex<Vec<(String, usize, usize)>>,
        unexpected: Mutex<Vec<&'static str>>,
    }

    impl StationCatalog {
        fn other<T>(&self, name: &'static str) -> lyra_core::Result<T> {
            self.unexpected.lock().unwrap().push(name);
            Err(Error::NotFound)
        }

        fn requests(&self) -> Vec<(usize, usize)> {
            let requests = self.requests.lock().unwrap();
            requests.iter().map(|(_, at, n)| (*at, *n)).collect()
        }
    }

    impl Catalog for StationCatalog {
        fn autoplay_station(
            &self,
            ids: &[String],
            container: Option<&AutoplayContainer>,
        ) -> lyra_core::Result<String> {
            let request = (ids.to_vec(), container.cloned());
            self.created.lock().unwrap().push(request);
            if *self.failing.lock().unwrap() {
                return Err(Error::Network("timeout".into()));
            }
            Ok("station".into())
        }
        fn autoplay_tracks(
            &self,
            id: &str,
            offset: usize,
            limit: usize,
        ) -> lyra_core::Result<StationTracks> {
            let request = (id.to_string(), offset, limit);
            self.requests.lock().unwrap().push(request);
            if *self.failing_songs.lock().unwrap() {
                return Err(Error::Network("timeout".into()));
            }
            // Neighbours share an artist, which the station is free to do.
            let tracks = (offset..offset + limit)
                .map(|i| Track {
                    source: Some(PlaySource::Station(id.into())),
                    ..song(&format!("s{i}"), &format!("Song {i}"), "One Artist")
                })
                .collect();
            Ok(StationTracks {
                tracks,
                has_more: true,
            })
        }
        fn home(&self) -> lyra_core::Result<Vec<Shelf>> {
            self.other("home")
        }
        fn search(&self, _: &str) -> lyra_core::Result<SearchResults> {
            self.other("search")
        }
        fn suggestions(&self, _: &str) -> lyra_core::Result<Vec<String>> {
            self.other("suggestions")
        }
        fn album(&self, _: &str) -> lyra_core::Result<Album> {
            self.other("album")
        }
        fn playlist(&self, _: &str) -> lyra_core::Result<Playlist> {
            self.other("playlist")
        }
        fn artist(&self, _: &str) -> lyra_core::Result<Artist> {
            self.other("artist")
        }
        // Opening a song loads its lyrics.
        fn lyrics(&self, _: &str) -> lyra_core::Result<Lyrics> {
            Err(Error::NotFound)
        }
        fn library_playlists(&self) -> lyra_core::Result<Vec<Playlist>> {
            self.other("library_playlists")
        }
        fn library_albums(&self) -> lyra_core::Result<Vec<Album>> {
            self.other("library_albums")
        }
        fn library_songs(&self, _: usize) -> lyra_core::Result<Vec<Track>> {
            self.other("library_songs")
        }
        fn recently_played(&self) -> lyra_core::Result<Vec<Item>> {
            self.other("recently_played")
        }
        fn recently_added(&self) -> lyra_core::Result<Vec<Item>> {
            self.other("recently_added")
        }
        fn add_to_library(&self, _: LibraryAdd, _: &str) -> lyra_core::Result<()> {
            self.other("add_to_library")
        }
        fn library_artists(&self) -> lyra_core::Result<Vec<Artist>> {
            self.other("library_artists")
        }
        fn library_artist(&self, _: &str) -> lyra_core::Result<Artist> {
            self.other("library_artist")
        }
        fn made_for_you(&self) -> lyra_core::Result<Vec<Playlist>> {
            self.other("made_for_you")
        }
        fn image(&self, _: &str) -> lyra_core::Result<Vec<u8>> {
            Err(Error::NotFound)
        }
    }

    fn station_player() -> (Lyra, Arc<StationCatalog>) {
        let catalog = Arc::new(StationCatalog::default());
        let mut be = Backend::mock();
        be.catalog = catalog.clone();
        let mut app = Lyra::new(be, Saved::default());
        app.sync = true;
        (app, catalog)
    }

    #[test]
    fn apple_order_survives_history_favorites_and_repeated_artists() {
        let mut app = waiting(song("now", "Now", "Neon Tides"), Vec::new());
        // Everything the old ranking reordered by: a favorite, a heard song, a skipped artist.
        let heard = song("c", "Third", "Known");
        app.favorites.insert("e".into());
        app.recommender.record_outcome(&heard, 200_000, false);
        app.recommender
            .record_outcome(&song("x", "Skipped", "Disliked"), 1_000, true);
        let picks = vec![
            song("a", "First", "Disliked"),
            song("b", "Second", "Disliked"),
            heard,
            song("d", "Fourth", "Neon Tides"),
            song("e", "Fifth", "New Artist"),
        ];
        deliver(&mut app, Ok(picks));
        assert_eq!(upcoming_ids(&app), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn repeats_and_other_editions_play_like_any_other_pick() {
        let mut app = waiting(song("now", "Signal", "Neon Tides"), Vec::new());
        let unavailable = Track {
            availability: Availability::Unavailable,
            ..song("gone", "Echo", "Fjord")
        };
        let video = Track {
            is_music_video: true,
            ..song("video", "Lantern", "Fjord")
        };
        let picks = vec![
            song("deluxe", "Signal (Deluxe Edition)", "Neon Tides"),
            unavailable,
            song("now", "Signal", "Neon Tides"),
            video,
            song("deluxe", "Signal (Deluxe Edition)", "Neon Tides"),
        ];
        deliver(&mut app, Ok(picks));
        assert_eq!(upcoming_ids(&app), ["deluxe", "now", "deluxe"]);
        assert_eq!(app.recommendations.offset, 5);
    }

    #[test]
    fn refills_request_only_the_missing_songs_from_one_station() {
        let (mut app, catalog) = station_player();
        app.play_tracks(vec![song("seed", "Seed", "Seeder")], Start::Track(0));
        let first: Vec<_> = (0..TARGET).map(|i| format!("s{i}")).collect();
        assert_eq!(upcoming_ids(&app), first);
        assert_eq!(catalog.requests(), [(0, 10)]);

        // Skipping fast neither replaces the station nor reorders it.
        for i in 0..4 {
            app.next();
            assert_eq!(app.now.as_ref().unwrap().id, format!("s{i}"));
        }
        assert_eq!(
            catalog.requests(),
            [(0, 10), (10, 1), (11, 1), (12, 1), (13, 1)]
        );
        let next: Vec<_> = (4..4 + TARGET).map(|i| format!("s{i}")).collect();
        assert_eq!(upcoming_ids(&app), next);

        app.jump_upcoming(2);
        assert_eq!(catalog.requests().last(), Some(&(14, 3)));
        assert_eq!(app.recommendations.offset, 17);
        assert_eq!(catalog.created.lock().unwrap().len(), 1);
        assert_eq!(*catalog.unexpected.lock().unwrap(), [""; 0]);
    }

    #[test]
    fn shuffle_and_repeat_keep_the_station() {
        let (mut app, catalog) = station_player();
        let songs = (0..5).map(|i| song(&format!("q{i}"), "Queued", "Seeder"));
        app.play_tracks(songs.collect(), Start::Track(0));
        let picks = |app: &Lyra| upcoming_ids(app).split_off(4);
        let first = picks(&app);
        assert_eq!(first.len(), TARGET);
        app.toggle_shuffle();
        assert_eq!(picks(&app), first);
        app.toggle_shuffle();
        assert_eq!(picks(&app), first);

        // Repeat drops the picks. Turning it off continues where the station left off.
        app.cycle_repeat();
        assert_eq!(app.queue.suggestion_count(), 0);
        app.cycle_repeat();
        app.cycle_repeat();
        assert_eq!(app.repeat(), Repeat::Off);
        assert_eq!(picks(&app)[0], "s10");
        assert_eq!(catalog.requests(), [(0, 10), (10, 10)]);
        assert_eq!(catalog.created.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_long_queue_makes_its_station_first_and_waits_for_picks() {
        let (mut app, catalog) = station_player();
        let songs = (0..52).map(|i| song(&format!("q{i}"), "Queued", "Seeder"));
        app.play_tracks(songs.collect(), Start::Track(0));
        app.next();
        assert_eq!(app.queue.remaining(), 50);
        assert!(catalog.requests().is_empty());
        // Songs added later do not change what the station was made from.
        app.play_last(vec![song("late", "Late", "Seeder")]);
        app.next();
        assert!(catalog.requests().is_empty());
        app.next();
        assert_eq!(catalog.requests(), [(0, 10)]);
        let created = catalog.created.lock().unwrap();
        let seeds: Vec<_> = (42..52).map(|i| format!("q{i}")).collect();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].0, seeds);
    }

    #[test]
    fn the_station_is_told_what_the_songs_were_played_from() {
        let container = |tracks: Vec<Track>, album: Option<Album>| {
            let (mut app, catalog) = station_player();
            if let Some(album) = album {
                app.albums.insert(album.id.clone(), Load::Ready(album));
            }
            app.play_tracks(tracks, Start::Track(0));
            // Restarting AutoPlay on one of Apple's picks still names the user's own choice.
            app.next();
            app.toggle_autoplay();
            app.toggle_autoplay();
            let created = catalog.created.lock().unwrap();
            assert_eq!(created.len(), 2);
            assert_eq!(created[0].1, created[1].1);
            created[0].1.clone().map(|from| (from.id, from.kind))
        };
        let from = |source| Track {
            source: Some(source),
            ..song("1", "One", "A")
        };
        let found = |id: &str, kind| Some((id.to_string(), kind));
        assert_eq!(
            container(vec![from(PlaySource::Playlist("pl.1".into()))], None),
            found("pl.1", Some("playlists"))
        );
        assert_eq!(
            container(vec![from(PlaySource::Playlist("p.1".into()))], None),
            found("p.1", Some("library-playlists"))
        );
        assert_eq!(container(vec![from(PlaySource::Artist)], None), None);

        let songs = vec![song("1", "One", "A"), song("2", "Two", "A")];
        let album = |id: &str| {
            Some(Album {
                id: id.into(),
                tracks: songs.clone(),
                ..Album::default()
            })
        };
        assert_eq!(
            container(songs.clone(), album("99")),
            found("99", Some("albums"))
        );
        assert_eq!(
            container(songs.clone(), album("l.9")),
            found("l.9", Some("library-albums"))
        );
        // One song from an open album was not played as the album.
        assert_eq!(
            container(songs[1..].to_vec(), album("99")),
            found("2", None)
        );
    }

    #[test]
    fn an_empty_answer_is_asked_again_at_the_next_change() {
        let mut app = waiting(song("now", "Now", "A"), Vec::new());
        deliver(&mut app, Ok(Vec::new()));
        assert_eq!(app.queue.suggestion_count(), 0);
        assert!(!app.recommendations.loading);
        // The mock serves "feed" as an unknown station, so point it at a real one.
        app.recommendations.station = app.be.catalog.autoplay_station(&[seed().id], None).ok();
        app.refill_recommendations();
        assert!(app.queue.suggestion_count() > 0);
    }

    #[test]
    fn a_station_survives_a_failed_song_request() {
        let (mut app, catalog) = station_player();
        *catalog.failing_songs.lock().unwrap() = true;
        app.play_tracks(vec![song("seed", "Seed", "Seeder")], Start::Track(0));
        assert_eq!(app.queue.suggestion_count(), 0);
        *catalog.failing_songs.lock().unwrap() = false;
        app.clock += 5.0;
        app.refill_recommendations();
        assert_eq!(app.queue.suggestion_count(), TARGET);
        assert_eq!(catalog.requests(), [(0, 10), (0, 10)]);
        assert_eq!(catalog.created.lock().unwrap().len(), 1);
    }

    #[test]
    fn offline_mode_never_asks_for_suggestions() {
        let (mut app, catalog) = station_player();
        app.offline_mode = true;
        app.play_tracks(vec![song("seed", "Seed", "Seeder")], Start::Track(0));
        app.refill_recommendations();
        app.toggle_autoplay();
        app.toggle_autoplay();
        assert!(!app.recommendations.loading);
        assert!(catalog.created.lock().unwrap().is_empty());
        assert!(catalog.requests().is_empty());

        app.offline_mode = false;
        app.refill_recommendations();
        assert_eq!(app.queue.suggestion_count(), TARGET);
    }

    #[test]
    fn retry_delay_doubles_from_five_seconds_to_two_minutes() {
        let delays: Vec<_> = (1..=7).map(retry_delay_secs).collect();
        assert_eq!(delays, [5.0, 10.0, 20.0, 40.0, 80.0, 120.0, 120.0]);
        assert_eq!(retry_delay_secs(u8::MAX), 120.0);
    }

    #[test]
    fn failed_requests_back_off_and_recover_without_a_track_change() {
        let (mut app, catalog) = station_player();
        *catalog.failing.lock().unwrap() = true;
        app.clock = 10.0;
        app.play_tracks(vec![song("seed", "Seed", "Seeder")], Start::Track(0));
        app.status.state = PlayerState::Playing;
        let tries = || catalog.created.lock().unwrap().len();
        assert_eq!(tries(), 1);
        assert!(!app.recommendations.loading);
        assert_eq!(app.recommendations.retry_at, 15.0);

        let mut tx = Tx::default();
        app.clock = 14.0;
        app.refill_recommendations();
        assert!(!app.retry_recommendations(&mut tx));
        assert_eq!(tries(), 1);

        app.clock = 15.0;
        assert!(app.retry_recommendations(&mut tx));
        assert_eq!(tries(), 2);
        assert_eq!(app.recommendations.retry_at, 25.0);

        // A paused song, or one that is still opening, holds the retry.
        *catalog.failing.lock().unwrap() = false;
        app.clock = 30.0;
        for state in [PlayerState::Paused, PlayerState::Loading] {
            app.status.state = state;
            assert!(!app.retry_recommendations(&mut tx));
            assert_eq!(tries(), 2);
        }

        app.status.state = PlayerState::Playing;
        assert!(app.retry_recommendations(&mut tx));
        assert_eq!(app.queue.suggestion_count(), TARGET);
        assert_eq!(app.recommendations.failures, 0);
        assert_eq!(app.recommendations.retry_at, 0.0);
        assert_eq!(*catalog.unexpected.lock().unwrap(), [""; 0]);
    }

    #[test]
    fn a_queue_that_ran_out_during_an_outage_continues_unless_it_lasted() {
        for (failures, resumes) in [(1, true), (MAX_ADVANCE_FAILURES, false)] {
            let mut app = waiting(song("now", "Now", "A"), Vec::new());
            app.status.state = PlayerState::Ended;
            app.recommendations.loading = true;
            app.wait_for_recommendations();
            for _ in 0..failures {
                deliver(&mut app, Err(Error::Network("timeout".into())));
            }
            deliver(&mut app, Ok(vec![song("next", "Next", "B")]));
            let playing = app.now.as_ref().unwrap().id.as_str();
            assert_eq!(playing == "next", resumes, "{failures} failures");
        }
    }

    #[test]
    fn an_expired_session_is_reported_when_autoplay_fails() {
        let mut app = waiting(song("now", "Now", "A"), Vec::new());
        app.settings.creds.developer_token = "dev".into();
        app.settings.creds.media_user_token = "user".into();
        assert!(app.settings.creds.signed_in());
        deliver(&mut app, Err(Error::SessionExpired));
        assert!(!app.settings.creds.signed_in());
    }
}
