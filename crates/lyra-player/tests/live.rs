//! Live end-to-end verification of `NativePlayback` through the `lyra_core::Playback` trait.
//!
//! Run against an isolated PipeWire instance (never real speakers) with Lyra closed:
//!   LYRA_TEST_TARGET=lyra.test cargo test --release -p lyra-player --test live -- --ignored --nocapture
use lyra_core::{Credentials, EqualizerSettings, Playback, PlayerState, QualityPref, Track};
use lyra_player::NativePlayback;
use std::time::{Duration, Instant};
use std::{env, thread};

fn wait_until(timeout: Duration, label: &str, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "timed out waiting for: {label}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn track(id: &str) -> Track {
    Track {
        id: id.into(),
        ..Track::default()
    }
}

#[test]
#[ignore = "uses saved FairPlay session, Apple Music network, and LYRA_TEST_TARGET"]
fn live_native_playback_end_to_end() {
    let target =
        env::var("LYRA_TEST_TARGET").expect("set LYRA_TEST_TARGET to an isolated null sink");
    let playback = NativePlayback::new();

    // 1. Saved FairPlay session restores on the background thread.
    wait_until(Duration::from_secs(30), "FairPlay restore", || {
        let st = playback.lossless_status().expect("lossless_status");
        assert!(st.available, "FairPlay should be available: {st:?}");
        st.active && !st.restoring
    });
    let st = playback.lossless_status().unwrap();
    eprintln!("lossless_status: active={} detail={}", st.active, st.detail);

    // 2. Account credentials + storefront discovery (never log tokens).
    let drm_acct = playback.drm_account().expect("drm_account");
    assert!(!drm_acct.media_user_token.is_empty());
    let dev = lyra_apple::AppleMusic::fetch_developer_token().expect("developer token");
    let storefront = lyra_apple::AppleMusic::new(Credentials {
        developer_token: dev.clone(),
        media_user_token: drm_acct.media_user_token.clone(),
        storefront: String::new(),
    })
    .account_storefront()
    .expect("storefront");
    playback
        .set_credentials(&Credentials {
            developer_token: dev,
            media_user_token: drm_acct.media_user_token,
            storefront: storefront.clone(),
        })
        .expect("set_credentials");
    eprintln!("credentials applied for storefront={storefront}");

    // 3. Output device listing and selection.
    let devices = playback.output_devices().expect("output_devices");
    assert!(
        devices.iter().any(|d| d.active),
        "expected the output playing now to be marked: {devices:?}"
    );
    assert!(
        devices.iter().any(|d| d.id == target),
        "target {target} not in {devices:?}"
    );
    playback
        .set_output_device(&target)
        .expect("set_output_device");
    let devices = playback
        .output_devices()
        .expect("output_devices after select");
    assert!(devices.iter().any(|d| d.id == target && d.active));
    eprintln!(
        "selected isolated target {target} ({} devices listed)",
        devices.len()
    );

    // 4. Play a 96 kHz / 24-bit ALAC track ("Loser" = 1836226731).
    let q = playback
        .play(&track("1836226731"), QualityPref::HiResLossless.into(), 0)
        .expect("play ALAC");
    eprintln!("ALAC quality: {q:?}");
    assert_eq!(q.codec, "alac");
    assert_eq!(q.sample_rate, Some(96_000));
    assert_eq!(q.bit_depth, Some(24));

    wait_until(Duration::from_secs(10), "ALAC playing", || {
        let s = playback.status().unwrap();
        s.state == PlayerState::Playing && s.position > Duration::from_millis(200)
    });
    let s1 = playback.status().unwrap();
    eprintln!("ALAC playing at {:?} / {:?}", s1.position, s1.duration);

    // 5. Live volume and EQ controls while playing.
    playback.set_volume(50).expect("set_volume 50");
    playback
        .set_equalizer(&EqualizerSettings {
            enabled: true,
            preamp: 0.0,
            bands: [0.0, 0.0, 0.0, 0.0, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0],
            ..EqualizerSettings::default()
        })
        .expect("set_equalizer on");
    thread::sleep(Duration::from_millis(150));
    playback
        .set_equalizer(&EqualizerSettings::default())
        .expect("set_equalizer off");
    playback.set_volume(100).expect("set_volume 100");
    eprintln!("live volume + EQ toggled cleanly");

    // 6. Pause freezes position, resume advances.
    playback.pause().expect("pause");
    wait_until(Duration::from_secs(3), "paused", || {
        playback.status().unwrap().state == PlayerState::Paused
    });
    thread::sleep(Duration::from_millis(200));
    let p_frozen1 = playback.status().unwrap().position;
    thread::sleep(Duration::from_millis(200));
    let p_frozen2 = playback.status().unwrap().position;
    assert_eq!(p_frozen1, p_frozen2, "position moved while paused");
    playback.resume().expect("resume");
    wait_until(Duration::from_secs(3), "resumed", || {
        let s = playback.status().unwrap();
        s.state == PlayerState::Playing && s.position > p_frozen2 + Duration::from_millis(100)
    });
    eprintln!("pause/resume ok (frozen at {p_frozen1:?})");

    // 7. Seek to 60 s: verify status never flashes Idle during seek!
    let seek_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = seek_done.clone();
    let seen_idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let idle_flag = seen_idle.clone();
    thread::scope(|scope| {
        scope.spawn(|| {
            while !flag.load(std::sync::atomic::Ordering::Acquire) {
                if playback.status().unwrap().state == PlayerState::Idle {
                    idle_flag.store(true, std::sync::atomic::Ordering::Release);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        playback.seek(60_000).expect("seek 60s");
        flag.store(true, std::sync::atomic::Ordering::Release);
    });
    assert!(
        !seen_idle.load(std::sync::atomic::Ordering::Acquire),
        "status() flashed Idle during seek"
    );
    wait_until(Duration::from_secs(10), "playing after seek", || {
        let s = playback.status().unwrap();
        s.state == PlayerState::Playing
            && s.position >= Duration::from_secs(60) + Duration::from_millis(150)
    });
    let after_seek = playback.status().unwrap();
    eprintln!(
        "seek ok: playing at {:?} (never flashed Idle)",
        after_seek.position
    );

    // 8. Prefetch + play AAC 256 kbps via FairPlay ("Thinkin Bout You" = 1440766128).
    playback
        .prefetch(&[track("1440766128")], QualityPref::High.into())
        .expect("prefetch");
    let q_aac = playback
        .play(&track("1440766128"), QualityPref::High.into(), 0)
        .expect("play AAC");
    eprintln!("AAC quality: {q_aac:?}");
    assert_eq!(q_aac.codec, "aac");
    assert_eq!(q_aac.sample_rate, Some(44_100));
    assert_eq!(q_aac.bitrate_kbps, Some(256));
    wait_until(Duration::from_secs(10), "AAC playing", || {
        let s = playback.status().unwrap();
        s.state == PlayerState::Playing && s.position > Duration::from_millis(200)
    });
    eprintln!("AAC playing at {:?}", playback.status().unwrap().position);

    // 9. Stop clears state cleanly.
    playback.stop().expect("stop");
    assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
    eprintln!("ALL LIVE NATIVE PLAYBACK CHECKS PASSED");

    // 10. Exit without running FairPlay's hanging Android exit handlers.
    lyra_player::exit(0);
}

/// A FairPlay-ready playback with credentials applied, playing on `LYRA_TEST_TARGET`.
fn ready_playback() -> NativePlayback {
    let target =
        env::var("LYRA_TEST_TARGET").expect("set LYRA_TEST_TARGET to an isolated null sink");
    let playback = NativePlayback::new();
    wait_until(Duration::from_secs(30), "FairPlay restore", || {
        let st = playback.lossless_status().expect("lossless_status");
        st.active && !st.restoring
    });
    let drm_acct = playback.drm_account().expect("drm_account");
    let dev = lyra_apple::AppleMusic::fetch_developer_token().expect("developer token");
    let storefront = lyra_apple::AppleMusic::new(Credentials {
        developer_token: dev.clone(),
        media_user_token: drm_acct.media_user_token.clone(),
        storefront: String::new(),
    })
    .account_storefront()
    .expect("storefront");
    playback
        .set_credentials(&Credentials {
            developer_token: dev,
            media_user_token: drm_acct.media_user_token,
            storefront,
        })
        .expect("set_credentials");
    playback
        .set_output_device(&target)
        .expect("set_output_device");
    playback
}

/// Waits for `codec` while checking playback never errors or stops moving for long.
fn wait_for_codec(playback: &NativePlayback, codec: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last = (Instant::now(), Duration::ZERO);
    loop {
        let s = playback.status().unwrap();
        assert_ne!(s.state, PlayerState::Error, "playback failed");
        if s.position > last.1 {
            last = (Instant::now(), s.position);
        }
        assert!(
            last.0.elapsed() < Duration::from_secs(8),
            "playback stalled at {:?}",
            s.position
        );
        let now = s.quality.as_ref().map(|q| q.codec.as_str());
        if now == Some(codec) {
            eprintln!("now {codec} at {:?}: {:?}", s.position, s.quality);
            return;
        }
        assert!(Instant::now() < deadline, "still {now:?}, wanted {codec}");
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "uses saved FairPlay session, Apple Music network, LYRA_TEST_TARGET and LYRA_NET_LIMIT"]
fn live_quality_follows_the_network() {
    let limit = env::var("LYRA_NET_LIMIT").expect("set LYRA_NET_LIMIT to a writable file");
    let set_limit = |kbps: u32| std::fs::write(&limit, kbps.to_string()).unwrap();
    let _ = env_logger::builder().format_timestamp_millis().try_init();
    // Slower than lossless, faster than 256 kbps AAC.
    set_limit(500);
    let playback = ready_playback();

    // Nothing measured yet: lossless starts, falls behind, and moves to AAC mid-track.
    let q = playback
        .play(&track("1836226731"), QualityPref::Lossless.into(), 0)
        .expect("play");
    eprintln!("started on {q:?}");
    assert_eq!(q.codec, "alac");
    wait_for_codec(&playback, "aac", Duration::from_secs(60));

    // The network recovers: back to lossless.
    set_limit(0);
    wait_for_codec(&playback, "alac", Duration::from_secs(120));

    // Slow again, measured: the next lossless play starts on AAC.
    set_limit(400);
    playback.seek(5_000).expect("seek");
    wait_for_codec(&playback, "aac", Duration::from_secs(60));
    // The next start decides on what the meter has measured, so wait until it has seen
    // the slow link (the limit file is re-read once a second).
    wait_until(
        Duration::from_secs(60),
        "the meter to see the slow link",
        || {
            lyra_stream::meter::Meter::global()
                .estimate()
                .is_some_and(|e| e.bits_per_sec < 600_000.0)
        },
    );
    let q = playback
        .play(&track("1440766128"), QualityPref::Lossless.into(), 0)
        .expect("play second");
    eprintln!("second track started on {q:?}");
    assert_eq!(
        q.codec, "aac",
        "a measured slow network should start on AAC"
    );
    wait_for_codec(&playback, "aac", Duration::from_secs(10));

    playback.stop().expect("stop");
    set_limit(0);
    eprintln!("ADAPTIVE QUALITY CHECKS PASSED");
    lyra_player::exit(0);
}
