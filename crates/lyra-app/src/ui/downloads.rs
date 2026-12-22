use std::rc::Rc;

use lyra_core::{
    PlayerState, Track,
    downloads::{Collection, Kind},
};
use rune::{Color, El, col, el, row, text};

use super::{
    kit::{self, ChildOpt, ic, secondary_btn},
    pages,
};
use crate::{
    app::{
        Load, Lyra,
        downloads::{CollectionOfflineStatus, TrackOfflineStatus},
    },
    icons,
    queue::Start,
    theme::{self, Theme, fmt_time},
};

pub fn page(s: &Lyra, _width: f32, t: Theme) -> El {
    let mut body = col()
        .key("downloaded-page")
        .w_full()
        .gap(16.0)
        .child(pages::page_header("Downloaded", None, t))
        .child(offline_mode_bar(s, t))
        .child_opt(s.downloads.active.as_ref().map(|job| {
            let p = job.progress;
            let fraction = if p.total == 0 {
                0.0
            } else {
                (p.bytes as f32 / p.total as f32).clamp(0.0, 1.0)
            };
            let overall = ((p.done as f32 + fraction) / p.songs.max(1) as f32).clamp(0.0, 1.0);
            let songs_word = if p.songs == 1 { "song" } else { "songs" };
            kit::surface_card("download-job", t)
                .child(kit::label_wrap(
                    format!("Downloading {}", job.title),
                    theme::BODY_STRONG,
                    t.text,
                ))
                .child(kit::label(
                    format!(
                        "{} of {} {songs_word} · {}%",
                        p.done,
                        p.songs,
                        (overall * 100.0).floor() as u32
                    ),
                    theme::SMALL,
                    t.text2,
                ))
                .child(
                    el().key("download-job-bar")
                        .w_full()
                        .h(4.0)
                        .radius(2.0)
                        .fill(t.surface_alt)
                        .child(
                            el().key("download-job-fill")
                                .w_frac(overall)
                                .h(4.0)
                                .radius(2.0)
                                .fill(t.accent),
                        ),
                )
        }))
        .child_opt(s.downloads.problem.as_ref().map(|message| {
            kit::label_wrap(message.as_str(), theme::SMALL, t.red)
                .key("download-problem")
                .role("alert")
        }));

    let items = match &s.downloads.collections {
        Load::Ready(items) => items.as_slice(),
        Load::Failed(message) => return body.child(pages::failed("downloads-failed", message, t)),
        Load::Idle if s.be.mock => &[],
        _ => return body.child(pages::loading("downloads-loading", t)),
    };
    if items.is_empty() && s.downloads.active.is_none() {
        return body.child(kit::empty_state(
            "downloads-empty",
            &icons::DOWNLOAD,
            "No downloads",
            "Choose Download from a song, album, or playlist menu.",
            t,
        ));
    }
    for (i, collection) in items.iter().enumerate() {
        body = body.child(collection_row(s, collection, i, t));
        if s.downloads.selected.as_ref() == Some(&collection.pin) {
            let pin = Rc::new(collection.pin.clone());
            let mut songs = col().key("downloaded-songs").w_full().gap(0.0);
            for (track_idx, track) in collection.tracks.iter().enumerate() {
                let pin = Rc::clone(&pin);
                songs = songs.child(downloaded_track_row(s, track, track_idx, t, move |s| {
                    s.play_download(&pin, Start::Track(track_idx))
                }));
            }
            body = body.child(songs);
        }
    }
    body
}

fn offline_mode_bar(s: &Lyra, t: Theme) -> El {
    let on = s.offline_mode;
    let subtitle = if on {
        "Offline Mode is on. Uploaded library tracks play indefinitely offline; Apple Music catalog downloads require periodic online FairPlay key refresh (every ~4 hours)."
    } else {
        "Turn on Offline Mode to play from downloads without network requests. Uploaded library tracks play indefinitely offline; Apple Music catalog downloads require periodic online FairPlay key refresh (every ~4 hours)."
    };
    let toggle_label = if on { "On" } else { "Off" };
    let toggle = row()
        .key("offline-mode-toggle")
        .h(30.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .radius(15.0)
        .fill(if on { t.accent } else { t.control })
        .border(t.hair, if on { t.accent } else { t.sep })
        .role("switch")
        .label("Offline Mode")
        .checked(on)
        .focusable(true)
        .hover(if on {
            Color::WHITE.alpha(0.10)
        } else {
            t.hover
        })
        .press(if on {
            Color::BLACK.alpha(0.12)
        } else {
            t.press
        })
        .press_scale(0.97)
        .motion(theme::SNAP)
        .on_press(|s: &mut Lyra| s.toggle_offline_mode())
        .child_opt(on.then(|| ic(&icons::CHECK, 12.0, Color::WHITE)))
        .child(kit::label(
            toggle_label,
            theme::SMALL_STRONG,
            if on { Color::WHITE } else { t.text },
        ));
    kit::surface_card("offline-mode-bar", t).child(
        row()
            .w_full()
            .center_y()
            .gap(14.0)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .flex_wrap()
                            .child(kit::label("Offline Mode", theme::BODY_STRONG, t.text))
                            .child(kit::beta_badge("offline-beta", t)),
                    )
                    .child(kit::label_wrap(subtitle, theme::SMALL, t.text2)),
            )
            .child(toggle),
    )
}

fn readiness_badge(key: &str, label: &str, ready: bool, t: Theme) -> El {
    let fill = if ready {
        t.accent.alpha(0.14)
    } else {
        t.surface_alt
    };
    let border = if ready {
        t.accent.alpha(0.32)
    } else {
        t.badge_border
    };
    let ink = if ready { t.accent_text } else { t.text2 };
    row()
        .key(key)
        .h(20.0)
        .px(7.0)
        .gap(4.0)
        .center_y()
        .radius(10.0)
        .fill(fill)
        .border(t.hair, border)
        .role("status")
        .label(label)
        .child_opt(ready.then(|| ic(&icons::CHECK, 10.0, ink)))
        .child(text(label).font(theme::TINY).color(ink))
}

fn collection_row(s: &Lyra, collection: &Collection, index: usize, t: Theme) -> El {
    let pin = Rc::new(collection.pin.clone());
    let play = Rc::clone(&pin);
    let remove = Rc::clone(&pin);
    let selected = s.downloads.selected.as_ref() == Some(&collection.pin);
    let detail = if collection.complete() {
        let count = collection.tracks.len();
        let songs_word = if count == 1 { "song" } else { "songs" };
        match collection.pin.kind {
            Kind::Song => collection
                .tracks
                .first()
                .map(|track| track.artist.clone())
                .unwrap_or_default(),
            Kind::Album => format!("Album · {count} {songs_word}"),
            Kind::Playlist => format!("Playlist · {count} {songs_word}"),
        }
    } else {
        let songs_word = if collection.expected == 1 {
            "song"
        } else {
            "songs"
        };
        format!(
            "{} of {} {songs_word} downloaded",
            collection.tracks.len(),
            collection.expected
        )
    };
    let offline_status = s.collection_offline_status(collection);
    let badge_text = offline_status.badge_label();
    let badge_ready = matches!(
        offline_status,
        CollectionOfflineStatus::AllReady | CollectionOfflineStatus::Partial { .. }
    );
    let actions = row()
        .center_y()
        .gap(8.0)
        .child(
            secondary_btn(&format!("download-play-{index}"), None, "Play", t)
                .on_press(move |s: &mut Lyra| s.play_download(&play, Start::Play)),
        )
        .child_opt((!s.downloads.busy()).then(|| {
            secondary_btn(
                &format!("download-remove-{index}"),
                None,
                "Remove download",
                t,
            )
            .on_press(move |s: &mut Lyra| s.remove_download((*remove).clone()))
        }));
    row()
        .key(format!("download-group-{index}"))
        .w_full()
        .center_y()
        .gap(12.0)
        .child(kit::artwork(
            s,
            collection.artwork.as_ref(),
            44.0,
            44.0,
            6.0,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .focusable(true)
                .role("button")
                .label(format!("Show songs from {}", collection.title))
                .checked(selected)
                .on_press(move |s: &mut Lyra| s.select_download_collection((*pin).clone()))
                .child(
                    text(collection.title.as_str())
                        .font(theme::BODY_STRONG)
                        .color(t.text)
                        .truncate(),
                )
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .center_y()
                        .gap(8.0)
                        .child(text(detail).font(theme::SMALL).color(t.text2).truncate())
                        .child(readiness_badge(
                            &format!("download-collection-status-{index}"),
                            &badge_text,
                            badge_ready,
                            t,
                        )),
                ),
        )
        .child(actions)
}

fn downloaded_track_row(
    s: &Lyra,
    tr: &Track,
    i: usize,
    t: Theme,
    on_play: impl Fn(&mut Lyra) + 'static,
) -> El {
    let current = s.now.as_ref().is_some_and(|n| n.id == tr.id);
    let playing = current && s.status.state == PlayerState::Playing;
    let status = s.track_offline_status(tr);
    let badge_text = match status {
        TrackOfflineStatus::Ready => status.badge_label().to_owned(),
        TrackOfflineStatus::LeaseCached { .. } => status.detail_label(),
        TrackOfflineStatus::NeedsOnlineKey => status.badge_label().to_owned(),
    };
    let mut thumb = el()
        .size(34.0, 34.0)
        .radius(4.0)
        .clip_rounded(4.0)
        .child(kit::thumb(s, tr, 34.0, t));
    thumb = thumb.child(
        kit::pin_fill(el())
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .group_opacity(if current { 1.0 } else { 0.0 }, 1.0)
            .child(if current {
                kit::equalizer("eq", playing, Color::WHITE)
            } else {
                ic(&icons::PLAY, 12.0, Color::WHITE)
            }),
    );

    let title_row = kit::title_with_explicit(
        &tr.title,
        theme::BODY,
        if current { t.accent_text } else { t.text },
        5.0,
        tr.explicit,
        false,
        t,
    );
    let mut r = row()
        .key(format!("download-track-{}-{i}", tr.id))
        .w_full()
        .h(48.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .radius(6.0)
        .hover_group()
        .hover(t.hover)
        .press(t.press)
        .role("button")
        .label(format!("{}, {}", tr.title, status.badge_label()))
        .focusable(true)
        .on_press(on_play);
    if current {
        r = r.fill(t.accent.alpha(0.10));
    } else if !i.is_multiple_of(2) {
        r = r.fill(t.row_alt);
    }
    r.child(thumb)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(title_row)
                .child(
                    text(tr.artist.as_str())
                        .font(theme::SMALL)
                        .color(t.text2)
                        .w_full()
                        .truncate(),
                ),
        )
        .child(readiness_badge(
            &format!("download-track-status-{i}"),
            &badge_text,
            status.available_offline(),
            t,
        ))
        .child(
            row().w(44.0).justify_end().child(
                text(fmt_time(tr.duration_ms))
                    .font(theme::NUM)
                    .color(t.text3),
            ),
        )
}

pub fn cache_settings(s: &Lyra, t: Theme) -> El {
    let usage = match &s.downloads.cache_size {
        Load::Ready(n) if *n >= 1 << 30 => {
            format!("{:.2} GiB used", *n as f64 / (1u64 << 30) as f64)
        }
        Load::Ready(n) if *n > 0 => format!("{:.1} MiB used", *n as f64 / (1u64 << 20) as f64),
        Load::Ready(_) => "0 MiB used".into(),
        Load::Failed(message) => message.clone(),
        _ => "Calculating cache size…".into(),
    };
    let mut options = row()
        .w_full()
        .gap(6.0)
        .role("radiogroup")
        .label("Media cache size limit");
    for (cap, label) in [
        (0, "Off"),
        (1, "1 GiB"),
        (2, "2 GiB"),
        (5, "5 GiB"),
        (10, "10 GiB"),
    ] {
        let selected = s.media_cache_gib == cap;
        options = options.child(
            secondary_btn(&format!("cache-limit-{cap}"), None, label, t)
                .role("radio")
                .checked(selected)
                .fill(if selected {
                    t.accent.alpha(0.14)
                } else {
                    t.surface_alt
                })
                .on_press(move |s: &mut Lyra| s.set_media_cache_limit(cap)),
        );
    }
    col()
        .key("playback-media-cache")
        .w_full()
        .gap(8.0)
        .child(text("Media cache").font(theme::BODY).color(t.text))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(usage)
                        .font(theme::SMALL)
                        .color(t.text2)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    secondary_btn("clear-media-cache", None, "Clear cache", t)
                        .on_press(|s: &mut Lyra| s.clear_media_cache()),
                ),
        )
        .child(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{LibTab, Page};
    use lyra_core::downloads::Pin;
    use rune::{Env, Runtime};

    #[test]
    fn downloaded_page_renders_offline_toggle_and_per_track_readiness_badges() {
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.page = Page::Library(LibTab::Downloaded);

        let upload = Track {
            id: "i.LocalDemo1".into(),
            title: "Garage Demo".into(),
            artist: "Home Studio".into(),
            duration_ms: 145_000,
            ..Default::default()
        };
        let cached_drm = Track {
            id: "1001".into(),
            title: "Warmed Catalog".into(),
            artist: "Neon Tides".into(),
            duration_ms: 210_000,
            ..Default::default()
        };
        let expired_drm = Track {
            id: "1002".into(),
            title: "Expired Catalog".into(),
            artist: "Neon Tides".into(),
            duration_ms: 198_000,
            ..Default::default()
        };

        let pin = Pin {
            kind: Kind::Playlist,
            id: "p.offline-mix".into(),
        };
        app.downloads.collections = Load::Ready(vec![Collection {
            pin: pin.clone(),
            title: "Flight Mix".into(),
            artwork: None,
            tracks: vec![upload, cached_drm, expired_drm],
            expected: 3,
        }]);
        app.downloads.selected = Some(pin);
        app.downloads
            .statuses
            .insert("i.LocalDemo1".into(), TrackOfflineStatus::Ready);
        app.downloads.statuses.insert(
            "1001".into(),
            TrackOfflineStatus::LeaseCached {
                expires_in_secs: 3 * 3600,
            },
        );
        app.downloads
            .statuses
            .insert("1002".into(), TrackOfflineStatus::NeedsOnlineKey);

        let mut rt = Runtime::new(app, crate::ui::view, (1200.0, 820.0), Env::default());
        rt.frame(0.0);

        let elements = rt.elements();
        let by_key = |k: &str| elements.iter().find(|e| e.key.as_deref() == Some(k));

        // Offline Mode toggle starts off and exposes switch semantics.
        let toggle = by_key("offline-mode-toggle").expect("offline mode toggle rendered");
        assert_eq!(toggle.role, "switch");
        assert_eq!(toggle.label.as_deref(), Some("Offline Mode"));
        assert!(toggle.focusable);
        assert!(elements.iter().any(|e| e.text.as_deref() == Some("Off")));

        // Collection readiness badge accurately reflects 2 of 3 tracks ready offline.
        let col_badge = by_key("download-collection-status-0").expect("collection badge rendered");
        assert_eq!(col_badge.label.as_deref(), Some("2/3 available offline"));

        // Per-track badges distinguish Ready, LeaseCached, and NeedsOnlineKey.
        assert_eq!(
            by_key("download-track-status-0").and_then(|e| e.label.as_deref()),
            Some("Available offline")
        );
        assert_eq!(
            by_key("download-track-status-1").and_then(|e| e.label.as_deref()),
            Some("Available offline · Key ~3h")
        );
        assert_eq!(
            by_key("download-track-status-2").and_then(|e| e.label.as_deref()),
            Some("Needs network to refresh key")
        );

        // Clicking Offline Mode toggle turns Offline Mode on and updates switch label/copy.
        rt.click("offline-mode-toggle");
        rt.frame(0.1);
        assert!(rt.state.offline_mode);
        let elements = rt.elements();
        assert!(elements.iter().any(|e| e.text.as_deref() == Some("On")));
        assert!(elements.iter().any(|e| {
            e.text
                .as_deref()
                .is_some_and(|t| t.contains("Offline Mode is on."))
        }));

        // Playing a downloaded track works directly from Downloaded while in Offline Mode
        // and signed out of catalog web API.
        assert!(!rt.state.settings.creds.signed_in());
        rt.click("download-track-i.LocalDemo1-0");
        rt.frame(0.2);
        assert_eq!(
            rt.state.now.as_ref().map(|t| t.id.as_str()),
            Some("i.LocalDemo1")
        );
        assert!(rt.find("offline-beta").is_some());
    }

    #[test]
    fn download_progress_bar_fills_full_width_at_100_percent() {
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.page = Page::Library(LibTab::Downloaded);
        app.downloads.active = Some(crate::app::downloads::Job::for_test(
            Pin {
                kind: Kind::Album,
                id: "alb-1".into(),
            },
            "Midnight Arcade",
            lyra_core::downloads::Progress {
                done: 1,
                songs: 1,
                bytes: 100,
                total: 100,
            },
        ));
        let mut rt = Runtime::new(app, crate::ui::view, (1200.0, 820.0), Env::default());
        rt.frame(0.0);
        let track = rt.presented("download-job-bar").expect("bar").0;
        let fill = rt.presented("download-job-fill").expect("fill").0;
        assert!(
            track[2] > 600.0,
            "wide page progress track should exceed old 400px cap: {track:?}"
        );
        assert!(
            (fill[2] - track[2]).abs() < 1.0,
            "100% fill ({:.1}) must fill entire track ({:.1})",
            fill[2],
            track[2]
        );
    }
}
