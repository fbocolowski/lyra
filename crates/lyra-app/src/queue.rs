//! The play queue: an ordered list of tracks, a cursor, shuffle and repeat. Pure data, no I/O.

use crate::station::StationSession;
use lyra_core::Track;
#[cfg(test)]
use std::collections::HashSet;
use std::collections::VecDeque;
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
    /// Tracks inserted by the user (`play_next` / `play_last`) while a track station is active.
    /// Kept aligned 1:1 with `tracks`.
    user_queued: Vec<bool>,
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

#[derive(Clone, Copy)]
pub enum QueueEdit {
    MoveTo(usize),
    Up,
    Down,
    Next,
    Last,
    Remove,
}

impl Queue {
    /// Discard unused backing entries so changing shuffle cannot restore removed songs.
    /// A shuffled repeat can reference the same index in both history and the tail.
    fn compact(&mut self) {
        let mut remap = vec![None; self.tracks.len()];
        for &i in &self.order {
            remap[i] = Some(0);
        }
        for (next, index) in remap.iter_mut().flatten().enumerate() {
            *index = next;
        }
        let mut keep = remap.iter();
        self.tracks.retain(|_| keep.next().unwrap().is_some());
        let mut keep_user = remap.iter();
        self.user_queued
            .retain(|_| keep_user.next().unwrap().is_some());
        for index in &mut self.order {
            *index = remap[*index].unwrap();
        }
    }

    pub fn clear_upcoming(&mut self) {
        self.order.truncate(self.pos.map_or(0, |p| p + 1));
        self.manual_end = 0;
        self.repeat = Repeat::Off;
        self.clear_suggestions();
        self.compact();
    }

    /// Only edit actual entries, never the preview of a future repeat cycle.
    pub fn edit_upcoming(&mut self, k: usize, id: &str, edit: QueueEdit) -> bool {
        let Some(p) = self.pos else { return false };
        if self.is_live_station() {
            return false;
        }
        let first = p + 1;
        if self.is_track_station() {
            let at = first + k;
            if at >= self.order.len()
                || !self.is_user_queued_entry(self.order[at])
                || self.tracks[self.order[at]].id != id
            {
                return false;
            }
            let (run_start, run_end) = self.station_user_queued_run(first, k);
            let destination = match edit {
                QueueEdit::MoveTo(to) => Some(to),
                QueueEdit::Up if k <= run_start => return false,
                QueueEdit::Up => Some(k - 1),
                QueueEdit::Down => Some(k.saturating_add(1)),
                _ => None,
            };
            if let Some(to) = destination {
                if to < run_start || to >= run_end {
                    return false;
                }
                let entry = self.order.remove(at);
                self.order.insert(first + to, entry);
                return true;
            }
            let index = self.order.remove(at);
            match edit {
                QueueEdit::Up | QueueEdit::Down | QueueEdit::MoveTo(_) => unreachable!(),
                QueueEdit::Remove => self.compact(),
                QueueEdit::Next => self.order.insert(first, index),
                QueueEdit::Last => {
                    let insert_at = self.station_user_queued_insert_at();
                    self.order.insert(insert_at, index);
                }
            }
            return true;
        }
        let remaining = self.remaining();
        // Reorders stay within the manual or AutoPlay section.
        let destination = match edit {
            QueueEdit::MoveTo(to) => Some(to),
            QueueEdit::Up if k == 0 => return false,
            QueueEdit::Up => Some(k - 1),
            QueueEdit::Down => Some(k.saturating_add(1)),
            _ => None,
        };
        let index = if k < remaining {
            let at = first + k;
            if self.tracks[self.order[at]].id != id {
                return false;
            }
            if let Some(to) = destination {
                if to >= remaining {
                    return false;
                }
                let entry = self.order.remove(at);
                self.order.insert(first + to, entry);
                return true;
            }
            if at < self.manual_end {
                self.manual_end -= 1;
            }
            self.order.remove(at)
        } else {
            let at = k - self.remaining();
            if self.repeat != Repeat::Off || self.suggested.get(at).is_none_or(|t| t.id != id) {
                return false;
            }
            if let Some(to) = destination {
                if to < remaining || to - remaining >= self.suggested.len() {
                    return false;
                }
                let entry = self.suggested.remove(at).unwrap();
                self.suggested.insert(to - remaining, entry);
                return true;
            }
            let song = self.suggested.remove(at).unwrap();
            if matches!(edit, QueueEdit::Remove) {
                return true;
            }
            self.tracks.push(song);
            self.user_queued.push(false);
            self.tracks.len() - 1
        };
        match edit {
            QueueEdit::Up | QueueEdit::Down | QueueEdit::MoveTo(_) => unreachable!(),
            QueueEdit::Remove => self.compact(),
            QueueEdit::Next => {
                self.order.insert(first, index);
                if self.shuffle() {
                    self.manual_end = self.manual_end.max(first) + 1;
                }
            }
            QueueEdit::Last => self.order.push(index),
        }
        true
    }

    pub fn station(&self) -> Option<&StationSession> {
        self.station.as_ref()
    }

    pub fn station_mut(&mut self) -> Option<&mut StationSession> {
        self.station.as_mut()
    }

    pub fn is_live_station(&self) -> bool {
        self.station
            .as_ref()
            .is_some_and(|session| session.station.is_stream())
    }

    pub fn is_track_station(&self) -> bool {
        self.station
            .as_ref()
            .is_some_and(|session| !session.station.is_stream())
    }

    fn is_user_queued_entry(&self, track_idx: usize) -> bool {
        self.user_queued.get(track_idx).copied().unwrap_or(false)
    }

    /// Number of user-queued upcoming tracks sitting immediately ahead of a track station's
    /// own upcoming songs (forming the leading `0..station_user_queued()` slice).
    pub fn station_user_queued(&self) -> usize {
        if !self.is_track_station() {
            return 0;
        }
        let first = self.pos.map_or(0, |p| p + 1);
        self.order.get(first..).map_or(0, |upcoming| {
            upcoming
                .iter()
                .take_while(|&&i| self.is_user_queued_entry(i))
                .count()
        })
    }

    /// Total number of upcoming user-queued tracks on a track station, including any sitting
    /// after rewound station history following Previous.
    pub fn station_user_queued_count(&self) -> usize {
        if !self.is_track_station() {
            return 0;
        }
        let first = self.pos.map_or(0, |p| p + 1);
        self.order.get(first..).map_or(0, |upcoming| {
            upcoming
                .iter()
                .filter(|&&i| self.is_user_queued_entry(i))
                .count()
        })
    }

    /// Insertion position in `self.order` for `play_last` on a track station: immediately after
    /// the last upcoming user-queued track (even if Previous rewound behind a station song),
    /// or right after `pos` when no user-queued tracks are pending.
    fn station_user_queued_insert_at(&self) -> usize {
        let first = self.pos.map_or(0, |p| p + 1);
        let after_last = self.order.get(first..).map_or(0, |upcoming| {
            upcoming
                .iter()
                .rposition(|&i| self.is_user_queued_entry(i))
                .map_or(0, |last| last + 1)
        });
        first + after_last
    }

    /// Contiguous `[start, end)` offset range in `order[first..]` of user-queued tracks
    /// containing offset `k`.
    fn station_user_queued_run(&self, first: usize, k: usize) -> (usize, usize) {
        let upcoming = self.order.get(first..).unwrap_or(&[]);
        let mut start = k;
        while start > 0 && self.is_user_queued_entry(upcoming[start - 1]) {
            start -= 1;
        }
        let mut end = k + 1;
        while end < upcoming.len() && self.is_user_queued_entry(upcoming[end]) {
            end += 1;
        }
        (start, end)
    }

    /// Clears only user-queued upcoming tracks on a track station, leaving the station's own
    /// upcoming tracks intact.
    pub fn clear_station_user_queued(&mut self) -> bool {
        if !self.is_track_station() {
            return false;
        }
        let Some(p) = self.pos else { return false };
        let first = p + 1;
        let before = self.order.len();
        let mut idx = first;
        while idx < self.order.len() {
            if self.is_user_queued_entry(self.order[idx]) {
                self.order.remove(idx);
            } else {
                idx += 1;
            }
        }
        if self.order.len() == before {
            return false;
        }
        self.compact();
        true
    }

    /// Number of station-owned upcoming tracks still waiting after the current song.
    pub fn station_remaining(&self) -> usize {
        if !self.is_track_station() {
            return 0;
        }
        let first = self.pos.map_or(0, |p| p + 1);
        self.order.get(first..).map_or(0, |upcoming| {
            upcoming
                .iter()
                .filter(|&&i| !self.user_queued.get(i).copied().unwrap_or(false))
                .count()
        })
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

    /// Reject a disabled row or an empty selection before disturbing the current session.
    pub fn set(&mut self, tracks: Vec<Track>, start: Start) -> bool {
        let playable = match start {
            Start::Track(i) => tracks.get(i).is_some_and(Track::playable),
            Start::Play | Start::Shuffle => tracks.iter().any(Track::playable),
        };
        if !playable {
            return false;
        }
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
        true
    }

    pub fn set_station(&mut self, session: StationSession, tracks: Vec<Track>) {
        self.station = Some(session);
        self.replace_tracks(tracks, None);
    }

    fn replace_tracks(&mut self, tracks: Vec<Track>, selected: Option<usize>) {
        self.suggested.clear();
        self.user_queued = vec![false; tracks.len()];
        self.tracks = tracks;
        self.reset_order(selected);
    }

    // Keep original indices for row clicks and station history. Only playable
    // indices may enter an order, including after shuffle toggles and wraps.
    fn playable_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.playable().then_some(i))
    }

    fn reset_order(&mut self, start: Option<usize>) {
        self.manual_end = 0;
        self.order = self.playable_indices().collect();
        if self.order.is_empty() {
            self.pos = None;
            return;
        }
        let start = start.and_then(|i| self.order.iter().position(|&index| index == i));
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

    /// The last song in play order that AutoPlay did not pick. Apple marks its own picks with
    /// the station they came from.
    pub fn last_added(&self) -> Option<&Track> {
        self.order
            .iter()
            .rev()
            .map(|&i| &self.tracks[i])
            .find(|track| !matches!(track.source, Some(lyra_core::PlaySource::Station(_))))
    }

    pub fn suggestion_count(&self) -> usize {
        self.suggested.len()
    }

    pub fn clear_suggestions(&mut self) {
        self.suggested.clear();
    }

    /// Adds Apple's picks in Apple's order, repeats included. Only songs that cannot play are
    /// left out.
    pub fn suggest(&mut self, tracks: Vec<Track>) -> usize {
        let before = self.suggested.len();
        self.suggested.extend(
            tracks
                .into_iter()
                .filter(|t| t.playable() && !t.id.trim().is_empty() && !t.is_music_video),
        );
        self.suggested.len() - before
    }

    pub fn can_next(&self) -> bool {
        self.pos.map_or(0, |p| p + 1) < self.order.len()
            || !self.suggested.is_empty()
            || (self.repeat() != Repeat::Off && !self.order.is_empty())
    }

    pub fn can_prev(&self) -> bool {
        let Some(p) = self.pos else { return false };
        p > 0 || (self.repeat() == Repeat::All && !self.order.is_empty())
    }

    /// The next track for the Next button: wraps under `Repeat::All` and `Repeat::One`.
    pub fn next(&mut self) -> Option<&Track> {
        // A rejected first song leaves the cursor before the first playable
        // entry, which may arrive later from a station or AutoPlay refill.
        let next = self.pos.map_or(0, |p| p + 1);
        if next < self.order.len() {
            self.pos = Some(next);
        } else if self.repeat() != Repeat::Off && !self.order.is_empty() {
            if self.shuffle() {
                self.reshuffle_after_current()?;
            } else {
                self.pos = Some(0);
            }
        } else {
            let track = self.suggested.pop_front()?;
            self.insert_at(self.order.len(), vec![track], false);
            self.pos = Some(next);
        }
        self.current()
    }

    /// Apple rejected the current song after the list was fetched. Remove every
    /// copy from this session, including the history entry in a shuffled repeat.
    pub fn skip_unavailable(&mut self) -> Option<&Track> {
        let p = self.pos?;
        let id = self.current()?.id.clone();
        for track in &mut self.tracks {
            if track.id == id {
                track.availability = lyra_core::Availability::Unavailable;
            }
        }
        let kept = |end| {
            self.order[..end]
                .iter()
                .filter(|&&i| self.tracks[i].playable())
                .count()
        };
        let next = kept(p);
        self.manual_end = kept(self.manual_end);
        self.order.retain(|&i| self.tracks[i].playable());
        self.pos = next.checked_sub(1);
        self.next()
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

    /// Peeks the track that [`Self::on_ended`] would play without mutating queue state.
    pub fn next_on_end(&self) -> Option<&Track> {
        if self.repeat() == Repeat::One {
            return self.current();
        }
        self.upcoming_refs(1).into_iter().next()
    }

    /// Adopts an upcoming track `id` that the playback engine already committed to seamlessly
    /// before a late queue edit reached the backend. Moves that entry immediately after the
    /// current position and advances to it without discarding other user-queued tracks.
    /// Returns `(track, from_autoplay)`.
    pub fn adopt_upcoming(&mut self, id: &str) -> Option<(Track, bool)> {
        if self.repeat() == Repeat::One || self.is_live_station() {
            return None;
        }
        let p = self.pos?;
        let first = p + 1;
        if let Some(rel) = self.order[first..]
            .iter()
            .position(|&idx| self.tracks[idx].id == id)
        {
            let at = first + rel;
            let entry = self.order.remove(at);
            self.order.insert(first, entry);
            if !self.is_track_station() && at >= self.manual_end && self.manual_end > first {
                self.manual_end += 1;
            }
            self.pos = Some(first);
            return self.current().cloned().map(|t| (t, false));
        }
        if self.repeat() == Repeat::Off
            && self.station.is_none()
            && let Some(idx) = self.suggested.iter().position(|t| t.id == id)
        {
            let track = self.suggested.remove(idx)?;
            self.insert_at(first, vec![track], false);
            if self.manual_end > first {
                self.manual_end += 1;
            }
            self.pos = Some(first);
            return self.current().cloned().map(|t| (t, true));
        }
        if self.repeat() == Repeat::All && self.station.is_none() {
            if !self.shuffle() {
                if let Some(idx) = self.order[..=p]
                    .iter()
                    .position(|&track_idx| self.tracks[track_idx].id == id)
                {
                    self.pos = Some(idx);
                    return self.current().cloned().map(|t| (t, false));
                }
            } else if self.remaining() == 0
                && let Some((mut order, pos, seed)) = self.planned_shuffle()
                && let Some(rel) = order[pos..]
                    .iter()
                    .position(|&track_idx| self.tracks[track_idx].id == id)
            {
                let entry = order.remove(pos + rel);
                order.insert(pos, entry);
                self.manual_end = 0;
                self.order = order;
                self.seed = seed;
                self.pos = Some(pos);
                return self.current().cloned().map(|t| (t, false));
            }
        }
        None
    }

    /// Borrowed tracks after the current one, in play order (for Up Next without cloning).
    pub fn upcoming_refs(&self, n: usize) -> Vec<&Track> {
        let Some(p) = self.pos else { return Vec::new() };
        let mut out: Vec<&Track> = self
            .order
            .iter()
            .skip(p + 1)
            .take(n)
            .map(|&i| &self.tracks[i])
            .collect();
        if self.repeat() == Repeat::Off {
            out.extend(self.suggested.iter().take(n - out.len()));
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
                out.push(cur);
            }
            return out;
        }
        // Repeat all. A shuffled cycle does not wrap this order: the song that just finished
        // is reshuffled to the end of a new cycle, so listing `order[0..]` would be a lie.
        if self.shuffle() {
            if out.is_empty()
                && let Some((order, pos, _)) = self.planned_shuffle()
            {
                out.extend(order.iter().skip(pos).take(n).map(|&i| &self.tracks[i]));
            }
            return out;
        }
        out.extend(
            self.order
                .iter()
                .take(n - out.len())
                .map(|&i| &self.tracks[i]),
        );
        out
    }

    /// Tracks after the current one, in play order (for prefetch and Up Next).
    pub fn upcoming(&self, n: usize) -> Vec<Track> {
        self.upcoming_refs(n).into_iter().cloned().collect()
    }

    /// Jumps to the `k`th upcoming track (0 = the next one). `None` when `k` is not in
    /// [`Self::upcoming`], so a click cannot restart the song that is already playing.
    pub fn jump_upcoming(&mut self, k: usize) -> Option<&Track> {
        if self.station.is_some() {
            return None;
        }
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
                self.insert_at(self.order.len(), reached, false);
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
    pub fn play_next(&mut self, mut tracks: Vec<Track>) {
        tracks.retain(Track::playable);
        if tracks.is_empty() || self.is_live_station() {
            return;
        }
        let is_track_station = self.is_track_station();
        let at = if is_track_station {
            self.pos.map_or(0, |p| p + 1)
        } else {
            self.pos.map_or(self.order.len(), |p| p + 1)
        };
        if self.shuffle() {
            self.manual_end = self.manual_end.max(at) + tracks.len();
        }
        self.insert_at(at, tracks, is_track_station);
    }

    pub fn track_ids(&self) -> Vec<String> {
        self.tracks.iter().map(|track| track.id.clone()).collect()
    }

    /// Append to the manual queue before resuming the shuffled collection or a track station's
    /// own upcoming songs.
    pub fn play_last(&mut self, mut tracks: Vec<Track>) {
        tracks.retain(Track::playable);
        if tracks.is_empty() || self.is_live_station() {
            return;
        }
        let is_track_station = self.is_track_station();
        let at = if is_track_station {
            self.station_user_queued_insert_at()
        } else if self.shuffle() {
            let end = self.manual_end.max(self.pos.map_or(0, |p| p + 1));
            self.manual_end = end + tracks.len();
            end
        } else {
            self.order.len()
        };
        self.insert_at(at, tracks, is_track_station);
    }

    /// Appends refilled station tracks to the tail of a track station queue, skipping IDs already
    /// present in the queue (including user-queued songs).
    pub fn append_station_tracks(&mut self, tracks: Vec<Track>) -> usize {
        if !self.is_track_station() {
            return 0;
        }
        let fresh = crate::station::unseen(&self.track_ids(), tracks);
        let added = fresh.len();
        if added > 0 {
            self.insert_at(self.order.len(), fresh, false);
        }
        added
    }

    fn insert_at(&mut self, at: usize, tracks: Vec<Track>, user_queued: bool) {
        self.remove_promoted(&tracks);
        let start = self.tracks.len();
        let added = tracks.len();
        self.tracks.extend(tracks);
        self.user_queued.resize(start + added, user_queued);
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
        let mut rest: Vec<usize> = self.playable_indices().filter(|&i| i != cur).collect();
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
    fn up_ids(q: &Queue, n: usize) -> Vec<String> {
        q.upcoming(n).into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn edits_target_one_entry_and_keep_the_current_song() {
        let mut q = Queue::default();
        q.set(tracks(4), Start::Play);
        q.play_last(vec![tracks(2).pop().unwrap()]);
        assert!(q.edit_upcoming(0, "t1", QueueEdit::Remove));
        assert!(!q.edit_upcoming(0, "t1", QueueEdit::Remove));
        assert!(q.edit_upcoming(2, "t1", QueueEdit::Next));
        assert!(q.edit_upcoming(1, "t2", QueueEdit::Last));
        assert_eq!(id(&q), "t0");
        assert_eq!(q.autoplay_seeds(), ["t0", "t1", "t3", "t2"]);
        q.set_shuffle(true);
        assert_eq!(q.remaining(), 3);
    }

    #[test]
    fn adjacent_moves_stay_within_their_section() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Play);
        q.suggest(tracks(5).split_off(3));
        assert!(q.edit_upcoming(0, "t1", QueueEdit::Down));
        assert!(!q.edit_upcoming(1, "t1", QueueEdit::Down));
        assert!(q.edit_upcoming(3, "t4", QueueEdit::Up));
        assert!(!q.edit_upcoming(2, "t4", QueueEdit::Up));
        assert_eq!(up_ids(&q, 4), ["t2", "t1", "t4", "t3"]);
    }

    #[test]
    fn clear_keeps_history_and_cancels_wrapping() {
        let mut q = Queue::default();
        q.set(tracks(80), Start::Track(2));
        q.repeat = Repeat::All;
        q.clear_upcoming();
        assert_eq!(id(&q), "t2");
        assert!(q.on_ended().is_none());
        assert_eq!(q.prev().unwrap().id, "t1");
        assert_eq!(q.track_ids(), ["t0", "t1", "t2"]);
    }

    #[test]
    fn album_play_skips_unavailable_songs() {
        let mut album = tracks(4);
        album[2].availability = lyra_core::Availability::Unreleased;
        let mut q = Queue::default();
        q.set(album, Start::Play);
        assert_eq!(id(&q), "t0");
        assert_eq!(q.next().unwrap().id, "t1");
        assert_eq!(q.next().unwrap().id, "t3");
        assert_eq!(q.prev().unwrap().id, "t1");
        assert_eq!(q.autoplay_seeds(), ["t0", "t1", "t3"]);
        q.repeat = Repeat::All;
        assert_eq!(q.on_ended().unwrap().id, "t3");
        assert_eq!(q.on_ended().unwrap().id, "t0");
        assert_eq!(q.prev().unwrap().id, "t3");
    }

    #[test]
    fn disabled_rows_never_enter_a_shuffle_or_replace_the_current_queue() {
        let mut album = tracks(4);
        for i in [0, 2] {
            album[i].availability = lyra_core::Availability::Unavailable;
        }
        let mut q = seeded_queue(2);
        assert!(q.set(album.clone(), Start::Play));
        assert_eq!(id(&q), "t1");
        assert!(q.set(album.clone(), Start::Track(3)));
        assert_eq!(id(&q), "t3");
        assert!(!q.set(album.clone(), Start::Track(2)));
        for start in [Start::Track(0), Start::Play, Start::Shuffle] {
            assert!(!q.set(vec![album[0].clone()], start));
            assert_eq!(id(&q), "t3");
            assert!(!q.shuffle());
        }
        assert!(q.set(album.clone(), Start::Shuffle));
        q.repeat = Repeat::All;
        for _ in 0..8 {
            assert!(matches!(id(&q), "t1" | "t3"));
            assert_eq!(q.upcoming(1)[0], *q.on_ended().unwrap());
        }
        q.set(album, Start::Track(3));
        assert_eq!(id(&q), "t3");
        q.set_shuffle(false);
        assert_eq!(id(&q), "t3");
        assert_eq!(q.prev().unwrap().id, "t1");
    }

    #[test]
    fn manual_requests_suggestions_and_station_pages_skip_unavailable_songs() {
        let mut q = seeded_queue(1);
        q.set(tracks(1), Start::Shuffle);
        let mut page = tracks(5);
        page[1].availability = lyra_core::Availability::Unavailable;
        q.play_last(vec![page[1].clone(), page[3].clone()]);
        q.play_next(page[1..3].to_vec());
        assert_eq!(q.suggest(page.clone()), 4);
        let up = ["t2", "t3", "t0", "t2", "t3", "t4"];
        assert_eq!(up_ids(&q, 9), up);
        q.set_station(
            StationSession {
                station: Default::default(),
                generation: 1,
                next_offset: 4,
                has_more: true,
                loading: false,
            },
            page[1..].to_vec(),
        );
        assert_eq!(id(&q), "t2");
        assert_eq!(q.next().unwrap().id, "t3");
        assert_eq!(q.next().unwrap().id, "t4");
        assert!(q.next().is_none());
    }

    #[test]
    fn failed_songs_cannot_return_on_repeat_or_shuffle() {
        let mut q = seeded_queue(1);
        q.set(tracks(2), Start::Track(0));
        q.play_next(tracks(1));
        q.repeat = Repeat::One;
        assert_eq!(q.skip_unavailable().unwrap().id, "t1");
        q.set_shuffle(true);
        q.repeat = Repeat::All;
        assert_eq!(q.on_ended().unwrap().id, "t1");
        assert!(q.skip_unavailable().is_none());
        assert!(q.current().is_none());
        assert!(!q.can_next());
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
        let refs: Vec<&str> = q
            .upcoming_refs(2)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(refs, ["t2", "t3"]);
        assert_eq!(up_ids(&q, 2), ["t2", "t3"]);
    }

    #[test]
    fn play_next_and_play_last_queue_copies_around_the_current_track() {
        let mut q = Queue::default();
        q.set(tracks(3), Start::Track(1));
        let extra = tracks(1);
        q.play_next(extra.clone());
        q.play_last(extra.clone());
        q.play_next(tracks(2)[1..].to_vec());
        assert_eq!(up_ids(&q, 10), ["t1", "t0", "t2", "t0"]);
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
        assert_eq!(up_ids(&q, 2), ["t0", "t1"]);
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
        assert_eq!(up_ids(&q, 2), ["t1"]);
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
        let predicted = up_ids(&q, 5);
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

    fn track_station_session() -> StationSession {
        StationSession {
            station: lyra_core::Station {
                id: "ra.pop".into(),
                name: "Pop Station".into(),
                is_live: false,
                format: lyra_core::StationFormat::Tracks,
                ..Default::default()
            },
            generation: 1,
            next_offset: 3,
            has_more: true,
            loading: false,
        }
    }

    fn live_station_session() -> StationSession {
        StationSession {
            station: lyra_core::Station {
                id: "ra.am1".into(),
                name: "Apple Music 1".into(),
                is_live: true,
                format: lyra_core::StationFormat::Stream,
                ..Default::default()
            },
            generation: 2,
            next_offset: 0,
            has_more: false,
            loading: false,
        }
    }

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn track_station_play_next_and_play_last_order_and_advance() {
        let mut q = Queue::default();
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        assert!(q.is_track_station());
        assert!(!q.is_live_station());
        assert_eq!(q.station_user_queued(), 0);
        assert_eq!(q.station_remaining(), 2);

        q.play_next(vec![track("u1")]);
        assert_eq!(up_ids(&q, 10), ["u1", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 1);
        assert_eq!(q.station_remaining(), 2);

        q.play_last(vec![track("u2")]);
        assert_eq!(up_ids(&q, 10), ["u1", "u2", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 2);

        q.play_next(vec![track("u3")]);
        assert_eq!(id(&q), "s0");
        assert_eq!(up_ids(&q, 10), ["u3", "u1", "u2", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 3);
        assert_eq!(q.station_remaining(), 2);

        assert_eq!(q.next().unwrap().id, "u3");
        assert_eq!(q.station_user_queued(), 2);
        assert_eq!(q.station_remaining(), 2);
        assert!(q.is_track_station());

        assert_eq!(q.next().unwrap().id, "u1");
        assert_eq!(q.station_user_queued(), 1);
        assert_eq!(q.next().unwrap().id, "u2");
        assert_eq!(q.station_user_queued(), 0);
        assert_eq!(q.next().unwrap().id, "s1");
        assert_eq!(q.station_user_queued(), 0);
        assert_eq!(q.station_remaining(), 1);
        assert_eq!(q.next().unwrap().id, "s2");
        assert_eq!(q.station_remaining(), 0);
        assert!(q.is_track_station());
    }

    #[test]
    fn track_station_play_last_alone_inserts_before_station_tracks() {
        let mut q = Queue::default();
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        q.play_last(vec![track("u1"), track("u2")]);
        assert_eq!(up_ids(&q, 10), ["u1", "u2", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 2);
        q.play_last(vec![track("u3")]);
        assert_eq!(up_ids(&q, 10), ["u1", "u2", "u3", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 3);
    }

    #[test]
    fn track_station_removing_and_reordering_user_queued_tracks_keeps_bounds() {
        let mut q = Queue::default();
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        q.play_next(vec![track("u1")]);
        q.play_last(vec![track("u2"), track("u3")]);
        assert_eq!(up_ids(&q, 10), ["u1", "u2", "u3", "s1", "s2"]);
        assert_eq!(q.station_user_queued(), 3);

        // Removing a user-queued track updates insertion point for subsequent Play Last.
        assert!(q.edit_upcoming(1, "u2", QueueEdit::Remove));
        assert_eq!(q.station_user_queued(), 2);
        assert_eq!(up_ids(&q, 10), ["u1", "u3", "s1", "s2"]);

        q.play_last(vec![track("u4")]);
        assert_eq!(q.station_user_queued(), 3);
        assert_eq!(up_ids(&q, 10), ["u1", "u3", "u4", "s1", "s2"]);

        // Reordering stays within the user-queued slice; station tracks cannot be edited.
        assert!(q.edit_upcoming(0, "u1", QueueEdit::Down));
        assert_eq!(up_ids(&q, 10), ["u3", "u1", "u4", "s1", "s2"]);
        assert!(!q.edit_upcoming(2, "u4", QueueEdit::Down));
        assert!(!q.edit_upcoming(3, "s1", QueueEdit::Remove));
        assert!(!q.edit_upcoming(3, "s1", QueueEdit::Up));
        assert_eq!(q.station_user_queued(), 3);

        // Clearing upcoming resets station_user_queued cleanly.
        q.clear_upcoming();
        assert_eq!(q.station_user_queued(), 0);
        assert_eq!(q.station_remaining(), 0);
        assert_eq!(id(&q), "s0");
    }

    #[test]
    fn track_station_append_refill_and_skip_unavailable_preserve_user_queue() {
        let mut q = Queue::default();
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        q.play_next(vec![track("u1")]);
        q.play_last(vec![track("u2")]);

        // Appending station tracks goes after existing station tracks and skips duplicates.
        let added =
            q.append_station_tracks(vec![track("u1"), track("s1"), track("s3"), track("s4")]);
        assert_eq!(added, 2);
        assert_eq!(up_ids(&q, 10), ["u1", "u2", "s1", "s2", "s3", "s4"]);
        assert_eq!(q.station_user_queued(), 2);
        assert_eq!(q.station_remaining(), 4);

        // Skipping an unavailable track keeps remaining user-queued count accurate.
        assert_eq!(q.skip_unavailable().unwrap().id, "u1");
        assert_eq!(q.station_user_queued(), 1);
        assert_eq!(q.station_remaining(), 4);
        assert_eq!(up_ids(&q, 10), ["u2", "s1", "s2", "s3", "s4"]);

        // Starting a new station or non-station queue resets station_user_queued.
        q.set(tracks(3), Start::Play);
        assert_eq!(q.station_user_queued(), 0);
        assert!(!q.is_track_station());
    }

    #[test]
    fn live_station_rejects_queueing_and_station_modes_stay_disabled() {
        let mut q = Queue::default();
        q.set_station(live_station_session(), Vec::new());
        assert!(q.is_live_station());
        assert!(!q.is_track_station());
        q.play_next(vec![track("u1")]);
        q.play_last(vec![track("u2")]);
        assert!(q.current().is_none());
        assert!(q.track_ids().is_empty());

        // On a track station, shuffle, repeat, and jumping directly remain disabled.
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        q.play_next(vec![track("u1")]);
        q.set_shuffle(true);
        q.repeat = Repeat::All;
        assert!(!q.shuffle());
        assert_eq!(q.repeat(), Repeat::Off);
        assert!(q.jump_upcoming(0).is_none());
        assert!(q.jump_upcoming(1).is_none());
        assert_eq!(id(&q), "s0");
    }

    #[test]
    fn next_on_end_reflects_repeat_one_and_consecutive_duplicates() {
        let mut q = Queue::default();
        q.set(vec![track("a"), track("b")], Start::Track(0));
        assert_eq!(q.next_on_end().map(|t| t.id.as_str()), Some("b"));
        q.repeat = Repeat::One;
        assert_eq!(q.next_on_end().map(|t| t.id.as_str()), Some("a"));

        q.repeat = Repeat::Off;
        q.set(vec![track("a"), track("a"), track("b")], Start::Track(0));
        assert_eq!(q.next_on_end().map(|t| t.id.as_str()), Some("a"));
        assert_eq!(q.on_ended().map(|t| t.id.as_str()), Some("a"));
        assert_eq!(q.next_on_end().map(|t| t.id.as_str()), Some("b"));
        assert_eq!(q.on_ended().map(|t| t.id.as_str()), Some("b"));
        assert!(q.next_on_end().is_none());
    }

    #[test]
    fn track_station_play_last_after_previous_and_clear_user_queued_preserve_station_tracks() {
        let mut q = Queue::default();
        q.set_station(
            track_station_session(),
            vec![track("s0"), track("s1"), track("s2")],
        );
        // Advance to s1, queue u1, then hit Previous back to s0.
        assert_eq!(q.next().unwrap().id, "s1");
        q.play_next(vec![track("u1")]);
        assert_eq!(q.prev().unwrap().id, "s0");
        assert_eq!(up_ids(&q, 10), ["s1", "u1", "s2"]);

        // Play Last must append after u1 (before remaining station track s2), NOT ahead of s1/u1.
        q.play_last(vec![track("u2")]);
        assert_eq!(up_ids(&q, 10), ["s1", "u1", "u2", "s2"]);
        assert_eq!(q.station_user_queued_count(), 2);

        // User-queued tracks after Previous can still be reordered/removed without touching s1.
        assert!(!q.edit_upcoming(0, "s1", QueueEdit::Remove));
        assert!(q.edit_upcoming(1, "u1", QueueEdit::Down));
        assert_eq!(up_ids(&q, 10), ["s1", "u2", "u1", "s2"]);
        assert!(!q.edit_upcoming(1, "u2", QueueEdit::Up));

        // Clearing station user-queued tracks removes only u2 and u1, keeping s1 and s2 intact.
        assert!(q.clear_station_user_queued());
        assert_eq!(up_ids(&q, 10), ["s1", "s2"]);
        assert_eq!(q.station_user_queued(), 0);
        assert_eq!(q.station_user_queued_count(), 0);
        assert_eq!(q.station_remaining(), 2);
        assert!(!q.clear_station_user_queued());
    }
}
