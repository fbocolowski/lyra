//! Platform-independent MPRIS2 playback state tracking, metadata formatting,
//! property diffing, and extrapolated-clock seek detection.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lyra_core::{PlayerState, PlayerStatus, StreamQuality, Track};

use crate::{ControlStatus, QualitySnapshot, QueueEntry, RepeatMode};

/// Position delta threshold (versus the extrapolated playback clock) above which
/// an MPRIS2 `Seeked` signal is emitted.
pub(crate) const SEEK_THRESHOLD: Duration = Duration::from_millis(1_500);

/// Artwork pixel dimension requested via [`lyra_core::Artwork::url`].
pub(crate) const ARTWORK_SIZE_PX: u32 = 512;

/// Minimum volume change required to emit a `Volume` `PropertiesChanged` signal.
const VOLUME_EPSILON: f64 = 1e-6;

/// How long a desktop volume or seek command wins over a stale status tick.
const VOLUME_HOLD: Duration = Duration::from_secs(2);
const POSITION_HOLD: Duration = Duration::from_secs(3);

/// Sanitizes a track id into a valid D-Bus object path `/app/lyra/track/<id>`.
pub(crate) fn track_object_path(track_id: &str) -> String {
    let mut path = String::with_capacity("/app/lyra/track/".len() + track_id.len().max(7));
    path.push_str("/app/lyra/track/");
    if track_id.is_empty() {
        path.push_str("unknown");
    } else {
        for ch in track_id.chars() {
            path.push(if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            });
        }
    }
    path
}

pub(crate) fn duration_to_us(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaybackStatus {
    #[default]
    Stopped,
    Paused,
    Playing,
}

impl PlaybackStatus {
    pub(crate) fn from_player(has_track: bool, state: PlayerState) -> Self {
        match state {
            PlayerState::Playing => Self::Playing,
            PlayerState::Paused => Self::Paused,
            PlayerState::Loading if has_track => Self::Paused,
            PlayerState::Loading | PlayerState::Idle | PlayerState::Ended | PlayerState::Error => {
                Self::Stopped
            }
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Paused => "Paused",
            Self::Playing => "Playing",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetadataSnapshot {
    pub track_id: Option<String>,
    pub length_us: Option<i64>,
    pub art_url: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub lossless_label: Option<String>,
}

fn computed_length_us(track: &Track, status: &PlayerStatus) -> Option<i64> {
    if track.duration_ms > 0 {
        Some(i64::try_from(track.duration_ms.saturating_mul(1_000)).unwrap_or(i64::MAX))
    } else if !status.duration.is_zero() {
        Some(duration_to_us(status.duration))
    } else {
        None
    }
}

fn positive_i32(value: Option<u32>) -> Option<i32> {
    value.filter(|&n| n > 0).and_then(|n| i32::try_from(n).ok())
}

fn non_empty(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

fn lossless_quality(status: &PlayerStatus) -> Option<&StreamQuality> {
    status.quality.as_ref().filter(|q| q.is_lossless())
}

fn art_template(track: &Track) -> Option<&str> {
    track
        .artwork
        .as_ref()
        .and_then(|a| non_empty(&a.url_template))
}

impl MetadataSnapshot {
    pub(crate) fn from_track(track: Option<&Track>, status: &PlayerStatus) -> Self {
        let Some(track) = track else {
            return Self::default();
        };
        Self {
            track_id: Some(track_object_path(&track.id)),
            length_us: computed_length_us(track, status),
            art_url: track
                .artwork
                .as_ref()
                .filter(|a| !a.url_template.is_empty())
                .map(|a| a.url(ARTWORK_SIZE_PX)),
            title: non_empty(&track.title).map(str::to_string),
            artist: non_empty(&track.artist).map(str::to_string),
            album: non_empty(&track.album).map(str::to_string),
            track_number: positive_i32(track.track_number),
            disc_number: positive_i32(track.disc_number),
            lossless_label: lossless_quality(status)
                .map(StreamQuality::label)
                .filter(|s| !s.is_empty()),
        }
    }
}

/// Raw inputs for the current [`MetadataSnapshot`], allowing steady-state ticks (including
/// transitions between non-lossless states) to confirm nothing changed with zero allocations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MetadataInputs {
    raw_track_id: Option<String>,
    raw_art_template: Option<String>,
    raw_lossless_quality: Option<StreamQuality>,
}

impl MetadataInputs {
    fn from_track(track: Option<&Track>, status: &PlayerStatus) -> Self {
        let Some(track) = track else {
            return Self::default();
        };
        Self {
            raw_track_id: Some(track.id.clone()),
            raw_art_template: art_template(track).map(str::to_string),
            raw_lossless_quality: lossless_quality(status).cloned(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlayerSnapshot {
    pub playback_status: PlaybackStatus,
    pub metadata: Arc<MetadataSnapshot>,
    meta_inputs: MetadataInputs,
    raw_track_id: Option<String>,
    raw_quality: Option<StreamQuality>,
    pub volume: f64,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_seek: bool,
    pub position_anchor: Duration,
    pub position_at: Option<Instant>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    queue: Vec<QueueEntry>,
    queue_explicit: bool,
    volume_hold: Option<(f64, Instant)>,
    position_hold: Option<PositionHold>,
    seeked_pending: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
struct PositionHold {
    target: Duration,
    before: Duration,
    at: Instant,
}

impl Default for PlayerSnapshot {
    fn default() -> Self {
        Self {
            playback_status: PlaybackStatus::Stopped,
            metadata: Arc::new(MetadataSnapshot::default()),
            meta_inputs: MetadataInputs::default(),
            raw_track_id: None,
            raw_quality: None,
            volume: 1.0,
            can_go_next: false,
            can_go_previous: false,
            can_play: false,
            can_pause: false,
            can_seek: false,
            position_anchor: Duration::ZERO,
            position_at: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            queue: Vec::new(),
            queue_explicit: false,
            volume_hold: None,
            position_hold: None,
            seeked_pending: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UpdateDiff {
    pub playback_status: Option<PlaybackStatus>,
    pub metadata: Option<Arc<MetadataSnapshot>>,
    pub volume: Option<f64>,
    pub can_go_next: Option<bool>,
    pub can_go_previous: Option<bool>,
    pub can_play: Option<bool>,
    pub can_pause: Option<bool>,
    pub can_seek: Option<bool>,
    pub seeked_us: Option<i64>,
}

impl UpdateDiff {
    pub(crate) fn has_property_changes(&self) -> bool {
        self.playback_status.is_some()
            || self.metadata.is_some()
            || self.volume.is_some()
            || self.can_go_next.is_some()
            || self.can_go_previous.is_some()
            || self.can_play.is_some()
            || self.can_pause.is_some()
            || self.can_seek.is_some()
    }
}

impl PlayerSnapshot {
    /// Remembers a volume set from D-Bus so a stale status tick cannot snap it back.
    pub(crate) fn hold_volume(&mut self, volume: f64, now: Instant) {
        if !volume.is_finite() {
            return;
        }
        let volume = volume.clamp(0.0, 1.0);
        self.volume = volume;
        self.volume_hold = Some((volume, now));
    }

    /// Remembers an absolute seek so `Position` and `Seeked` follow the command.
    pub(crate) fn hold_position(&mut self, target: Duration, now: Instant) {
        let before = Duration::from_micros(self.live_position_us(now).max(0) as u64);
        let target = self.clamp_duration(target);
        self.position_hold = Some(PositionHold {
            target,
            before,
            at: now,
        });
        self.position_anchor = target;
        self.position_at = Some(now);
        self.seeked_pending = Some(duration_to_us(target));
    }

    fn clamp_duration(&self, pos: Duration) -> Duration {
        match self.metadata.length_us.filter(|&len| len > 0) {
            Some(len) => pos.min(Duration::from_micros(len as u64)),
            None => pos,
        }
    }

    fn reconcile_volume(&mut self, incoming: f64, now: Instant) -> f64 {
        let Some((held, at)) = self.volume_hold else {
            return incoming;
        };
        if (incoming - held).abs() <= VOLUME_EPSILON
            || now.saturating_duration_since(at) > VOLUME_HOLD
        {
            self.volume_hold = None;
            return incoming;
        }
        held
    }

    fn reconcile_position(&mut self, incoming: Duration, now: Instant) -> (Duration, bool) {
        let Some(hold) = self.position_hold else {
            return (incoming, false);
        };
        let expired = now.saturating_duration_since(hold.at) > POSITION_HOLD;
        let arrived = incoming.abs_diff(hold.target) <= SEEK_THRESHOLD;
        if !expired && !arrived && incoming.abs_diff(hold.before) <= SEEK_THRESHOLD {
            return (hold.target, true);
        }
        self.position_hold = None;
        if !arrived {
            self.seeked_pending = None;
        }
        (incoming, false)
    }

    fn metadata_unchanged(&self, track: Option<&Track>, status: &PlayerStatus) -> bool {
        let Some(track) = track else {
            return self.metadata.track_id.is_none();
        };
        self.meta_inputs.raw_track_id.as_deref() == Some(track.id.as_str())
            && computed_length_us(track, status) == self.metadata.length_us
            && self.meta_inputs.raw_art_template.as_deref() == art_template(track)
            && self.metadata.title.as_deref() == non_empty(&track.title)
            && self.metadata.artist.as_deref() == non_empty(&track.artist)
            && self.metadata.album.as_deref() == non_empty(&track.album)
            && self.metadata.track_number == positive_i32(track.track_number)
            && self.metadata.disc_number == positive_i32(track.disc_number)
            && self.meta_inputs.raw_lossless_quality.as_ref() == lossless_quality(status)
    }

    /// Applies a new player snapshot at `now`, returning only the properties that
    /// changed and an optional `Seeked` position (in microseconds).
    pub(crate) fn apply_update(
        &mut self,
        track: Option<&Track>,
        status: &PlayerStatus,
        volume: f64,
        can_next: bool,
        can_prev: bool,
        now: Instant,
    ) -> UpdateDiff {
        let has_track = track.is_some();
        let new_status = PlaybackStatus::from_player(has_track, status.state);
        let (new_metadata, same_track, new_length_us) = if self.metadata_unchanged(track, status) {
            (
                None,
                self.metadata.track_id.is_some(),
                self.metadata.length_us,
            )
        } else {
            let built = MetadataSnapshot::from_track(track, status);
            let same = self.metadata.track_id.is_some() && self.metadata.track_id == built.track_id;
            let len = built.length_us;
            (Some(built), same, len)
        };
        let raw_volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            self.volume
        };
        let new_volume = self.reconcile_volume(raw_volume, now);
        let new_can_seek = has_track && new_length_us.unwrap_or(0) > 0;
        if !same_track || new_status == PlaybackStatus::Stopped {
            self.position_hold = None;
            self.seeked_pending = None;
        }
        let incoming_pos = if new_status == PlaybackStatus::Stopped {
            Duration::ZERO
        } else {
            status.position
        };
        let (new_position, suppress_seek) = self.reconcile_position(incoming_pos, now);

        let computed_seek = if !suppress_seek
            && same_track
            && self.playback_status != PlaybackStatus::Stopped
            && new_status != PlaybackStatus::Stopped
        {
            self.position_at.and_then(|prev_at| {
                let extrapolated = match self.playback_status {
                    PlaybackStatus::Playing => self
                        .position_anchor
                        .saturating_add(now.saturating_duration_since(prev_at)),
                    PlaybackStatus::Paused | PlaybackStatus::Stopped => self.position_anchor,
                };
                let jumped = if self.playback_status == PlaybackStatus::Playing
                    && new_status == PlaybackStatus::Paused
                {
                    new_position.saturating_sub(extrapolated) > SEEK_THRESHOLD
                        || self.position_anchor.saturating_sub(new_position) > SEEK_THRESHOLD
                } else {
                    new_position.abs_diff(extrapolated) > SEEK_THRESHOLD
                };
                jumped.then(|| duration_to_us(new_position))
            })
        } else {
            None
        };
        let seeked_us = if suppress_seek {
            self.seeked_pending.take()
        } else {
            self.seeked_pending.take().or(computed_seek)
        };

        let metadata_diff = new_metadata.and_then(|built| {
            let changed = *self.metadata != built;
            self.meta_inputs = MetadataInputs::from_track(track, status);
            if changed {
                let shared = Arc::new(built);
                self.metadata = Arc::clone(&shared);
                Some(shared)
            } else {
                None
            }
        });

        let diff = UpdateDiff {
            playback_status: (self.playback_status != new_status).then_some(new_status),
            metadata: metadata_diff,
            volume: ((self.volume - new_volume).abs() > VOLUME_EPSILON).then_some(new_volume),
            can_go_next: (self.can_go_next != can_next).then_some(can_next),
            can_go_previous: (self.can_go_previous != can_prev).then_some(can_prev),
            can_play: (self.can_play != has_track).then_some(has_track),
            can_pause: (self.can_pause != has_track).then_some(has_track),
            can_seek: (self.can_seek != new_can_seek).then_some(new_can_seek),
            seeked_us,
        };

        self.playback_status = new_status;
        self.volume = new_volume;
        self.can_go_next = can_next;
        self.can_go_previous = can_prev;
        self.can_play = has_track;
        self.can_pause = has_track;
        self.can_seek = new_can_seek;
        self.position_anchor = new_position;
        self.position_at = Some(now);
        let incoming_raw_id = track.map(|t| t.id.as_str());
        if self.raw_track_id.as_deref() != incoming_raw_id {
            self.raw_track_id = incoming_raw_id.map(str::to_string);
        }
        if self.raw_quality != status.quality {
            self.raw_quality = status.quality.clone();
        }

        diff
    }

    /// Updates optional `org.lyra.Control` queue and mode snapshot. Avoids re-allocating the
    /// queue entries when the track list has not changed.
    pub(crate) fn apply_control(
        &mut self,
        shuffle: bool,
        repeat: RepeatMode,
        current: Option<&Track>,
        upcoming: &[&Track],
    ) {
        self.shuffle = shuffle;
        self.repeat = repeat;
        let expected_len = usize::from(current.is_some()) + upcoming.len();
        let unchanged = self.queue_explicit
            && self.queue.len() == expected_len
            && current
                .into_iter()
                .map(|t| (t.id.as_str(), true))
                .chain(upcoming.iter().map(|t| (t.id.as_str(), false)))
                .zip(self.queue.iter())
                .all(|((id, cur), entry)| entry.id == id && entry.current == cur);
        if unchanged {
            return;
        }
        self.queue.clear();
        self.queue.reserve(expected_len);
        if let Some(track) = current {
            self.queue.push(QueueEntry::from_track(track, true));
        }
        for track in upcoming {
            self.queue.push(QueueEntry::from_track(track, false));
        }
        self.queue_explicit = true;
    }

    /// Builds a rich JSON-serializable snapshot for `org.lyra.Control.StatusJson`.
    pub(crate) fn control_status(&self, now: Instant) -> ControlStatus {
        let pos_ms = (self.live_position_us(now).max(0) / 1_000) as u64;
        let dur_ms = self
            .metadata
            .length_us
            .map(|us| (us.max(0) / 1_000) as u64)
            .unwrap_or(0);
        ControlStatus {
            state: self.playback_status.as_str().to_string(),
            track_id: self.raw_track_id.clone(),
            title: self.metadata.title.clone(),
            artist: self.metadata.artist.clone(),
            album: self.metadata.album.clone(),
            position_ms: pos_ms,
            duration_ms: dur_ms,
            volume: self.volume,
            shuffle: self.shuffle,
            repeat: self.repeat,
            quality: self.raw_quality.as_ref().map(QualitySnapshot::from),
            can_next: self.can_go_next,
            can_prev: self.can_go_previous,
        }
    }

    /// Returns the queue entries for `org.lyra.Control.QueueJson`. If `apply_control` was never
    /// called, falls back to the currently playing track (if any).
    pub(crate) fn control_queue(&self) -> Vec<QueueEntry> {
        if self.queue_explicit {
            return self.queue.clone();
        }
        let Some(id) = &self.raw_track_id else {
            return Vec::new();
        };
        let duration_ms = self
            .metadata
            .length_us
            .map(|us| (us.max(0) / 1_000) as u64)
            .unwrap_or(0);
        vec![QueueEntry {
            id: id.clone(),
            title: self.metadata.title.clone().unwrap_or_default(),
            artist: self.metadata.artist.clone().unwrap_or_default(),
            album: self.metadata.album.clone().unwrap_or_default(),
            duration_ms,
            current: true,
        }]
    }

    /// Computes the live playback position in microseconds from the last anchor.
    pub(crate) fn live_position_us(&self, now: Instant) -> i64 {
        let pos = match self.playback_status {
            PlaybackStatus::Stopped => Duration::ZERO,
            PlaybackStatus::Paused => self.position_anchor,
            PlaybackStatus::Playing => {
                let elapsed = self
                    .position_at
                    .map(|at| now.saturating_duration_since(at))
                    .unwrap_or(Duration::ZERO);
                self.clamp_duration(self.position_anchor.saturating_add(elapsed))
            }
        };
        duration_to_us(pos)
    }

    /// Validates an MPRIS2 `SetPosition(track_id, position_us)` call against the current track.
    pub(crate) fn validate_set_position(
        &self,
        track_id: &str,
        position_us: i64,
    ) -> Option<Duration> {
        if position_us < 0 || self.metadata.track_id.as_deref() != Some(track_id) {
            return None;
        }
        if let Some(len_us) = self.metadata.length_us
            && len_us > 0
            && position_us > len_us
        {
            return None;
        }
        Some(Duration::from_micros(position_us as u64))
    }
}
