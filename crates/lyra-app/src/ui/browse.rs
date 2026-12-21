//! New (charts + genres) and a genre page. Search's empty state uses the same tiles.
//!
//! Tiles are flat storefront colours. No glow, no gradient blobs.

use lyra_core::{Genre, Item, Shelf};
use rune::{Color, El, col, el, row, text};

use crate::app::{Load, Lyra, Page};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ItemRef, Tint, artwork, ic, rise, section_title};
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

fn visible_suggestion_terms(s: &Lyra) -> Vec<&str> {
    let current = s.query.text.trim();
    s.suggestions
        .terms
        .iter()
        .map(String::as_str)
        .filter(|term| !term.trim().eq_ignore_ascii_case(current))
        .take(6)
        .collect()
}

/// True when there is at least one non-redundant suggestion term or top hit to display.
pub fn has_visible_suggestions(s: &Lyra) -> bool {
    !visible_suggestion_terms(s).is_empty() || !s.suggestions.top.is_empty()
}

fn floating_search_card(list: El, t: Theme) -> El {
    let mut panel = kit::glass(list.clip_rounded(10.0), 10.0, Tint::Panel, t);
    if !t.glass.solid {
        panel = panel.fill(t.glass.bar.alpha((t.glass.bar.a + 0.08).min(0.96)));
    }
    panel
}

/// Terms and top results under the search field, rendered as a floating overlay.
pub fn suggestion_panel(s: &Lyra, t: Theme) -> El {
    let terms = visible_suggestion_terms(s);
    let mut list = col().key("suggestions").w_full().max_w(540.0);
    let split = !terms.is_empty() && !s.suggestions.top.is_empty();
    for (index, term) in terms.into_iter().enumerate() {
        let query = term.to_string();
        let is_recent = s
            .recent_searches
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(term));
        let icon = if is_recent {
            &icons::CLOCK
        } else {
            &icons::SEARCH
        };
        list = list.child(
            row()
                .key(format!("sug-term-{index}"))
                .w_full()
                .h(36.0)
                .px(12.0)
                .gap(8.0)
                .center_y()
                .hover(t.glass.hover)
                .role("button")
                .label(term)
                .focusable(true)
                .on_press(move |s: &mut Lyra| s.pick_suggestion(&query))
                .child(ic(icon, 13.0, t.text3))
                .child(
                    text(term)
                        .font(theme::BODY)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .shrink(),
                ),
        );
    }
    if split {
        list = list.child(el().key("sug-rule").w_full().h(1.0).fill(t.sep));
    }
    for (index, item) in s.suggestions.top.iter().take(5).enumerate() {
        let saved = item.clone();
        let radius = if matches!(item, Item::Artist(_)) {
            16.0
        } else {
            4.0
        };
        let hit = row()
            .key(format!("sug-hit-{index}"))
            .w_full()
            .h(48.0)
            .px(10.0)
            .gap(10.0)
            .center_y()
            .hover(t.glass.hover)
            .child(artwork(s, item.artwork(), 32.0, 32.0, radius, t))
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
                    .child(
                        text(hit_meta(s, item))
                            .font(theme::SMALL)
                            .color(t.text3)
                            .truncate(),
                    ),
            );
        list = list.child(ItemRef::from(item).action(hit, move |s| s.open_suggestion(&saved)));
    }
    floating_search_card(list, t)
}

/// Recent searches dropdown shown when the search field is focused and empty.
pub fn recent_searches_panel(s: &Lyra, t: Theme) -> El {
    let mut list = col()
        .key("recent-suggestions")
        .w_full()
        .max_w(540.0)
        .child(
            row()
                .key("recent-suggestions-head")
                .w_full()
                .h(36.0)
                .pl(12.0)
                .pr(8.0)
                .center_y()
                .child(
                    text("Recent searches")
                        .font(theme::SMALL_STRONG)
                        .color(t.text2)
                        .grow(1.0),
                )
                .child(
                    row()
                        .key("recent-suggestions-clear")
                        .h(24.0)
                        .px(8.0)
                        .center()
                        .radius(6.0)
                        .hover(t.glass.hover)
                        .press(t.press)
                        .motion(theme::SNAP)
                        .role("button")
                        .label("Clear recent searches")
                        .focusable(true)
                        .cursor(rune::Cursor::Pointer)
                        .on_press(|s: &mut Lyra| s.clear_recent_searches())
                        .child(kit::label("Clear", theme::SMALL_STRONG, t.accent_text)),
                ),
        )
        .child(el().key("recent-sug-rule").w_full().h(1.0).fill(t.sep));
    for (index, term) in s
        .recent_searches
        .iter()
        .take(crate::recommend::RECENT_SEARCH_LIMIT)
        .enumerate()
    {
        let query = term.clone();
        let remove_q = term.clone();
        list = list.child(
            row()
                .key(format!("recent-sug-{index}"))
                .w_full()
                .h(36.0)
                .pl(12.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .hover(t.glass.hover)
                .hover_group()
                .role("button")
                .label(term.as_str())
                .focusable(true)
                .on_press(move |s: &mut Lyra| s.pick_suggestion(&query))
                .child(ic(&icons::CLOCK, 13.0, t.text3))
                .child(
                    text(term.as_str())
                        .font(theme::BODY)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .shrink(),
                )
                .child(
                    el().key(format!("recent-sug-remove-{index}"))
                        .size(22.0, 22.0)
                        .radius(11.0)
                        .center()
                        .group_opacity(0.35, 1.0)
                        .hover(t.press)
                        .role("button")
                        .label(format!("Remove {term} from recent searches"))
                        .on_press(move |s: &mut Lyra| s.remove_recent_search(&remove_q))
                        .child(ic(&icons::CLOSE, 10.0, t.text2)),
                ),
        );
    }
    floating_search_card(list, t)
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
        Item::Station(s) if s.is_live => "Live Radio",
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

fn loading(key: &str, t: Theme) -> El {
    kit::loading_strip(key, t)
}

fn failed(key: &str, msg: &str, t: Theme) -> El {
    kit::failed_state(key, &icons::CLOSE, "Couldn't load this page", msg, false, t)
}
