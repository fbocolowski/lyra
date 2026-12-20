//! Station playback: when to pull another page of songs, and which songs are new.
//!
//! A station is not a playlist. Track-format stations append a page when the queue runs
//! low. Live (`format: "stream"`) stations are not a song list.

use std::collections::HashSet;

use lyra_core::{Station, Track};

/// Ask for another page when this many songs (or fewer) are still waiting.
pub const REFILL_AT: usize = 2;

pub const LIVE_NOTICE: &str = "Live radio isn't playable yet.";

#[derive(Clone, Debug, PartialEq)]
pub struct StationSession {
    pub station: Station,
    pub generation: u64,
    pub next_offset: usize,
    pub has_more: bool,
    pub loading: bool,
}

/// `upcoming` is how many songs are still queued after the one that is playing.
pub fn should_refill(upcoming: usize, has_more: bool, loading: bool) -> bool {
    has_more && !loading && upcoming <= REFILL_AT
}

/// Drops blank ids and songs already in the queue, so a refill cannot replay the same id.
pub fn unseen(seen: &[String], tracks: Vec<Track>) -> Vec<Track> {
    let known: HashSet<&str> = seen.iter().map(String::as_str).collect();
    tracks
        .into_iter()
        .filter(|track| {
            track.playable() && !track.id.is_empty() && !known.contains(track.id.as_str())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Lyra, Saved};
    use crate::backend::Backend;
    use crate::queue::Start;
    use lyra_core::Catalog;

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            ..Track::default()
        }
    }

    #[test]
    fn refill_waits_until_the_queue_is_short() {
        assert!(!should_refill(3, true, false));
        assert!(should_refill(2, true, false));
        assert!(should_refill(0, true, false));
        assert!(!should_refill(0, false, false));
        assert!(!should_refill(0, true, true));
    }

    #[test]
    fn unseen_drops_duplicates_and_blank_ids() {
        let kept = unseen(
            &["a".into(), "b".into()],
            vec![track("b"), track(""), track("c")],
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "c");
    }

    fn mock_app() -> Lyra {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app
    }

    #[test]
    fn track_station_plays_and_refills_when_the_queue_runs_low() {
        let mut app = mock_app();
        app.go(crate::app::Page::Radio);
        app.play_station("ra.pop");
        let session = app.queue.station().expect("session");
        assert_eq!(session.station.name, "Pop Station");
        assert!(!session.station.is_stream());
        assert!(session.has_more);
        assert_eq!(session.next_offset, 8);
        assert_eq!(app.queue.track_ids().len(), 8);
        assert!(app.now.is_some());
        assert!(app.station_notice.is_none());

        app.toggle_shuffle();
        assert!(!app.queue.shuffle(), "a station does not shuffle");
        let station_next = app.queue.upcoming(2);
        app.play_next(vec![track("u1")]);
        app.play_last(vec![track("u2")]);
        app.play_next(vec![track("u3")]);
        let up_ids: Vec<String> = app.queue.upcoming(5).into_iter().map(|t| t.id).collect();
        assert_eq!(
            up_ids,
            vec![
                "u3".to_string(),
                "u1".to_string(),
                "u2".to_string(),
                station_next[0].id.clone(),
                station_next[1].id.clone(),
            ],
            "track stations accept Play Next and Play Last ahead of station tracks"
        );

        while app.queue.station_remaining() > 2 {
            app.next();
        }
        assert!(
            app.queue.track_ids().len() > 11,
            "the queue should gain a page once two station songs remain, len {}",
            app.queue.track_ids().len()
        );
        assert!(app.queue.station().is_some_and(|s| s.next_offset > 8));

        app.load_album("album-0");
        app.play_album("album-0", Start::Track(0));
        assert!(
            app.queue.station().is_none(),
            "playing an album leaves the station"
        );
    }

    #[test]
    fn failed_station_switch_keeps_the_active_station_and_modes() {
        for id in ["ra.pop", "ra.am1"] {
            let mut app = mock_app();
            app.toggle_shuffle();
            app.cycle_repeat();
            app.play_station(id);
            let before = app.queue.station().cloned().unwrap();
            let songs = app.queue.track_ids();
            let now = app.now.clone();

            app.open_station(Station {
                id: "missing".into(),
                ..Station::default()
            });
            assert_eq!(
                app.station_notice.as_deref(),
                Some("The requested item could not be found.")
            );
            assert_eq!(app.queue.station(), Some(&before));
            assert_eq!(app.queue.track_ids(), songs);
            assert_eq!(app.now, now);
            app.toggle_shuffle();
            app.cycle_repeat();
            assert!(!app.queue.shuffle());
            assert_eq!(app.repeat(), crate::queue::Repeat::Off);
            if before.station.is_stream() {
                app.toggle_play();
                assert!(app.now.is_none());
            } else {
                for _ in 0..songs.len() - 2 {
                    app.next();
                }
                assert!(app.queue.track_ids().len() > songs.len());
            }
            app.play_album("album-0", Start::Track(0));
            assert!(app.queue.shuffle());
            assert_eq!(app.repeat(), crate::queue::Repeat::All);
        }
    }

    #[test]
    fn stations_suspend_and_restore_playback_modes() {
        for id in ["ra.pop", "ra.am1"] {
            let mut app = mock_app();
            app.toggle_shuffle();
            app.cycle_repeat();
            app.play_station(id);
            assert!(!app.queue.shuffle());
            assert_eq!(app.repeat(), crate::queue::Repeat::Off);
            app.toggle_shuffle();
            app.cycle_repeat();
            app.play_tracks(vec![track("chosen")], Start::Track(0));
            assert!(app.queue.shuffle());
            assert_eq!(app.repeat(), crate::queue::Repeat::All);
        }
    }

    #[test]
    fn track_station_stays_when_the_feed_ends() {
        let mut app = mock_app();
        app.go(crate::app::Page::Radio);
        app.play_station("ra.pop");
        for _ in 0..48 {
            let upcoming = app.queue.upcoming(64).len();
            let ended = app
                .queue
                .station()
                .is_some_and(|session| !session.has_more && !session.loading && upcoming <= 2);
            if ended {
                break;
            }
            let before = app.queue.current().map(|track| track.id.clone());
            app.next();
            if app.queue.current().map(|track| track.id.clone()) == before {
                break;
            }
        }
        let session = app
            .queue
            .station()
            .expect("the station stays up after the last page");
        assert!(!session.has_more);
        assert!(!session.loading);
        assert_eq!(app.queue.track_ids().len(), 24);
        assert!(app.now.is_some());
        assert!(app.station_notice.is_none());
    }

    #[test]
    fn live_station_does_not_fake_a_queue() {
        let mut app = mock_app();
        app.go(crate::app::Page::Radio);
        app.play_station("ra.am1");
        let session = app.queue.station().expect("held");
        assert!(session.station.is_stream());
        assert!(app.now.is_none());
        assert_eq!(app.queue.track_ids().len(), 0);
        assert_eq!(app.station_notice.as_deref(), Some(LIVE_NOTICE));
        app.play_next(vec![track("intruder-next")]);
        app.play_last(vec![track("intruder-last")]);
        assert_eq!(
            app.queue.track_ids().len(),
            0,
            "live stream stations must reject Play Next and Play Last"
        );
        app.next();
        app.toggle_play();
        assert!(
            app.now.is_none(),
            "play must not start a song over live radio"
        );
    }

    #[test]
    fn create_station_from_a_song_or_artist_starts_a_track_station() {
        let mut app = mock_app();
        let song = {
            let album = lyra_core::mock::MockCatalog::default()
                .album("album-0")
                .unwrap();
            album.tracks[0].id.clone()
        };
        app.create_station_from_song(&song);
        assert_eq!(
            app.queue.station().map(|s| s.station.name.as_str()),
            Some("Neon Tides Radio")
        );
        assert!(app.now.is_some());

        app.create_station_from_artist("artist-2");
        assert_eq!(
            app.queue.station().map(|s| s.station.name.as_str()),
            Some("The Satellites Radio")
        );

        app.load_album("album-1");
        app.create_station_from_album("album-1");
        assert_eq!(
            app.queue.station().map(|s| s.station.name.as_str()),
            Some("Aurelie Vance Radio")
        );
    }

    #[test]
    fn open_station_item_from_home_plays_tracks_and_toasts_live() {
        let mut app = mock_app();
        app.boot();
        let track_station = Station {
            id: "ra.pop".into(),
            name: "Pop Station".into(),
            is_live: false,
            format: lyra_core::StationFormat::Tracks,
            ..Station::default()
        };
        app.open_item(&lyra_core::Item::Station(track_station), "m".into());
        assert_eq!(
            app.queue.station().map(|s| s.station.id.as_str()),
            Some("ra.pop")
        );
        assert!(app.now.is_some());
        assert!(app.toast.is_none());

        let live_station = Station {
            id: "ra.am1".into(),
            name: "Apple Music 1".into(),
            is_live: true,
            format: lyra_core::StationFormat::Stream,
            ..Station::default()
        };
        app.open_item(&lyra_core::Item::Station(live_station), "m".into());
        assert_eq!(
            app.toast.as_ref().map(|t| t.text.as_str()),
            Some(LIVE_NOTICE)
        );
    }
}
