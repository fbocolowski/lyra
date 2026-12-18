//! Offline scrobble queue. Persisted so a crash or a network failure does not lose plays.
//!
//! Deduped on artist + track + start timestamp (what Last.fm itself rejects as a duplicate).
//! The file never contains the session key, API secret, or request signature.

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::ScrobbleError;

/// Last.fm accepts at most 50 scrobbles per `track.scrobble` call.
pub(crate) const BATCH: usize = 50;

/// Last.fm ignores scrobbles older than two weeks.
pub(crate) const MAX_AGE_SECS: u64 = 14 * 24 * 60 * 60;

const QUEUE_CAP: usize = 500;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct QueuedScrobble {
    pub artist: String,
    pub track: String,
    pub album: String,
    pub timestamp: u64,
    #[serde(default)]
    pub duration_secs: u32,
    #[serde(default)]
    pub track_number: Option<u32>,
    /// artist, title, and the unix time the play started. Not a secret.
    #[serde(default)]
    pub key: String,
}

impl QueuedScrobble {
    pub(crate) fn new(
        artist: String,
        track: String,
        album: String,
        timestamp: u64,
        duration_secs: u32,
        track_number: Option<u32>,
    ) -> Self {
        let key = dedupe_key(&artist, &track, timestamp);
        Self {
            artist,
            track,
            album,
            timestamp,
            duration_secs,
            track_number,
            key,
        }
    }

    pub(crate) fn ensure_key(&mut self) {
        if self.key.is_empty() {
            self.key = dedupe_key(&self.artist, &self.track, self.timestamp);
        }
    }
}

pub(crate) fn dedupe_key(artist: &str, track: &str, timestamp: u64) -> String {
    format!("{artist}\u{1}{track}\u{1}{timestamp}")
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct QueueFile {
    pub scrobbles: Vec<QueuedScrobble>,
    /// Unix seconds. [`crate::Scrobbler::flush`] is a no-op until then after a failure.
    #[serde(default)]
    pub next_attempt_unix: u64,
    #[serde(default)]
    pub attempt: u32,
}

/// First failure waits 5 s (60 s if rate-limited), then doubles, capped.
pub(crate) fn backoff_secs(attempt: u32, rate_limited: bool) -> u64 {
    let base: u64 = if rate_limited { 60 } else { 5 };
    let shift = attempt.min(8);
    let wait = base.saturating_mul(1_u64 << shift);
    let cap = if rate_limited { 30 * 60 } else { 10 * 60 };
    wait.min(cap)
}

pub(crate) fn push(queue: &mut QueueFile, item: QueuedScrobble) -> bool {
    if item.artist.is_empty() || item.track.is_empty() || item.timestamp == 0 {
        return false;
    }
    if queue
        .scrobbles
        .iter()
        .any(|existing| existing.key == item.key)
    {
        return false;
    }
    queue.scrobbles.push(item);
    if queue.scrobbles.len() > QUEUE_CAP {
        let overflow = queue.scrobbles.len() - QUEUE_CAP;
        queue.scrobbles.drain(..overflow);
    }
    true
}

/// Drop scrobbles Last.fm would ignore. Returns whether anything was removed.
pub(crate) fn drop_expired(queue: &mut QueueFile, now: u64) -> bool {
    let before = queue.scrobbles.len();
    queue
        .scrobbles
        .retain(|item| now.saturating_sub(item.timestamp) <= MAX_AGE_SECS);
    queue.scrobbles.len() != before
}

pub(crate) fn load(path: &Path) -> QueueFile {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return QueueFile::default(),
        Err(err) => {
            log::warn!("scrobble queue unreadable, starting empty: {err}");
            return QueueFile::default();
        }
    };
    match serde_json::from_slice::<QueueFile>(&data) {
        Ok(mut queue) => {
            for item in &mut queue.scrobbles {
                item.ensure_key();
            }
            queue
                .scrobbles
                .retain(|item| !item.artist.is_empty() && !item.track.is_empty());
            dedupe_in_place(&mut queue);
            queue
        }
        Err(err) => {
            log::warn!("scrobble queue corrupt, starting empty: {err}");
            // Move it aside. The next save writes `path` again and would otherwise
            // destroy the only copy of plays that failed to parse.
            let aside = path.with_extension("json.bad");
            if let Err(rename_err) = std::fs::rename(path, &aside) {
                log::warn!("couldn't keep the corrupt scrobble queue: {rename_err}");
            }
            QueueFile::default()
        }
    }
}

fn dedupe_in_place(queue: &mut QueueFile) {
    let mut seen = HashSet::with_capacity(queue.scrobbles.len());
    let keep: Vec<bool> = queue
        .scrobbles
        .iter()
        .map(|item| seen.insert(item.key.as_str()))
        .collect();
    let mut idx = 0;
    queue.scrobbles.retain(|_| {
        let kept = keep[idx];
        idx += 1;
        kept
    });
}

pub(crate) fn save(path: &Path, queue: &QueueFile) -> Result<(), ScrobbleError> {
    if queue.scrobbles.is_empty() && queue.attempt == 0 && queue.next_attempt_unix == 0 {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(ScrobbleError::Io(err.to_string())),
        };
    }
    let json = serde_json::to_vec(queue)
        .map_err(|err| ScrobbleError::Other(format!("queue encode: {err}")))?;
    let tmp = path.with_extension("json.tmp");
    let mut file = match File::create(&tmp) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent()
                && !dir.as_os_str().is_empty()
            {
                std::fs::create_dir_all(dir)
                    .map_err(|mk_err| ScrobbleError::Io(mk_err.to_string()))?;
            }
            File::create(&tmp).map_err(|create_err| ScrobbleError::Io(create_err.to_string()))?
        }
        Err(err) => return Err(ScrobbleError::Io(err.to_string())),
    };
    file.write_all(&json)
        .map_err(|err| ScrobbleError::Io(err.to_string()))?;
    file.sync_data()
        .map_err(|err| ScrobbleError::Io(err.to_string()))?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|err| ScrobbleError::Io(err.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{QueueFile, QueuedScrobble, push};

    fn item(timestamp: u64) -> QueuedScrobble {
        QueuedScrobble::new(
            "Artist".into(),
            "Title".into(),
            "Album".into(),
            timestamp,
            180,
            Some(1),
        )
    }

    #[test]
    fn push_dedupes_on_artist_track_and_timestamp() {
        let mut queue = QueueFile::default();
        assert!(push(&mut queue, item(1_700_000_000)));
        assert!(!push(&mut queue, item(1_700_000_000)));
        assert!(push(&mut queue, item(1_700_000_100)));
        assert_eq!(queue.scrobbles.len(), 2);
    }
}
