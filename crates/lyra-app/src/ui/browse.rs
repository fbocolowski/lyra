//! New (charts + genres), genre pages, and the floating Search suggestions popover.
//!
//! Tiles are flat storefront colours. No glow, no gradient blobs.

use lyra_core::{Genre, Item, Shelf};
use rune::{Color, Cursor, El, col, el, row, text};

use crate::app::{Load, Lyra, Page};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, ItemRef, Tint, artwork, ic, rise, section_title};
use crate::ui::pages::{self, page_header};

const TILES: [u32; 8] = [
    0x2B4C7E, 0x3D5A4C, 0x8F3A2B, 0x274B5A, 0x5C5346, 0x3B3E54, 0xA83248, 0x2F4858,
];

pub fn new_page(s: &Lyra, w: f32, t: Theme) -> El {
    let mut column = col()
        .key("browse")
        .w_full()
        .gap(28.0)
        .child(page_header("New", None, t));
    match &s.browse {
        Load::Ready(page) if page.charts.is_empty() && page.genres.is_empty() => {
            column.child(kit::empty_state(
                "browse-empty",
                &icons::STAR,
                "Nothing to browse yet",
                "Charts and genres will show here when Apple Music has them for your storefront.",
                t,
            ))
        }
        Load::Ready(page) => {
            if !page.genres.is_empty() {
                column = column.child(genre_row(&page.genres, t));
            }
            for (index, shelf) in page.charts.iter().enumerate() {
                column = column.child(chart_shelf(s, shelf, w, index, t));
            }
            column
        }
        Load::Failed(msg) => column.child(failed("browse-failed", msg, t)),
        _ => column.child(loading("browse-loading", t)),
    }
}

pub fn genre_page(s: &Lyra, id: &str, w: f32, t: Theme) -> El {
    let mut column = col().key("genre-page").w_full().gap(28.0);
    match s.genre_pages.get(id) {
        Some(Load::Ready(detail)) => {
            column = column.child(page_header(
                &detail.genre.name,
                detail.genre.parent_name.as_deref(),
                t,
            ));
            if detail.shelves.is_empty() {
                return column.child(kit::empty_state(
                    "genre-empty",
                    &icons::STAR,
                    "No charts in this genre",
                    "Apple Music didn't return songs, albums, or playlists for it.",
                    t,
                ));
            }
            for (index, shelf) in detail.shelves.iter().enumerate() {
                column = column.child(chart_shelf(s, shelf, w, index, t));
            }
            column
        }
        Some(Load::Failed(msg)) => {
            column
                .child(page_header("Genre", None, t))
                .child(failed("genre-failed", msg, t))
        }
        _ => column
            .child(page_header("Genre", None, t))
            .child(loading("genre-loading", t)),
    }
}

/// Empty-search categories. Replaces the painted placeholder tiles.
pub fn categories(s: &Lyra, w: f32, t: Theme) -> El {
    let body = match &s.genres {
        Load::Ready(genres) if genres.is_empty() => kit::empty_state(
            "genres-empty",
            &icons::SEARCH,
            "No categories",
            "Apple Music didn't return genres for this storefront.",
            t,
        ),
        Load::Ready(genres) => genre_grid(genres, w, t),
        Load::Failed(msg) => failed("genres-failed", msg, t),
        _ => loading("genres-loading", t),
    };
    col()
        .key("categories")
        .w_full()
        .gap(12.0)
        .child(section_title("Browse categories", t))
        .child(body)
}

fn floating_search_card(list: El, t: Theme) -> El {
    let mut panel = kit::glass(list.clip_rounded(12.0), 12.0, Tint::Panel, t);
    if !t.glass.solid {
        panel = panel.fill(t.glass.bar.alpha((t.glass.bar.a + 0.10).min(0.96)));
    }
    panel
        .role("listbox")
        .label("Search suggestions")
        // Keep focus on the search field during pointer-down inside the popover so clicks on
        // suggestion rows and action buttons always reach `on_press` without dismissing first.
        .preserve_focus_on_press(true)
        .key_layer(|s: &mut Lyra, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
            s.on_suggestion_key(ev, tx)
        })
        .on_escape(|s: &mut Lyra, _| s.dismiss_suggestions())
}

/// Live search terms and direct top hits rendered as a clickable, keyboard-navigable
/// Liquid Glass dialog anchored below the search field.
pub fn suggestion_panel(s: &Lyra, t: Theme) -> El {
    let terms = s.visible_suggestion_terms();
    let hits = s.visible_suggestion_hits();
    let term_count = terms.len();
    let split = !terms.is_empty() && !hits.is_empty();
    let active_fill = if t.dark {
        Color::WHITE.alpha(0.11)
    } else {
        Color::BLACK.alpha(0.075)
    };

    let mut list = col()
        .key("suggestions")
        .w_full()
        .max_w(540.0)
        .padding(6.0)
        .gap(2.0);

    for (index, term) in terms.into_iter().enumerate() {
        let query = term.to_string();
        let selected = s.suggestion_cursor == Some(index);
        let is_recent = s
            .recent_searches
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(term));
        let icon = if is_recent {
            &icons::CLOCK
        } else {
            &icons::SEARCH
        };
        let mut r = row()
            .key(format!("sug-term-{index}"))
            .w_full()
            .h(34.0)
            .px(10.0)
            .gap(9.0)
            .center_y()
            .radius(7.0)
            .continuous_corners()
            .hover(t.glass.hover)
            .press(t.press)
            .motion(theme::SNAP)
            .cursor(Cursor::Pointer)
            .role("option")
            .label(term)
            .a11y_selected(selected)
            .focusable(true)
            .preserve_focus_on_press(true)
            .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| s.pick_suggestion_tx(&query, tx))
            .child(ic(
                icon,
                13.0,
                if selected { t.accent_text } else { t.text3 },
            ))
            .child(
                text(term)
                    .font(if selected {
                        theme::BODY_STRONG
                    } else {
                        theme::BODY
                    })
                    .color(t.text)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            );
        if selected {
            r = r.fill(active_fill);
        }
        list = list.child(r);
    }

    if split {
        list = list.child(kit::padded_divider(8.0, 4.0, t.sep, t).key("sug-rule"));
    }

    for (index, item) in hits.iter().enumerate() {
        let flat_idx = term_count + index;
        let selected = s.suggestion_cursor == Some(flat_idx);
        let saved = item.clone();
        let disabled = ItemRef::from(item).disabled();
        let round = matches!(item, Item::Artist(_));
        let radius = if round { 18.0 } else { 6.0 };
        let explicit = match item {
            Item::Track(tr) => tr.explicit,
            Item::Album(al) => al.explicit,
            _ => false,
        };
        let play_btn = (!disabled).then(|| {
            let play_item = item.clone();
            el().key(format!("sug-hit-play-{index}"))
                .size(26.0, 26.0)
                .radius(13.0)
                .center()
                .fill(t.accent)
                .group_opacity(if selected { 1.0 } else { 0.0 }, 1.0)
                .hover_scale(1.06)
                .press_scale(0.94)
                .motion(theme::SNAP)
                .cursor(Cursor::Pointer)
                .role("button")
                .label(format!("Play {}", item.title()))
                .focusable(false)
                .preserve_focus_on_press(true)
                .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
                    s.play_suggestion_tx(&play_item, tx)
                })
                .child(ic(&icons::PLAY, 10.5, Color::WHITE).offset(0.5, 0.0))
        });

        let mut hit = row()
            .key(format!("sug-hit-{index}"))
            .w_full()
            .h(50.0)
            .px(8.0)
            .gap(10.0)
            .center_y()
            .radius(8.0)
            .continuous_corners()
            .hover_group()
            .hover(t.glass.hover)
            .press(t.press)
            .motion(theme::SNAP)
            .role("option")
            .label(item.title())
            .a11y_selected(selected)
            .preserve_focus_on_press(true)
            .child(artwork(s, item.artwork(), 36.0, 36.0, radius, t))
            .child(
                col()
                    .gap(1.0)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .child(kit::title_with_explicit(
                        item.title(),
                        theme::BODY_STRONG,
                        t.text,
                        5.0,
                        explicit,
                        false,
                        t,
                    ))
                    .child(
                        text(hit_meta(s, item))
                            .font(theme::SMALL)
                            .color(t.text3)
                            .w_full()
                            .truncate(),
                    ),
            )
            .child_opt(play_btn);
        if selected {
            hit = hit.fill(active_fill);
        }
        hit = if disabled {
            hit.disabled(true).opacity(0.5)
        } else {
            hit.cursor(Cursor::Pointer)
                .focusable(true)
                .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| s.open_suggestion_tx(&saved, tx))
        };
        list = list.child(hit);
    }

    floating_search_card(list, t)
}

fn item_in_library(s: &Lyra, item: &Item) -> bool {
    match item {
        Item::Track(track) => s.track_in_library(track),
        Item::Album(album) => s.album_in_library(album),
        Item::Playlist(playlist) => s.playlist_in_library(playlist),
        Item::Artist(artist) => s
            .lib_artists
            .ready()
            .is_some_and(|list| list.iter().any(|entry| entry.id == artist.id)),
        Item::Station(_) => false,
    }
}

fn hit_meta(s: &Lyra, item: &Item) -> String {
    let kind = match item {
        Item::Track(track) if track.is_music_video => "Music Video",
        Item::Track(_) => "Song",
        Item::Album(_) => "Album",
        Item::Artist(_) => "Artist",
        Item::Playlist(_) => "Playlist",
        Item::Station(st) if st.is_live => "Live Radio",
        Item::Station(_) => "Station",
    };
    let subtitle = item.subtitle();
    let mut meta = if subtitle.is_empty() || subtitle.eq_ignore_ascii_case(kind) {
        kind.to_string()
    } else {
        format!("{kind} · {subtitle}")
    };
    if item_in_library(s, item) {
        meta.push_str(" · Library");
    }
    meta
}

fn genre_row(genres: &[Genre], t: Theme) -> El {
    let mut strip = row().key("genre-strip").gap(12.0).pb(8.0).pt(2.0);
    for (index, genre) in genres.iter().enumerate() {
        strip = strip.child(rise(genre_tile(genre, index, 168.0, 88.0, t), index.min(8)));
    }
    col()
        .key("genre-row")
        .w_full()
        .gap(10.0)
        .child(section_title("Genres", t))
        .child(kit::horizontal_strip("genre-scroll", strip, 20.0))
}

fn genre_grid(genres: &[Genre], w: f32, t: Theme) -> El {
    let gap = 14.0;
    let cols = if w > 880.0 {
        4.0
    } else if w >= 480.0 {
        3.0
    } else {
        2.0
    };
    let tile_w = ((w - gap * (cols - 1.0)) / cols).floor();
    let mut grid = row().key("genres").w_full().flex_wrap().gaps(gap, gap);
    for (index, genre) in genres.iter().enumerate() {
        grid = grid.child(rise(
            genre_tile(genre, index, tile_w, 104.0, t),
            index.min(10),
        ));
    }
    grid
}

fn genre_tile(genre: &Genre, index: usize, w: f32, h: f32, t: Theme) -> El {
    let id = genre.id.clone();
    el().key(format!("genre-{id}"))
        .w(w)
        .h(h)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(Color::srgb(TILES[index % TILES.len()]))
        .border(t.hair, t.art_border)
        .hover_scale(1.015)
        .press_scale(0.985)
        .motion(theme::SNAP)
        .role("button")
        .label(genre.name.as_str())
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.go(Page::Genre(id.clone())))
        .child(
            text(genre.name.as_str())
                .font(theme::H3)
                .color(Color::WHITE)
                .wrap()
                .pin(Some(14.0), None, Some(14.0), Some(12.0)),
        )
}

fn chart_shelf(s: &Lyra, shelf: &Shelf, width: f32, index: usize, t: Theme) -> El {
    pages::shelf_iter(
        s,
        &format!("shelf-{}", shelf.id),
        &shelf.title,
        shelf.items.iter().map(ItemRef::from),
        168.0,
        width,
        false,
        false,
        index,
        t,
    )
}

fn loading(key: &str, t: Theme) -> El {
    kit::loading_strip(key, t)
}

fn failed(key: &str, msg: &str, t: Theme) -> El {
    kit::failed_state(key, &icons::CLOSE, "Couldn't load this page", msg, false, t)
}
