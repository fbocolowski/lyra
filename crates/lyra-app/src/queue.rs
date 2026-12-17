//! The play queue: an ordered list of tracks, a cursor, shuffle and repeat. Pure data, no I/O.

use crate::station::StationSession;
use lyra_core::Track;
use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

/// How a new queue starts. Shuffle and repeat are session settings.
/// A track click keeps the current mode and pins that song. The paired collection
/// buttons explicitly choose listed order (Play) or a random first song (Shuffle).
/// Stations suspend both modes until the next non-station queue.
/// While shuffled, Play Next and Play Last prepend or append to the manual requests
/// immediately after the current song. Repeat All reshuffles the entire collection
/// including those requests, avoiding an immediate replay across cycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Track(usize),
    Play,
    Shuffle,
}

#[derive(Clone, Debug, Default)]
pub struct Queue {
    tracks: Vec<Track>,
    // Suggestions become history only when reached. Manual additions always precede them.
    suggested: VecDeque<Track>,
    /// Play order: indices into `tracks`.
    order: Vec<usize>,
    /// Position in `order`.
    pos: Option<usize>,
    /// Exclusive end of manual requests in the current shuffled order.
    manual_end: usize,
    /// Only a committed station session can suspend the user's playback modes.
    station: Option<StationSession>,
    shuffle: bool,
    pub repeat: Repeat,
    seed: u64,
}

impl Queue {
    pub fn station(&self) -> Option<&StationSession> {
        self.station.as_ref()
    }

    pub fn station_mut(&mut self) -> Option<&mut StationSession> {
        self.station.as_mut()
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle && self.station.is_none()
    }

    pub fn repeat(&self) -> Repeat {
        if self.station.is_some() {
            Repeat::Off
        } else {
            self.repeat
        }
    }

    pub fn set(&mut self, tracks: Vec<Track>, start: Start) {
        self.station = None;
        let selected = match start {
            Start::Track(index) => Some(index),
            Start::Play => {
                self.shuffle = false;
                None
            }
            Start::Shuffle => {
                self.shuffle = true;
                None
            }
        };
        self.replace_tracks(tracks, selected);
    }

    pub fn set_station(&mut self, session: StationSession, tracks: Vec<Track>) {
        self.station = Some(session);
        self.replace_tracks(tracks, None);
    }

    fn replace_tracks(&mut self, tracks: Vec<Track>, selected: Option<usize>) {
        self.suggested.clear();
        self.tracks = tracks;
        self.reset_order(selected);
    }

    fn reset_order(&mut self, start: Option<usize>) {
        self.manual_end = 0;
        self.order = (0..self.tracks.len()).collect();
        if self.tracks.is_empty() {
            self.pos = None;
            return;
        }
        let start = start.map(|i| i.min(self.tracks.len() - 1));
        if self.shuffle() {
            if let Some(i) = start {
                self.order.swap(0, i);
            }
            let skip = usize::from(start.is_some());
            shuffle_indices(&mut self.order[skip..], &mut self.seed, self.tracks.len());
            self.pos = Some(0);
        } else {
            self.pos = Some(start.unwrap_or(0));
        }
    }

    pub fn current(&self) -> Option<&Track> {
        self.pos
            .and_then(|p| self.order.get(p))
            .map(|&i| &self.tracks[i])
    }

    pub fn remaining(&self) -> usize {
        self.pos.map_or(0, |p| self.order.len() - p - 1)
    }

    /// MusicKit uses up to ten songs, in playback order, when starting AutoPlay.
    pub fn autoplay_seeds(&self) -> Vec<String> {
        self.order[self.order.len().saturating_sub(10)..]
            .iter()
            .map(|&i| &self.tracks[i])
            .filter(|track| !track.is_music_video && !track.id.is_empty())
            .map(|track| track.id.clone())
            .collect()
    }

    pub fn suggestion_count(&self) -> usize {
        self.suggested.len()
    }

    pub fn clear_suggestions(&mut self) {
        self.suggested.clear();
    }

    pub fn suggest(&mut self, tracks: Vec<Track>) -> usize {
        let mut known: HashSet<_> = self
            .tracks
            .iter()
            .chain(&self.suggested)
            .map(|t| t.id.clone())
            .collect();
        let before = self.suggested.len();
        self.suggested.extend(tracks.into_iter().filter(|t| {
            !t.id.trim().is_empty() && !t.is_music_video && known.insert(t.id.clone())
        }));
        self.suggested.len() - before
    }

    pub fn can_next(&self) -> bool {
        let Some(p) = self.pos else { return false };
        p + 1 < self.order.len()
            || !self.suggested.is_empty()
            || (self.repeat() != Repeat::Off && !self.order.is_empty())
    }

    pub fn can_prev(&self) -> bool {
        let Some(p) = self.pos else { return false };
        p > 0 || (self.repeat() == Repeat::All && !self.order.is_empty())
    }

    /// The next track for the Next button: wraps under `Repeat::All` and `Repeat::One`.
    pub fn next(&mut self) -> Option<&Track> {
        let p = self.pos?;
        if p + 1 < self.order.len() {
            self.pos = Some(p + 1);
        } else if self.repeat() != Repeat::Off {
            if self.shuffle() {
                self.reshuffle_after_current()?;
            } else {
                self.pos = Some(0);
            }
        } else {
            let track = self.suggested.pop_front()?;
            self.insert_at(self.order.len(), vec![track]);
            self.pos = Some(p + 1);
        }
        self.current()
    }

    /// The Previous button's target (the caller restarts the track instead when it has played
    /// for more than a few seconds). `None` when the play head does not move, so the caller can
    /// seek to the start instead of reopening the same song.
    pub fn prev(&mut self) -> Option<&Track> {
        let p = self.pos?;
        if p > 0 {
            self.pos = Some(p - 1);
        } else if self.repeat() == Repeat::All && self.order.len() > 1 {
            self.pos = Some(self.order.len() - 1);
        } else {
            return None;
        }
        self.current()
    }

    /// What plays when the current track ends on its own.
    pub fn on_ended(&mut self) -> Option<&Track> {
        if self.repeat() == Repeat::One {
            return self.current();
        }
        self.next()
    }

    /// Tracks after the current one, in play order (for prefetch and Up Next).
    pub fn upcoming(&self, n: usize) -> Vec<Track> {
        let Some(p) = self.pos else { return Vec::new() };
        let mut out: Vec<Track> = self
            .order
            .iter()
            .skip(p + 1)
            .take(n)
            .map(|&i| self.tracks[i].clone())
            .collect();
        if self.repeat() == Repeat::Off {
            out.extend(self.suggested.iter().take(n - out.len()).cloned());
            return out;
        }
        if out.len() >= n {
            return out;
        }
        // Repeat one replays the current song when it ends. Show that when nothing else follows,
        // so Up Next is not empty on the last track of a looping song.
        if self.repeat() == Repeat::One {
            if out.is_empty()
                && let Some(cur) = self.current()
            {
                out.push(cur.clone());
            }
            return out;
        }
        // Repeat all. A shuffled cycle does not wrap this order: the song that just finished
        // is reshuffled to the end of a new cycle, so listing `order[0..]` would be a lie.
        if self.shuffle() {
            if out.is_empty()
                && let Some((order, pos, _)) = self.planned_shuffle()
            {
                out.extend(
                    order
                        .iter()
                        .skip(pos)
                        .take(n)
                        .map(|&i| self.tracks[i].clone()),
                );
            }
            return out;
        }
        out.extend(
            self.order
                .iter()
                .take(n - out.len())
                .map(|&i| self.tracks[i].clone()),
        );
        out
    }

    /// Jumps to the `k`th upcoming track (0 = the next one). `None` when `k` is not in
    /// [`Self::upcoming`], so a click cannot restart the song that is already playing.
    pub fn jump_upcoming(&mut self, k: usize) -> Option<&Track> {
        let p = self.pos?;
        let len = self.order.len();
        if len == 0 {
            return None;
        }
        let after = len - p - 1;
        if k < after {
            self.pos = Some(p + 1 + k);
            return self.current();
        }
        let into = k - after;
        match self.repeat() {
            Repeat::Off => {
                if into >= self.suggested.len() {
                    return None;
                }
                let reached = self.suggested.drain(..=into).collect();
                self.insert_at(self.order.len(), reached);
                self.pos = Some(p + 1 + k);
                self.current()
            }
            Repeat::One => {
                if after == 0 && into == 0 {
                    self.current()
                } else {
                    None
                }
            }
            Repeat::All if self.shuffle() => {
                if after != 0 {
                    return None;
                }
                let (order, pos, seed) = self.planned_shuffle()?;
                let dest = pos + into;
                if dest >= order.len() {
                    return None;
                }
                self.manual_end = 0;
                self.order = order;
                self.seed = seed;
                self.pos = Some(dest);
                self.current()
            }
            Repeat::All => {
                if into < len {
                    self.pos = Some(into);
                    self.current()
                } else {
                    None
                }
            }
        }
    }

    fn remove_promoted(&mut self, tracks: &[Track]) {
        self.suggested
            .retain(|s| !tracks.iter().any(|t| t.id == s.id));
    }

    /// Puts `tracks` right after the current one, in the order given. The same song may already
    /// be queued: each copy is its own entry.
    pub fn play_next(&mut self, tracks: Vec<Track>) {
        let at = self.pos.map_or(self.order.len(), |p| p + 1);
        if self.shuffle() {
            self.manual_end = self.manual_end.max(at) + tracks.len();
        }
        self.insert_at(at, tracks);
    }

    pub fn track_ids(&self) -> Vec<String> {
        self.tracks.iter().map(|track| track.id.clone()).collect()
    }

    /// Append to the manual queue before resuming the shuffled collection.
    pub fn play_last(&mut self, tracks: Vec<Track>) {
        let at = if self.shuffle() {
            let end = self.manual_end.max(self.pos.map_or(0, |p| p + 1));
            self.manual_end = end + tracks.len();
            end
        } else {
            self.order.len()
        };
        self.insert_at(at, tracks);
    }

    fn insert_at(&mut self, at: usize, tracks: Vec<Track>) {
        self.remove_promoted(&tracks);
        let start = self.tracks.len();
        self.tracks.extend(tracks);
        self.order.splice(at..at, start..self.tracks.len());
    }

    /// Turns shuffle on or off, keeping the current track playing.
    pub fn set_shuffle(&mut self, on: bool) {
        if self.station.is_some() || on == self.shuffle {
            return;
        }
        self.shuffle = on;
        let Some(p) = self.pos else { return };
        self.reset_order(Some(self.order[p]));
    }

    /// New shuffle cycle after `current` finishes. The song that just ended sits at index 0 so
    /// Previous can return to it, and again at the end so this cycle still plays it. The play
    /// head starts at 1 (or 0 when it is the only song) so it is not repeated immediately.
    fn planned_shuffle(&self) -> Option<(Vec<usize>, usize, u64)> {
        let p = self.pos?;
        if self.order.is_empty() {
            return None;
        }
        let cur = self.order[p];
        let mut rest: Vec<usize> = (0..self.tracks.len()).filter(|&i| i != cur).collect();
        let mut seed = self.seed;
        shuffle_indices(&mut rest, &mut seed, self.tracks.len());
        if rest.is_empty() {
            return Some((vec![cur], 0, seed));
        }
        let mut order = Vec::with_capacity(rest.len() + 2);
        order.push(cur);
        order.extend(rest);
        order.push(cur);
        Some((order, 1, seed))
    }

    fn reshuffle_after_current(&mut self) -> Option<usize> {
        let (order, pos, seed) = self.planned_shuffle()?;
        self.manual_end = 0;
        self.order = order;
        self.seed = seed;
        self.pos = Some(pos);
        Some(pos)
    }
}

fn shuffle_indices(order: &mut [usize], seed: &mut u64, track_len: usize) {
    // xorshift64*: deterministic per queue, plenty for a playlist.
    if *seed == 0 {
        *seed = RandomState::new().hash_one(track_len).max(1);
    }
    for i in (1..order.len()).rev() {
        *seed ^= *seed >> 12;
        *seed ^= *seed << 25;
        *seed ^= *seed >> 27;
        let r = seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
        order.swap(i, (r % (i as u64 + 1)) as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded_queue(seed: u64) -> Queue {
        Queue {
            seed,
            ..Queue::default()
        }
    }

    fn tracks(n: usize) -> Vec<Track> {
        (0..n)
            .map(|i| Track {
                id: format!("t{i}"),
                ..Default::default()
            })
            .collect()
    }
    fn id(q: &Queue) -> &str {
        &q.current().unwrap().id
    }

    #[test]
    fn plays_in_order_and_stops_at_the_end() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Track(1));
        assert_eq!(id(&q), "t1");
        assert_eq!(q.next().unwrap().id, "t2");
        assert!(q.next().is_none());
        assert_eq!(q.prev().unwrap().id, "t1");
    }

    #[test]
    fn repeat_all_wraps_and_repeat_one_replays() {
        let mut q = Queue::default();
        q.set(tracks(2), Start::Track(1));
        q.repeat = Repeat::All;
        assert_eq!(q.next().unwrap().id, "t0");
        q.repeat = Repeat::One;
        assert_eq!(q.on_ended().unwrap().id, "t0");
    }

    #[test]
    fn shuffle_all_varies_the_first_track_and_visits_every_track_once() {
        let mut first = HashSet::new();
        for seed in 1..=16 {
            let mut q = seeded_queue(seed);
            q.set(tracks(8), Start::Shuffle);
            assert!(q.shuffle());
            first.insert(id(&q).to_owned());
            let mut played = vec![id(&q).to_owned()];
            while let Some(track) = q.next() {
                played.push(track.id.clone());
            }
            played.sort();
            assert_eq!(played, q.track_ids());
        }
        assert!(first.len() > 1, "shuffle always started with {first:?}");
    }

    #[test]
    fn shuffle_respects_an_explicit_first_track() {
        let mut q = seeded_queue(1);
        q.set_shuffle(true);
        q.set(tracks(8), Start::Track(0));
        assert_eq!(id(&q), "t0");
        q.set(tracks(8), Start::Track(3));
        assert_eq!(id(&q), "t3");
        assert!(q.shuffle());
        assert_eq!(q.remaining(), 7);
        q.set(tracks(1), Start::Track(0));
        assert!(q.shuffle(), "a single search result keeps the mode");
        q.set(tracks(8), Start::Play);
        assert!(!q.shuffle());
        assert_eq!(q.order, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn manual_requests_precede_the_rest_of_the_shuffle() {
        let mut q = seeded_queue(1);
        q.set(tracks(5), Start::Shuffle);
        let tail = q.upcoming(4);
        q.play_last(tracks(8)[5..7].to_vec());
        q.play_next(vec![tracks(9)[8].clone()]);
        q.play_last(vec![tracks(8)[7].clone()]);
        for expected in ["t8", "t5", "t6", "t7"] {
            assert_eq!(q.next().unwrap().id, expected);
        }
        assert_eq!(q.upcoming(4), tail);
        assert!(q.shuffle());
    }

    #[test]
    fn shuffle_keeps_the_current_track_and_visits_every_track_once() {
        let mut q = seeded_queue(1);
        q.set(tracks(8), Start::Track(3));
        q.set_shuffle(true);
        assert_eq!(id(&q), "t3");
        let mut seen = vec![q.current().unwrap().id.clone()];
        while let Some(t) = q.next() {
            seen.push(t.id.clone());
        }
        let last = seen.last().unwrap().clone();
        seen.sort();
        assert_eq!(seen, (0..8).map(|i| format!("t{i}")).collect::<Vec<_>>());
        q.set_shuffle(false);
        assert_eq!(id(&q), last, "turning shuffle off keeps the playing track");
    }

    #[test]
    fn autoplay_uses_the_last_ten_in_play_order() {
        let mut q = seeded_queue(1);
        q.set(tracks(15), Start::Track(0));
        assert_eq!(
            q.autoplay_seeds(),
            (5..15).map(|i| format!("t{i}")).collect::<Vec<_>>()
        );
        q.set_shuffle(true);
        let ordered = q.upcoming(14);
        assert_eq!(
            q.autoplay_seeds(),
            ordered[4..]
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn upcoming_lists_what_follows() {
        let mut q = Queue::default();
        q.set(tracks(4), Start::Track(1));
        let up: Vec<_> = q.upcoming(2).into_iter().map(|t| t.id).collect();
        assert_eq!(up, ["t2", "t3"]);
    }

    #[test]
    fn play_next_and_play_last_queue_copies_around_the_current_track() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Track(1));
        let extra = tracks(1);
        q.play_next(extra.clone());
        q.play_last(extra.clone());
        q.play_next(tracks(2)[1..].to_vec());
        let ids: Vec<String> = q.upcoming(10).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["t1", "t0", "t2", "t0"]);
        assert_eq!(id(&q), "t1");
        assert_eq!(q.next().map(|t| t.id.clone()).as_deref(), Some("t1"));
    }

    #[test]
    fn can_next_and_can_prev_reflect_bounds_and_repeat() {
        let mut q = Queue::default();
        assert!(!q.can_next());
        assert!(!q.can_prev());

        q.set(tracks(2), Start::Track(0));
        assert!(q.can_next());
        assert!(!q.can_prev());

        assert!(q.next().is_some());
        assert!(!q.can_next());
        assert!(q.can_prev());

        q.repeat = Repeat::All;
        assert!(q.can_next());
        assert!(q.can_prev());

        q.set(tracks(2), Start::Track(0));
        q.repeat = Repeat::All;
        assert!(q.can_next());
        assert!(q.can_prev());

        q.repeat = Repeat::One;
        assert!(q.can_next());
        assert!(!q.can_prev());
    }

    #[test]
    fn previous_at_the_start_does_not_pretend_to_move() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Track(0));
        assert!(q.prev().is_none());
        assert_eq!(id(&q), "t0");

        q.repeat = Repeat::All;
        assert_eq!(q.prev().unwrap().id, "t2");
    }

    #[test]
    fn repeat_all_jump_follows_the_wrap_up_next_shows() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Track(2));
        q.repeat = Repeat::All;
        let up: Vec<_> = q.upcoming(2).into_iter().map(|t| t.id).collect();
        assert_eq!(up, ["t0", "t1"]);
        assert_eq!(q.jump_upcoming(0).unwrap().id, "t0");

        q.set(tracks(3), Start::Track(2));
        q.repeat = Repeat::All;
        assert_eq!(q.jump_upcoming(1).unwrap().id, "t1");
        assert!(
            q.jump_upcoming(5).is_none(),
            "a click past Up Next must not restart the current song"
        );
        assert_eq!(id(&q), "t1");
    }

    #[test]
    fn repeat_one_on_the_last_track_shows_itself_as_next() {
        let mut q = Queue::default();
        q.set(tracks(2), Start::Track(1));
        q.repeat = Repeat::One;
        let up: Vec<_> = q.upcoming(2).into_iter().map(|t| t.id).collect();
        assert_eq!(up, ["t1"]);
        assert_eq!(q.jump_upcoming(0).unwrap().id, "t1");
        assert_eq!(q.on_ended().unwrap().id, "t1");
    }

    #[test]
    fn shuffle_repeat_plays_every_track_each_cycle_and_up_next_matches() {
        let mut q = seeded_queue(1);
        q.set(tracks(5), Start::Shuffle);
        q.repeat = Repeat::All;
        for _ in 0..4 {
            q.next().unwrap();
        }
        let ended = id(&q).to_string();
        let predicted: Vec<_> = q.upcoming(5).into_iter().map(|t| t.id).collect();
        assert_eq!(predicted.len(), 5, "Up Next dropped songs: {predicted:?}");
        assert_ne!(
            predicted[0], ended,
            "shuffle repeat listed an immediate replay"
        );

        let mut played = Vec::new();
        for _ in 0..5 {
            played.push(q.next().unwrap().id.clone());
        }
        assert_eq!(
            played, predicted,
            "Up Next did not match what actually played"
        );
        let mut sorted = played.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted,
            (0..5).map(|i| format!("t{i}")).collect::<Vec<_>>(),
            "shuffle repeat skipped a song: {played:?}"
        );
    }
}
