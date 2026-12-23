//! Apple Music MiniPlayer: a compact square-artwork window (340×340) plus a compact strip
//! mode (340×84). Artwork fills the window; controls appear on hover over a Liquid Glass scrim
//! with play/pause, prev/next, scrubber, volume, always-on-top pin, and lyrics/up-next drawer.

use std::f32::consts::PI;

use rune::{Color, El, Transition, col, el, row};
use serde::{Deserialize, Serialize};

use crate::app::{Lyra, Panel};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::automix;
use crate::ui::kit::{
    self, ChildOpt, Tint, button_box, flex_col, glass, ic, icon_btn, pin_fill, toggle_btn,
};
use crate::ui::player::{
    clock_label, clock_sample, drawer_body, live_progress_fill, play_pause_btn, scrub_drag,
    scrubber_track, volume_slider,
};

pub const SQUARE_SIZE: (f32, f32) = (340.0, 340.0);
pub const SQUARE_DRAWER_SIZE: (f32, f32) = (340.0, 580.0);
pub const STRIP_SIZE: (f32, f32) = (340.0, 84.0);
pub const STRIP_DRAWER_SIZE: (f32, f32) = (340.0, 324.0);
pub const MIN_SIZE: (f32, f32) = (280.0, 84.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MiniStyle {
    #[default]
    Square,
    Strip,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MiniState {
    pub active: bool,
    pub style: MiniStyle,
    pub on_top: bool,
    pub panel: Panel,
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

pub fn view(s: &Lyra, w: f32, h: f32, t: Theme) -> El {
    let open = s.mini.panel != Panel::None;
    match s.mini.style {
        MiniStyle::Square => square_view(s, w, h, open, t),
        MiniStyle::Strip => strip_view(s, w, h, open, t),
    }
}

fn with_docked_drawer(key: &str, stage: El, s: &Lyra, w: f32, docked: bool, t: Theme) -> El {
    col()
        .key(key)
        .w_full()
        .h_full()
        .child(stage)
        .child_opt(docked.then(|| {
            el().key("mini-drawer")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(t.bg)
                .border_sides([t.hair, 0.0, 0.0, 0.0], t.sep)
                .child(mini_drawer_inner(s, w, t))
        }))
}

#[allow(clippy::too_many_arguments)]
fn mini_glyph_btn(
    key: &str,
    w: f32,
    h: f32,
    r: f32,
    i: &'static rune::Icon,
    sz: f32,
    on: bool,
    idle_ink: Color,
    title: &str,
    t: Theme,
) -> El {
    let b = button_box(key, w, h, r, title)
        .checked(on)
        .hover(t.glass.hover)
        .press_scale(0.92)
        .motion(theme::SNAP)
        .child(ic(i, sz, if on { t.accent_text } else { idle_ink }));
    if on { b.fill(t.glass.sel) } else { b }
}

// ── Square artwork mode (340×340, or 340×580 with drawer) ────────────────────

fn square_view(s: &Lyra, w: f32, h: f32, drawer_open: bool, t: Theme) -> El {
    let docked = drawer_open && h >= w + 110.0;
    let art_h = if docked {
        w.min((h - 140.0).max(180.0))
    } else {
        h
    };
    let rest_op = if s.mini.controls_pinned { 1.0 } else { 0.0 };
    let overlay = pin_fill(el().key("mini-overlay"))
        .group_opacity(rest_op, 1.0)
        .motion(theme::SNAP)
        .child(
            el().key("mini-top-scrim")
                .pin(Some(0.0), Some(0.0), Some(0.0), None)
                .h(80.0)
                .linear_gradient(
                    PI,
                    [
                        (0.0, Color::BLACK.alpha(0.58)),
                        (0.55, Color::BLACK.alpha(0.24)),
                        (1.0, Color::TRANSPARENT),
                    ],
                )
                .a11y_hidden(),
        )
        .child(
            el().key("mini-bottom-scrim")
                .pin(Some(0.0), None, Some(0.0), Some(0.0))
                .h(192.0)
                .linear_gradient(
                    0.0,
                    [(0.0, Color::BLACK.alpha(0.60)), (1.0, Color::TRANSPARENT)],
                )
                .a11y_hidden(),
        )
        .child(square_top_bar(s, t))
        .child(square_control_card(s, t));

    let stage = el()
        .key("mini-square-stage")
        .w_full()
        .h(art_h)
        .clip_rounded(0.0)
        .hover_group()
        .child(full_bleed_artwork(s, w, art_h, t))
        .child_opt(automix::cover_notice(s).map(|notice| {
            // The control card says it while it is up.
            pin_fill(el().key("mini-mix"))
                .inert()
                .group_opacity(1.0 - rest_op, 0.0)
                .motion(theme::SNAP)
                .child(notice)
        }))
        .child(pin_fill(el().key("mini-drag")).window_drag())
        .child(
            progress_bar(
                s,
                "mini-edge-progress",
                "mini-edge-fill",
                0.0,
                Color::BLACK.alpha(0.32),
                t,
            )
            .pin(Some(0.0), None, Some(0.0), Some(0.0))
            .group_opacity(if rest_op > 0.5 { 0.0 } else { 1.0 }, 0.0)
            .motion(theme::SNAP),
        )
        .child(overlay)
        .child_opt((drawer_open && !docked).then(|| {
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
            .motion(theme::GLIDE)
        }));
    with_docked_drawer("mini-square", stage, s, w, docked, t)
}

fn square_top_bar(s: &Lyra, t: Theme) -> El {
    let exit_btn = glass(
        mini_glyph_btn(
            "mini-exit",
            30.0,
            30.0,
            0.0,
            &icons::EXPAND,
            13.5,
            false,
            t.text,
            "Return to main window",
            t,
        )
        .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_miniplayer(false, tx)),
        15.0,
        Tint::Button,
        t,
    );
    let right = glass(
        row()
            .key("mini-top-actions")
            .h(30.0)
            .clip_rounded(15.0)
            .center_y()
            .child(
                mini_glyph_btn(
                    "mini-mode-strip",
                    32.0,
                    30.0,
                    0.0,
                    &icons::MINI_STRIP,
                    14.0,
                    false,
                    t.text,
                    "Switch to compact strip",
                    t,
                )
                .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_mini_style(MiniStyle::Strip, tx)),
            )
            .child(kit::v_sep(14.0, t.sep, t))
            .child(
                mini_glyph_btn(
                    "mini-pin",
                    32.0,
                    30.0,
                    0.0,
                    &icons::PIN,
                    13.5,
                    s.mini.on_top,
                    t.text,
                    "Keep on top",
                    t,
                )
                .on_press(|s: &mut Lyra| s.toggle_mini_on_top()),
            ),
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
        .child(right)
}

fn mini_transport(s: &Lyra, compact: bool, t: Theme) -> El {
    let has = s.now.is_some();
    let ink = if has { t.text } else { t.text3 };
    let (gap, nav_sz, nav_box, pw, ph, pr, pg) = if compact {
        (4.0, 14.0, 24.0, 28.0, 26.0, 7.0, 18.0)
    } else {
        (18.0, 17.0, 32.0, 38.0, 34.0, 10.0, 22.0)
    };
    let play_btn = play_pause_btn(
        "mini-play-pause",
        s.is_playing(),
        pw,
        ph,
        pr,
        pg,
        ink,
        t.glass.hover,
        t.press,
    );
    let r = row()
        .key("mini-transport")
        .gap(gap)
        .center_y()
        .opacity(if has { 1.0 } else { 0.45 })
        .child(
            icon_btn("mini-prev", &icons::PREV, nav_sz, ink, "Previous", t)
                .size(nav_box, nav_box)
                .radius(nav_box / 2.0)
                .on_press(|s: &mut Lyra| s.prev()),
        )
        .child(play_btn)
        .child(
            icon_btn("mini-next", &icons::NEXT, nav_sz, ink, "Next", t)
                .size(nav_box, nav_box)
                .radius(nav_box / 2.0)
                .on_press(|s: &mut Lyra| s.next()),
        );
    if compact {
        r
    } else {
        r.w_full().h(38.0).justify_center()
    }
}

fn square_control_card(s: &Lyra, t: Theme) -> El {
    let panel_btn = |key: &str, i: &'static rune::Icon, target: Panel, title: &str| {
        toggle_btn(key, i, 14.5, s.mini.panel == target, title, t)
            .size(26.0, 26.0)
            .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(target, tx))
    };
    let utility = row()
        .key("mini-utility")
        .w_full()
        .h(26.0)
        .gap(4.0)
        .center_y()
        .child(volume_slider(s, 84.0, t.text2, t.track, t.text2, t.dark))
        .child(el().grow(1.0))
        .child(panel_btn(
            "mini-lyrics",
            &icons::LYRICS,
            Panel::Lyrics,
            "Lyrics",
        ))
        .child(panel_btn(
            "mini-queue",
            &icons::QUEUE,
            Panel::Queue,
            "Playing next",
        ));
    let body = col()
        .key("mini-controls")
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .child(track_meta_block(s, t))
        .child(mini_transport(s, false, t))
        .child(mini_scrubber(s, t))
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

// ── Strip mode (540×76 / 340×84, or 340×324 with drawer) ─────────────────────

fn strip_view(s: &Lyra, w: f32, h: f32, drawer_open: bool, t: Theme) -> El {
    let docked = drawer_open && h >= 180.0;
    let tiled = !docked && h > 96.0;
    let strip_h = if docked {
        84.0
    } else if tiled {
        80.0
    } else {
        h
    };
    let card_w = if tiled {
        (w - 32.0).clamp(w.min(280.0), 560.0)
    } else {
        w
    };
    let pad_x = if card_w < 360.0 { 10.0 } else { 12.0 };
    let art_side = if card_w < 320.0 {
        44.0
    } else {
        (strip_h - 24.0).clamp(42.0, 52.0)
    };
    let wide = card_w >= 420.0;
    let utility_rest = if s.mini.controls_pinned { 1.0 } else { 0.78 };
    let bg_glass = pin_fill(el().key("mini-strip-frost"))
        .fill(if t.glass.solid {
            t.glass.opaque
        } else {
            t.glass.bar
        })
        .backdrop_blur(if t.glass.solid { 0.0 } else { 22.0 })
        .a11y_hidden();
    let top_rim = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(t.hair)
        .fill(t.glass.rim_top)
        .a11y_hidden();
    let thumb = match &s.now {
        Some(_) => {
            automix::cover(s, art_side, art_side, 8.0, true, t).shadow(1.0, 4.0, t.shadow_soft)
        }
        None => el()
            .size(art_side, art_side)
            .radius(8.0)
            .continuous_corners()
            .center()
            .fill(t.control)
            .border(t.hair, t.art_border)
            .child(ic(&icons::NOTE, 18.0, t.text3)),
    };
    let identity = row()
        .key("mini-strip-identity")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .gap(if card_w < 320.0 { 8.0 } else { 10.0 })
        .center_y()
        .window_drag()
        .child(thumb)
        .child(strip_meta_block(s, t));
    let controls = if wide {
        let vol_w = if card_w >= 480.0 { 56.0 } else { 44.0 };
        row()
            .key("mini-strip-controls")
            .gap(10.0)
            .center_y()
            .child(mini_transport(s, true, t))
            .child(volume_slider(s, vol_w, t.text2, t.track, t.text2, t.dark))
            .child(kit::v_sep(18.0, t.sep, t))
            .child(
                strip_utility_cluster(s, false, t)
                    .group_opacity(utility_rest, 1.0)
                    .motion(theme::SNAP),
            )
    } else {
        col()
            .key("mini-strip-controls")
            .gap(4.0)
            .items_end()
            .justify_center()
            .child(
                strip_utility_cluster(s, card_w < 320.0, t)
                    .group_opacity(utility_rest, 1.0)
                    .motion(theme::SNAP),
            )
            .child(mini_transport(s, true, t))
    };
    let main_row = row()
        .key("mini-strip-row")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(3.0))
        .px(pad_x)
        .gap(if wide { 10.0 } else { 8.0 })
        .center_y()
        .child(identity)
        .child(controls);

    if tiled {
        let card = glass(
            el().key("mini-strip-stage")
                .w(card_w)
                .h(strip_h)
                .clip_rounded(14.0)
                .hover_group()
                .child(main_row)
                .child(strip_edge_scrubber(s, t)),
            14.0,
            Tint::Bar,
            t,
        );
        return el()
            .key("mini-strip")
            .w_full()
            .h_full()
            .clip_rounded(0.0)
            .fill(t.bg)
            .child(
                full_bleed_artwork(s, w, h, t)
                    .blur(if t.glass.solid { 0.0 } else { 44.0 })
                    .opacity(if t.glass.solid { 0.0 } else { 0.42 })
                    .a11y_hidden(),
            )
            .child(
                pin_fill(el().key("mini-strip-backdrop-scrim"))
                    .fill(t.bg.alpha(if t.glass.solid { 1.0 } else { 0.72 }))
                    .a11y_hidden(),
            )
            .child(pin_fill(el().key("mini-drag")).window_drag())
            .child(pin_fill(el().center().px(16.0)).child(card));
    }

    let stage = el()
        .key("mini-strip-stage")
        .w_full()
        .h(strip_h)
        .clip_rounded(0.0)
        .hover_group()
        .child(full_bleed_artwork(s, w, strip_h, t))
        .child(bg_glass)
        .child(top_rim)
        .child(main_row)
        .child(strip_edge_scrubber(s, t));
    with_docked_drawer("mini-strip", stage, s, w, docked, t)
}

fn strip_utility_cluster(s: &Lyra, ultra_compact: bool, t: Theme) -> El {
    let (side, icon_sz, gap) = if ultra_compact {
        (22.0, 12.0, 2.0)
    } else {
        (24.0, 13.0, 4.0)
    };
    let btn = |key: &str, i: &'static rune::Icon, on: bool, lbl: &str| {
        mini_glyph_btn(key, side, side, 6.0, i, icon_sz, on, t.text2, lbl, t)
    };
    row()
        .key("mini-strip-utility")
        .gap(gap)
        .center_y()
        .child(
            btn(
                "mini-lyrics",
                &icons::LYRICS,
                s.mini.panel == Panel::Lyrics,
                "Lyrics",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Lyrics, tx)),
        )
        .child(
            btn(
                "mini-queue",
                &icons::QUEUE,
                s.mini.panel == Panel::Queue,
                "Playing next",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::Queue, tx)),
        )
        .child(
            btn(
                "mini-mode-square",
                &icons::MINI_SQUARE,
                false,
                "Switch to square artwork",
            )
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_mini_style(MiniStyle::Square, tx)),
        )
        .child(
            btn("mini-pin", &icons::PIN, s.mini.on_top, "Keep on top")
                .on_press(|s: &mut Lyra| s.toggle_mini_on_top()),
        )
        .child(
            btn("mini-exit", &icons::EXPAND, false, "Return to main window")
                .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.set_miniplayer(false, tx)),
        )
}

fn strip_meta_block(s: &Lyra, t: Theme) -> El {
    let Some(tr) = s.now.as_ref() else {
        return flex_col()
            .key("mini-meta")
            .gap(2.0)
            .child(kit::label_trunc("Not playing", theme::BODY_STRONG, t.text2))
            .child(kit::label_trunc("Choose a song", theme::SMALL, t.text3));
    };
    let sub = if !tr.artist.is_empty() {
        tr.artist.as_str()
    } else {
        tr.album.as_str()
    };
    flex_col()
        .key("mini-meta")
        .gap(2.0)
        .child(automix::handover(
            s,
            kit::title_with_explicit(
                &tr.title,
                theme::BODY_STRONG,
                t.text,
                5.0,
                tr.explicit,
                false,
                t,
            ),
        ))
        .child(automix::subtitle(
            s,
            kit::label_trunc(sub, theme::SMALL, t.text2),
            theme::SMALL,
            t.text2,
        ))
}

fn strip_edge_scrubber(s: &Lyra, t: Theme) -> El {
    let fill = live_progress_fill(
        s,
        el().key("mini-strip-fill")
            .w_full()
            .h_full()
            .origin(0.0, 0.5)
            .fill(t.accent),
    );
    let dur = s.progress.duration_ms();
    let frac = s.progress.fraction(s.clock);
    el().key("mini-progress")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(10.0)
        .hover_group()
        .role("slider")
        .label("Song position")
        .range_value((frac * 100.0) as f64, 0.0, 100.0)
        .focusable(true)
        .on_step(|s: &mut Lyra, delta: i32, _tx: &mut rune::Tx| {
            s.seek_by(f64::from(delta) * 5_000.0);
        })
        .on_step_limit(|s: &mut Lyra, max: bool, _tx: &mut rune::Tx| {
            let target = if max { s.progress.duration_ms() } else { 0.0 };
            s.seek_ms(target);
        })
        .on_drag(move |s: &mut Lyra, d: &mut rune::Drag, tx: &mut rune::Tx| {
            scrub_drag(s, d, tx, dur);
        })
        .child(
            el().key("mini-strip-progress")
                .pin(Some(0.0), None, Some(0.0), Some(0.0))
                .h(3.0)
                .fill(t.track)
                .group_fill(t.badge_border)
                .motion(theme::SNAP)
                .child(fill),
        )
}

// ── Shared MiniPlayer building blocks ────────────────────────────────────────

fn full_bleed_artwork(s: &Lyra, w: f32, h: f32, t: Theme) -> El {
    automix::cover(s, w, h, 0.0, false, t).key("mini-art")
}

fn track_meta_block(s: &Lyra, t: Theme) -> El {
    let Some(tr) = s.now.as_ref() else {
        return col()
            .key("mini-meta")
            .w_full()
            .gap(2.0)
            .child(kit::label("Not playing", theme::BODY_STRONG, t.text2))
            .child(kit::label_trunc(
                "Choose a song to start listening",
                theme::SMALL,
                t.text3,
            ));
    };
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
        .gap(2.0)
        .child(automix::handover(
            s,
            kit::title_with_explicit(
                &tr.title,
                theme::BODY_STRONG,
                t.text,
                5.0,
                tr.explicit,
                false,
                t,
            ),
        ))
        .child(automix::subtitle(
            s,
            kit::label_trunc(subtitle, theme::SMALL, t.text2),
            theme::SMALL,
            t.text2,
        ))
}

fn progress_bar(s: &Lyra, key: &str, fill_key: &str, radius: f32, track: Color, t: Theme) -> El {
    let fill = live_progress_fill(
        s,
        el().key(fill_key)
            .w_full()
            .h_full()
            .radius(radius)
            .origin(0.0, 0.5)
            .fill(t.accent),
    );
    el().key(key)
        .h(3.0)
        .radius(radius)
        .fill(track)
        .a11y_hidden()
        .child(fill)
}

fn mini_scrubber(s: &Lyra, t: Theme) -> El {
    let dur = s.progress.duration_ms();
    let el_live = s.progress.elapsed.get();
    let rem_live = s.progress.remaining.get();
    let elapsed = clock_sample(&el_live, dur, false);
    let remaining = clock_sample(&rem_live, dur, true);
    let track = scrubber_track(
        s,
        "mini-progress",
        "mini-track",
        "mini-bar-fill",
        12.0,
        3.0,
        t.track,
        t.badge_border,
        t.accent,
    )
    .grow(1.0);
    row()
        .key("mini-scrubber")
        .w_full()
        .h(14.0)
        .gap(6.0)
        .center_y()
        .child(clock_label(
            "mini-elapsed",
            &elapsed,
            &s.progress.elapsed,
            t.text3,
        ))
        .child(track)
        .child(clock_label(
            "mini-remaining",
            &remaining,
            &s.progress.remaining,
            t.text3,
        ))
}

fn mini_drawer_inner(s: &Lyra, w: f32, t: Theme) -> El {
    let (title, body) = drawer_body(s, s.mini.panel, w, 16.0, t);
    let head = row()
        .key("mini-drawer-head")
        .h(38.0)
        .w_full()
        .pl(14.0)
        .pr(8.0)
        .center_y()
        .border_sides([0.0, 0.0, t.hair, 0.0], t.sep_subtle)
        .child(kit::label(title, theme::BODY_STRONG, t.text).grow(1.0))
        .child_opt((s.mini.panel == Panel::Lyrics).then(|| {
            crate::ui::lyrics_options::button("mini-lyrics-options", s, t.text2, t.accent_text, t)
        }))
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
            .on_press(|s: &mut Lyra, tx: &mut rune::Tx| s.toggle_mini_panel(Panel::None, tx)),
        );
    col().w_full().h_full().min_h(0.0).child(head).child(body)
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

    #[test]
    fn strip_mode_docks_scrubber_directly_under_bar_on_tall_tiled_windows() {
        use crate::app::{Lyra, Saved};
        use crate::backend::Backend;
        use lyra_core::Track;
        use rune::{Env, Runtime};

        let make_app = || {
            let mut s = Lyra::new(Backend::mock(), Saved::default());
            s.sync = true;
            s.mini.active = true;
            s.mini.style = MiniStyle::Strip;
            s.mini.panel = Panel::None;
            s.now = Some(Track {
                id: "t1".into(),
                title: "Midnight City".into(),
                artist: "M83".into(),
                album: "Hurry Up, We're Dreaming".into(),
                ..Default::default()
            });
            s
        };

        // Tall tiling WM window (540x600): compact strip card is centered and scrubber sits
        // directly beneath the bar (<= 84px from bar top), NOT 500px lower at window bottom.
        let mut tall = Runtime::new(make_app(), crate::ui::view, (540.0, 600.0), Env::default());
        tall.frame(0.0);
        tall.frame(0.2);
        let stage = tall.presented("mini-strip-stage").expect("strip stage").0;
        let row_r = tall.presented("mini-strip-row").expect("strip row").0;
        let scrub = tall
            .presented("mini-strip-progress")
            .expect("strip scrubber")
            .0;
        assert!(
            stage[3] <= 84.0,
            "tiled strip card height should stay compact, got {stage:?}"
        );
        let span = (scrub[1] + scrub[3]) - row_r[1];
        assert!(
            (72.0..=84.0).contains(&span),
            "scrubber must dock directly beneath strip bar (span={span:.1}, row={row_r:?}, scrub={scrub:?})"
        );
        assert!(
            stage[1] > 200.0 && stage[1] + stage[3] < 400.0,
            "tiled strip card should center vertically in 600px window: {stage:?}"
        );

        // Normal floating strip window (540x76): fills edge-to-edge cleanly.
        let mut float = Runtime::new(make_app(), crate::ui::view, (540.0, 76.0), Env::default());
        float.frame(0.0);
        float.frame(0.2);
        let float_stage = float.presented("mini-strip-stage").unwrap().0;
        let float_scrub = float.presented("mini-strip-progress").unwrap().0;
        assert!((float_stage[0]).abs() < 0.5 && (float_stage[2] - 540.0).abs() < 0.5);
        assert!((float_stage[3] - 76.0).abs() < 0.5);
        assert!(((float_scrub[1] + float_scrub[3]) - 76.0).abs() < 0.5);
    }
}
