//! Apple Music listening history. The wire format follows PlayActivitySender,
//! buildPlayActivityData and MPAFTracker in https://js-cdn.music.apple.com/musickit/v3/musickit.js.
//! Keep credentials out of the queue. Only the worker constructs authenticated requests.

mod delivery;

use crate::AppleMusic;
use lyra_core::{
    Credentials, PlaySource, PlayerStatus, Track,
    play::{EndReason, PlayEvent, PlaySink},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Serialize, Deserialize)]
struct Segment {
    id: String,
    cloud_id: Option<String>,
    album_id: Option<String>,
    source: Option<PlaySource>,
    video: bool,
    duration_ms: u64,
    start_ms: u64,
}

impl Segment {
    fn new(track: &Track, start_ms: u64) -> Self {
        Self {
            id: track.id.clone(),
            cloud_id: track.cloud_id.clone(),
            album_id: track.album_id.clone(),
            source: track.source.clone(),
            video: track.is_music_video,
            duration_ms: track.duration_ms,
            start_ms,
        }
    }

    fn event(&self, at: u64, end: Option<(u64, EndReason)>) -> Record {
        let end = end.map(|(pos, reason)| {
            (
                pos,
                match reason {
                    EndReason::Other => 1,
                    EndReason::SkipForward => 2,
                    EndReason::SkipBackward => 14,
                    EndReason::Pause | EndReason::Stop => 3,
                    EndReason::Seek => 12,
                    EndReason::Natural => 7,
                    EndReason::Exit => 17,
                },
            )
        });
        Record {
            segment: self.clone(),
            at,
            persistent_id: Uuid::new_v4().to_string(),
            end,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    segment: Segment,
    at: u64,
    persistent_id: String,
    end: Option<(u64, u8)>,
}

impl Record {
    #[cfg(test)]
    fn payload(&self, creds: &Credentials, now: u64) -> Value {
        self.payload_with_offset(creds, now, jiff::ZonedDateTime::now().offset().seconds())
    }

    fn payload_with_offset(&self, creds: &Credentials, now: u64, utc_offset: i32) -> Value {
        let s = &self.segment;
        let mut ids = json!({});
        if s.id.starts_with("i.") {
            ids["cloud-id"] = json!(s.id);
        } else {
            // map::track_id already resolves reissues to the current reportingId.
            ids["subscription-adam-id"] = json!(s.id);
            if let Some(cloud) = &s.cloud_id {
                ids["cloud-id"] = json!(cloud);
            }
        }
        let (kind, container) = match &s.source {
            Some(PlaySource::Station(id)) => {
                let mut fields = json!({"station-id": id});
                if let Some(id) = id.strip_prefix("st.").and_then(|s| s.parse::<u64>().ok()) {
                    fields["station-personalized-id"] = json!(id);
                }
                (1, fields)
            }
            Some(PlaySource::Playlist(id)) if id.starts_with("p.") => {
                (2, json!({"universal-library-id": id}))
            }
            Some(PlaySource::Playlist(id)) => (2, json!({"global-playlist-id": id})),
            Some(PlaySource::Artist) => (4, Value::Null),
            None => match &s.album_id {
                Some(id) if id.starts_with("l.") => (3, json!({"cloud-album-id": id})),
                Some(id) => (3, json!({"album-adam-id": id})),
                None => (0, Value::Null),
            },
        };
        let mut data = json!({
            "ids": ids, "container-type": kind, "type": 1, "media-type": u8::from(s.video),
            "developer-token": creds.developer_token, "user-token": creds.media_user_token,
            "store-front": creds.storefront, "source-type": 10, "feature-name": "music_kit-integration",
            "utc-offset-in-seconds": utc_offset,
            "persistent-id": self.persistent_id, "event-type": u8::from(self.end.is_none()),
            "start-position-in-milliseconds": s.start_ms,
            "media-duration-in-milliseconds": s.duration_ms,
            "milliseconds-since-play": now.saturating_sub(self.at),
            "offline": false, "private-enabled": false, "sb-enabled": true,
            "internal-build": false, "siri-initiated": false,
            "build-version": concat!("Lyra/", env!("CARGO_PKG_VERSION")),
            "user-agent": concat!("Lyra/", env!("CARGO_PKG_VERSION")),
            "play-mode": {"auto-play-mode":0, "shuffle-play-mode":0, "repeat-play-mode":0},
        });
        if !container.is_null() {
            data["container-ids"] = container;
        }
        if let Some((pos, reason)) = self.end {
            data["end-position-in-milliseconds"] = json!(pos);
            data["end-reason-type"] = json!(reason);
        } else {
            data["event-reason-hint-type"] = json!(0);
        }
        data
    }
}

#[derive(Default)]
struct Session {
    segment: Option<Segment>,
    pending: Vec<Record>,
    qualified: bool,
}

impl Session {
    fn observe(
        &mut self,
        track: &Track,
        status: &PlayerStatus,
        events: &[PlayEvent],
        at: u64,
    ) -> Vec<Record> {
        let mut ready = Vec::new();
        let mut seek_from = None;
        for &event in events {
            match event {
                PlayEvent::Start {
                    position_ms,
                    new_play,
                } => {
                    if new_play {
                        self.qualified = false;
                        self.pending.clear();
                    }
                    let mut segment = Segment::new(track, position_ms);
                    if segment.duration_ms == 0 {
                        segment.duration_ms = status.duration.as_millis() as u64;
                    }
                    if let Some(from) = seek_from.take() {
                        // MusicKit sends SCRUB_BEGIN followed by SCRUB_END. The
                        // latter covers the jump, not an interval of playback.
                        let mut scrub = segment.event(at, None);
                        scrub.segment.start_ms = from;
                        scrub.end = Some((position_ms, 13));
                        self.pending.push(scrub);
                    } else {
                        self.pending.push(segment.event(at, None));
                    }
                    self.segment = Some(segment);
                }
                PlayEvent::End {
                    position_ms,
                    reason,
                } => {
                    if reason == EndReason::Seek {
                        seek_from = Some(position_ms);
                    }
                    self.end(at, position_ms, reason);
                }
                PlayEvent::HistoryDue => self.qualified = true,
                PlayEvent::ScrobbleDue { .. } => continue,
            }
            if self.qualified {
                ready.append(&mut self.pending);
            }
            // Bound repeated scrubbing before the play qualifies. Drop complete segments.
            if self.pending.len() > 64 {
                self.pending.drain(..2);
            }
        }
        ready
    }

    fn end(&mut self, at: u64, position: u64, reason: EndReason) {
        if let Some(segment) = self.segment.take() {
            self.pending
                .push(segment.event(at, Some((position, reason))));
        }
    }
}

/// Owned by the real player UI. A background worker manages the queue and serializes requests.
pub struct History {
    session: Session,
    delivery: delivery::Worker,
    enabled: bool,
}

impl History {
    pub fn new(apple: AppleMusic) -> Option<Self> {
        let path = dirs::state_dir()
            .or_else(dirs::data_local_dir)?
            .join("lyra/apple-activity.json");
        Some(Self {
            session: Session::default(),
            delivery: delivery::Worker::start(apple, path, delivery::PLAY.into())?,
            enabled: false,
        })
    }

    pub fn configure(&mut self, enabled: bool, creds: &Credentials) {
        self.session = Session::default();
        self.enabled = enabled && creds.signed_in();
        self.delivery.configure(self.enabled.then_some(creds));
    }

    pub fn finish(&mut self, event: Option<PlayEvent>) {
        let mut session = std::mem::take(&mut self.session);
        if self.enabled
            && session.qualified
            && let Some(PlayEvent::End {
                position_ms,
                reason,
            }) = event
        {
            session.end(now_ms(), position_ms, reason);
            self.delivery.enqueue(session.pending);
        }
    }

    /// Persist pending writes before the player exits without running destructors.
    pub fn close(mut self) {
        self.delivery.close();
    }

    pub fn take_home_refresh(&self) -> bool {
        self.delivery.take_refresh()
    }
}

impl PlaySink for History {
    fn on_play_events(
        &mut self,
        track: &Track,
        status: &PlayerStatus,
        at: u64,
        events: &[PlayEvent],
    ) {
        if !self.enabled {
            return;
        }
        if track.id.is_empty()
            || !(track.id.bytes().all(|c| c.is_ascii_digit()) || track.id.starts_with("i."))
        {
            self.finish(events.first().copied());
            return;
        }
        self.delivery
            .enqueue(self.session.observe(track, status, events, at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::PlayerState;
    use lyra_core::play::PlayTracker;
    use std::time::{Duration, Instant};

    #[test]
    fn transport_end_codes() {
        let segment = Segment::new(&Track::default(), 600);
        for (reason, code) in [
            (EndReason::Other, 1),
            (EndReason::Stop, 3),
            (EndReason::SkipForward, 2),
            (EndReason::SkipBackward, 14),
        ] {
            let end = segment
                .event(1000, Some((800, reason)))
                .payload(&Credentials::default(), 1500);
            assert_eq!(end["end-reason-type"], code);
        }
    }

    #[test]
    fn catalog_library_upload_and_container_ids() {
        let payload = |track: &Track| {
            Segment::new(track, 600)
                .event(1000, None)
                .payload(&Credentials::default(), 1500)
        };
        let mut song = Track {
            id: "123".into(),
            album_id: Some("456".into()),
            duration_ms: 180_000,
            ..Default::default()
        };
        let start = payload(&song);
        assert_eq!(start["ids"], json!({"subscription-adam-id":"123"}));
        assert_eq!(start["container-type"], 3);
        assert_eq!(start["container-ids"], json!({"album-adam-id":"456"}));
        assert_eq!(start["start-position-in-milliseconds"], 600);
        assert_eq!(start["media-duration-in-milliseconds"], 180_000);
        assert_eq!(start["milliseconds-since-play"], 500);
        assert_eq!(start["event-type"], 1);
        assert!(start.get("end-reason-type").is_none());
        song.source = Some(PlaySource::Playlist("pl.test".into()));
        assert_eq!(payload(&song)["container-type"], 2);
        assert_eq!(
            payload(&song)["container-ids"],
            json!({"global-playlist-id":"pl.test"})
        );
        song.source = Some(PlaySource::Playlist("p.test".into()));
        assert_eq!(
            payload(&song)["container-ids"],
            json!({"universal-library-id":"p.test"})
        );
        song.source = Some(PlaySource::Station("st.123".into()));
        assert_eq!(payload(&song)["container-type"], 1);
        assert_eq!(
            payload(&song)["container-ids"],
            json!({"station-id":"st.123","station-personalized-id":123})
        );
        assert_eq!(payload(&song)["ids"], start["ids"]);

        let library = crate::map::map_track(&json!({
            "type":"library-songs","id":"i.test",
            "attributes":{"playParams":{"id":"i.test","catalogId":"111","reportingId":"222"}}
        }))
        .unwrap();
        assert_eq!(
            payload(&library)["ids"],
            json!({"subscription-adam-id":"222","cloud-id":"i.test"})
        );
        let upload = Track {
            id: "i.upload".into(),
            ..Default::default()
        };
        assert_eq!(payload(&upload)["ids"], json!({"cloud-id":"i.upload"}));
    }

    #[test]
    fn short_skip_stays_private_and_a_seek_is_not_played_time() {
        let mut session = Session::default();
        let now = Instant::now();
        let mut tracker = PlayTracker::default();
        let mut sample = |id: &str, sec, pos, state| {
            let track = Track {
                id: id.into(),
                duration_ms: 120_000,
                ..Default::default()
            };
            let status = PlayerStatus {
                state,
                position: Duration::from_secs(pos),
                ..Default::default()
            };
            let at = 1000 + sec * 1000;
            let events = tracker.observe(&track, &status, now + Duration::from_secs(sec), at);
            session.observe(&track, &status, &events, at)
        };
        use PlayerState::{Paused, Playing};
        assert!(sample("1", 0, 0, Playing).is_empty());
        assert!(sample("1", 5, 5, Playing).is_empty());
        assert!(sample("2", 6, 0, Playing).is_empty());
        assert!(sample("2", 16, 10, Playing).is_empty());
        assert!(sample("2", 17, 60, Playing).is_empty());
        let records = sample("2", 37, 80, Playing);
        assert_eq!(records.len(), 3);
        assert!(records.iter().all(|r| r.segment.id == "2"));
        assert_eq!(records[0].at, 7000);
        assert_eq!(records[1].end, Some((10_000, 12)));
        assert_eq!(records[2].end, Some((60_000, 13)));
        let pause = sample("2", 38, 81, Paused);
        let end = pause[0].payload(&Credentials::default(), 40_000);
        assert_eq!(end["event-type"], 0);
        assert_eq!(end["start-position-in-milliseconds"], 60_000);
        assert_eq!(end["end-position-in-milliseconds"], 81_000);
        assert_eq!(end["end-reason-type"], 3);
        assert_eq!(end["milliseconds-since-play"], 1000);
    }
}
