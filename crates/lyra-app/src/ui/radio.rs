//! The Radio page: Apple Music live stations, the personal station, recently played
//! stations, and station-genre groupings.

use lyra_core::{RadioHome, Station};
use rune::{El, col, el, row, text};

use crate::app::{Load, Lyra};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, artwork, section_title};

pub fn page(s: &Lyra, w: f32, t: Theme) -> El {
    match &s.radio {
        Load::Ready(home) => body(s, home, w, t),
        Load::Failed(msg) => kit::failed_state(
            "radio-failed",
            &icons::RADIO,
            "Couldn't load Radio",
            msg,
            true,
            t,
        ),
        _ => kit::loading_cards("radio-loading", t),
    }
}

fn body(s: &Lyra, home: &RadioHome, w: f32, t: Theme) -> El {
    let mut column = col()
        .key("radio")
        .w_full()
        .gap(28.0)
        .child(kit::page_header("Radio", None, t))
        .child_opt(s.station_notice.as_ref().map(|notice| {
            text(notice.as_str())
                .key("radio-notice")
                .font(theme::BODY)
                .color(t.text2)
                .w_full()
        }));
    if home.live.is_empty()
        && home.personal.is_none()
        && home.recent.is_empty()
        && home.genres.is_empty()
    {
        return column.child(kit::empty_state(
            "radio-empty",
            &icons::RADIO,
            "No stations",
            "Radio stations will show up here.",
            t,
        ));
    }
    let mut i = 0;
    let mut push = |key: &str, title: &str, stations: &[Station]| {
        if !stations.is_empty() {
            column = std::mem::replace(&mut column, el())
                .child(section(s, key, title, stations, w, i, t));
            i += 1;
        }
    };
    push("live", "Apple Music Live", &home.live);
    if let Some(personal) = &home.personal {
        push("personal", "Your Station", std::slice::from_ref(personal));
    }
    push("recent", "Recently Played", &home.recent);
    for genre in &home.genres {
        if !genre.stations.is_empty() {
            push(&format!("genre-{}", genre.id), &genre.name, &genre.stations);
        }
    }
    column
}

fn section(
    s: &Lyra,
    key: &str,
    title: &str,
    stations: &[Station],
    w: f32,
    i: usize,
    t: Theme,
) -> El {
    let (_, card, gap) = kit::grid_metrics(w, 16.0, 200.0);
    let mut grid = row()
        .key(format!("{key}-grid"))
        .w_full()
        .flex_wrap()
        .gaps(22.0, gap);
    for station in stations {
        grid = grid.child(station_card(s, station, card, t));
    }
    kit::rise(
        col()
            .key(key)
            .w_full()
            .gap(12.0)
            .child(section_title(title, t))
            .child(grid),
        i,
    )
}

fn station_card(s: &Lyra, station: &Station, w: f32, t: Theme) -> El {
    let id = station.id.clone();
    let playing = s
        .queue
        .station()
        .is_some_and(|session| session.station.id == station.id);
    let subtitle = if s.station_loading(&station.id) {
        "Loading…"
    } else if station.is_stream() {
        "Live"
    } else if playing {
        "Playing"
    } else {
        station.tagline.as_deref().unwrap_or("Station")
    };
    let art = el()
        .key("art-box")
        .size(w, w)
        .radius(8.0)
        .continuous_corners()
        .hover_scale(1.02)
        .motion(theme::SNAP)
        .shadow(3.0, 12.0, t.shadow_soft)
        .child(artwork(s, station.artwork.as_ref(), w, w, 8.0, t).key("art"))
        .child(kit::card_hover_play(false));
    col()
        .key(format!("station-{id}"))
        .w(w)
        .gap(7.0)
        .hover_group()
        .role("button")
        .label(station.name.as_str())
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.play_station(&id))
        .child(art)
        .child(kit::card_meta(
            &station.name,
            subtitle,
            w,
            if station.is_stream() {
                t.accent_text
            } else {
                t.text2
            },
            t,
        ))
}
