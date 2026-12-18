//! Last.fm metadata. Playback boundaries and coverage live in lyra-core.
use crate::queue::QueuedScrobble;
pub(crate) use lyra_core::play::{track_key, track_matches_key};
use lyra_core::{
    PlayerStatus, Track,
    play::{PlayEvent, PlayTracker},
};
use std::time::Instant;

#[cfg(test)]
pub(crate) use lyra_core::play::{played_enough, scrobble_threshold_ms as threshold_ms};

pub(crate) fn observe(
    current: &mut PlayTracker,
    track: Option<&Track>,
    status: &PlayerStatus,
    now: Instant,
    unix_secs: u64,
) -> Option<QueuedScrobble> {
    let Some(track) = track.filter(|t| !t.artist.trim().is_empty() && !t.title.trim().is_empty())
    else {
        *current = PlayTracker::default();
        return None;
    };
    let events = current.observe(track, status, now, unix_secs.saturating_mul(1000));
    from_events(track, &events)
}

pub(crate) fn from_events(track: &Track, events: &[PlayEvent]) -> Option<QueuedScrobble> {
    if track.artist.trim().is_empty() || track.title.trim().is_empty() {
        return None;
    }
    events.iter().copied().find_map(|event| {
        let PlayEvent::ScrobbleDue {
            started_ms,
            duration_ms,
        } = event
        else {
            return None;
        };
        Some(QueuedScrobble::new(
            track.artist.trim().into(),
            track.title.trim().into(),
            track.album.trim().into(),
            started_ms / 1000,
            u32::try_from(duration_ms / 1000).unwrap_or(u32::MAX),
            track.track_number,
        ))
    })
}
