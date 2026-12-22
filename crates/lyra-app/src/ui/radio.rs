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
    let is_live = station.is_stream();
    let playing = s
        .queue
        .station()
        .is_some_and(|session| session.station.id == station.id);
    let subtitle = if s.station_loading(&station.id) {
        "Loading…"
    } else if is_live {
        "Live radio · Not yet supported"
    } else if playing {
        "Playing"
    } else {
        station.tagline.as_deref().unwrap_or("Station")
    };
    let mut art = el()
        .key("art-box")
        .size(w, w)
        .radius(8.0)
        .continuous_corners()
        .shadow(3.0, 12.0, t.shadow_soft)
        .child(artwork(s, station.artwork.as_ref(), w, w, 8.0, t).key("art"));
    if is_live {
        art = art.opacity(0.66);
    } else {
        art = art
            .hover_scale(1.02)
            .motion(theme::SNAP)
            .child(kit::card_hover_play(false));
    }
    let card_label = if is_live {
        format!("{}, Live radio · Not yet supported", station.name)
    } else {
        station.name.clone()
    };
    let mut card = col()
        .key(format!("station-{id}"))
        .w(w)
        .gap(7.0)
        .hover_group()
        .role("button")
        .label(card_label)
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.play_station(&id))
        .child(art)
        .child(kit::card_meta(
            &station.name,
            subtitle,
            w,
            if is_live { t.text3 } else { t.text2 },
            t,
        ));
    if is_live {
        card = card.opacity(0.82);
    }
    card
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use crate::app::{Lyra, Page, Saved};
    use crate::backend::Backend;
    use crate::queue::Start;

    #[test]
    fn live_radio_card_omits_play_overlay_and_preserves_playback() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.play_album("album-0", Start::Play);
        let playing_id = app.now.as_ref().unwrap().id.clone();
        app.go(Page::Radio);

        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        let elems = rt.elements();
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("Live radio · Not yet supported")),
            "live station card should show honest unsupported subtitle"
        );
        // Live card `station-ra.am1` must NOT contain a hover `play` overlay; track station `station-ra.pop` should.
        assert!(
            !elems
                .iter()
                .any(|e| e.path.contains("/station-ra.am1/") && e.key.as_deref() == Some("play")),
            "live radio card must not render misleading hover play overlay"
        );
        assert!(
            elems
                .iter()
                .any(|e| e.path.contains("/station-ra.pop/") && e.key.as_deref() == Some("play")),
            "track station card should keep hover play overlay"
        );

        rt.click("station-ra.am1");
        rt.frame(0.1);
        assert_eq!(
            rt.state.now.as_ref().map(|t| t.id.as_str()),
            Some(playing_id.as_str())
        );
    }
}
