//! Resolved tracks for Previous and repeat. Queue edits only affect prefetch.

use super::{PlaybackPref, StreamTrack};
use std::{
    collections::VecDeque,
    time::{Duration, SystemTime},
};

const LIMIT: usize = 8;
const MARGIN: Duration = Duration::from_secs(120);
const UNKNOWN_TTL: Duration = Duration::from_secs(300);

struct Entry {
    key: (String, PlaybackPref),
    track: StreamTrack,
    until: SystemTime,
}

#[derive(Default)]
pub(super) struct Recent {
    /// A lookup that outlives a credentials change must not repopulate this cache.
    pub generation: u64,
    entries: VecDeque<Entry>,
}

impl Recent {
    pub fn clear(&mut self) {
        self.generation += 1;
        self.entries.clear();
    }

    pub fn get(&mut self, key: &(String, PlaybackPref), now: SystemTime) -> Option<StreamTrack> {
        self.entries.retain(|entry| entry.until > now);
        let index = self.entries.iter().position(|entry| &entry.key == key)?;
        // Promote on reuse without extending an unsigned URL's lifetime.
        let entry = self.entries.remove(index)?;
        let track = entry.track.clone();
        self.entries.push_front(entry);
        Some(track)
    }

    pub fn remove(&mut self, key: &(String, PlaybackPref)) {
        self.entries.retain(|entry| &entry.key != key);
    }

    pub fn insert(&mut self, key: (String, PlaybackPref), track: &StreamTrack, now: SystemTime) {
        self.remove(&key);
        if track.is_downloaded() {
            return;
        }
        let until = match track.url_expiry() {
            Some(expiry) => expiry.checked_sub(MARGIN).unwrap_or(now),
            None => now + UNKNOWN_TTL,
        };
        if until > now {
            self.entries.push_front(Entry {
                key,
                track: track.clone(),
                until,
            });
            self.entries.truncate(LIMIT);
        }
    }
}
