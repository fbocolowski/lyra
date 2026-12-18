//! Apple Music continuous AutoPlay suggestions follow the user's queue without taking it over.
use super::Lyra;
use crate::queue::Repeat;
use lyra_core::{PlayerState, StationTracks};

// MusicKit web keeps ten AutoPlay picks and waits on long explicit queues.
const TARGET: usize = 10;
const MAX_UPCOMING: usize = 50;

#[derive(Default)]
pub struct Recommendations {
    generation: u64,
    station: Option<String>,
    offset: usize,
    pub loading: bool,
    exhausted: bool,
    pub cleared: bool,
    advance_pending: bool,
}

impl Lyra {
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
        let missing = TARGET.saturating_sub(self.queue.suggestion_count());
        if !self.autoplay
            || self.queue.station().is_some()
            || self.repeat() != Repeat::Off
            || self.recommendations.cleared
            || self.recommendations.loading
            || self.recommendations.exhausted
            || missing == 0
            || self.queue.remaining() > MAX_UPCOMING
            || (!self.be.mock && !self.settings.creds.signed_in())
        {
            return;
        }
        let seeds = self.queue.autoplay_seeds();
        if seeds.is_empty() {
            return;
        };
        let feed = &mut self.recommendations;
        let generation = feed.generation;
        let station = feed.station.clone();
        let offset = feed.offset;
        feed.loading = true;
        self.spawn(
            "autoplay",
            move |be| {
                let id = match station {
                    Some(id) => id,
                    None => be.catalog.autoplay_station(&seeds)?,
                };
                let page = be.catalog.autoplay_tracks(&id, offset, missing)?;
                Ok((id, page))
            },
            move |s, result| s.apply_recommendations(generation, result),
        );
    }

    fn apply_recommendations(
        &mut self,
        generation: u64,
        result: lyra_core::Result<(String, StationTracks)>,
    ) -> bool {
        let feed = &mut self.recommendations;
        if generation != feed.generation {
            return false;
        }
        feed.loading = false;
        let advance = std::mem::take(&mut feed.advance_pending);
        let (station, page) = match result {
            Ok(page) => page,
            Err(err) => {
                log::warn!("Autoplay unavailable: {err}");
                feed.exhausted = true;
                return true;
            }
        };
        feed.station = Some(station);
        feed.offset += page.tracks.len();
        let added = self.queue.suggest(page.tracks);
        // A one-song refill can contain a duplicate. Keep the same cursor
        // for the next track change, but never spin on an empty response.
        feed.exhausted = !page.has_more || (added == 0 && self.queue.suggestion_count() == 0);
        if added > 0 {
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

    pub(super) fn wait_for_recommendations(&mut self) {
        self.recommendations.advance_pending = self.recommendations.loading;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Start;
    use crate::{app::Saved, backend::Backend};
    use lyra_core::Track;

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
    fn late_page_advances_an_ended_song_and_filters_duplicates() {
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
        let page = StationTracks {
            tracks: vec![seed(), next.clone(), next, Track::default()],
            has_more: false,
        };
        app.apply_recommendations(app.recommendations.generation, Ok(("feed".into(), page)));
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
            let page = StationTracks {
                tracks: vec![
                    seed(),
                    Track {
                        id: "next".into(),
                        ..seed()
                    },
                ],
                has_more: false,
            };
            app.apply_recommendations(app.recommendations.generation, Ok(("feed".into(), page)));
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
            Ok((
                "old".into(),
                StationTracks {
                    tracks: vec![Track {
                        id: "late".into(),
                        ..seed()
                    }],
                    has_more: true,
                }
            ))
        ));
        assert!(!app.queue.can_next());
        app.toggle_autoplay();
        assert!(app.queue.can_next());
        app.cycle_repeat();
        assert_eq!(app.queue.upcoming(30), vec![seed()]);
    }
}
