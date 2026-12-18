//! Song "Get Info" sheet: clean macOS 26 Tahoe inspector showing track metadata and live
//! stream quality (codec, bit depth, sample rate).

use lyra_core::{StreamQuality, Track, format_release_date};
use rune::{Cursor, El, col, el, row, text};

use crate::app::{Lyra, TrackInfoSheet};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, accent_btn, artwork, icon_btn};

/// Modal Liquid Glass sheet presenting track details and active stream quality.
pub fn info_sheet(s: &Lyra, sheet: &TrackInfoSheet, win_w: f32, t: Theme) -> El {
    let sheet_w = (win_w - 48.0).clamp(400.0, 520.0);
    let tr = &sheet.track;

    let mut title_row = row().w_full().min_w(0.0).gap(6.0).center_y().child(
        text(tr.title.as_str())
            .font(theme::H3)
            .color(t.text)
            .shrink()
            .truncate(),
    );
    if tr.explicit {
        title_row = title_row.child(kit::explicit_mark(t));
    }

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
    let mut head_meta = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_row)
        .child(artist_el);
    if !tr.album.is_empty() {
        let album_el = if s.can_open_track_album(tr) {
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
            text(tr.album.as_str())
                .font(theme::SMALL)
                .color(t.text2)
                .w_full()
                .truncate()
        };
        head_meta = head_meta.child(album_el);
    }
    if tr.traits.lossless || tr.traits.hi_res_lossless || tr.traits.atmos {
        head_meta = head_meta.child(el().pt(3.0).child(kit::trait_badges(
            "info-traits",
            tr.traits,
            t,
        )));
    }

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

    // Track metadata rows
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    rows.push(("Title", tr.title.clone(), false));
    if !tr.artist.is_empty() {
        rows.push(("Artist", tr.artist.clone(), false));
    }
    if !tr.album.is_empty() {
        rows.push(("Album", tr.album.clone(), false));
    }
    if let Some(composer) = tr.composer.as_deref() {
        rows.push(("Composer", composer.to_string(), false));
    } else if sheet.loading {
        rows.push(("Composer", "Loading…".into(), false));
    }
    if let Some(genre) = tr.genre.as_deref() {
        rows.push(("Genre", genre.to_string(), false));
    }
    if let Some(raw) = tr.release_date.as_deref() {
        let formatted = format_release_date(raw).unwrap_or_else(|| raw.to_string());
        rows.push(("Released", formatted, false));
    }
    if tr.duration_ms > 0 {
        rows.push(("Duration", theme::fmt_time(tr.duration_ms), true));
    }
    if let Some(track_disc) = format_track_disc(tr, sheet.album_tracks) {
        rows.push(("Track", track_disc, true));
    }
    if let Some(isrc) = tr.isrc.as_deref() {
        rows.push(("ISRC", isrc.to_string(), true));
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
            details = details.child(el().w_full().h(t.hair).fill(t.sep_subtle));
        }
        details = details.child(info_row(label, value, *numeric, t));
    }

    // Stream quality section
    let active_stream = s
        .now
        .as_ref()
        .filter(|n| n.id == tr.id)
        .and(s.quality.as_ref());
    let stream_card = stream_section(tr, active_stream, t);

    let mut inner = col()
        .key("info-sheet-inner")
        .w(sheet_w)
        .padding(20.0)
        .gap(14.0)
        .child(header)
        .child(details)
        .child(stream_card);

    if let Some(copy) = sheet.album_copyright.as_deref() {
        inner = inner.child(text(copy).font(theme::TINY).color(t.text3).w_full().wrap());
    }

    inner = inner.child(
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
        t,
        Lyra::close_track_info,
    )
}

fn stream_section(tr: &Track, active: Option<&StreamQuality>, t: Theme) -> El {
    let mut box_ = col()
        .key("info-stream-card")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(6.0)
        .radius(10.0)
        .fill(t.surface_alt)
        .border(t.hair, t.sep_subtle);

    if let Some(q) = active {
        box_ = box_
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text("Current Stream")
                            .font(theme::SMALL_STRONG)
                            .color(t.text2)
                            .grow(1.0),
                    )
                    .child(kit::stream_readout("info-stream-badge", q, t.text)),
            )
            .child(el().w_full().h(t.hair).fill(t.sep_subtle));

        let codec = if q.is_atmos() {
            "Dolby Atmos (E-AC-3)".into()
        } else {
            q.codec.to_uppercase()
        };
        let mut fields: Vec<(&'static str, String)> = vec![("Codec", codec)];
        if let Some(ch) = q.channels_label() {
            fields.push(("Channels", ch.into()));
        }
        if let Some(b) = q.bit_depth {
            fields.push(("Bit Depth", format!("{b}-bit")));
        }
        if let Some(r) = q.sample_rate {
            fields.push(("Sample Rate", format_sample_rate(r)));
        }
        if let Some(k) = q.bitrate_kbps {
            fields.push(("Bitrate", format!("{k} kbps")));
        }

        let mut grid = row().w_full().gap(16.0).flex_wrap();
        for (label, value) in fields {
            grid = grid.child(
                col()
                    .gap(2.0)
                    .child(text(label).font(theme::TINY).color(t.text3))
                    .child(text(value).font(theme::NUM).color(t.text)),
            );
        }
        return box_.child(grid);
    }

    let available = available_formats_label(tr);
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
    .child(text(available).font(theme::SMALL).color(t.text))
}

fn info_row(label: &str, value: &str, numeric: bool, t: Theme) -> El {
    row()
        .w_full()
        .py(6.0)
        .gap(14.0)
        .items_start()
        .child(text(label).font(theme::SMALL_STRONG).color(t.text3).w(88.0))
        .child(
            text(value)
                .font(if numeric { theme::NUM } else { theme::SMALL })
                .color(t.text)
                .grow(1.0)
                .shrink()
                .wrap(),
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

fn format_sample_rate(hz: u32) -> String {
    let khz = hz as f64 / 1000.0;
    if khz.fract() == 0.0 {
        format!("{khz:.0} kHz")
    } else {
        format!("{khz:.1} kHz")
    }
}

fn available_formats_label(tr: &Track) -> String {
    let mut parts = Vec::new();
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
