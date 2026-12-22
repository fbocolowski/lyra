//! Library destinations: Artists (two panes), Albums, Songs, Made for You.
//! Sort and filter run on the loaded lists. Apple's library calls have no sort parameter.

use std::sync::Arc;

use lyra_core::Track;
use rune::{Align, Color, Cursor, El, GrowthSpec, Side, TextEdit, VirtualFill, col, el, row, text};

use crate::app::{LibTab, Load, Lyra, Page};
use crate::icons;
use crate::queue::Start;
use crate::sort::{self, AlbumSort, ArtistSort, PlaylistsSort, PlaylistsViewMode, SongSort};
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, ItemRef, button_box, ic};
use crate::ui::menu::{self, MenuTarget};
use crate::ui::pages;

pub(super) fn page(s: &Lyra, tab: LibTab, w: f32, t: Theme) -> El {
    match tab {
        LibTab::Artists => artists(s, w, t),
        LibTab::MadeForYou => made_for_you(s, w, t),
        LibTab::Albums => albums(s, w, t),
        LibTab::Songs => songs(s, w, t),
        LibTab::Downloaded => super::downloads::page(s, w, t),
        LibTab::Recent => collection(
            s,
            "Recently added",
            ("item", "items"),
            &s.recent,
            "lib-recent",
            w,
            t,
            |s, i| s.recent.ready()?.get(i).map(ItemRef::from),
        ),
        LibTab::Playlists => playlists(s, w, t),
    }
}

struct Choice {
    key: &'static str,
    label: &'static str,
    active: bool,
    pick: fn(&mut Lyra),
}

const fn choice(
    key: &'static str,
    label: &'static str,
    active: bool,
    pick: fn(&mut Lyra),
) -> Choice {
    Choice {
        key,
        label,
        active,
        pick,
    }
}

fn count_label(n: usize, (singular, plural): (&str, &str)) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

#[allow(clippy::too_many_arguments)]
fn filtered_page<T>(
    tab: LibTab,
    title: &str,
    unit: (&str, &str),
    load: &Load<Vec<T>>,
    indices: Option<Arc<[usize]>>,
    filter: El,
    sort_label: &str,
    sort_desc: bool,
    keys: (&str, &str),
    empty: impl FnOnce() -> El,
    ready: impl FnOnce(&[T], Arc<[usize]>) -> El,
    t: Theme,
) -> El {
    let subtitle = indices.as_ref().map(|shown| count_label(shown.len(), unit));
    let body = match (load, indices) {
        (Load::Failed(err), _) => pages::failed(keys.0, err, t),
        (Load::Ready(all), _) if all.is_empty() => empty(),
        (_, Some(shown)) if shown.is_empty() => empty_filter(t),
        (Load::Ready(all), Some(shown)) => ready(all, shown),
        _ => pages::loading(keys.1, t),
    };
    let tools = row()
        .key(format!("lib-tools-{tab:?}"))
        .w_full()
        .flex_wrap()
        .gap(kit::TOOLBAR_GAP)
        .items_start()
        .child(filter)
        .child(sort_menu(tab, sort_label, sort_desc, t));
    shell(title, subtitle.as_deref(), Some(tools), body, t)
}

fn albums(s: &Lyra, w: f32, t: Theme) -> El {
    let c = s.library_sort.albums;
    let indices = s.lib_albums.ready().map(|all| {
        s.lib_view_cache.borrow_mut().albums(
            all,
            c,
            s.library_sort.albums_desc,
            &s.album_filter.text,
        )
    });
    let filter = filter_field(
        "filter-albums",
        &s.album_filter,
        |s| &mut s.album_filter,
        |s| s.album_filter = TextEdit::new(""),
        t,
    );
    filtered_page(
        LibTab::Albums,
        "Albums",
        ("album", "albums"),
        &s.lib_albums,
        indices,
        filter,
        c.label(),
        s.library_sort.albums_desc,
        ("lib-failed", "lib-loading"),
        || empty_library(&icons::ALBUM, t),
        |all, shown| {
            let count = shown.len();
            let ver = (
                c as u8,
                s.library_sort.albums_desc,
                s.album_filter.text.as_str(),
                s.lib_view_cache.borrow().generation(),
                all.as_ptr() as usize,
                all.len(),
                all.first().map(|a| a.id.as_str()),
                all.last().map(|a| a.id.as_str()),
                shown.as_ptr() as usize,
                count,
            );
            pages::virtual_card_grid("lib-albums", count, w, ver, t, move |s, i| {
                s.lib_albums
                    .ready()?
                    .get(*shown.get(i)?)
                    .map(ItemRef::Album)
            })
        },
        t,
    )
}

fn songs(s: &Lyra, w: f32, t: Theme) -> El {
    let c = s.library_sort.songs;
    let indices = s.lib_songs.ready().map(|all| {
        s.lib_view_cache
            .borrow_mut()
            .tracks(all, c, s.library_sort.songs_desc, &s.song_filter.text)
    });
    let filter = filter_field(
        "filter-songs",
        &s.song_filter,
        |s| &mut s.song_filter,
        |s| s.song_filter = TextEdit::new(""),
        t,
    );
    let subtitle = indices
        .as_ref()
        .map(|shown| count_label(shown.len(), ("song", "songs")));
    let body = match (&s.lib_songs, indices) {
        (Load::Failed(err), _) => pages::failed("songs-failed", err, t),
        (Load::Ready(all), _) if all.is_empty() => kit::empty_state(
            "no-songs",
            &icons::NOTE,
            "No songs in your library",
            "Add songs from Apple Music and they will appear here.",
            t,
        ),
        (_, Some(shown)) if shown.is_empty() => empty_filter(t),
        (Load::Ready(all), Some(shown)) => song_table(s, all, shown, w, t),
        _ => pages::loading("songs-loading", t),
    };
    let find_dups = kit::toolbar_btn(
        "btn-find-library-duplicates",
        Some(&kit::DUPLICATES_ICON),
        "Find Duplicates",
        t,
    )
    .on_press(|s: &mut Lyra| s.open_library_duplicates());
    let tools = row()
        .key("lib-tools-Songs")
        .w_full()
        .flex_wrap()
        .gap(kit::TOOLBAR_GAP)
        .items_start()
        .child(filter)
        .child(sort_menu(
            LibTab::Songs,
            c.label(),
            s.library_sort.songs_desc,
            t,
        ))
        .child(find_dups);
    shell("Songs", subtitle.as_deref(), Some(tools), body, t)
}

fn song_table(s: &Lyra, all: &[Track], indices: Arc<[usize]>, w: f32, t: Theme) -> El {
    let album_w = pages::album_col_width(w);
    let count = indices.len();
    let ver = (
        s.library_sort.songs as u8,
        s.library_sort.songs_desc,
        s.song_filter.text.as_str(),
        s.lib_view_cache.borrow().generation(),
        album_w.map(f32::to_bits),
        all.as_ptr() as usize,
        all.len(),
        all.first().map(|t| t.id.as_str()),
        all.last().map(|t| t.id.as_str()),
        indices.as_ptr() as usize,
        count,
    );
    let key_order = Arc::clone(&indices);
    let rows = col()
        .key("lib-songs-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            48.0,
            move |s: &Lyra, i, emit| {
                let tr = s
                    .lib_songs
                    .ready()
                    .and_then(|all| all.get(*key_order.get(i)?));
                match tr {
                    Some(tr) => kit::emit_indexed_key("row-", &tr.id, i, emit),
                    None => kit::emit_indexed_key("row-missing-", "", i, emit),
                }
            },
            move |s: &Lyra, i| {
                let Some(tr) = s
                    .lib_songs
                    .ready()
                    .and_then(|all| all.get(*indices.get(i)?))
                else {
                    return el();
                };
                let order = Arc::clone(&indices);
                pages::song_row(
                    s,
                    tr,
                    i,
                    true,
                    album_w,
                    true,
                    None,
                    t,
                    move |s: &mut Lyra| {
                        if let Some(lib) = s.lib_songs.ready() {
                            let queue: Vec<Track> =
                                order.iter().filter_map(|&k| lib.get(k).cloned()).collect();
                            s.play_tracks(queue, Start::Track(i));
                        }
                    },
                )
            },
        )
        .virtual_rows_version(ver)
        .virtual_overscan(1.0, 0.5)
        .virtual_fill(VirtualFill::Lazy);
    col()
        .key("lib-songs")
        .w_full()
        .gap(0.0)
        .child(songs_head(s, album_w, t))
        .child(rows)
}

fn songs_head(s: &Lyra, album_w: Option<f32>, t: Theme) -> El {
    let (sort, desc) = (s.library_sort.songs, s.library_sort.songs_desc);
    let col_hdr = |key: &'static str, lbl: &'static str, target: SongSort| {
        let on = sort == target;
        let color = if on { t.accent_text } else { t.text3 };
        row()
            .key(key)
            .h(30.0)
            .gap(4.0)
            .center_y()
            .role("button")
            .label(format!("Sort by {lbl}"))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover_group()
            .on_press(move |s: &mut Lyra| s.set_song_sort(target))
            .child(
                kit::label(
                    lbl,
                    if on {
                        theme::SMALL_STRONG
                    } else {
                        theme::SMALL
                    },
                    color,
                )
                .group_color(if on { t.accent_text } else { t.text }),
            )
            .child_opt(on.then(|| {
                kit::label(
                    if desc { "↓" } else { "↑" },
                    theme::SMALL_STRONG,
                    t.accent_text,
                )
            }))
    };
    // Song title and artist are stacked inside the same flex column, so group their sort
    // triggers tightly at the left edge instead of stranding an orphaned Artist header.
    let title_cell = row()
        .key("tl-title")
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(col_hdr("sort-col-title", "Song", SongSort::Title))
        .child(kit::label("/", theme::SMALL, t.text3.alpha(0.5)).a11y_hidden())
        .child(col_hdr("sort-col-artist", "Artist", SongSort::Artist));
    // Trailing alignment: `spacer(52) + gap(12) + time(56) = 120`, matching `song_row`'s
    // `row_mark(26) + gap(12) + more(26) + gap(12) + time(44) = 120` to the pixel while
    // leaving room for `"Time ↑"` inside the right-aligned Time header.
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
                .child(kit::label("#", theme::SMALL, t.text3)),
        )
        .child(title_cell)
        .child_opt(album_w.map(|aw| col_hdr("sort-col-album", "Album", SongSort::Album).w(aw)))
        .child(el().w(52.0))
        .child(
            col_hdr("sort-col-time", "Time", SongSort::Duration)
                .w(56.0)
                .justify_end(),
        )
}

fn artists(s: &Lyra, w: f32, t: Theme) -> El {
    let indices = s.lib_artists.ready().map(|all| {
        s.lib_view_cache.borrow_mut().artists(
            all,
            s.library_sort.artists,
            s.library_sort.artists_desc,
            &s.artist_filter.text,
        )
    });
    let filter = filter_field(
        "filter-artists",
        &s.artist_filter,
        |s| &mut s.artist_filter,
        |s| s.artist_filter = TextEdit::new(""),
        t,
    );
    filtered_page(
        LibTab::Artists,
        "Artists",
        ("artist", "artists"),
        &s.lib_artists,
        indices,
        filter,
        s.library_sort.artists.label(),
        s.library_sort.artists_desc,
        ("artists-failed", "artists-loading"),
        || {
            kit::empty_state(
                "no-artists",
                &icons::ARTIST,
                "No artists in your library",
                "Artists from your library albums will appear here.",
                t,
            )
        },
        |all, shown| artist_panes(s, all, &shown, w, t),
        t,
    )
}

fn artist_panes(s: &Lyra, all: &[lyra_core::Artist], shown: &[usize], w: f32, t: Theme) -> El {
    let stacked = w < 720.0;
    let list_w = if stacked { w } else { 248.0_f32.min(w * 0.36) };
    let detail_w = if stacked {
        w
    } else {
        (w - list_w - 21.0).max(180.0)
    };
    let selected = s
        .library_artist_id
        .as_deref()
        .filter(|id| shown.iter().any(|&i| all[i].id == *id));
    let mut list = col().key("artist-list").gap(1.0);
    list = if stacked {
        list.w_full()
    } else {
        list.w(list_w).shrink().pr(12.0)
    };
    let mut letter = "";
    for &idx in shown {
        let a = &all[idx];
        let next = sort::section_letter_str(&a.name);
        if next != letter {
            letter = next;
            list = list.child(
                el().key(format!("letter-{letter}"))
                    .w_full()
                    .pt(10.0)
                    .pb(2.0)
                    .px(8.0)
                    .child(kit::label(letter, theme::SIDEBAR_SECTION, t.text3)),
            );
        }
        let on = selected == Some(a.id.as_str());
        let id = a.id.clone();
        let mut r = row()
            .key(format!("lib-artist-{}", a.id))
            .w_full()
            .h(36.0)
            .px(8.0)
            .gap(10.0)
            .center_y()
            .radius(8.0)
            .role("button")
            .label(a.name.as_str())
            .focusable(true)
            .hover(if on { Color::TRANSPARENT } else { t.hover })
            .on_press(move |s: &mut Lyra| s.open_library_artist(&id))
            .child(kit::artwork(s, a.artwork.as_ref(), 28.0, 28.0, 14.0, t))
            .child(
                text(a.name.as_str())
                    .font(if on { theme::BODY_STRONG } else { theme::BODY })
                    .color(t.text)
                    .grow(1.0)
                    .shrink()
                    .truncate(),
            );
        if on {
            r = r.fill(t.glass.sel);
        }
        list = list.child(r);
    }
    if stacked {
        if s.lib_artist_detail_open
            && let Some(id) = selected
        {
            let back = row()
                .key("lib-artist-back")
                .h(30.0)
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(7.0)
                .role("button")
                .label("All Artists")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(t.hover)
                .press(t.press)
                .motion(theme::SNAP)
                .on_press(|s: &mut Lyra| s.lib_artist_detail_open = false)
                .child(ic(&icons::BACK, 13.0, t.accent_text))
                .child(kit::label("All Artists", theme::BODY_STRONG, t.accent_text));
            col()
                .key("artist-panes")
                .w_full()
                .gap(12.0)
                .items_start()
                .child(back)
                .child(artist_detail(s, id, detail_w, t))
        } else {
            col().key("artist-panes").w_full().child(list)
        }
    } else {
        let detail = match selected.or_else(|| shown.first().map(|&i| all[i].id.as_str())) {
            Some(id) => artist_detail(s, id, detail_w, t),
            None => empty_filter(t),
        };
        let detail_pane = el()
            .key("artist-detail-pane")
            .grow(1.0)
            .min_w(0.0)
            .pl(20.0)
            .border_sides([0.0, 0.0, 0.0, 1.0], t.sep_subtle)
            .child(detail);
        row()
            .key("artist-panes")
            .w_full()
            .gap(0.0)
            .child(list)
            .child(detail_pane)
    }
}

fn artist_detail(s: &Lyra, id: &str, w: f32, t: Theme) -> El {
    let artist = match s.lib_artist_detail.get(id) {
        Some(Load::Ready(artist)) => artist,
        Some(Load::Failed(err)) => return pages::failed("artist-lib-failed", err, t),
        _ => return pages::loading("artist-lib-loading", t),
    };
    let has_songs = !artist.top_songs.is_empty();
    let can_open_artist_page = s.can_open_library_artist_page(id, artist);
    let actions = (has_songs || can_open_artist_page).then(|| {
        let mut r = row()
            .key("lib-artist-actions")
            .w_full()
            .flex_wrap()
            .gap(10.0)
            .center_y();
        if has_songs {
            let play_id: Arc<str> = Arc::from(id);
            let shuffle_id = Arc::clone(&play_id);
            r = r
                .child(
                    kit::accent_btn("lib-artist-play", Some(&icons::PLAY), "Play", t).on_press(
                        move |s: &mut Lyra| s.play_artist_top_songs(&play_id, true, Start::Play),
                    ),
                )
                .child(
                    kit::accent_btn("lib-artist-shuffle", Some(&icons::SHUFFLE), "Shuffle", t)
                        .on_press(move |s: &mut Lyra| {
                            s.play_artist_top_songs(&shuffle_id, true, Start::Shuffle)
                        }),
                );
        }
        if can_open_artist_page {
            let lib_id = id.to_string();
            let artist_name = artist.name.clone();
            r = r.child(
                row()
                    .key("lib-artist-view-page")
                    .h(34.0)
                    .px(10.0)
                    .gap(4.0)
                    .center_y()
                    .radius(7.0)
                    .role("link")
                    .label("View Artist Page")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover(t.hover)
                    .press(t.press)
                    .motion(theme::SNAP)
                    .on_press(move |s: &mut Lyra| {
                        s.open_library_artist_page(&lib_id, &artist_name);
                    })
                    .child(kit::label(
                        "View Artist Page",
                        theme::BODY_STRONG,
                        t.accent_text,
                    ))
                    .child(ic(&icons::CHEVRON_RIGHT, 13.0, t.accent_text)),
            );
        }
        r
    });
    let header = col()
        .w_full()
        .gap(4.0)
        .child(kit::label_trunc(
            artist.name.as_str(),
            theme::PAGE_TITLE,
            t.text,
        ))
        .child(kit::label(
            artist.genre.as_deref().unwrap_or("Artist"),
            theme::BODY,
            t.text2,
        ));
    let mut column = col()
        .key("artist-detail")
        .w_full()
        .gap(16.0)
        .child(header)
        .child_opt(actions);
    if !artist.albums.is_empty() {
        column = column
            .child(kit::section_title("Albums", t))
            .child(pages::grid_iter(
                s,
                "lib-artist-albums",
                artist.albums.iter().map(ItemRef::Album),
                w,
                t,
            ));
    }
    if !artist.top_songs.is_empty() {
        let limit = artist.top_songs.len().min(60);
        let artist_id: Arc<str> = Arc::from(id);
        let mut songs = col().key("lib-artist-songs").w_full().gap(0.0);
        let album_w = pages::album_col_width(w);
        for (i, track) in artist.top_songs.iter().take(limit).enumerate() {
            let aid = Arc::clone(&artist_id);
            songs = songs.child(pages::song_row(
                s,
                track,
                i,
                true,
                album_w,
                true,
                None,
                t,
                move |s| {
                    s.play_artist_top_songs(&aid, true, Start::Track(i));
                },
            ));
        }
        column = column
            .child(kit::section_title("Songs", t))
            .child(songs)
            .child_opt(
                (artist.top_songs.len() > limit)
                    .then(|| kit::label("Open an album to see every song.", theme::SMALL, t.text3)),
            );
    }
    column
}

fn made_for_you(s: &Lyra, w: f32, t: Theme) -> El {
    let subtitle = s
        .made_for_you
        .ready()
        .map(|m| count_label(m.len(), ("mix", "mixes")));
    let heavy = (!s.heavy_rotation.is_empty()).then(|| {
        pages::shelf(
            s,
            "lib-heavy-rotation",
            "Heavy Rotation",
            &s.heavy_rotation,
            176.0,
            w,
            false,
            0,
            t,
        )
    });
    let body = match &s.made_for_you {
        Load::Ready(mixes) if mixes.is_empty() && heavy.is_none() => kit::empty_state(
            "no-mixes",
            &icons::MADE,
            "Nothing made for you yet",
            "Favourites Mix, Chill Mix and Replay show up here when Apple Music has them.",
            t,
        ),
        Load::Ready(mixes) => col()
            .w_full()
            .gap(28.0)
            .child_opt((!mixes.is_empty()).then(|| {
                pages::grid_iter(s, "lib-made", mixes.iter().map(ItemRef::Playlist), w, t)
            }))
            .child_opt(heavy),
        Load::Failed(err) => pages::failed("made-failed", err, t),
        _ => pages::loading("made-loading", t),
    };
    shell("Made for You", subtitle.as_deref(), None, body, t)
}

fn playlists(s: &Lyra, w: f32, t: Theme) -> El {
    let c = s.library_sort.playlists;
    let desc = s.library_sort.playlists_desc;
    let view_mode = s.library_sort.playlists_view;
    let indices = s.lib_playlists.ready().map(|all| {
        s.lib_view_cache
            .borrow_mut()
            .playlists(all, c, desc, &s.playlists_filter.text)
    });
    let subtitle = indices
        .as_ref()
        .map(|shown| count_label(shown.len(), ("playlist", "playlists")));
    let filter = filter_field(
        "filter-playlists",
        &s.playlists_filter,
        |s| &mut s.playlists_filter,
        |s| s.playlists_filter = TextEdit::new(""),
        t,
    );
    let tools = row()
        .key("lib-tools-Playlists")
        .w_full()
        .flex_wrap()
        .gap(kit::TOOLBAR_GAP)
        .items_start()
        .child(filter)
        .child(sort_menu(LibTab::Playlists, c.label(), desc, t))
        .child(playlists_view_toggle(view_mode, t));

    let body = match (&s.lib_playlists, indices) {
        (Load::Failed(err), _) => pages::failed("lib-failed", err, t),
        (Load::Ready(all), _) if all.is_empty() => empty_library(&icons::PLAYLIST, t),
        (_, Some(shown)) if shown.is_empty() => empty_filter(t),
        (Load::Ready(all), Some(shown)) => match view_mode {
            PlaylistsViewMode::Grid => {
                let count = shown.len();
                let ver = (
                    c as u8,
                    desc,
                    s.playlists_filter.text.as_str(),
                    s.lib_view_cache.borrow().generation(),
                    all.as_ptr() as usize,
                    all.len(),
                    all.first().map(|p| p.id.as_str()),
                    all.last().map(|p| p.id.as_str()),
                    shown.as_ptr() as usize,
                    count,
                );
                pages::virtual_card_grid("lib-playlists", count, w, ver, t, move |s, i| {
                    s.lib_playlists
                        .ready()?
                        .get(*shown.get(i)?)
                        .map(ItemRef::Playlist)
                })
            }
            PlaylistsViewMode::List => playlists_list(s, all, shown, t),
        },
        _ => pages::loading("lib-loading", t),
    };
    shell("Playlists", subtitle.as_deref(), Some(tools), body, t)
}

fn playlists_view_toggle(mode: PlaylistsViewMode, t: Theme) -> El {
    let seg_h = kit::TOOLBAR_H - kit::TOOLBAR_SEG_INSET * 2.0;
    let active_fill = if t.dark {
        Color::WHITE.alpha(0.12)
    } else {
        t.bg
    };
    let seg = |key: &'static str,
               icon: &'static rune::Icon,
               label: &'static str,
               target: PlaylistsViewMode| {
        let active = mode == target;
        let mut btn = row()
            .key(key)
            .w(32.0)
            .h(seg_h)
            .center()
            .radius(kit::TOOLBAR_SEG_R)
            .continuous_corners()
            .role("button")
            .label(label)
            .checked(active)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover(if active { Color::TRANSPARENT } else { t.hover })
            .press(t.press)
            .motion(theme::SNAP)
            .on_press(move |s: &mut Lyra| s.set_playlists_view(target))
            .child(ic(icon, 13.5, if active { t.accent_text } else { t.text2 }));
        if active {
            btn = btn.fill(active_fill).shadow(0.5, 2.0, t.shadow_soft);
        }
        btn
    };
    row()
        .key("playlists-view-toggle")
        .h(kit::TOOLBAR_H)
        .padding(kit::TOOLBAR_SEG_INSET)
        .gap(2.0)
        .center_y()
        .radius(kit::TOOLBAR_R)
        .continuous_corners()
        .fill(t.surface_alt)
        .border(t.hair, t.sep)
        .child(seg(
            "playlists-view-grid",
            &icons::VIEW_GRID,
            "Grid view",
            PlaylistsViewMode::Grid,
        ))
        .child(seg(
            "playlists-view-list",
            &icons::VIEW_LIST,
            "List view",
            PlaylistsViewMode::List,
        ))
}

fn playlists_list(s: &Lyra, all: &[lyra_core::Playlist], indices: Arc<[usize]>, t: Theme) -> El {
    let count = indices.len();
    let ver = (
        s.library_sort.playlists as u8,
        s.library_sort.playlists_desc,
        s.playlists_filter.text.as_str(),
        s.lib_view_cache.borrow().generation(),
        all.as_ptr() as usize,
        all.len(),
        all.first().map(|p| p.id.as_str()),
        all.last().map(|p| p.id.as_str()),
        indices.as_ptr() as usize,
        count,
        s.playlists.len(),
    );
    let key_order = Arc::clone(&indices);
    col()
        .key("lib-playlists-list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            60.0,
            move |s: &Lyra, i, emit| {
                let pl = s
                    .lib_playlists
                    .ready()
                    .and_then(|all| all.get(*key_order.get(i)?));
                match pl {
                    Some(pl) => kit::emit_indexed_key("playlists-list-row-", &pl.id, i, emit),
                    None => kit::emit_indexed_key("playlists-list-row-missing-", "", i, emit),
                }
            },
            move |s: &Lyra, i| {
                let Some(pl) = s
                    .lib_playlists
                    .ready()
                    .and_then(|all| all.get(*indices.get(i)?))
                else {
                    return el();
                };
                playlist_list_row(s, pl, i, t)
            },
        )
        .virtual_rows_version(ver)
        .virtual_overscan(1.0, 0.5)
        .virtual_fill(VirtualFill::Lazy)
}

fn playlist_list_row(s: &Lyra, p: &lyra_core::Playlist, i: usize, t: Theme) -> El {
    let mid = kit::matched_id("lib-playlists-list", &p.id);
    let subtitle = if !p.curator.trim().is_empty() {
        p.curator.as_str()
    } else if p.is_library {
        "Library Playlist"
    } else {
        "Playlist"
    };
    let track_count = if !p.tracks.is_empty() {
        Some(p.tracks.len())
    } else {
        s.playlists
            .get(&p.id)
            .and_then(Load::ready)
            .map(|loaded| loaded.tracks.len())
            .filter(|&n| n > 0)
    };
    let count_label = track_count.map(|n| {
        if n == 1 {
            "1 song".to_string()
        } else {
            format!("{n} songs")
        }
    });
    let more_key = format!("more-lib-pl-{}-{i}", p.id);
    let sec_anchor = more_key.clone();
    let sec_id = p.id.clone();
    let nav_id = p.id.clone();
    let nav_mid = mid.clone();

    let mut r = row()
        .key(format!("playlists-list-row-{}-{i}", p.id))
        .w_full()
        .h(60.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .hover_group()
        .hover(t.hover)
        .press(t.press)
        .role("button")
        .label(p.title.as_str())
        .focusable(true)
        .on_press(move |s: &mut Lyra| s.go_from(Page::Playlist(nav_id.clone()), nav_mid.clone()))
        .on_secondary_press(move |s: &mut Lyra, _, tx: &mut rune::Tx| {
            menu::open(
                s,
                tx,
                MenuTarget::Playlist(sec_id.clone()),
                sec_anchor.clone(),
            );
        })
        .child(
            el().pin(Some(10.0), None, Some(10.0), Some(0.0))
                .h(t.hair)
                .fill(t.sep_subtle)
                .a11y_hidden(),
        )
        .child(
            kit::playlist_artwork(s, p, 44.0, 44.0, 6.0, t)
                .matched(mid)
                .matched_motion(theme::FLIGHT),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(kit::label_trunc(
                    p.title.as_str(),
                    theme::BODY_STRONG,
                    t.text,
                ))
                .child(kit::label_trunc(subtitle, theme::SMALL, t.text2)),
        )
        .child_opt(count_label.map(|lbl| kit::label(lbl, theme::SMALL, t.text3)))
        .child(
            menu::more_button(
                more_key,
                "Playlist options",
                28.0,
                MenuTarget::Playlist(p.id.clone()),
                t.text2,
                t,
            )
            .radius(6.0)
            .group_opacity(0.0, 1.0),
        )
        .child(ic(&icons::CHEVRON_RIGHT, 13.0, t.text3));
    if !i.is_multiple_of(2) {
        r = r.fill(t.row_alt);
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn collection<T>(
    s: &Lyra,
    title: &str,
    unit: (&str, &str),
    load: &Load<Vec<T>>,
    key: &'static str,
    w: f32,
    t: Theme,
    item_at: impl for<'a> Fn(&'a Lyra, usize) -> Option<ItemRef<'a>> + Clone + 'static,
) -> El {
    let subtitle = load.ready().map(|v| count_label(v.len(), unit));
    let body = match load {
        Load::Ready(list) if list.is_empty() => empty_library(&icons::ALBUM, t),
        Load::Ready(list) => {
            let count = list.len();
            let ver = (
                list.as_ptr() as usize,
                count,
                item_at(s, 0).map(ItemRef::id),
                item_at(s, count.saturating_sub(1)).map(ItemRef::id),
            );
            pages::virtual_card_grid(key, count, w, ver, t, item_at)
        }
        Load::Failed(err) => pages::failed("lib-failed", err, t),
        _ => pages::loading("lib-loading", t),
    };
    shell(title, subtitle.as_deref(), None, body, t)
}

fn shell(title: &str, subtitle: Option<&str>, tools: Option<El>, body: El, t: Theme) -> El {
    col()
        .key("library")
        .w_full()
        .gap(16.0)
        .child(pages::page_header(title, subtitle, t))
        .child_opt(tools)
        .child(body)
}

fn filter_field(
    key: &'static str,
    edit: &TextEdit,
    on_edit: impl Fn(&mut Lyra) -> &mut TextEdit + 'static,
    on_clear: impl Fn(&mut Lyra) + 'static,
    t: Theme,
) -> El {
    let input_key = format!("{key}-input");
    let clear_key = format!("{key}-clear");
    kit::toolbar_filter(
        key, &input_key, &clear_key, "Filter", "Filter", edit, on_edit, on_clear, t,
    )
    .w(220.0)
    .max_w(260.0)
}

fn sort_menu(tab: LibTab, label: &str, desc: bool, t: Theme) -> El {
    kit::toolbar_sort_btn(&format!("sort-btn-{tab:?}"), label, desc, t)
        .on_press(move |s: &mut Lyra| s.toggle_sort_menu(tab))
}

fn sort_choices(s: &Lyra, tab: LibTab) -> Vec<Choice> {
    match tab {
        LibTab::Albums => {
            let c = s.library_sort.albums;
            vec![
                choice("sort-album-title", "Title", c == AlbumSort::Title, |s| {
                    s.set_album_sort(AlbumSort::Title)
                }),
                choice("sort-album-artist", "Artist", c == AlbumSort::Artist, |s| {
                    s.set_album_sort(AlbumSort::Artist)
                }),
                choice(
                    "sort-album-added",
                    "Recently Added",
                    c == AlbumSort::RecentlyAdded,
                    |s| s.set_album_sort(AlbumSort::RecentlyAdded),
                ),
                choice(
                    "sort-album-released",
                    "Release Date",
                    c == AlbumSort::ReleaseDate,
                    |s| s.set_album_sort(AlbumSort::ReleaseDate),
                ),
            ]
        }
        LibTab::Songs => {
            let c = s.library_sort.songs;
            vec![
                choice("sort-song-title", "Title", c == SongSort::Title, |s| {
                    s.set_song_sort(SongSort::Title)
                }),
                choice("sort-song-artist", "Artist", c == SongSort::Artist, |s| {
                    s.set_song_sort(SongSort::Artist)
                }),
                choice("sort-song-album", "Album", c == SongSort::Album, |s| {
                    s.set_song_sort(SongSort::Album)
                }),
                choice(
                    "sort-song-duration",
                    "Duration",
                    c == SongSort::Duration,
                    |s| s.set_song_sort(SongSort::Duration),
                ),
                choice(
                    "sort-song-added",
                    "Date Added",
                    c == SongSort::DateAdded,
                    |s| s.set_song_sort(SongSort::DateAdded),
                ),
            ]
        }
        LibTab::Playlists => {
            let c = s.library_sort.playlists;
            vec![
                choice(
                    "sort-playlists-default",
                    "Default",
                    c == PlaylistsSort::Default,
                    |s| s.set_playlists_sort(PlaylistsSort::Default),
                ),
                choice(
                    "sort-playlists-title",
                    "Title",
                    c == PlaylistsSort::Title,
                    |s| s.set_playlists_sort(PlaylistsSort::Title),
                ),
                choice(
                    "sort-playlists-curator",
                    "Curator",
                    c == PlaylistsSort::Curator,
                    |s| s.set_playlists_sort(PlaylistsSort::Curator),
                ),
            ]
        }
        LibTab::Artists => vec![choice("sort-artist-name", "Name", true, |s| {
            s.set_artist_sort(ArtistSort::Name)
        })],
        _ => Vec::new(),
    }
}

/// Floating Sort By popover anchored below the active library tab's sort button.
pub fn sort_popover(s: &Lyra, t: Theme) -> Option<El> {
    let tab = s.sort_menu?;
    if s.page != Page::Library(tab) || s.fullscreen || s.mini.active {
        return None;
    }
    let choices = sort_choices(s, tab);
    if choices.is_empty() {
        return None;
    }
    let mut menu = col().min_w(188.0).padding(4.0);
    for c in choices {
        menu = menu.child(
            row()
                .key(c.key)
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .role("menuitemradio")
                .label(c.label)
                .checked(c.active)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(t.glass.hover)
                .press(t.press)
                .on_press(c.pick)
                .child(
                    kit::label(
                        c.label,
                        if c.active {
                            theme::SMALL_STRONG
                        } else {
                            theme::SMALL
                        },
                        if c.active { t.accent_text } else { t.text },
                    )
                    .grow(1.0),
                )
                .child_opt(c.active.then(|| ic(&icons::CHECK, 12.0, t.accent_text))),
        );
    }
    Some(kit::anchored_popover(
        menu,
        &format!("sort-menu-{tab:?}"),
        Some("Sort options"),
        10.0,
        format!("sort-btn-{tab:?}"),
        Side::Bottom,
        Align::Start,
        6.0,
        Some((0.06, 0.95)),
        t,
        |s: &mut Lyra| s.sort_menu = None,
    ))
}

fn empty_library(icon: &'static rune::Icon, t: Theme) -> El {
    kit::empty_state(
        "lib-empty",
        icon,
        "Nothing here yet",
        "Browse Home or Search to add music to your library.",
        t,
    )
}

fn empty_filter(t: Theme) -> El {
    kit::empty_state(
        "lib-filter-empty",
        &icons::SEARCH,
        "No matches",
        "Try a different filter.",
        t,
    )
}

pub fn hero_library(in_library: bool, t: Theme, on_add: impl Fn(&mut Lyra) + 'static) -> El {
    if in_library {
        kit::secondary_btn("hero-library", Some(&icons::CHECK), "In Library", t)
            .role("status")
            .label("In Library")
    } else {
        kit::secondary_btn("hero-add", Some(&icons::PLUS), "Add", t)
            .label("Add to Library")
            .on_press(on_add)
    }
}

pub fn row_mark(s: &Lyra, track: &Track, t: Theme) -> El {
    let id = track.id.trim();
    if id.is_empty() {
        return el().size(26.0, 26.0);
    }
    if s.track_in_library(track) {
        return el()
            .key(format!("in-lib-{id}"))
            .size(26.0, 26.0)
            .center()
            .role("status")
            .label("In Library")
            .child(ic(&icons::CHECK, 13.0, t.text3));
    }
    let track = track.clone();
    button_box(&format!("add-lib-{id}"), 26.0, 26.0, 5.0, "Add to Library")
        .group_opacity(0.0, 1.0)
        .hover(t.hover)
        .press(t.press)
        .on_press(move |s: &mut Lyra| s.add_track_to_library(&track))
        .child(ic(&icons::PLUS, 14.0, t.text2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;
    use lyra_core::Album;
    use rune::{Env, Runtime};

    #[test]
    fn virtualized_library_songs_and_albums_mount_bounded_window() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.lib_songs = Load::Ready(
            (0..300)
                .map(|i| Track {
                    id: format!("s{i:03}"),
                    title: format!("Track {i:03}"),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    duration_ms: 180_000,
                    ..Default::default()
                })
                .collect(),
        );
        app.lib_albums = Load::Ready(
            (0..120)
                .map(|i| Album {
                    id: format!("a{i:03}"),
                    title: format!("Album {i:03}"),
                    artist: "Artist".into(),
                    ..Default::default()
                })
                .collect(),
        );
        app.go(Page::Library(LibTab::Songs));
        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        let mounted_songs = rt
            .elements()
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("row-s")))
            .count();
        assert!(
            mounted_songs > 0 && mounted_songs < 80,
            "expected bounded song window, got {mounted_songs}"
        );
        rt.click("row-s000-0");
        assert_eq!(rt.state.now.as_ref().map(|t| t.id.as_str()), Some("s000"));

        rt.click("nav-albums");
        rt.frame(0.05);
        rt.frame(0.05);
        let mounted_albums = rt
            .elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("card-lib-albums-"))
            })
            .count();
        assert!(
            mounted_albums > 0 && mounted_albums < 60,
            "expected bounded album grid window, got {mounted_albums}"
        );
    }

    #[test]
    fn playlists_page_toggles_grid_and_list_views_filters_sorts_and_navigates() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.lib_playlists = Load::Ready(vec![
            lyra_core::Playlist {
                id: "pl-z".into(),
                title: "Zenith Mix".into(),
                curator: "Apple Music".into(),
                is_library: true,
                tracks: vec![Track {
                    id: "t1".into(),
                    title: "One".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            lyra_core::Playlist {
                id: "pl-a".into(),
                title: "After Hours".into(),
                curator: String::new(),
                is_library: true,
                ..Default::default()
            },
        ]);
        app.go(Page::Library(LibTab::Playlists));
        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);

        // Default is Grid view with cards mounted
        assert_eq!(
            rt.state.library_sort.playlists_view,
            PlaylistsViewMode::Grid
        );
        assert!(rt.find("playlists-view-grid").is_some());
        assert!(rt.find("playlists-view-list").is_some());
        assert!(
            rt.elements().iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("card-lib-playlists-pl-z"))
            }),
            "expected playlist card in grid view"
        );

        // Switch to List view
        rt.click("playlists-view-list");
        rt.frame(0.05);
        assert_eq!(
            rt.state.library_sort.playlists_view,
            PlaylistsViewMode::List
        );
        assert!(rt.find("playlists-list-row-pl-z-0").is_some());
        assert!(rt.find("playlists-list-row-pl-a-1").is_some());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Library Playlist")),
            "expected Library Playlist fallback subtitle for empty curator"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("1 song")),
            "expected track count label when known"
        );

        // Sort by Title puts After Hours first
        rt.click("sort-btn-Playlists");
        rt.frame(0.05);
        rt.click("sort-playlists-title");
        rt.frame(0.05);
        assert!(rt.find("playlists-list-row-pl-a-0").is_some());
        assert!(rt.find("playlists-list-row-pl-z-1").is_some());

        // Filter to Zenith shows only Zenith Mix
        rt.update(|s, _| s.playlists_filter = TextEdit::new("zenith"));
        rt.frame(0.05);
        assert!(rt.find("playlists-list-row-pl-z-0").is_some());
        assert!(rt.find("playlists-list-row-pl-a-0").is_none());
        assert!(rt.find("filter-playlists-clear").is_some());

        // Switch back to Grid view cleanly
        rt.click("playlists-view-grid");
        rt.frame(0.05);
        assert_eq!(
            rt.state.library_sort.playlists_view,
            PlaylistsViewMode::Grid
        );
        assert!(rt.find("playlists-list-row-pl-z-0").is_none());

        // Switch to List view and click row to navigate to Playlist page
        rt.click("playlists-view-list");
        rt.frame(0.05);
        rt.click("playlists-list-row-pl-z-0");
        rt.frame(0.05);
        assert_eq!(rt.state.page, Page::Playlist("pl-z".into()));
    }

    #[test]
    fn songs_tab_sorting_by_date_added_changes_rendered_row_order_and_toggles_direction() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        // Deliberately order titles inversely to date_added so Title asc != DateAdded desc.
        app.lib_songs = Load::Ready(vec![
            Track {
                id: "s-newest".into(),
                title: "Zebra".into(),
                artist: "Artist C".into(),
                album: "Album New".into(),
                duration_ms: 200_000,
                date_added: Some("2026-04-01T12:00:00Z".into()),
                ..Default::default()
            },
            Track {
                id: "s-middle".into(),
                title: "Middle".into(),
                artist: "Artist B".into(),
                album: "Album Mid".into(),
                duration_ms: 190_000,
                date_added: Some("2024-06-15T12:00:00Z".into()),
                ..Default::default()
            },
            Track {
                id: "s-oldest".into(),
                title: "Alpha".into(),
                artist: "Artist A".into(),
                album: "Album Old".into(),
                duration_ms: 180_000,
                date_added: Some("2022-01-10T12:00:00Z".into()),
                ..Default::default()
            },
        ]);
        app.go(Page::Library(LibTab::Songs));
        let mut rt = Runtime::new(app, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);

        // Default sort is Title ascending: Alpha (0), Middle (1), Zebra (2).
        assert_eq!(rt.state.library_sort.songs, SongSort::Title);
        assert!(!rt.state.library_sort.songs_desc);
        assert!(rt.find("row-s-oldest-0").is_some());
        assert!(rt.find("row-s-middle-1").is_some());
        assert!(rt.find("row-s-newest-2").is_some());

        // Click Sort By -> Date Added: starts descending (newest first).
        rt.click("sort-btn-Songs");
        rt.frame(0.05);
        assert!(rt.find("sort-menu-Songs").is_some());
        rt.click("sort-song-added");
        rt.frame(0.05);
        assert_eq!(rt.state.library_sort.songs, SongSort::DateAdded);
        assert!(rt.state.library_sort.songs_desc);
        assert!(rt.find("row-s-newest-0").is_some());
        assert!(rt.find("row-s-middle-1").is_some());
        assert!(rt.find("row-s-oldest-2").is_some());

        // Click Date Added again: toggles to ascending (oldest first).
        rt.click("sort-btn-Songs");
        rt.frame(0.05);
        rt.click("sort-song-added");
        rt.frame(0.05);
        assert_eq!(rt.state.library_sort.songs, SongSort::DateAdded);
        assert!(!rt.state.library_sort.songs_desc);
        assert!(rt.find("row-s-oldest-0").is_some());
        assert!(rt.find("row-s-middle-1").is_some());
        assert!(rt.find("row-s-newest-2").is_some());

        // Even when Apple omits `dateAdded` on every track (arrival order is newest-first from
        // `sort=-dateAdded`), choosing Date Added still changes rendered order away from Title
        // ascending and toggling flips it.
        rt.update(|s, _| {
            s.library_sort.songs = SongSort::Title;
            s.library_sort.songs_desc = false;
            s.lib_songs = Load::Ready(vec![
                Track {
                    id: "u-newest".into(),
                    title: "Zebra".into(),
                    artist: "Artist".into(),
                    album: "Alb".into(),
                    duration_ms: 180_000,
                    date_added: None,
                    ..Default::default()
                },
                Track {
                    id: "u-oldest".into(),
                    title: "Alpha".into(),
                    artist: "Artist".into(),
                    album: "Alb".into(),
                    duration_ms: 180_000,
                    date_added: None,
                    ..Default::default()
                },
            ]);
            s.lib_view_cache.get_mut().clear();
        });
        rt.frame(0.05);
        assert!(rt.find("row-u-oldest-0").is_some());
        assert!(rt.find("row-u-newest-1").is_some());

        rt.click("sort-btn-Songs");
        rt.frame(0.05);
        rt.click("sort-song-added");
        rt.frame(0.05);
        assert!(rt.find("row-u-newest-0").is_some());
        assert!(rt.find("row-u-oldest-1").is_some());

        rt.click("sort-btn-Songs");
        rt.frame(0.05);
        rt.click("sort-song-added");
        rt.frame(0.05);
        assert!(rt.find("row-u-oldest-0").is_some());
        assert!(rt.find("row-u-newest-1").is_some());
    }

    #[test]
    fn songs_header_columns_align_with_rows_and_toolbar_controls_are_32pt() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.lib_songs = Load::Ready(vec![Track {
            id: "s-align".into(),
            title: "Cascade".into(),
            artist: "Aurelie Vance".into(),
            album: "Glass Gardens".into(),
            duration_ms: 154_000,
            in_library: true,
            ..Default::default()
        }]);
        app.go(Page::Library(LibTab::Songs));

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

        // Unified 32 pt toolbar control heights
        for key in [
            "filter-songs",
            "sort-btn-Songs",
            "btn-find-library-duplicates",
        ] {
            let rect = rect_of(key);
            assert!(
                (rect[3] - kit::TOOLBAR_H).abs() < 0.5,
                "{key} height should be 32pt, got {:.1}",
                rect[3]
            );
        }

        // Artist sort trigger sits beside Song, not stranded near Album
        let song_hdr = rect_of("sort-col-title");
        let artist_hdr = rect_of("sort-col-artist");
        let album_hdr = rect_of("sort-col-album");
        let time_hdr = rect_of("sort-col-time");
        assert!(
            artist_hdr[0] - (song_hdr[0] + song_hdr[2]) < 32.0,
            "Artist header should sit next to Song header, not orphaned far right: song={song_hdr:?} artist={artist_hdr:?}"
        );
        assert!(
            album_hdr[0] - (artist_hdr[0] + artist_hdr[2]) > 200.0,
            "Artist header must not crowd Album header"
        );

        // Album header left edge aligns with row album text left edge; Time header right edge
        // aligns with row duration right edge.
        let row_album = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Glass Gardens"))
            .expect("row album text")
            .rect;
        let row_time = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("2:34"))
            .expect("row duration text")
            .rect;
        assert!(
            (album_hdr[0] - row_album[0]).abs() < 1.0,
            "Album header x ({:.1}) must match row album x ({:.1})",
            album_hdr[0],
            row_album[0]
        );
        assert!(
            ((time_hdr[0] + time_hdr[2]) - (row_time[0] + row_time[2])).abs() < 1.5,
            "Time header right ({:.1}) must match row time right ({:.1})",
            time_hdr[0] + time_hdr[2],
            row_time[0] + row_time[2]
        );
    }

    #[test]
    fn playlists_toolbar_controls_are_32pt_and_favorite_songs_uses_signature_cover() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Library(LibTab::Playlists));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);

        let elements = rt.elements();
        for key in [
            "filter-playlists",
            "sort-btn-Playlists",
            "playlists-view-toggle",
        ] {
            let rect = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect;
            assert!(
                (rect[3] - kit::TOOLBAR_H).abs() < 0.5,
                "{key} height should be 32pt, got {:.1}",
                rect[3]
            );
        }

        assert!(
            elements.iter().any(|e| {
                e.key.as_deref() == Some("art")
                    && e.path.contains("pl-fav")
                    && e.label.as_deref() == Some("Favorite Songs")
            }),
            "Favorite Songs card should render signature Favorite Songs artwork"
        );
    }

    #[test]
    fn sort_by_popover_floats_without_shifting_songs_list() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Library(LibTab::Songs));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        let y_before = rt.presented("lib-songs").expect("songs list").0[1];
        rt.click("sort-btn-Songs");
        rt.frame(0.05);
        assert!(rt.find("sort-menu-Songs").is_some());

        let y_after = rt.presented("lib-songs").expect("songs list after open").0[1];
        assert!(
            (y_before - y_after).abs() < 0.5,
            "opening Sort By popover must not shift songs list vertically: before={y_before}, after={y_after}"
        );
    }

    #[test]
    fn library_artists_detail_pane_has_actions_and_artist_page_link() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Library(LibTab::Artists));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("artist-detail-pane").is_some());
        assert!(rt.find("lib-artist-play").is_some());
        assert!(rt.find("lib-artist-shuffle").is_some());
        assert!(rt.find("lib-artist-view-page").is_some());

        rt.click("lib-artist-play");
        rt.frame(0.05);
        assert!(rt.state.now.is_some());

        rt.click("lib-artist-view-page");
        rt.frame(0.05);
        assert!(matches!(rt.state.page, Page::Artist(_)));
    }

    #[test]
    fn library_artist_with_r_scoped_id_shows_view_artist_page_via_catalog_id_and_fallback() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        let lib_artist = lyra_core::Artist {
            id: "r.de27G5s".into(),
            catalog_id: Some("artist-0".into()),
            name: "Neon Tides".into(),
            ..Default::default()
        };
        app.lib_artists = Load::Ready(vec![lib_artist.clone()]);
        app.lib_artist_detail
            .insert("r.de27G5s".into(), Load::Ready(lib_artist));
        app.library_artist_id = Some("r.de27G5s".into());
        app.go(Page::Library(LibTab::Artists));

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);
        assert!(rt.find("lib-artist-view-page").is_some());
        rt.click("lib-artist-view-page");
        rt.frame(0.1);
        assert_eq!(rt.state.page, Page::Artist("artist-0".into()));

        // Even when catalog_id is absent (e.g. cached pre-fix snapshot), View Artist Page
        // still renders and resolves via catalog search fallback.
        let mut app2 = Lyra::new(Backend::mock(), Saved::default());
        app2.sync = true;
        app2.boot();
        let bare_artist = lyra_core::Artist {
            id: "r.BiDYkLr".into(),
            catalog_id: None,
            name: "Neon Tides".into(),
            ..Default::default()
        };
        app2.lib_artists = Load::Ready(vec![bare_artist.clone()]);
        app2.lib_artist_detail
            .insert("r.BiDYkLr".into(), Load::Ready(bare_artist));
        app2.library_artist_id = Some("r.BiDYkLr".into());
        app2.go(Page::Library(LibTab::Artists));

        let mut rt2 = Runtime::new(app2, crate::ui::view, (1440.0, 900.0), Env::default());
        rt2.frame(0.0);
        rt2.frame(0.1);
        assert!(rt2.find("lib-artist-view-page").is_some());
        rt2.click("lib-artist-view-page");
        rt2.frame(0.2);
        assert_eq!(rt2.state.page, Page::Artist("artist-0".into()));

        // Ambiguous / non-matching artist name must NOT navigate to or cache an unrelated artist.
        let mut app3 = Lyra::new(Backend::mock(), Saved::default());
        app3.sync = true;
        app3.boot();
        let unmatched = lyra_core::Artist {
            id: "r.unmatched".into(),
            catalog_id: None,
            name: "Nonexistent Artist Name".into(),
            ..Default::default()
        };
        app3.lib_artists = Load::Ready(vec![unmatched.clone()]);
        app3.lib_artist_detail
            .insert("r.unmatched".into(), Load::Ready(unmatched));
        app3.library_artist_id = Some("r.unmatched".into());
        app3.go(Page::Library(LibTab::Artists));
        app3.open_library_artist_page("r.unmatched", "Nonexistent Artist Name");
        assert_eq!(app3.page, Page::Library(LibTab::Artists));
        assert!(app3.library_artist_catalog_id("r.unmatched").is_none());

        // Offline mode hides unresolved network-dependent View Artist Page actions and rejects r.* track IDs.
        let mut offline = Lyra::new(Backend::mock(), Saved::default());
        offline.sync = true;
        offline.boot();
        offline.offline_mode = true;
        let off_artist = lyra_core::Artist {
            id: "r.off".into(),
            catalog_id: None,
            name: "Neon Tides".into(),
            top_songs: vec![Track {
                id: "1700000100".into(),
                artist: "Neon Tides".into(),
                artist_id: Some("r.off".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!offline.can_open_track_artist(&off_artist.top_songs[0]));
        assert!(!offline.can_open_library_artist_page("r.off", &off_artist));
    }

    #[test]
    fn songs_header_stays_aligned_on_every_frame_when_queue_and_lyrics_drawers_open() {
        let check_alignment = |rt: &mut Runtime<Lyra>, label: &str, expect_inspector: bool| {
            for step in 0..8 {
                rt.frame(0.04);
                let elems = rt.elements();
                let hdr = elems
                    .iter()
                    .find(|e| e.key.as_deref() == Some("tl-head") && !e.exiting)
                    .expect("tl-head")
                    .rect;
                let alb_h = elems
                    .iter()
                    .find(|e| e.key.as_deref() == Some("sort-col-album") && !e.exiting)
                    .map(|e| e.rect);
                let alb_r = elems
                    .iter()
                    .find(|e| {
                        e.key
                            .as_deref()
                            .is_some_and(|k| k.starts_with("row-album-"))
                            && !e.exiting
                    })
                    .map(|e| e.rect);
                assert_eq!(
                    alb_h.is_some(),
                    alb_r.is_some(),
                    "{label} frame {step}: Album header presence ({:?}) disagreed with row ({:?})",
                    alb_h.is_some(),
                    alb_r.is_some()
                );
                if let (Some(h), Some(r)) = (alb_h, alb_r) {
                    assert!(
                        (h[0] - r[0]).abs() < 1.0,
                        "{label} frame {step}: Album header x ({:.1}) diverged from row x ({:.1})",
                        h[0],
                        r[0]
                    );
                }
                if expect_inspector {
                    let inspector = elems
                        .iter()
                        .find(|e| {
                            e.key
                                .as_deref()
                                .is_some_and(|k| k.starts_with("inspector-"))
                                && !e.exiting
                        })
                        .expect("inspector")
                        .rect;
                    assert!(
                        hdr[0] + hdr[2] <= inspector[0] + 1.0,
                        "{label} frame {step}: tl-head right ({:.1}) overlapped inspector x ({:.1})",
                        hdr[0] + hdr[2],
                        inspector[0]
                    );
                }
            }
        };

        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Library(LibTab::Songs));
        let mut rt = Runtime::new(app, crate::ui::view, (1365.0, 853.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        // Closed -> Queue -> Closed
        rt.click("queue-toggle");
        check_alignment(&mut rt, "closed->queue", true);
        rt.click("queue-toggle");
        check_alignment(&mut rt, "queue->closed", false);

        // Closed -> Lyrics -> Closed
        rt.click("lyrics-toggle");
        check_alignment(&mut rt, "closed->lyrics", true);
        rt.click("lyrics-toggle");
        check_alignment(&mut rt, "lyrics->closed", false);

        // Sidebar collapse -> expand
        rt.click("toggle-sidebar");
        check_alignment(&mut rt, "sidebar-collapse", false);
        rt.click("toggle-sidebar");
        check_alignment(&mut rt, "sidebar-expand", false);

        // Crossing the 660pt album-column breakpoint: Queue hides Album in BOTH header and rows.
        let mut narrow = Lyra::new(Backend::mock(), Saved::default());
        narrow.sync = true;
        narrow.boot();
        narrow.go(Page::Library(LibTab::Songs));
        let mut rt_bp = Runtime::new(narrow, crate::ui::view, (1180.0, 800.0), Env::default());
        rt_bp.frame(0.0);
        rt_bp.frame(0.1);
        check_alignment(&mut rt_bp, "breakpoint-before", false);
        rt_bp.click("queue-toggle");
        check_alignment(&mut rt_bp, "breakpoint-queue-open", true);
        rt_bp.click("queue-toggle");
        check_alignment(&mut rt_bp, "breakpoint-queue-close", false);
    }

    #[test]
    fn narrow_library_artists_shows_list_then_detail_with_back_button() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Library(LibTab::Artists));

        let mut rt = Runtime::new(app, crate::ui::view, (640.0, 700.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        // Initially stacked narrow view shows the artist list, NOT detail buried below it.
        assert!(rt.find("artist-list").is_some());
        assert!(rt.find("artist-detail").is_none());
        assert!(rt.find("lib-artist-back").is_none());

        // Clicking an artist reveals their detail view with an All Artists back button.
        let first_artist_key = rt
            .elements()
            .into_iter()
            .find_map(|e| {
                e.key
                    .filter(|k| k.starts_with("lib-artist-") && k != "lib-artist-back")
            })
            .expect("first library artist row");
        rt.click(&first_artist_key);
        rt.frame(0.1);
        assert!(rt.find("artist-detail").is_some());
        assert!(rt.find("lib-artist-back").is_some());
        assert!(rt.find("artist-list").is_none());

        // Clicking All Artists returns cleanly to the list.
        rt.click("lib-artist-back");
        rt.frame(0.1);
        assert!(rt.find("artist-list").is_some());
        assert!(rt.find("artist-detail").is_none());
    }
}
