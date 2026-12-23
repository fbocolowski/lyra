use std::time::Duration;

use rune::{Env, Runtime};

use super::*;
use crate::app::{Load, Panel, PlaybarStyle, Saved};
use crate::backend::Backend;
use crate::queue::{QueueEdit, Start};
use crate::ui::mini::MiniStyle;
use lyra_core::{Blend, TransitionMode};

const LENGTH: f32 = 6.0;

fn song(id: &str, title: &str) -> Track {
    Track {
        id: id.into(),
        title: title.into(),
        artist: format!("{title} Artist"),
        album: format!("{title} Album"),
        album_id: Some(format!("album-{id}")),
        duration_ms: 180_000,
        artwork: Some(lyra_core::Artwork {
            url_template: format!("mock://{id}"),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The first song playing, two more queued, and the engine's first poll answered.
fn player() -> Lyra {
    let mut app = Lyra::new(Backend::mock(), Saved::default());
    app.sync = true;
    app.transition_mode = TransitionMode::AutoMix;
    app.play_tracks(
        vec![song("a", "Alpha"), song("b", "Beta"), song("c", "Gamma")],
        Start::Track(0),
    );
    poll(&mut app, status("a", 0, 60.0, None));
    app
}

fn status(id: &str, transition_seq: u64, at_secs: f32, blend: Option<Blend>) -> PlayerStatus {
    PlayerStatus {
        state: PlayerState::Playing,
        position: Duration::from_secs_f32(at_secs),
        duration: Duration::from_secs(180),
        track_id: Some(id.into()),
        transition_seq,
        blend,
        ..PlayerStatus::default()
    }
}

/// What the engine reports at `progress` of the overlap from `a` into `b`.
fn mixing(progress: f32) -> PlayerStatus {
    let elapsed = progress * LENGTH;
    let blend = Blend {
        from_id: "a".into(),
        to_id: "b".into(),
        mode: TransitionMode::AutoMix,
        elapsed: Duration::from_secs_f32(elapsed),
        length: Duration::from_secs_f32(LENGTH),
        transition_seq: 1,
    };
    if progress < 0.5 {
        status("a", 0, 180.0 - LENGTH + elapsed, Some(blend))
    } else {
        status("b", 1, elapsed, Some(blend))
    }
}

fn poll(app: &mut Lyra, st: PlayerStatus) -> bool {
    app.on_status(app.play_seq, Ok(st))
}

/// The songs being mixed and whether the second has taken over.
fn mix(app: &Lyra) -> Option<(&str, &str, bool)> {
    app.mix
        .as_ref()
        .map(|m| (m.from.id.as_str(), m.to.id.as_str(), m.handed_over))
}

#[test]
fn follows_the_overlap_from_start_to_end() {
    let mut app = player();
    assert_eq!(mix(&app), None);

    assert!(poll(&mut app, mixing(0.1)));
    assert_eq!(mix(&app), Some(("a", "b", false)));
    assert_eq!(app.now.as_ref().unwrap().id, "a");

    app.clock += 1.2;
    let rev = app.mix.as_ref().unwrap().rev();
    poll(&mut app, mixing(0.3));
    assert_eq!(app.mix.as_ref().unwrap().rev(), rev, "the clock agreed");

    app.clock += 1.8;
    assert!(poll(&mut app, mixing(0.6)));
    assert_eq!(mix(&app), Some(("a", "b", true)));
    assert_eq!(app.now.as_ref().unwrap().id, "b");

    app.clock += 2.4;
    assert!(poll(&mut app, status("b", 1, LENGTH, None)));
    assert_eq!(mix(&app), None);
    assert_eq!(app.now.as_ref().unwrap().id, "b");
}

#[test]
fn a_first_poll_after_the_handover_still_knows_the_outgoing_song() {
    let mut app = player();
    poll(&mut app, mixing(0.7));
    assert_eq!(mix(&app), Some(("a", "b", true)));
}

#[test]
fn the_same_song_twice_still_hands_over() {
    let mut app = player();
    app.play_tracks(
        vec![song("a", "Alpha"), song("a", "Alpha")],
        Start::Track(0),
    );
    poll(&mut app, status("a", 0, 60.0, None));
    let twice = |progress| {
        let mut st = mixing(progress);
        st.track_id = Some("a".into());
        st.blend.as_mut().unwrap().to_id = "a".into();
        st
    };
    poll(&mut app, twice(0.2));
    assert_eq!(mix(&app), Some(("a", "a", false)));
    poll(&mut app, twice(0.7));
    assert_eq!(mix(&app), Some(("a", "a", true)));
}

#[test]
fn a_pause_holds_the_animation_where_it_is() {
    let mut app = player();
    poll(&mut app, mixing(0.2));
    app.clock += 0.6;
    app.toggle_play();
    let held = app.mix.as_ref().unwrap().progress(app.clock);
    assert!((held - 0.3).abs() < 0.01, "{held}");
    app.clock += 30.0;
    let mut paused = mixing(0.3);
    paused.state = PlayerState::Paused;
    poll(&mut app, paused);
    assert_eq!(app.mix.as_ref().unwrap().progress(app.clock), held);
    app.toggle_play();
    app.clock += 0.6;
    let on = app.mix.as_ref().unwrap().progress(app.clock);
    assert!((on - 0.4).abs() < 0.01, "{on}");
}

#[test]
fn skip_seek_stop_and_a_new_output_end_it_at_once() {
    type Cut = (&'static str, fn(&mut Lyra));
    let cuts: [Cut; 5] = [
        ("next", Lyra::next),
        ("seek", |app| app.seek_ms(20_000.0)),
        ("previous", Lyra::prev),
        ("stop", Lyra::stop_playback),
        ("output", |app| app.select_output_device("other".into())),
    ];
    for (what, cut) in cuts {
        for progress in [0.3, 0.7] {
            let mut app = player();
            poll(&mut app, mixing(progress));
            assert!(app.mix.is_some());
            cut(&mut app);
            assert_eq!(mix(&app), None, "{what} at {progress}");
        }
    }
}

#[test]
fn a_poll_sent_before_the_cut_does_not_bring_it_back() {
    let mut app = player();
    poll(&mut app, mixing(0.3));
    app.status_in_flight = true;
    app.select_output_device("other".into());
    poll(&mut app, mixing(0.35));
    assert_eq!(mix(&app), None, "that answer left before the cut");
    poll(&mut app, mixing(0.4));
    assert!(app.mix.is_some(), "later answers count again");
}

#[test]
fn taking_the_incoming_song_out_of_the_queue_ends_it() {
    let mut app = player();
    poll(&mut app, mixing(0.2));
    app.edit_queue(0, "b", QueueEdit::Remove);
    assert!(poll(&mut app, mixing(0.25)));
    assert_eq!(mix(&app), None);
}

#[test]
fn gapless_shows_no_animation() {
    let mut app = player();
    poll(&mut app, status("b", 1, 0.2, None));
    assert_eq!(mix(&app), None);
}

// ---- what is on screen ----

fn runtime(app: Lyra) -> Runtime<Lyra> {
    let size = match app.mini.style {
        _ if !app.mini.active => (1440.0, 900.0),
        MiniStyle::Square => (320.0, 320.0),
        // The width that leaves the names the least room.
        MiniStyle::Strip => (420.0, 84.0),
    };
    let mut rt = Runtime::new(app, crate::ui::view, size, Env::default());
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<Lyra>) {
    rt.invalidate();
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
}

/// Runs the renderer and the app clock together.
fn run(rt: &mut Runtime<Lyra>, secs: f64) {
    let frames = (secs * 60.0).round() as usize;
    for _ in 0..frames {
        rt.state.clock += 1.0 / 60.0;
        rt.frame(1.0 / 60.0);
    }
}

/// Applies a poll with the song paused at `progress`, so frames can be compared.
fn hold(rt: &mut Runtime<Lyra>, progress: f32) {
    let mut st = mixing(progress);
    st.state = PlayerState::Paused;
    poll(&mut rt.state, st);
    settle(rt);
}

fn opacity(rt: &Runtime<Lyra>, key: &str) -> f32 {
    rt.presented(key).unwrap_or_else(|| panic!("no {key}")).1
}

/// Where the incoming cover's mask starts, in points from the cover's own left edge.
fn wipe(rt: &Runtime<Lyra>) -> f32 {
    let mask = rt.presented("mix-cover").expect("mix-cover").0;
    let art = rt
        .presented("fs-art")
        .or_else(|| rt.presented("mini-art"))
        .expect("cover")
        .0;
    mask[0] - art[0]
}

fn shows(rt: &Runtime<Lyra>, text: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.opacity > 0.01 && e.text.as_deref() == Some(text))
}

#[test]
fn the_cover_wipes_with_the_audio_and_leaves_nothing_behind() {
    let mut app = player();
    app.fullscreen = true;
    let mut rt = runtime(app);
    assert!(rt.presented("mix-cover").is_none());

    poll(&mut rt.state, mixing(0.0));
    rt.invalidate();
    rt.frame(0.0);
    let start = wipe(&rt);
    run(&mut rt, 1.5);
    let quarter = wipe(&rt);
    run(&mut rt, 1.2);
    let later = wipe(&rt);
    assert!(
        start > quarter && quarter > later,
        "{start} {quarter} {later}"
    );
    let (first, second) = ((start - quarter) / 1.5, (quarter - later) / 1.2);
    assert!((first - second).abs() < first * 0.05, "a steady pace");

    poll(&mut rt.state, status("b", 1, LENGTH, None));
    settle(&mut rt);
    assert!(rt.presented("mix-cover").is_none());
    assert!(shows(&rt, "Beta"));
    assert!(!shows(&rt, "Alpha"));
}

#[test]
fn the_title_changes_halfway_and_only_one_is_ever_shown() {
    let mut app = player();
    app.fullscreen = true;
    let mut rt = runtime(app);
    hold(&mut rt, 0.2);
    assert!(opacity(&rt, "fs-meta") > 0.99);
    assert!(shows(&rt, "Alpha") && !shows(&rt, "Beta"));
    hold(&mut rt, 0.499);
    assert!(opacity(&rt, "fs-meta") < 0.01);
    hold(&mut rt, 0.501);
    assert!(opacity(&rt, "fs-meta") < 0.01);
    hold(&mut rt, 0.8);
    assert!(opacity(&rt, "fs-meta") > 0.99);
    assert!(shows(&rt, "Beta") && !shows(&rt, "Alpha"));
}

#[test]
fn the_backdrop_moves_from_one_song_to_the_other() {
    let mut app = player();
    app.fullscreen = true;
    let mut rt = runtime(app);
    hold(&mut rt, 0.25);
    assert!((opacity(&rt, "fs-wash-album-a") - 1.0).abs() < 0.01);
    assert!((opacity(&rt, "fs-wash-album-b") - 0.25).abs() < 0.01);
    hold(&mut rt, 0.75);
    assert!((opacity(&rt, "fs-wash-album-b") - 0.75).abs() < 0.01);
    poll(&mut rt.state, status("b", 1, LENGTH, None));
    rt.invalidate();
    rt.frame(0.0);
    // The finished backdrop keeps its place, so nothing dips or flashes back.
    for _ in 0..60 {
        assert!(opacity(&rt, "fs-wash-album-b") > 0.74);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert!(rt.presented("fs-wash-album-a").is_none());
    assert!(opacity(&rt, "fs-wash-album-b") > 0.99);
}

#[test]
fn a_skip_mid_overlap_shows_the_next_song_cleanly() {
    let mut app = player();
    app.fullscreen = true;
    let mut rt = runtime(app);
    poll(&mut rt.state, mixing(0.3));
    rt.invalidate();
    run(&mut rt, 0.3);
    rt.state.next();
    settle(&mut rt);
    assert!(rt.presented("mix-cover").is_none());
    assert!(opacity(&rt, "fs-meta") > 0.99);
    assert!(shows(&rt, "Beta"));
}

#[test]
fn reduced_motion_crossfades_in_place() {
    let mut app = player();
    app.fullscreen = true;
    app.reduce_motion = true;
    let mut rt = runtime(app);
    for progress in [0.2, 0.8] {
        hold(&mut rt, progress);
        assert_eq!(wipe(&rt), 0.0);
        assert!((opacity(&rt, "mix-cover") - progress).abs() < 0.01);
    }
}

#[test]
fn the_bar_says_mixing_and_nothing_moves() {
    for style in [PlaybarStyle::Floating, PlaybarStyle::MacOs] {
        let mut app = player();
        app.set_playbar_style(style);
        let mut rt = runtime(app);
        let layout = |rt: &Runtime<Lyra>| {
            [
                "transport",
                "bar-meta",
                "bar-subtitle",
                "bar-right",
                "volume",
            ]
            .map(|key| rt.presented(key).map(|(rect, _)| rect))
        };
        let before = layout(&rt);
        assert!(!shows(&rt, "Mixing"));
        hold(&mut rt, 0.3);
        assert_eq!(layout(&rt), before, "{style:?}");
        assert!(shows(&rt, "Mixing"));
        assert!(opacity(&rt, "bar-subtitle") < 0.01);
        hold(&mut rt, 0.8);
        let handed = layout(&rt);
        poll(&mut rt.state, status("b", 1, LENGTH, None));
        settle(&mut rt);
        assert_eq!(layout(&rt), handed, "{style:?}");
        assert!(!shows(&rt, "Mixing"));
        assert!(opacity(&rt, "bar-subtitle") > 0.99);
    }
}

#[test]
fn the_miniplayer_mixes_covers_and_says_mixing() {
    for style in [MiniStyle::Square, MiniStyle::Strip] {
        let mut app = player();
        app.mini.active = true;
        app.mini.style = style;
        let mut rt = runtime(app);
        let controls = |rt: &Runtime<Lyra>| rt.presented("mini-transport").map(|(rect, _)| rect);
        let before = controls(&rt);
        assert!(!shows(&rt, "Mixing"));
        hold(&mut rt, 0.3);
        assert!(rt.presented("mix-cover").is_some());
        assert!(shows(&rt, "Mixing"), "{style:?}");
        assert_eq!(controls(&rt), before);
        if style == MiniStyle::Strip {
            let notice = rt.presented("mix-notice").unwrap().0;
            assert!(notice[0] + notice[2] <= before.unwrap()[0], "{notice:?}");
        }
        poll(&mut rt.state, status("b", 1, LENGTH, None));
        settle(&mut rt);
        assert!(rt.presented("mix-cover").is_none());
        assert!(!shows(&rt, "Mixing"), "{style:?}");
    }
}

thread_local! {
    static COMMITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn an_overlap_runs_without_rebuilding_the_view_and_ends_at_rest() {
    let mut app = player();
    // Leaves the backdrop still, so the overlap is all that can move.
    app.reduce_motion = true;
    app.fullscreen = true;
    let view = |s: &Lyra, cx: &mut rune::Cx<Lyra>| {
        COMMITS.set(COMMITS.get() + 1);
        crate::ui::view(s, cx)
    };
    let mut rt = Runtime::new(app, view, (1440.0, 900.0), Env::default());
    settle(&mut rt);

    poll(&mut rt.state, mixing(0.1));
    rt.invalidate();
    rt.frame(0.0);
    let mut rebuilt = Vec::new();
    for frame in 0..108 {
        let commits = COMMITS.get();
        run(&mut rt, 1.0 / 60.0);
        if COMMITS.get() != commits {
            rebuilt.push(frame);
        }
    }
    assert!(rt.animating());
    // The commit that starts the overlap may settle once; after that only the renderer works.
    assert!(rebuilt.iter().all(|&frame| frame < 3), "{rebuilt:?}");
    assert!((opacity(&rt, "mix-cover") - 0.4).abs() < 0.02);

    hold(&mut rt, 0.4);
    assert!(!rt.animating(), "a paused overlap asks for no frames");
    let mut over = status("b", 1, LENGTH, None);
    over.state = PlayerState::Paused;
    poll(&mut rt.state, over);
    settle(&mut rt);
    assert!(!rt.animating());
}

#[test]
fn the_next_songs_lyrics_are_ready_at_the_handover() {
    let mut app = player();
    assert!(!app.lyrics.contains_key("b"));
    poll(&mut app, mixing(0.1));
    assert!(app.lyrics.contains_key("b"));
}

#[test]
fn a_song_is_not_called_lyricless_while_its_lyrics_load() {
    const NONE: &str = "No lyrics available";
    let mut app = player();
    app.fullscreen = true;
    app.fs_panel = Panel::Lyrics;
    app.lyrics.insert("a".into(), Load::Loading);
    let mut rt = runtime(app);
    assert!(!shows(&rt, NONE));
    let failed = Load::Failed("offline".into());
    rt.state.lyrics.insert("a".into(), failed);
    settle(&mut rt);
    assert!(shows(&rt, NONE));
}

#[test]
fn a_crossfade_moves_the_cover_and_the_names_but_does_not_say_mixing() {
    let crossfade = |progress| {
        let mut st = mixing(progress);
        st.state = PlayerState::Paused;
        st.blend.as_mut().unwrap().mode = TransitionMode::crossfade(LENGTH, true);
        st
    };
    let mut app = player();
    app.fullscreen = true;
    let mut rt = runtime(app);
    poll(&mut rt.state, crossfade(0.25));
    settle(&mut rt);
    let quarter = wipe(&rt);
    assert!(shows(&rt, "Alpha") && !shows(&rt, "Mixing"));
    poll(&mut rt.state, crossfade(0.75));
    settle(&mut rt);
    assert!(wipe(&rt) < quarter);
    assert!(shows(&rt, "Beta") && !shows(&rt, "Mixing"));

    // The bar's second line is the artist, which changes with the title.
    let mut rt = runtime(player());
    poll(&mut rt.state, crossfade(0.25));
    settle(&mut rt);
    assert!(shows(&rt, "Alpha Artist — Alpha Album") || shows(&rt, "Alpha Artist"));
    assert!(!shows(&rt, "Mixing"));
    poll(&mut rt.state, crossfade(0.75));
    settle(&mut rt);
    assert!(!shows(&rt, "Alpha Artist") && !shows(&rt, "Mixing"));
}

#[test]
fn full_screen_says_mixing_where_the_audio_quality_was() {
    let mut app = player();
    app.fullscreen = true;
    app.quality = Some(lyra_core::StreamQuality {
        codec: "alac".into(),
        bit_depth: Some(24),
        sample_rate: Some(96_000),
        bitrate_kbps: None,
        channels: Some(2),
        spatial: false,
    });
    let mut rt = runtime(app);
    let middle = |rt: &Runtime<Lyra>, key: &str| {
        let [x, y, w, h] = rt.presented(key).unwrap().0;
        (x + w / 2.0, y + h / 2.0)
    };
    let badge = middle(&rt, "fs-quality");
    assert!(!shows(&rt, "Mixing"));
    hold(&mut rt, 0.3);
    assert!(shows(&rt, "Mixing"));
    assert!(opacity(&rt, "fs-quality") < 0.01);
    let notice = middle(&rt, "mix-notice");
    assert!((badge.0 - notice.0).abs() < 1.0 && (badge.1 - notice.1).abs() < 1.0);
    poll(&mut rt.state, status("b", 1, LENGTH, None));
    settle(&mut rt);
    assert!(!shows(&rt, "Mixing"));
    assert!(opacity(&rt, "fs-quality") > 0.99);
}
