//! Sidebar playlist pins and order: an Apple Music-style Pins section, cover art, and
//! drag or menu reordering. Favorite Songs / Favourite Songs is an Apple-managed library
//! playlist: it gets a star instead of cover art, and it is never deleted or renamed.

use lyra_core::Playlist;
use rune::{
    Align, Color, Cursor, Drag, El, Phase, PopupItem, PopupMenu, Side, Tx, col, el, row, text,
};

use crate::app::{Lyra, Page, PlaylistDrag, PlaylistMenu};
use crate::icons;
use crate::theme::{self, Theme};

use super::kit::{self, Tint, glass, ic};
use super::section_header;

const ART: f32 = 18.0;
const ROW_H: f32 = 30.0;
/// Row height plus the list's 1 pt gap. Drag steps are measured in this stride.
const STRIDE: f32 = 31.0;
pub(super) const REORDER_SLOP: f32 = 6.0;

static FAVORITE_STAR: rune::Icon = rune::Icon {
    name: "favorite-songs",
    view: 24.0,
    body: r#"<path d="M12 2.7c.28 0 .53.16.66.41l2.55 5.18 5.72.83c.62.09.87.86.42 1.3l-4.14 4.03.98 5.7c.1.62-.55 1.09-1.1.8L12 18.25 7.01 20.95c-.55.29-1.2-.18-1.1-.8l.98-5.7-4.14-4.03c-.45-.44-.2-1.21.42-1.3l5.72-.83 2.55-5.18c.13-.25.38-.41.66-.41z" fill="currentColor"/>"#,
};

struct Line {
    id: &'static str,
    title: &'static str,
    enabled: bool,
}

pub use crate::app::is_favorite_songs;

fn menu_lines(pinned: bool, index: usize, len: usize) -> Vec<Line> {
    vec![
        Line {
            id: "pin",
            title: if pinned { "Unpin" } else { "Pin" },
            enabled: true,
        },
        Line {
            id: "up",
            title: "Move Up",
            enabled: index > 0,
        },
        Line {
            id: "down",
            title: "Move Down",
            enabled: index + 1 < len,
        },
    ]
}

fn section_place(s: &Lyra, id: &str) -> (usize, usize) {
    let ordered = s.ordered_playlists();
    let pins: Vec<_> = ordered
        .iter()
        .filter(|p| s.is_playlist_pinned(&p.id))
        .map(|p| p.id.as_str())
        .collect();
    if let Some(i) = pins.iter().position(|p| *p == id) {
        return (i, pins.len());
    }
    let rest: Vec<_> = ordered
        .iter()
        .filter(|p| !s.is_playlist_pinned(&p.id))
        .map(|p| p.id.as_str())
        .collect();
    rest.iter()
        .position(|p| *p == id)
        .map(|i| (i, rest.len()))
        .unwrap_or((0, 1))
}

fn apply_menu(s: &mut Lyra, id: &str, action: &str) {
    s.playlist_menu = None;
    match action {
        "pin" => s.toggle_playlist_pin(id),
        "up" => s.move_playlist(id, -1),
        "down" => s.move_playlist(id, 1),
        _ => {}
    }
}

fn open_menu(s: &mut Lyra, tx: &mut Tx, id: &str, anchor: String) {
    let (index, len) = section_place(s, id);
    let lines = menu_lines(s.is_playlist_pinned(id), index, len);
    if rune::popup_menu_supported() {
        let mut menu = PopupMenu::new();
        for line in lines {
            menu = menu.item(PopupItem::new(line.id, line.title).enabled(line.enabled));
        }
        let id = id.to_string();
        tx.popup_menu(menu, anchor, move |s: &mut Lyra, picked, _| {
            if let Some(action) = picked {
                apply_menu(s, &id, action);
            }
        });
        return;
    }
    s.playlist_menu = Some(PlaylistMenu {
        id: id.to_string(),
        anchor,
    });
    tx.focus("pl-menu-pin", true);
}

/// Sidebar Pins and Playlists sections computed from a single pass over `ordered_playlists`.
pub fn sections(s: &Lyra, t: Theme) -> (Option<El>, Option<El>) {
    if s.lib_playlists.ready().is_none() {
        return (None, None);
    }
    let ordered = s.ordered_playlists();
    let mut pinned_rows = Vec::new();
    let mut rest_rows = Vec::with_capacity(ordered.len());
    for p in ordered {
        if s.is_playlist_pinned(&p.id) {
            pinned_rows.push(p);
        } else {
            rest_rows.push(p);
        }
    }
    let pins = section(s, "sec-pins", "Pins", &pinned_rows, t);
    let mut list = col()
        .key("sec-pl-block")
        .w_full()
        .gap(1.0)
        .child(playlists_header(t));
    for (i, p) in rest_rows.iter().enumerate() {
        list = list.child(playlist_row(s, p, i, rest_rows.len(), t));
    }
    (pins, Some(list))
}

fn playlists_header(t: Theme) -> El {
    row()
        .key("sec-pl")
        .w_full()
        .pt(16.0)
        .pb(4.0)
        .pl(9.0)
        .pr(4.0)
        .center_y()
        .gap(6.0)
        .child(ic(&icons::PLAYLIST, 13.0, t.text3))
        .child(
            text("Playlists")
                .font(theme::SIDEBAR_SECTION)
                .color(t.text3)
                .grow(1.0),
        )
        .child(
            el().key("playlist-add")
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .role("button")
                .label("New Playlist")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(t.hover)
                .press(t.press)
                .on_press(|s: &mut Lyra, tx: &mut Tx| {
                    s.open_new_playlist(Vec::new());
                    tx.focus("new-playlist-name", true);
                })
                .child(ic(&icons::PLUS, 13.0, t.text2)),
        )
}

fn section(s: &Lyra, key: &str, label: &str, rows: &[&Playlist], t: Theme) -> Option<El> {
    if rows.is_empty() {
        return None;
    }
    let mut list = col()
        .key(format!("{key}-block"))
        .w_full()
        .gap(1.0)
        .child(section_header(key, label, 16.0, t));
    for (i, p) in rows.iter().enumerate() {
        list = list.child(playlist_row(s, p, i, rows.len(), t));
    }
    Some(list)
}

fn playlist_row(s: &Lyra, p: &Playlist, index: usize, len: usize, t: Theme) -> El {
    let id = p.id.clone();
    let on = s.page == Page::Playlist(p.id.clone());
    let row_key = format!("nav-pl-{}", p.id);
    let more_key = format!("nav-pl-{}-more", p.id);
    let menu_open = s.playlist_menu.as_ref().is_some_and(|m| m.id == p.id);
    let drag = s.playlist_drag.as_ref().filter(|d| d.id == p.id);
    let armed = drag.is_some_and(|d| d.applied != 0 || d.dy.abs() >= REORDER_SLOP);
    let lift = drag
        .filter(|_| armed)
        .map(|d| d.dy - d.applied as f32 * STRIDE)
        .unwrap_or(0.0);

    let mark = if is_favorite_songs(p) {
        favorite_badge()
    } else {
        kit::artwork(s, p.artwork.as_ref(), ART, ART, 4.0, t)
    };

    let open_id = id.clone();
    let more_anchor = more_key.clone();
    let mut more = el()
        .key(more_key)
        .size(22.0, 22.0)
        .radius(6.0)
        .center()
        .role("button")
        .label(format!("More options for {}", p.title))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(t.hover)
        .press(t.press)
        .on_press(move |s: &mut Lyra, tx: &mut Tx| {
            open_menu(s, tx, &open_id, more_anchor.clone());
        })
        .child(ic(&icons::MORE, 13.0, t.text2));
    more = if menu_open {
        more.opacity(1.0)
    } else {
        more.group_opacity(0.0, 1.0)
    };

    let nav_id = id.clone();
    let menu_anchor = row_key.clone();
    let drag_id = id.clone();
    let mut row = row()
        .key(row_key)
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .role("tab")
        .label(&p.title)
        .checked(on)
        .focusable(true)
        .cursor(if armed {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        })
        .hover(if on {
            Color::TRANSPARENT
        } else {
            t.glass.hover
        })
        .press(t.press)
        .click_slop(REORDER_SLOP)
        .on_press(move |s: &mut Lyra| {
            s.playlist_menu = None;
            s.go(Page::Playlist(nav_id.clone()));
        })
        .on_secondary_press(move |s: &mut Lyra, _press, tx: &mut Tx| {
            open_menu(s, tx, &id, menu_anchor.clone());
        })
        .on_drag(move |s: &mut Lyra, d: &mut Drag, tx: &mut Tx| {
            drag_row(s, &drag_id, index, len, d, tx);
        })
        .child(el().key("art").a11y_hidden().child(mark))
        .child(
            text(&p.title)
                .key("label")
                .font(if on {
                    theme::SIDEBAR_ITEM_ON
                } else {
                    theme::SIDEBAR_ITEM
                })
                .color(t.text)
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(more);
    if on {
        row = row.fill(t.glass.sel);
    }
    if armed {
        row = row.offset(0.0, lift).raise().offset_motion(theme::SNAP);
    }
    row
}

// `on_drag` reorders this row. Rune has no in-app drop payload: `on_drop_files`
// only accepts files from other apps, and `drag_out` is an OS drag that this
// window does not take back. A song cannot be dropped onto a playlist here.
fn drag_row(s: &mut Lyra, id: &str, index: usize, len: usize, d: &mut Drag, tx: &mut Tx) {
    tx.instant();
    match d.phase {
        Phase::Down => {
            s.playlist_drag = Some(PlaylistDrag {
                id: id.to_string(),
                origin: index as i32,
                applied: 0,
                dy: 0.0,
            });
        }
        Phase::Move => {
            let (moved, delta) = {
                let Some(drag) = s.playlist_drag.as_mut() else {
                    return;
                };
                if drag.id != id {
                    return;
                }
                drag.dy = d.dy;
                if d.dy.abs() < REORDER_SLOP && d.dx.abs() < REORDER_SLOP && drag.applied == 0 {
                    return;
                }
                let max = len.saturating_sub(1) as i32;
                let steps = (d.dy / STRIDE).round() as i32;
                let steps = steps.clamp(-drag.origin, max - drag.origin);
                let delta = steps - drag.applied;
                if delta == 0 {
                    return;
                }
                drag.applied = steps;
                (drag.id.clone(), delta)
            };
            s.move_playlist(&moved, delta);
        }
        Phase::Up => {
            let Some(drag) = s.playlist_drag.take() else {
                return;
            };
            if d.cancelled() && drag.applied != 0 {
                s.move_playlist(&drag.id, -drag.applied);
            }
        }
    }
}

fn favorite_badge() -> El {
    el().size(ART, ART)
        .radius(4.0)
        .clip_rounded(4.0)
        .fill(Color::srgb(0xFA2D48))
        .center()
        .child(ic(&FAVORITE_STAR, 11.0, Color::WHITE))
}

/// In-app menu (Linux and other hosts without a native pop-up). Mounted outside the
/// sidebar clip, hanging from the row or the "…" button that opened it.
pub fn menu(s: &Lyra, m: &PlaylistMenu, t: Theme) -> El {
    let (index, len) = section_place(s, &m.id);
    let lines = menu_lines(s.is_playlist_pinned(&m.id), index, len);
    let mut list = col().key("pl-menu-items").w(188.0).px(5.0).py(5.0);
    for line in lines {
        if line.id == "up" {
            list = list.child(
                el().key("pl-menu-sep")
                    .w_full()
                    .pt(4.0)
                    .pb(4.0)
                    .px(8.0)
                    .child(el().w_full().h(t.hair).fill(t.sep)),
            );
        }
        let id = m.id.clone();
        let action = line.id;
        let mut item = row()
            .key(format!("pl-menu-{}", line.id))
            .w_full()
            .h(28.0)
            .px(10.0)
            .radius(6.0)
            .center_y()
            .role("menuitem")
            .label(line.title)
            .focusable(line.enabled)
            .disabled(!line.enabled)
            .child(
                text(line.title)
                    .font(theme::BODY)
                    .color(if line.enabled { t.text } else { t.text3 })
                    .group_color(Color::WHITE)
                    .truncate(),
            );
        if line.enabled {
            item =
                item.hover_group()
                    .hover(t.accent)
                    .press(t.accent)
                    .on_press(move |s: &mut Lyra| {
                        apply_menu(s, &id, action);
                    });
        }
        list = list.child(item);
    }
    glass(
        list.key("pl-menu").role("menu").label("Playlist options"),
        10.0,
        Tint::Panel,
        t,
    )
    .anchored(m.anchor.clone(), Side::Bottom, Align::End, 4.0)
    .modal(true, |s: &mut Lyra| s.playlist_menu = None)
    .on_escape(|s: &mut Lyra, _| s.playlist_menu = None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pl(title: &str, library: bool) -> Playlist {
        Playlist {
            title: title.into(),
            is_library: library,
            ..Playlist::default()
        }
    }

    #[test]
    fn favorite_songs_matches_either_spelling_and_the_library_flag() {
        assert!(is_favorite_songs(&pl("Favorite Songs", true)));
        assert!(is_favorite_songs(&pl("Favourite Songs", true)));
        assert!(is_favorite_songs(&pl("  favorite songs  ", true)));
        assert!(!is_favorite_songs(&pl("Favorite Songs", false)));
        assert!(!is_favorite_songs(&pl("Favourites Mix", true)));
        assert!(!is_favorite_songs(&pl("My Favorite Songs", true)));
    }

    #[test]
    fn menu_offers_pin_and_move_and_never_delete_or_rename() {
        for (pinned, index, len) in [(false, 1, 3), (true, 0, 2), (true, 1, 1)] {
            let lines = menu_lines(pinned, index, len);
            let ids: Vec<_> = lines.iter().map(|l| l.id).collect();
            assert_eq!(ids, ["pin", "up", "down"]);
            assert!(!ids.iter().any(|id| *id == "delete" || *id == "rename"));
            assert_eq!(lines[0].title, if pinned { "Unpin" } else { "Pin" });
            assert_eq!(lines[1].enabled, index > 0);
            assert_eq!(lines[2].enabled, index + 1 < len);
        }
    }
}
