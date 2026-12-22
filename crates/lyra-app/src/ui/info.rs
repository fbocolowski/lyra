//! Song "Get Info" sheet: clean macOS 26 Tahoe inspector showing track metadata and live
//! stream quality (codec, bit depth, sample rate).

use std::borrow::Cow;

use lyra_core::{StreamQuality, Track, format_release_date};
use rune::{Cursor, El, ScrollSpec, col, el, row, text};

use crate::app::{Lyra, TrackInfoSheet};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, accent_btn, artwork, icon_btn};

/// Modal Liquid Glass sheet presenting track details and active stream quality.
pub fn info_sheet(s: &Lyra, sheet: &TrackInfoSheet, win_w: f32, win_h: f32, t: Theme) -> El {
    let sheet_w = (win_w - 48.0).clamp(320.0, 520.0);
    let tr = &sheet.track;

    let artist_el = {
        let mut a = text(tr.artist.as_str())
            .font(theme::BODY_STRONG)
            .color(t.accent_text)
            .shrink()
            .min_w(0.0)
            .truncate();
        if !tr.artist.is_empty() && s.can_open_track_artist(tr) {
            let track = tr.clone();
            a = a
                .key("info-artist-link")
                .role("link")
                .label(tr.artist.as_str())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover_brightness(1.15)
                .on_press(move |s: &mut Lyra| {
                    s.close_track_info();
                    s.open_track_artist(&track);
                });
        }
        row().w_full().min_w(0.0).child(a)
    };
    let album_el = (!tr.album.is_empty()).then(|| {
        if s.can_open_track_album(tr) {
            let track = tr.clone();
            row().w_full().min_w(0.0).child(
                row()
                    .key("info-album-link")
                    .shrink()
                    .min_w(0.0)
                    .role("link")
                    .label(tr.album.as_str())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_group()
                    .on_press(move |s: &mut Lyra| {
                        s.close_track_info();
                        s.open_track_album(&track);
                    })
                    .child(
                        text(tr.album.as_str())
                            .font(theme::SMALL)
                            .color(t.text2)
                            .group_color(t.text)
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    ),
            )
        } else {
            kit::label_trunc(tr.album.as_str(), theme::SMALL, t.text2)
        }
    });
    let head_meta = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(kit::title_with_explicit(
            &tr.title,
            theme::H3,
            t.text,
            6.0,
            tr.explicit,
            false,
            t,
        ))
        .child(artist_el)
        .child_opt(album_el)
        .child_opt(
            (tr.traits.lossless || tr.traits.hi_res_lossless || tr.traits.atmos).then(|| {
                el().pt(3.0)
                    .child(kit::trait_badges("info-traits", tr.traits, t))
            }),
        );

    let header = row()
        .key("info-header")
        .w_full()
        .gap(14.0)
        .items_start()
        .child(artwork(s, tr.artwork.as_ref(), 76.0, 76.0, 10.0, t))
        .child(head_meta)
        .child(
            icon_btn("info-close", &icons::CLOSE, 13.5, t.text2, "Close", t)
                .on_press(|s: &mut Lyra| s.close_track_info()),
        );

    let mut rows: Vec<(&'static str, Cow<'_, str>, bool)> = Vec::with_capacity(9);
    rows.push(("Title", Cow::Borrowed(&tr.title), false));
    if !tr.artist.is_empty() {
        rows.push(("Artist", Cow::Borrowed(&tr.artist), false));
    }
    if !tr.album.is_empty() {
        rows.push(("Album", Cow::Borrowed(&tr.album), false));
    }
    if let Some(composer) = tr.composer.as_deref() {
        rows.push(("Composer", Cow::Borrowed(composer), false));
    } else if sheet.loading {
        rows.push(("Composer", Cow::Borrowed("Loading…"), false));
    }
    if let Some(genre) = tr.genre.as_deref() {
        rows.push(("Genre", Cow::Borrowed(genre), false));
    }
    if let Some(raw) = tr.release_date.as_deref() {
        let formatted = format_release_date(raw).map_or(Cow::Borrowed(raw), Cow::Owned);
        rows.push(("Released", formatted, false));
    }
    if tr.duration_ms > 0 {
        rows.push((
            "Duration",
            Cow::Owned(theme::fmt_time(tr.duration_ms)),
            true,
        ));
    }
    if let Some(track_disc) = format_track_disc(tr, sheet.album_tracks) {
        rows.push(("Track", Cow::Owned(track_disc), true));
    }
    if let Some(isrc) = tr.isrc.as_deref() {
        rows.push(("ISRC", Cow::Borrowed(isrc), true));
    }

    let mut details = col()
        .key("info-details")
        .w_full()
        .px(14.0)
        .py(8.0)
        .radius(10.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep_subtle);
    for (idx, (label, value, numeric)) in rows.iter().enumerate() {
        if idx > 0 {
            details = details.child(kit::divider_subtle(t));
        }
        details = details.child(
            row()
                .w_full()
                .py(6.0)
                .gap(14.0)
                .items_start()
                .child(
                    text(*label)
                        .font(theme::SMALL_STRONG)
                        .color(t.text3)
                        .w(88.0),
                )
                .child(
                    text(value.as_ref())
                        .font(if *numeric { theme::NUM } else { theme::SMALL })
                        .color(t.text)
                        .grow(1.0)
                        .shrink()
                        .wrap(),
                ),
        );
    }

    let active_stream = s
        .now
        .as_ref()
        .filter(|n| n.id == tr.id)
        .and(s.quality.as_ref());
    let body_max_h = (win_h - 48.0 - 180.0).clamp(140.0, 520.0);
    let body_scroll = col()
        .key("info-body-scroll")
        .w_full()
        .max_h(body_max_h)
        .gap(14.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(12.0)
        .child(details)
        .child(stream_section(tr, active_stream, t))
        .child_opt(
            sheet
                .album_copyright
                .as_deref()
                .map(|copy| kit::label_wrap(copy, theme::TINY, t.text3)),
        );

    let inner = col()
        .key("info-sheet-inner")
        .w(sheet_w)
        .padding(20.0)
        .gap(14.0)
        .child(header)
        .child(body_scroll)
        .child(
            row().w_full().justify_end().child(
                accent_btn("info-done", None, "Done", t)
                    .h(30.0)
                    .px(18.0)
                    .on_press(|s: &mut Lyra| s.close_track_info()),
            ),
        );

    kit::modal_sheet(
        inner,
        "info-overlay",
        "info-scrim",
        "info-sheet",
        "Get Info",
        win_h,
        t,
        Lyra::close_track_info,
    )
}

fn stream_section(tr: &Track, active: Option<&StreamQuality>, t: Theme) -> El {
    let box_ = col()
        .key("info-stream-card")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(6.0)
        .radius(10.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep_subtle);

    if let Some(q) = active {
        let cell = |title: &str, value: String| {
            col()
                .gap(2.0)
                .child(kit::label(title, theme::TINY, t.text3))
                .child(kit::label(value, theme::NUM, t.text))
        };
        let codec = if q.is_atmos() {
            "Dolby Atmos (E-AC-3)".into()
        } else {
            q.codec.to_uppercase()
        };
        let grid = row()
            .w_full()
            .gap(16.0)
            .flex_wrap()
            .child(cell("Codec", codec))
            .child_opt(
                q.channels_label()
                    .map(|ch| cell("Channels", ch.to_string())),
            )
            .child_opt(q.bit_depth.map(|b| cell("Bit Depth", format!("{b}-bit"))))
            .child_opt(
                q.sample_rate
                    .map(|r| cell("Sample Rate", kit::format_khz(r))),
            )
            .child_opt(q.bitrate_kbps.map(|k| cell("Bitrate", format!("{k} kbps"))));
        return box_
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(kit::label("Current Stream", theme::SMALL_STRONG, t.text2).grow(1.0))
                    .child(kit::stream_readout("info-stream-badge", q, t.text)),
            )
            .child(kit::divider_subtle(t))
            .child(grid);
    }

    box_.child(
        row()
            .w_full()
            .center_y()
            .child(
                text("Audio Quality")
                    .font(theme::SMALL_STRONG)
                    .color(t.text2)
                    .grow(1.0),
            )
            .child(
                text("Not currently playing")
                    .font(theme::TINY)
                    .color(t.text3),
            ),
    )
    .child(
        text(available_formats_label(tr))
            .font(theme::SMALL)
            .color(t.text),
    )
}

fn format_track_disc(tr: &Track, album_tracks: Option<usize>) -> Option<String> {
    match (tr.track_number, album_tracks, tr.disc_number) {
        (Some(n), Some(total), Some(d)) => Some(format!("{n} of {total}  ·  Disc {d}")),
        (Some(n), None, Some(d)) => Some(format!("{n}  ·  Disc {d}")),
        (Some(n), Some(total), None) => Some(format!("{n} of {total}")),
        (Some(n), None, None) => Some(format!("{n}")),
        (None, _, Some(d)) => Some(format!("Disc {d}")),
        (None, _, None) => None,
    }
}

fn available_formats_label(tr: &Track) -> String {
    let mut parts = Vec::with_capacity(3);
    if tr.traits.hi_res_lossless {
        parts.push("Hi-Res Lossless (ALAC up to 24-bit/192 kHz)");
    } else if tr.traits.lossless {
        parts.push("Lossless (ALAC up to 24-bit/48 kHz)");
    }
    if tr.traits.atmos {
        parts.push("Dolby Atmos");
    }
    parts.push("AAC 256 kbps");
    parts.join("  ·  ")
}

#[cfg(test)]
mod tests {
    use crate::app::{Lyra, Page, Saved};
    use crate::backend::Backend;
    use lyra_core::Track;
    use rune::{Env, Runtime};

    #[test]
    fn info_sheet_artist_link_closes_sheet_and_opens_artist() {
        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.open_track_info(Track {
            id: "170000000000".into(),
            title: "Signal".into(),
            artist: "Neon Tides".into(),
            album: "Midnight Arcade".into(),
            artist_id: None,
            album_id: None,
            ..Default::default()
        });
        let mut rt = Runtime::new(s, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        assert!(rt.find("info-artist-link").is_some());
        rt.click("info-artist-link");
        rt.frame(0.1);
        assert!(rt.state.info_sheet.is_none());
        assert_eq!(rt.state.page, Page::Artist("artist-0".into()));
    }
}
