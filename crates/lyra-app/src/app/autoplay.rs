//! Apple Music continuous AutoPlay suggestions follow the user's queue without taking it over.
//!
//! Candidates from Apple's AutoPlay station (and multi-tier fallbacks when the primary station
//! fails or runs dry) are filtered against recently-heard history, scored with personal affinity
//! and exploration signals, and re-ranked for artist & album diversity spacing before entering
//! the queue. Rapid consecutive skips of AutoPlay suggestions trigger automatic station
//! re-seeding anchored on positive user seeds.

use std::collections::HashSet;

use lyra_core::{Item, PlayerState, Track};

use super::{Load, Lyra, is_favorite_songs};
use crate::backend::Backend;
use crate::queue::Repeat;
use crate::recommend::{
    DEFAULT_RECENT_COOLDOWN_SECS, RankContext, album_key, normalize_artist, normalize_genre,
    now_unix_secs, title_artist_key,
};

// MusicKit web keeps ten AutoPlay picks and waits on long explicit queues.
const TARGET: usize = 10;
const MAX_UPCOMING: usize = 50;
const MIN_FETCH_BATCH: usize = 16;
const MAX_LIBRARY_POOL: usize = 80;
const MAX_SIMILAR_ARTISTS: usize = 2;
const MAX_TIER3_CONTAINERS: usize = 2;

#[derive(Default)]
pub struct Recommendations {
    generation: u64,
    station: Option<String>,
    offset: usize,
    pub loading: bool,
    exhausted: bool,
    /// Consecutive transient AutoPlay fetch failures (drives retry backoff instead of
    /// permanently setting `exhausted = true`).
    transient_failures: u8,
    /// Earliest `Lyra::clock` time to retry after a transient failure.
    retry_after: f64,
    pub cleared: bool,
    advance_pending: bool,
    /// Track IDs entered into playback from AutoPlay suggestions in the current queue.
    autoplay_ids: HashSet<String>,
    /// True while `Lyra::now` is playing an AutoPlay suggestion.
    current_from_autoplay: bool,
    /// Next fallback tier to try (1 = Apple AutoPlay, 2 = seed artist, 3 = catalog search/home,
    /// 4 = local library/favorites pool).
    next_tier: u8,
    /// Positive seed IDs & tracks injected after skip-triggered re-seeding.
    reseed_override: Option<(Vec<String>, Vec<Track>)>,
}

struct AutoplayRequest {
    seeds: Vec<String>,
    station: Option<String>,
    offset: usize,
    fetch_limit: usize,
    start_tier: u8,
    seed_artist_ids: Vec<String>,
    seed_genres: Vec<String>,
    seed_artist_names: Vec<String>,
    queue_ids: HashSet<String>,
    preferred_exclude_ids: HashSet<String>,
    avoid_artists: HashSet<String>,
    library_pool: Vec<Track>,
}

struct AutoplayBatch {
    station: Option<String>,
    tracks: Vec<Track>,
    raw_fetched: usize,
    has_more: bool,
    next_tier: u8,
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

    pub(super) fn next_is_autoplay(&self) -> bool {
        self.queue.station().is_none()
            && self.repeat() == Repeat::Off
            && self.queue.remaining() == 0
            && self.queue.suggestion_count() > 0
    }

    pub(super) fn upcoming_index_is_autoplay(&self, k: usize) -> bool {
        self.queue.station().is_none()
            && self.repeat() == Repeat::Off
            && k >= self.queue.remaining()
    }

    pub(super) fn set_current_autoplay(&mut self, track: &Track, from_autoplay: bool) {
        self.recommendations.current_from_autoplay = from_autoplay;
        if from_autoplay {
            self.recommendations.autoplay_ids.insert(track.id.clone());
        }
    }

    pub(super) fn restore_current_autoplay(&mut self, track: &Track) {
        self.recommendations.current_from_autoplay =
            self.recommendations.autoplay_ids.contains(&track.id);
    }

    pub(super) fn current_from_autoplay(&self) -> bool {
        self.recommendations.current_from_autoplay
    }

    pub(super) fn reset_recommendations(&mut self) {
        self.queue.clear_suggestions();
        self.recommendations = Recommendations {
            generation: self.recommendations.generation.wrapping_add(1),
            next_tier: 1,
            ..Default::default()
        };
    }

    /// Records the playback outcome of a track and triggers AutoPlay station re-seeding
    /// when consecutive rapid skips of AutoPlay suggestions indicate a mismatched vibe.
    pub(super) fn note_playback_outcome(
        &mut self,
        track: &Track,
        listened_ms: u64,
        skipped: bool,
        from_autoplay: bool,
    ) -> bool {
        self.recommender
            .record_outcome(track, listened_ms, skipped, from_autoplay);
        self.persist_recommender();

        if self.recommender.should_reseed()
            && self.autoplay
            && self.queue.station().is_none()
            && self.repeat() == Repeat::Off
            && !self.recommendations.cleared
        {
            let (positive_ids, positive_tracks) = self.recommender.consume_reseed();
            self.queue.clear_suggestions();
            self.recommendations.generation = self.recommendations.generation.wrapping_add(1);
            self.recommendations.station = None;
            self.recommendations.offset = 0;
            self.recommendations.loading = false;
            self.recommendations.exhausted = false;
            self.recommendations.transient_failures = 0;
            self.recommendations.retry_after = 0.0;
            self.recommendations.next_tier = 1;
            self.recommendations.reseed_override =
                (!positive_ids.is_empty()).then_some((positive_ids, positive_tracks));
            self.refill_recommendations();
            return true;
        }
        false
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
            || self.offline_mode
            || self.queue.station().is_some()
            || self.repeat() != Repeat::Off
            || self.recommendations.cleared
            || self.recommendations.loading
            || self.recommendations.exhausted
            || self.clock < self.recommendations.retry_after
            || missing == 0
            || self.queue.remaining() > MAX_UPCOMING
            || (!self.be.mock && !self.settings.creds.signed_in())
        {
            return;
        }
        let (seeds, seed_tracks) = self.collect_autoplay_seeds();
        if seeds.is_empty() {
            return;
        }
        let request = self.build_autoplay_request(seeds, seed_tracks, missing);
        let generation = self.recommendations.generation;
        self.recommendations.loading = true;
        self.spawn(
            "autoplay",
            move |be| fetch_autoplay_batch(be, request),
            move |s, result| s.apply_autoplay_batch(generation, result),
        );
    }

    fn collect_autoplay_seeds(&self) -> (Vec<String>, Vec<Track>) {
        if let Some((ids, tracks)) = &self.recommendations.reseed_override
            && !ids.is_empty()
        {
            return (ids.clone(), tracks.clone());
        }
        let seeds = self.queue.autoplay_seeds();
        let mut seed_tracks = Vec::new();
        let mut seen = HashSet::new();
        let avoid = self.recommender.avoid_artists();
        for tr in self
            .now
            .iter()
            .chain(self.recommender.positive_seeds().iter().take(4))
        {
            let ak = normalize_artist(&tr.artist);
            if !avoid.contains(&ak) && seen.insert(tr.id.clone()) {
                seed_tracks.push(tr.clone());
            }
        }
        if seed_tracks.is_empty()
            && let Some(cur) = &self.now
        {
            seed_tracks.push(cur.clone());
        }
        (seeds, seed_tracks)
    }

    fn build_autoplay_request(
        &self,
        seeds: Vec<String>,
        seed_tracks: Vec<Track>,
        missing: usize,
    ) -> AutoplayRequest {
        let avoid_artists = self.recommender.avoid_artists().clone();
        let mut seed_artist_ids = Vec::new();
        let mut seed_genres = Vec::new();
        let mut seed_artist_names = Vec::new();
        let mut seen_aids = HashSet::new();
        let mut seen_genres = HashSet::new();
        let mut seen_anames = HashSet::new();

        for tr in &seed_tracks {
            let ak = normalize_artist(&tr.artist);
            if avoid_artists.contains(&ak) {
                continue;
            }
            if let Some(aid) = tr.artist_id.as_deref()
                && !aid.trim().is_empty()
                && seen_aids.insert(aid.to_string())
            {
                seed_artist_ids.push(aid.to_string());
            }
            if let Some(genre) = tr.genre.as_deref()
                && !genre.trim().is_empty()
                && seen_genres.insert(normalize_genre(genre))
            {
                seed_genres.push(genre.trim().to_string());
            }
            if !tr.artist.trim().is_empty() && seen_anames.insert(ak) {
                seed_artist_names.push(tr.artist.trim().to_string());
            }
        }

        let mut queue_ids: HashSet<String> = self.queue.track_ids().into_iter().collect();
        if let Some(cur) = &self.now {
            queue_ids.insert(cur.id.clone());
        }
        for tr in self.queue.upcoming_refs(MAX_UPCOMING + TARGET) {
            queue_ids.insert(tr.id.clone());
        }

        let now = now_unix_secs();
        let cutoff = now.saturating_sub(DEFAULT_RECENT_COOLDOWN_SECS);
        let mut preferred_exclude_ids = queue_ids.clone();
        for play in self.recommender.recent_plays() {
            if play.skipped || play.played_unix_secs >= cutoff {
                preferred_exclude_ids.insert(play.track_id.clone());
            }
        }

        let library_pool = self.snapshot_library_pool(&queue_ids, &seed_genres);
        let fetch_limit = (missing * 2).max(MIN_FETCH_BATCH);
        let start_tier = self.recommendations.next_tier.clamp(1, 4);

        AutoplayRequest {
            seeds,
            station: self.recommendations.station.clone(),
            offset: self.recommendations.offset,
            fetch_limit,
            start_tier,
            seed_artist_ids,
            seed_genres,
            seed_artist_names,
            queue_ids,
            preferred_exclude_ids,
            avoid_artists,
            library_pool,
        }
    }

    fn snapshot_library_pool(
        &self,
        queue_ids: &HashSet<String>,
        seed_genres: &[String],
    ) -> Vec<Track> {
        let wanted_genres: HashSet<String> =
            seed_genres.iter().map(|g| normalize_genre(g)).collect();
        let mut out = Vec::with_capacity(MAX_LIBRARY_POOL);
        let mut seen = HashSet::with_capacity(MAX_LIBRARY_POOL);

        fn push_if_valid(
            out: &mut Vec<Track>,
            seen: &mut HashSet<String>,
            queue_ids: &HashSet<String>,
            tr: &Track,
            cap: usize,
        ) {
            if out.len() >= cap
                || !tr.playable()
                || tr.is_music_video
                || tr.id.trim().is_empty()
                || queue_ids.contains(&tr.id)
                || !seen.insert(tr.id.clone())
            {
                return;
            }
            out.push(tr.clone());
        }

        // 1. Positive seeds and favorited tracks from library / Favorite Songs playlist.
        for tr in self.recommender.positive_seeds() {
            push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL / 2);
        }
        if let Some(songs) = self.lib_songs.ready() {
            for tr in songs {
                if self.favorites.contains(&tr.id) {
                    push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL / 2);
                }
            }
            // 2. Genre-matching library songs.
            if !wanted_genres.is_empty() {
                for tr in songs {
                    if tr
                        .genre
                        .as_deref()
                        .map(normalize_genre)
                        .is_some_and(|g| wanted_genres.contains(&g))
                    {
                        push_if_valid(
                            &mut out,
                            &mut seen,
                            queue_ids,
                            tr,
                            (MAX_LIBRARY_POOL * 3) / 4,
                        );
                    }
                }
            }
            // 3. Broad diverse sample across the rest of the library.
            let step = (songs.len() / MAX_LIBRARY_POOL).max(1);
            for tr in songs.iter().step_by(step) {
                push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL);
            }
            if out.len() < MAX_LIBRARY_POOL {
                for tr in songs {
                    push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL);
                }
            }
        }

        // 4. Cached Favorite Songs or other loaded library playlists / albums as fallback.
        if out.len() < MAX_LIBRARY_POOL {
            for pl in self.playlists.values().filter_map(Load::ready) {
                if is_favorite_songs(pl) || pl.is_library {
                    for tr in &pl.tracks {
                        push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL);
                    }
                }
            }
        }
        if out.len() < MAX_LIBRARY_POOL {
            for alb in self.albums.values().filter_map(Load::ready) {
                for tr in &alb.tracks {
                    push_if_valid(&mut out, &mut seen, queue_ids, tr, MAX_LIBRARY_POOL);
                }
            }
        }
        out
    }

    fn build_rank_context(&self, candidates: &[Track], limit: usize) -> RankContext {
        let mut ctx = RankContext {
            current_track_id: self.now.as_ref().map(|t| t.id.clone()),
            current_title_artist: self
                .now
                .as_ref()
                .map(|t| title_artist_key(&t.title, &t.artist))
                .filter(|k| !k.is_empty()),
            current_artist_key: self
                .now
                .as_ref()
                .map(|t| normalize_artist(&t.artist))
                .filter(|k| !k.is_empty()),
            current_album_key: self
                .now
                .as_ref()
                .map(|t| album_key(&t.album, &t.artist))
                .filter(|k| !k.is_empty()),
            favorite_ids: self.favorites.clone(),
            avoid_artists: self.recommender.avoid_artists().clone(),
            now_unix_secs: now_unix_secs(),
            limit,
            ..RankContext::default()
        };

        for id in self.queue.track_ids() {
            ctx.excluded_ids.insert(id);
        }

        let upcoming = self.queue.upcoming_refs(MAX_UPCOMING + TARGET);
        for tr in &upcoming {
            ctx.excluded_ids.insert(tr.id.clone());
            let tak = title_artist_key(&tr.title, &tr.artist);
            if !tak.is_empty() {
                ctx.upcoming_title_artists.insert(tak);
            }
        }

        // Preserve artist/album continuity right across the boundary where new suggestions attach.
        for tr in upcoming.iter().rev().take(3).rev() {
            let ak = normalize_artist(&tr.artist);
            if !ak.is_empty() {
                ctx.tail_artists.push(ak);
            }
            let alb = album_key(&tr.album, &tr.artist);
            if !alb.is_empty() {
                ctx.tail_albums.push(alb);
            }
        }

        // Seed artist & genre signals.
        let seed_source: Vec<&Track> = if let Some((_, tracks)) =
            &self.recommendations.reseed_override
            && !tracks.is_empty()
        {
            tracks.iter().collect()
        } else {
            self.now
                .iter()
                .chain(self.recommender.positive_seeds().iter().take(3))
                .collect()
        };
        for tr in seed_source {
            let ak = normalize_artist(&tr.artist);
            if !ak.is_empty() && !ctx.avoid_artists.contains(&ak) {
                ctx.seed_artists.insert(ak);
            }
            if let Some(g) = tr.genre.as_deref() {
                let gk = normalize_genre(g);
                if !gk.is_empty() {
                    ctx.seed_genres.insert(gk);
                }
            }
        }

        // Library & favorite artist/genre signals without cloning entire large libraries.
        if let Some(artists) = self.lib_artists.ready() {
            for ar in artists {
                let ak = normalize_artist(&ar.name);
                if !ak.is_empty() {
                    ctx.library_artists.insert(ak);
                }
            }
        }
        if let Some(albums) = self.lib_albums.ready() {
            for alb in albums {
                let ak = normalize_artist(&alb.artist);
                if !ak.is_empty() {
                    ctx.library_artists.insert(ak);
                }
            }
        }
        let cand_ids: HashSet<&str> = candidates.iter().map(|t| t.id.as_str()).collect();
        if let Some(songs) = self.lib_songs.ready() {
            for tr in songs {
                if cand_ids.contains(tr.id.as_str()) {
                    ctx.library_ids.insert(tr.id.clone());
                }
                if self.favorites.contains(&tr.id) {
                    let ak = normalize_artist(&tr.artist);
                    if !ak.is_empty() {
                        ctx.favorite_artists.insert(ak);
                    }
                    if let Some(g) = tr.genre.as_deref() {
                        let gk = normalize_genre(g);
                        if !gk.is_empty() {
                            ctx.favorite_genres.insert(gk);
                        }
                    }
                }
            }
        }
        if let Some(cur) = &self.now
            && self.favorites.contains(&cur.id)
        {
            let ak = normalize_artist(&cur.artist);
            if !ak.is_empty() {
                ctx.favorite_artists.insert(ak);
            }
            if let Some(g) = cur.genre.as_deref() {
                let gk = normalize_genre(g);
                if !gk.is_empty() {
                    ctx.favorite_genres.insert(gk);
                }
            }
        }

        ctx
    }

    fn apply_autoplay_batch(
        &mut self,
        generation: u64,
        result: lyra_core::Result<AutoplayBatch>,
    ) -> bool {
        if generation != self.recommendations.generation {
            return false;
        }
        self.recommendations.loading = false;
        let advance = std::mem::take(&mut self.recommendations.advance_pending);
        let batch = match result {
            Ok(batch) => {
                self.recommendations.transient_failures = 0;
                self.recommendations.retry_after = 0.0;
                batch
            }
            Err(err) => {
                log::warn!("Autoplay unavailable: {err}");
                self.note_session_error(&err);
                self.recommendations.transient_failures =
                    self.recommendations.transient_failures.saturating_add(1);
                let exp = u32::from(
                    self.recommendations
                        .transient_failures
                        .saturating_sub(1)
                        .min(4),
                );
                let backoff_secs = (5.0 * f64::from(1u32 << exp)).min(120.0);
                self.recommendations.retry_after = self.clock + backoff_secs;
                return true;
            }
        };
        if let Some(station) = batch.station {
            self.recommendations.station = Some(station);
            self.recommendations.offset += batch.raw_fetched;
            self.recommendations.reseed_override = None;
        } else {
            self.recommendations.station = None;
            self.recommendations.offset = 0;
        }
        self.recommendations.next_tier = batch.next_tier;

        let missing = TARGET.saturating_sub(self.queue.suggestion_count()).max(1);
        let ctx = self.build_rank_context(&batch.tracks, missing);
        let ranked = self.recommender.rank_candidates(batch.tracks, &ctx);
        let added = self.queue.suggest(ranked);
        // A one-song refill can contain a duplicate. Keep the same cursor
        // for the next track change, but never spin on an empty response.
        self.recommendations.exhausted =
            !batch.has_more || (added == 0 && self.queue.suggestion_count() == 0);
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

    #[cfg(test)]
    fn apply_recommendations(
        &mut self,
        generation: u64,
        result: lyra_core::Result<(String, lyra_core::StationTracks)>,
    ) -> bool {
        let mapped = result.map(|(station, page)| AutoplayBatch {
            station: Some(station),
            raw_fetched: page.tracks.len(),
            tracks: page.tracks,
            has_more: page.has_more,
            next_tier: 1,
        });
        self.apply_autoplay_batch(generation, mapped)
    }

    pub(super) fn wait_for_recommendations(&mut self) {
        self.recommendations.advance_pending = self.recommendations.loading;
    }
}

/// Counts `(fresh, relaxed)` usable tracks in `tracks`.
///
/// `relaxed` tracks are playable, non-video, and not already in the queue.
/// `fresh` tracks additionally avoid recently-heard/skipped IDs and avoided artists.
fn usable_counts(tracks: &[Track], req: &AutoplayRequest) -> (usize, usize) {
    let mut fresh = 0usize;
    let mut relaxed = 0usize;
    let mut seen = HashSet::with_capacity(tracks.len());
    for tr in tracks {
        if !tr.playable()
            || tr.is_music_video
            || tr.id.trim().is_empty()
            || req.queue_ids.contains(&tr.id)
            || !seen.insert(tr.id.as_str())
        {
            continue;
        }
        relaxed += 1;
        let ak = normalize_artist(&tr.artist);
        if !req.preferred_exclude_ids.contains(&tr.id)
            && (ak.is_empty() || !req.avoid_artists.contains(&ak))
        {
            fresh += 1;
        }
    }
    (fresh, relaxed)
}

/// Multi-tier AutoPlay fetcher executed on a background worker thread.
///
/// - Tier 1: Apple `autoplay_station` + `autoplay_tracks` using positive seeds.
/// - Tier 2: Seed artist's top songs (+ up to 2 similar artists' top songs).
/// - Tier 3: Related catalog tracks via `search` (seed genre/artist) + `home` / `recently_played`.
/// - Tier 4: Local library / favorites pool fallback (or `library_songs(0)` when snapshot empty).
fn fetch_autoplay_batch(be: &Backend, req: AutoplayRequest) -> lyra_core::Result<AutoplayBatch> {
    let mut relaxed_backup: Vec<Track> = Vec::new();
    let mut last_err: Option<lyra_core::Error> = None;

    // Tier 1: Apple AutoPlay station.
    if req.start_tier <= 1 {
        let station_res = match &req.station {
            Some(id) => Ok(id.clone()),
            None => be.catalog.autoplay_station(&req.seeds),
        };
        match station_res {
            Ok(id) => match be.catalog.autoplay_tracks(&id, req.offset, req.fetch_limit) {
                Ok(page) => {
                    let raw_fetched = page.tracks.len();
                    let (fresh, relaxed) = usable_counts(&page.tracks, &req);
                    if fresh > 0 {
                        return Ok(AutoplayBatch {
                            station: Some(id),
                            tracks: page.tracks,
                            raw_fetched,
                            has_more: true,
                            next_tier: if page.has_more { 1 } else { 2 },
                        });
                    }
                    if relaxed > 0 {
                        relaxed_backup.extend(page.tracks);
                    }
                }
                Err(err) => last_err = Some(err),
            },
            Err(err) => last_err = Some(err),
        }
    }

    // Tier 2: Seed artist's top songs (+ similar artists for diversity).
    if req.start_tier <= 2 && !req.seed_artist_ids.is_empty() {
        let mut tracks = Vec::new();
        let mut similar_ids = Vec::new();
        let mut seen_aids: HashSet<String> = req.seed_artist_ids.iter().cloned().collect();
        for artist_id in req.seed_artist_ids.iter().take(2) {
            match be.catalog.artist(artist_id) {
                Ok(artist) => {
                    tracks.extend(artist.top_songs);
                    for sim in artist.similar_artists {
                        let ak = normalize_artist(&sim.name);
                        if !req.avoid_artists.contains(&ak) && seen_aids.insert(sim.id.clone()) {
                            similar_ids.push(sim.id);
                        }
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }
        for sim_id in similar_ids.into_iter().take(MAX_SIMILAR_ARTISTS) {
            if let Ok(sim_artist) = be.catalog.artist(&sim_id) {
                tracks.extend(sim_artist.top_songs);
            }
        }
        let (fresh, relaxed) = usable_counts(&tracks, &req);
        if fresh > 0 {
            return Ok(AutoplayBatch {
                station: None,
                tracks,
                raw_fetched: 0,
                has_more: true,
                next_tier: 3,
            });
        }
        if relaxed > 0 {
            relaxed_backup.extend(tracks);
        }
    }

    let has_seed_signal = !req.seed_artist_ids.is_empty()
        || !req.seed_genres.is_empty()
        || !req.seed_artist_names.is_empty();

    // Tier 3: Catalog search (seed genre / non-avoided seed artist) + Home / Recently Played.
    if req.start_tier <= 3 && has_seed_signal {
        let mut tracks = Vec::new();
        let queries: Vec<&str> = req
            .seed_genres
            .iter()
            .map(String::as_str)
            .chain(req.seed_artist_names.iter().map(String::as_str))
            .take(2)
            .collect();
        for query in queries {
            match be.catalog.search(query) {
                Ok(res) => {
                    tracks.extend(res.songs);
                    for item in res.top {
                        if let Item::Track(t) = item {
                            tracks.push(t);
                        }
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }

        let (fresh_so_far, _) = usable_counts(&tracks, &req);
        if fresh_so_far < 4 {
            let mut album_ids = Vec::new();
            let mut playlist_ids = Vec::new();
            let mut collect_item = |item: Item, out: &mut Vec<Track>| match item {
                Item::Track(t) => out.push(t),
                Item::Album(a) => {
                    if !a.tracks.is_empty() {
                        out.extend(a.tracks);
                    } else if album_ids.len() < MAX_TIER3_CONTAINERS {
                        album_ids.push(a.id);
                    }
                }
                Item::Playlist(p) => {
                    if !p.tracks.is_empty() {
                        out.extend(p.tracks);
                    } else if playlist_ids.len() < MAX_TIER3_CONTAINERS {
                        playlist_ids.push(p.id);
                    }
                }
                Item::Artist(_) | Item::Station(_) => {}
            };
            match be.catalog.home() {
                Ok(shelves) => {
                    for shelf in shelves {
                        for item in shelf.items.into_iter().take(6) {
                            collect_item(item, &mut tracks);
                        }
                    }
                }
                Err(err) => last_err = Some(err),
            }
            if let Ok(recent) = be.catalog.recently_played() {
                for item in recent.into_iter().take(6) {
                    collect_item(item, &mut tracks);
                }
            }
            let (fresh_after_items, _) = usable_counts(&tracks, &req);
            if fresh_after_items < 4 {
                for id in playlist_ids.into_iter().take(MAX_TIER3_CONTAINERS) {
                    if let Ok(pl) = be.catalog.playlist(&id) {
                        tracks.extend(pl.tracks);
                    }
                }
                for id in album_ids.into_iter().take(MAX_TIER3_CONTAINERS) {
                    if let Ok(alb) = be.catalog.album(&id) {
                        tracks.extend(alb.tracks);
                    }
                }
            }
        }

        let (fresh, relaxed) = usable_counts(&tracks, &req);
        if fresh > 0 {
            return Ok(AutoplayBatch {
                station: None,
                tracks,
                raw_fetched: 0,
                has_more: true,
                next_tier: 4,
            });
        }
        if relaxed > 0 {
            relaxed_backup.extend(tracks);
        }
    }

    // Tier 4: Local library / favorites pool fallback.
    if req.start_tier <= 4 {
        let mut tracks = req.library_pool.clone();
        if tracks.is_empty()
            && has_seed_signal
            && let Ok(songs) = be.catalog.library_songs(0)
        {
            tracks = songs;
        }
        let (fresh, relaxed) = usable_counts(&tracks, &req);
        if fresh > 0 {
            return Ok(AutoplayBatch {
                station: None,
                tracks,
                raw_fetched: 0,
                has_more: false,
                next_tier: 5,
            });
        }
        if relaxed > 0 {
            relaxed_backup.extend(tracks);
        }
    }

    if !relaxed_backup.is_empty() {
        return Ok(AutoplayBatch {
            station: None,
            tracks: relaxed_backup,
            raw_fetched: 0,
            has_more: false,
            next_tier: 5,
        });
    }

    Err(last_err.unwrap_or(lyra_core::Error::NotFound))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::queue::Start;
    use crate::{app::Saved, backend::Backend};
    use lyra_core::{
        Album, Artist, Catalog, Error, LibraryAdd, Lyrics, Playlist, SearchResults, Shelf,
        StationTracks, Track,
    };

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

    // ── New Wave 2B AutoPlay tests ───────────────────────────────────────────

    fn mk_track(id: &str, title: &str, artist: &str, album: &str, genre: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            artist_id: Some(format!("ar-{}", normalize_artist(artist))),
            genre: Some(genre.into()),
            duration_ms: 200_000,
            ..Track::default()
        }
    }

    struct ScriptedCatalog {
        station_calls: AtomicUsize,
        fail_station: bool,
        empty_station: bool,
        fail_artist: bool,
        fail_search_and_home: bool,
        station_tracks_v1: Vec<Track>,
        station_tracks_v2: Vec<Track>,
        artist_tracks: Vec<Track>,
        search_tracks: Vec<Track>,
        library_tracks: Vec<Track>,
    }

    impl Default for ScriptedCatalog {
        fn default() -> Self {
            Self {
                station_calls: AtomicUsize::new(0),
                fail_station: false,
                empty_station: false,
                fail_artist: false,
                fail_search_and_home: false,
                station_tracks_v1: Vec::new(),
                station_tracks_v2: Vec::new(),
                artist_tracks: Vec::new(),
                search_tracks: Vec::new(),
                library_tracks: Vec::new(),
            }
        }
    }

    impl Catalog for ScriptedCatalog {
        fn home(&self) -> lyra_core::Result<Vec<Shelf>> {
            if self.fail_search_and_home {
                return Err(Error::Network("home offline".into()));
            }
            Ok(vec![Shelf {
                id: "home".into(),
                title: "Home".into(),
                items: self
                    .search_tracks
                    .iter()
                    .cloned()
                    .map(Item::Track)
                    .collect(),
            }])
        }
        fn search(&self, _: &str) -> lyra_core::Result<SearchResults> {
            if self.fail_search_and_home {
                return Err(Error::Network("search offline".into()));
            }
            Ok(SearchResults {
                songs: self.search_tracks.clone(),
                ..Default::default()
            })
        }
        fn suggestions(&self, _: &str) -> lyra_core::Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn album(&self, _: &str) -> lyra_core::Result<Album> {
            Err(Error::NotFound)
        }
        fn playlist(&self, _: &str) -> lyra_core::Result<Playlist> {
            Err(Error::NotFound)
        }
        fn artist(&self, id: &str) -> lyra_core::Result<Artist> {
            if self.fail_artist {
                return Err(Error::NotFound);
            }
            Ok(Artist {
                id: id.into(),
                name: "Seed Artist".into(),
                top_songs: self.artist_tracks.clone(),
                ..Artist::default()
            })
        }
        fn lyrics(&self, _: &str) -> lyra_core::Result<Lyrics> {
            Err(Error::NotFound)
        }
        fn library_playlists(&self) -> lyra_core::Result<Vec<Playlist>> {
            Ok(Vec::new())
        }
        fn library_albums(&self) -> lyra_core::Result<Vec<Album>> {
            Ok(Vec::new())
        }
        fn library_songs(&self, _: usize) -> lyra_core::Result<Vec<Track>> {
            Ok(self.library_tracks.clone())
        }
        fn recently_played(&self) -> lyra_core::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn recently_added(&self) -> lyra_core::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn add_to_library(&self, _: LibraryAdd, _: &str) -> lyra_core::Result<()> {
            Ok(())
        }
        fn library_artists(&self) -> lyra_core::Result<Vec<Artist>> {
            Ok(Vec::new())
        }
        fn library_artist(&self, _: &str) -> lyra_core::Result<Artist> {
            Err(Error::NotFound)
        }
        fn made_for_you(&self) -> lyra_core::Result<Vec<Playlist>> {
            Ok(Vec::new())
        }
        fn image(&self, _: &str) -> lyra_core::Result<Vec<u8>> {
            Err(Error::NotFound)
        }
        fn autoplay_station(&self, _ids: &[String]) -> lyra_core::Result<String> {
            let n = self.station_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail_station {
                return Err(Error::NotFound);
            }
            Ok(format!("station-v{n}"))
        }
        fn autoplay_tracks(
            &self,
            id: &str,
            offset: usize,
            _limit: usize,
        ) -> lyra_core::Result<StationTracks> {
            if self.empty_station || offset > 0 {
                return Ok(StationTracks::default());
            }
            let tracks = if id == "station-v1" {
                self.station_tracks_v1.clone()
            } else {
                self.station_tracks_v2.clone()
            };
            Ok(StationTracks {
                has_more: false,
                tracks,
            })
        }
    }

    fn app_with_catalog(cat: Arc<ScriptedCatalog>) -> Lyra {
        let mut be = Backend::mock();
        be.catalog = cat;
        let mut app = Lyra::new(be, Saved::default());
        app.sync = true;
        app
    }

    #[test]
    fn consecutive_fast_skips_of_autoplay_tracks_reseed_away_from_disliked_artist() {
        let cat = Arc::new(ScriptedCatalog {
            station_tracks_v1: vec![
                mk_track("bad-1", "Clash 1", "Disliked Band", "Noise 1", "Rock"),
                mk_track("bad-2", "Clash 2", "Disliked Band", "Noise 2", "Rock"),
                mk_track("bad-3", "Clash 3", "Disliked Band", "Noise 3", "Rock"),
            ],
            station_tracks_v2: vec![
                mk_track("bad-4", "Clash 4", "Disliked Band", "Noise 4", "Rock"),
                mk_track("good-1", "Calm 1", "Fresh Artist A", "Warm A", "Ambient"),
                mk_track("good-2", "Calm 2", "Fresh Artist B", "Warm B", "Ambient"),
            ],
            ..Default::default()
        });
        let mut app = app_with_catalog(cat.clone());
        let anchor = mk_track("anchor", "Golden", "Loved Artist", "Home Album", "Ambient");
        app.play_tracks(vec![anchor], Start::Track(0));
        assert_eq!(app.recommendations.station.as_deref(), Some("station-v1"));
        assert_eq!(cat.station_calls.load(Ordering::SeqCst), 1);

        // Advance from explicit anchor into AutoPlay pick 1 (does not trigger reseed).
        app.progress.sync(180_000.0, 200_000.0, true, app.clock);
        app.next();
        assert_eq!(app.now.as_ref().unwrap().id, "bad-1");
        assert!(app.current_from_autoplay());
        assert_eq!(app.recommendations.station.as_deref(), Some("station-v1"));

        // Fast-skip AutoPlay pick 1 at 5s -> streak = 1, advances to AutoPlay pick 2.
        app.progress.sync(5_000.0, 200_000.0, true, app.clock);
        app.next();
        assert_eq!(app.now.as_ref().unwrap().id, "bad-2");
        assert_eq!(app.recommender.consecutive_autoplay_skips(), 1);
        assert_eq!(app.recommendations.station.as_deref(), Some("station-v1"));

        // Fast-skip AutoPlay pick 2 at 6s -> streak = 2 -> re-seeds station-v2, drops bad-3,
        // filters out bad-4 by Disliked Band, and immediately advances into Fresh Artist picks!
        app.progress.sync(6_000.0, 200_000.0, true, app.clock);
        app.next();
        assert_eq!(cat.station_calls.load(Ordering::SeqCst), 2);
        assert_eq!(app.recommendations.station.as_deref(), Some("station-v2"));
        let playing = app.now.as_ref().unwrap();
        assert!(
            playing.id == "good-1" || playing.id == "good-2",
            "expected fresh re-seeded pick, got {}",
            playing.id
        );
        let upcoming = app.queue.upcoming(10);
        assert!(
            upcoming
                .iter()
                .all(|t| normalize_artist(&t.artist) != "disliked band"),
            "disliked band must be rotated out after re-seeding: {upcoming:?}"
        );
    }

    #[test]
    fn multi_tier_fallback_recovers_from_empty_or_failing_autoplay_station() {
        // Tier 2 fallback: autoplay_station errors, seed artist's top songs fill ranked queue.
        let cat_tier2 = Arc::new(ScriptedCatalog {
            fail_station: true,
            artist_tracks: vec![
                mk_track("t2-a1", "One", "Artist X", "Alb 1", "Electronic"),
                mk_track("t2-a2", "Two", "Artist X", "Alb 1", "Electronic"),
                mk_track("t2-b1", "Three", "Artist Y", "Alb 2", "Electronic"),
                mk_track("t2-c1", "Four", "Artist Z", "Alb 3", "Electronic"),
            ],
            ..Default::default()
        });
        let mut app2 = app_with_catalog(cat_tier2);
        app2.play_tracks(
            vec![mk_track(
                "seed-2",
                "Seed",
                "Artist X",
                "Alb 0",
                "Electronic",
            )],
            Start::Track(0),
        );
        let up2 = app2.queue.upcoming(10);
        assert_eq!(up2.len(), 4);
        assert_ne!(normalize_artist(&up2[0].artist), "artist x");

        // Tier 3 fallback: autoplay_station empty AND artist fails -> catalog search recovers.
        let cat_tier3 = Arc::new(ScriptedCatalog {
            empty_station: true,
            fail_artist: true,
            search_tracks: vec![
                mk_track("t3-1", "Search A", "Band A", "LP A", "Electronic"),
                mk_track("t3-2", "Search B", "Band B", "LP B", "Electronic"),
                mk_track("t3-3", "Search C", "Band C", "LP C", "Electronic"),
            ],
            ..Default::default()
        });
        let mut app3 = app_with_catalog(cat_tier3);
        app3.play_tracks(
            vec![mk_track(
                "i.uploaded",
                "Demo Tape",
                "Local Act",
                "Demos",
                "Electronic",
            )],
            Start::Track(0),
        );
        let up3 = app3.queue.upcoming(10);
        assert_eq!(up3.len(), 3);
        assert!(up3.iter().any(|t| t.id == "t3-1"));

        // Tier 4 fallback: ALL catalog endpoints fail -> local library pool keeps AutoPlay going!
        let cat_tier4 = Arc::new(ScriptedCatalog {
            fail_station: true,
            fail_artist: true,
            fail_search_and_home: true,
            ..Default::default()
        });
        let mut app4 = app_with_catalog(cat_tier4);
        app4.lib_songs = Load::Ready(vec![
            mk_track(
                "lib-1",
                "Lib One",
                "Lib Artist 1",
                "Lib Alb 1",
                "Electronic",
            ),
            mk_track(
                "lib-2",
                "Lib Two",
                "Lib Artist 2",
                "Lib Alb 2",
                "Electronic",
            ),
            mk_track("lib-3", "Lib Three", "Lib Artist 3", "Lib Alb 3", "Pop"),
        ]);
        app4.play_tracks(
            vec![mk_track(
                "i.obscure",
                "Obscure",
                "Indie",
                "Bootleg",
                "Electronic",
            )],
            Start::Track(0),
        );
        let up4 = app4.queue.upcoming(10);
        assert_eq!(up4.len(), 3);
        assert_eq!(up4[0].genre.as_deref(), Some("Electronic"));
        // Diversity spacing still applies across Tier 4 tracks.
        for pair in up4.windows(2) {
            assert_ne!(
                normalize_artist(&pair[0].artist),
                normalize_artist(&pair[1].artist)
            );
        }
    }

    #[test]
    fn autoplay_dedupes_deluxe_copies_and_enforces_artist_diversity() {
        let cat = Arc::new(ScriptedCatalog {
            station_tracks_v1: vec![
                mk_track(
                    "dup-1",
                    "Signal (Deluxe Edition)",
                    "Neon Tides",
                    "Arcade Deluxe",
                    "Electronic",
                ),
                mk_track("a1", "Drift", "Artist A", "LP A", "Electronic"),
                mk_track("a2", "Echo", "Artist A", "LP A", "Electronic"),
                mk_track(
                    "a2-single",
                    "Echo - Single",
                    "Artist A",
                    "Echo - Single",
                    "Electronic",
                ),
                mk_track("b1", "Pulse", "Artist B", "LP B", "Electronic"),
                mk_track("c1", "Wave", "Artist C", "LP C", "Electronic"),
            ],
            ..Default::default()
        });
        let mut app = app_with_catalog(cat);
        let playing = mk_track("orig-1", "Signal", "Neon Tides", "Arcade", "Electronic");
        app.play_tracks(vec![playing], Start::Track(0));
        let upcoming = app.queue.upcoming(10);
        // Deluxe duplicate of currently playing "Signal" and "- Single" duplicate of "Echo" are removed.
        assert!(upcoming.iter().all(|t| t.id != "dup-1"), "{upcoming:?}");
        assert_eq!(
            upcoming
                .iter()
                .filter(|t| crate::recommend::normalize_title(&t.title) == "echo")
                .count(),
            1
        );
        // Consecutive suggestions never repeat the same artist.
        for pair in upcoming.windows(2) {
            assert_ne!(
                normalize_artist(&pair[0].artist),
                normalize_artist(&pair[1].artist),
                "consecutive same-artist suggestions: {upcoming:?}"
            );
        }
    }

    #[test]
    fn transient_autoplay_error_backs_off_and_recovers_without_permanently_exhausting() {
        let mut app = player();
        app.play_tracks(vec![seed()], Start::Track(0));
        app.reset_recommendations();
        app.clock = 10.0;
        app.recommendations.loading = true;
        let generation = app.recommendations.generation;

        // Single transient error must NOT set exhausted = true, and sets retry backoff.
        assert!(app.apply_recommendations(generation, Err(Error::Network("timeout".into()))));
        assert!(!app.recommendations.loading);
        assert!(
            !app.recommendations.exhausted,
            "single transient error must not permanently exhaust AutoPlay"
        );
        assert!(app.recommendations.retry_after >= 15.0);

        // Before backoff elapses, refill_recommendations waits.
        app.clock = 12.0;
        app.refill_recommendations();
        assert_eq!(app.queue.suggestion_count(), 0);

        // Once backoff elapses, refill_recommendations retries and recovers!
        app.clock = 16.0;
        app.refill_recommendations();
        assert!(app.queue.suggestion_count() > 0);
        assert_eq!(app.recommendations.transient_failures, 0);
    }
}
