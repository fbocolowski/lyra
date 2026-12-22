//! Sidebar playlist pins and order: an Apple Music-style Pins section, cover art, and
//! drag or menu reordering. Favorite Songs / Favourite Songs is an Apple-managed library
//! playlist: it gets a star instead of cover art, and it is never deleted or renamed.

use std::rc::Rc;

use lyra_core::Playlist;
use rune::{Color, Cursor, Drag, El, Phase, PopupItem, PopupMenu, Tx, col, el, row, text};

use crate::app::{LibTab, Lyra, Page, PlaylistDrag, PlaylistMenu};
use crate::icons;
use crate::smart_playlist::{RuleField, SmartPlaylist};
use crate::theme::{self, Theme};

use super::kit::{self, ic};
use super::{apply_active_row, section_header};

const ART: f32 = 22.0;
const ART_R: f32 = 5.0;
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

fn menu_lines(pinned: bool, index: usize, len: usize) -> [Line; 3] {
    [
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
    let want_pinned = s.is_playlist_pinned(id);
    let mut index = None;
    let mut count = 0usize;
    for p in s.ordered_playlists() {
        if s.is_playlist_pinned(&p.id) == want_pinned {
            if p.id == id {
                index = Some(count);
            }
            count += 1;
        }
    }
    index.map_or((0, 1), |i| (i, count))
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

/// Quiet right-aligned circular action button in the `Playlists` sidebar header.
fn section_action_btn(
    key: &str,
    icon: &'static rune::Icon,
    icon_size: f32,
    title: &str,
    t: Theme,
    on_press: impl Fn(&mut Lyra, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .size(22.0, 22.0)
        .radius(11.0)
        .center()
        .role("button")
        .label(title)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_group()
        .hover(t.glass.hover)
        .press(t.press)
        .press_scale(0.92)
        .motion(theme::SNAP)
        .on_press(on_press)
        .child(ic(icon, icon_size, t.text3).group_color(t.text))
}

fn smart_playlist_icon(sp: &SmartPlaylist) -> &'static rune::Icon {
    if sp.rules.is_empty() {
        return &icons::SLIDERS;
    }
    if sp.rules.iter().all(|r| r.field == RuleField::DateAddedDays) {
        return &icons::CLOCK;
    }
    if sp
        .rules
        .iter()
        .all(|r| matches!(r.field, RuleField::Lossless | RuleField::HiResLossless))
    {
        return &icons::WAVE;
    }
    if sp.rules.iter().all(|r| r.field == RuleField::DolbyAtmos) {
        return &icons::DOLBY;
    }
    if sp.rules.iter().all(|r| r.field == RuleField::Favorite) {
        return &icons::STAR;
    }
    &icons::SLIDERS
}

fn smart_playlist_row(s: &Lyra, sp: &SmartPlaylist, t: Theme) -> El {
    let on = matches!(&s.page, Page::SmartPlaylist(cur) if cur == &sp.id);
    let id = sp.id.clone();
    let tile_bg = if on {
        t.accent
    } else if t.dark {
        Color::WHITE.alpha(0.075)
    } else {
        Color::BLACK.alpha(0.055)
    };
    let badge = el()
        .size(ART, ART)
        .radius(ART_R)
        .continuous_corners()
        .clip_rounded(ART_R)
        .fill(tile_bg)
        .border(t.hair, if on { Color::TRANSPARENT } else { t.art_border })
        .center()
        .child(ic(
            smart_playlist_icon(sp),
            12.0,
            if on { Color::WHITE } else { t.accent_text },
        ));

    let r = row()
        .key(format!("smart-pl-{}", sp.id))
        .w_full()
        .h(ROW_H)
        .px(6.0)
        .gap(7.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .role("tab")
        .label(&sp.name)
        .checked(on)
        .focusable(true)
        .hover(if on {
            Color::TRANSPARENT
        } else {
            t.glass.hover
        })
        .press(t.press)
        .on_press(move |s: &mut Lyra| {
            s.sidebar_overlay = false;
            s.go(Page::SmartPlaylist(id.clone()));
        })
        .child(el().a11y_hidden().child(badge))
        .child(
            text(&sp.name)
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
        );
    apply_active_row(r, on, t)
}

/// Sidebar Pins and unified Playlists sections (including Smart Playlists, matching Apple Music).
pub fn sections(s: &Lyra, t: Theme) -> (Option<El>, Option<El>) {
    let has_library = s.lib_playlists.ready().is_some();
    if !has_library && s.smart_playlists.is_empty() {
        return (None, None);
    }
    let ordered = if has_library {
        s.ordered_playlists()
    } else {
        Vec::new()
    };
    let mut pinned_rows = Vec::new();
    let mut rest_rows = Vec::with_capacity(ordered.len());
    for p in ordered {
        if s.is_playlist_pinned(&p.id) {
            pinned_rows.push(p);
        } else {
            rest_rows.push(p);
        }
    }
    let pins = (!pinned_rows.is_empty()).then(|| {
        let mut list = col()
            .key("sec-pins-block")
            .w_full()
            .gap(1.0)
            .child(section_header("sec-pins", "Pins", 12.0, t));
        for (i, p) in pinned_rows.iter().enumerate() {
            list = list.child(playlist_row(s, p, i, pinned_rows.len(), t));
        }
        list
    });
    let mut list = col()
        .key("sec-pl-block")
        .w_full()
        .gap(1.0)
        .child(playlists_header(s, t));
    for (i, p) in rest_rows.iter().enumerate() {
        list = list.child(playlist_row(s, p, i, rest_rows.len(), t));
    }
    for sp in &s.smart_playlists {
        list = list.child(smart_playlist_row(s, sp, t));
    }
    (pins, Some(list))
}

fn playlists_header(s: &Lyra, t: Theme) -> El {
    let on = s.page == Page::Library(LibTab::Playlists);
    let mut title_btn = row()
        .key("nav-playlists")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(22.0)
        .px(4.0)
        .gap(3.0)
        .center_y()
        .radius(6.0)
        .continuous_corners()
        .role("tab")
        .label("Playlists")
        .checked(on)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_group()
        .hover(if on {
            Color::TRANSPARENT
        } else {
            t.glass.hover
        })
        .press(t.press)
        .motion(theme::SNAP)
        .on_press(|s: &mut Lyra| {
            s.sidebar_overlay = false;
            s.go(Page::Library(LibTab::Playlists));
        })
        .child(
            text("Playlists")
                .key("label")
                .font(theme::SIDEBAR_SECTION)
                .color(if on { t.accent_text } else { t.text3 })
                .group_color(if on { t.accent_text } else { t.text })
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(if on {
            ic(&icons::CHEVRON_RIGHT, 11.0, t.accent_text).a11y_hidden()
        } else {
            ic(&icons::CHEVRON_RIGHT, 11.0, t.text2)
                .group_opacity(0.0, 1.0)
                .a11y_hidden()
        });
    if on {
        let rim = if t.dark {
            Color::WHITE.alpha(0.09)
        } else {
            Color::BLACK.alpha(0.075)
        };
        title_btn = title_btn.fill(t.glass.sel).border(t.hair, rim);
    }

    let actions = row()
        .gap(2.0)
        .center_y()
        .child(section_action_btn(
            "new-smart-playlist",
            &icons::SLIDERS,
            12.0,
            "New Smart Playlist",
            t,
            |s: &mut Lyra, tx: &mut Tx| {
                s.sidebar_overlay = false;
                s.open_new_smart_playlist_editor();
                tx.focus("sp-name-input", true);
            },
        ))
        .child(section_action_btn(
            "playlist-add",
            &icons::PLUS,
            12.5,
            "New Playlist",
            t,
            |s: &mut Lyra, tx: &mut Tx| {
                s.sidebar_overlay = false;
                s.open_new_playlist(Vec::new());
                tx.focus("new-playlist-name", true);
            },
        ));
    row()
        .key("sec-pl")
        .w_full()
        .pt(12.0)
        .pb(2.0)
        .pl(2.0)
        .pr(6.0)
        .child(
            row()
                .w_full()
                .h(22.0)
                .gap(4.0)
                .center_y()
                .child(title_btn)
                .child(actions),
        )
}

fn playlist_row(s: &Lyra, p: &Playlist, index: usize, len: usize, t: Theme) -> El {
    let id: Rc<str> = Rc::from(p.id.as_str());
    let on = matches!(&s.page, Page::Playlist(cur) if cur == &p.id);
    let row_key = format!("nav-pl-{}", p.id);
    let more_key = format!("nav-pl-{}-more", p.id);
    let menu_open = s.playlist_menu.as_ref().is_some_and(|m| m.id == p.id);
    let drag = s.playlist_drag.as_ref().filter(|d| d.id == p.id);
    let armed = drag.is_some_and(|d| d.applied != 0 || d.dy.abs() >= REORDER_SLOP);
    let lift = drag
        .filter(|_| armed)
        .map_or(0.0, |d| d.dy - d.applied as f32 * STRIDE);

    let mark = if is_favorite_songs(p) {
        el().size(ART, ART)
            .radius(ART_R)
            .continuous_corners()
            .clip_rounded(ART_R)
            .fill(Color::srgb(0xFA2D48))
            .border(t.hair, t.art_border)
            .center()
            .child(ic(&FAVORITE_STAR, 12.5, Color::WHITE))
    } else {
        kit::artwork(s, p.artwork.as_ref(), ART, ART, ART_R, t)
    };

    let open_id = Rc::clone(&id);
    let more_anchor = more_key.clone();
    let mut more = el()
        .key(more_key)
        .size(22.0, 22.0)
        .radius(11.0)
        .center()
        .role("button")
        .label(format!("More options for {}", p.title))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(t.glass.hover)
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

    let nav_id = Rc::clone(&id);
    let drag_id = Rc::clone(&id);
    let menu_anchor = row_key.clone();
    let mut row = row()
        .key(row_key)
        .w_full()
        .h(ROW_H)
        .px(6.0)
        .gap(7.0)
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
            s.sidebar_overlay = false;
            s.go(Page::Playlist(nav_id.to_string()));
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
    row = apply_active_row(row, on, t);
    if armed {
        row = row.offset(0.0, lift).raise().offset_motion(theme::SNAP);
    }
    row
}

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
                let Some(drag) = s.playlist_drag.as_mut().filter(|drag| drag.id == id) else {
                    return;
                };
                drag.dy = d.dy;
                if d.dy.abs() < REORDER_SLOP && d.dx.abs() < REORDER_SLOP && drag.applied == 0 {
                    return;
                }
                let max = len.saturating_sub(1) as i32;
                let steps = ((d.dy / STRIDE).round() as i32).clamp(-drag.origin, max - drag.origin);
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
            if let Some(drag) = s.playlist_drag.take()
                && d.cancelled()
                && drag.applied != 0
            {
                s.move_playlist(&drag.id, -drag.applied);
            }
        }
    }
}

/// In-app menu (Linux and other hosts without a native pop-up). Mounted outside the
/// sidebar clip, hanging from the row or the "…" button that opened it.
pub fn menu(s: &Lyra, m: &PlaylistMenu, t: Theme) -> El {
    let (index, len) = section_place(s, &m.id);
    let lines = menu_lines(s.is_playlist_pinned(&m.id), index, len);
    let id: Rc<str> = Rc::from(m.id.as_str());
    let mut list = col().key("pl-menu-items").w(188.0).px(5.0).py(5.0);
    for line in lines {
        if line.id == "up" {
            list = list.child(kit::padded_divider(8.0, 4.0, t.sep, t).key("pl-menu-sep"));
        }
        let id = Rc::clone(&id);
        let action = line.id;
        list = list.child(kit::menu_row(
            &format!("pl-menu-{}", line.id),
            line.title,
            line.enabled,
            28.0,
            None,
            t,
            move |s: &mut Lyra, _| apply_menu(s, &id, action),
        ));
    }
    kit::menu_popover(
        list,
        "pl-menu",
        Some("Playlist options"),
        m.anchor.clone(),
        t,
        |s| s.playlist_menu = None,
    )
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

    #[test]
    fn clicking_playlists_sidebar_header_opens_overview_with_view_toggle() {
        use crate::app::Saved;
        use crate::backend::Backend;
        use rune::{Env, Runtime};

        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("nav-playlists").is_some());
        assert!(rt.find("new-smart-playlist").is_some());
        assert!(rt.find("playlist-add").is_some());

        rt.click("nav-playlists");
        rt.frame(0.1);
        assert_eq!(rt.state.page, Page::Library(LibTab::Playlists));
        assert!(rt.find("playlists-view-toggle").is_some());
        assert!(rt.find("playlists-view-grid").is_some());
        assert!(rt.find("playlists-view-list").is_some());

        // Action buttons on the right of the header remain independently clickable.
        rt.click("playlist-add");
        rt.frame(0.1);
        assert!(rt.state.new_playlist.is_some());
        assert!(rt.find("new-playlist-close").is_some());
        rt.click("new-playlist-close");
        rt.frame(0.1);
        assert!(rt.state.new_playlist.is_none());
    }
}
