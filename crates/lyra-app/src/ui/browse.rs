//! New (charts + genres) and a genre page. Search's empty state uses the same tiles.
//!
//! Tiles are flat storefront colours. No glow, no gradient blobs.

use lyra_core::{Genre, Item, Shelf};
use rune::{Color, El, col, el, row, text};

use crate::app::{Load, Lyra, Page};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, artwork, ic, item_card, rise, section_title};
use crate::ui::pages::page_header;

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
            column = column.child(kit::empty_state(
                "browse-empty",
                &icons::STAR,
                "Nothing to browse yet",
                "Charts and genres will show here when Apple Music has them for your storefront.",
                t,
            ));
        }
        Load::Ready(page) => {
            if !page.genres.is_empty() {
                column = column.child(genre_row(&page.genres, t));
            }
            for (index, shelf) in page.charts.iter().enumerate() {
                column = column.child(chart_shelf(s, shelf, 168.0, w, index, t));
            }
        }
        Load::Failed(msg) => column = column.child(failed("browse-failed", msg, t)),
        _ => column = column.child(loading("browse-loading", t)),
    }
    column
}

pub fn genre_page(s: &Lyra, id: &str, w: f32, t: Theme) -> El {
    let mut column = col().key("genre-page").w_full().gap(28.0);
    match s.genre_pages.get(id) {
        Some(Load::Ready(detail)) => {
            let subtitle = detail.genre.parent_name.as_deref();
            column = column.child(page_header(&detail.genre.name, subtitle, t));
            if detail.shelves.is_empty() {
                column = column.child(kit::empty_state(
                    "genre-empty",
                    &icons::STAR,
                    "No charts in this genre",
                    "Apple Music didn't return songs, albums, or playlists for it.",
                    t,
                ));
            }
            for (index, shelf) in detail.shelves.iter().enumerate() {
                column = column.child(chart_shelf(s, shelf, 168.0, w, index, t));
            }
        }
        Some(Load::Failed(msg)) => {
            column =
                column
                    .child(page_header("Genre", None, t))
                    .child(failed("genre-failed", msg, t));
        }
        _ => {
            column = column
                .child(page_header("Genre", None, t))
                .child(loading("genre-loading", t));
        }
    }
    column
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

/// Terms and top results under the search field, before a full search lands.
pub fn suggestion_panel(s: &Lyra, t: Theme) -> El {
    let mut list = col()
        .key("suggestions")
        .w_full()
        .max_w(540.0)
        .radius(10.0)
        .fill(t.surface)
        .border(t.hair, t.sep)
        .clip_rounded(10.0)
        .shadow(4.0, 18.0, t.shadow_soft);
    let terms = s.suggestions.terms.iter().take(6);
    let hits = s.suggestions.top.iter().take(5);
    let split = !s.suggestions.terms.is_empty() && !s.suggestions.top.is_empty();
    for (index, term) in terms.enumerate() {
        list = list.child(term_row(term, index, t));
    }
    if split {
        list = list.child(el().key("sug-rule").w_full().h(1.0).fill(t.sep));
    }
    for (index, item) in hits.enumerate() {
        list = list.child(hit_row(s, item, index, t));
    }
    list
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
        .child(
            el().key("genre-scroll")
                .w_full()
                .scroll_x()
                .scroll_edge_fade(20.0)
                .child(strip),
        )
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
    let name = genre.name.clone();
    let key = format!("genre-{id}");
    el().key(key)
        .w(w)
        .h(h)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(tile_color(index))
        .border(t.hair, t.art_border)
        .hover_scale(1.015)
        .press_scale(0.985)
        .motion(theme::SNAP)
        .role("button")
        .label(name.as_str())
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.go(Page::Genre(id.clone())))
        .child(
            text(name.as_str())
                .font(theme::H3)
                .color(Color::WHITE)
                .wrap()
                .pin(Some(14.0), None, Some(14.0), Some(12.0)),
        )
}

fn tile_color(index: usize) -> Color {
    Color::srgb(TILES[index % TILES.len()])
}

fn chart_shelf(s: &Lyra, shelf: &Shelf, card: f32, width: f32, index: usize, t: Theme) -> El {
    let card = if width < 460.0 {
        card.min(((width - 18.0) / 2.2).max(132.0))
    } else {
        card
    };
    let mut strip = row().key("strip").gap(18.0).pb(8.0).pt(4.0).pr(8.0);
    for item in &shelf.items {
        strip = strip.child(item_card(s, item, &shelf.id, card, None, t));
    }
    rise(
        col()
            .key(format!("shelf-{}", shelf.id))
            .w_full()
            .gap(10.0)
            .child(section_title(&shelf.title, t))
            .child(
                el().key("strip-scroll")
                    .w_full()
                    .scroll_x()
                    .scroll_edge_fade(20.0)
                    .child(strip),
            ),
        index,
    )
}

fn term_row(term: &str, index: usize, t: Theme) -> El {
    let query = term.to_string();
    row()
        .key(format!("sug-term-{index}"))
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .hover(t.hover)
        .role("button")
        .label(term)
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.pick_suggestion(&query))
        .child(ic(&icons::SEARCH, 13.0, t.text3))
        .child(
            text(term)
                .font(theme::BODY)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .shrink(),
        )
}

fn hit_row(s: &Lyra, item: &Item, index: usize, t: Theme) -> El {
    let saved = item.clone();
    let side = 32.0;
    let radius = if matches!(item, Item::Artist(_)) {
        side / 2.0
    } else {
        4.0
    };
    let meta = hit_meta(item);
    let hit = row()
        .key(format!("sug-hit-{index}"))
        .w_full()
        .h(48.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .hover(t.hover)
        .child(artwork(s, item.artwork(), side, side, radius, t))
        .child(
            col()
                .gap(1.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(item.title())
                        .font(theme::BODY_STRONG)
                        .color(t.text)
                        .truncate(),
                )
                .child(text(meta).font(theme::SMALL).color(t.text3).truncate()),
        );
    kit::ItemRef::from(item).action(hit, move |s| s.open_suggestion(&saved))
}

fn hit_meta(item: &Item) -> String {
    let kind = match item {
        Item::Track(track) if track.is_music_video => "Music Video",
        Item::Track(_) => "Song",
        Item::Album(_) => "Album",
        Item::Artist(_) => "Artist",
        Item::Playlist(_) => "Playlist",
        Item::Station(s) if s.is_live => "Live Radio",
        Item::Station(_) => "Station",
    };
    let subtitle = item.subtitle();
    if subtitle.is_empty() || subtitle.eq_ignore_ascii_case(kind) {
        kind.to_string()
    } else {
        format!("{kind} · {subtitle}")
    }
}

fn loading(key: &str, t: Theme) -> El {
    col()
        .key(key)
        .w_full()
        .gap(18.0)
        .pt(8.0)
        .child(kit::skeleton("sk-title", 180.0, 22.0, 6.0, t))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(kit::skeleton("sk-1", 160.0, 88.0, 8.0, t))
                .child(kit::skeleton("sk-2", 160.0, 88.0, 8.0, t))
                .child(kit::skeleton("sk-3", 160.0, 88.0, 8.0, t)),
        )
}

fn failed(key: &str, msg: &str, t: Theme) -> El {
    kit::empty_state(
        key,
        &icons::CLOSE,
        "Couldn't load this page",
        &format!("{msg}. Check your connection and try again."),
        t,
    )
}
