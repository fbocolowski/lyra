//! The Radio page: Apple Music live stations, the personal station, recently played
//! stations, and station-genre groupings.

use lyra_core::{RadioHome, Station};
use rune::{Color, El, col, el, row, text};

use crate::app::{Load, Lyra};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, artwork, ic, section_title};

pub fn page(s: &Lyra, w: f32, t: Theme) -> El {
    match &s.radio {
        Load::Ready(home) => body(s, home, w, t),
        Load::Failed(msg) => kit::empty_state(
            "radio-failed",
            &icons::RADIO,
            "Couldn't load Radio",
            &format!("{msg}. Check your connection and try again."),
            t,
        )
        .child(
            kit::secondary_btn("radio-failed-retry", None, "Try Again", t)
                .on_press(|s: &mut Lyra| s.retry_load()),
        ),
        _ => col()
            .key("radio-loading")
            .w_full()
            .gap(18.0)
            .pt(8.0)
            .child(kit::skeleton("radio-sk-title", 160.0, 28.0, 6.0, t))
            .child(
                row()
                    .w_full()
                    .flex_wrap()
                    .gaps(16.0, 16.0)
                    .child(kit::skeleton("radio-sk-1", 150.0, 150.0, 8.0, t))
                    .child(kit::skeleton("radio-sk-2", 150.0, 150.0, 8.0, t))
                    .child(kit::skeleton("radio-sk-3", 150.0, 150.0, 8.0, t)),
            ),
    }
}

fn body(s: &Lyra, home: &RadioHome, w: f32, t: Theme) -> El {
    let mut column = col()
        .key("radio")
        .w_full()
        .gap(28.0)
        .child(text("Radio").font(theme::PAGE_TITLE).color(t.text));
    if let Some(notice) = &s.station_notice {
        column = column.child(
            text(notice.clone())
                .key("radio-notice")
                .font(theme::BODY)
                .color(t.text2)
                .w_full(),
        );
    }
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
    if !home.live.is_empty() {
        column = column.child(section(s, "live", "Apple Music Live", &home.live, w, i, t));
        i += 1;
    }
    if let Some(personal) = &home.personal {
        column = column.child(section(
            s,
            "personal",
            "Your Station",
            std::slice::from_ref(personal),
            w,
            i,
            t,
        ));
        i += 1;
    }
    if !home.recent.is_empty() {
        column = column.child(section(
            s,
            "recent",
            "Recently Played",
            &home.recent,
            w,
            i,
            t,
        ));
        i += 1;
    }
    for genre in &home.genres {
        if genre.stations.is_empty() {
            continue;
        }
        column = column.child(section(
            s,
            &format!("genre-{}", genre.id),
            &genre.name,
            &genre.stations,
            w,
            i,
            t,
        ));
        i += 1;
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
    let (card, gap) = card_size(w);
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

fn card_size(w: f32) -> (f32, f32) {
    let gap = if w < 440.0 { 12.0 } else { 16.0 };
    let target = if w < 520.0 { 148.0 } else { 168.0 };
    let cols = ((w + gap) / (target + gap)).floor().max(2.0);
    let card = ((w - gap * (cols - 1.0)) / cols)
        .floor()
        .clamp(112.0, 200.0);
    (card, gap)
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
    let play = el()
        .key("play")
        .pin(None, None, Some(8.0), Some(8.0))
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(Color::BLACK.alpha(0.62))
        .group_opacity(0.0, 1.0)
        .child(ic(&icons::PLAY, 13.0, Color::WHITE).offset(1.0, 0.0));
    let art = el()
        .key("art-box")
        .size(w, w)
        .radius(8.0)
        .continuous_corners()
        .hover_scale(1.02)
        .motion(theme::SNAP)
        .shadow(3.0, 12.0, t.shadow_soft)
        .child(artwork(s, station.artwork.as_ref(), w, w, 8.0, t).key("art"))
        .child(play);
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
        .child(
            text(station.name.as_str())
                .font(theme::CARD_TITLE)
                .color(t.text)
                .w(w)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(theme::CARD_SUB)
                .color(if station.is_stream() {
                    t.accent_text
                } else {
                    t.text2
                })
                .w(w)
                .truncate(),
        )
}
