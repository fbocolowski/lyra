//! Linux MPRIS2 D-Bus media controls for Lyra.
//!
//! Exposes `org.mpris.MediaPlayer2` and `org.mpris.MediaPlayer2.Player` on the session bus
//! under `org.mpris.MediaPlayer2.lyra` using `zbus::blocking` (no tokio runtime). On
//! non-Linux targets, compiles to a no-op stub with the same API.
#![forbid(unsafe_code)]

use std::time::Duration;

use lyra_core::{PlayerStatus, Track};

#[cfg(any(target_os = "linux", test))]
mod state;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::PlatformMpris;

#[cfg(any(not(target_os = "linux"), test))]
mod stub;
#[cfg(not(target_os = "linux"))]
use stub::PlatformMpris;

/// Well-known D-Bus service name registered on the session bus.
pub const BUS_NAME: &str = "org.mpris.MediaPlayer2.lyra";

/// Standard MPRIS2 object path.
pub const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";

/// Media control command delivered from D-Bus clients (media keys, desktop widgets, `playerctl`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    /// Relative seek offset in microseconds (may be negative).
    Seek(i64),
    /// Absolute seek position within the current track.
    SetPosition(Duration),
    /// Volume in `0.0..=1.0`.
    SetVolume(f64),
    Raise,
    Quit,
}

/// Error returned when the MPRIS2 service cannot be registered on the session bus.
#[derive(Debug, thiserror::Error)]
pub enum MprisError {
    #[error("session D-Bus error: {0}")]
    Bus(String),
}

/// Handle to the running MPRIS2 D-Bus service.
///
/// Cloning the handle shares the underlying connection; dropping the final handle closes the
/// session bus connection and releases `org.mpris.MediaPlayer2.lyra`.
#[derive(Clone, Debug)]
pub struct Mpris {
    inner: PlatformMpris,
}

impl Mpris {
    /// Registers `org.mpris.MediaPlayer2.lyra` on the session bus. Commands are delivered on the
    /// D-Bus thread.
    ///
    /// Failure to reach a session bus returns [`Err(MprisError)`] and never panics so the
    /// application can run without MPRIS. On non-Linux targets this is a no-op returning `Ok`.
    pub fn start(
        on_command: impl Fn(Command) + Send + Sync + 'static,
    ) -> Result<Mpris, MprisError> {
        PlatformMpris::start(on_command).map(|inner| Self { inner })
    }

    /// Call on every status tick / track change. Emits `PropertiesChanged` only for values that
    /// changed, and `Seeked` when position jumps by >1.5 s versus the extrapolated clock.
    pub fn update(
        &self,
        track: Option<&Track>,
        status: &PlayerStatus,
        volume: f64,
        can_next: bool,
        can_prev: bool,
    ) {
        self.inner.update(track, status, volume, can_next, can_prev);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use lyra_core::{Artwork, AudioTraits, PlayerState, PlayerStatus, StreamQuality, Track};

    use crate::state::{MetadataSnapshot, PlaybackStatus, PlayerSnapshot, track_object_path};
    use crate::{Command, Mpris, MprisError};

    fn sample_track() -> Track {
        Track {
            id: "1440935467".to_string(),
            title: "Nights".to_string(),
            artist: "Frank Ocean".to_string(),
            album: "Blonde".to_string(),
            album_id: Some("1146195596".to_string()),
            artist_id: Some("442122051".to_string()),
            duration_ms: 307_000,
            track_number: Some(9),
            disc_number: Some(1),
            explicit: true,
            artwork: Some(Artwork {
                url_template: "https://example.com/art/{w}x{h}{c}.{f}".to_string(),
                width: 3000,
                height: 3000,
                ..Default::default()
            }),
            traits: AudioTraits {
                lossless: true,
                hi_res_lossless: false,
                atmos: false,
            },
            is_music_video: false,
            in_library: false,
            date_added: None,
            ..Track::default()
        }
    }

    fn lossless_quality() -> StreamQuality {
        StreamQuality {
            codec: "alac".to_string(),
            sample_rate: Some(192_000),
            bit_depth: Some(24),
            bitrate_kbps: None,
            channels: Some(2),
            spatial: false,
        }
    }

    fn aac_quality() -> StreamQuality {
        StreamQuality {
            codec: "aac".to_string(),
            sample_rate: None,
            bit_depth: None,
            bitrate_kbps: Some(256),
            channels: Some(2),
            spatial: false,
        }
    }

    #[test]
    fn public_types_satisfy_thread_safety_bounds() {
        fn assert_clone_send_sync<T: Clone + Send + Sync>() {}
        fn assert_error_send_sync<T: std::error::Error + Send + Sync>() {}
        fn assert_command_traits<T: Clone + Copy + std::fmt::Debug + PartialEq>() {}

        assert_clone_send_sync::<Mpris>();
        assert_error_send_sync::<MprisError>();
        assert_command_traits::<Command>();
    }

    #[test]
    fn stub_compiles_and_is_noop() {
        let stub = crate::stub::PlatformMpris::start(|_| {}).expect("stub start never fails");
        let cloned = stub.clone();
        cloned.update(None, &PlayerStatus::default(), 0.5, false, false);
    }

    #[test]
    fn track_object_path_sanitizes_ids() {
        assert_eq!(
            track_object_path("1440935467"),
            "/app/lyra/track/1440935467"
        );
        assert_eq!(
            track_object_path("i.X2aB-3c4/5 6"),
            "/app/lyra/track/i_X2aB_3c4_5_6"
        );
        assert_eq!(track_object_path(""), "/app/lyra/track/unknown");

        #[cfg(target_os = "linux")]
        for raw in ["1440935467", "i.X2aB-3c4/5 6", "", "track:with:colons"] {
            let p = track_object_path(raw);
            zbus::zvariant::ObjectPath::try_from(p.as_str())
                .unwrap_or_else(|e| panic!("invalid D-Bus object path `{p}`: {e}"));
        }
    }

    #[test]
    fn metadata_includes_lossless_comment_and_omits_when_lossy() {
        let track = sample_track();
        let lossless_status = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(10),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: Some(lossless_quality()),
            track_id: None,
        };

        let meta = MetadataSnapshot::from_track(Some(&track), &lossless_status);
        assert_eq!(meta.track_id.as_deref(), Some("/app/lyra/track/1440935467"));
        assert_eq!(meta.length_us, Some(307_000_000));
        assert_eq!(
            meta.art_url.as_deref(),
            Some("https://example.com/art/512x512bb.jpg")
        );
        assert_eq!(meta.title.as_deref(), Some("Nights"));
        assert_eq!(meta.artist.as_deref(), Some("Frank Ocean"));
        assert_eq!(meta.album.as_deref(), Some("Blonde"));
        assert_eq!(meta.track_number, Some(9));
        assert_eq!(meta.disc_number, Some(1));
        assert_eq!(meta.lossless_label.as_deref(), Some("24-bit/192 kHz ALAC"));

        let aac_status = PlayerStatus {
            quality: Some(aac_quality()),
            ..lossless_status
        };
        let lossy_meta = MetadataSnapshot::from_track(Some(&track), &aac_status);
        assert_eq!(lossy_meta.lossless_label, None);

        let empty_meta = MetadataSnapshot::from_track(None, &aac_status);
        assert_eq!(empty_meta, MetadataSnapshot::default());
    }

    #[test]
    fn diff_emits_only_changed_properties_and_detects_seeks() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();

        let status0 = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(10),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: Some(lossless_quality()),
            track_id: None,
        };

        // First update: populates state, no Seeked signal on initial track load.
        let d0 = snap.apply_update(Some(&track), &status0, 0.8, true, false, t0);
        assert_eq!(d0.playback_status, Some(PlaybackStatus::Playing));
        assert_eq!(d0.playback_status.unwrap().as_str(), "Playing");
        assert!(d0.metadata.is_some());
        assert_eq!(d0.volume, Some(0.8));
        assert_eq!(d0.can_go_next, Some(true));
        assert_eq!(d0.can_go_previous, None);
        assert_eq!(d0.can_play, Some(true));
        assert_eq!(d0.can_pause, Some(true));
        assert_eq!(d0.can_seek, Some(true));
        assert_eq!(d0.seeked_us, None);

        // Normal playback tick 1s later: nothing changed, no Seeked.
        let t1 = t0 + Duration::from_secs(1);
        let status1 = PlayerStatus {
            position: Duration::from_millis(11_050),
            ..status0.clone()
        };
        let d1 = snap.apply_update(Some(&track), &status1, 0.8, true, false, t1);
        assert!(!d1.has_property_changes());
        assert_eq!(d1.seeked_us, None);

        // Exactly 1.5s delta is not > 1.5s -> no Seeked.
        let t2 = t1 + Duration::from_secs(1);
        let status2 = PlayerStatus {
            position: Duration::from_millis(13_550), // extrapolated = 12_050ms, diff = 1500ms
            ..status0.clone()
        };
        let d2 = snap.apply_update(Some(&track), &status2, 0.8, true, false, t2);
        assert!(!d2.has_property_changes());
        assert_eq!(d2.seeked_us, None);

        // Forward seek by +1.6s vs extrapolated -> emits Seeked, no PropertiesChanged.
        let t3 = t2 + Duration::from_secs(1);
        let status3 = PlayerStatus {
            position: Duration::from_millis(16_150), // extrapolated = 14_550ms, diff = 1600ms
            ..status0.clone()
        };
        let d3 = snap.apply_update(Some(&track), &status3, 0.8, true, false, t3);
        assert!(!d3.has_property_changes());
        assert_eq!(d3.seeked_us, Some(16_150_000));

        // Backward seek while playing -> emits Seeked.
        let t4 = t3 + Duration::from_millis(200);
        let status4 = PlayerStatus {
            position: Duration::from_secs(5),
            ..status0.clone()
        };
        let d4 = snap.apply_update(Some(&track), &status4, 0.8, true, false, t4);
        assert!(!d4.has_property_changes());
        assert_eq!(d4.seeked_us, Some(5_000_000));

        // Pause, wait 10s, stay at 5s -> no Seeked, only PlaybackStatus changes once.
        let t5 = t4 + Duration::from_millis(100);
        let paused = PlayerStatus {
            state: PlayerState::Paused,
            position: Duration::from_secs(5),
            ..status0.clone()
        };
        let d5 = snap.apply_update(Some(&track), &paused, 0.8, true, false, t5);
        assert_eq!(d5.playback_status, Some(PlaybackStatus::Paused));
        assert!(d5.metadata.is_none());
        assert!(d5.volume.is_none());
        assert_eq!(d5.seeked_us, None);

        let t6 = t5 + Duration::from_secs(10);
        let d6 = snap.apply_update(Some(&track), &paused, 0.8, true, false, t6);
        assert!(!d6.has_property_changes());
        assert_eq!(d6.seeked_us, None);

        // Seek while paused -> emits Seeked.
        let t7 = t6 + Duration::from_millis(100);
        let paused_seeked = PlayerStatus {
            position: Duration::from_secs(42),
            ..paused
        };
        let d7 = snap.apply_update(Some(&track), &paused_seeked, 0.8, true, false, t7);
        assert!(!d7.has_property_changes());
        assert_eq!(d7.seeked_us, Some(42_000_000));

        // Track change resets position to 0s without emitting Seeked.
        let mut next_track = sample_track();
        next_track.id = "9999999".to_string();
        next_track.title = "Solo".to_string();
        let t8 = t7 + Duration::from_millis(100);
        let next_status = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::ZERO,
            duration: Duration::from_millis(next_track.duration_ms),
            disconnected_output: None,
            quality: Some(lossless_quality()),
            track_id: None,
        };
        let d8 = snap.apply_update(Some(&next_track), &next_status, 0.8, true, true, t8);
        assert_eq!(d8.playback_status, Some(PlaybackStatus::Playing));
        assert!(d8.metadata.is_some());
        assert_eq!(d8.can_go_previous, Some(true));
        assert_eq!(d8.seeked_us, None);
    }

    #[test]
    fn live_position_extrapolates_only_while_playing_and_clamps() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();

        let status = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(300),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: None,
            track_id: None,
        };
        snap.apply_update(Some(&track), &status, 1.0, false, false, t0);

        assert_eq!(
            snap.live_position_us(t0 + Duration::from_secs(2)),
            302_000_000
        );
        // Clamped to track duration (307s).
        assert_eq!(
            snap.live_position_us(t0 + Duration::from_secs(20)),
            307_000_000
        );

        let paused = PlayerStatus {
            state: PlayerState::Paused,
            position: Duration::from_secs(42),
            ..status.clone()
        };
        snap.apply_update(Some(&track), &paused, 1.0, false, false, t0);
        assert_eq!(
            snap.live_position_us(t0 + Duration::from_secs(10)),
            42_000_000
        );

        let stopped = PlayerStatus {
            state: PlayerState::Idle,
            position: Duration::from_secs(42),
            ..status
        };
        snap.apply_update(None, &stopped, 1.0, false, false, t0);
        assert_eq!(snap.live_position_us(t0 + Duration::from_secs(10)), 0);
    }

    #[test]
    fn late_pause_is_not_a_seek_and_does_not_extrapolate() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();
        let playing = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(10),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: None,
            track_id: None,
        };
        snap.apply_update(Some(&track), &playing, 1.0, false, false, t0);

        // Poll arrives 5s late. Playback froze at 12s, not at the extrapolated 15s.
        let paused = PlayerStatus {
            state: PlayerState::Paused,
            position: Duration::from_secs(12),
            ..playing.clone()
        };
        let diff = snap.apply_update(
            Some(&track),
            &paused,
            1.0,
            false,
            false,
            t0 + Duration::from_secs(5),
        );
        assert_eq!(diff.seeked_us, None);
        assert_eq!(
            snap.live_position_us(t0 + Duration::from_secs(40)),
            12_000_000
        );

        // A seek that lands with the pause (backward past the anchor) still emits Seeked.
        let mut snap = PlayerSnapshot::default();
        snap.apply_update(Some(&track), &playing, 1.0, false, false, t0);
        let seeked_pause = PlayerStatus {
            state: PlayerState::Paused,
            position: Duration::from_secs(1),
            ..playing.clone()
        };
        let diff = snap.apply_update(
            Some(&track),
            &seeked_pause,
            1.0,
            false,
            false,
            t0 + Duration::from_millis(200),
        );
        assert_eq!(diff.seeked_us, Some(1_000_000));
    }

    #[test]
    fn set_position_validates_track_id_and_bounds() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let status = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(10),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: None,
            track_id: None,
        };
        snap.apply_update(Some(&track), &status, 1.0, false, false, Instant::now());

        assert_eq!(
            snap.validate_set_position("/app/lyra/track/1440935467", 60_000_000),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            snap.validate_set_position("/app/lyra/track/other", 60_000_000),
            None
        );
        assert_eq!(
            snap.validate_set_position("/app/lyra/track/1440935467", -1),
            None
        );
        assert_eq!(
            snap.validate_set_position("/app/lyra/track/1440935467", 999_000_000),
            None
        );
    }

    #[test]
    fn stale_volume_tick_does_not_revert_a_commanded_volume() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();
        let playing = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(10),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: None,
            track_id: None,
        };
        snap.apply_update(Some(&track), &playing, 0.8, false, false, t0);
        snap.hold_volume(0.3, t0 + Duration::from_millis(10));

        let stale = snap.apply_update(
            Some(&track),
            &playing,
            0.8,
            false,
            false,
            t0 + Duration::from_millis(40),
        );
        assert_eq!(
            stale.volume, None,
            "stale tick must not emit the old volume"
        );
        assert!((snap.volume - 0.3).abs() < 1e-6);

        // The app caught up: hold clears, no extra signal.
        let caught_up = snap.apply_update(
            Some(&track),
            &playing,
            0.3,
            false,
            false,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(caught_up.volume, None);

        let changed = snap.apply_update(
            Some(&track),
            &playing,
            0.55,
            false,
            false,
            t0 + Duration::from_millis(100),
        );
        assert_eq!(changed.volume, Some(0.55));
    }

    #[test]
    fn stale_position_poll_does_not_emit_a_backward_seek() {
        let track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();
        let playing = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(30),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: None,
            track_id: None,
        };
        snap.apply_update(Some(&track), &playing, 1.0, false, false, t0);
        snap.hold_position(Duration::from_secs(90), t0 + Duration::from_millis(20));

        let stale_status = PlayerStatus {
            position: Duration::from_secs(30),
            ..playing.clone()
        };
        let stale = snap.apply_update(
            Some(&track),
            &stale_status,
            1.0,
            false,
            false,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(stale.seeked_us, Some(90_000_000));
        assert_ne!(stale.seeked_us, Some(30_000_000));

        let still_stale = snap.apply_update(
            Some(&track),
            &stale_status,
            1.0,
            false,
            false,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(still_stale.seeked_us, None);

        let caught = PlayerStatus {
            position: Duration::from_millis(90_200),
            ..playing
        };
        let landed = snap.apply_update(
            Some(&track),
            &caught,
            1.0,
            false,
            false,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(landed.seeked_us, None);
        assert_eq!(
            snap.live_position_us(t0 + Duration::from_millis(120)),
            90_200_000
        );
    }

    #[test]
    fn metadata_fast_path_detects_art_and_quality_transitions() {
        let mut track = sample_track();
        let mut snap = PlayerSnapshot::default();
        let t0 = Instant::now();
        let status = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(5),
            duration: Duration::from_millis(track.duration_ms),
            disconnected_output: None,
            quality: Some(aac_quality()),
            track_id: None,
        };

        let d0 = snap.apply_update(Some(&track), &status, 0.8, false, false, t0);
        assert!(d0.metadata.is_some());

        // Switching from AAC to None (both non-lossless) produces the same MetadataSnapshot,
        // so no spurious Metadata PropertiesChanged is emitted.
        let no_quality = PlayerStatus {
            quality: None,
            ..status.clone()
        };
        let d1 = snap.apply_update(
            Some(&track),
            &no_quality,
            0.8,
            false,
            false,
            t0 + Duration::from_millis(250),
        );
        assert!(d1.metadata.is_none());

        // Switching to lossless adds xesam:comment -> Metadata change is emitted.
        let hi_res = PlayerStatus {
            quality: Some(lossless_quality()),
            ..status.clone()
        };
        let d2 = snap.apply_update(
            Some(&track),
            &hi_res,
            0.8,
            false,
            false,
            t0 + Duration::from_millis(500),
        );
        assert_eq!(
            d2.metadata
                .as_ref()
                .and_then(|m| m.lossless_label.as_deref()),
            Some("24-bit/192 kHz ALAC")
        );

        // Updating artwork URL on the same track still emits Metadata.
        track.artwork.as_mut().unwrap().url_template =
            "https://example.com/art2/{w}x{h}{c}.{f}".into();
        let d3 = snap.apply_update(
            Some(&track),
            &hi_res,
            0.8,
            false,
            false,
            t0 + Duration::from_millis(750),
        );
        assert_eq!(
            d3.metadata.as_ref().and_then(|m| m.art_url.as_deref()),
            Some("https://example.com/art2/512x512bb.jpg")
        );
    }
}
