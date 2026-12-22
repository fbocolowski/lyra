//! End-to-end MPRIS2 D-Bus integration test.
//!
//! Run under a dedicated session bus:
//! ```sh
//! dbus-run-session -- cargo test -p lyra-mpris -- --include-ignored
//! ```
#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::Duration;

use lyra_core::{Artwork, AudioTraits, PlayerState, PlayerStatus, StreamQuality, Track};
use lyra_mpris::{
    BUS_NAME, CONTROL_INTERFACE, Command, ControlStatus, Mpris, OBJECT_PATH, QueueEntry, RepeatMode,
};
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue};

fn sample_track() -> Track {
    Track {
        id: "1440935467".to_string(),
        title: "Nights".to_string(),
        artist: "Frank Ocean".to_string(),
        album: "Blonde".to_string(),
        album_id: Some("1146195596".to_string()),
        artist_id: Some("442122051".to_string()),
        duration_ms: 215_000,
        track_number: Some(9),
        disc_number: Some(1),
        explicit: true,
        artwork: Some(Artwork {
            url_template: "https://is1-ssl.mzstatic.com/image/thumb/Music/{w}x{h}{c}.{f}"
                .to_string(),
            width: 3000,
            height: 3000,
            ..Default::default()
        }),
        traits: AudioTraits {
            lossless: true,
            hi_res_lossless: true,
            atmos: false,
        },
        is_music_video: false,
        in_library: false,
        date_added: None,
        ..Track::default()
    }
}

/// Both tests register the same well-known name; cargo runs them in parallel.
fn bus_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn recv_cmd(rx: &mpsc::Receiver<Command>) -> Command {
    rx.recv_timeout(Duration::from_secs(2))
        .expect("timed out waiting for MPRIS command callback")
}

#[test]
#[ignore = "requires a D-Bus session bus; run with `dbus-run-session -- cargo test -p lyra-mpris -- --include-ignored`"]
fn dbus_mpris_service_roundtrip_and_commands() {
    let _bus = bus_lock();
    let (tx, rx) = mpsc::channel();
    let mpris = Mpris::start(move |cmd| {
        let _ = tx.send(cmd);
    })
    .expect("failed to register MPRIS service on session bus");

    let track = sample_track();
    let lossless_status = PlayerStatus {
        state: PlayerState::Playing,
        position: Duration::from_secs(30),
        duration: Duration::from_millis(track.duration_ms),
        disconnected_output: None,
        quality: Some(StreamQuality {
            codec: "alac".to_string(),
            sample_rate: Some(192_000),
            bit_depth: Some(24),
            bitrate_kbps: None,
            channels: Some(2),
            spatial: false,
        }),
        track_id: None,
        ..Default::default()
    };

    mpris.update(Some(&track), &lossless_status, 0.75, true, false);

    // Connect an independent client to the session bus and inspect our service.
    let client = Connection::session().expect("failed to connect client to session bus");

    let root_proxy = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&client)
        .destination(BUS_NAME)
        .unwrap()
        .path(OBJECT_PATH)
        .unwrap()
        .interface("org.mpris.MediaPlayer2")
        .unwrap()
        .cache_properties(CacheProperties::No)
        .build()
        .expect("failed to construct root proxy");
    let player_proxy = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&client)
        .destination(BUS_NAME)
        .unwrap()
        .path(OBJECT_PATH)
        .unwrap()
        .interface("org.mpris.MediaPlayer2.Player")
        .unwrap()
        .cache_properties(CacheProperties::No)
        .build()
        .expect("failed to construct player proxy");

    // ── org.mpris.MediaPlayer2 properties ────────────────────────────────────
    assert_eq!(
        root_proxy.get_property::<String>("Identity").unwrap(),
        "Lyra"
    );
    assert_eq!(
        root_proxy.get_property::<String>("DesktopEntry").unwrap(),
        "lyra"
    );
    assert!(root_proxy.get_property::<bool>("CanRaise").unwrap());
    assert!(root_proxy.get_property::<bool>("CanQuit").unwrap());
    assert!(!root_proxy.get_property::<bool>("HasTrackList").unwrap());

    // ── org.mpris.MediaPlayer2.Player properties ─────────────────────────────
    assert_eq!(
        player_proxy
            .get_property::<String>("PlaybackStatus")
            .unwrap(),
        "Playing"
    );
    assert!((player_proxy.get_property::<f64>("Volume").unwrap() - 0.75).abs() < 1e-6);
    assert!((player_proxy.get_property::<f64>("Rate").unwrap() - 1.0).abs() < 1e-6);
    assert!(player_proxy.get_property::<bool>("CanGoNext").unwrap());
    assert!(!player_proxy.get_property::<bool>("CanGoPrevious").unwrap());
    assert!(player_proxy.get_property::<bool>("CanPlay").unwrap());
    assert!(player_proxy.get_property::<bool>("CanPause").unwrap());
    assert!(player_proxy.get_property::<bool>("CanSeek").unwrap());
    assert!(player_proxy.get_property::<bool>("CanControl").unwrap());

    let pos_us: i64 = player_proxy.get_property("Position").unwrap();
    assert!(
        (30_000_000..35_000_000).contains(&pos_us),
        "unexpected live Position: {pos_us}"
    );

    let metadata: HashMap<String, OwnedValue> = player_proxy.get_property("Metadata").unwrap();
    let track_id = OwnedObjectPath::try_from(metadata["mpris:trackid"].try_clone().unwrap())
        .expect("mpris:trackid must be an ObjectPath");
    assert_eq!(track_id.as_str(), "/app/lyra/track/1440935467");
    assert_eq!(
        i64::try_from(&metadata["mpris:length"]).unwrap(),
        215_000_000
    );
    assert_eq!(
        String::try_from(metadata["mpris:artUrl"].try_clone().unwrap()).unwrap(),
        "https://is1-ssl.mzstatic.com/image/thumb/Music/512x512bb.jpg"
    );
    assert_eq!(
        String::try_from(metadata["xesam:title"].try_clone().unwrap()).unwrap(),
        "Nights"
    );
    assert_eq!(
        Vec::<String>::try_from(metadata["xesam:artist"].try_clone().unwrap()).unwrap(),
        vec!["Frank Ocean".to_string()]
    );
    assert_eq!(
        String::try_from(metadata["xesam:album"].try_clone().unwrap()).unwrap(),
        "Blonde"
    );
    assert_eq!(i32::try_from(&metadata["xesam:trackNumber"]).unwrap(), 9);
    assert_eq!(i32::try_from(&metadata["xesam:discNumber"]).unwrap(), 1);
    assert_eq!(
        Vec::<String>::try_from(metadata["xesam:comment"].try_clone().unwrap()).unwrap(),
        vec!["24-bit/192 kHz ALAC".to_string()]
    );

    // Optional real-world check with `playerctl -p lyra metadata` when installed.
    if let Ok(out) = std::process::Command::new("playerctl")
        .args(["-p", "lyra", "metadata"])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "playerctl -p lyra metadata failed: stdout={stdout} stderr={stderr}"
        );
        eprintln!("--- playerctl -p lyra metadata ---\n{stdout}---");
        assert!(stdout.contains("xesam:title") && stdout.contains("Nights"));
        assert!(stdout.contains("xesam:artist") && stdout.contains("Frank Ocean"));
        assert!(stdout.contains("xesam:album") && stdout.contains("Blonde"));
        assert!(stdout.contains("mpris:artUrl") && stdout.contains("512x512bb.jpg"));
        assert!(stdout.contains("xesam:comment") && stdout.contains("24-bit/192 kHz ALAC"));
    }

    // ── Subscribe to PropertiesChanged + Seeked signals before triggering updates ──
    let props_proxy = Proxy::new(
        &client,
        BUS_NAME,
        OBJECT_PATH,
        "org.freedesktop.DBus.Properties",
    )
    .expect("failed to construct Properties proxy");
    let mut props_signals = props_proxy
        .receive_signal("PropertiesChanged")
        .expect("failed to subscribe to PropertiesChanged");
    let mut seeked_signals = player_proxy
        .receive_signal("Seeked")
        .expect("failed to subscribe to Seeked");

    // ── Fire D-Bus commands and verify callback delivery ─────────────────────
    player_proxy.call_noreply("PlayPause", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::PlayPause);

    player_proxy.call_noreply("Seek", &(5_000_000i64,)).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Seek(5_000_000));

    player_proxy
        .call_noreply("Seek", &(-2_500_000i64,))
        .unwrap();
    assert_eq!(recv_cmd(&rx), Command::Seek(-2_500_000));

    let valid_path = ObjectPath::try_from("/app/lyra/track/1440935467").unwrap();
    player_proxy
        .call_noreply("SetPosition", &(&valid_path, 90_000_000i64))
        .unwrap();
    assert_eq!(recv_cmd(&rx), Command::SetPosition(Duration::from_secs(90)));

    // Mismatched track id must be ignored per MPRIS2 spec.
    let wrong_path = ObjectPath::try_from("/app/lyra/track/different").unwrap();
    player_proxy
        .call_noreply("SetPosition", &(&wrong_path, 90_000_000i64))
        .unwrap();

    player_proxy.call_noreply("Play", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Play);

    player_proxy.call_noreply("Pause", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Pause);

    player_proxy.call_noreply("Stop", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Stop);

    player_proxy.call_noreply("Next", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Next);

    player_proxy.call_noreply("Previous", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Previous);

    player_proxy.set_property("Volume", 0.42f64).unwrap();
    assert_eq!(recv_cmd(&rx), Command::SetVolume(0.42));
    assert!((player_proxy.get_property::<f64>("Volume").unwrap() - 0.42).abs() < 1e-6);

    // Consume the Volume PropertiesChanged emitted by set_property.
    let vol_sig = props_signals
        .next()
        .expect("expected Volume PropertiesChanged");
    let (iface, changed, _invalidated): (String, HashMap<String, OwnedValue>, Vec<String>) =
        vol_sig.body().deserialize().unwrap();
    assert_eq!(iface, "org.mpris.MediaPlayer2.Player");
    assert!(changed.contains_key("Volume"));

    root_proxy.call_noreply("Raise", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Raise);

    root_proxy.call_noreply("Quit", &()).unwrap();
    assert_eq!(recv_cmd(&rx), Command::Quit);

    // ── Verify PropertiesChanged diffing + Seeked signal on update() ─────────
    let seeked_paused_status = PlayerStatus {
        state: PlayerState::Paused,
        position: Duration::from_secs(95), // jumped >1.5s from ~30s
        duration: Duration::from_millis(track.duration_ms),
        disconnected_output: Some("Headphones".into()),
        quality: Some(StreamQuality {
            codec: "alac".to_string(),
            sample_rate: Some(192_000),
            bit_depth: Some(24),
            bitrate_kbps: None,
            channels: Some(2),
            spatial: false,
        }),
        track_id: None,
        ..Default::default()
    };
    mpris.update(Some(&track), &seeked_paused_status, 0.42, true, false);

    let sig = props_signals
        .next()
        .expect("expected PlaybackStatus PropertiesChanged");
    let (iface, changed, invalidated): (String, HashMap<String, OwnedValue>, Vec<String>) =
        sig.body().deserialize().unwrap();
    assert_eq!(iface, "org.mpris.MediaPlayer2.Player");
    assert!(invalidated.is_empty());
    assert_eq!(
        changed.keys().cloned().collect::<Vec<_>>(),
        vec!["PlaybackStatus".to_string()],
        "only PlaybackStatus should be in PropertiesChanged, got {:?}",
        changed.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        String::try_from(changed["PlaybackStatus"].try_clone().unwrap()).unwrap(),
        "Paused"
    );

    let seek_sig = seeked_signals.next().expect("expected Seeked signal");
    let seek_pos: i64 = seek_sig.body().deserialize().unwrap();
    assert_eq!(seek_pos, 95_000_000);

    // Switching to lossy AAC drops xesam:comment from Metadata.
    let aac_status = PlayerStatus {
        quality: Some(StreamQuality {
            codec: "aac".to_string(),
            sample_rate: None,
            bit_depth: None,
            bitrate_kbps: Some(256),
            channels: Some(2),
            spatial: false,
        }),
        ..seeked_paused_status
    };
    mpris.update(Some(&track), &aac_status, 0.42, true, false);

    let meta_sig = props_signals
        .next()
        .expect("expected Metadata PropertiesChanged");
    let (_iface, changed, _inv): (String, HashMap<String, OwnedValue>, Vec<String>) =
        meta_sig.body().deserialize().unwrap();
    assert_eq!(
        changed.keys().cloned().collect::<Vec<_>>(),
        vec!["Metadata".to_string()]
    );
    let updated_meta: HashMap<String, OwnedValue> = player_proxy.get_property("Metadata").unwrap();
    assert!(
        !updated_meta.contains_key("xesam:comment"),
        "xesam:comment must be omitted for lossy AAC"
    );
}

#[test]
#[ignore = "requires a D-Bus session bus; run with `dbus-run-session -- cargo test -p lyra-mpris -- --include-ignored`"]
fn stale_status_does_not_rewind_volume_or_seek() {
    let _bus = bus_lock();
    let (tx, rx) = mpsc::channel();
    let mpris = Mpris::start(move |cmd| {
        let _ = tx.send(cmd);
    })
    .expect("register MPRIS");

    let track = sample_track();
    let playing = PlayerStatus {
        state: PlayerState::Playing,
        position: Duration::from_secs(30),
        duration: Duration::from_millis(track.duration_ms),
        disconnected_output: None,
        quality: None,
        track_id: None,
        ..Default::default()
    };
    mpris.update(Some(&track), &playing, 0.8, false, false);

    let client = Connection::session().expect("client bus");
    let player_proxy = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&client)
        .destination(BUS_NAME)
        .unwrap()
        .path(OBJECT_PATH)
        .unwrap()
        .interface("org.mpris.MediaPlayer2.Player")
        .unwrap()
        .cache_properties(CacheProperties::No)
        .build()
        .expect("player proxy");

    player_proxy.set_property("Volume", 0.25f64).unwrap();
    assert_eq!(recv_cmd(&rx), Command::SetVolume(0.25));

    // Status tick still carrying the pre-command slider value.
    mpris.update(Some(&track), &playing, 0.8, false, false);
    let volume: f64 = player_proxy.get_property("Volume").unwrap();
    assert!(
        (volume - 0.25).abs() < 1e-6,
        "stale tick rewound Volume to {volume}"
    );

    let path = ObjectPath::try_from("/app/lyra/track/1440935467").unwrap();
    player_proxy
        .call_noreply("SetPosition", &(&path, 80_000_000i64))
        .unwrap();
    assert_eq!(recv_cmd(&rx), Command::SetPosition(Duration::from_secs(80)));

    let mut seeked = player_proxy
        .receive_signal("Seeked")
        .expect("subscribe Seeked");
    let stale = PlayerStatus {
        position: Duration::from_secs(30),
        ..playing
    };
    mpris.update(Some(&track), &stale, 0.25, false, false);
    let sig = seeked
        .next()
        .expect("expected Seeked for the commanded position");
    let pos: i64 = sig.body().deserialize().unwrap();
    assert_eq!(pos, 80_000_000, "stale poll must not Seeked back to {pos}");
    let live: i64 = player_proxy.get_property("Position").unwrap();
    assert!(
        (79_000_000..85_000_000).contains(&live),
        "Position rewound to {live}"
    );
}

#[test]
#[ignore = "requires a D-Bus session bus; run with `dbus-run-session -- cargo test -p lyra-mpris -- --include-ignored`"]
fn dbus_lyra_control_interface_roundtrip() {
    let _bus = bus_lock();
    let (tx, rx) = mpsc::channel();
    let mpris = Mpris::start(move |cmd| {
        let _ = tx.send(cmd);
    })
    .expect("failed to register MPRIS service on session bus");

    let track = sample_track();
    let mut next_track = sample_track();
    next_track.id = "987654321".to_string();
    next_track.title = "Solo".to_string();
    next_track.duration_ms = 257_000;

    let status = PlayerStatus {
        state: PlayerState::Playing,
        position: Duration::from_secs(45),
        duration: Duration::from_millis(track.duration_ms),
        disconnected_output: None,
        quality: Some(StreamQuality {
            codec: "alac".to_string(),
            sample_rate: Some(192_000),
            bit_depth: Some(24),
            bitrate_kbps: None,
            channels: Some(2),
            spatial: false,
        }),
        track_id: Some(track.id.clone()),
        ..Default::default()
    };

    mpris.update(Some(&track), &status, 0.80, true, false);

    let client = Connection::session().expect("failed to connect client to session bus");
    let control_proxy = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&client)
        .destination(BUS_NAME)
        .unwrap()
        .path(OBJECT_PATH)
        .unwrap()
        .interface(CONTROL_INTERFACE)
        .unwrap()
        .cache_properties(CacheProperties::No)
        .build()
        .expect("failed to construct control proxy");

    // Backwards-compatible fallback before update_control() is ever called.
    let initial_queue_json: String = control_proxy.call("QueueJson", &()).unwrap();
    let initial_queue: Vec<QueueEntry> = serde_json::from_str(&initial_queue_json).unwrap();
    assert_eq!(initial_queue.len(), 1);
    assert_eq!(initial_queue[0].id, "1440935467");
    assert!(initial_queue[0].current);

    // Populate shuffle/repeat + full queue snapshot via update_control().
    mpris.update_control(true, RepeatMode::All, Some(&track), &[&next_track]);

    let status_json: String = control_proxy.call("StatusJson", &()).unwrap();
    let parsed: ControlStatus = serde_json::from_str(&status_json).unwrap();
    assert_eq!(parsed.state, "Playing");
    assert_eq!(parsed.track_id.as_deref(), Some("1440935467"));
    assert_eq!(parsed.title.as_deref(), Some("Nights"));
    assert_eq!(parsed.artist.as_deref(), Some("Frank Ocean"));
    assert_eq!(parsed.album.as_deref(), Some("Blonde"));
    assert!(
        (45_000..50_000).contains(&parsed.position_ms),
        "unexpected live position_ms: {}",
        parsed.position_ms
    );
    assert_eq!(parsed.duration_ms, 215_000);
    assert!((parsed.volume - 0.80).abs() < 1e-6);
    assert!(parsed.shuffle);
    assert_eq!(parsed.repeat, RepeatMode::All);
    assert!(parsed.can_next);
    assert!(!parsed.can_prev);
    let q = parsed.quality.expect("expected quality snapshot");
    assert_eq!(q.label, "24-bit/192 kHz ALAC");
    assert_eq!(q.codec, "alac");
    assert_eq!(q.sample_rate, Some(192_000));
    assert_eq!(q.bit_depth, Some(24));
    assert_eq!(q.channels, Some(2));
    assert!(!q.spatial);

    let queue_json: String = control_proxy.call("QueueJson", &()).unwrap();
    let queue: Vec<QueueEntry> = serde_json::from_str(&queue_json).unwrap();
    assert_eq!(queue.len(), 2);
    assert_eq!(queue[0].id, "1440935467");
    assert_eq!(queue[0].title, "Nights");
    assert!(queue[0].current);
    assert_eq!(queue[1].id, "987654321");
    assert_eq!(queue[1].title, "Solo");
    assert_eq!(queue[1].duration_ms, 257_000);
    assert!(!queue[1].current);

    // PlayTrack delivers Command::PlayTrack and rejects empty track ids.
    control_proxy
        .call::<_, _, ()>("PlayTrack", &("987654321",))
        .unwrap();
    assert_eq!(recv_cmd(&rx), Command::PlayTrack("987654321".to_string()));
    assert!(
        control_proxy
            .call::<_, _, ()>("PlayTrack", &("   ",))
            .is_err()
    );

    // PlayTracks delivers Command::PlayTracks with full queue and start index, and rejects invalid args.
    control_proxy
        .call::<_, _, ()>("PlayTracks", &(vec![" 1440935467 ", "987654321"], 1u32))
        .unwrap();
    assert_eq!(
        recv_cmd(&rx),
        Command::PlayTracks {
            track_ids: vec!["1440935467".to_string(), "987654321".to_string()],
            start: 1,
        }
    );
    assert!(
        control_proxy
            .call::<_, _, ()>("PlayTracks", &(Vec::<String>::new(), 0u32))
            .is_err()
    );
    assert!(
        control_proxy
            .call::<_, _, ()>("PlayTracks", &(vec!["1440935467", "  "], 0u32))
            .is_err()
    );
    assert!(
        control_proxy
            .call::<_, _, ()>("PlayTracks", &(vec!["1440935467"], 1u32))
            .is_err()
    );

    // SetVolume delivers Command::SetVolume and clamps to [0.0, 1.0].
    control_proxy
        .call::<_, _, ()>("SetVolume", &(0.35f64,))
        .unwrap();
    assert_eq!(recv_cmd(&rx), Command::SetVolume(0.35));
    let updated_json: String = control_proxy.call("StatusJson", &()).unwrap();
    let updated: ControlStatus = serde_json::from_str(&updated_json).unwrap();
    assert!((updated.volume - 0.35).abs() < 1e-6);
}

#[test]
fn start_without_session_bus_returns_error_and_never_panics() {
    if std::env::var_os("LYRA_MPRIS_VERIFY_NO_BUS").is_some() {
        let err = Mpris::start(|_| {}).expect_err("expected bus error when no session bus exists");
        assert!(!err.to_string().is_empty());
        return;
    }

    let exe = std::env::current_exe().expect("current_exe");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "start_without_session_bus_returns_error_and_never_panics",
            "--nocapture",
        ])
        .env("LYRA_MPRIS_VERIFY_NO_BUS", "1")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/lyra-mpris-no-bus",
        )
        .output()
        .expect("spawn no-bus child test");
    assert!(
        out.status.success(),
        "no-bus child failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
