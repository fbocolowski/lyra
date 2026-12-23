//! Content pages inside the main column: Home, New, Search, Library, Album, Playlist, Artist, Settings.

use std::borrow::Cow;
use std::f32::consts::PI;
use std::rc::Rc;
use std::sync::Arc;

use lyra_core::{Album, Availability, Item, Track};
use rune::{
    Align, Color, Cursor, El, GrowthSpec, ScrollSpec, Side, Transition, VirtualFill, col, el, row,
    text,
};

use crate::app::{Load, Lyra, Page};
use crate::icons;
use crate::queue::Start;
use crate::search::{LibraryHit, SearchFilter, SearchScope, results_empty};
use crate::smart_playlist::SmartPlaylist;
use crate::sort::PlaylistSort;
use crate::theme::{self, Theme, fmt_time, fmt_total, parse_hex};
use crate::ui::artist;
use crate::ui::browse;
use crate::ui::kit::{
    self, ChildOpt, ItemRef, accent_btn, artwork, ic, icon_btn, item_card_ref, pin_fill, rise,
    section_title,
};
use crate::ui::menu::{self, MenuTarget};
use crate::ui::{BOTTOM_CLEAR, INSET, TOP};

const PAD: f32 = 32.0;

fn page_pad(avail_w: f32) -> f32 {
    if avail_w < 700.0 { 20.0 } else { PAD }
}

/// Content width and the right inset. An open inspector reserves its own width so the
/// hero's title and Play button are not laid out underneath it.
fn column_box(avail_w: f32, pad: f32, panel_w: f32) -> (f32, f32) {
    let trail = if panel_w > 0.0 {
        (panel_w + INSET + 16.0).max(pad)
    } else {
        pad
    };
    ((avail_w - pad - trail).max(200.0), trail)
}

/// Current page in the main column, crossfading gently on navigation.
/// `own_frame`: Rune drew its own window frame (Settings offers the choice from it).
pub fn page(
    s: &Lyra,
    avail_w: f32,
    lead: f32,
    sidebar_docked: bool,
    panel_w: f32,
    own_frame: bool,
    t: Theme,
) -> El {
    let pad = page_pad(avail_w);
    let (w, trail) = column_box(avail_w, pad, panel_w);
    let body = match &s.page {
        Page::Home => home(s, w, t),
        Page::Browse => browse::new_page(s, w, t),
        Page::Radio => super::radio::page(s, w, t),
        Page::Search => search(s, w, sidebar_docked, t),
        Page::Genre(id) => browse::genre_page(s, id, w, t),
        Page::Library(tab) => super::library::page(s, *tab, w, t),
        Page::Album(id) => return keyed(s, album_page(s, id, lead, pad, trail, w, t)),
        Page::Playlist(id) => return keyed(s, playlist_page(s, id, lead, pad, trail, w, t)),
        Page::SmartPlaylist(id) => super::smart_playlist::page(s, id, w, t),
        Page::Artist(id) => return keyed(s, artist::page(s, id, lead, pad, trail, w, t)),
        Page::Settings => super::settings::page(s, w, own_frame, t),
    };
    keyed(s, scroller(s, body, lead, pad, trail))
}

fn keyed(s: &Lyra, e: El) -> El {
    pin_fill(el().key(format!("page-{}", s.page.key())))
        .motion(theme::GLIDE)
        .transition(Transition::offset(0.0, 8.0).combined(Transition::opacity()))
        .transition_motion(theme::GLIDE, rune::Spring::new(0.16, 0.0))
        .child(e)
}

fn scroller(s: &Lyra, content: El, lead: f32, pad: f32, trail: f32) -> El {
    let instant_reflow = matches!(
        s.page,
        Page::Library(crate::app::LibTab::Songs) | Page::SmartPlaylist(_)
    );
    let mut body = col()
        .key("scroll-body")
        .w_full()
        .pl(lead + pad)
        .pr(trail)
        .pt(TOP + 8.0)
        .pb(BOTTOM_CLEAR);
    if instant_reflow {
        body = body.motion(rune::Spring::NONE);
    }
    col()
        .key("scroll")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .chain_scroll_offset(super::caption::follow_scroll(s))
        .child(body.child(content))
}

pub(super) fn page_header(title: &str, subtitle: Option<&str>, t: Theme) -> El {
    kit::page_header(title, subtitle, t)
}

pub(super) fn loading(key: &str, t: Theme) -> El {
    kit::loading_cards(key, t)
}

pub(crate) fn failed(key: &str, msg: &str, t: Theme) -> El {
    kit::failed_state(key, &icons::CLOSE, "Couldn't load this page", msg, true, t)
}

/// Horizontal scrolling shelf of square album/playlist cards.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shelf(
    s: &Lyra,
    key: &str,
    title: &str,
    items: &[Item],
    card: f32,
    width: f32,
    feature_first_album: bool,
    i: usize,
    t: Theme,
) -> El {
    shelf_iter(
        s,
        key,
        title,
        items.iter().map(ItemRef::from),
        card,
        width,
        feature_first_album,
        true,
        i,
        t,
    )
}

/// Zero-allocation shelf builder accepting any exact-size iterator of [`ItemRef`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn shelf_iter<'a, I>(
    s: &Lyra,
    key: &str,
    title: &str,
    items: I,
    card: f32,
    width: f32,
    feature_first_album: bool,
    expandable: bool,
    i: usize,
    t: Theme,
) -> El
where
    I: IntoIterator<Item = ItemRef<'a>>,
    I::IntoIter: ExactSizeIterator,
{
    let iter = items.into_iter();
    let count = iter.len();
    let card = if width < 460.0 {
        card.min(((width - 18.0) / 2.2).max(132.0))
    } else {
        card
    };
    let expanded = expandable && s.expanded_shelf.as_deref() == Some(key);
    let mut hdr = row().w_full().min_w(0.0).center_y().gap(8.0).child(
        section_title(title, t)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if expandable && count as f32 * (card + 18.0) > width + 18.0 {
        let id = key.to_owned();
        let label = if expanded { "Show Less" } else { "See All" };
        hdr = hdr.child(
            row()
                .key("expand")
                .gap(3.0)
                .center_y()
                .px(6.0)
                .py(3.0)
                .radius(5.0)
                .hover(t.hover)
                .press(t.press)
                .role("button")
                .label(label)
                .focusable(true)
                .on_press(move |s: &mut Lyra| s.expanded_shelf = (!expanded).then(|| id.clone()))
                .child(text(label).font(theme::SMALL).color(t.text2))
                .child(ic(&icons::CHEVRON_RIGHT, 12.0, t.text3)),
        );
    }
    let body = if expanded {
        grid_iter(s, "expanded-grid", iter, width, t)
    } else {
        let mut strip = row()
            .key("strip")
            .gap(18.0)
            .pb(8.0)
            .pt(4.0)
            .pr(if expandable { PAD } else { 8.0 });
        let mut featured_used = false;
        for it in iter {
            let key_override = if feature_first_album && !featured_used && it.is_album() {
                featured_used = true;
                Some("featured")
            } else {
                None
            };
            strip = strip.child(item_card_ref(s, it, key, card, key_override, t));
        }
        kit::horizontal_strip("strip-scroll", strip, 20.0)
    };
    rise(col().key(key).w_full().gap(10.0).child(hdr).child(body), i)
}

/// Standard expandable horizontal shelf (`card` width, non-featured).
#[allow(clippy::too_many_arguments)]
pub(crate) fn shelf_row<'a, I>(
    s: &Lyra,
    key: &str,
    title: &str,
    items: I,
    card: f32,
    width: f32,
    i: usize,
    t: Theme,
) -> El
where
    I: IntoIterator<Item = ItemRef<'a>>,
    I::IntoIter: ExactSizeIterator,
{
    shelf_iter(s, key, title, items, card, width, false, true, i, t)
}

pub(super) fn grid_iter<'a>(
    s: &Lyra,
    key: &str,
    items: impl IntoIterator<Item = ItemRef<'a>>,
    w: f32,
    t: Theme,
) -> El {
    let (_, card, gap) = kit::grid_metrics(w, 18.0, 210.0);
    let mut g = row().key(key).w_full().flex_wrap().gaps(24.0, gap);
    for (i, it) in items.into_iter().enumerate() {
        g = g.child(rise(item_card_ref(s, it, key, card, None, t), i.min(10)));
    }
    g
}

/// Virtualized 2D card grid for large library collections (only visible rows mount).
pub(super) fn virtual_card_grid(
    key: &'static str,
    count: usize,
    w: f32,
    version: impl std::hash::Hash,
    t: Theme,
    item_at: impl for<'a> Fn(&'a Lyra, usize) -> Option<ItemRef<'a>> + Clone + 'static,
) -> El {
    let (cols, card, gap) = kit::grid_metrics(w, 18.0, 210.0);
    let item_for_key = item_at.clone();
    col()
        .key(key)
        .w_full()
        .gaps(24.0, gap)
        .virtual_grid(
            count,
            (card, card + 46.0),
            move |s: &Lyra, i| match item_for_key(s, i) {
                Some(it) => Cow::Owned(format!("card-{key}-{}-{i}", it.id())),
                None => Cow::Owned(format!("card-{key}-missing-{i}")),
            },
            move |s: &Lyra, i| match item_at(s, i) {
                Some(it) => item_card_ref(s, it, key, card, None, t),
                None => el(),
            },
        )
        .virtual_grid_cols(cols)
        .virtual_rows_version(version)
        .virtual_overscan(1.0, 0.5)
        .virtual_fill(VirtualFill::Lazy)
}

// ── Home ─────────────────────────────────────────────────────────────────────

fn home(s: &Lyra, w: f32, t: Theme) -> El {
    let mut c = col()
        .key("home")
        .w_full()
        .gap(28.0)
        .child(page_header("Home", None, t));
    match &s.home {
        Load::Ready(shelves) if shelves.is_empty() => {
            let msg = if s.settings.creds.signed_in() {
                "Listen to a few albums or playlists and recommendations will appear here."
            } else {
                "Sign in to Apple Music in Settings to see recommendations."
            };
            c.child(kit::empty_state(
                "home-empty",
                &icons::HOME,
                "Nothing on Home yet",
                msg,
                t,
            ))
        }
        Load::Ready(shelves) => {
            let mut featured_assigned = false;
            for (i, sh) in shelves.iter().enumerate() {
                let feature_here =
                    !featured_assigned && sh.items.iter().any(|it| matches!(it, Item::Album(_)));
                featured_assigned |= feature_here;
                c = c.child(shelf(
                    s,
                    &format!("shelf-{}", sh.id),
                    &sh.title,
                    &sh.items,
                    176.0,
                    w,
                    feature_here,
                    i,
                    t,
                ));
            }
            c
        }
        Load::Failed(e) => c.child(failed("home-failed", e, t)),
        _ => c.child(loading("home-loading", t)),
    }
}

// ── Search ───────────────────────────────────────────────────────────────────

fn search_scope_toggle(scope: SearchScope, t: Theme) -> El {
    let seg_h = kit::TOOLBAR_H - kit::TOOLBAR_SEG_INSET * 2.0;
    let active_fill = if t.dark {
        Color::WHITE.alpha(0.12)
    } else {
        t.bg
    };
    let seg = |key: &'static str, target: SearchScope| {
        let active = scope == target;
        let mut btn = row()
            .key(key)
            .h(seg_h)
            .px(12.0)
            .center()
            .radius(kit::TOOLBAR_SEG_R)
            .continuous_corners()
            .role("tab")
            .label(target.label())
            .checked(active)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover(if active { Color::TRANSPARENT } else { t.hover })
            .press(t.press)
            .motion(theme::SNAP)
            .on_press(move |s: &mut Lyra| s.set_search_scope(target))
            .child(kit::label(
                target.label(),
                if active {
                    theme::SMALL_STRONG
                } else {
                    theme::SMALL
                },
                if active { t.text } else { t.text2 },
            ));
        if active {
            btn = btn.fill(active_fill).shadow(0.5, 2.0, t.shadow_soft);
        }
        btn
    };
    row()
        .key("search-scope")
        .h(kit::TOOLBAR_H)
        .padding(kit::TOOLBAR_SEG_INSET)
        .gap(2.0)
        .center_y()
        .radius(kit::TOOLBAR_R)
        .continuous_corners()
        .fill(t.surface_alt)
        .border(t.hair, t.sep)
        .role("tablist")
        .label("Search scope")
        .child(seg("search-scope-apple", SearchScope::AppleMusic))
        .child(seg("search-scope-library", SearchScope::Library))
}

fn search_filter_pills(
    active: SearchFilter,
    r: &lyra_core::SearchResults,
    smart_count: usize,
    t: Theme,
) -> El {
    let mut tabs: Vec<(&'static str, SearchFilter, Option<usize>)> =
        vec![("search-filter-all", SearchFilter::All, None)];
    if !r.songs.is_empty() {
        tabs.push((
            "search-filter-songs",
            SearchFilter::Songs,
            Some(r.songs.len()),
        ));
    }
    if !r.albums.is_empty() {
        tabs.push((
            "search-filter-albums",
            SearchFilter::Albums,
            Some(r.albums.len()),
        ));
    }
    if !r.artists.is_empty() {
        tabs.push((
            "search-filter-artists",
            SearchFilter::Artists,
            Some(r.artists.len()),
        ));
    }
    let pl_total = r.playlists.len() + smart_count;
    if pl_total > 0 {
        tabs.push((
            "search-filter-playlists",
            SearchFilter::Playlists,
            Some(pl_total),
        ));
    }
    if !r.stations.is_empty() {
        tabs.push((
            "search-filter-stations",
            SearchFilter::Stations,
            Some(r.stations.len()),
        ));
    }
    let mut bar = row()
        .key("search-filters")
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .role("tablist")
        .label("Filter search results");
    for (key, filter, count) in tabs {
        let on = active == filter;
        let title = match count {
            Some(n) => format!("{} ({n})", filter.label()),
            None => filter.label().to_string(),
        };
        let fill = if on { t.accent } else { t.surface };
        let ink = if on { Color::WHITE } else { t.text2 };
        let mut pill = row()
            .key(key)
            .h(30.0)
            .px(12.0)
            .center()
            .radius(15.0)
            .fill(fill)
            .role("tab")
            .label(filter.label())
            .checked(on)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover(if on {
                Color::WHITE.alpha(0.10)
            } else {
                t.hover
            })
            .press(if on {
                Color::BLACK.alpha(0.12)
            } else {
                t.press
            })
            .press_scale(0.97)
            .motion(theme::SNAP)
            .on_press(move |s: &mut Lyra| s.set_search_filter(filter))
            .child(kit::label(
                title,
                if on {
                    theme::SMALL_STRONG
                } else {
                    theme::SMALL
                },
                ink,
            ));
        if !on {
            pill = pill.border(t.hair, t.sep);
        }
        bar = bar.child(pill);
    }
    bar
}

fn search(s: &Lyra, w: f32, sidebar_docked: bool, t: Theme) -> El {
    let query = s.query.text.trim();
    let field = (!sidebar_docked).then(|| {
        let focused = s.search_focused;
        let input = kit::search_input(
            "search-input",
            &s.query,
            theme::BODY,
            "Search",
            "Artists, songs, albums and lyrics",
            t.text3,
            t,
            |s: &mut Lyra| &mut s.query,
        )
        .on_input_change(|s: &mut Lyra, _tx: &mut rune::Tx| s.on_query_changed())
        .on_submit(|s: &mut Lyra, tx: &mut rune::Tx| {
            s.search_now(true);
            tx.blur();
        })
        .on_focus_change(|s: &mut Lyra, f: bool, _tx: &mut rune::Tx| {
            s.on_search_focus_change(f);
        });
        let ghost = s.inline_completion_suffix();
        let wrapped_input =
            kit::ghost_input(input, &s.query.text, ghost.as_deref(), theme::BODY, t);
        let clear = (!query.is_empty()).then(|| {
            icon_btn(
                "clear-search",
                &icons::CLOSE,
                12.0,
                t.text3,
                "Clear search",
                t,
            )
            .preserve_focus_on_press(true)
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| {
                s.clear_search_query();
                s.on_search_focus_change(true);
                tx.focus("search-input", false);
            })
        });
        kit::search_box(
            "search-field",
            38.0,
            12.0,
            9.0,
            8.0,
            t.surface,
            (
                if focused { 1.5 } else { t.hair },
                if focused { t.accent } else { t.sep },
            ),
            15.0,
            t.text3,
            wrapped_input,
            clear,
        )
        .on_key_preview(|s: &mut Lyra, e, tx| s.on_search_input_key(e, tx))
        .max_w(540.0)
        .motion(theme::SNAP)
    });

    let title_row = row()
        .key("search-title-row")
        .w_full()
        .flex_wrap()
        .gap(12.0)
        .center_y()
        .justify_between()
        .child(
            text("Search")
                .font(theme::PAGE_TITLE)
                .color(t.text)
                .grow(1.0)
                .shrink()
                .min_w(140.0),
        )
        .child(search_scope_toggle(s.search_scope, t));

    let head = col()
        .key("search-head")
        .w_full()
        .gap(14.0)
        .child(title_row)
        .child_opt(field);

    let mut c = col().key("search").w_full().gap(24.0).child(head);
    if query.is_empty() {
        c = c.child_opt((!s.recent_searches.is_empty()).then(|| recent_searches(s, t)));
        return match s.search_scope {
            SearchScope::AppleMusic => c.child(browse::categories(s, w, t)),
            SearchScope::Library => {
                let songs = s.lib_songs.ready().map_or(0, Vec::len);
                let albums = s.lib_albums.ready().map_or(0, Vec::len);
                let playlists =
                    s.lib_playlists.ready().map_or(0, Vec::len) + s.smart_playlists.len();
                let summary = if songs + albums + playlists > 0 {
                    format!(
                        "Type to search instantly across {songs} songs, {albums} albums, and {playlists} playlists — works offline too."
                    )
                } else {
                    "Type to search your library songs, albums, artists, and playlists.".into()
                };
                c.child(kit::empty_state(
                    "library-search-idle",
                    &icons::SEARCH,
                    "Search Your Library",
                    &summary,
                    t,
                ))
            }
        };
    }

    if s.search_scope == SearchScope::Library {
        let lib = s.library_search_results(query);
        if lib.is_empty() {
            let mut empty = col()
                .key("no-lib-results")
                .w_full()
                .gap(14.0)
                .child(kit::empty_state(
                    "no-results",
                    &icons::SEARCH,
                    "No matches in Your Library",
                    &format!("Nothing in your library matched \u{201c}{query}\u{201d}."),
                    t,
                ));
            if !s.offline_mode {
                empty = empty.child(
                    row().w_full().justify_center().child(
                        kit::secondary_btn(
                            "search-switch-apple",
                            Some(&icons::SEARCH),
                            "Search Apple Music instead",
                            t,
                        )
                        .on_press(|s: &mut Lyra| s.set_search_scope(SearchScope::AppleMusic)),
                    ),
                );
            }
            return c.child(empty);
        }
        return search_results_body(c, s, &lib.results, &lib.smart_playlists, &[], w, t);
    }

    match &s.results {
        Load::Ready(r) => {
            let lib_hits = s.library_quick_hits(query);
            if results_empty(r) && lib_hits.is_empty() {
                return c.child(kit::empty_state(
                    "no-results",
                    &icons::SEARCH,
                    "No results",
                    &format!(
                        "Nothing matched \u{201c}{query}\u{201d}. Try a different artist, album or song name."
                    ),
                    t,
                ));
            }
            search_results_body(c, s, r, &[], &lib_hits, w, t)
        }
        Load::Failed(e) => {
            let mut block = col()
                .w_full()
                .gap(14.0)
                .child(failed("search-failed", e, t));
            if s.offline_mode {
                block = block.child(
                    row().w_full().justify_center().child(
                        accent_btn(
                            "search-offline-library",
                            Some(&icons::SEARCH),
                            "Search Your Library",
                            t,
                        )
                        .on_press(|s: &mut Lyra| s.set_search_scope(SearchScope::Library)),
                    ),
                );
            }
            c.child(block)
        }
        Load::Loading => c.child(loading("search-loading", t)),
        Load::Idle => c,
    }
}

fn search_results_body(
    mut c: El,
    s: &Lyra,
    r: &lyra_core::SearchResults,
    smart_playlists: &[SmartPlaylist],
    lib_hits: &[LibraryHit],
    w: f32,
    t: Theme,
) -> El {
    let filter = match s.search_filter {
        SearchFilter::Songs if r.songs.is_empty() => SearchFilter::All,
        SearchFilter::Albums if r.albums.is_empty() => SearchFilter::All,
        SearchFilter::Artists if r.artists.is_empty() => SearchFilter::All,
        SearchFilter::Playlists if r.playlists.is_empty() && smart_playlists.is_empty() => {
            SearchFilter::All
        }
        SearchFilter::Stations if r.stations.is_empty() => SearchFilter::All,
        other => other,
    };

    c = c.child(search_filter_pills(filter, r, smart_playlists.len(), t));

    match filter {
        SearchFilter::All => {
            let mut idx = 1;
            if !r.top.is_empty() || !r.songs.is_empty() {
                c = c.child(rise(top_results(s, &r.top, &r.songs, w, t), idx));
                idx += 1;
            }
            let companions = top_companions(&r.top);
            if !companions.is_empty() {
                c = c.child(rise(top_companions_row(s, &companions, w, t), idx));
                idx += 1;
            }
            if !lib_hits.is_empty() {
                c = c.child(rise(library_hits_shelf(s, lib_hits, idx, t), idx));
                idx += 1;
            }
            if !smart_playlists.is_empty() {
                c = c.child(rise(smart_playlist_shelf(smart_playlists, t), idx));
                idx += 1;
            }
            if !r.albums.is_empty() {
                c = c.child(shelf_row(
                    s,
                    "res-albums",
                    "Albums",
                    r.albums.iter().map(ItemRef::Album),
                    168.0,
                    w,
                    idx,
                    t,
                ));
                idx += 1;
            }
            if !r.artists.is_empty() {
                c = c.child(shelf_row(
                    s,
                    "res-artists",
                    "Artists",
                    r.artists.iter().map(ItemRef::Artist),
                    152.0,
                    w,
                    idx,
                    t,
                ));
                idx += 1;
            }
            if !r.playlists.is_empty() {
                c = c.child(shelf_row(
                    s,
                    "res-playlists",
                    "Playlists",
                    r.playlists.iter().map(ItemRef::Playlist),
                    168.0,
                    w,
                    idx,
                    t,
                ));
                idx += 1;
            }
            if !r.stations.is_empty() {
                c = c.child(shelf_row(
                    s,
                    "res-stations",
                    "Stations",
                    r.stations.iter().map(ItemRef::Station),
                    168.0,
                    w,
                    idx,
                    t,
                ));
            }
            c
        }
        SearchFilter::Songs => {
            let album_w = album_col_width(w);
            let mut list = col()
                .key("search-all-songs")
                .w_full()
                .gap(0.0)
                .child(section_title(&format!("Songs ({})", r.songs.len()), t).pb(10.0));
            for (i, tr) in r.songs.iter().enumerate() {
                let selected = tr.clone();
                list = list.child(song_row(
                    s,
                    tr,
                    i,
                    true,
                    album_w,
                    false,
                    None,
                    t,
                    move |s: &mut Lyra| s.play_tracks(vec![selected.clone()], Start::Track(0)),
                ));
            }
            c.child(list)
        }
        SearchFilter::Albums => c.child(
            col()
                .key("search-all-albums")
                .w_full()
                .gap(12.0)
                .child(section_title(&format!("Albums ({})", r.albums.len()), t))
                .child(grid_iter(
                    s,
                    "grid-res-albums",
                    r.albums.iter().map(ItemRef::Album),
                    w,
                    t,
                )),
        ),
        SearchFilter::Artists => c.child(
            col()
                .key("search-all-artists")
                .w_full()
                .gap(12.0)
                .child(section_title(&format!("Artists ({})", r.artists.len()), t))
                .child(grid_iter(
                    s,
                    "grid-res-artists",
                    r.artists.iter().map(ItemRef::Artist),
                    w,
                    t,
                )),
        ),
        SearchFilter::Playlists => {
            let mut section = col().key("search-all-playlists").w_full().gap(20.0);
            if !smart_playlists.is_empty() {
                section = section.child(smart_playlist_shelf(smart_playlists, t));
            }
            if !r.playlists.is_empty() {
                section = section.child(
                    col()
                        .w_full()
                        .gap(12.0)
                        .child(section_title(
                            &format!("Playlists ({})", r.playlists.len()),
                            t,
                        ))
                        .child(grid_iter(
                            s,
                            "grid-res-playlists",
                            r.playlists.iter().map(ItemRef::Playlist),
                            w,
                            t,
                        )),
                );
            }
            c.child(section)
        }
        SearchFilter::Stations => c.child(
            col()
                .key("search-all-stations")
                .w_full()
                .gap(12.0)
                .child(section_title(
                    &format!("Stations ({})", r.stations.len()),
                    t,
                ))
                .child(grid_iter(
                    s,
                    "grid-res-stations",
                    r.stations.iter().map(ItemRef::Station),
                    w,
                    t,
                )),
        ),
    }
}

/// Up to 3 complementary Artist/Album/Playlist/Station items from `top[1..]` so a song-led search
/// (like "nights") still keeps the Artist and Album one click away without scrolling.
fn top_companions(top: &[Item]) -> Vec<&Item> {
    let Some(first) = top.first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen_kinds: Vec<std::mem::Discriminant<Item>> = Vec::new();
    for item in top.iter().skip(1).take(8) {
        if matches!(item, Item::Track(_)) {
            continue;
        }
        if item.id() == first.id() && std::mem::discriminant(item) == std::mem::discriminant(first)
        {
            continue;
        }
        let d = std::mem::discriminant(item);
        // Keep diverse entity kinds (e.g. Artist + Album + Playlist) rather than 3 albums.
        if seen_kinds.iter().filter(|&&k| k == d).count() >= 1 && out.len() >= 2 {
            continue;
        }
        seen_kinds.push(d);
        out.push(item);
        if out.len() >= 3 {
            break;
        }
    }
    out
}

fn top_companions_row(s: &Lyra, items: &[&Item], w: f32, t: Theme) -> El {
    let gap = 12.0;
    let card_w = if w >= 760.0 {
        ((w - gap * 2.0) / 3.0).floor().clamp(220.0, 320.0)
    } else if w >= 480.0 {
        ((w - gap) / 2.0).floor().clamp(180.0, 320.0)
    } else {
        w
    };
    let mut r = row().key("top-more").w_full().flex_wrap().gaps(gap, gap);
    for (i, item) in items.iter().enumerate() {
        let it = (*item).clone();
        let mid = kit::matched_id("top-more", item.id());
        let mid2 = mid.clone();
        let round = matches!(item, Item::Artist(_));
        let kind = match item {
            Item::Album(_) => "Album",
            Item::Artist(_) => "Artist",
            Item::Playlist(_) => "Playlist",
            Item::Station(st) if st.is_live => "Live Radio",
            Item::Station(_) => "Station",
            Item::Track(_) => "Song",
        };
        let sub = item.subtitle();
        let meta = if sub.is_empty() || sub.eq_ignore_ascii_case(kind) {
            kind.to_string()
        } else {
            format!("{kind} · {sub}")
        };
        let art = artwork(
            s,
            item.artwork(),
            48.0,
            48.0,
            if round { 24.0 } else { 6.0 },
            t,
        )
        .matched(mid)
        .matched_motion(theme::FLIGHT);
        let card = ItemRef::from(*item)
            .action(row().key(format!("top-more-{i}")), move |s| {
                s.open_item(&it, mid2.clone())
            })
            .w(card_w)
            .h(68.0)
            .px(12.0)
            .gap(12.0)
            .center_y()
            .radius(10.0)
            .continuous_corners()
            .fill(t.surface)
            .border(t.hair, t.sep)
            .hover(t.hover)
            .press_scale(0.99)
            .motion(theme::SNAP)
            .cursor(Cursor::Pointer)
            .child(art)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(kit::label_trunc(item.title(), theme::BODY_STRONG, t.text))
                    .child(kit::label_trunc(meta, theme::SMALL, t.text3)),
            );
        r = r.child(card);
    }
    r
}

fn smart_playlist_card(sp: &SmartPlaylist, card: f32, t: Theme) -> El {
    let id = sp.id.clone();
    let play_id = sp.id.clone();
    let art = el()
        .key("art-box")
        .size(card, card)
        .radius(8.0)
        .continuous_corners()
        .fill(t.surface_alt)
        .border(t.hair, t.art_border)
        .shadow(3.0, 12.0, t.shadow_soft)
        .center()
        .hover_scale(1.02)
        .motion(theme::SNAP)
        .child(ic(&icons::PLAYLIST, card * 0.34, t.accent_text))
        .child(
            kit::card_hover_play(!t.glass.solid)
                .role("button")
                .label(format!("Play {}", sp.name))
                .on_press(move |s: &mut Lyra| s.play_smart_playlist(&play_id, Start::Play)),
        );
    col()
        .key(format!("card-smart-{}", sp.id))
        .w(card)
        .gap(7.0)
        .hover_group()
        .role("button")
        .label(sp.name.as_str())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut Lyra| s.go(Page::SmartPlaylist(id.clone())))
        .child(art)
        .child(kit::card_meta(&sp.name, "Smart Playlist", card, t.text2, t))
}

fn smart_playlist_shelf(smart: &[SmartPlaylist], t: Theme) -> El {
    let mut strip = row().key("smart-strip").gap(18.0).pb(8.0).pt(4.0).pr(PAD);
    for sp in smart {
        strip = strip.child(smart_playlist_card(sp, 152.0, t));
    }
    col()
        .key("res-smart-playlists")
        .w_full()
        .gap(10.0)
        .child(section_title("Smart Playlists", t))
        .child(kit::horizontal_strip("smart-scroll", strip, 20.0))
}

fn library_hits_shelf(s: &Lyra, hits: &[LibraryHit], _index: usize, t: Theme) -> El {
    let hdr = row()
        .w_full()
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(
            section_title("In Your Library", t)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            row()
                .key("res-library-see-all")
                .gap(3.0)
                .center_y()
                .px(6.0)
                .py(3.0)
                .radius(5.0)
                .hover(t.hover)
                .press(t.press)
                .cursor(Cursor::Pointer)
                .role("button")
                .label("See All in Library")
                .focusable(true)
                .on_press(|s: &mut Lyra| s.set_search_scope(SearchScope::Library))
                .child(text("See All").font(theme::SMALL).color(t.text2))
                .child(ic(&icons::CHEVRON_RIGHT, 12.0, t.text3)),
        );
    let mut strip = row()
        .key("res-library-strip")
        .gap(18.0)
        .pb(8.0)
        .pt(4.0)
        .pr(PAD);
    for hit in hits {
        let card = match hit {
            LibraryHit::Item(item) => item_card_ref(
                s,
                ItemRef::from(item.as_ref()),
                "res-library",
                152.0,
                None,
                t,
            ),
            LibraryHit::SmartPlaylist(sp) => smart_playlist_card(sp, 152.0, t),
        };
        strip = strip.child(card);
    }
    col()
        .key("res-library")
        .w_full()
        .gap(10.0)
        .child(hdr)
        .child(kit::horizontal_strip("res-library-scroll", strip, 20.0))
}

fn recent_searches(s: &Lyra, t: Theme) -> El {
    let mut list = row()
        .key("recent-searches")
        .gap(6.0)
        .flex_wrap()
        .w_full()
        .max_w(640.0);
    for query in s
        .recent_searches
        .iter()
        .take(crate::recommend::RECENT_SEARCH_LIMIT)
    {
        let q: Rc<str> = Rc::from(query.as_str());
        let remove_q = Rc::clone(&q);
        list = list.child(
            row()
                .key(format!("recent-{query}"))
                .h(28.0)
                .pl(10.0)
                .pr(4.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .fill(t.surface)
                .border(t.hair, t.sep)
                .hover(t.hover)
                .hover_group()
                .role("button")
                .label(query.as_str())
                .on_press(move |s: &mut Lyra| s.search_for(&q))
                .child(ic(&icons::CLOCK, 12.0, t.text3))
                .child(text(query.as_str()).font(theme::SMALL).color(t.text))
                .child(
                    el().key("remove")
                        .size(20.0, 20.0)
                        .radius(10.0)
                        .center()
                        .group_opacity(0.35, 1.0)
                        .hover(t.press)
                        .role("button")
                        .label(format!("Remove {query} from recent searches"))
                        .on_press(move |s: &mut Lyra| s.remove_recent_search(&remove_q))
                        .child(ic(&icons::CLOSE, 9.0, t.text2)),
                ),
        );
    }
    col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .key("recent-searches-head")
                .w_full()
                .gap(10.0)
                .center_y()
                .child(section_title("Recent searches", t))
                .child(
                    row()
                        .key("recent-searches-clear")
                        .h(24.0)
                        .px(9.0)
                        .center()
                        .radius(12.0)
                        .fill(Color::TRANSPARENT)
                        .border(t.hair, t.sep)
                        .hover(t.hover)
                        .press(t.press)
                        .motion(theme::SNAP)
                        .role("button")
                        .label("Clear recent searches")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .on_press(|s: &mut Lyra| s.clear_recent_searches())
                        .child(kit::label("Clear", theme::SMALL_STRONG, t.accent_text)),
                ),
        )
        .child(list)
}

fn play_top_result(s: &mut Lyra, item: &Item, fallback_songs: &[Track]) {
    match item {
        Item::Album(a) => s.play_album(&a.id, Start::Play),
        Item::Playlist(p) => s.play_playlist(&p.id, Start::Play),
        Item::Station(st) => s.open_station(st.clone()),
        Item::Track(tr) => s.play_tracks(vec![tr.clone()], Start::Track(0)),
        Item::Artist(a) => {
            if s.artists
                .get(&a.id)
                .and_then(Load::ready)
                .is_some_and(|ar| !ar.top_songs.is_empty())
            {
                s.play_artist_top_songs(&a.id, false, Start::Play);
            } else {
                let matching: Vec<Track> = fallback_songs
                    .iter()
                    .filter(|tr| {
                        tr.playable()
                            && (tr.artist_id.as_deref() == Some(a.id.as_str())
                                || tr.artist.eq_ignore_ascii_case(&a.name))
                    })
                    .cloned()
                    .collect();
                if !matching.is_empty() {
                    s.play_tracks(matching, Start::Play);
                } else {
                    s.create_station_from_artist(&a.id);
                }
            }
        }
    }
}

fn top_results(s: &Lyra, top: &[Item], songs: &[Track], w: f32, t: Theme) -> El {
    let stacked = w < 690.0;
    let left_w = if stacked { w } else { 320.0f32.min(w * 0.42) };
    let mut r = if stacked { col() } else { row() }
        .key("top-results")
        .w_full()
        .gap(24.0)
        .items_start();
    if let Some(first) = top.first() {
        let mid = kit::matched_id("top", first.id());
        let it = first.clone();
        let mid2 = mid.clone();
        let kind = match first {
            Item::Album(_) => "Album",
            Item::Artist(_) => "Artist",
            Item::Playlist(_) => "Playlist",
            Item::Station(st) if st.is_live => "Live Radio",
            Item::Station(_) => "Station",
            Item::Track(_) => "Song",
        };
        let in_lib = match first {
            Item::Track(tr) => s.track_in_library(tr),
            Item::Album(al) => s.album_in_library(al),
            Item::Playlist(pl) => s.playlist_in_library(pl),
            Item::Artist(ar) => s
                .lib_artists
                .ready()
                .is_some_and(|list| list.iter().any(|entry| entry.id == ar.id)),
            Item::Station(_) => false,
        };
        let kind_meta = if in_lib {
            format!("{kind} · Library")
        } else {
            kind.to_string()
        };
        let explicit = match first {
            Item::Track(tr) => tr.explicit,
            Item::Album(al) => al.explicit,
            _ => false,
        };
        let round = matches!(first, Item::Artist(_));
        let disabled = ItemRef::from(first).disabled();
        let play_btn = (!disabled).then(|| {
            let play_item = first.clone();
            let play_songs: Vec<Track> = songs.iter().take(5).cloned().collect();
            row()
                .key("top-card-play")
                .h(32.0)
                .px(13.0)
                .gap(6.0)
                .center()
                .radius(16.0)
                .fill(t.accent)
                .role("button")
                .label(format!("Play {}", first.title()))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(Color::WHITE.alpha(0.12))
                .press(Color::BLACK.alpha(0.14))
                .press_scale(0.95)
                .motion(theme::SNAP)
                .on_press(move |s: &mut Lyra| play_top_result(s, &play_item, &play_songs))
                .child(ic(&icons::PLAY, 11.5, Color::WHITE).offset(0.5, 0.0))
                .child(text("Play").font(theme::SMALL_STRONG).color(Color::WHITE))
        });
        let meta = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(3.0)
            .child(kit::title_with_explicit(
                first.title(),
                theme::H3,
                t.text,
                6.0,
                explicit,
                false,
                t,
            ))
            .child(kit::label_trunc(first.subtitle(), theme::BODY, t.text2))
            .child(kit::label(kind_meta, theme::SMALL, t.text3));
        let card = if stacked {
            let art = artwork(
                s,
                first.artwork(),
                76.0,
                76.0,
                if round { 38.0 } else { 7.0 },
                t,
            )
            .matched(mid)
            .matched_motion(theme::FLIGHT);
            ItemRef::from(first)
                .action(row().key("top-card"), move |s| {
                    s.open_item(&it, mid2.clone())
                })
                .w_full()
                .padding(14.0)
                .gap(14.0)
                .center_y()
                .radius(10.0)
                .continuous_corners()
                .fill(t.surface)
                .border(t.hair, t.sep)
                .hover(t.hover)
                .press_scale(0.99)
                .motion(theme::SNAP)
                .child(art)
                .child(meta)
                .child_opt(play_btn)
        } else {
            let target_h = if !songs.is_empty() {
                (songs.len().min(5) as f32 * 48.0).clamp(168.0, 240.0)
            } else {
                180.0
            };
            let art = el()
                .size(96.0, 96.0)
                .radius(if round { 48.0 } else { 8.0 })
                .shadow(4.0, 14.0, t.shadow_soft)
                .child(
                    artwork(
                        s,
                        first.artwork(),
                        96.0,
                        96.0,
                        if round { 48.0 } else { 8.0 },
                        t,
                    )
                    .matched(mid)
                    .matched_motion(theme::FLIGHT),
                );
            ItemRef::from(first)
                .action(col().key("top-card"), move |s| {
                    s.open_item(&it, mid2.clone())
                })
                .w_full()
                .min_h(target_h)
                .padding(18.0)
                .gap(14.0)
                .justify_between()
                .radius(12.0)
                .continuous_corners()
                .fill(t.surface)
                .border(t.hair, t.sep)
                .hover(t.hover)
                .press_scale(0.99)
                .motion(theme::SNAP)
                .child(art)
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .items_end()
                        .child(meta)
                        .child_opt(play_btn),
                )
        };
        r = r.child(
            col()
                .key("top-col")
                .w(left_w)
                .gap(10.0)
                .child(section_title("Top result", t))
                .child(card),
        );
    }
    if songs.is_empty() {
        return r;
    }
    let songs_hdr = row()
        .w_full()
        .min_w(0.0)
        .center_y()
        .pb(10.0)
        .gap(8.0)
        .child(
            section_title("Songs", t)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child_opt((songs.len() > 5).then(|| {
            row()
                .key("search-songs-see-all")
                .gap(3.0)
                .center_y()
                .px(6.0)
                .py(3.0)
                .radius(5.0)
                .hover(t.hover)
                .press(t.press)
                .cursor(Cursor::Pointer)
                .role("button")
                .label("See all songs")
                .focusable(true)
                .on_press(|s: &mut Lyra| s.set_search_filter(SearchFilter::Songs))
                .child(text("See All").font(theme::SMALL).color(t.text2))
                .child(ic(&icons::CHEVRON_RIGHT, 12.0, t.text3))
        }));
    let mut list = col()
        .key("top-songs")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(0.0)
        .child(songs_hdr);
    if stacked {
        list = list.w_full();
    }
    for (i, tr) in songs.iter().take(5).enumerate() {
        let selected = tr.clone();
        list = list.child(song_row(
            s,
            tr,
            i,
            true,
            None,
            false,
            None,
            t,
            move |s: &mut Lyra| s.play_tracks(vec![selected.clone()], Start::Track(0)),
        ));
    }
    r.child(list)
}

// ── Album and playlist ───────────────────────────────────────────────────────

struct Hero<'a> {
    id: &'a str,
    title: &'a str,
    by: &'a str,
    by_page: Option<Page>,
    meta: String,
    notes: Option<&'a str>,
    art: Option<&'a lyra_core::Artwork>,
    favorite_art: bool,
    traits: lyra_core::AudioTraits,
    menu: MenuTarget,
    explicit: bool,
    in_library: bool,
}

fn hero(
    s: &Lyra,
    h: Hero<'_>,
    width: f32,
    t: Theme,
    on_play: impl Fn(&mut Lyra, Start) + Clone + 'static,
    on_add: impl Fn(&mut Lyra) + 'static,
) -> El {
    let stacked = width < 580.0;
    let side = if stacked {
        (width * 0.42).clamp(150.0, 220.0)
    } else {
        (width - 310.0).clamp(160.0, 260.0)
    };
    let mid = s
        .hero_match
        .clone()
        .unwrap_or_else(|| kit::matched_id("hero", h.id));
    let art = if h.favorite_art {
        kit::favorite_songs_artwork(side, side, 10.0, true, t)
    } else {
        artwork(s, h.art, side, side, 10.0, t)
    }
    .key("hero-art")
    .matched(mid)
    .matched_motion(theme::FLIGHT)
    .shadow(10.0, 28.0, t.shadow);

    let by_link = {
        let mut b = text(h.by)
            .font(theme::ARTIST_LINK)
            .color(t.accent_text)
            .shrink()
            .min_w(0.0)
            .truncate();
        if let Some(p) = h.by_page {
            b = b
                .role("link")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover_brightness(1.15)
                .on_press(move |s: &mut Lyra| s.go(p.clone()));
        }
        row().w_full().min_w(0.0).child(b)
    };

    let meta_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(text(h.meta).font(theme::SMALL_STRONG).color(t.text2))
        .child_opt(
            (h.traits.lossless || h.traits.hi_res_lossless || h.traits.atmos)
                .then(|| kit::trait_badges("hero-badges", h.traits, t)),
        );

    let title_row = row()
        .key("hero-title-row")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(h.title)
                .key("hero-title")
                .font(theme::ALBUM_TITLE)
                .color(t.text)
                .shrink()
                .min_w(0.0)
                .wrap()
                .max_lines(if stacked { 3 } else { 2 }),
        )
        .child_opt(
            h.explicit
                .then(|| kit::explicit_mark_hero(t).key("hero-explicit")),
        );

    let top_info = col()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(title_row)
        .child(by_link)
        .child(meta_row.pt(2.0))
        .child_opt(h.notes.map(|n| {
            text(n)
                .font(theme::BODY)
                .color(t.text2)
                .w_full()
                .max_w(680.0)
                .wrap()
                .max_lines(3)
                .pt(8.0)
        }));

    let play = on_play.clone();
    let btn_min_w = if width < 520.0 { 88.0 } else { 112.0 };
    let actions = row()
        .flex_wrap()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            accent_btn("hero-play", Some(&icons::PLAY), "Play", t)
                .min_w(btn_min_w)
                .on_press(move |s: &mut Lyra| play(s, Start::Play)),
        )
        .child(
            accent_btn("hero-shuffle", Some(&icons::SHUFFLE), "Shuffle", t)
                .min_w(btn_min_w)
                .on_press(move |s: &mut Lyra| on_play(s, Start::Shuffle)),
        )
        .child(super::library::hero_library(h.in_library, t, on_add))
        .child(menu::more_button(
            format!("hero-more-{}", h.id),
            "More",
            34.0,
            h.menu,
            t.text2,
            t,
        ));

    let mut info = col()
        .key("hero-info")
        .min_w(0.0)
        .gap(if stacked { 14.0 } else { 16.0 })
        .child(top_info)
        .child(actions);
    info = if stacked {
        info.w_full()
    } else {
        info.grow(1.0)
            .shrink()
            .min_h(side)
            .justify_between()
            .pt(6.0)
    };
    (if stacked { col() } else { row() })
        .key("hero")
        .w(width)
        .pb(24.0)
        .gap(if stacked { 16.0 } else { 28.0 })
        .items_start()
        .child(art)
        .child(info)
}

pub(super) fn tracklist_head(album_col_w: Option<f32>, reorderable: bool, t: Theme) -> El {
    // Matches trailing cells in `song_row`: `row_mark(26) + gap(12) + more(26) = 64`, plus
    // `grip(22) + gap(12) = 34` when drag-to-reorder is active.
    let trailing_w = if reorderable { 98.0 } else { 64.0 };
    row()
        .key("tl-head")
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .motion(rune::Spring::NONE)
        .border_sides([0.0, 0.0, t.hair, 0.0], t.sep)
        .child(
            el().w(28.0)
                .center()
                .child(text("#").font(theme::SMALL).color(t.text3)),
        )
        .child(text("Song").font(theme::SMALL).color(t.text3).grow(1.0))
        .child_opt(album_col_w.map(|aw| {
            text("Album")
                .key("tl-head-album")
                .font(theme::SMALL)
                .color(t.text3)
                .w(aw)
        }))
        .child(el().w(trailing_w))
        .child(
            row()
                .key("tl-head-time")
                .w(44.0)
                .justify_end()
                .child(text("Time").font(theme::SMALL).color(t.text3)),
        )
}

pub(super) fn album_col_width(w: f32) -> Option<f32> {
    (w >= 660.0).then(|| (w * 0.28).clamp(150.0, 220.0))
}

fn popular_star_gutter(tr: &Track, popular: bool, current: bool, t: Theme) -> El {
    if popular {
        el().key(format!("popular-{}", tr.id))
            .size(12.0, 12.0)
            .center()
            .role("status")
            .label("Popular")
            .child(ic(
                &icons::STAR,
                11.0,
                if current { t.accent_text } else { t.text2 },
            ))
    } else {
        el().size(12.0, 12.0).a11y_hidden()
    }
}

fn unplayed_dot(tr: &Track, t: Theme) -> El {
    el().key(format!("unplayed-{}", tr.id))
        .size(6.0, 6.0)
        .radius(3.0)
        .fill(t.accent)
        .role("status")
        .label("Unplayed")
}

/// One track row: number (or accent bars while playing; play glyph on hover), title,
/// optional thumbnail/artist/album, hover "…" menu button and right-aligned duration.
#[allow(clippy::too_many_arguments)]
pub(crate) fn song_row(
    s: &Lyra,
    tr: &Track,
    i: usize,
    with_thumb: bool,
    album_col_w: Option<f32>,
    show_number: bool,
    in_playlist: Option<&str>,
    t: Theme,
    on_press: impl Fn(&mut Lyra) + 'static,
) -> El {
    let playable = tr.playable();
    let current = playable && s.now.as_ref().is_some_and(|n| n.id == tr.id);
    let playing = current && s.is_playing();
    let is_album_row = !with_thumb && in_playlist.is_none();
    let is_popular = is_album_row && s.is_popular_track(tr);
    let is_unplayed = playable && !current && s.play_stats.is_unplayed(tr);
    let row_h = if with_thumb { 48.0 } else { 42.0 };
    let active_fill = if t.dark {
        Color::WHITE.alpha(0.08)
    } else {
        Color::BLACK.alpha(0.055)
    };

    let lead: Option<El> = if !show_number {
        None
    } else {
        let num_w = if is_album_row { 24.0 } else { 28.0 };
        let cell = if current {
            el().w(num_w)
                .center()
                .child(kit::equalizer("eq", playing, t.accent))
        } else {
            let num = if with_thumb {
                i + 1
            } else {
                tr.track_number.map_or(i + 1, |n| n as usize)
            };
            let number = text(format!("{num}")).font(theme::NUM).color(t.text3);
            let slot = el().w(num_w).h(20.0).center();
            if playable {
                slot.child(number.group_opacity(1.0, 0.0)).child(
                    pin_fill(el()).center().group_opacity(0.0, 1.0).child(ic(
                        &icons::PLAY,
                        12.5,
                        t.accent_text,
                    )),
                )
            } else {
                slot.child(number)
            }
        };
        Some(if is_album_row {
            row()
                .w(38.0)
                .h(20.0)
                .center_y()
                .gap(2.0)
                .child(popular_star_gutter(tr, is_popular, current, t))
                .child(cell)
        } else {
            cell
        })
    };

    let title_row = kit::title_with_explicit(
        &tr.title,
        if current {
            theme::BODY_STRONG
        } else {
            theme::BODY
        },
        if current { t.accent_text } else { t.text },
        6.0,
        tr.explicit,
        false,
        t,
    )
    .child_opt(
        tr.is_music_video
            .then(|| text("Video").font(theme::SMALL).color(t.text3)),
    )
    .child_opt(is_unplayed.then(|| unplayed_dot(tr, t)));

    let more_key: Rc<str> = Rc::from(format!("more-{}-{}-{i}", in_playlist.unwrap_or("x"), tr.id));
    let target = Rc::new(MenuTarget::Track {
        track: Box::new(tr.clone()),
        playlist: in_playlist.map(|p| (p.to_string(), i)),
    });
    let reorder = in_playlist.filter(|p| s.can_reorder(p));
    let drag = s
        .row_drag
        .as_ref()
        .filter(|d| Some(d.playlist.as_str()) == reorder);

    let row_label: Cow<'_, str> = match tr.availability {
        Availability::Available => Cow::Borrowed(tr.title.as_str()),
        Availability::Unavailable => Cow::Owned(format!("{}, unavailable", tr.title)),
        Availability::Unreleased => match tr
            .release_date
            .as_deref()
            .and_then(lyra_core::format_release_date)
        {
            Some(date) => Cow::Owned(format!("{}, releases {date}", tr.title)),
            None => Cow::Owned(format!("{}, unreleased", tr.title)),
        },
    };

    let sec_target = Rc::clone(&target);
    let sec_anchor = Rc::clone(&more_key);
    let mut r = row()
        .key(format!("row-{}-{i}", tr.id))
        .w_full()
        .h(row_h)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .hover_group()
        .focusable(true)
        .label(row_label.as_ref())
        .on_secondary_press(move |s: &mut Lyra, _, tx: &mut rune::Tx| {
            menu::open(s, tx, (*sec_target).clone(), sec_anchor.to_string());
        })
        .child_opt((!current).then(|| {
            el().pin(Some(12.0), None, Some(12.0), Some(0.0))
                .h(t.hair)
                .fill(t.sep_subtle)
                .a11y_hidden()
        }));
    r = if playable {
        r.hover(t.hover)
            .press(t.press)
            .role("button")
            .on_press(on_press)
    } else {
        r.opacity(0.5)
    }
    .child_opt(lead);

    let dragging_this = drag.is_some_and(|d| d.from == i);
    if let Some(d) = drag
        && d.from != i
        && d.to == i
    {
        let (top, bottom) = if d.to < d.from {
            (Some(0.0), None)
        } else {
            (None, Some(0.0))
        };
        r = r.child(
            el().pin(Some(10.0), top, Some(10.0), bottom)
                .h(2.0)
                .radius(1.0)
                .fill(t.accent)
                .a11y_hidden(),
        );
    }
    if dragging_this {
        r = r.fill(t.accent.alpha(0.16));
    } else if current {
        r = r.fill(active_fill);
    } else if !i.is_multiple_of(2) {
        r = r.fill(t.row_alt);
    }

    if with_thumb {
        let mut thumb = el()
            .size(34.0, 34.0)
            .radius(4.0)
            .clip_rounded(4.0)
            .child(kit::thumb(s, tr, 34.0, t));
        if playable && !show_number {
            thumb = thumb.child(
                pin_fill(el())
                    .center()
                    .fill(Color::BLACK.alpha(0.45))
                    .group_opacity(if current { 1.0 } else { 0.0 }, 1.0)
                    .child(if current {
                        kit::equalizer("eq", playing, Color::WHITE)
                    } else {
                        ic(&icons::PLAY, 12.0, Color::WHITE)
                    }),
            );
        }
        r = r.child(thumb);
    }

    let title_col = if with_thumb {
        let artist_el = if !tr.artist.is_empty() && s.can_open_track_artist(tr) {
            let artist_track = tr.clone();
            row().w_full().min_w(0.0).child(
                row()
                    .key(format!("row-artist-{}-{i}", tr.id))
                    .shrink()
                    .min_w(0.0)
                    .role("link")
                    .label(tr.artist.as_str())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_group()
                    .on_press(move |s: &mut Lyra| s.open_track_artist(&artist_track))
                    .child(
                        text(tr.artist.as_str())
                            .font(theme::SMALL)
                            .color(t.text2)
                            .group_color(t.text)
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    ),
            )
        } else {
            text(tr.artist.as_str())
                .font(theme::SMALL)
                .color(t.text2)
                .w_full()
                .truncate()
        };
        col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(1.0)
            .child(title_row)
            .child(artist_el)
    } else {
        el().grow(1.0).shrink().min_w(0.0).child(title_row)
    };

    let album_col = album_col_w.map(|aw| {
        if !tr.album.is_empty() && s.can_open_track_album(tr) {
            let album_track = tr.clone();
            row().w(aw).min_w(0.0).child(
                row()
                    .key(format!("row-album-{}-{i}", tr.id))
                    .shrink()
                    .min_w(0.0)
                    .role("link")
                    .label(tr.album.as_str())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_group()
                    .on_press(move |s: &mut Lyra| s.open_track_album(&album_track))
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
                .w(aw)
                .truncate()
        }
    });

    let time = match tr.availability {
        Availability::Unreleased => tr
            .release_date
            .as_deref()
            .and_then(lyra_core::format_release_date_short)
            .unwrap_or_default(),
        Availability::Unavailable if tr.duration_ms == 0 => String::new(),
        _ => fmt_time(tr.duration_ms),
    };
    r.child(title_col)
        .child_opt(album_col)
        .child_opt(reorder.map(|pid| menu::grip(pid.to_string(), i, row_h, t)))
        .child(super::library::row_mark(s, tr, t))
        .child(
            menu::more_button_rc(more_key, "Track options", 26.0, target, t.text2, t)
                .radius(5.0)
                .group_opacity(0.0, 1.0),
        )
        .child(
            row()
                .w(44.0)
                .justify_end()
                .child(text(time).font(theme::NUM).color(t.text3)),
        )
}

#[allow(clippy::too_many_arguments)]
fn track_scroller(
    s: &Lyra,
    head: El,
    footer: Option<El>,
    extras: Option<El>,
    tracks: &[Track],
    with_thumb: bool,
    album_col_w: Option<f32>,
    tint: Option<Color>,
    lead: f32,
    pad: f32,
    trail: f32,
    t: Theme,
) -> El {
    let page = s.page.clone();
    let page2 = s.page.clone();
    let row_h = if with_thumb { 48.0 } else { 42.0 };
    let order_ver = match &s.page {
        Page::Playlist(id) => s.track_order.get(id).map(|v| v.as_slice()),
        _ => None,
    };
    let version = (
        s.page.key(),
        album_col_w.map(f32::to_bits),
        tracks.as_ptr() as usize,
        tracks.len(),
        tracks.first().map(|t| t.id.as_str()),
        tracks.last().map(|t| t.id.as_str()),
        order_ver,
    );
    let list = col()
        .key("tracks")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            tracks.len(),
            row_h,
            move |s: &Lyra, i, emit| match tracks_of(s, &page).and_then(|tr| tr.get(i)) {
                Some(tr) => kit::emit_indexed_key("", &tr.id, i, emit),
                None => kit::emit_indexed_key("missing-", "", i, emit),
            },
            move |s: &Lyra, i| {
                let Some(tr) = tracks_of(s, &page2).and_then(|tr| tr.get(i)) else {
                    return el();
                };
                let p = page2.clone();
                song_row(
                    s,
                    tr,
                    i,
                    with_thumb,
                    album_col_w,
                    true,
                    match &page2 {
                        Page::Playlist(id) => Some(id.as_str()),
                        _ => None,
                    },
                    t,
                    move |s: &mut Lyra| match &p {
                        Page::Album(id) => s.play_album(&id.clone(), Start::Track(i)),
                        Page::Playlist(id) => s.play_playlist(&id.clone(), Start::Track(i)),
                        _ => {}
                    },
                )
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(1.0, 0.5)
        .virtual_fill(VirtualFill::Lazy);

    let inner = col()
        .key("scroll-body")
        .w_full()
        .pl(lead + pad)
        .pr(trail)
        .pt(TOP + 8.0)
        .pb(BOTTOM_CLEAR)
        .gap(0.0)
        .motion(rune::Spring::NONE)
        .child(head)
        .child(if album_col_w.is_some() {
            tracklist_head(album_col_w, false, t)
        } else {
            kit::divider(t)
        })
        .child(list)
        .child_opt(extras)
        .child_opt(footer);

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
                .key("scroll-wrap")
                .w_full()
                .child(header_tint(tint, t))
                .child(inner),
        )
}

/// A wash of the artwork's own background colour behind an album or playlist header.
fn header_tint(tint: Option<Color>, t: Theme) -> El {
    let band = el()
        .key("header-tint")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(TOP + 8.0 + 260.0 + 140.0)
        .a11y_hidden();
    let Some(c) = tint else { return band };
    let [l, a, b, _] = c.to_oklab();
    let (chroma, hue) = ((a * a + b * b).sqrt(), b.atan2(a).to_degrees());
    let (c, strength) = if t.dark {
        (
            rune::oklch(l.clamp(0.40, 0.52), chroma.clamp(0.02, 0.10), hue),
            0.42,
        )
    } else {
        (
            rune::oklch(l.clamp(0.80, 0.90), chroma.clamp(0.02, 0.07), hue),
            0.60,
        )
    };
    band.linear_gradient(
        PI,
        [
            (0.0, c.alpha(strength)),
            (0.55, c.alpha(strength * 0.55)),
            (1.0, c.alpha(0.0)),
        ],
    )
}

fn art_tint(art: Option<&lyra_core::Artwork>) -> Option<Color> {
    art.and_then(|a| a.bg_color.as_deref()).and_then(parse_hex)
}

fn tracks_of<'a>(s: &'a Lyra, page: &Page) -> Option<&'a [Track]> {
    match page {
        Page::Album(id) => s
            .albums
            .get(id)
            .and_then(Load::ready)
            .map(|a| a.tracks.as_slice()),
        Page::Playlist(id) => s
            .playlists
            .get(id)
            .and_then(Load::ready)
            .map(|p| p.tracks.as_slice()),
        _ => None,
    }
}

fn more_by_title(artist: &str) -> Cow<'static, str> {
    if artist.is_empty() {
        Cow::Borrowed("More by this artist")
    } else {
        Cow::Owned(format!("More by {artist}"))
    }
}

#[cfg(test)]
fn album_shelf_titles(album: &Album) -> Vec<String> {
    let mut titles = Vec::new();
    if !album.more_by.is_empty() {
        titles.push(more_by_title(&album.artist).into_owned());
    }
    if !album.related.is_empty() {
        titles.push("You Might Also Like".into());
    }
    if !album.other_versions.is_empty() {
        titles.push("Other Versions".into());
    }
    titles
}

fn album_shelves(s: &Lyra, album: &Album, w: f32, t: Theme) -> Option<El> {
    if album.more_by.is_empty() && album.related.is_empty() && album.other_versions.is_empty() {
        return None;
    }
    let mut body = col().key("album-shelves").w_full().pt(28.0).gap(28.0);
    let mut i = 0usize;
    let more_title = (!album.more_by.is_empty()).then(|| more_by_title(&album.artist));
    for (key, title, list) in [
        (
            "more-by",
            more_title.as_deref().unwrap_or(""),
            &album.more_by,
        ),
        ("related-albums", "You Might Also Like", &album.related),
        ("other-versions", "Other Versions", &album.other_versions),
    ] {
        if !list.is_empty() {
            body = body.child(shelf_row(
                s,
                key,
                title,
                list.iter().map(ItemRef::Album),
                168.0,
                w,
                i,
                t,
            ));
            i += 1;
        }
    }
    Some(body)
}

fn collection_footer(
    key: &str,
    count: usize,
    total_ms: u64,
    copyright: Option<&str>,
    t: Theme,
) -> El {
    let songs_word = if count == 1 { "song" } else { "songs" };
    col()
        .key(key)
        .w_full()
        .pt(20.0)
        .gap(4.0)
        .child(kit::label(
            format!("{count} {songs_word}, {}", fmt_total(total_ms)),
            theme::SMALL,
            t.text3,
        ))
        .child_opt(copyright.map(|cp| kit::label_wrap(cp, theme::SMALL, t.text3)))
}

fn album_page(s: &Lyra, id: &str, lead: f32, pad: f32, trail: f32, w: f32, t: Theme) -> El {
    match s.albums.get(id) {
        Some(Load::Ready(a)) => {
            let total: u64 = a.tracks.iter().map(|tr| tr.duration_ms).sum();
            let meta = match (a.genre.as_deref(), a.release_label()) {
                (Some(g), Some(when)) => format!("{g} · {when}"),
                (Some(g), None) => g.to_string(),
                (None, Some(when)) => when,
                (None, None) => String::new(),
            };
            let page_id = id.to_string();
            let aid_add = a.id.clone();
            let h = hero(
                s,
                Hero {
                    id: &a.id,
                    title: &a.title,
                    by: &a.artist,
                    by_page: a
                        .artist_id
                        .as_deref()
                        .filter(|cid| s.can_open_catalog_artist_id(cid))
                        .map(|cid| Page::Artist(cid.to_string())),
                    meta,
                    notes: a.editorial_notes.as_deref(),
                    art: a.artwork.as_ref(),
                    favorite_art: false,
                    traits: a.traits,
                    menu: MenuTarget::Album(a.id.clone()),
                    explicit: a.explicit,
                    in_library: s.album_in_library(a),
                },
                w,
                t,
                move |s, start| s.play_album(&page_id, start),
                move |s| s.add_album_to_library(&aid_add),
            );
            let foot = collection_footer(
                "album-footer",
                a.tracks.len(),
                total,
                a.copyright.as_deref(),
                t,
            );
            track_scroller(
                s,
                h,
                Some(foot),
                album_shelves(s, a, w, t),
                &a.tracks,
                false,
                None,
                art_tint(a.artwork.as_ref()),
                lead,
                pad,
                trail,
                t,
            )
        }
        Some(Load::Failed(e)) => scroller(s, failed("album-failed", e, t), lead, pad, trail),
        _ => scroller(s, hero_loading(s, w, t), lead, pad, trail),
    }
}

fn playlist_page(s: &Lyra, id: &str, lead: f32, pad: f32, trail: f32, w: f32, t: Theme) -> El {
    match s.playlists.get(id) {
        Some(Load::Ready(p)) => {
            let (total, traits) = summarize_playlist_tracks(&p.tracks);
            let pid = p.id.clone();
            let pid_add = p.id.clone();
            let count = p.tracks.len();
            let songs_word = if count == 1 { "song" } else { "songs" };
            let mut meta = format!("{count} {songs_word}, {}", fmt_total(total));
            if s.has_custom_order(&p.id) {
                meta.push_str(" · Custom order on this computer");
            }
            let favorite_art = kit::is_favorite_playlist_art(p)
                && p.artwork.as_ref().is_none_or(|a| a.url_template.is_empty())
                && s.art.get(p.artwork.as_ref()).is_none();
            let h = hero(
                s,
                Hero {
                    id: &p.id,
                    title: &p.title,
                    by: &p.curator,
                    by_page: None,
                    meta,
                    notes: p.description.as_deref(),
                    art: p.artwork.as_ref(),
                    favorite_art,
                    traits,
                    menu: MenuTarget::Playlist(p.id.clone()),
                    explicit: false,
                    in_library: s.playlist_in_library(p),
                },
                w,
                t,
                move |s, start| s.play_playlist(&pid, start),
                move |s| s.add_playlist_to_library(&pid_add),
            );
            let sort = s.library_sort.playlist_tracks;
            let desc = s.library_sort.playlist_tracks_desc;
            let query = s.playlist_filter.text.as_str();
            let filtered = !query.trim().is_empty();
            let indices = s
                .lib_view_cache
                .borrow_mut()
                .playlist_tracks(id, &p.tracks, sort, desc, query);
            let tools = playlist_tools(s, indices.len(), p.tracks.len(), filtered, t);
            let foot = if filtered && indices.is_empty() {
                None
            } else if filtered {
                let shown_ms: u64 = indices
                    .iter()
                    .filter_map(|&idx| p.tracks.get(idx))
                    .map(|tr| tr.duration_ms)
                    .sum();
                Some(collection_footer(
                    "playlist-footer",
                    indices.len(),
                    shown_ms,
                    None,
                    t,
                ))
            } else {
                Some(collection_footer(
                    "playlist-footer",
                    p.tracks.len(),
                    total,
                    None,
                    t,
                ))
            };
            playlist_track_scroller(
                s,
                id,
                h,
                tools,
                foot,
                &p.tracks,
                indices,
                filtered,
                album_col_width(w),
                art_tint(p.artwork.as_ref()).or_else(|| favorite_art.then_some(t.accent)),
                lead,
                pad,
                trail,
                t,
            )
        }
        Some(Load::Failed(e)) => scroller(s, failed("playlist-failed", e, t), lead, pad, trail),
        _ => scroller(s, hero_loading(s, w, t), lead, pad, trail),
    }
}

fn playlist_tools(s: &Lyra, shown: usize, total: usize, filtered: bool, t: Theme) -> El {
    let filter_box = kit::toolbar_filter(
        "playlist-filter",
        "playlist-filter-input",
        "playlist-filter-clear",
        "Filter songs",
        "Filter songs...",
        &s.playlist_filter,
        |s: &mut Lyra| &mut s.playlist_filter,
        |s: &mut Lyra| s.clear_playlist_filter(),
        t,
    )
    .w(220.0)
    .max_w(260.0);

    let badge = filtered.then(|| {
        row()
            .key("playlist-filter-count")
            .h(kit::TOOLBAR_H)
            .px(10.0)
            .center_y()
            .radius(kit::TOOLBAR_R)
            .continuous_corners()
            .fill(t.surface_alt)
            .border(t.hair, t.sep)
            .role("status")
            .child(kit::label(
                format!("Showing {shown} of {total}"),
                theme::SMALL,
                t.text2,
            ))
    });

    row()
        .key("playlist-tools")
        .w_full()
        .pb(12.0)
        .flex_wrap()
        .gap(kit::TOOLBAR_GAP)
        .items_start()
        .child(filter_box)
        .child(playlist_sort_menu(s, t))
        .child_opt(badge)
}

fn playlist_sort_menu(s: &Lyra, t: Theme) -> El {
    let active = s.library_sort.playlist_tracks;
    let desc = s.library_sort.playlist_tracks_desc;
    kit::toolbar_sort_btn("playlist-sort-btn", active.label(), desc, t)
        .on_press(|s: &mut Lyra| s.toggle_playlist_sort_menu())
}

/// Floating Sort By popover anchored below the playlist page's `playlist-sort-btn`.
pub fn playlist_sort_popover(s: &Lyra, t: Theme) -> Option<El> {
    if !s.playlist_sort_open || s.fullscreen || s.mini.active {
        return None;
    }
    let Page::Playlist(id) = &s.page else {
        return None;
    };
    s.playlists.get(id).and_then(Load::ready)?;
    let active = s.library_sort.playlist_tracks;

    const OPTIONS: [(&str, PlaylistSort); 6] = [
        ("playlist-sort-manual", PlaylistSort::Manual),
        ("playlist-sort-title", PlaylistSort::Title),
        ("playlist-sort-artist", PlaylistSort::Artist),
        ("playlist-sort-album", PlaylistSort::Album),
        ("playlist-sort-duration", PlaylistSort::Duration),
        ("playlist-sort-date-added", PlaylistSort::DateAdded),
    ];

    let mut menu = col().min_w(188.0).padding(4.0);
    for (key, sort) in OPTIONS {
        let is_active = active == sort;
        menu = menu.child(
            row()
                .key(key)
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .role("menuitemradio")
                .label(sort.label())
                .checked(is_active)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(t.glass.hover)
                .press(t.press)
                .on_press(move |s: &mut Lyra| s.set_playlist_track_sort(sort))
                .child(
                    kit::label(
                        sort.label(),
                        if is_active {
                            theme::SMALL_STRONG
                        } else {
                            theme::SMALL
                        },
                        if is_active { t.accent_text } else { t.text },
                    )
                    .grow(1.0),
                )
                .child_opt(is_active.then(|| ic(&icons::CHECK, 12.0, t.accent_text))),
        );
    }
    Some(kit::anchored_popover(
        menu,
        "playlist-sort-menu",
        Some("Sort songs"),
        10.0,
        "playlist-sort-btn".to_string(),
        Side::Bottom,
        Align::Start,
        6.0,
        Some((0.06, 0.95)),
        t,
        |s: &mut Lyra| s.playlist_sort_open = false,
    ))
}

#[allow(clippy::too_many_arguments)]
fn playlist_track_scroller(
    s: &Lyra,
    playlist_id: &str,
    head: El,
    tools: El,
    footer: Option<El>,
    tracks: &[Track],
    indices: Arc<[usize]>,
    filtered: bool,
    album_col_w: Option<f32>,
    tint: Option<Color>,
    lead: f32,
    pad: f32,
    trail: f32,
    t: Theme,
) -> El {
    let empty_filter = filtered && !tracks.is_empty() && indices.is_empty();
    let list_body = if empty_filter {
        kit::empty_state(
            "playlist-filter-empty",
            &icons::SEARCH,
            "No songs match your filter",
            "Try a different search term or clear the filter.",
            t,
        )
        .child(
            kit::secondary_btn("playlist-filter-empty-clear", None, "Clear filter", t)
                .on_press(|s: &mut Lyra| s.clear_playlist_filter()),
        )
    } else {
        let pid: Arc<str> = Arc::from(playlist_id);
        let key_pid = Arc::clone(&pid);
        let row_pid = Arc::clone(&pid);
        let key_indices = Arc::clone(&indices);
        let row_indices = Arc::clone(&indices);
        let order_ver = s.track_order.get(playlist_id).map(|v| v.as_slice());
        let version = (
            s.page.key(),
            album_col_w.map(f32::to_bits),
            s.library_sort.playlist_tracks as u8,
            s.library_sort.playlist_tracks_desc,
            s.playlist_filter.text.as_str(),
            tracks.as_ptr() as usize,
            tracks.len(),
            tracks.first().map(|tr| tr.id.as_str()),
            tracks.last().map(|tr| tr.id.as_str()),
            indices.as_ptr() as usize,
            indices.len(),
            order_ver,
        );
        col()
            .key("tracks")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                indices.len(),
                48.0,
                move |s: &Lyra, i, emit| {
                    let tr = s
                        .playlists
                        .get(&*key_pid)
                        .and_then(Load::ready)
                        .and_then(|p| p.tracks.get(*key_indices.get(i)?));
                    match tr {
                        Some(tr) => kit::emit_indexed_key("", &tr.id, i, emit),
                        None => kit::emit_indexed_key("missing-", "", i, emit),
                    }
                },
                move |s: &Lyra, i| {
                    let Some(tr) = s
                        .playlists
                        .get(&*row_pid)
                        .and_then(Load::ready)
                        .and_then(|p| p.tracks.get(*row_indices.get(i)?))
                    else {
                        return el();
                    };
                    let play_pid = Arc::clone(&row_pid);
                    let play_indices = Arc::clone(&row_indices);
                    song_row(
                        s,
                        tr,
                        i,
                        true,
                        album_col_w,
                        true,
                        Some(&row_pid),
                        t,
                        move |s: &mut Lyra| s.play_playlist_filtered(&play_pid, &play_indices, i),
                    )
                },
            )
            .virtual_rows_version(version)
            .virtual_overscan(1.0, 0.5)
            .virtual_fill(VirtualFill::Lazy)
    };

    let inner = col()
        .key("scroll-body")
        .w_full()
        .pl(lead + pad)
        .pr(trail)
        .pt(TOP + 8.0)
        .pb(BOTTOM_CLEAR)
        .gap(0.0)
        .motion(rune::Spring::NONE)
        .child(head)
        .child(tools)
        .child(if !empty_filter && album_col_w.is_some() {
            tracklist_head(album_col_w, s.can_reorder(playlist_id), t)
        } else {
            kit::divider(t)
        })
        .child(list_body)
        .child_opt(footer);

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
                .key("scroll-wrap")
                .w_full()
                .child(header_tint(tint, t))
                .child(inner),
        )
}

fn summarize_playlist_tracks(tracks: &[Track]) -> (u64, lyra_core::AudioTraits) {
    let mut total = 0u64;
    let mut lossless = !tracks.is_empty();
    let mut hi_res = lossless;
    let mut atmos = lossless;
    for tr in tracks {
        total += tr.duration_ms;
        lossless &= tr.traits.lossless;
        hi_res &= tr.traits.hi_res_lossless;
        atmos &= tr.traits.atmos;
    }
    (
        total,
        lyra_core::AudioTraits {
            lossless,
            hi_res_lossless: hi_res,
            atmos,
        },
    )
}

fn hero_loading(s: &Lyra, width: f32, t: Theme) -> El {
    let mid = s
        .hero_match
        .clone()
        .unwrap_or_else(|| "hero-loading".into());
    let stacked = width < 580.0;
    let side = if stacked {
        (width * 0.42).clamp(150.0, 220.0)
    } else {
        (width - 310.0).clamp(160.0, 260.0)
    };
    let bar_w = if stacked {
        width.min(320.0)
    } else {
        (width - side - 28.0).clamp(140.0, 320.0)
    };
    let art = kit::skeleton("sk-art", side, side, 10.0, t)
        .matched(mid)
        .matched_motion(theme::FLIGHT);
    let bars = col()
        .gap(12.0)
        .pt(8.0)
        .child(kit::skeleton("sk-t1", bar_w, 32.0, 6.0, t))
        .child(kit::skeleton(
            "sk-t2",
            (bar_w * 0.6).max(100.0),
            22.0,
            5.0,
            t,
        ))
        .child(kit::skeleton(
            "sk-t3",
            (bar_w * 0.78).max(120.0),
            14.0,
            4.0,
            t,
        ));
    (if stacked { col() } else { row() })
        .key("hero-loading")
        .w(width)
        .gap(if stacked { 16.0 } else { 28.0 })
        .pt(6.0)
        .items_start()
        .child(art)
        .child(bars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreleased_rows_are_dimmed_and_inert_across_track_lists() {
        use rune::{Env, Runtime, TextEdit};
        let tracks = vec![
            Track {
                id: "later".into(),
                title: "Later".into(),
                availability: lyra_core::Availability::Unreleased,
                release_date: Some("2999-01-22".into()),
                ..Default::default()
            },
            Track {
                id: "ready".into(),
                title: "Ready".into(),
                duration_ms: 120000,
                ..Default::default()
            },
        ];
        for page in [
            Page::Album("a".into()),
            Page::Playlist("p".into()),
            Page::Search,
        ] {
            let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
            app.sync = true;
            app.boot();
            let (later, ready) = if page == Page::Search {
                ("row-later-0", "row-ready-1")
            } else {
                ("later-0", "ready-1")
            };
            app.page = page;
            app.albums.insert(
                "a".into(),
                Load::Ready(Album {
                    id: "a".into(),
                    tracks: tracks.clone(),
                    ..Default::default()
                }),
            );
            app.playlists.insert(
                "p".into(),
                Load::Ready(lyra_core::Playlist {
                    id: "p".into(),
                    tracks: tracks.clone(),
                    ..Default::default()
                }),
            );
            app.query = TextEdit::new("songs");
            app.results_for = "songs".into();
            app.results = Load::Ready(lyra_core::SearchResults {
                songs: tracks.clone(),
                ..Default::default()
            });
            let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
            rt.frame(0.0);
            rt.click(later);
            assert!(rt.state.now.is_none());
            assert!(rt.state.toast.is_none());
            let elements = rt.elements();
            let row = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
            };
            assert!(row(later).focusable);
            assert_eq!(
                row(later).label.as_deref(),
                Some("Later, releases January 22, 2999")
            );
            let menu_x = |id: &str| {
                elements
                    .iter()
                    .find(|e| {
                        e.key
                            .as_deref()
                            .is_some_and(|key| key.starts_with("more-") && key.ends_with(id))
                    })
                    .unwrap()
                    .rect[0]
            };
            assert_eq!(menu_x("-later-0"), menu_x("-ready-1"));
            assert!(row(later).opacity < row(ready).opacity);
            assert!(elements.iter().any(|e| e.text.as_deref() == Some("Jan 22")));
            rt.click(ready);
            assert_eq!(rt.state.now.as_ref().unwrap().id, "ready");
        }
    }

    #[test]
    fn album_shelves_hide_when_empty_and_name_the_artist() {
        assert!(album_shelf_titles(&Album::default()).is_empty());
        let album = Album {
            artist: "Neon Tides".into(),
            more_by: vec![Album {
                id: "b".into(),
                title: "After Hours".into(),
                ..Album::default()
            }],
            related: vec![Album {
                id: "r".into(),
                title: "Glass Gardens".into(),
                ..Album::default()
            }],
            other_versions: vec![Album {
                id: "v".into(),
                title: "Midnight Arcade (Deluxe)".into(),
                ..Album::default()
            }],
            ..Album::default()
        };
        assert_eq!(
            album_shelf_titles(&album),
            [
                "More by Neon Tides".to_string(),
                "You Might Also Like".to_string(),
                "Other Versions".to_string(),
            ]
        );
        assert_eq!(more_by_title(""), "More by this artist");
    }

    #[test]
    fn song_row_artist_and_album_links_navigate_without_playing() {
        use rune::{Env, Runtime, TextEdit};
        let track = Track {
            id: "170000000000".into(),
            title: "Signal".into(),
            artist: "Neon Tides".into(),
            album: "Midnight Arcade".into(),
            artist_id: None,
            album_id: None,
            duration_ms: 180_000,
            ..Default::default()
        };
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        app.page = Page::Search;
        app.query = TextEdit::new("signal");
        app.results_for = "signal".into();
        app.results = Load::Ready(lyra_core::SearchResults {
            songs: vec![track.clone()],
            ..Default::default()
        });
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.click("row-artist-170000000000-0");
        rt.frame(0.1);
        assert!(rt.state.now.is_none(), "clicking artist should not play");
        assert_eq!(rt.state.page, Page::Artist("artist-0".into()));

        rt.state.page = Page::Playlist("p.mine".into());
        rt.state.playlists.insert(
            "p.mine".into(),
            Load::Ready(lyra_core::Playlist {
                id: "p.mine".into(),
                title: "Mine".into(),
                tracks: vec![track],
                ..Default::default()
            }),
        );
        rt.frame(0.1);
        rt.click("row-album-170000000000-0");
        rt.frame(0.1);
        assert!(rt.state.now.is_none(), "clicking album should not play");
        assert_eq!(rt.state.page, Page::Album("album-0".into()));
    }

    #[test]
    fn album_page_renders_popular_markers_only_for_popular_tracks_and_keeps_alignment() {
        use rune::{Env, Runtime};

        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        let tracks = vec![
            Track {
                id: "pop-1".into(),
                title: "Hit Single".into(),
                artist: "Neon Tides".into(),
                duration_ms: 210_000,
                track_number: Some(1),
                popular: true,
                ..Default::default()
            },
            Track {
                id: "deep-2".into(),
                title: "Album Cut".into(),
                artist: "Neon Tides".into(),
                duration_ms: 195_000,
                track_number: Some(2),
                popular: false,
                ..Default::default()
            },
        ];
        app.albums.insert(
            "alb-pop".into(),
            Load::Ready(Album {
                id: "alb-pop".into(),
                title: "Test LP".into(),
                artist: "Neon Tides".into(),
                tracks,
                ..Default::default()
            }),
        );
        app.page = Page::Album("alb-pop".into());

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        let elements = rt.elements();
        let star = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("popular-pop-1"))
            .expect("popular track must render popular-* marker");
        assert_eq!(star.label.as_deref(), Some("Popular"));
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("popular-deep-2")),
            "non-popular track must not render popular-* marker"
        );

        let title_x = |txt: &str| {
            elements
                .iter()
                .find(|e| e.text.as_deref() == Some(txt))
                .expect("title text")
                .rect[0]
        };
        assert_eq!(
            title_x("Hit Single"),
            title_x("Album Cut"),
            "popular star gutter must keep track titles aligned"
        );
    }

    #[test]
    fn track_rows_render_unplayed_dot_until_played() {
        use std::time::{Duration, Instant};

        use lyra_core::{PlayerState, PlayerStatus};
        use rune::{Env, Runtime};

        let baseline = crate::play_stats::parse_iso8601_unix("2026-06-01T00:00:00Z").unwrap();
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.play_stats = crate::play_stats::PlayStats::in_memory_at(baseline);
        app.boot();

        let unplayed = Track {
            id: "lib-fresh".into(),
            title: "Fresh Addition".into(),
            artist: "Neon Tides".into(),
            album: "Midnight Arcade".into(),
            duration_ms: 180_000,
            in_library: true,
            date_added: Some("2026-06-10T12:00:00Z".into()),
            ..Default::default()
        };
        let pre_existing = Track {
            id: "lib-old".into(),
            title: "Old Library Song".into(),
            artist: "Neon Tides".into(),
            album: "Midnight Arcade".into(),
            duration_ms: 180_000,
            in_library: true,
            date_added: Some("2024-03-01T12:00:00Z".into()),
            ..Default::default()
        };
        app.lib_songs = Load::Ready(vec![unplayed.clone(), pre_existing.clone()]);
        app.page = Page::Library(crate::app::LibTab::Songs);

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        assert!(
            rt.find("unplayed-lib-fresh").is_some(),
            "newly added unplayed library track must render unplayed-* dot"
        );
        assert!(
            rt.find("unplayed-lib-old").is_none(),
            "pre-baseline library track must not render unplayed-* dot"
        );

        // Clicking the track starts playback, immediately hiding the unplayed dot while active.
        rt.click("row-lib-fresh-0");
        rt.frame(0.1);
        assert_eq!(
            rt.state.now.as_ref().map(|t| t.id.as_str()),
            Some("lib-fresh")
        );
        assert!(
            rt.find("unplayed-lib-fresh").is_none(),
            "unplayed-* dot must hide while the track is playing"
        );

        // Playing the track for 30s triggers PlaySink (HistoryDue) and clears the dot permanently.
        let base = Instant::now();
        let unix_ms = (baseline + 900_000) * 1_000;
        let st0 = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(0),
            duration: Duration::from_secs(180),
            ..Default::default()
        };
        let st30 = PlayerStatus {
            state: PlayerState::Playing,
            position: Duration::from_secs(30),
            duration: Duration::from_secs(180),
            ..Default::default()
        };
        rt.state.tick_play_sinks_at(&st0, base, unix_ms);
        assert!(rt.state.tick_play_sinks_at(
            &st30,
            base + Duration::from_secs(30),
            unix_ms + 30_000,
        ));
        // Switch away so the track is no longer currently playing; dot must stay gone!
        rt.state.now = None;
        rt.invalidate();
        rt.frame(0.2);

        assert!(
            rt.find("unplayed-lib-fresh").is_none(),
            "unplayed-* dot must disappear once track has been played"
        );
    }

    #[test]
    fn playlist_page_sort_and_filter_updates_rows_disables_reorder_and_plays_exact_track() {
        use rune::{Env, Runtime, TextEdit};

        let tracks = vec![
            Track {
                id: "trk-z".into(),
                title: "The Zephyr".into(),
                artist: "Édith Piaf".into(),
                album: "Chansons".into(),
                duration_ms: 210_000,
                ..Default::default()
            },
            Track {
                id: "trk-a".into(),
                title: "Alpha Signal".into(),
                artist: "Björk".into(),
                album: "Naïve".into(),
                duration_ms: 150_000,
                ..Default::default()
            },
            Track {
                id: "trk-m".into(),
                title: "Midnight Run".into(),
                artist: "Aurelie".into(),
                album: "The Glow".into(),
                duration_ms: 180_000,
                ..Default::default()
            },
        ];
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        app.playlists.insert(
            "p.mix".into(),
            Load::Ready(lyra_core::Playlist {
                id: "p.mix".into(),
                title: "Night Drive".into(),
                curator: "You".into(),
                is_library: true,
                tracks,
                ..Default::default()
            }),
        );
        app.go(Page::Playlist("p.mix".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        // Initial Manual order: reorder enabled, grips present, tracks in playlist order
        assert!(rt.find("playlist-tools").is_some());
        assert!(rt.find("playlist-filter").is_some());
        assert!(rt.find("playlist-sort-btn").is_some());
        assert!(rt.state.can_reorder("p.mix"));
        assert!(rt.find("grip-p.mix-0").is_some());
        assert!(rt.find("trk-z-0").is_some());
        assert!(rt.find("trk-a-1").is_some());
        assert!(rt.find("trk-m-2").is_some());

        // Sort by Title via dropdown: Alpha Signal -> Midnight Run -> The Zephyr
        rt.click("playlist-sort-btn");
        rt.frame(0.05);
        assert!(rt.find("playlist-sort-menu").is_some());
        rt.click("playlist-sort-title");
        rt.frame(0.05);
        assert_eq!(rt.state.library_sort.playlist_tracks, PlaylistSort::Title);
        assert!(!rt.state.playlist_sort_open);
        assert!(!rt.state.can_reorder("p.mix"));
        assert!(rt.find("grip-p.mix-0").is_none());
        assert!(rt.find("trk-a-0").is_some());
        assert!(rt.find("trk-m-1").is_some());
        assert!(rt.find("trk-z-2").is_some());

        // Clicking row 1 (Midnight Run) in the sorted view plays Midnight Run
        rt.click("trk-m-1");
        rt.frame(0.05);
        assert_eq!(rt.state.now.as_ref().map(|t| t.id.as_str()), Some("trk-m"));

        // Filter to "naive" (matches Alpha Signal via diacritic-folded album):
        rt.update(|s, _| s.playlist_filter = TextEdit::new("naive"));
        rt.frame(0.05);
        assert!(rt.find("playlist-filter-count").is_some());
        assert!(rt.find("playlist-filter-clear").is_some());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Showing 1 of 3"))
        );
        assert!(rt.find("trk-a-0").is_some());
        assert!(rt.find("trk-m-1").is_none());
        assert!(!rt.state.can_reorder("p.mix"));

        // Clicking the filtered row plays Alpha Signal
        rt.click("trk-a-0");
        rt.frame(0.05);
        assert_eq!(rt.state.now.as_ref().map(|t| t.id.as_str()), Some("trk-a"));

        // Inline clear button restores all tracks
        rt.click("playlist-filter-clear");
        rt.frame(0.05);
        assert!(rt.state.playlist_filter.text.is_empty());
        assert!(rt.find("playlist-filter-count").is_none());
        assert!(rt.find("trk-m-1").is_some());

        // Non-matching filter shows empty state with Clear filter button
        rt.update(|s, _| s.playlist_filter = TextEdit::new("zzznomatch"));
        rt.frame(0.05);
        assert!(rt.find("playlist-filter-empty").is_some());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("No songs match your filter"))
        );
        rt.click("playlist-filter-empty-clear");
        rt.frame(0.05);
        assert!(rt.state.playlist_filter.text.is_empty());
        assert!(rt.find("playlist-filter-empty").is_none());
        assert!(rt.find("trk-a-0").is_some());

        // Hero Play still works seamlessly
        rt.click("hero-play");
        rt.frame(0.05);
        assert_eq!(rt.state.now.as_ref().map(|t| t.id.as_str()), Some("trk-z"));

        // Return sort to Manual asc -> reorder re-enabled
        rt.click("playlist-sort-btn");
        rt.frame(0.05);
        rt.click("playlist-sort-manual");
        rt.frame(0.05);
        assert!(rt.state.can_reorder("p.mix"));
        assert!(rt.find("grip-p.mix-0").is_some());
    }

    #[test]
    fn album_hero_explicit_badge_sits_tightly_beside_title_and_wraps_on_narrow_widths() {
        use rune::{Env, Runtime};

        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        app.go(Page::Album("album-0".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        let elements = rt.elements();
        let rect_of = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect
        };
        let title = rect_of("hero-title");
        let badge = rect_of("hero-explicit");
        let gap = badge[0] - (title[0] + title[2]);
        assert!(
            (6.0..=10.0).contains(&gap),
            "explicit badge should sit ~8pt beside album title, got gap={gap:.1} (title={title:?}, badge={badge:?})"
        );

        // Long explicit title at narrow 560x520 stays within the viewport without pushing badge off-screen.
        let mut narrow = Lyra::new(crate::backend::Backend::mock(), Default::default());
        narrow.sync = true;
        narrow.boot();
        if let Some(Load::Ready(alb)) = narrow.albums.get_mut("album-0") {
            alb.title = "Midnight Arcade Extended Collector's Edition (Remastered Vol. IV)".into();
            alb.explicit = true;
        }
        narrow.go(Page::Album("album-0".into()));
        let mut nrt = Runtime::new(narrow, crate::ui::view, (560.0, 520.0), Env::default());
        nrt.frame(0.0);
        let n_badge = nrt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("hero-explicit"))
            .expect("narrow explicit badge")
            .rect;
        assert!(
            n_badge[0] + n_badge[2] <= 560.0,
            "narrow hero explicit badge must not overflow viewport: {n_badge:?}"
        );
    }

    #[test]
    fn playlist_tracklist_head_aligns_album_and_time_with_rows() {
        use rune::{Env, Runtime};

        let tracks = vec![
            Track {
                id: "al-1".into(),
                title: "Signal".into(),
                artist: "Neon Tides".into(),
                album: "Midnight Arcade".into(),
                duration_ms: 185_000,
                ..Default::default()
            },
            Track {
                id: "al-2".into(),
                title: "Halo".into(),
                artist: "Neon Tides".into(),
                album: "Midnight Arcade".into(),
                duration_ms: 210_000,
                ..Default::default()
            },
        ];
        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        app.playlists.insert(
            "p.align".into(),
            Load::Ready(lyra_core::Playlist {
                id: "p.align".into(),
                title: "Align Check".into(),
                curator: "You".into(),
                is_library: true,
                tracks,
                ..Default::default()
            }),
        );
        app.go(Page::Playlist("p.align".into()));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        // Reorderable (Manual) mode: Album header aligns with row album text.
        let elements = rt.elements();
        let hdr_album = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("tl-head-album"))
            .expect("album header")
            .rect;
        let row_album = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Midnight Arcade"))
            .expect("row album text")
            .rect;
        assert!(
            (hdr_album[0] - row_album[0]).abs() < 1.0,
            "reorderable Album header x ({:.1}) must match row album x ({:.1})",
            hdr_album[0],
            row_album[0]
        );

        // Switch to Title sort (non-reorderable): settle GLIDE motion and verify Album header
        // still aligns with row album text.
        rt.click("playlist-sort-btn");
        rt.frame(0.05);
        rt.click("playlist-sort-title");
        for _ in 0..30 {
            rt.frame(0.05);
        }
        let elements = rt.elements();
        let hdr_album = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("tl-head-album"))
            .expect("album header sorted")
            .rect;
        let row_album = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Midnight Arcade"))
            .expect("row album text sorted")
            .rect;
        assert!(
            (hdr_album[0] - row_album[0]).abs() < 1.0,
            "sorted Album header x ({:.1}) must match row album x ({:.1})",
            hdr_album[0],
            row_album[0]
        );
    }

    #[test]
    fn recent_searches_clear_pill_sits_beside_heading_and_clears_history() {
        use rune::{Env, Runtime};

        let mut app = Lyra::new(crate::backend::Backend::mock(), Default::default());
        app.sync = true;
        app.boot();
        app.recent_searches = vec!["Neon Tides".into(), "Ambient".into()];
        app.go(Page::Search);

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        let elems = rt.elements();
        let heading = elems
            .iter()
            .find(|e| e.text.as_deref() == Some("Recent searches"))
            .expect("Recent searches heading")
            .rect;
        let clear = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("recent-searches-clear"))
            .expect("recent-searches-clear")
            .rect;
        let gap = clear[0] - (heading[0] + heading[2]);
        assert!(
            (4.0..=32.0).contains(&gap),
            "Clear pill should sit snugly beside heading, got gap {gap:.1} (heading={heading:?}, clear={clear:?})"
        );

        rt.click("recent-searches-clear");
        rt.frame(0.1);
        assert!(rt.state.recent_searches.is_empty());
        assert!(rt.find("recent-searches-clear").is_none());
    }
}
