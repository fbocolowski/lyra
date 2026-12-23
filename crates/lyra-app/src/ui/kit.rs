//! Shared UI primitives: flat macOS controls, monochrome audio badges, artwork tiles,
//! record-sleeve cards, equaliser bars, glass popovers/modals, search inputs, and empty states.

use std::f32::consts::PI;
use std::fmt::Write as _;
use std::rc::Rc;

use lyra_core::{
    Album, Artist, Artwork, AudioTraits, Item, Playlist, Station, StreamQuality, Track,
};
use rune::tok::TextStyle;
use rune::{
    Align, BackdropBlur, Beat, Color, Cursor, El, Icon, IntoTextStr, LoopSpec, ScrollSpec,
    Sequence, Shadow, Side, SurfaceFit, TextEdit, Transition, Tx, col, el, icon, row, text,
    text_input,
};

use crate::app::{Lyra, Page};
use crate::icons;
use crate::queue::Start;
use crate::theme::{self, Theme};

pub trait ChildOpt {
    fn child_opt(self, c: Option<El>) -> El;
}

impl ChildOpt for El {
    fn child_opt(self, c: Option<El>) -> El {
        match c {
            Some(c) => self.child(c),
            None => self,
        }
    }
}

pub fn color_bits(c: Color) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

pub fn pin_fill(e: El) -> El {
    e.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

pub fn flex_col() -> El {
    col().grow(1.0).shrink().min_w(0.0)
}

pub fn button_box(key: &str, w: f32, h: f32, r: f32, title: &str) -> El {
    el().key(key)
        .size(w, h)
        .radius(r)
        .center()
        .role("button")
        .label(title)
        .focusable(true)
}

pub fn label(s: impl IntoTextStr, font: TextStyle, color: Color) -> El {
    text(s).font(font).color(color)
}

pub fn label_trunc(s: impl IntoTextStr, font: TextStyle, color: Color) -> El {
    text(s).font(font).color(color).w_full().truncate()
}

pub fn label_wrap(s: impl IntoTextStr, font: TextStyle, color: Color) -> El {
    text(s).font(font).color(color).w_full().wrap()
}

// ── Liquid Glass ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Panel,
    Bar,
    Button,
}

/// Liquid Glass chrome: saturated backdrop blur under neutral tint, specular rim, inner sheen,
/// and contact + ambient shadows. Under Reduce Transparency, draws an opaque panel.
pub fn glass(e: El, radius: f32, tint: Tint, t: Theme) -> El {
    let g = t.glass;
    let fill = match (g.solid, tint) {
        (true, _) => g.opaque,
        (false, Tint::Panel) => g.panel,
        (false, Tint::Bar) => g.bar,
        (false, Tint::Button) => g.button,
    };
    let lift = if tint == Tint::Button { 0.6 } else { 1.0 };
    let e = e
        .radius(radius)
        .continuous_corners()
        .box_shadow(Shadow::core_animation(0.0, 0.5, 1.0, g.contact))
        .box_shadow(Shadow::core_animation(
            0.0,
            8.0 * lift,
            18.0 * lift,
            g.ambient.alpha(g.ambient.a * lift),
        ))
        .box_shadow(Shadow {
            x: 0.0,
            y: 1.0,
            blur: 1.0,
            spread: 0.0,
            color: g.sheen,
            inset: true,
        })
        .border_gradient(1.0, g.rim_top, g.rim_bottom)
        .fill(fill);
    if g.solid {
        return e;
    }
    let sigma = if tint == Tint::Button { 10.0 } else { 22.0 };
    e.backdrop_blur(
        BackdropBlur::new(sigma)
            .saturate(g.saturate)
            .brightness(g.brighten),
    )
}

pub fn glass_btn(key: &str, i: &'static Icon, title: &str, t: Theme) -> El {
    let btn = button_box(key, 34.0, 34.0, 0.0, title)
        .hover_brightness(if t.dark { 1.25 } else { 0.96 })
        .press_scale(0.94)
        .motion(theme::SNAP)
        .child(ic(i, 15.0, t.text));
    glass(btn, 17.0, Tint::Button, t)
}

#[allow(clippy::too_many_arguments)]
pub fn anchored_popover(
    inner: El,
    key: &str,
    title: Option<&str>,
    radius: f32,
    anchor: String,
    side: Side,
    align: Align,
    gap: f32,
    extra_frost: Option<(f32, f32)>,
    t: Theme,
    on_dismiss: fn(&mut Lyra),
) -> El {
    let mut inner = inner.key(key).role("menu");
    if let Some(l) = title {
        inner = inner.label(l);
    }
    let mut panel = glass(inner, radius, Tint::Panel, t);
    if let Some((boost, max_a)) = extra_frost
        && !t.glass.solid
    {
        panel = panel.fill(t.glass.bar.alpha((t.glass.bar.a + boost).min(max_a)));
    }
    panel
        .anchored(anchor, side, align, gap)
        .modal(true, on_dismiss)
        .on_escape(move |s: &mut Lyra, _| on_dismiss(s))
}

pub fn menu_popover(
    inner: El,
    key: &str,
    title: Option<&str>,
    anchor: String,
    t: Theme,
    on_dismiss: fn(&mut Lyra),
) -> El {
    anchored_popover(
        inner,
        key,
        title,
        10.0,
        anchor,
        Side::Bottom,
        Align::End,
        4.0,
        None,
        t,
        on_dismiss,
    )
}

pub fn menu_row(
    key: &str,
    title: &str,
    enabled: bool,
    height: f32,
    trailing: Option<&str>,
    t: Theme,
    on_press: impl Fn(&mut Lyra, &mut Tx) + 'static,
) -> El {
    let mut lbl = text(title)
        .font(theme::BODY)
        .color(if enabled { t.text } else { t.text3 })
        .group_color(Color::WHITE)
        .truncate();
    if trailing.is_some() {
        lbl = lbl.grow(1.0);
    }
    let r = row()
        .key(key)
        .w_full()
        .h(height)
        .px(10.0)
        .radius(6.0)
        .center_y()
        .role("menuitem")
        .label(title)
        .focusable(enabled)
        .disabled(!enabled)
        .child(lbl)
        .child_opt(trailing.map(|m| label(m, theme::BODY, t.text3).group_color(Color::WHITE)));
    if enabled {
        r.hover_group()
            .hover(t.accent)
            .press(t.accent)
            .on_press(on_press)
    } else {
        r
    }
}

// ── Icons, buttons, inputs & dividers ────────────────────────────────────────

pub fn ic(i: &'static Icon, size: f32, c: Color) -> El {
    icon(i, size).color(c)
}

pub fn divider(t: Theme) -> El {
    el().w_full().h(t.hair).fill(t.sep)
}

pub fn divider_subtle(t: Theme) -> El {
    el().w_full().h(t.hair).fill(t.sep_subtle)
}

pub fn padded_divider(px: f32, py: f32, color: Color, t: Theme) -> El {
    el().w_full()
        .px(px)
        .py(py)
        .child(el().w_full().h(t.hair).fill(color))
}

pub fn v_sep(h: f32, color: Color, t: Theme) -> El {
    el().w(t.hair).h(h).fill(color).a11y_hidden()
}

pub fn icon_btn(key: &str, i: &'static Icon, size: f32, color: Color, title: &str, t: Theme) -> El {
    let b = (size + 12.0).max(28.0);
    button_box(key, b, b, 6.0, title)
        .hover(t.hover)
        .press(t.press)
        .press_scale(0.94)
        .motion(theme::SNAP)
        .child(ic(i, size, color))
}

pub fn toggle_btn(key: &str, i: &'static Icon, size: f32, on: bool, title: &str, t: Theme) -> El {
    let b = icon_btn(
        key,
        i,
        size,
        if on { t.accent_text } else { t.text2 },
        title,
        t,
    )
    .checked(on);
    if on { b.fill(t.glass.sel) } else { b }
}

#[allow(clippy::too_many_arguments)]
fn pill_btn(
    key: &str,
    i: Option<&'static Icon>,
    title: &str,
    px: f32,
    fill: Color,
    ink: Color,
    hover: Color,
    press: Color,
    border: Option<(f32, Color)>,
) -> El {
    let mut r = row()
        .key(key)
        .h(34.0)
        .px(px)
        .gap(7.0)
        .center_y()
        .justify_center()
        .radius(7.0)
        .fill(fill)
        .role("button")
        .label(title)
        .focusable(true)
        .hover(hover)
        .press(press)
        .press_scale(0.97)
        .motion(theme::SNAP);
    if let Some((bw, bc)) = border {
        r = r.border(bw, bc);
    }
    r.child_opt(i.map(|i| ic(i, 14.0, ink)))
        .child(label(title, theme::BODY_STRONG, ink))
}

pub const TOOLBAR_H: f32 = 32.0;
pub const TOOLBAR_R: f32 = 8.0;
pub const TOOLBAR_SEG_INSET: f32 = 2.0;
pub const TOOLBAR_SEG_R: f32 = 6.0;
pub const TOOLBAR_GAP: f32 = 8.0;

pub static FAVORITE_STAR: Icon = Icon {
    name: "favorite-songs",
    view: 24.0,
    body: r#"<path d="M12 2.7c.28 0 .53.16.66.41l2.55 5.18 5.72.83c.62.09.87.86.42 1.3l-4.14 4.03.98 5.7c.1.62-.55 1.09-1.1.8L12 18.25 7.01 20.95c-.55.29-1.2-.18-1.1-.8l.98-5.7-4.14-4.03c-.45-.44-.2-1.21.42-1.3l5.72-.83 2.55-5.18c.13-.25.38-.41.66-.41z" fill="currentColor"/>"#,
};

pub static DUPLICATES_ICON: Icon = Icon {
    name: "duplicates-layers",
    view: 24.0,
    body: concat!(
        r#"<path d="M8.5 8.5H18C19.1 8.5 20 9.4 20 10.5V18C20 19.1 19.1 20 18 20H10.5C9.4 20 8.5 19.1 8.5 18V8.5Z" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
        r#"<path d="M15.5 8.5V6C15.5 4.9 14.6 4 13.5 4H6C4.9 4 4 4.9 4 6V13.5C4 14.6 4.9 15.5 6 15.5H8.5" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
    ),
};

pub fn accent_btn(key: &str, i: Option<&'static Icon>, title: &str, t: Theme) -> El {
    pill_btn(
        key,
        i,
        title,
        18.0,
        t.accent,
        Color::WHITE,
        Color::WHITE.alpha(0.10),
        Color::BLACK.alpha(0.12),
        None,
    )
}

pub fn secondary_btn(key: &str, i: Option<&'static Icon>, title: &str, t: Theme) -> El {
    pill_btn(
        key,
        i,
        title,
        16.0,
        t.control,
        t.text,
        t.hover,
        t.press,
        Some((t.hair, t.sep)),
    )
}

/// Unified 32 pt toolbar action button (`Find Duplicates`, etc.): calm surface, 8 pt corners.
pub fn toolbar_btn(key: &str, i: Option<&'static Icon>, title: &str, t: Theme) -> El {
    row()
        .key(key)
        .h(TOOLBAR_H)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .justify_center()
        .radius(TOOLBAR_R)
        .continuous_corners()
        .fill(t.surface)
        .border(t.hair, t.sep)
        .role("button")
        .label(title)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(t.hover)
        .press(t.press)
        .press_scale(0.98)
        .motion(theme::SNAP)
        .child_opt(i.map(|i| ic(i, 13.0, t.text2)))
        .child(label(title, theme::SMALL_STRONG, t.text))
}

/// Unified 32 pt toolbar Sort trigger: muted `Sort By:` prefix + emphasized active value + chevron.
pub fn toolbar_sort_btn(key: &str, active_label: &str, desc: bool, t: Theme) -> El {
    let arrow = if desc { "↓" } else { "↑" };
    row()
        .key(key)
        .h(TOOLBAR_H)
        .px(11.0)
        .gap(5.0)
        .center_y()
        .radius(TOOLBAR_R)
        .continuous_corners()
        .fill(t.surface)
        .border(t.hair, t.sep)
        .role("button")
        .label(format!("Sort By: {active_label}"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(t.hover)
        .press(t.press)
        .press_scale(0.98)
        .motion(theme::SNAP)
        .child(label("Sort By:", theme::SMALL, t.text2))
        .child(label(
            format!("{active_label} {arrow}"),
            theme::SMALL_STRONG,
            t.text,
        ))
        .child(ic(&icons::CHEVRON_DOWN, 11.5, t.text3))
}

/// Unified 32 pt toolbar filter input: recessed `surface_alt` well, 8 pt corners, compact clear button.
#[allow(clippy::too_many_arguments)]
pub fn toolbar_filter(
    key: &str,
    input_key: &str,
    clear_key: &str,
    a11y_label: &str,
    placeholder: &str,
    edit: &TextEdit,
    on_edit: impl Fn(&mut Lyra) -> &mut TextEdit + 'static,
    on_clear: impl Fn(&mut Lyra) + 'static,
    t: Theme,
) -> El {
    let input = search_input(
        input_key,
        edit,
        theme::SMALL,
        a11y_label,
        placeholder,
        t.text3,
        t,
        on_edit,
    )
    .on_input_change(|_s: &mut Lyra, _tx: &mut Tx| {});
    let clear = (!edit.text.trim().is_empty()).then(|| {
        button_box(clear_key, 20.0, 20.0, 10.0, "Clear filter")
            .hover(t.hover)
            .press(t.press)
            .motion(theme::SNAP)
            .on_press(on_clear)
            .child(ic(&icons::CLOSE, 10.0, t.text3))
    });
    search_box(
        key,
        TOOLBAR_H,
        10.0,
        7.0,
        TOOLBAR_R,
        t.surface_alt,
        (t.hair, t.sep),
        13.0,
        t.text3,
        input,
        clear,
    )
    .continuous_corners()
}

#[allow(clippy::too_many_arguments)]
pub fn search_input(
    key: &str,
    edit: &TextEdit,
    font: TextStyle,
    a11y_label: &str,
    placeholder: &str,
    placeholder_color: Color,
    t: Theme,
    on_edit: impl Fn(&mut Lyra) -> &mut TextEdit + 'static,
) -> El {
    text_input(edit, font)
        .key(key)
        .label(a11y_label)
        .grow(1.0)
        .shrink()
        .single_line()
        .placeholder(placeholder, placeholder_color)
        .color(t.text)
        .on_edit(on_edit)
}

/// Wraps a single-line [`search_input`] in a stable-keyed container so an optional inline
/// Tab-complete ghost suffix renders subpixel-aligned behind the caret without changing the
/// input's tree path (preserving focus across ghost show/hide).
pub fn ghost_input(input: El, typed: &str, suffix: Option<&str>, font: TextStyle, t: Theme) -> El {
    let ghost = suffix.filter(|s| !s.is_empty()).map(|suffix| {
        let full = format!("{typed}{suffix}");
        let ghost_color = t.text3.alpha(if t.dark { 0.62 } else { 0.58 });
        pin_fill(el().key("search-ghost-clip"))
            .clip_fade_x_edges(0.0, 14.0)
            .a11y_hidden()
            .child(
                text(full.clone())
                    .key("search-ghost")
                    .font(font)
                    .color(Color::TRANSPARENT)
                    .spans(vec![
                        rune::Span::new(typed.len(), full.len()).color(ghost_color),
                    ])
                    .a11y_hidden(),
            )
    });
    el().key("search-input-wrap")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child_opt(ghost)
        .child(input.w_full())
}

#[allow(clippy::too_many_arguments)]
pub fn search_box(
    key: &str,
    h: f32,
    px: f32,
    gap: f32,
    radius: f32,
    fill: Color,
    border: (f32, Color),
    icon_size: f32,
    icon_color: Color,
    input: El,
    clear_btn: Option<El>,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(h)
        .px(px)
        .gap(gap)
        .center_y()
        .radius(radius)
        .fill(fill)
        .border(border.0, border.1)
        .child(ic(&icons::SEARCH, icon_size, icon_color))
        .child(input)
        .child_opt(clear_btn)
}

pub fn toast_capsule(
    title: &str,
    kind: crate::app::ToastKind,
    action: Option<crate::app::ToastAction>,
    win_w: f32,
    t: Theme,
) -> El {
    let g = t.glass;
    let (glyph_icon, glyph_color, border, role) = match kind {
        crate::app::ToastKind::Success => (&icons::CHECK, t.green, t.sep, "status"),
        crate::app::ToastKind::Info => (&icons::INFO, t.accent_text, t.sep, "status"),
        crate::app::ToastKind::Error => (&icons::ALERT, t.red, t.red.alpha(0.48), "alert"),
    };
    let max_w = (win_w - 32.0).clamp(180.0, 440.0);
    let undo_reserve = if action.is_some() { 60.0 } else { 0.0 };
    let text_max_w = (max_w - 28.0 - 14.0 - 8.0 - undo_reserve).max(100.0);
    let undo_btn = action.map(|act| {
        el().key("toast-undo")
            .h(22.0)
            .px(9.0)
            .center()
            .radius(11.0)
            .fill(t.control)
            .border(t.hair, t.sep)
            .hover(t.hover)
            .press(t.press)
            .press_scale(0.95)
            .motion(theme::SNAP)
            .role("button")
            .label("Undo")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut Lyra| match act {
                crate::app::ToastAction::UndoDeleteSmartPlaylist => {
                    s.undo_delete_smart_playlist();
                }
                crate::app::ToastAction::UndoHideDuplicates => {
                    s.undo_hide_duplicates();
                }
            })
            .child(label("Undo", theme::SMALL_STRONG, t.accent_text))
    });
    let capsule = row()
        .key("toast")
        .min_h(32.0)
        .max_w(max_w)
        .px(14.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .continuous_corners()
        .border(t.hair, border)
        .fill(if g.solid { g.opaque } else { g.button })
        .role(role)
        .label(title)
        .child(ic(glyph_icon, 13.5, glyph_color))
        .child(
            text(title)
                .font(theme::SMALL_STRONG)
                .color(t.text)
                .max_w(text_max_w)
                .shrink()
                .min_w(0.0)
                .wrap()
                .max_lines(2),
        )
        .child_opt(undo_btn);
    if g.solid {
        capsule
    } else {
        capsule.backdrop_blur(BackdropBlur::new(16.0).saturate(g.saturate))
    }
}

// ── Quality badges & honest stream readout ───────────────────────────────────

pub fn format_khz(hz: u32) -> String {
    let khz = hz as f64 / 1000.0;
    if khz.fract() == 0.0 {
        format!("{khz:.0} kHz")
    } else {
        format!("{khz:.1} kHz")
    }
}

/// Formats a [`StreamQuality`] cleanly as e.g. `"ALAC 24-bit/192 kHz"`, `"AAC 256 kbps"`,
/// `"Dolby Atmos"`, `"Dolby Atmos Spatial"`, or `"Dolby Atmos 5.1"`.
pub fn format_stream_quality(q: &StreamQuality) -> String {
    if q.is_atmos() {
        if q.spatial {
            return "Dolby Atmos Spatial".into();
        }
        return match q.channels {
            Some(6) => "Dolby Atmos 5.1".into(),
            Some(8) => "Dolby Atmos 7.1".into(),
            _ => "Dolby Atmos".into(),
        };
    }
    let mut out = String::with_capacity(24);
    for ch in q.codec.chars() {
        out.push(ch.to_ascii_uppercase());
    }
    match (q.bit_depth, q.sample_rate, q.bitrate_kbps) {
        (Some(b), Some(r), _) => {
            let khz = r as f64 / 1000.0;
            if khz.fract() == 0.0 {
                let _ = write!(out, " {b}-bit/{khz:.0} kHz");
            } else {
                let _ = write!(out, " {b}-bit/{khz:.1} kHz");
            }
        }
        (_, _, Some(k)) => {
            let _ = write!(out, " {k} kbps");
        }
        _ => {}
    }
    out
}

/// Quiet grey stream format readout with a small lossless or Dolby glyph (used in the toolbar LCD
/// and full-screen Now Playing).
pub fn stream_readout(key: &str, q: &StreamQuality, color: Color) -> El {
    let title = format_stream_quality(q);
    let glyph = if q.is_lossless() {
        Some(&icons::WAVE)
    } else if q.is_atmos() {
        Some(&icons::DOLBY)
    } else {
        None
    };
    row()
        .key(key)
        .gap(4.0)
        .center_y()
        .role("status")
        .label(title.as_str())
        .child_opt(glyph.map(|i| ic(i, 11.0, color)))
        .child(label(title, theme::NUM_TINY, color))
}

pub fn monochrome_badge(key: &str, icon_: &'static Icon, title: &str, t: Theme) -> El {
    row()
        .key(key)
        .h(20.0)
        .px(6.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .border(t.hair, t.badge_border)
        .role("status")
        .label(title)
        .child(ic(icon_, 10.5, t.text2))
        .child(label(title, theme::TINY, t.text2))
}

const BETA_TEXT: TextStyle = TextStyle::new(9.5, 650.0).tracking(0.4);

fn beta_pill(key: &str, fill: Color, border: Color, ink: Color, t: Theme) -> El {
    el().key(key)
        .h(16.0)
        .px(5.0)
        .center()
        .radius(4.0)
        .fill(fill)
        .border(t.hair, border)
        .role("status")
        .label("Beta")
        .child(label("BETA", BETA_TEXT, ink))
}

/// Neutral surface Beta badge (`>= 5.4:1` contrast across Standard Dark/Light and all built-in palettes).
pub fn beta_badge(key: &str, t: Theme) -> El {
    beta_pill(key, t.control, t.badge_border, t.text, t)
}

pub fn trait_badges(key: &str, traits: AudioTraits, t: Theme) -> El {
    let lossless = if traits.hi_res_lossless {
        Some(("hires", "Hi-Res Lossless"))
    } else if traits.lossless {
        Some(("lossless", "Lossless"))
    } else {
        None
    };
    row()
        .key(key)
        .gap(6.0)
        .center_y()
        .child_opt(
            lossless.map(|(k, l)| monochrome_badge(&format!("{key}-{k}"), &icons::WAVE, l, t)),
        )
        .child_opt(
            traits.atmos.then(|| {
                monochrome_badge(&format!("{key}-atmos"), &icons::DOLBY, "Dolby Atmos", t)
            }),
        )
}

fn explicit_badge_sized(side: f32, radius: f32, font_size: f32, fill: Color, ink: Color) -> El {
    el().size(side, side)
        .radius(radius)
        .center()
        .fill(fill)
        .label("Explicit")
        .child(label("E", TextStyle::new(font_size, 750.0), ink))
}

fn explicit_badge(fill: Color, ink: Color) -> El {
    explicit_badge_sized(14.0, 3.0, 9.0, fill, ink)
}

pub fn explicit_mark(t: Theme) -> El {
    explicit_badge(t.control, t.text2)
}

pub fn explicit_mark_hero(t: Theme) -> El {
    explicit_badge_sized(17.0, 4.0, 10.5, t.control, t.text2)
}

pub fn explicit_mark_light() -> El {
    explicit_badge(Color::WHITE.alpha(0.18), Color::WHITE.alpha(0.75))
}

pub fn title_with_explicit(
    title: &str,
    font: TextStyle,
    color: Color,
    gap: f32,
    explicit: bool,
    light_badge: bool,
    t: Theme,
) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(gap)
        .center_y()
        .child(label(title, font, color).shrink().min_w(0.0).truncate())
        .child_opt(explicit.then(|| {
            if light_badge {
                explicit_mark_light()
            } else {
                explicit_mark(t)
            }
        }))
}

// ── Equaliser ────────────────────────────────────────────────────────────────

static EQ_A: [Beat; 3] = [
    Beat::new(0.0).translate(0.0, 8.0),
    Beat::new(0.42).translate(0.0, 1.0),
    Beat::new(0.84).translate(0.0, 8.0),
];
static EQ_B: [Beat; 3] = [
    Beat::new(0.0).translate(0.0, 3.0),
    Beat::new(0.31).translate(0.0, 9.0),
    Beat::new(0.62).translate(0.0, 3.0),
];
static EQ_C: [Beat; 3] = [
    Beat::new(0.0).translate(0.0, 6.0),
    Beat::new(0.55).translate(0.0, 0.0),
    Beat::new(1.10).translate(0.0, 6.0),
];

/// Three compact animated level bars for the active track row; still when paused.
pub fn equalizer(key: &str, playing: bool, c: Color) -> El {
    const BARS: [(&str, &[Beat], f32); 3] =
        [("b0", &EQ_A, 5.0), ("b1", &EQ_B, 2.0), ("b2", &EQ_C, 6.0)];
    let mut r = row()
        .key(key)
        .size(13.0, 12.0)
        .gap(2.0)
        .items_end()
        .clip_rounded(1.0)
        .a11y_hidden();
    for (k, beats, rest) in BARS {
        let bar = el().key(k).w(2.6).h(12.0).radius(1.3).fill(c);
        r = r.child(if playing {
            bar.looping(LoopSpec::sequence(Sequence::new(beats).repeating()))
        } else {
            bar.offset(0.0, rest)
        });
    }
    r
}

// ── Artwork ──────────────────────────────────────────────────────────────────

pub fn artwork_surface(
    s: &Lyra,
    art: Option<&Artwork>,
    w: f32,
    h: f32,
    radius: f32,
    bordered: bool,
    t: Theme,
) -> El {
    let base = el()
        .size(w, h)
        .radius(radius)
        .clip_rounded(radius)
        .role("img");
    let content = if let Some(a) = s.art.get(art) {
        base.pixels_fit(&a.px, SurfaceFit::Fill)
    } else {
        let bg = theme::placeholder_bg(art, t);
        let note_color = if bg.luminance() > 0.35 {
            Color::BLACK.alpha(if bordered { 0.30 } else { 0.28 })
        } else {
            Color::WHITE.alpha(if bordered { 0.32 } else { 0.30 })
        };
        let note_size = if bordered {
            (w.min(h) * 0.34).clamp(12.0, 56.0)
        } else {
            (w.min(h) * 0.30).clamp(18.0, 64.0)
        };
        let loader = art.filter(|a| !a.url_template.is_empty()).map(|art| {
            let art = art.clone();
            let px = if w.max(h) >= 220.0 {
                crate::art::LARGE
            } else {
                crate::art::SMALL
            };
            pin_fill(el().key(format!("load-{px}-{}", art.url_template))).on_visible(
                move |s: &mut Lyra, visible, _| {
                    if visible {
                        s.want_art(Some(&art), px);
                    }
                },
            )
        });
        base.fill(bg)
            .center()
            .child_opt(loader)
            .child(ic(&icons::NOTE, note_size, note_color))
    };
    if bordered {
        content.child(artwork_border(radius, t))
    } else {
        content
    }
}

/// The hairline drawn over a cover's edge.
pub fn artwork_border(radius: f32, t: Theme) -> El {
    pin_fill(el())
        .radius(radius)
        .border(t.hair, t.art_border)
        .a11y_hidden()
}

pub fn artwork(s: &Lyra, art: Option<&Artwork>, w: f32, h: f32, radius: f32, t: Theme) -> El {
    artwork_surface(s, art, w, h, radius, true, t)
}

/// Whether `p` should display the signature Favorite Songs gradient star cover when artwork is absent.
pub fn is_favorite_playlist_art(p: &Playlist) -> bool {
    crate::app::is_favorite_songs(p) || p.id == "p.favorites"
}

/// Signature Apple Music-style Favorite Songs cover art: warm-to-deep accent gradient,
/// centered crisp white star, and matching `t.art_border` rim.
pub fn favorite_songs_artwork(w: f32, h: f32, radius: f32, bordered: bool, t: Theme) -> El {
    let [l, c, hue] = theme::to_oklch(t.accent);
    let top = theme::oklch_gamut((l + 0.08).min(0.74), (c * 1.02).min(0.24), hue + 8.0);
    let mid = t.accent;
    let bot = theme::oklch_gamut((l - 0.17).max(0.30), (c * 0.92).min(0.22), hue - 10.0);
    let star_size = (w.min(h) * 0.44).clamp(11.0, 96.0);
    let base = el()
        .size(w, h)
        .radius(radius)
        .clip_rounded(radius)
        .role("img")
        .label("Favorite Songs")
        .linear_gradient(PI * 0.78, [(0.0, top), (0.48, mid), (1.0, bot)])
        .center()
        .child(ic(&FAVORITE_STAR, star_size, Color::WHITE.alpha(0.96)));
    if bordered {
        base.child(
            pin_fill(el())
                .radius(radius)
                .border(t.hair, t.art_border)
                .a11y_hidden(),
        )
    } else {
        base
    }
}

/// Playlist cover artwork, falling back to the signature Favorite Songs gradient card when
/// `p` is Apple's Favorite Songs playlist without custom artwork.
pub fn playlist_artwork(s: &Lyra, p: &Playlist, w: f32, h: f32, radius: f32, t: Theme) -> El {
    if is_favorite_playlist_art(p)
        && p.artwork.as_ref().is_none_or(|a| a.url_template.is_empty())
        && s.art.get(p.artwork.as_ref()).is_none()
    {
        favorite_songs_artwork(w, h, radius, true, t)
    } else {
        artwork(s, p.artwork.as_ref(), w, h, radius, t)
    }
}

pub fn thumb(s: &Lyra, track: &Track, side: f32, t: Theme) -> El {
    artwork(s, track.artwork.as_ref(), side, side, 4.0, t)
}

// ── Cards ────────────────────────────────────────────────────────────────────

pub fn matched_id(scope: &str, id: &str) -> String {
    format!("art:{scope}:{id}")
}

#[derive(Clone, Copy)]
pub enum ItemRef<'a> {
    Album(&'a Album),
    Playlist(&'a Playlist),
    Artist(&'a Artist),
    Station(&'a Station),
    Track(&'a Track),
}

impl<'a> From<&'a Item> for ItemRef<'a> {
    fn from(item: &'a Item) -> Self {
        match item {
            Item::Album(a) => Self::Album(a),
            Item::Playlist(p) => Self::Playlist(p),
            Item::Artist(a) => Self::Artist(a),
            Item::Station(s) => Self::Station(s),
            Item::Track(t) => Self::Track(t),
        }
    }
}

impl<'a> ItemRef<'a> {
    pub fn id(self) -> &'a str {
        match self {
            Self::Album(a) => &a.id,
            Self::Playlist(p) => &p.id,
            Self::Artist(a) => &a.id,
            Self::Station(s) => &s.id,
            Self::Track(t) => &t.id,
        }
    }

    pub fn title(self) -> &'a str {
        match self {
            Self::Album(a) => &a.title,
            Self::Playlist(p) => &p.title,
            Self::Artist(a) => &a.name,
            Self::Station(s) => &s.name,
            Self::Track(t) => &t.title,
        }
    }

    pub fn subtitle(self) -> &'a str {
        match self {
            Self::Album(a) => &a.artist,
            Self::Playlist(p) => &p.curator,
            Self::Artist(a) => a.genre.as_deref().unwrap_or("Artist"),
            Self::Station(s) => {
                s.tagline
                    .as_deref()
                    .unwrap_or(if s.is_live { "Live Radio" } else { "Station" })
            }
            Self::Track(t) => &t.artist,
        }
    }

    pub fn artwork(self) -> Option<&'a Artwork> {
        match self {
            Self::Album(a) => a.artwork.as_ref(),
            Self::Playlist(p) => p.artwork.as_ref(),
            Self::Artist(a) => a.artwork.as_ref(),
            Self::Station(s) => s.artwork.as_ref(),
            Self::Track(t) => t.artwork.as_ref(),
        }
    }

    pub fn disabled(self) -> bool {
        matches!(self, Self::Track(track) if !track.playable())
    }

    pub fn action(self, element: El, on_press: impl Fn(&mut Lyra) + 'static) -> El {
        let element = element.role("button").label(self.title());
        if self.disabled() {
            element.disabled(true).opacity(0.5)
        } else {
            element.focusable(true).on_press(on_press)
        }
    }

    pub fn is_album(self) -> bool {
        matches!(self, Self::Album(_))
    }
}

enum CardAction {
    Album(String),
    Playlist(String),
    Artist(String),
    Station(Box<Station>),
    Track(Box<Track>),
}

impl CardAction {
    fn from_ref(item: ItemRef<'_>) -> Self {
        match item {
            ItemRef::Album(a) => Self::Album(a.id.clone()),
            ItemRef::Playlist(p) => Self::Playlist(p.id.clone()),
            ItemRef::Artist(a) => Self::Artist(a.id.clone()),
            ItemRef::Station(st) => Self::Station(Box::new(st.clone())),
            ItemRef::Track(t) => Self::Track(Box::new(t.clone())),
        }
    }

    fn run(&self, s: &mut Lyra, matched: String) {
        match self {
            Self::Album(id) => s.go_from(Page::Album(id.clone()), matched),
            Self::Playlist(id) => s.go_from(Page::Playlist(id.clone()), matched),
            Self::Artist(id) => s.go_from(Page::Artist(id.clone()), matched),
            Self::Station(st) => s.open_station((**st).clone()),
            Self::Track(t) => s.play_tracks(vec![(**t).clone()], Start::Track(0)),
        }
    }

    fn play(&self, s: &mut Lyra) {
        match self {
            Self::Album(id) => s.play_album(id, Start::Play),
            Self::Playlist(id) => s.play_playlist(id, Start::Play),
            Self::Artist(id) => s.go(Page::Artist(id.clone())),
            Self::Station(st) => s.open_station((**st).clone()),
            Self::Track(t) => s.play_tracks(vec![(**t).clone()], Start::Track(0)),
        }
    }
}

pub fn card_hover_play(blurred: bool) -> El {
    let play = el()
        .key("play")
        .pin(None, None, Some(8.0), Some(8.0))
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(Color::BLACK.alpha(0.62))
        .group_opacity(0.0, 1.0)
        .child(ic(&icons::PLAY, 13.0, Color::WHITE).offset(1.0, 0.0));
    if blurred {
        play.backdrop_blur(8.0)
            .hover(Color::BLACK.alpha(0.78))
            .hover_scale(1.08)
            .press_scale(0.94)
            .motion(theme::SNAP)
    } else {
        play
    }
}

pub fn card_meta(title: &str, subtitle: &str, w: f32, sub_color: Color, t: Theme) -> El {
    col()
        .w(w)
        .gap(2.0)
        .items_start()
        .child(label(title, theme::CARD_TITLE, t.text).w(w).truncate())
        .child(label(subtitle, theme::CARD_SUB, sub_color).w(w).truncate())
}

pub fn item_card_ref(
    s: &Lyra,
    item: ItemRef<'_>,
    scope: &str,
    w: f32,
    key_override: Option<&str>,
    t: Theme,
) -> El {
    let id = item.id();
    let mid = matched_id(scope, id);
    let round = matches!(item, ItemRef::Artist(_));
    let radius = if round { w / 2.0 } else { 8.0 };
    let art = match item {
        ItemRef::Playlist(p) => playlist_artwork(s, p, w, w, radius, t),
        _ => artwork(s, item.artwork(), w, w, radius, t),
    }
    .key("art")
    .matched(mid.clone())
    .matched_motion(theme::FLIGHT);
    let action = Rc::new(CardAction::from_ref(item));
    let play = (!round && !item.disabled()).then(|| {
        let play_action = Rc::clone(&action);
        card_hover_play(!t.glass.solid)
            .role("button")
            .label(format!("Play {}", item.title()))
            .on_press(move |s: &mut Lyra| play_action.play(s))
    });
    let art_box = el()
        .key("art-box")
        .size(w, w)
        .radius(radius)
        .shadow(3.0, 12.0, t.shadow_soft)
        .hover_scale(1.02)
        .motion(theme::SNAP)
        .child(art)
        .child_opt(play);
    let key = key_override
        .map(str::to_string)
        .unwrap_or_else(|| format!("card-{scope}-{id}"));
    let mut c = col()
        .key(key)
        .w(w)
        .gap(7.0)
        .hover_group()
        .child(art_box)
        .child(card_meta(item.title(), item.subtitle(), w, t.text2, t));
    if round {
        c = c.items_center();
    }
    item.action(c, move |s| action.run(s, mid.clone()))
}

// ── Layout helpers ───────────────────────────────────────────────────────────

/// Responsive square-card grid sizing: returns `(columns, card_width, horizontal_gap)`.
pub fn grid_metrics(w: f32, wide_gap: f32, max_card: f32) -> (usize, f32, f32) {
    let gap = if w < 440.0 { 12.0 } else { wide_gap };
    let target = if w < 520.0 { 148.0 } else { max_card - 36.0 };
    let min_cols = if w < 290.0 { 1.0 } else { 2.0 };
    let cols = ((w + gap) / (target + gap)).floor().max(min_cols);
    let card = ((w - gap * (cols - 1.0)) / cols)
        .floor()
        .clamp(max_card - 90.0, max_card);
    (cols as usize, card, gap)
}

pub fn page_header(title: &str, subtitle: Option<&str>, t: Theme) -> El {
    row()
        .w_full()
        .items_end()
        .gap(12.0)
        .child(label(title, theme::PAGE_TITLE, t.text))
        .child_opt(subtitle.map(|sub| label(sub, theme::SMALL, t.text3).pb(4.0)))
}

pub fn section_title(title: &str, t: Theme) -> El {
    label(title, theme::SECTION, t.text)
}

pub fn scroll_col(key: &str, fade: f32) -> El {
    let c = col()
        .key(key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if fade > 0.0 {
        c.scroll_edge_fade(fade)
    } else {
        c
    }
}

pub fn horizontal_strip(key: &str, strip: El, fade: f32) -> El {
    el().key(key)
        .w_full()
        .scroll_x()
        .scroll_edge_fade(fade)
        .child(strip)
}

pub fn rise(e: El, i: usize) -> El {
    e.transition(Transition::offset(0.0, 10.0).combined(Transition::opacity()))
        .transition_motion(theme::GLIDE, rune::Spring::new(0.18, 0.0))
        .enter_delay(0.02 + 0.03 * i as f32)
}

pub fn surface_card(key: &str, t: Theme) -> El {
    col()
        .key(key)
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(10.0)
        .fill(t.surface)
        .border(t.hair, t.sep)
}

pub fn empty_state(key: &str, i: &'static Icon, title: &str, body: &str, t: Theme) -> El {
    col()
        .key(key)
        .w_full()
        .py(64.0)
        .gap(10.0)
        .items_center()
        .child(ic(i, 30.0, t.text3))
        .child(label(title, theme::H3, t.text))
        .child(label(body, theme::BODY, t.text2).max_w(420.0).wrap())
}

pub fn dark_empty_state(icon_: Option<&'static Icon>, title: &str, body: &str) -> El {
    col()
        .gap(8.0)
        .items_center()
        .child_opt(icon_.map(|i| ic(i, 28.0, Color::WHITE.alpha(0.45))))
        .child(label(title, theme::H3, Color::WHITE.alpha(0.85)))
        .child(label(body, theme::BODY, Color::WHITE.alpha(0.55)))
}

pub fn failed_state(
    key: &str,
    icon_: &'static Icon,
    title: &str,
    msg: &str,
    with_retry: bool,
    t: Theme,
) -> El {
    let clean = msg.trim().trim_end_matches('.');
    let detail = if clean.starts_with("Offline Mode is on") {
        format!("{clean}.")
    } else {
        format!("{clean}. Check your connection and try again.")
    };
    empty_state(key, icon_, title, &detail, t).child_opt(with_retry.then(|| {
        secondary_btn(&format!("{key}-retry"), None, "Try Again", t)
            .on_press(|s: &mut Lyra| s.retry_load())
    }))
}

pub fn skeleton(key: &str, w: f32, h: f32, r: f32, t: Theme) -> El {
    let shimmer = pin_fill(el())
        .linear_gradient(
            PI / 2.0,
            [
                (0.3, Color::WHITE.alpha(0.0)),
                (0.5, Color::WHITE.alpha(if t.dark { 0.05 } else { 0.45 })),
                (0.7, Color::WHITE.alpha(0.0)),
            ],
        )
        .looping(LoopSpec::slide(1.6, [-1.0, 0.0], [1.0, 0.0]));
    el().key(key)
        .size(w, h)
        .radius(r)
        .clip_rounded(r)
        .fill(t.control)
        .child(shimmer)
}

pub fn loading_cards(key: &str, t: Theme) -> El {
    let mut tiles = row().w_full().flex_wrap().gaps(18.0, 18.0);
    for k in ["sk-1", "sk-2", "sk-3", "sk-4"] {
        tiles = tiles.child(skeleton(k, 160.0, 160.0, 7.0, t));
    }
    col()
        .key(key)
        .w_full()
        .gap(18.0)
        .pt(16.0)
        .child(skeleton("sk-title", 200.0, 24.0, 6.0, t))
        .child(tiles)
}

pub fn loading_strip(key: &str, t: Theme) -> El {
    let mut tiles = row().w_full().gap(12.0);
    for k in ["sk-1", "sk-2", "sk-3"] {
        tiles = tiles.child(skeleton(k, 160.0, 88.0, 8.0, t));
    }
    col()
        .key(key)
        .w_full()
        .gap(18.0)
        .pt(8.0)
        .child(skeleton("sk-title", 180.0, 22.0, 6.0, t))
        .child(tiles)
}

#[allow(clippy::too_many_arguments)]
pub fn modal_sheet(
    inner: El,
    overlay_key: &str,
    scrim_key: &str,
    sheet_key: &str,
    title: &str,
    win_h: f32,
    t: Theme,
    on_dismiss: fn(&mut Lyra),
) -> El {
    let max_h = (win_h - 48.0).max(200.0);
    let mut sheet = glass(
        inner
            .key(sheet_key)
            .max_h(max_h)
            .clip_rounded(16.0)
            .role("dialog")
            .label(title),
        16.0,
        Tint::Panel,
        t,
    );
    if !t.glass.solid {
        sheet = sheet.fill(t.glass.bar.alpha((t.glass.bar.a + 0.08).min(0.96)));
    }
    let sheet = sheet
        .transition(Transition::scale(0.96).combined(Transition::opacity()))
        .transition_motion(theme::SNAP, rune::Spring::new(0.18, 0.0))
        .modal(true, on_dismiss)
        .on_escape(move |s: &mut Lyra, _| on_dismiss(s));
    let scrim = pin_fill(el().key(scrim_key))
        .fill(Color::BLACK.alpha(if t.dark { 0.46 } else { 0.22 }))
        .a11y_hidden();
    pin_fill(el().key(overlay_key))
        .child(scrim)
        .child(pin_fill(el()).center().child(sheet))
}

/// Zero-allocation formatter for virtual row keys into a stack buffer.
pub fn emit_indexed_key(prefix: &str, id: &str, index: usize, emit: &mut dyn FnMut(&str)) {
    struct StackBuf {
        buf: [u8; 96],
        len: usize,
    }
    impl std::fmt::Write for StackBuf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let b = s.as_bytes();
            if self.len + b.len() > self.buf.len() {
                return Err(std::fmt::Error);
            }
            self.buf[self.len..self.len + b.len()].copy_from_slice(b);
            self.len += b.len();
            Ok(())
        }
    }
    let mut stack = StackBuf {
        buf: [0; 96],
        len: 0,
    };
    if write!(stack, "{prefix}{id}-{index}").is_ok()
        && let Ok(s) = std::str::from_utf8(&stack.buf[..stack.len])
    {
        emit(s);
        return;
    }
    emit(&format!("{prefix}{id}-{index}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_stream_quality_handles_lossless_aac_and_atmos() {
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "alac".into(),
                sample_rate: Some(192_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            }),
            "ALAC 24-bit/192 kHz"
        );
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "aac".into(),
                sample_rate: Some(44_100),
                bit_depth: None,
                bitrate_kbps: Some(256),
                channels: Some(2),
                spatial: false,
            }),
            "AAC 256 kbps"
        );
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "atmos".into(),
                sample_rate: Some(48_000),
                bit_depth: None,
                bitrate_kbps: Some(768),
                channels: Some(2),
                spatial: false,
            }),
            "Dolby Atmos"
        );
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "atmos".into(),
                sample_rate: Some(48_000),
                bit_depth: None,
                bitrate_kbps: Some(768),
                channels: Some(2),
                spatial: true,
            }),
            "Dolby Atmos Spatial"
        );
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "atmos".into(),
                sample_rate: Some(48_000),
                bit_depth: None,
                bitrate_kbps: Some(768),
                channels: Some(6),
                spatial: false,
            }),
            "Dolby Atmos 5.1"
        );
        assert_eq!(
            format_stream_quality(&StreamQuality {
                codec: "ec-3".into(),
                sample_rate: Some(48_000),
                bit_depth: None,
                bitrate_kbps: Some(768),
                channels: Some(8),
                spatial: false,
            }),
            "Dolby Atmos 7.1"
        );
    }
}
