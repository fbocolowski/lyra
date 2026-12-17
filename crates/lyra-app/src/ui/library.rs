//! Library destinations: Artists (two panes), Albums, Songs, Made for You.
//! Sort and filter run on the loaded lists. Apple's library calls have no sort parameter.

use std::sync::Arc;

use lyra_core::Track;
use rune::{Color, El, col, el, row, text, text_input};

use crate::app::{LibTab, Load, Lyra};
use crate::icons;
use crate::queue::Start;
use crate::sort::{self, AlbumSort, ArtistSort, SongSort};
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ItemRef, ic, icon_btn};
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
            &s.recent,
            |items| items.iter().map(ItemRef::from).collect(),
            "lib-recent",
            w,
            t,
        ),
        LibTab::Playlists => collection(
            s,
            "Playlists",
            &s.lib_playlists,
            |items| items.iter().map(ItemRef::Playlist).collect(),
            "lib-playlists",
            w,
            t,
        ),
    }
}

fn albums(s: &Lyra, w: f32, t: Theme) -> El {
    let indices = s.lib_albums.ready().map(|albums| {
        s.lib_view_cache.borrow_mut().albums(
            albums,
            s.library_sort.albums,
            s.library_sort.albums_desc,
            &s.album_filter.text,
        )
    });
    let subtitle = indices
        .as_ref()
        .map(|shown| format!("{} albums", shown.len()));
    let body = match (&s.lib_albums, indices.as_ref()) {
        (Load::Failed(err), _) => pages::failed("lib-failed", err, t),
        (Load::Ready(all), _) if all.is_empty() => empty_library(&icons::ALBUM, t),
        (_, Some(shown)) if shown.is_empty() => empty_filter(t),
        (Load::Ready(all), Some(shown)) => {
            let items: Vec<ItemRef<'_>> = shown.iter().map(|&i| ItemRef::Album(&all[i])).collect();
            pages::grid_refs(s, "lib-albums", &items, w, t)
        }
        _ => pages::loading("lib-loading", t),
    };
    shell(
        "Albums",
        subtitle.as_deref(),
        Some(tool_row(
            LibTab::Albums,
            filter_field(
                "filter-albums",
                &s.album_filter,
                |s| &mut s.album_filter,
                |s| s.album_filter = rune::TextEdit::new(""),
                t,
            ),
            sort_menu(
                s,
                LibTab::Albums,
                &album_choices(s),
                s.library_sort.albums.label(),
                s.library_sort.albums_desc,
                t,
            ),
        )),
        body,
        t,
    )
}

fn songs(s: &Lyra, w: f32, t: Theme) -> El {
    let indices = s.lib_songs.ready().map(|tracks| {
        s.lib_view_cache.borrow_mut().tracks(
            tracks,
            s.library_sort.songs,
            s.library_sort.songs_desc,
            &s.song_filter.text,
        )
    });
    let subtitle = indices
        .as_ref()
        .map(|shown| format!("{} songs", shown.len()));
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
    shell(
        "Songs",
        subtitle.as_deref(),
        Some(tool_row(
            LibTab::Songs,
            filter_field(
                "filter-songs",
                &s.song_filter,
                |s| &mut s.song_filter,
                |s| s.song_filter = rune::TextEdit::new(""),
                t,
            ),
            sort_menu(
                s,
                LibTab::Songs,
                &song_choices(s),
                s.library_sort.songs.label(),
                s.library_sort.songs_desc,
                t,
            ),
        )),
        body,
        t,
    )
}

fn song_table(s: &Lyra, all: &[Track], indices: Arc<[usize]>, w: f32, t: Theme) -> El {
    let album_w = pages::album_col_width(w);
    let mut column = col()
        .key("lib-songs")
        .w_full()
        .gap(0.0)
        .child(songs_head(s, album_w, w, t));
    for (i, &idx) in indices.iter().enumerate() {
        let order = Arc::clone(&indices);
        column = column.child(pages::song_row(
            s,
            &all[idx],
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
        ));
    }
    column
}

fn songs_head(s: &Lyra, album_w: Option<f32>, w: f32, t: Theme) -> El {
    let sort = s.library_sort.songs;
    let desc = s.library_sort.songs_desc;
    let mut title_cell = row()
        .key("tl-title")
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(sort_header(
            "sort-col-title",
            "Song",
            true,
            sort == SongSort::Title,
            desc,
            t,
            |s: &mut Lyra| s.set_song_sort(SongSort::Title),
        ));
    if w >= 800.0 {
        title_cell = title_cell.child(
            sort_header(
                "sort-col-artist",
                "Artist",
                false,
                sort == SongSort::Artist,
                desc,
                t,
                |s: &mut Lyra| s.set_song_sort(SongSort::Artist),
            )
            .w(88.0),
        );
    }
    let mut head = row()
        .key("tl-head")
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, t.hair, 0.0], t.sep)
        .child(text("#").font(theme::SMALL).color(t.text3).w(28.0))
        .child(title_cell);
    if let Some(width) = album_w {
        head = head.child(
            sort_header(
                "sort-col-album",
                "Album",
                false,
                sort == SongSort::Album,
                desc,
                t,
                |s: &mut Lyra| s.set_song_sort(SongSort::Album),
            )
            .w(width),
        );
    }
    head.child(el().w(28.0)).child(
        sort_header(
            "sort-col-time",
            "Time",
            false,
            sort == SongSort::Duration,
            desc,
            t,
            |s: &mut Lyra| s.set_song_sort(SongSort::Duration),
        )
        .w(44.0),
    )
}

fn sort_header(
    key: &'static str,
    label: &'static str,
    grow: bool,
    active: bool,
    desc: bool,
    t: Theme,
    pick: impl Fn(&mut Lyra) + 'static,
) -> El {
    let mut header = row()
        .key(key)
        .h(30.0)
        .gap(4.0)
        .center_y()
        .role("button")
        .label(format!("Sort by {label}"))
        .focusable(true)
        .hover(t.hover)
        .radius(4.0)
        .on_press(pick)
        .child(
            text(label)
                .font(theme::SMALL)
                .color(if active { t.accent_text } else { t.text3 }),
        );
    if active {
        header = header.child(
            text(if desc { "↓" } else { "↑" })
                .font(theme::SMALL)
                .color(t.accent_text),
        );
    }
    if grow {
        header = header.grow(1.0);
    }
    header
}

fn artists(s: &Lyra, w: f32, t: Theme) -> El {
    let indices = s.lib_artists.ready().map(|artists| {
        s.lib_view_cache.borrow_mut().artists(
            artists,
            s.library_sort.artists,
            s.library_sort.artists_desc,
            &s.artist_filter.text,
        )
    });
    let subtitle = indices
        .as_ref()
        .map(|shown| format!("{} artists", shown.len()));
    let body = match (&s.lib_artists, indices.as_ref()) {
        (Load::Failed(err), _) => pages::failed("artists-failed", err, t),
        (Load::Ready(all), _) if all.is_empty() => kit::empty_state(
            "no-artists",
            &icons::ARTIST,
            "No artists in your library",
            "Artists from your library albums will appear here.",
            t,
        ),
        (_, Some(shown)) if shown.is_empty() => empty_filter(t),
        (Load::Ready(all), Some(shown)) => artist_panes(s, all, shown, w, t),
        _ => pages::loading("artists-loading", t),
    };
    shell(
        "Artists",
        subtitle.as_deref(),
        Some(tool_row(
            LibTab::Artists,
            filter_field(
                "filter-artists",
                &s.artist_filter,
                |s| &mut s.artist_filter,
                |s| s.artist_filter = rune::TextEdit::new(""),
                t,
            ),
            sort_menu(
                s,
                LibTab::Artists,
                &[Choice {
                    key: "sort-artist-name",
                    label: "Name",
                    active: true,
                    pick: |s| s.set_artist_sort(ArtistSort::Name),
                }],
                s.library_sort.artists.label(),
                s.library_sort.artists_desc,
                t,
            ),
        )),
        body,
        t,
    )
}

fn artist_panes(s: &Lyra, all: &[lyra_core::Artist], shown: &[usize], w: f32, t: Theme) -> El {
    let stacked = w < 720.0;
    let list_w = if stacked { w } else { 248.0_f32.min(w * 0.36) };
    let detail_w = if stacked {
        w
    } else {
        (w - list_w - 20.0).max(180.0)
    };
    let selected = s
        .library_artist_id
        .as_deref()
        .filter(|id| shown.iter().any(|&i| all[i].id == *id));
    let list = artist_list(s, all, shown, selected, list_w, stacked, t);
    let detail = match selected.or_else(|| shown.first().map(|&i| all[i].id.as_str())) {
        Some(id) => artist_detail(s, id, detail_w, t),
        None => empty_filter(t),
    };
    if stacked {
        col()
            .key("artist-panes")
            .w_full()
            .gap(20.0)
            .child(list)
            .child(detail)
    } else {
        row()
            .key("artist-panes")
            .w_full()
            .gap(20.0)
            .items_start()
            .child(list)
            .child(detail.grow(1.0).min_w(0.0))
    }
}

fn artist_list(
    s: &Lyra,
    all: &[lyra_core::Artist],
    shown: &[usize],
    selected: Option<&str>,
    width: f32,
    stacked: bool,
    t: Theme,
) -> El {
    let mut list = col().key("artist-list").gap(1.0);
    if !stacked {
        list = list.w(width).shrink().pr(8.0);
    } else {
        list = list.w_full();
    }
    let mut letter = String::new();
    for &idx in shown {
        let artist = &all[idx];
        let next = sort::section_letter(&artist.name);
        if next != letter {
            letter = next;
            list = list.child(
                el().key(format!("letter-{letter}"))
                    .w_full()
                    .pt(10.0)
                    .pb(2.0)
                    .px(8.0)
                    .child(
                        text(letter.as_str())
                            .font(theme::SIDEBAR_SECTION)
                            .color(t.text3),
                    ),
            );
        }
        let on = selected == Some(artist.id.as_str());
        list = list.child(artist_row(s, artist, on, t));
    }
    list
}

fn artist_row(s: &Lyra, artist: &lyra_core::Artist, selected: bool, t: Theme) -> El {
    let id = artist.id.clone();
    let mut row_el = row()
        .key(format!("lib-artist-{}", artist.id))
        .w_full()
        .h(36.0)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .role("button")
        .label(artist.name.as_str())
        .focusable(true)
        .hover(if selected {
            Color::TRANSPARENT
        } else {
            t.hover
        })
        .on_press(move |s: &mut Lyra| s.select_library_artist(&id))
        .child(kit::artwork(
            s,
            artist.artwork.as_ref(),
            28.0,
            28.0,
            14.0,
            t,
        ))
        .child(
            text(artist.name.as_str())
                .font(if selected {
                    theme::BODY_STRONG
                } else {
                    theme::BODY
                })
                .color(t.text)
                .grow(1.0)
                .shrink()
                .truncate(),
        );
    if selected {
        row_el = row_el.fill(t.glass.sel);
    }
    row_el
}

fn artist_detail(s: &Lyra, id: &str, w: f32, t: Theme) -> El {
    let Some(load) = s.lib_artist_detail.get(id) else {
        return pages::loading("artist-lib-loading", t);
    };
    let artist = match load {
        Load::Ready(artist) => artist,
        Load::Failed(err) => return pages::failed("artist-lib-failed", err, t),
        _ => return pages::loading("artist-lib-loading", t),
    };
    let mut column = col()
        .key("artist-detail")
        .w_full()
        .gap(16.0)
        .child(
            text(artist.name.as_str())
                .font(theme::PAGE_TITLE)
                .color(t.text)
                .w_full()
                .truncate(),
        )
        .child(
            text(artist.genre.as_deref().unwrap_or("Artist"))
                .font(theme::BODY)
                .color(t.text2),
        );
    if !artist.albums.is_empty() {
        let items: Vec<ItemRef<'_>> = artist.albums.iter().map(ItemRef::Album).collect();
        column = column
            .child(kit::section_title("Albums", t))
            .child(pages::grid_refs(s, "lib-artist-albums", &items, w, t));
    }
    if !artist.top_songs.is_empty() {
        let limit = artist.top_songs.len().min(60);
        let tracks = Arc::new(
            artist
                .top_songs
                .iter()
                .take(limit)
                .cloned()
                .collect::<Vec<_>>(),
        );
        let mut songs = col().key("lib-artist-songs").w_full().gap(0.0);
        let album_w = pages::album_col_width(w);
        for (i, track) in tracks.iter().enumerate() {
            let all = Arc::clone(&tracks);
            songs = songs.child(pages::song_row(
                s,
                track,
                i,
                true,
                album_w,
                true,
                None,
                t,
                move |s: &mut Lyra| s.play_tracks((*all).clone(), Start::Track(i)),
            ));
        }
        column = column.child(kit::section_title("Songs", t)).child(songs);
        if artist.top_songs.len() > limit {
            column = column.child(
                text("Open an album to see every song.")
                    .font(theme::SMALL)
                    .color(t.text3),
            );
        }
    }
    column
}

fn made_for_you(s: &Lyra, w: f32, t: Theme) -> El {
    let subtitle = s
        .made_for_you
        .ready()
        .map(|mixes| format!("{} mixes", mixes.len()));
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
        Load::Ready(mixes) => {
            let items: Vec<ItemRef<'_>> = mixes.iter().map(ItemRef::Playlist).collect();
            let mut column = col().w_full().gap(28.0);
            if !items.is_empty() {
                column = column.child(pages::grid_refs(s, "lib-made", &items, w, t));
            }
            if let Some(heavy) = heavy {
                column = column.child(heavy);
            }
            column
        }
        Load::Failed(err) => pages::failed("made-failed", err, t),
        _ => pages::loading("made-loading", t),
    };
    shell("Made for You", subtitle.as_deref(), None, body, t)
}

fn collection<T>(
    s: &Lyra,
    title: &str,
    load: &Load<T>,
    items: impl Fn(&T) -> Vec<ItemRef<'_>>,
    key: &str,
    w: f32,
    t: Theme,
) -> El {
    let refs = match load {
        Load::Ready(value) => Some(items(value)),
        _ => None,
    };
    let subtitle = refs.as_ref().map(|items| match title {
        "Playlists" => format!("{} playlists", items.len()),
        _ => format!("{} items", items.len()),
    });
    let body = match (load, refs) {
        (Load::Ready(_), Some(items)) => {
            if items.is_empty() {
                empty_library(&icons::ALBUM, t)
            } else {
                pages::grid_refs(s, key, &items, w, t)
            }
        }
        (Load::Failed(err), _) => pages::failed("lib-failed", err, t),
        _ => pages::loading("lib-loading", t),
    };
    shell(title, subtitle.as_deref(), None, body, t)
}

fn shell(title: &str, subtitle: Option<&str>, tools: Option<El>, body: El, t: Theme) -> El {
    let mut column = col()
        .key("library")
        .w_full()
        .gap(16.0)
        .child(pages::page_header(title, subtitle, t));
    if let Some(tools) = tools {
        column = column.child(tools);
    }
    column.child(body)
}

struct Choice {
    key: &'static str,
    label: &'static str,
    active: bool,
    pick: fn(&mut Lyra),
}

fn album_choices(s: &Lyra) -> [Choice; 4] {
    let current = s.library_sort.albums;
    [
        Choice {
            key: "sort-album-title",
            label: "Title",
            active: current == AlbumSort::Title,
            pick: |s| s.set_album_sort(AlbumSort::Title),
        },
        Choice {
            key: "sort-album-artist",
            label: "Artist",
            active: current == AlbumSort::Artist,
            pick: |s| s.set_album_sort(AlbumSort::Artist),
        },
        Choice {
            key: "sort-album-added",
            label: "Recently Added",
            active: current == AlbumSort::RecentlyAdded,
            pick: |s| s.set_album_sort(AlbumSort::RecentlyAdded),
        },
        Choice {
            key: "sort-album-released",
            label: "Release Date",
            active: current == AlbumSort::ReleaseDate,
            pick: |s| s.set_album_sort(AlbumSort::ReleaseDate),
        },
    ]
}

fn song_choices(s: &Lyra) -> [Choice; 5] {
    let current = s.library_sort.songs;
    [
        Choice {
            key: "sort-song-title",
            label: "Title",
            active: current == SongSort::Title,
            pick: |s| s.set_song_sort(SongSort::Title),
        },
        Choice {
            key: "sort-song-artist",
            label: "Artist",
            active: current == SongSort::Artist,
            pick: |s| s.set_song_sort(SongSort::Artist),
        },
        Choice {
            key: "sort-song-album",
            label: "Album",
            active: current == SongSort::Album,
            pick: |s| s.set_song_sort(SongSort::Album),
        },
        Choice {
            key: "sort-song-duration",
            label: "Duration",
            active: current == SongSort::Duration,
            pick: |s| s.set_song_sort(SongSort::Duration),
        },
        Choice {
            key: "sort-song-added",
            label: "Date Added",
            active: current == SongSort::DateAdded,
            pick: |s| s.set_song_sort(SongSort::DateAdded),
        },
    ]
}

fn tool_row(tab: LibTab, filter: El, sort: El) -> El {
    row()
        .key(format!("lib-tools-{tab:?}"))
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .items_start()
        .child(filter)
        .child(sort)
}

fn filter_field(
    key: &'static str,
    edit: &rune::TextEdit,
    on_edit: impl Fn(&mut Lyra) -> &mut rune::TextEdit + 'static,
    on_clear: impl Fn(&mut Lyra) + 'static,
    t: Theme,
) -> El {
    let query = edit.text.trim();
    let mut field = row()
        .key(key)
        .w(220.0)
        .max_w(260.0)
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.surface)
        .border(t.hair, t.sep)
        .child(ic(&icons::SEARCH, 13.0, t.text3))
        .child(
            text_input(edit, theme::SMALL)
                .key(format!("{key}-input"))
                .label("Filter")
                .grow(1.0)
                .shrink()
                .single_line()
                .placeholder("Filter", t.text3)
                .color(t.text)
                .on_edit(on_edit)
                .on_input_change(|_s: &mut Lyra, _tx: &mut rune::Tx| {}),
        );
    if !query.is_empty() {
        field = field.child(
            icon_btn(
                &format!("{key}-clear"),
                &icons::CLOSE,
                11.0,
                t.text3,
                "Clear filter",
                t,
            )
            .on_press(on_clear),
        );
    }
    field
}

fn sort_menu(s: &Lyra, tab: LibTab, choices: &[Choice], label: &str, desc: bool, t: Theme) -> El {
    let open = s.sort_menu == Some(tab);
    let arrow = if desc { "↓" } else { "↑" };
    let button = row()
        .key(format!("sort-btn-{tab:?}"))
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(8.0)
        .fill(t.surface)
        .border(t.hair, t.sep)
        .role("button")
        .label(format!("Sort By: {label}"))
        .focusable(true)
        .hover(t.hover)
        .on_press(move |s: &mut Lyra| s.toggle_sort_menu(tab))
        .child(
            text(format!("Sort By: {label} {arrow}"))
                .font(theme::SMALL)
                .color(t.text),
        )
        .child(ic(&icons::CHEVRON_DOWN, 12.0, t.text3));
    let mut block = col()
        .key(format!("sort-block-{tab:?}"))
        .gap(6.0)
        .child(button);
    if open {
        let mut menu = col()
            .key(format!("sort-menu-{tab:?}"))
            .min_w(180.0)
            .py(4.0)
            .px(4.0)
            .radius(8.0)
            .fill(t.surface)
            .border(t.hair, t.sep);
        for choice in choices {
            let pick = choice.pick;
            let mut item = row()
                .key(choice.key)
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .role("button")
                .label(choice.label)
                .focusable(true)
                .hover(t.hover)
                .on_press(pick)
                .child(
                    text(choice.label)
                        .font(if choice.active {
                            theme::SMALL_STRONG
                        } else {
                            theme::SMALL
                        })
                        .color(if choice.active { t.accent_text } else { t.text })
                        .grow(1.0),
                );
            if choice.active {
                item = item.child(ic(&icons::CHECK, 12.0, t.accent_text));
            }
            menu = menu.child(item);
        }
        block = block.child(menu);
    }
    block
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

/// Hero control: "Add" until the resource is in the library, then a check
/// labelled "In Library". Apple documents no remove, so the check does not
/// post a delete.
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

/// Song-row mark. Not in the library: a "+" that appears on hover. In the
/// library: a check, and no add control.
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
    el().key(format!("add-lib-{id}"))
        .size(26.0, 26.0)
        .center()
        .radius(5.0)
        .group_opacity(0.0, 1.0)
        .role("button")
        .label("Add to Library")
        .focusable(true)
        .hover(t.hover)
        .press(t.press)
        .on_press(move |s: &mut Lyra| s.add_track_to_library(&track))
        .child(ic(&icons::PLUS, 14.0, t.text2))
}
