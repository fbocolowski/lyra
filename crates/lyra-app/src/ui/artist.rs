//! Artist page, laid out like the Music app: a wide artwork hero, Top Songs beside
//! the latest release, then the discography shelves. Empty shelves are omitted.

use std::collections::HashSet;
use std::rc::Rc;

use lyra_core::{Album, Artist, Track};
use rune::tok::TextStyle;
use rune::{Color, Cursor, El, ScrollSpec, col, el, row, text};

use crate::app::{Load, Lyra, Page};
use crate::icons;
use crate::queue::Start;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ItemRef, accent_btn, artwork, ic, rise, section_title};
use crate::ui::pages::{self, failed};
use crate::ui::{BOTTOM_CLEAR, TOP};

const HERO_NAME: TextStyle = TextStyle::new(44.0, 650.0).tracking(-0.9).lh(48.0);
const HERO_NAME_NARROW: TextStyle = TextStyle::new(32.0, 650.0).tracking(-0.6).lh(36.0);
const LATEST_W: f32 = 208.0;
const TOP_SONGS_SHELF: &str = "artist-top-songs";

/// Section titles that the page will actually draw, in order.
#[cfg(test)]
pub(crate) fn visible_sections(artist: &Artist) -> Vec<&'static str> {
    let mut sections = Vec::new();
    if !artist.top_songs.is_empty() {
        sections.push("Top Songs");
    }
    if artist.latest_release.is_some() {
        sections.push("Latest Release");
    }
    if !studio_albums(artist).is_empty() {
        sections.push("Albums");
    }
    if !artist.singles.is_empty() {
        sections.push("Singles & EPs");
    }
    if !artist.compilations.is_empty() {
        sections.push("Compilations");
    }
    if !artist.appears_on.is_empty() {
        sections.push("Appears On");
    }
    if !artist.playlists.is_empty() {
        sections.push("Artist Playlists");
    }
    if !artist.music_videos.is_empty() {
        sections.push("Music Videos");
    }
    if !artist.similar_artists.is_empty() {
        sections.push("Similar Artists");
    }
    if about_text(&artist.bio).is_some() || !about_facts(artist).is_empty() {
        sections.push("About");
    }
    sections
}

pub(crate) fn page(s: &Lyra, id: &str, lead: f32, pad: f32, trail: f32, w: f32, t: Theme) -> El {
    let body = match s.artists.get(id) {
        Some(Load::Ready(artist)) => ready(s, artist, pad, trail, w, t),
        Some(Load::Failed(err)) => failed("artist-failed", err, t).pt(TOP),
        _ => loading(pad, trail, w, t).pt(TOP),
    };
    col()
        .key("scroll")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .chain_scroll_offset(super::caption::follow_scroll(s))
        .child(
            col()
                .key("scroll-body")
                .w_full()
                .pl(lead)
                .pb(BOTTOM_CLEAR)
                .motion(rune::Spring::NONE)
                .child(body),
        )
}

fn ready(s: &Lyra, artist: &Artist, pad: f32, trail: f32, w: f32, t: Theme) -> El {
    let column_w = w + pad + trail;
    let mut sections = col()
        .key("artist")
        .w_full()
        .pl(pad)
        .pr(trail)
        .pt(28.0)
        .gap(32.0);
    let mut n = 0usize;
    let mut push = |sections: &mut El, block: El| {
        let prev = std::mem::replace(sections, el());
        *sections = prev.child(rise(block, n));
        n += 1;
    };

    let show_songs = !artist.top_songs.is_empty();
    let show_latest = artist.latest_release.is_some();
    if show_songs || show_latest {
        push(
            &mut sections,
            top_block(s, artist, w, show_songs, show_latest, t),
        );
    }

    let albums = studio_albums(artist);
    if !albums.is_empty() {
        push(
            &mut sections,
            pages::shelf_row(
                s,
                "artist-albums",
                "Albums",
                albums.into_iter().map(ItemRef::Album),
                168.0,
                w,
                0,
                t,
            ),
        );
    }
    for (key, title, list) in [
        ("artist-singles", "Singles & EPs", &artist.singles),
        ("artist-compilations", "Compilations", &artist.compilations),
        ("artist-appears", "Appears On", &artist.appears_on),
    ] {
        if !list.is_empty() {
            push(
                &mut sections,
                pages::shelf_row(
                    s,
                    key,
                    title,
                    list.iter().map(ItemRef::Album),
                    168.0,
                    w,
                    0,
                    t,
                ),
            );
        }
    }
    if !artist.playlists.is_empty() {
        push(
            &mut sections,
            pages::shelf_row(
                s,
                "artist-playlists",
                "Artist Playlists",
                artist.playlists.iter().map(ItemRef::Playlist),
                168.0,
                w,
                0,
                t,
            ),
        );
    }
    if !artist.music_videos.is_empty() {
        push(&mut sections, videos(s, artist, w, t));
    }
    if !artist.similar_artists.is_empty() {
        push(
            &mut sections,
            pages::shelf_row(
                s,
                "artist-similar",
                "Similar Artists",
                artist.similar_artists.iter().map(ItemRef::Artist),
                132.0,
                w,
                0,
                t,
            ),
        );
    }
    let facts = about_facts(artist);
    if about_text(&artist.bio).is_some() || !facts.is_empty() {
        push(&mut sections, about(artist, &facts, t));
    }

    col()
        .w_full()
        .child(hero(s, artist, column_w, pad, trail, w, t))
        .child(sections)
}

fn hero(s: &Lyra, artist: &Artist, column_w: f32, pad: f32, trail: f32, w: f32, t: Theme) -> El {
    let narrow = w < 700.0;
    let banner_h = if narrow { 300.0 } else { 380.0 };
    let art = artist.banner.as_ref().or(artist.artwork.as_ref());
    let mid = s
        .hero_match
        .clone()
        .unwrap_or_else(|| kit::matched_id("hero", &artist.id));
    let image = artwork(s, art, column_w, banner_h, 0.0, t)
        .key("artist-hero-art")
        .matched(mid)
        .matched_motion(theme::FLIGHT);
    let scrim = kit::pin_fill(el().key("artist-hero-scrim"))
        .a11y_hidden()
        .linear_gradient(
            std::f32::consts::PI,
            [
                (0.0, Color::BLACK.alpha(0.18)),
                (0.38, Color::BLACK.alpha(0.0)),
                (0.62, Color::BLACK.alpha(0.28)),
                (1.0, Color::BLACK.alpha(0.72)),
            ],
        );
    let feather = el()
        .key("artist-hero-feather")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(if t.dark { 130.0 } else { 44.0 })
        .a11y_hidden()
        .linear_gradient(
            std::f32::consts::PI,
            if t.dark {
                [
                    (0.0, t.bg.alpha(0.0)),
                    (0.35, t.bg.alpha(0.22)),
                    (0.68, t.bg.alpha(0.62)),
                    (0.88, t.bg.alpha(0.90)),
                    (1.0, t.bg),
                ]
            } else {
                [
                    (0.0, t.bg.alpha(0.0)),
                    (0.30, t.bg.alpha(0.14)),
                    (0.62, t.bg.alpha(0.46)),
                    (0.86, t.bg.alpha(0.82)),
                    (1.0, t.bg),
                ]
            },
        );
    let artist_id: Rc<str> = Rc::from(artist.id.as_str());
    let more_id = Rc::clone(&artist_id);
    let more_btn = kit::icon_btn("artist-more", &icons::MORE, 16.0, Color::WHITE, "More", t)
        .size(34.0, 34.0)
        .radius(17.0)
        .cursor(Cursor::Pointer)
        .hover(Color::WHITE.alpha(0.14))
        .press(Color::WHITE.alpha(0.22))
        .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
            crate::ui::menu::open(
                s,
                tx,
                crate::ui::menu::MenuTarget::Artist(more_id.to_string()),
                "artist-more".into(),
            );
        });
    let mut actions = row()
        .key("artist-actions")
        .w_full()
        .flex_wrap()
        .gap(10.0)
        .pt(8.0)
        .center_y();
    if !artist.top_songs.is_empty() {
        let play_id = Rc::clone(&artist_id);
        let shuffle_id = artist_id;
        actions = actions
            .child(
                accent_btn("artist-play", Some(&icons::PLAY), "Play", t).on_press(
                    move |s: &mut Lyra| s.play_artist_top_songs(&play_id, false, Start::Play),
                ),
            )
            .child(shuffle_btn(t).on_press(move |s: &mut Lyra| {
                s.play_artist_top_songs(&shuffle_id, false, Start::Shuffle)
            }));
    }
    actions = actions.child(more_btn);

    let caption = col()
        .key("artist-caption")
        .pin(Some(pad), None, Some(trail), Some(30.0))
        .gap(6.0)
        .child(
            text(artist.name.as_str())
                .font(if narrow { HERO_NAME_NARROW } else { HERO_NAME })
                .color(Color::WHITE)
                .w_full()
                .wrap()
                .max_lines(2),
        )
        .child(kit::label_trunc(
            artist.genre.as_deref().unwrap_or("Artist"),
            theme::BODY,
            Color::WHITE.alpha(0.82),
        ))
        .child(actions);

    el().key("artist-hero")
        .w_full()
        .h(banner_h)
        .clip_rounded(0.0)
        .child(image)
        .child(scrim)
        .child(feather)
        .child(caption)
}

fn shuffle_btn(t: Theme) -> El {
    row()
        .key("artist-shuffle")
        .h(34.0)
        .px(16.0)
        .gap(7.0)
        .center_y()
        .radius(7.0)
        .fill(Color::WHITE.alpha(0.16))
        .border(t.hair, Color::WHITE.alpha(0.28))
        .role("button")
        .label("Shuffle")
        .focusable(true)
        .hover(Color::WHITE.alpha(0.08))
        .press_scale(0.97)
        .motion(theme::SNAP)
        .child(ic(&icons::SHUFFLE, 14.0, Color::WHITE))
        .child(text("Shuffle").font(theme::BODY_STRONG).color(Color::WHITE))
}

fn top_block(
    s: &Lyra,
    artist: &Artist,
    w: f32,
    show_songs: bool,
    show_latest: bool,
    t: Theme,
) -> El {
    let expanded = s.expanded_shelf.as_deref() == Some(TOP_SONGS_SHELF);
    let beside = !expanded && show_songs && show_latest && w >= 860.0;
    let songs = show_songs.then(|| {
        let width = if beside {
            (w - LATEST_W - 28.0).max(200.0)
        } else {
            w
        };
        song_list(s, artist, width, !beside, expanded, t)
    });
    let latest = artist
        .latest_release
        .as_deref()
        .filter(|_| show_latest)
        .map(|album| latest_card(s, album, beside, t));
    match (songs, latest, beside) {
        (Some(songs), Some(latest), true) => row()
            .key("artist-top")
            .w_full()
            .gap(28.0)
            .items_start()
            .child(songs)
            .child(latest),
        (Some(songs), Some(latest), false) => col()
            .key("artist-top")
            .w_full()
            .gap(22.0)
            .child(songs)
            .child(latest),
        (Some(songs), None, _) => songs,
        (None, Some(latest), _) => latest,
        (None, None, _) => el(),
    }
}

fn song_list(s: &Lyra, artist: &Artist, width: f32, two_col: bool, expanded: bool, t: Theme) -> El {
    let two = !expanded && two_col && width >= 620.0;
    let artist_id: Rc<str> = Rc::from(artist.id.as_str());
    let collapsed_limit = if two {
        8
    } else if width < 520.0 {
        5
    } else {
        6
    };
    let is_catalog_artist = !artist.id.trim().is_empty() && !artist.id.starts_with("r.");
    let show_toggle = expanded
        || artist.top_songs.len() > collapsed_limit
        || (artist.top_songs.len() >= collapsed_limit && is_catalog_artist);
    let limit = if expanded {
        artist.top_songs.len()
    } else {
        collapsed_limit
    };
    let album_col_w = expanded.then(|| pages::album_col_width(width)).flatten();
    let build_row = |track: &Track, i: usize| {
        let aid = Rc::clone(&artist_id);
        pages::song_row(
            s,
            track,
            i,
            true,
            album_col_w,
            expanded,
            None,
            t,
            move |s: &mut Lyra| s.play_artist_top_songs(&aid, false, Start::Track(i)),
        )
    };
    let list = if two {
        let half = ((width - 24.0) / 2.0).floor();
        let mut left = col().key("col-left").w(half).min_w(0.0).gap(0.0);
        let mut right = col().key("col-right").w(half).min_w(0.0).gap(0.0);
        for (i, track) in artist.top_songs.iter().take(limit).enumerate() {
            let row = build_row(track, i);
            if i.is_multiple_of(2) {
                left = left.child(row);
            } else {
                right = right.child(row);
            }
        }
        row()
            .key("artist-songs-preview-two")
            .w_full()
            .gap(24.0)
            .child(left)
            .child(right)
    } else {
        let mut single = col()
            .key(if expanded {
                "artist-songs-expanded"
            } else {
                "artist-songs-preview"
            })
            .w_full()
            .min_w(0.0)
            .gap(0.0);
        if expanded && album_col_w.is_some() {
            single = single.child(pages::tracklist_head(album_col_w, false, t));
        }
        for (i, track) in artist.top_songs.iter().take(limit).enumerate() {
            single = single.child(build_row(track, i));
        }
        single
    };
    let mut hdr = row()
        .key("artist-songs-head")
        .w_full()
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(
            section_title("Top Songs", t)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if show_toggle {
        let toggle_id = Rc::clone(&artist_id);
        let label = if expanded { "Show Less" } else { "See All" };
        let mut btn = row()
            .key("artist-top-songs-toggle")
            .gap(3.0)
            .center_y()
            .px(6.0)
            .py(3.0)
            .radius(5.0)
            .cursor(Cursor::Pointer)
            .hover(t.hover)
            .press(t.press)
            .role("button")
            .label(label)
            .focusable(true)
            .on_press(move |s: &mut Lyra| s.toggle_artist_top_songs(&toggle_id))
            .child(text(label).font(theme::SMALL).color(t.text2));
        if !expanded {
            btn = btn.child(ic(&icons::CHEVRON_RIGHT, 12.0, t.text3));
        }
        hdr = hdr.child(btn);
    }
    col()
        .key("artist-songs")
        .w(width)
        .min_w(0.0)
        .gap(10.0)
        .child(hdr)
        .child(list)
}

fn latest_card(s: &Lyra, album: &Album, vertical: bool, t: Theme) -> El {
    let id = album.id.clone();
    let mid = kit::matched_id("latest", &album.id);
    let mid_press = mid.clone();
    let open = move |s: &mut Lyra| s.go_from(Page::Album(id.clone()), mid_press.clone());
    let meta = release_line(album);
    let side = if vertical { LATEST_W } else { 96.0 };
    let art = el()
        .key("latest-art")
        .size(side, side)
        .radius(8.0)
        .shadow(3.0, 12.0, t.shadow_soft)
        .child(
            artwork(s, album.artwork.as_ref(), side, side, 8.0, t)
                .matched(mid)
                .matched_motion(theme::FLIGHT),
        );
    let heading = section_title("Latest Release", t).w_full().truncate();
    if vertical {
        col()
            .key("latest-release")
            .w(side)
            .gap(10.0)
            .child(heading)
            .child(
                col()
                    .w(side)
                    .gap(8.0)
                    .role("button")
                    .label(album.title.as_str())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .on_press(open)
                    .child(art)
                    .child(kit::card_meta(&album.title, &meta, side, t.text2, t)),
            )
    } else {
        col()
            .key("latest-release")
            .w_full()
            .gap(10.0)
            .child(heading)
            .child(
                row()
                    .w_full()
                    .gap(14.0)
                    .center_y()
                    .role("button")
                    .label(album.title.as_str())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .on_press(open)
                    .child(art)
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(3.0)
                            .child(kit::label_trunc(album.title.as_str(), theme::H3, t.text))
                            .child(kit::label_trunc(meta, theme::SMALL, t.text2))
                            .child(kit::label_trunc(
                                album.artist.as_str(),
                                theme::SMALL,
                                t.text3,
                            )),
                    ),
            )
    }
}

fn release_line(album: &Album) -> String {
    match (album.release_label(), album.genre.as_deref()) {
        (Some(when), Some(genre)) => format!("{when} · {genre}"),
        (Some(when), None) => when,
        (None, Some(genre)) => genre.to_string(),
        (None, None) => album.artist.clone(),
    }
}

fn studio_albums(artist: &Artist) -> Vec<&Album> {
    let skip: HashSet<&str> = artist
        .singles
        .iter()
        .chain(&artist.compilations)
        .map(|album| album.id.as_str())
        .collect();
    artist
        .albums
        .iter()
        .filter(|album| !album.title.is_empty() && !skip.contains(album.id.as_str()))
        .collect()
}

fn videos(s: &Lyra, artist: &Artist, w: f32, t: Theme) -> El {
    let tile: f32 = if w < 560.0 { 210.0 } else { 248.0 };
    let h = (tile * 9.0 / 16.0).round();
    let mut strip = row().key("strip").gap(16.0).pt(4.0).pb(8.0).pr(8.0);
    for track in &artist.music_videos {
        strip = strip.child(
            col()
                .key(format!("video-{}", track.id))
                .w(tile)
                .gap(7.0)
                .child(
                    el().key("video-art")
                        .size(tile, h)
                        .radius(8.0)
                        .clip_rounded(8.0)
                        .shadow(3.0, 12.0, t.shadow_soft)
                        .child(artwork(s, track.artwork.as_ref(), tile, h, 8.0, t))
                        .child(
                            el().key("video-mark")
                                .pin(Some(8.0), None, None, Some(8.0))
                                .px(6.0)
                                .py(2.0)
                                .radius(4.0)
                                .fill(Color::BLACK.alpha(0.62))
                                .child(kit::label("Video", theme::TINY, Color::WHITE)),
                        ),
                )
                .child(kit::card_meta(
                    &track.title,
                    &track.artist,
                    tile,
                    t.text2,
                    t,
                )),
        );
    }
    col()
        .key("artist-videos")
        .w_full()
        .gap(10.0)
        .child(section_title("Music Videos", t))
        .child(kit::horizontal_strip("strip-scroll", strip, 20.0))
}

fn about(artist: &Artist, facts: &[(&'static str, String)], t: Theme) -> El {
    let mut card = kit::surface_card("about", t).child(
        text(format!("About {}", artist.name))
            .font(theme::SECTION)
            .color(t.text)
            .w_full()
            .wrap(),
    );
    if !facts.is_empty() {
        let mut list = col().key("about-facts").w_full().gap(6.0);
        for (label, value) in facts {
            list = list.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .child(text(*label).font(theme::SMALL).color(t.text3).w(64.0))
                    .child(
                        text(value.as_str())
                            .font(theme::BODY)
                            .color(t.text)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
        }
        card = card.child(list);
    }
    if let Some(bio) = about_text(&artist.bio) {
        card = card.child(text(bio).font(theme::BODY).color(t.text2).w_full().wrap());
    }
    card
}

fn about_text(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn about_facts(artist: &Artist) -> Vec<(&'static str, String)> {
    let mut facts = Vec::with_capacity(3);
    if let Some(born) = about_text(&artist.born_or_formed) {
        let label = if artist.is_group { "Formed" } else { "Born" };
        facts.push((label, born.to_string()));
    }
    if let Some(origin) = about_text(&artist.origin) {
        facts.push(("From", origin.to_string()));
    }
    if let Some(genre) = genre_line(artist) {
        facts.push(("Genre", genre));
    }
    facts
}

fn genre_line(artist: &Artist) -> Option<String> {
    let preferred: Vec<&str> = if artist.genres.is_empty() {
        artist.genre.as_deref().into_iter().collect()
    } else {
        artist
            .genres
            .iter()
            .map(String::as_str)
            .filter(|genre| *genre != "Music")
            .collect()
    };
    let names = if preferred.is_empty() {
        artist.genres.iter().map(String::as_str).collect()
    } else {
        preferred
    };
    (!names.is_empty()).then(|| names.join(", "))
}

fn loading(pad: f32, trail: f32, w: f32, t: Theme) -> El {
    let h = if w < 700.0 { 240.0 } else { 320.0 };
    let column_w = w + pad + trail;

    let mut song_rows = col().key("sk-songs").w_full().gap(8.0);
    for (i, (tw, sw)) in [
        (220.0_f32, 140.0_f32),
        (180.0, 120.0),
        (240.0, 150.0),
        (195.0, 110.0),
    ]
    .into_iter()
    .enumerate()
    {
        let max_bar = (w - 64.0).max(80.0);
        song_rows = song_rows.child(
            row()
                .key(format!("sk-song-{i}"))
                .w_full()
                .h(46.0)
                .px(8.0)
                .gap(12.0)
                .center_y()
                .child(kit::skeleton(
                    &format!("sk-song-art-{i}"),
                    34.0,
                    34.0,
                    6.0,
                    t,
                ))
                .child(
                    col()
                        .gap(6.0)
                        .child(kit::skeleton(
                            &format!("sk-song-t-{i}"),
                            tw.min(max_bar),
                            13.0,
                            5.0,
                            t,
                        ))
                        .child(kit::skeleton(
                            &format!("sk-song-s-{i}"),
                            sw.min(max_bar),
                            10.0,
                            4.0,
                            t,
                        )),
                ),
        );
    }

    let gap = 16.0;
    let count = if w < 460.0 {
        2
    } else if w < 720.0 {
        3
    } else {
        4
    };
    let card_side = ((w - gap * (count as f32 - 1.0)) / count as f32)
        .floor()
        .clamp(110.0, 168.0);
    let mut album_cards = row().key("sk-albums").w_full().gap(gap);
    for i in 0..count {
        album_cards = album_cards.child(
            col()
                .key(format!("sk-alb-{i}"))
                .w(card_side)
                .gap(8.0)
                .child(kit::skeleton(
                    &format!("sk-alb-art-{i}"),
                    card_side,
                    card_side,
                    8.0,
                    t,
                ))
                .child(kit::skeleton(
                    &format!("sk-alb-t-{i}"),
                    (card_side * 0.78).max(60.0),
                    13.0,
                    4.0,
                    t,
                ))
                .child(kit::skeleton(
                    &format!("sk-alb-s-{i}"),
                    (card_side * 0.52).max(48.0),
                    10.0,
                    4.0,
                    t,
                )),
        );
    }

    col()
        .key("artist-loading")
        .w_full()
        .gap(26.0)
        .child(kit::skeleton("sk-hero", column_w, h, 0.0, t))
        .child(
            col()
                .w_full()
                .pl(pad)
                .pr(trail)
                .gap(28.0)
                .child(
                    col()
                        .w_full()
                        .gap(12.0)
                        .child(kit::skeleton("sk-songs-hd", 140.0, 22.0, 6.0, t))
                        .child(song_rows),
                )
                .child(
                    col()
                        .w_full()
                        .gap(12.0)
                        .child(kit::skeleton("sk-albums-hd", 120.0, 22.0, 6.0, t))
                        .child(album_cards),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(title: &str) -> Album {
        Album {
            id: title.into(),
            title: title.into(),
            ..Album::default()
        }
    }

    #[test]
    fn empty_sections_stay_hidden() {
        let artist = Artist {
            id: "1".into(),
            name: "N".into(),
            ..Artist::default()
        };
        assert!(visible_sections(&artist).is_empty());

        let singles = Artist {
            singles: vec![named("Robot Rock - Single")],
            ..artist.clone()
        };
        assert_eq!(visible_sections(&singles), ["Singles & EPs"]);

        let with_bio = Artist {
            bio: Some("A short note.".into()),
            ..singles
        };
        assert_eq!(visible_sections(&with_bio), ["Singles & EPs", "About"]);
    }

    #[test]
    fn studio_albums_skip_singles_and_compilations() {
        let artist = Artist {
            albums: vec![named("Discovery"), named("Single"), named("Hits")],
            singles: vec![named("Single")],
            compilations: vec![named("Hits")],
            ..Artist::default()
        };
        assert_eq!(
            studio_albums(&artist)
                .into_iter()
                .map(|album| album.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Discovery".to_string()]
        );
        assert_eq!(
            visible_sections(&artist),
            ["Albums", "Singles & EPs", "Compilations"]
        );
    }

    #[test]
    fn about_uses_formed_for_a_group_and_hides_a_blank_hometown() {
        let artist = Artist {
            name: "The Satellites".into(),
            is_group: true,
            born_or_formed: Some("2014".into()),
            origin: Some("  ".into()),
            genres: vec!["Pop".into(), "Music".into()],
            ..Artist::default()
        };
        assert_eq!(
            about_facts(&artist),
            vec![("Formed", "2014".into()), ("Genre", "Pop".into())]
        );
    }

    #[test]
    fn the_rich_mock_artist_shows_every_shelf() {
        use lyra_core::Catalog;
        let artist = lyra_core::mock::MockCatalog::default()
            .artist("artist-2")
            .unwrap();
        assert_eq!(
            visible_sections(&artist),
            [
                "Top Songs",
                "Latest Release",
                "Albums",
                "Singles & EPs",
                "Compilations",
                "Appears On",
                "Artist Playlists",
                "Music Videos",
                "Similar Artists",
                "About",
            ]
        );
    }

    #[test]
    fn artist_hero_places_more_button_inline_with_play_and_shuffle_and_feathers_banner() {
        use crate::app::Saved;
        use crate::backend::Backend;
        use rune::{Env, Runtime};

        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Artist("artist-2".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("artist-hero-feather").is_some());
        let play_rect = rt.presented("artist-play").expect("artist-play").0;
        let shuffle_rect = rt.presented("artist-shuffle").expect("artist-shuffle").0;
        let more_rect = rt.presented("artist-more").expect("artist-more").0;
        assert!(
            (play_rect[1] - more_rect[1]).abs() < 1.0,
            "artist-more must sit inline beside Play/Shuffle, not on its own line: play={play_rect:?}, more={more_rect:?}"
        );
        assert!(
            more_rect[0] > shuffle_rect[0] + shuffle_rect[2],
            "artist-more should sit to the right of Shuffle: shuffle={shuffle_rect:?}, more={more_rect:?}"
        );
    }

    #[test]
    fn artist_top_songs_expands_fetches_more_plays_expanded_track_and_collapses() {
        use crate::app::Saved;
        use crate::backend::Backend;
        use rune::{Env, Runtime};

        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Artist("artist-2".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 1600.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        // Collapsed preview shows compact 6-row slice beside Latest Release, with See All toggle.
        let initial_tracks = rt
            .state
            .artists
            .get("artist-2")
            .and_then(Load::ready)
            .unwrap()
            .top_songs
            .clone();
        assert_eq!(initial_tracks.len(), 9);
        for (i, tr) in initial_tracks.iter().take(6).enumerate() {
            assert!(
                rt.find(&format!("row-{}-{i}", tr.id)).is_some(),
                "expected collapsed row {i}"
            );
        }
        assert!(
            rt.find(&format!("row-{}-6", initial_tracks[6].id))
                .is_none(),
            "collapsed view must cap at 6 rows on wide screen beside Latest Release"
        );
        assert!(rt.find("artist-top-songs-toggle").is_some());

        // Click "See All" toggle -> expands and fetches full 15 top songs via artist_top_songs.
        rt.click("artist-top-songs-toggle");
        rt.frame(0.2);

        assert_eq!(rt.state.expanded_shelf.as_deref(), Some(TOP_SONGS_SHELF));
        let expanded_tracks = rt
            .state
            .artists
            .get("artist-2")
            .and_then(Load::ready)
            .unwrap()
            .top_songs
            .clone();
        assert_eq!(expanded_tracks.len(), 15);
        for (i, tr) in expanded_tracks.iter().enumerate() {
            assert!(
                rt.find(&format!("row-{}-{i}", tr.id)).is_some(),
                "expected expanded row {i}"
            );
        }

        // Playing a newly fetched expanded track (index 12) plays and queues the full list.
        let target_idx = 12;
        let target_track = expanded_tracks[target_idx].clone();
        rt.click(&format!("row-{}-{target_idx}", target_track.id));
        rt.frame(0.3);
        assert_eq!(
            rt.state.now.as_ref().map(|t| t.id.as_str()),
            Some(target_track.id.as_str())
        );

        // Click "Show Less" -> collapses back cleanly to the compact preview.
        rt.click("artist-top-songs-toggle");
        rt.frame(0.4);
        assert_eq!(rt.state.expanded_shelf, None);
        assert!(
            rt.find(&format!("row-{}-5", expanded_tracks[5].id))
                .is_some()
        );
        assert!(
            rt.find(&format!("row-{}-6", expanded_tracks[6].id))
                .is_none()
        );
    }

    #[test]
    fn tiny_artist_hides_top_songs_expand_toggle() {
        use crate::app::Saved;
        use crate::backend::Backend;
        use rune::{Env, Runtime};

        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.artists.insert(
            "artist-tiny".into(),
            Load::Ready(Artist {
                id: "artist-tiny".into(),
                name: "Tiny Duo".into(),
                top_songs: vec![
                    Track {
                        id: "t1".into(),
                        title: "First".into(),
                        artist: "Tiny Duo".into(),
                        ..Track::default()
                    },
                    Track {
                        id: "t2".into(),
                        title: "Second".into(),
                        artist: "Tiny Duo".into(),
                        ..Track::default()
                    },
                ],
                ..Artist::default()
            }),
        );
        app.go(Page::Artist("artist-tiny".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("row-t1-0").is_some());
        assert!(rt.find("row-t2-1").is_some());
        assert!(
            rt.find("artist-top-songs-toggle").is_none(),
            "artists with fewer tracks than the collapsed preview must not show See All"
        );
    }
}
