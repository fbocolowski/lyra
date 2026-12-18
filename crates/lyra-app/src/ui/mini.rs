//! Apple Music MiniPlayer: a compact square-artwork window (340×340) plus a compact strip
//! mode (340×84). Artwork fills the window; controls appear on hover over a Liquid Glass scrim
//! with play/pause, prev/next, scrubber, volume, always-on-top pin, and lyrics/up-next drawer.

use std::f32::consts::PI;

use rune::{Color, El, ScrollSpec, SurfaceFit, Transition, col, el, row, text};
use serde::{Deserialize, Serialize};

use crate::app::{Lyra, Panel};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, Tint, artwork, glass, ic, icon_btn, toggle_btn};
use crate::ui::player::{
    live_progress_fill, play_glyph, playing_next_list, scrub_drag, volume_slider,
};

/// Default logical dimensions for each MiniPlayer configuration.
pub const SQUARE_SIZE: (f32, f32) = (340.0, 340.0);
pub const SQUARE_DRAWER_SIZE: (f32, f32) = (340.0, 580.0);
pub const STRIP_SIZE: (f32, f32) = (340.0, 84.0);
pub const STRIP_DRAWER_SIZE: (f32, f32) = (340.0, 324.0);
pub const MIN_SIZE: (f32, f32) = (280.0, 84.0);

/// Layout variant of the MiniPlayer window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MiniStyle {
    #[default]
    Square,
    Strip,
}

/// Runtime state for MiniPlayer mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MiniState {
    pub active: bool,
    pub style: MiniStyle,
    pub on_top: bool,
    pub panel: Panel,
    /// Keeps hover controls visible (used by headless preview scenes).
    pub controls_pinned: bool,
}

impl MiniState {
    pub fn target_size(&self) -> (f32, f32) {
        match (self.style, self.panel != Panel::None) {
            (MiniStyle::Square, false) => SQUARE_SIZE,
            (MiniStyle::Square, true) => SQUARE_DRAWER_SIZE,
            (MiniStyle::Strip, false) => STRIP_SIZE,
            (MiniStyle::Strip, true) => STRIP_DRAWER_SIZE,
        }
    }
}

/// Top-level MiniPlayer view rendered in place of the full shell when `s.mini.active` is true.
pub fn view(s: &Lyra, w: f32, h: f32, t: Theme) -> El {
    let drawer_open = s.mini.panel != Panel::None;
    match s.mini.style {
        MiniStyle::Square => square_view(s, w, h, drawer_open, t),
        MiniStyle::Strip => strip_view(s, w, h, drawer_open, t),
    }
}

// ── Square artwork mode (340×340, or 340×580 with drawer) ────────────────────

fn square_view(s: &Lyra, w: f32, h: f32, drawer_open: bool, t: Theme) -> El {
    let docked_drawer = drawer_open && h >= w + 110.0;
    let art_h = if docked_drawer {
        w.min((h - 140.0).max(180.0))
    } else {
        h
    };
    let rest_opacity = if s.mini.controls_pinned { 1.0 } else { 0.0 };

    let art_layer = full_bleed_artwork(s, w, art_h, t);

    // Subtle legibility scrims at top and bottom when controls show over bright artwork.
    let top_scrim = el()
        .key("mini-top-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(72.0)
        .linear_gradient(
            PI,
            [(0.0, Color::BLACK.alpha(0.46)), (1.0, Color::TRANSPARENT)],
        )
        .a11y_hidden();
    let bottom_scrim = el()
        .key("mini-bottom-scrim")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(184.0)
        .linear_gradient(
            0.0,
            [(0.0, Color::BLACK.alpha(0.56)), (1.0, Color::TRANSPARENT)],
        )
        .a11y_hidden();

    let top_bar = square_top_bar(s, t);
    let control_card = square_control_card(s, t);

    let overlay = el()
        .key("mini-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .group_opacity(rest_opacity, 1.0)
        .motion(theme::SNAP)
        .child(top_scrim)
        .child(bottom_scrim)
        .child(top_bar)
        .child(control_card);

    let mut stage = el()
        .key("mini-square-stage")
        .w_full()
        .h(art_h)
        .clip_rounded(0.0)
        .hover_group()
        .child(art_layer)
        // Drag anywhere on the artwork to move the MiniPlayer window.
        .child(
            el().key("mini-drag")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .window_drag(),
        )
        // Thin resting progress hairline along the bottom edge of the artwork.
        .child(resting_progress_edge(s, rest_opacity, t))
        .child(overlay);

    if drawer_open && !docked_drawer {
        // Fallback when window height is constrained (e.g. fixed 340×340): float drawer inside.
        stage = stage.child(
            glass(
                el().key("mini-drawer-sheet")
                    .pin(Some(8.0), Some(46.0), Some(8.0), Some(8.0))
                    .clip_rounded(14.0)
                    .child(mini_drawer_inner(s, w - 16.0, t)),
                14.0,
                Tint::Panel,
                t,
            )
            .transition(Transition::offset(0.0, 14.0).combined(Transition::opacity()))
            .motion(theme::GLIDE),
        );
    }

    let mut root = col().key("mini-square").w_full().h_full().child(stage);
    if docked_drawer {
        root = root.child(
            el().key("mini-drawer")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(t.bg)
                .border_sides([t.hair, 0.0, 0.0, 0.0], t.sep)
                .child(mini_drawer_inner(s, w, t)),
        );
    }
    root
}

fn square_top_bar(s: &Lyra, t: Theme) -> El {
    let exit_btn = glass(
        el().key("mini-exit")
            .size(30.0, 30.0)
            .center()
            .role("button")
            .label("Return to main window")
            .focusable(true)
            .hover(t.glass.hover)
            .press_scale(0.92)
            .motion(theme::SNAP)
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_miniplayer(false, tx))
            .child(ic(&icons::EXPAND, 13.5, t.text)),
        15.0,
        Tint::Button,
        t,
    );

    let mode_btn = el()
        .key("mini-mode-strip")
        .size(32.0, 30.0)
        .center()
        .role("button")
        .label("Switch to compact strip")
        .focusable(true)
        .hover(t.glass.hover)
        .press_scale(0.92)
        .motion(theme::SNAP)
        .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_mini_style(MiniStyle::Strip, tx))
        .child(ic(&icons::MINI_STRIP, 14.0, t.text));

    let pin_on = s.mini.on_top;
    let mut pin_btn = el()
        .key("mini-pin")
        .size(32.0, 30.0)
        .center()
        .role("button")
        .label("Keep on top")
        .checked(pin_on)
        .focusable(true)
        .hover(t.glass.hover)
        .press_scale(0.92)
        .motion(theme::SNAP)
        .on_press(|s: &mut Lyra| s.toggle_mini_on_top())
        .child(ic(
            &icons::PIN,
            13.5,
            if pin_on { t.accent_text } else { t.text },
        ));
    if pin_on {
        pin_btn = pin_btn.fill(t.glass.sel);
    }

    let right_capsule = glass(
        row()
            .key("mini-top-actions")
            .h(30.0)
            .clip_rounded(15.0)
            .center_y()
            .child(mode_btn)
            .child(el().w(t.hair).h(14.0).fill(t.sep).a11y_hidden())
            .child(pin_btn),
        15.0,
        Tint::Button,
        t,
    );

    row()
        .key("mini-top-bar")
        .pin(Some(10.0), Some(10.0), Some(10.0), None)
        .h(30.0)
        .center_y()
        .child(exit_btn)
        .child(el().grow(1.0).h_full().window_drag())
        .child(right_capsule)
}

fn square_control_card(s: &Lyra, t: Theme) -> El {
    let has = s.now.is_some();
    let playing = s.is_playing();
    let ink = if has { t.text } else { t.text3 };

    let meta = track_meta_block(s, t);

    let transport = row()
        .key("mini-transport")
        .w_full()
        .h(34.0)
        .gap(16.0)
        .center_y()
        .justify_center()
        .opacity(if has { 1.0 } else { 0.45 })
        .child(
            icon_btn("mini-prev", &icons::PREV, 17.0, ink, "Previous", t)
                .size(32.0, 32.0)
                .on_press(|s: &mut Lyra| s.prev()),
        )
        .child(
            el().key("mini-play-pause")
                .size(38.0, 34.0)
                .radius(10.0)
                .center()
                .hover(t.glass.hover)
                .press_scale(0.9)
                .motion(theme::SNAP)
                .role("button")
                .label(if playing { "Pause" } else { "Play" })
                .focusable(true)
                .on_press(|s: &mut Lyra| s.toggle_play())
                .child(play_glyph(playing, 22.0, ink)),
        )
        .child(
            icon_btn("mini-next", &icons::NEXT, 17.0, ink, "Next", t)
                .size(32.0, 32.0)
                .on_press(|s: &mut Lyra| s.next()),
        );

    let scrubber = mini_scrubber(s, t);

    let utility = row()
        .key("mini-utility")
        .w_full()
        .h(26.0)
        .gap(6.0)
        .center_y()
        .child(volume_slider(s, 82.0, t.text2, t.track, t.text2, t.dark))
        .child(el().grow(1.0))
        .child(
            toggle_btn(
                "mini-lyrics",
                &icons::LYRICS,
                14.5,
                s.mini.panel == Panel::Lyrics,
                "Lyrics",
                t,
            )
            .size(26.0, 26.0)
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Lyrics, tx)),
        )
        .child(
            toggle_btn(
                "mini-queue",
                &icons::QUEUE,
                14.5,
                s.mini.panel == Panel::Queue,
                "Playing next",
                t,
            )
            .size(26.0, 26.0)
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Queue, tx)),
        );

    let body = col()
        .key("mini-controls")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .child(meta)
        .child(transport)
        .child(scrubber)
        .child(utility);

    glass(
        el().key("mini-card")
            .pin(Some(10.0), None, Some(10.0), Some(10.0))
            .clip_rounded(16.0)
            .child(body),
        16.0,
        Tint::Bar,
        t,
    )
}

// ── Strip mode (340×84, or 340×324 with drawer) ──────────────────────────────

fn strip_view(s: &Lyra, w: f32, h: f32, drawer_open: bool, t: Theme) -> El {
    let docked_drawer = drawer_open && h >= 180.0;
    let strip_h = if docked_drawer { 84.0 } else { h };
    let art_side = (strip_h - 16.0).clamp(40.0, 68.0);
    let hover_rest = if s.mini.controls_pinned { 1.0 } else { 0.0 };
    let idle_rest = if s.mini.controls_pinned { 0.0 } else { 1.0 };

    // Artwork fills the strip canvas cleanly behind a frosted layer.
    let bg_art = full_bleed_artwork(s, w, strip_h, t);
    let bg_glass = el()
        .key("mini-strip-frost")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(if t.glass.solid {
            t.glass.opaque
        } else {
            t.glass.bar
        })
        .backdrop_blur(if t.glass.solid { 0.0 } else { 22.0 })
        .a11y_hidden();

    // Resting state: square artwork tile on the left, song + artist + progress hairline on the right.
    let thumb = match &s.now {
        Some(tr) => artwork(s, tr.artwork.as_ref(), art_side, art_side, 8.0, t),
        None => el()
            .size(art_side, art_side)
            .radius(8.0)
            .continuous_corners()
            .center()
            .fill(t.control)
            .child(ic(&icons::NOTE, 20.0, t.text3)),
    };

    let rest_content = row()
        .key("mini-strip-rest")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .px(10.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .window_drag()
        .group_opacity(idle_rest, 0.0)
        .motion(theme::SNAP)
        .child(thumb)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(track_meta_block(s, t))
                .child(compact_progress_bar(s, t)),
        );

    // Hover glass scrim: compact title + actions, transport + volume, and interactive scrubber.
    let hover_controls = strip_hover_controls(s, hover_rest, t);

    let stage = el()
        .key("mini-strip-stage")
        .w_full()
        .h(strip_h)
        .clip_rounded(0.0)
        .hover_group()
        .child(bg_art)
        .child(bg_glass)
        .child(rest_content)
        .child(hover_controls);

    let mut root = col().key("mini-strip").w_full().h_full().child(stage);
    if docked_drawer {
        root = root.child(
            el().key("mini-drawer")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(t.bg)
                .border_sides([t.hair, 0.0, 0.0, 0.0], t.sep)
                .child(mini_drawer_inner(s, w, t)),
        );
    }
    root
}

fn strip_hover_controls(s: &Lyra, rest_opacity: f32, t: Theme) -> El {
    let has = s.now.is_some();
    let playing = s.is_playing();
    let ink = if has { t.text } else { t.text3 };
    let title_str = s
        .now
        .as_ref()
        .map(|tr| tr.title.as_str())
        .unwrap_or("Not playing");

    let mini_btn = |key: &str, i: &'static rune::Icon, on: bool, label: &str| {
        let color = if on { t.accent_text } else { t.text2 };
        let mut b = el()
            .key(key)
            .size(22.0, 22.0)
            .radius(5.0)
            .center()
            .role("button")
            .label(label)
            .checked(on)
            .focusable(true)
            .hover(t.glass.hover)
            .press_scale(0.92)
            .motion(theme::SNAP)
            .child(ic(i, 12.5, color));
        if on {
            b = b.fill(t.glass.sel);
        }
        b
    };

    let top_row = row()
        .key("mini-strip-top")
        .w_full()
        .h(22.0)
        .gap(3.0)
        .center_y()
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .h_full()
                .center_y()
                .window_drag()
                .child(
                    text(title_str)
                        .font(theme::SMALL_STRONG)
                        .color(t.text)
                        .w_full()
                        .truncate(),
                ),
        )
        .child(
            mini_btn(
                "mini-lyrics",
                &icons::LYRICS,
                s.mini.panel == Panel::Lyrics,
                "Lyrics",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Lyrics, tx)),
        )
        .child(
            mini_btn(
                "mini-queue",
                &icons::QUEUE,
                s.mini.panel == Panel::Queue,
                "Playing next",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Queue, tx)),
        )
        .child(
            mini_btn(
                "mini-mode-square",
                &icons::MINI_SQUARE,
                false,
                "Switch to square artwork",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_mini_style(MiniStyle::Square, tx)),
        )
        .child(
            mini_btn("mini-pin", &icons::PIN, s.mini.on_top, "Keep on top")
                .on_press(|s: &mut Lyra| s.toggle_mini_on_top()),
        )
        .child(
            mini_btn("mini-exit", &icons::EXPAND, false, "Return to main window")
                .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_miniplayer(false, tx)),
        );

    let mid_row = row()
        .key("mini-strip-mid")
        .w_full()
        .h(26.0)
        .gap(6.0)
        .center_y()
        .child(
            row()
                .key("mini-transport")
                .gap(4.0)
                .center_y()
                .opacity(if has { 1.0 } else { 0.45 })
                .child(
                    icon_btn("mini-prev", &icons::PREV, 14.0, ink, "Previous", t)
                        .size(24.0, 24.0)
                        .on_press(|s: &mut Lyra| s.prev()),
                )
                .child(
                    el().key("mini-play-pause")
                        .size(28.0, 26.0)
                        .radius(7.0)
                        .center()
                        .hover(t.glass.hover)
                        .press_scale(0.9)
                        .motion(theme::SNAP)
                        .role("button")
                        .label(if playing { "Pause" } else { "Play" })
                        .focusable(true)
                        .on_press(|s: &mut Lyra| s.toggle_play())
                        .child(play_glyph(playing, 17.5, ink)),
                )
                .child(
                    icon_btn("mini-next", &icons::NEXT, 14.0, ink, "Next", t)
                        .size(24.0, 24.0)
                        .on_press(|s: &mut Lyra| s.next()),
                ),
        )
        .child(el().grow(1.0))
        .child(volume_slider(s, 72.0, t.text2, t.track, t.text2, t.dark));

    col()
        .key("mini-strip-controls")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .px(10.0)
        .py(6.0)
        .gap(3.0)
        .justify_center()
        .fill(if t.glass.solid {
            t.glass.opaque
        } else {
            t.glass.bar.alpha((t.glass.bar.a + 0.06).min(0.94))
        })
        .group_opacity(rest_opacity, 1.0)
        .motion(theme::SNAP)
        .child(top_row)
        .child(mid_row)
        .child(mini_scrubber(s, t))
}

// ── Shared MiniPlayer building blocks ────────────────────────────────────────

fn full_bleed_artwork(s: &Lyra, w: f32, h: f32, t: Theme) -> El {
    let art = s.now.as_ref().and_then(|tr| tr.artwork.as_ref());
    let base = el().key("mini-art").w(w).h(h).clip_rounded(0.0).role("img");
    if let Some(a) = s.art.get(art) {
        base.pixels_fit(&a.px, SurfaceFit::Fill)
    } else {
        let bg = theme::placeholder_bg(art, t);
        let note_color = if bg.luminance() > 0.35 {
            Color::BLACK.alpha(0.28)
        } else {
            Color::WHITE.alpha(0.30)
        };
        let note_size = (w.min(h) * 0.30).clamp(18.0, 64.0);
        let mut ph = base.fill(bg).center();
        if let Some(art) = art.filter(|a| !a.url_template.is_empty()) {
            let art = art.clone();
            let px = if w >= 220.0 {
                crate::art::LARGE
            } else {
                crate::art::SMALL
            };
            ph = ph.child(
                el().key(format!("mini-load-{px}-{}", art.url_template))
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .on_visible(move |s: &mut Lyra, visible, _tx: &mut rune::Tx| {
                        if visible {
                            s.want_art(Some(&art), px);
                        }
                    }),
            );
        }
        ph.child(ic(&icons::NOTE, note_size, note_color))
    }
}

fn track_meta_block(s: &Lyra, t: Theme) -> El {
    let Some(tr) = s.now.as_ref() else {
        return col()
            .key("mini-meta")
            .w_full()
            .gap(1.0)
            .child(text("Not playing").font(theme::SMALL_STRONG).color(t.text2))
            .child(
                text("Choose a song to start listening")
                    .font(theme::CARD_SUB)
                    .color(t.text3)
                    .w_full()
                    .truncate(),
            );
    };
    let mut title = row().w_full().min_w(0.0).gap(5.0).center_y().child(
        text(tr.title.as_str())
            .font(theme::SMALL_STRONG)
            .color(t.text)
            .shrink()
            .truncate(),
    );
    if tr.explicit {
        title = title.child(kit::explicit_mark(t));
    }
    let subtitle = if tr.album.is_empty() {
        tr.artist.clone()
    } else if tr.artist.is_empty() {
        tr.album.clone()
    } else {
        format!("{} · {}", tr.artist, tr.album)
    };
    col()
        .key("mini-meta")
        .w_full()
        .min_w(0.0)
        .gap(1.0)
        .child(title)
        .child(
            text(subtitle)
                .font(theme::CARD_SUB)
                .color(t.text2)
                .w_full()
                .truncate(),
        )
}

fn resting_progress_edge(s: &Lyra, controls_rest_opacity: f32, t: Theme) -> El {
    let fill = live_progress_fill(
        s,
        el().key("mini-edge-fill")
            .w_full()
            .h_full()
            .origin(0.0, 0.5)
            .fill(t.accent),
    );
    el().key("mini-edge-progress")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(3.0)
        .fill(Color::BLACK.alpha(0.32))
        .group_opacity(
            if controls_rest_opacity > 0.5 {
                0.0
            } else {
                1.0
            },
            0.0,
        )
        .motion(theme::SNAP)
        .a11y_hidden()
        .child(fill)
}

fn compact_progress_bar(s: &Lyra, t: Theme) -> El {
    let fill = live_progress_fill(
        s,
        el().key("mini-strip-fill")
            .w_full()
            .h_full()
            .radius(1.5)
            .origin(0.0, 0.5)
            .fill(t.accent),
    );
    el().key("mini-strip-progress")
        .w_full()
        .h(3.0)
        .radius(1.5)
        .fill(t.track)
        .a11y_hidden()
        .child(fill)
}

fn mini_scrubber(s: &Lyra, t: Theme) -> El {
    let fill = live_progress_fill(
        s,
        el().key("mini-bar-fill")
            .w_full()
            .h_full()
            .radius(1.5)
            .origin(0.0, 0.5)
            .fill(t.accent),
    );
    let dur = s.progress.duration_ms();
    let frac = s.progress.fraction(s.clock);
    let time = |key: &str, init: &str, live: &rune::LiveText, end: bool| {
        let mut r = row().key(key).w(32.0).center_y();
        if end {
            r = r.justify_end();
        }
        r.child(
            text(init.to_string())
                .font(theme::NUM_TINY)
                .color(t.text3)
                .live_text(live),
        )
    };
    let track = el()
        .key("mini-progress")
        .grow(1.0)
        .h(12.0)
        .center_y()
        .hover_group()
        .role("slider")
        .label("Song position")
        .range_value((frac * 100.0) as f64, 0.0, 100.0)
        .focusable(true)
        .on_drag(move |s: &mut Lyra, d: &mut rune::Drag, tx: &mut rune::Tx| {
            scrub_drag(s, d, tx, dur);
        })
        .child(
            el().key("mini-track")
                .w_full()
                .h(3.0)
                .radius(1.5)
                .fill(t.track)
                .group_fill(t.badge_border)
                .motion(theme::SNAP)
                .child(fill),
        );
    row()
        .key("mini-scrubber")
        .w_full()
        .h(14.0)
        .gap(6.0)
        .center_y()
        .child(time("mini-elapsed", "0:00", &s.progress.elapsed, true))
        .child(track)
        .child(time(
            "mini-remaining",
            "-0:00",
            &s.progress.remaining,
            false,
        ))
}

fn mini_drawer_inner(s: &Lyra, w: f32, t: Theme) -> El {
    let (title, body) = match s.mini.panel {
        Panel::Lyrics => (
            "Lyrics",
            super::lyrics::drawer(s, (w - 2.0 * super::lyrics::DRAWER_PAD_X).max(120.0), t),
        ),
        _ => (
            "Playing next",
            playing_next_list(s, (w - 24.0).max(160.0), t, false),
        ),
    };
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(
            row()
                .key("mini-drawer-head")
                .h(38.0)
                .w_full()
                .pl(14.0)
                .pr(8.0)
                .center_y()
                .border_sides([0.0, 0.0, t.hair, 0.0], t.sep_subtle)
                .child(text(title).font(theme::BODY_STRONG).color(t.text).grow(1.0))
                .child(
                    icon_btn(
                        "mini-close-drawer",
                        &icons::CLOSE,
                        12.5,
                        t.text2,
                        "Close",
                        t,
                    )
                    .size(24.0, 24.0)
                    .on_press(|s: &mut Lyra, tx: &mut rune::Tx| {
                        s.toggle_mini_panel(Panel::None, tx);
                    }),
                ),
        )
        .child({
            let mut scroll = col()
                .key("drawer-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(16.0);
            if s.mini.panel == Panel::Lyrics {
                let hand = s.lyric_hand.clone();
                scroll = scroll.on_scroll_offset(move |pos| {
                    crate::ui::lyrics::note_scroll(&hand, pos);
                });
            }
            scroll.child(body)
        })
}

#[cfg(test)]
mod tests {
    use super::{
        MiniState, MiniStyle, SQUARE_DRAWER_SIZE, SQUARE_SIZE, STRIP_DRAWER_SIZE, STRIP_SIZE,
    };
    use crate::app::Panel;

    #[test]
    fn target_size_matches_style_and_drawer_state() {
        let mut st = MiniState::default();
        assert_eq!(st.target_size(), SQUARE_SIZE);
        st.panel = Panel::Lyrics;
        assert_eq!(st.target_size(), SQUARE_DRAWER_SIZE);
        st.style = MiniStyle::Strip;
        assert_eq!(st.target_size(), STRIP_DRAWER_SIZE);
        st.panel = Panel::None;
        assert_eq!(st.target_size(), STRIP_SIZE);
    }
}
