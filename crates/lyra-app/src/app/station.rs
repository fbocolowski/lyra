//! Radio stations, personal/seed station creation, and track-station refill.

use lyra_core::{Station, StationTracks};

use super::{Load, Lyra, Page, PendingPlay};
use crate::backend::Backend;
use crate::station::{LIVE_NOTICE, StationSession};

impl Lyra {
    pub fn station_loading(&self, id: &str) -> bool {
        matches!(&self.pending_play, Some(PendingPlay::Station { id: Some(pending) }) if pending == id)
    }

    fn note_station_notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.page != Page::Radio {
            self.show_error_toast(msg.clone());
        }
        self.station_notice = Some(msg);
    }

    fn reject_live_station(&mut self) {
        self.station_notice = Some(LIVE_NOTICE.to_string());
        self.show_info_toast(LIVE_NOTICE);
    }

    /// Plays a catalog station. Live and `format: "stream"` stations are held in the
    /// playbar without a fake song list. Track stations queue a page and refill it.
    pub fn play_station(&mut self, id: &str) {
        if let Some(station) = self.lookup_station(id) {
            self.open_station(station);
            return;
        }
        let id = id.to_string();
        self.request_station(Some(id.clone()), move |be| be.catalog.station(&id));
    }

    /// `GET /v1/catalog/{storefront}/songs/{id}/station`, then play it.
    pub fn create_station_from_song(&mut self, id: &str) {
        let id = id.trim().to_string();
        if id.is_empty() {
            return;
        }
        self.request_station(None, move |be| be.catalog.station_for_song(&id));
    }

    /// `GET /v1/catalog/{storefront}/artists/{id}/station`, then play it.
    pub fn create_station_from_artist(&mut self, id: &str) {
        let id = id.trim().to_string();
        if id.is_empty() {
            return;
        }
        self.request_station(None, move |be| be.catalog.station_for_artist(&id));
    }

    /// Albums have no documented station relationship. Uses the album's artist station,
    /// or a song station when the album has no artist id.
    pub fn create_station_from_album(&mut self, id: &str) {
        let Some(album) = self.albums.get(id).and_then(Load::ready) else {
            return;
        };
        if let Some(artist) = album.artist_id.clone() {
            self.create_station_from_artist(&artist);
            return;
        }
        if let Some(song) = album
            .tracks
            .iter()
            .find(|track| track.playable())
            .map(|track| track.id.clone())
        {
            self.create_station_from_song(&song);
        }
    }

    fn lookup_station(&self, id: &str) -> Option<Station> {
        let home = self.radio.ready()?;
        home.live
            .iter()
            .chain(home.personal.iter())
            .chain(home.recent.iter())
            .chain(home.genres.iter().flat_map(|genre| genre.stations.iter()))
            .find(|station| station.id == id)
            .cloned()
    }

    pub(crate) fn open_station(&mut self, station: Station) {
        if station.is_stream() {
            self.reject_live_station();
            return;
        }
        self.request_station(Some(station.id.clone()), move |_| Ok(station));
    }

    /// A candidate station owns only a pending request. Playback, AutoPlay and
    /// refills belong to the current queue until the first page is usable.
    fn request_station(
        &mut self,
        id: Option<String>,
        lookup: impl FnOnce(&Backend) -> lyra_core::Result<Station> + Send + 'static,
    ) {
        if self.offline_mode {
            self.show_error_toast("Turn off Offline Mode to play radio stations.");
            return;
        }
        self.station_seq = self.station_seq.wrapping_add(1);
        let generation = self.station_seq;
        self.pending_play = Some(PendingPlay::Station { id });
        self.spawn(
            "station",
            move |be| {
                let station = lookup(be)?;
                let page = if station.is_stream() {
                    StationTracks::default()
                } else {
                    be.catalog.station_tracks(&station.id, 0)?
                };
                Ok((station, page))
            },
            move |s, result| s.finish_station(generation, result),
        );
    }

    fn finish_station(
        &mut self,
        generation: u64,
        result: lyra_core::Result<(Station, StationTracks)>,
    ) -> bool {
        if generation != self.station_seq
            || !matches!(self.pending_play, Some(PendingPlay::Station { .. }))
        {
            return false;
        }
        self.pending_play = None;
        match result {
            Ok((station, _)) if station.is_stream() => self.reject_live_station(),
            Ok((station, page)) => self.activate_station(station, page),
            Err(err) => self.note_station_notice(err.to_string()),
        }
        true
    }

    fn activate_station(&mut self, station: Station, page: StationTracks) {
        if station.is_stream() {
            self.reject_live_station();
            return;
        }
        let next_offset = page.tracks.len();
        // A fresh station may legitimately share songs with the previous queue.
        let tracks = crate::station::unseen(&[], page.tracks);
        if tracks.is_empty() {
            self.note_station_notice("This station has no songs to play.");
            return;
        }
        self.note_search_in_use();
        self.reset_recommendations();
        self.station_notice = None;
        self.want_art(station.artwork.as_ref(), crate::art::LARGE);
        self.want_arts(
            tracks.iter().map(|t| t.artwork.as_ref()),
            crate::art::SMALL,
            8,
        );
        self.queue.set_station(
            StationSession {
                station,
                generation: self.station_seq,
                next_offset,
                has_more: page.has_more,
                loading: false,
            },
            tracks,
        );
        self.start_current(lyra_core::play::EndReason::SkipForward);
    }

    fn apply_station_refill(
        &mut self,
        generation: u64,
        result: lyra_core::Result<StationTracks>,
    ) -> bool {
        let Some(session) = self
            .queue
            .station_mut()
            .filter(|s| s.generation == generation && s.loading)
        else {
            return false;
        };
        session.loading = false;
        let page = match result {
            Ok(page) => page,
            Err(err) => {
                log::warn!("station refill failed: {err}");
                self.note_session_error(&err);
                return true;
            }
        };
        session.next_offset = session.next_offset.saturating_add(page.tracks.len());
        session.has_more = page.has_more && !page.tracks.is_empty();
        let tracks = crate::station::unseen(&self.queue.track_ids(), page.tracks);
        if tracks.is_empty() {
            if self.status.state == lyra_core::PlayerState::Ended && self.now.is_none() {
                self.maybe_refill_station();
            }
        } else {
            self.want_arts(
                tracks.iter().map(|t| t.artwork.as_ref()),
                crate::art::SMALL,
                8,
            );
            self.queue.append_station_tracks(tracks);
            if self.status.state == lyra_core::PlayerState::Ended && self.now.is_none() {
                self.next();
            } else {
                self.prefetch();
                self.sync_mpris();
            }
        }
        true
    }

    pub(super) fn maybe_refill_station(&mut self) {
        if self.offline_mode {
            return;
        }
        let upcoming = self.queue.station_remaining();
        let Some(session) = self.queue.station_mut() else {
            return;
        };
        if session.station.is_stream()
            || !crate::station::should_refill(upcoming, session.has_more, session.loading)
        {
            return;
        }
        let id = session.station.id.clone();
        let generation = session.generation;
        // The mock slices by this index. Apple's next-tracks POST has no offset.
        let offset = session.next_offset;
        session.loading = true;
        self.spawn(
            "station-refill",
            move |be| be.catalog.station_tracks(&id, offset),
            move |s, result| s.apply_station_refill(generation, result),
        );
    }

    pub(super) fn stream_hold(&self) -> bool {
        self.queue
            .station()
            .is_some_and(|session| session.station.is_stream())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::queue::{Repeat, Start};

    // Without a window handle, the worker does not start. Deliver its result
    // explicitly so we can exercise playback while the request is pending.
    fn pending(app: &mut Lyra, id: &str) -> u64 {
        app.sync = false;
        app.play_station(id);
        app.sync = true;
        assert!(app.station_loading(id));
        app.station_seq
    }

    #[test]
    fn station_skips_disabled_entries_but_counts_them_for_pagination() {
        use lyra_core::{Availability, Track};
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        let blocked = Track {
            id: "x".into(),
            availability: Availability::Unavailable,
            ..Default::default()
        };
        let page = |tracks| StationTracks {
            tracks,
            has_more: true,
        };
        app.activate_station(Station::default(), page(vec![blocked.clone()]));
        assert!(app.queue.station().is_none());
        assert!(app.station_notice.is_some());
        let song = |id: &str| Track {
            id: id.into(),
            ..Default::default()
        };
        app.activate_station(Station::default(), page(vec![blocked.clone(), song("1")]));
        assert_eq!(app.queue.current().unwrap().id, "1");
        let session = app.queue.station_mut().unwrap();
        session.loading = true;
        let generation = session.generation;
        app.apply_station_refill(generation, Ok(page(vec![blocked, song("2")])));
        assert_eq!(app.queue.station().unwrap().next_offset, 4);
        assert_eq!(app.queue.next().unwrap().id, "2");
    }

    #[test]
    fn late_station_refill_advances_after_a_catalog_rejection() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        let page = |id: &str| StationTracks {
            tracks: vec![lyra_core::Track {
                id: id.into(),
                ..Default::default()
            }],
            has_more: false,
        };
        let mut first = page("gone");
        first.has_more = true;
        app.activate_station(Station::default(), first);
        let generation = app.queue.station().unwrap().generation;
        app.sync = false;
        app.finish_play(app.play_seq, 0, Err(lyra_core::Error::SongUnavailable));
        assert!(app.queue.station().unwrap().loading);
        assert!(app.now.is_none());
        let mut blocked = page("blocked");
        blocked.has_more = true;
        blocked.tracks[0].availability = lyra_core::Availability::Unavailable;
        app.apply_station_refill(generation, Ok(blocked));
        let session = app.queue.station().unwrap();
        assert_eq!(session.next_offset, 2);
        assert!(session.loading);
        app.sync = true;
        app.apply_station_refill(generation, Ok(page("ready")));
        assert_eq!(app.now.as_ref().unwrap().id, "ready");
    }

    #[test]
    fn empty_first_page_preserves_playing_station() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.play_station("ra.pop");
        let before = app.queue.station().cloned().unwrap();
        let request = pending(&mut app, "empty");
        assert_eq!(app.queue.station(), Some(&before));
        for _ in 0..6 {
            app.next();
        }
        assert!(app.queue.station().unwrap().next_offset > before.next_offset);
        let active = app.queue.station().cloned();
        let now = app.now.clone();
        let empty = Station {
            id: "empty".into(),
            ..Station::default()
        };
        assert!(app.finish_station(request, Ok((empty, StationTracks::default()))));
        assert_eq!(
            app.station_notice.as_deref(),
            Some("This station has no songs to play.")
        );
        assert!(!app.station_loading("empty"));
        assert_eq!(app.queue.station(), active.as_ref());
        assert_eq!(app.now, now);
    }

    #[test]
    fn clicking_live_station_preserves_current_playback_and_shows_toast() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct StopSpy {
            inner: lyra_core::mock::MockPlayback,
            stops: AtomicUsize,
        }
        impl lyra_core::Playback for StopSpy {
            fn play(
                &self,
                t: &lyra_core::Track,
                p: lyra_core::PlaybackPref,
                at: u64,
            ) -> lyra_core::Result<lyra_core::StreamQuality> {
                self.inner.play(t, p, at)
            }
            fn pause(&self) -> lyra_core::Result<()> {
                self.inner.pause()
            }
            fn resume(&self) -> lyra_core::Result<()> {
                self.inner.resume()
            }
            fn stop(&self) -> lyra_core::Result<()> {
                self.stops.fetch_add(1, Ordering::SeqCst);
                self.inner.stop()
            }
            fn seek(&self, ms: u64) -> lyra_core::Result<()> {
                self.inner.seek(ms)
            }
            fn set_volume(&self, v: u8) -> lyra_core::Result<()> {
                self.inner.set_volume(v)
            }
            fn status(&self) -> lyra_core::Result<lyra_core::PlayerStatus> {
                self.inner.status()
            }
            fn prefetch(
                &self,
                up: &[lyra_core::Track],
                p: lyra_core::PlaybackPref,
            ) -> lyra_core::Result<()> {
                self.inner.prefetch(up, p)
            }
            fn lossless_status(&self) -> lyra_core::Result<lyra_core::LosslessStatus> {
                self.inner.lossless_status()
            }
            fn drm_sign_in(&self, a: &str, p: &str) -> lyra_core::Result<lyra_core::DrmAuthStep> {
                self.inner.drm_sign_in(a, p)
            }
            fn drm_submit_code(&self, c: &str) -> lyra_core::Result<lyra_core::DrmAuthStep> {
                self.inner.drm_submit_code(c)
            }
            fn drm_sign_out(&self) -> lyra_core::Result<()> {
                self.inner.drm_sign_out()
            }
            fn set_credentials(&self, c: &lyra_core::Credentials) -> lyra_core::Result<()> {
                self.inner.set_credentials(c)
            }
        }

        let spy = Arc::new(StopSpy::default());
        let mut app = Lyra::new(Backend::with_playback(spy.clone()), Saved::default());
        app.sync = true;
        app.go(Page::Radio);
        app.play_album("album-0", Start::Play);
        let playing_id = app.now.as_ref().unwrap().id.clone();
        let queue_ids = app.queue.track_ids();

        // 1. Direct open_station on a live stream station must NOT stop playback or touch queue.
        let live = Station {
            id: "ra.am1".into(),
            name: "Apple Music 1".into(),
            is_live: true,
            format: lyra_core::StationFormat::Stream,
            ..Station::default()
        };
        app.open_station(live.clone());
        assert_eq!(
            app.now.as_ref().map(|t| t.id.as_str()),
            Some(playing_id.as_str())
        );
        assert_eq!(app.status.state, lyra_core::PlayerState::Playing);
        assert_eq!(app.queue.track_ids(), queue_ids);
        assert!(app.queue.station().is_none());
        assert_eq!(spy.stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            app.toast.as_ref().map(|t| t.text.as_str()),
            Some(LIVE_NOTICE)
        );
        assert_eq!(
            app.toast.as_ref().map(|t| t.kind),
            Some(crate::app::ToastKind::Info)
        );

        // 2. play_station on a cached live station short-circuits without spawning or stopping.
        app.toast = None;
        app.sync = false;
        app.play_station("ra.am1");
        app.sync = true;
        assert!(!app.station_loading("ra.am1"));
        assert_eq!(
            app.now.as_ref().map(|t| t.id.as_str()),
            Some(playing_id.as_str())
        );
        assert_eq!(spy.stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            app.toast.as_ref().map(|t| t.text.as_str()),
            Some(LIVE_NOTICE)
        );

        // 3. Async finish_station resolving an uncached ID to a live stream station must ALSO
        // leave playback undisturbed.
        app.toast = None;
        let req = pending(&mut app, "ra.uncached-live");
        assert!(app.finish_station(req, Ok((live, StationTracks::default()))));
        assert_eq!(
            app.now.as_ref().map(|t| t.id.as_str()),
            Some(playing_id.as_str())
        );
        assert_eq!(app.status.state, lyra_core::PlayerState::Playing);
        assert_eq!(app.queue.track_ids(), queue_ids);
        assert!(app.queue.station().is_none());
        assert_eq!(spy.stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            app.toast.as_ref().map(|t| t.text.as_str()),
            Some(LIVE_NOTICE)
        );
    }

    #[test]
    fn failed_station_refill_keeps_has_more_and_retries_later() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.play_station("ra.pop");
        let generation = app.queue.station().unwrap().generation;
        app.sync = false;
        for _ in 0..6 {
            app.next();
        }
        assert!(app.queue.station().unwrap().loading);
        assert!(app.queue.station().unwrap().has_more);

        // One transient refill error must NOT permanently disable future refills.
        assert!(
            app.apply_station_refill(generation, Err(lyra_core::Error::Network("blip".into())))
        );
        let session = app.queue.station().unwrap();
        assert!(!session.loading);
        assert!(
            session.has_more,
            "single transient error must not permanently set has_more = false"
        );

        // Subsequent refill attempt succeeds cleanly.
        app.sync = true;
        app.maybe_refill_station();
        assert!(app.queue.track_ids().len() > 8);
    }

    #[test]
    fn normal_queue_stays_interactive_until_a_station_can_take_over() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.play_album("album-0", Start::Play);
        let request = pending(&mut app, "ra.pop");
        assert!(app.queue.station().is_none());
        app.toggle_shuffle();
        app.cycle_repeat();
        app.next();
        let now = app.now.clone();
        assert!(app.finish_station(request, Err(lyra_core::Error::NotFound)));
        assert!(app.queue.shuffle());
        assert_eq!(app.repeat(), Repeat::All);
        assert_eq!(app.now, now);
        assert!(app.queue.station().is_none());
    }

    #[test]
    fn reopening_a_station_accepts_its_songs_but_ignores_the_old_refill() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        let mut start_refill = || {
            app.sync = true;
            app.play_station("ra.pop");
            app.sync = false;
            for _ in 0..6 {
                app.next();
            }
            let session = app.queue.station().unwrap();
            assert!(session.loading);
            session.generation
        };
        let old = start_refill();
        let current = start_refill();
        assert_ne!(old, current);
        assert!(!app.apply_station_refill(old, Err(lyra_core::Error::NotFound)));
        assert!(app.queue.station().unwrap().loading);
        let page = app.be.catalog.station_tracks("ra.pop", 8).unwrap();
        assert!(app.apply_station_refill(current, Ok(page)));
        assert_eq!(app.queue.track_ids().len(), 16);
    }

    #[test]
    fn late_responses_cannot_replace_a_newer_request_or_queue() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        let first = pending(&mut app, "ra.pop");
        let second = pending(&mut app, "ra.pop");
        let station = app.be.catalog.station("ra.pop").unwrap();
        let page = app.be.catalog.station_tracks("ra.pop", 0).unwrap();
        assert!(!app.finish_station(first, Ok((station.clone(), page.clone()))));
        assert!(app.station_loading("ra.pop"));
        app.play_album("album-0", Start::Play);
        assert!(!app.finish_station(second, Ok((station, page))));
        assert!(app.queue.station().is_none());
        assert!(!app.station_loading("ra.pop"));
    }

    #[test]
    fn station_refill_appends_after_user_queued_tracks_and_refills_on_station_remaining() {
        use lyra_core::Track;
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        let song = |id: &str| Track {
            id: id.into(),
            title: id.into(),
            ..Default::default()
        };
        let station = Station {
            id: "ra.pop".into(),
            name: "Pop Station".into(),
            is_live: false,
            format: lyra_core::StationFormat::Tracks,
            ..Station::default()
        };
        app.activate_station(
            station,
            StationTracks {
                tracks: vec![song("s0"), song("s1"), song("s2"), song("s3")],
                has_more: true,
            },
        );
        assert_eq!(app.queue.station_remaining(), 3);

        // User queues songs ahead of station tracks.
        app.play_next(vec![song("u1")]);
        app.play_last(vec![song("u2")]);
        app.play_next(vec![song("u3")]);
        assert_eq!(
            app.queue
                .upcoming(10)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["u3", "u1", "u2", "s1", "s2", "s3"]
        );

        // Simulate a station refill page containing a duplicate of a user-queued track.
        let generation = app.queue.station().unwrap().generation;
        app.queue.station_mut().unwrap().loading = true;
        assert!(app.apply_station_refill(
            generation,
            Ok(StationTracks {
                tracks: vec![song("u1"), song("s4"), song("s5")],
                has_more: true,
            }),
        ));
        assert_eq!(
            app.queue
                .upcoming(10)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec!["u3", "u1", "u2", "s1", "s2", "s3", "s4", "s5"]
        );
        assert_eq!(app.queue.station_user_queued(), 3);
        assert_eq!(app.queue.station_remaining(), 5);

        // Even with several user-queued songs pending, refill still triggers once remaining
        // station tracks reach REFILL_AT.
        app.sync = false;
        // Advance past u3, u1, u2, s1, s2, s3 -> now on s3 with [s4, s5] left (2 station tracks).
        // First queue 4 more user tracks while on s2 so total remaining > REFILL_AT when s3 starts.
        for _ in 0..5 {
            app.next();
        }
        assert_eq!(app.now.as_ref().unwrap().id, "s2");
        assert!(!app.queue.station().unwrap().loading);
        app.play_last(vec![song("u4"), song("u5"), song("u6")]);
        assert_eq!(app.queue.station_remaining(), 3);
        // Advancing from s2 to u4 still has 3 station tracks left.
        app.next();
        assert_eq!(app.now.as_ref().unwrap().id, "u4");
        assert!(!app.queue.station().unwrap().loading);
        // Advance through u5, u6, into s3 (leaving [s4, s5] => station_remaining == 2 -> triggers refill).
        app.next();
        app.next();
        app.next();
        assert_eq!(app.now.as_ref().unwrap().id, "s3");
        assert!(app.queue.station().unwrap().loading);
    }
}

#[cfg(all(test, feature = "real"))]
#[test]
#[ignore = "uses the locally saved Apple Music account and continuous AutoPlay"]
fn live_song_recommendations() {
    use crate::queue::Start;
    use lyra_core::Catalog;
    let mut creds = crate::account::load().expect("saved Apple Music session");
    creds.developer_token = lyra_apple::AppleMusic::fetch_developer_token().unwrap();
    let catalog = lyra_apple::AppleMusic::new(creds);
    let results = catalog
        .search("Wish You Were Here Pink Floyd")
        .expect("search");
    let selected = results.songs.into_iter().next().expect("song result");
    let mut queue = crate::queue::Queue::default();
    queue.set(vec![selected], Start::Track(0));
    let station = catalog
        .autoplay_station(&queue.autoplay_seeds(), None)
        .expect("continuous station");
    let page = catalog
        .autoplay_tracks(&station, 0, 10)
        .expect("recommendations");
    let offset = page.tracks.len();
    let first = queue.suggest(page.tracks);
    assert!(first > 1);
    let picks = queue.upcoming(first);
    queue.jump_upcoming(0).unwrap();
    assert_eq!(queue.upcoming(first), picks[1..]);
    let next = catalog
        .autoplay_tracks(&station, offset, 1)
        .expect("refill");
    let added = queue.suggest(next.tracks);
    assert_eq!(added, 1, "replace just the consumed pick");
    assert_eq!(queue.upcoming(first - 1), picks[1..]);
    eprintln!("{first} recommendations and {added} more on refill");
}
