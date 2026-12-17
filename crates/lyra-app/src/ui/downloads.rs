use lyra_core::downloads::{Collection, Kind};
use rune::{El, col, el, row, text};

use super::{
    kit::{self, secondary_btn},
    pages,
};
use crate::{
    app::{Load, Lyra},
    icons,
    queue::Start,
    theme::{self, Theme},
};

pub fn page(s: &Lyra, width: f32, t: Theme) -> El {
    let mut body = col()
        .key("downloaded-page")
        .w_full()
        .gap(16.0)
        .child(pages::page_header("Downloaded", None, t));
    if let Some(job) = &s.downloads.active {
        let p = job.progress;
        let fraction = if p.total == 0 {
            0.0
        } else {
            (p.bytes as f32 / p.total as f32).clamp(0.0, 1.0)
        };
        let overall = (p.done as f32 + fraction) / p.songs.max(1) as f32;
        body = body.child(
            kit::surface_card("download-job", t)
                .child(
                    text(format!("Downloading {}", job.title))
                        .font(theme::BODY_STRONG)
                        .color(t.text)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(format!(
                        "{} of {} songs · {}%",
                        p.done,
                        p.songs,
                        (overall * 100.0).floor() as u32
                    ))
                    .font(theme::SMALL)
                    .color(t.text2),
                )
                .child(
                    el().w_full().h(4.0).radius(2.0).fill(t.surface_alt).child(
                        el().w(width.clamp(1.0, 400.0) * overall)
                            .h(4.0)
                            .radius(2.0)
                            .fill(t.accent),
                    ),
                ),
        );
    }

    if let Some(message) = &s.downloads.problem {
        body = body.child(
            text(message.as_str())
                .font(theme::SMALL)
                .color(t.accent_text)
                .w_full()
                .wrap(),
        );
    }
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
    body = body.child(
        text("Apple Music needs an internet connection to authorize playback.")
            .font(theme::SMALL)
            .color(t.text2)
            .w_full()
            .wrap(),
    );
    for (i, collection) in items.iter().enumerate() {
        body = body.child(collection_row(s, collection, i, t));
        if s.downloads.selected.as_ref() == Some(&collection.pin) {
            let mut songs = col().key("downloaded-songs").w_full().gap(0.0);
            for (i, track) in collection.tracks.iter().enumerate() {
                let pin = collection.pin.clone();
                songs = songs.child(pages::song_row(
                    s,
                    track,
                    i,
                    true,
                    pages::album_col_width(width),
                    true,
                    None,
                    t,
                    move |s| s.play_download(&pin, Start::Track(i)),
                ));
            }
            body = body.child(songs);
        }
    }
    body
}

fn collection_row(s: &Lyra, collection: &Collection, index: usize, t: Theme) -> El {
    let pin = collection.pin.clone();
    let play = pin.clone();
    let remove = pin.clone();
    let selected = s.downloads.selected.as_ref() == Some(&pin);
    let detail = if collection.complete() {
        match collection.pin.kind {
            Kind::Song => collection
                .tracks
                .first()
                .map(|track| track.artist.clone())
                .unwrap_or_default(),
            Kind::Album => format!("Album · {} songs", collection.tracks.len()),
            Kind::Playlist => format!("Playlist · {} songs", collection.tracks.len()),
        }
    } else {
        format!(
            "{} of {} songs downloaded",
            collection.tracks.len(),
            collection.expected
        )
    };
    let mut actions = row().center_y().gap(8.0).child(
        secondary_btn(&format!("download-play-{index}"), None, "Play", t)
            .on_press(move |s: &mut Lyra| s.play_download(&play, Start::Play)),
    );
    if !s.downloads.busy() {
        actions = actions.child(
            secondary_btn(
                &format!("download-remove-{index}"),
                None,
                "Remove download",
                t,
            )
            .on_press(move |s: &mut Lyra| s.remove_download(remove.clone())),
        );
    }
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
                .gap(3.0)
                .focusable(true)
                .role("button")
                .label(format!("Show songs from {}", collection.title))
                .checked(selected)
                .on_press(move |s: &mut Lyra| {
                    s.downloads.selected =
                        (s.downloads.selected.as_ref() != Some(&pin)).then(|| pin.clone());
                })
                .child(
                    text(collection.title.as_str())
                        .font(theme::BODY_STRONG)
                        .color(t.text)
                        .truncate(),
                )
                .child(text(detail).font(theme::SMALL).color(t.text2).truncate()),
        )
        .child(actions)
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
    for cap in [0, 1, 2, 5, 10] {
        let label = if cap == 0 {
            "Off".into()
        } else {
            format!("{cap} GiB")
        };
        let selected = s.media_cache_gib == cap;
        options = options.child(
            secondary_btn(&format!("cache-limit-{cap}"), None, &label, t)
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
