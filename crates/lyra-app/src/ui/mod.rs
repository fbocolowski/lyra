//! The window shell, laid out like the macOS 26 Music app: content fills the whole window and
//! scrolls under floating Liquid Glass chrome — an inset sidebar, back/forward capsules, a
//! player capsule along the bottom and a lyrics/queue inspector on the right. Full-screen Now
//! Playing replaces it all.

pub mod add_playlist;
mod artist;
mod browse;
mod downloads;
mod first_run;
mod info;
mod kit;
mod library;
pub mod lyrics;
pub mod menu;
pub mod mini;
pub mod new_playlist;
mod pages;
mod player;
mod playlists;
mod radio;
mod settings;
mod sound;

use rune::{Color, Cx, El, ScrollSpec, Transition, col, el, row, text, text_input};

use crate::app::{LibTab, Lyra, Page, Panel, SidebarLogo};
use crate::icons;
use crate::theme::{self, Palette, Theme};
use kit::{Tint, glass, glass_btn, ic, icon_btn};

pub const SIDEBAR_W: f32 = 228.0;
/// Margin between floating glass and the window edges (and between glass pieces).
pub const INSET: f32 = 10.0;
/// Height of the titlebar band the floating top controls sit in.
pub const TOP: f32 = 52.0;
/// Player capsule height.
pub const BAR_H: f32 = 60.0;
/// Radius of the sidebar and inspector panels.
pub const PANEL_R: f32 = 18.0;
/// Inspector (lyrics / queue) width.
pub const INSPECTOR_W: f32 = 320.0;
/// Below this logical window width, the sidebar auto-collapses into an overlay.
pub const SIDEBAR_OVERLAY_W: f32 = 740.0;

/// Responsive inspector width, clamped so narrow windows keep readable main content.
pub fn inspector_width(win_w: f32, sidebar_docked: bool) -> f32 {
    let cap = if sidebar_docked && win_w < 920.0 {
        (win_w * 0.36).clamp(240.0, INSPECTOR_W)
    } else {
        (win_w * 0.45).clamp(240.0, INSPECTOR_W)
    };
    cap.min((win_w - INSET * 2.0).max(200.0))
}

struct ShellLayout {
    sidebar_w: f32,
    lead: f32,
    bar_lead: f32,
    overlay_mode: bool,
    sidebar_visible: bool,
    sidebar_docked: bool,
}

/// At tile widths, auto-collapse the sidebar into an overlay and span the player across the
/// full width so transport controls never consume the title or volume area.
fn shell_layout(width: f32, open: bool, overlay_open: bool) -> ShellLayout {
    let overlay_mode = width < SIDEBAR_OVERLAY_W;
    let sidebar_w = if overlay_mode {
        220.0f32.min((width - INSET * 2.0).max(166.0))
    } else {
        (width * 0.24).clamp(166.0, SIDEBAR_W)
    };
    let sidebar_visible = if overlay_mode { overlay_open } else { open };
    let sidebar_docked = !overlay_mode && open;
    let lead = if sidebar_docked {
        INSET + sidebar_w
    } else {
        0.0
    };
    let bar_lead = if width - lead < 820.0 { 0.0 } else { lead };
    ShellLayout {
        sidebar_w,
        lead,
        bar_lead,
        overlay_mode,
        sidebar_visible,
        sidebar_docked,
    }
}

/// Space a page leaves at its bottom so its last row can scroll fully above the player.
/// The capsule occupies `BAR_H + INSET`; the rest is air so a title or footer is not tucked under it.
pub const BOTTOM_CLEAR: f32 = BAR_H + INSET * 2.0 + 48.0;

pub fn view(s: &Lyra, cx: &mut Cx<Lyra>) -> El {
    if s.reduce_motion {
        cx.reduced_motion(true);
    }
    let dark = s.appearance.is_dark(cx.system_dark());
    let mut t = Theme::resolve(dark, cx.env().scale, s.accent);
    if s.reduce_transparency || cx.system_reduced_transparency() {
        t = t.solid_chrome();
    }
    // Accent ring, outside the control, following its corner radius. Rune's default
    // system ring is a faint 3pt stroke that disappears on Liquid Glass.
    cx.focus_ring(2.0, 2.0, t.accent.alpha(0.60));
    if s.focus_preview {
        cx.force_focus_rings();
    }
    let (w, h) = cx.window_size();
    let insets = cx.chrome_insets();
    let chrome_lead = insets.leading.max(cx.titlebar_inset());
    let chrome_trail = insets.trailing;

    let mut root = el()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .clip_rounded(0.0);
    if s.mini.active {
        cx.set_titlebar(rune::Titlebar::new(28.0).controls(false));
        root = root.child(mini::view(s, w, h, t));
        return overlays(root, s, w, t);
    }
    cx.set_titlebar(rune::Titlebar::new(TOP));
    if first_run::shows(s) {
        return root.child(first_run::view(s, t)).child(
            el().key("drag")
                .pin(Some(0.0), Some(0.0), Some(0.0), None)
                .h(TOP)
                .window_drag(),
        );
    }
    if s.fullscreen {
        let root = root.child(player::fullscreen(
            s,
            w,
            h,
            chrome_lead,
            chrome_trail,
            cx.is_reduced_motion(),
            t,
        ));
        return overlays(root, s, w, t);
    }
    let sh = shell_layout(w, s.sidebar_open, s.sidebar_overlay);
    let avail_w = w - sh.lead;
    let panel_w = if s.panel != Panel::None && !(sh.overlay_mode && sh.sidebar_visible) {
        inspector_width(w, sh.sidebar_docked)
    } else {
        0.0
    };
    root = root
        .child(
            el().key("content")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .transition(Transition::opacity())
                .motion(theme::GLIDE)
                .child(pages::page(
                    s,
                    avail_w,
                    sh.lead,
                    sh.sidebar_docked,
                    panel_w,
                    t,
                )),
        )
        .child(
            el().key("drag")
                .pin(Some(sh.lead), Some(0.0), Some(0.0), None)
                .h(TOP)
                .motion(theme::GLIDE)
                .window_drag(),
        )
        .child(top_controls(
            s,
            sh.lead,
            sh.sidebar_docked,
            sh.overlay_mode,
            chrome_lead,
            t,
        ));
    if sh.overlay_mode && sh.sidebar_visible {
        root = root
            .child(
                el().key("sidebar-scrim-fill")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(Color::BLACK.alpha(0.32))
                    .a11y_hidden(),
            )
            .child(
                el().key("sidebar-scrim")
                    .pin(
                        Some(INSET + sh.sidebar_w),
                        Some(0.0),
                        Some(0.0),
                        Some(BAR_H + INSET),
                    )
                    .on_press(|s: &mut Lyra| s.sidebar_overlay = false),
            );
    }
    root = root
        .child(sidebar(
            s,
            insets.leading,
            sh.sidebar_w,
            sh.sidebar_visible,
            sh.overlay_mode,
            sh.bar_lead == 0.0,
            t,
        ))
        .child(player::bar(
            s,
            sh.bar_lead,
            w - sh.bar_lead - INSET * 2.0,
            t,
        ));
    if s.panel != Panel::None && !(sh.overlay_mode && sh.sidebar_visible) {
        let insp_w = inspector_width(w, sh.sidebar_docked);
        root = root.child(player::inspector(s, insp_w, t));
    }
    overlays(root, s, w, t)
}

/// Mounts every menu, popover, sheet and the toast over `root`. The mini player, full-screen
/// Now Playing and the main shell all end here, so an overlay opened from any of them shows
/// in all of them.
fn overlays(mut root: El, s: &Lyra, w: f32, t: Theme) -> El {
    // The playlist menu hangs from a sidebar row, so it shows only where the sidebar is drawn.
    // At the root so the sidebar's clip doesn't cut it off.
    if s.sidebar_open
        && !s.fullscreen
        && !s.mini.active
        && let Some(menu) = &s.playlist_menu
    {
        root = root.child(playlists::menu(s, menu, t));
    }
    if let Some(m) = &s.menu {
        root = root.child(menu::popover(s, m, t));
    }
    if s.output_picker_open {
        root = root.child(sound::output_popover(s, t));
    }
    if s.eq_open {
        root = root.child(sound::equalizer_sheet(s, w, t));
    }
    if let Some(sheet) = &s.info_sheet {
        root = root.child(info::info_sheet(s, sheet, w, t));
    }
    if let Some(add) = &s.add_playlist {
        root = root.child(add_playlist::menu(s, add, t));
    }
    if let Some(editor) = &s.new_playlist {
        root = root.child(new_playlist::sheet(s, editor, t));
    }
    if let Some(toast) = &s.toast {
        root = root.child(
            el().key("toast-slot")
                .pin(Some(0.0), None, Some(0.0), Some(BAR_H + INSET + 8.0))
                .h(36.0)
                .center()
                .child(kit::toast_capsule(&toast.text, t)),
        );
    }
    root
}

/// Artwork palette for the currently playing track (used ONLY for full-screen Now Playing).
pub fn now_palette(s: &Lyra) -> Palette {
    s.now
        .as_ref()
        .map(|tr| s.art.palette(tr.artwork.as_ref()))
        .unwrap_or_default()
}

// ── Floating top controls ────────────────────────────────────────────────────

/// Back / forward as one glass capsule floating over the content's top-left corner; with the
/// sidebar hidden or auto-collapsed, the sidebar and search buttons join it.
fn top_controls(
    s: &Lyra,
    lead: f32,
    sidebar_docked: bool,
    overlay_mode: bool,
    chrome_lead: f32,
    t: Theme,
) -> El {
    let nav_btn = |key: &str, i: &'static rune::Icon, label: &str, on: bool| {
        el().key(key)
            .size(36.0, 34.0)
            .center()
            .role("button")
            .label(label)
            .focusable(true)
            .disabled(!on)
            .hover(if on {
                t.glass.hover
            } else {
                Color::TRANSPARENT
            })
            .press_scale(0.94)
            .motion(theme::SNAP)
            .child(ic(i, 15.0, if on { t.text } else { t.text3 }))
    };
    let nav = glass(
        row()
            .key("nav-capsule")
            .h(34.0)
            .clip_rounded(17.0)
            .center_y()
            .child(
                nav_btn("back", &icons::BACK, "Back", !s.back.is_empty())
                    .on_press(|s: &mut Lyra| s.go_back()),
            )
            .child(el().w(t.hair).h(16.0).fill(t.sep).a11y_hidden())
            .child(
                nav_btn("forward", &icons::FORWARD, "Forward", !s.fwd.is_empty())
                    .on_press(|s: &mut Lyra| s.go_forward()),
            ),
        17.0,
        Tint::Button,
        t,
    );
    let mut left = row().key("top-left").gap(8.0).center_y();
    if !sidebar_docked {
        left = left
            .child(
                glass_btn("toggle-sidebar", &icons::SIDEBAR, "Show sidebar", t).on_press(
                    move |s: &mut Lyra| {
                        if overlay_mode {
                            s.sidebar_overlay = true;
                            s.panel = Panel::None;
                        } else {
                            s.sidebar_open = true;
                            s.save_soon();
                        }
                    },
                ),
            )
            .child(
                glass_btn("top-search", &icons::SEARCH, "Search", t).on_press(
                    |s: &mut Lyra, tx: &mut rune::Tx| {
                        s.go(Page::Search);
                        tx.focus("search-input", true);
                    },
                ),
            );
    }
    left = left.child(nav);
    let leading = if sidebar_docked {
        lead + 18.0
    } else {
        // Clear the window's own controls (macOS traffic lights / CSD buttons) when collapsed.
        (chrome_lead + 8.0).max(INSET + 8.0)
    };
    row()
        .key("top-controls")
        .pin(Some(leading), Some(9.0), None, None)
        .h(34.0)
        .center_y()
        .motion(theme::GLIDE)
        .child(left)
}

// ── Sidebar ──────────────────────────────────────────────────────────────────

struct Nav {
    key: &'static str,
    label: &'static str,
    icon: &'static rune::Icon,
    page: Page,
}

/// Search has no tab of its own: as in Music, the sidebar's search field is the way in, and it
/// shows as the selected item while the Search page is open.
fn browse_nav() -> [Nav; 3] {
    [
        Nav {
            key: "nav-home",
            label: "Home",
            icon: &icons::HOME,
            page: Page::Home,
        },
        Nav {
            key: "nav-new",
            label: "New",
            icon: &icons::STAR,
            page: Page::Browse,
        },
        Nav {
            key: "nav-radio",
            label: "Radio",
            icon: &icons::RADIO,
            page: Page::Radio,
        },
    ]
}

fn library_nav() -> [Nav; 6] {
    [
        Nav {
            key: "nav-recent",
            label: "Recently added",
            icon: &icons::CLOCK,
            page: Page::Library(LibTab::Recent),
        },
        Nav {
            key: "nav-artists",
            label: "Artists",
            icon: &icons::ARTIST,
            page: Page::Library(LibTab::Artists),
        },
        Nav {
            key: "nav-albums",
            label: "Albums",
            icon: &icons::ALBUM,
            page: Page::Library(LibTab::Albums),
        },
        Nav {
            key: "nav-songs",
            label: "Songs",
            icon: &icons::NOTE,
            page: Page::Library(LibTab::Songs),
        },
        Nav {
            key: "nav-made",
            label: "Made for You",
            icon: &icons::MADE,
            page: Page::Library(LibTab::MadeForYou),
        },
        Nav {
            key: "nav-downloaded",
            label: "Downloaded",
            icon: &icons::DOWNLOAD,
            page: Page::Library(LibTab::Downloaded),
        },
    ]
}

fn nav_row(
    s: &Lyra,
    key: &str,
    label: &str,
    icon_: &'static rune::Icon,
    page: Page,
    t: Theme,
) -> El {
    let on = s.page == page;
    let mut r = row()
        .key(key)
        .w_full()
        .h(32.0)
        .px(9.0)
        .gap(9.0)
        .center_y()
        .radius(8.0)
        .continuous_corners()
        .role("tab")
        .label(label)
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
            s.go(page.clone());
        })
        .child(ic(icon_, 15.5, t.accent_text))
        .child(
            text(label)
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
    if on {
        r = r.fill(t.glass.sel);
    }
    r
}

pub(super) fn section_header(key: &str, label: &str, top_pad: f32, t: Theme) -> El {
    el().key(key)
        .w_full()
        .pt(top_pad)
        .pb(4.0)
        .px(9.0)
        .child(text(label).font(theme::SIDEBAR_SECTION).color(t.text3))
}

const SEARCH_INSET: f32 = 10.0;
const SEARCH_HEIGHT: f32 = 30.0;
// Match the sidebar's upper-left corner when Search occupies the top row.
const SEARCH_RADIUS: f32 = PANEL_R - SEARCH_INSET;

fn sidebar_search(s: &Lyra, primary_key: bool, t: Theme) -> El {
    let has_query = !s.query.text.trim().is_empty();
    let on_page = s.page == Page::Search;
    let mut box_ = row()
        .key("sidebar-search-box")
        .w_full()
        .h(SEARCH_HEIGHT)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(SEARCH_RADIUS)
        .continuous_corners()
        .fill(if on_page {
            t.glass.sel
        } else if t.dark {
            Color::WHITE.alpha(0.07)
        } else {
            Color::BLACK.alpha(0.05)
        })
        .border(
            if s.search_focused { 1.5 } else { 0.0 },
            t.accent.alpha(0.7),
        )
        .motion(theme::SNAP)
        .child(ic(
            &icons::SEARCH,
            13.0,
            if on_page { t.accent_text } else { t.text2 },
        ))
        .child(
            text_input(&s.query, theme::SMALL)
                .key(if primary_key {
                    "search-input"
                } else {
                    "sidebar-search"
                })
                .label("Search")
                .grow(1.0)
                .shrink()
                .single_line()
                .placeholder("Search", t.text2)
                .color(t.text)
                .on_edit(|s: &mut Lyra| &mut s.query)
                .on_input_change(|s: &mut Lyra, _tx: &mut rune::Tx| {
                    s.go(Page::Search);
                    s.on_query_changed();
                })
                .on_submit(|s: &mut Lyra, _tx: &mut rune::Tx| {
                    s.go(Page::Search);
                    s.search_now(true);
                })
                .on_focus_change(|s: &mut Lyra, f: bool, _tx: &mut rune::Tx| {
                    s.search_focused = f;
                    // Focusing the field opens Search (browse categories, then live results).
                    if f {
                        s.go(Page::Search);
                    }
                }),
        );
    if has_query {
        box_ = box_.child(
            el().key("sidebar-search-clear")
                .size(24.0, 24.0)
                .center()
                .role("button")
                .label("Clear search")
                .focusable(true)
                .on_press(|s: &mut Lyra| {
                    s.query = rune::TextEdit::new("");
                    s.on_query_changed();
                })
                .child(
                    el().size(18.0, 18.0)
                        .radius(9.0)
                        .center()
                        .hover(t.glass.hover)
                        .child(ic(&icons::CLOSE, 10.5, t.text3)),
                ),
        );
    }
    box_
}

fn sidebar(
    s: &Lyra,
    leading: f32,
    width: f32,
    open: bool,
    overlay_mode: bool,
    above_bar: bool,
    t: Theme,
) -> El {
    let toggle = icon_btn(
        "toggle-sidebar",
        &icons::SIDEBAR,
        16.0,
        t.text2,
        "Hide sidebar",
        t,
    )
    .on_press(move |s: &mut Lyra| {
        if overlay_mode {
            s.sidebar_overlay = false;
        } else {
            s.sidebar_open = false;
            s.save_soon();
        }
    });
    let search = sidebar_search(s, open && !overlay_mode, t);
    let header = if s.sidebar_logo == SidebarLogo::None {
        row()
            .key("sidebar-head")
            .w_full()
            .h(SEARCH_HEIGHT + 2.0 * SEARCH_INSET)
            .pl(leading.max(SEARCH_INSET))
            .pr(8.0)
            .center_y()
            .gap(6.0)
            .child(el().grow(1.0).shrink().min_w(0.0).child(search))
            .child(toggle)
    } else {
        // Leave four SVG units around the Apple artwork for antialiasing at fractional scales.
        let (mark, label, padding, max_scale) = if s.sidebar_logo == SidebarLogo::Lyra {
            (&icons::LYRA_WORDMARK, "Lyra", 0.0, 0.68)
        } else {
            (&icons::APPLE_MUSIC_WORDMARK, "Apple Music", 4.0, 0.66)
        };
        let inset = leading.max(14.0);
        let available = (width - inset - 42.0).max(0.0);
        let scale = (available / (mark.view - 2.0 * padding)).min(max_scale);
        let left = inset - padding * scale;
        let size = mark.view * scale;
        // Rune icons are square. Only expose the wordmark's painted band to layout.
        let wordmark = el()
            .key("sidebar-wordmark")
            .label(label)
            .size(size, 35.0 * scale)
            .clip_rounded(0.0)
            .offset(
                0.0,
                if s.sidebar_logo == SidebarLogo::Lyra {
                    1.0
                } else {
                    0.0
                },
            )
            .child(ic(mark, size, t.text).absolute(0.0, 0.0).a11y_hidden());
        let header = row()
            .key("sidebar-head")
            .h(48.0)
            .w_full()
            .pl(left)
            .pr(8.0)
            .center_y()
            .window_drag()
            .child(wordmark)
            .child(el().grow(1.0))
            .child(toggle);
        col().w_full().child(header).child(
            el().key("sidebar-search-wrap")
                .w_full()
                .px(SEARCH_INSET)
                .pb(SEARCH_INSET)
                .child(search),
        )
    };

    let mut list = col().key("nav").w_full().gap(1.0).px(10.0);
    for n in browse_nav() {
        list = list.child(nav_row(s, n.key, n.label, n.icon, n.page, t));
    }
    list = list.child(section_header("sec-lib", "Library", 16.0, t));
    for n in library_nav() {
        list = list.child(nav_row(s, n.key, n.label, n.icon, n.page, t));
    }
    let (pins, rest) = playlists::sections(s, t);
    if let Some(pins) = pins {
        list = list.child(pins);
    }
    if let Some(rest) = rest {
        list = list.child(rest);
    }

    let footer = col()
        .key("sidebar-foot")
        .w_full()
        .px(10.0)
        .py(8.0)
        .border_sides([t.hair, 0.0, 0.0, 0.0], t.sep_subtle)
        .child(nav_row(
            s,
            "nav-settings",
            "Settings",
            &icons::SETTINGS,
            Page::Settings,
            t,
        ));

    let inner = col()
        .key("sidebar-inner")
        .w(width)
        .h_full()
        .child(header)
        .child(
            col()
                .key("sidebar-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(32.0)
                .child(list.pb(6.0)),
        )
        .child(footer);
    let inner = if open { inner } else { inner.inert() };

    glass(
        el().key("sidebar")
            .pin(
                Some(INSET),
                Some(INSET),
                None,
                Some(if above_bar {
                    BAR_H + INSET * 2.0
                } else {
                    INSET
                }),
            )
            .w(width)
            .clip_rounded(PANEL_R)
            .offset(if open { 0.0 } else { -(width + INSET * 2.0) }, 0.0)
            .opacity(if open { 1.0 } else { 0.0 })
            .motion(theme::GLIDE)
            .child(inner),
        PANEL_R,
        Tint::Panel,
        t,
    )
}
