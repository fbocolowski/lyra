//! Synced lyrics: the inspector drawer and full-screen Now Playing.
//!
//! Lines are laid out from measured wrapped heights so the active line rests at a steady anchor.
//! Word-timed lines sweep across glyphs with a soft feathered edge; inactive lines are memoized.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use lyra_core::{LyricLine, LyricWord, Lyrics};
use rune::text::Span;
use rune::{Beat, Color, Drag, El, LoopSpec, Phase, Sequence, Tx, col, el, memo, row, text};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::Lyra;
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, ic};

pub const DRAWER_PAD_X: f32 = 20.0;
pub const DRAWER_PAD_Y: f32 = 16.0;
pub const DRAWER_GAP: f32 = 12.0;
const DRAWER_DOT: f32 = 6.0;
pub const DRAWER_ANCHOR: f32 = 96.0;

const BIG_GAP: f32 = 22.0;
const BIG_DOT: f32 = 11.0;
const BIG_ANCHOR: f32 = 0.36;
const FEATHER: f32 = 1.8;
pub const HOLD_SECS: f64 = 5.0;
pub const FS_SCROLL: &str = "fs-lyric-scroll";
pub const GAP_MS: u64 = 5_000;
const BG_BIG: f32 = 22.0;
const BG_DRAWER: f32 = 13.0;
const FS_CONTROLS_H: f32 = 36.0;

// ── Sing-Along quick controls (drawer header & full-screen lyrics) ──────────

fn vocal_slider_track(
    key: &str,
    level: f32,
    width: f32,
    on_dark: bool,
    accent: Color,
    t: Theme,
) -> El {
    let clamped = level.clamp(0.0, 1.0);
    let pct = (clamped * 100.0).round() as u32;
    let thumb = 12.0;
    let thumb_x = ((width - thumb) * clamped).clamp(0.0, width - thumb);
    let track_fill = if on_dark {
        Color::WHITE.alpha(0.22)
    } else {
        t.track
    };
    let bar_fill = if on_dark { Color::WHITE } else { accent };
    el().key(key)
        .size(width, 20.0)
        .center_y()
        .role("slider")
        .label("Sing-Along vocal level")
        .range_value(f64::from(pct), 0.0, 100.0)
        .focusable(true)
        .on_step(|s: &mut Lyra, delta: i32, _tx: &mut Tx| {
            s.set_sing_along_vocal_level(s.sing_along.vocal_level + delta as f32 * 0.05);
        })
        .on_step_limit(|s: &mut Lyra, max: bool, _tx: &mut Tx| {
            s.set_sing_along_vocal_level(if max { 1.0 } else { 0.0 });
        })
        .on_drag(move |s: &mut Lyra, d: &mut Drag, _tx: &mut Tx| {
            let f = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
            if d.phase == Phase::Up {
                s.set_sing_along_vocal_level(f);
            } else {
                s.set_sing_along_vocal_level_preview(f);
            }
        })
        .child(
            el().size(width, 4.0)
                .radius(2.0)
                .fill(track_fill)
                .a11y_hidden()
                .child(el().size(width * clamped, 4.0).radius(2.0).fill(bar_fill)),
        )
        .child(
            el().absolute(thumb_x, (20.0 - thumb) / 2.0)
                .size(thumb, thumb)
                .radius(thumb / 2.0)
                .fill(Color::WHITE)
                .border(0.75, Color::BLACK.alpha(0.22))
                .shadow(1.0, 2.0, Color::BLACK.alpha(0.24))
                .a11y_hidden(),
        )
}

fn compact_vocal_slider(
    key: &str,
    level: f32,
    width: f32,
    on_dark: bool,
    accent: Color,
    t: Theme,
) -> El {
    let pct = (level.clamp(0.0, 1.0) * 100.0).round() as u32;
    let pct_color = if on_dark {
        Color::WHITE.alpha(0.84)
    } else {
        t.text2
    };
    row()
        .center_y()
        .gap(8.0)
        .child(vocal_slider_track(key, level, width, on_dark, accent, t))
        .child(el().w(34.0).items_end().child(kit::label(
            format!("{pct}%"),
            theme::NUM_TINY,
            pct_color,
        )))
}

/// Quick Sing-Along toggle and compact vocal-level slider for the lyrics drawer header.
pub fn drawer_controls(s: &Lyra, t: Theme) -> El {
    let active = s.sing_along.enabled;
    let bypassed = active && s.status.sing_along_bypassed;
    let pct = (s.sing_along.vocal_level.clamp(0.0, 1.0) * 100.0).round() as u32;
    let (pill_fill, pill_border, pill_icon, pill_ink) = if bypassed {
        (t.control, t.amber.alpha(0.55), t.text2, t.text2)
    } else if active {
        (t.accent, Color::TRANSPARENT, Color::WHITE, Color::WHITE)
    } else {
        (t.control, t.sep, t.text2, t.text)
    };
    let pill = row()
        .key("drawer-sing-along-toggle")
        .h(26.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(13.0)
        .fill(pill_fill)
        .border(t.hair, pill_border)
        .opacity(if bypassed { 0.78 } else { 1.0 })
        .hover(if active && !bypassed {
            Color::WHITE.alpha(0.10)
        } else {
            t.hover
        })
        .press(t.press)
        .press_scale(0.96)
        .motion(theme::SNAP)
        .role("button")
        .label(if bypassed {
            "Sing-Along (bypassed for this track)"
        } else {
            "Sing-Along"
        })
        .checked(active)
        .focusable(true)
        .on_press(Lyra::toggle_sing_along)
        .child(ic(&icons::MIC, 13.0, pill_icon))
        .child(kit::label("Sing-Along", theme::SMALL_STRONG, pill_ink))
        .child_opt((!active).then(|| kit::beta_badge("drawer-sing-along-beta", t)));
    let font_btn = row()
        .key("drawer-lyrics-font")
        .h(26.0)
        .px(9.0)
        .gap(5.0)
        .center_y()
        .radius(13.0)
        .fill(t.control)
        .border(t.hair, t.sep)
        .hover(t.hover)
        .press(t.press)
        .press_scale(0.96)
        .motion(theme::SNAP)
        .role("button")
        .label(format!(
            "Lyrics font: {} (click to cycle)",
            s.lyrics_font.label()
        ))
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .on_press(Lyra::cycle_lyrics_font)
        .child(kit::label("Aa", theme::SMALL_STRONG, t.accent_text))
        .child(
            kit::label(s.lyrics_font.label(), theme::SMALL, t.text2)
                .max_w(96.0)
                .truncate(),
        );
    col()
        .key("drawer-sing-along-bar")
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, t.hair, 0.0], t.sep_subtle)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .center_y()
                .child(pill)
                .child(font_btn),
        )
        .child_opt(bypassed.then(|| {
            kit::label_wrap(
                "Bypassed for this track (mono / unsupported)",
                theme::TINY,
                t.amber,
            )
            .key("drawer-sing-along-bypassed")
        }))
        .child_opt((active && !bypassed).then(|| {
            row()
                .key("drawer-sing-along-level-row")
                .w_full()
                .center_y()
                .gap(10.0)
                .child(kit::label("Vocals", theme::SMALL, t.text2))
                .child(el().grow(1.0))
                .child(vocal_slider_track(
                    "drawer-sing-along-slider",
                    s.sing_along.vocal_level,
                    148.0,
                    false,
                    t.accent,
                    t,
                ))
                .child(el().w(34.0).items_end().child(kit::label(
                    format!("{pct}%"),
                    theme::NUM_TINY,
                    t.text2,
                )))
        }))
}

fn fs_sing_along_bar(s: &Lyra, w: f32) -> El {
    let active = s.sing_along.enabled;
    let bypassed = active && s.status.sing_along_bypassed;
    let dark_theme = Theme::resolve(true, 1.0, s.accent);
    let accent = dark_theme.accent;
    let show_beta = w >= 360.0 && !(active && w < 480.0);
    let pill_ink = if bypassed {
        Color::WHITE.alpha(0.68)
    } else {
        Color::WHITE
    };
    let pill = row()
        .key("fs-sing-along-toggle")
        .px(12.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .radius(14.0)
        .fill(if bypassed {
            Color::WHITE.alpha(0.10)
        } else if active {
            accent
        } else {
            Color::WHITE.alpha(0.12)
        })
        .border(
            1.0,
            if bypassed {
                Color::WHITE.alpha(0.26)
            } else if active {
                Color::WHITE.alpha(0.24)
            } else {
                Color::WHITE.alpha(0.18)
            },
        )
        .opacity(if bypassed { 0.80 } else { 1.0 })
        .hover(if active && !bypassed {
            Color::WHITE.alpha(0.10)
        } else {
            Color::WHITE.alpha(0.20)
        })
        .press(Color::WHITE.alpha(0.24))
        .press_scale(0.96)
        .motion(theme::SNAP)
        .role("button")
        .label(if bypassed {
            "Sing-Along (bypassed for this track)"
        } else {
            "Sing-Along"
        })
        .checked(active)
        .focusable(true)
        .on_press(Lyra::toggle_sing_along)
        .child(ic(&icons::MIC, 13.5, pill_ink))
        .child(kit::label("Sing-Along", theme::SMALL_STRONG, pill_ink))
        .child_opt(show_beta.then(|| kit::beta_badge_on_color("fs-sing-along-beta", dark_theme)));
    let slider_w = if w >= 500.0 {
        104.0
    } else if w >= 420.0 {
        76.0
    } else {
        56.0
    };
    let show_font_name = !(active && w < 460.0);
    let font_pill = row()
        .key("fs-lyrics-font")
        .h(28.0)
        .px(if show_font_name { 10.0 } else { 8.0 })
        .gap(5.0)
        .center_y()
        .radius(14.0)
        .fill(Color::WHITE.alpha(0.12))
        .border(1.0, Color::WHITE.alpha(0.18))
        .hover(Color::WHITE.alpha(0.20))
        .press(Color::WHITE.alpha(0.24))
        .press_scale(0.96)
        .motion(theme::SNAP)
        .role("button")
        .label(format!(
            "Lyrics font: {} (click to cycle)",
            s.lyrics_font.label()
        ))
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .on_press(Lyra::cycle_lyrics_font)
        .child(kit::label("Aa", theme::SMALL_STRONG, Color::WHITE))
        .child_opt(show_font_name.then(|| {
            kit::label(
                s.lyrics_font.label(),
                theme::SMALL,
                Color::WHITE.alpha(0.84),
            )
            .max_w(110.0)
            .truncate()
        }));
    let bypass_text = if w >= 540.0 {
        "Bypassed for this track (mono / unsupported)"
    } else {
        "Bypassed (mono / unsupported)"
    };
    row()
        .key("fs-sing-along-bar")
        .w(w)
        .h(FS_CONTROLS_H)
        .pb(4.0)
        .center_y()
        .justify_end()
        .gap(8.0)
        .child_opt(bypassed.then(|| {
            row()
                .key("fs-sing-along-bypassed")
                .h(28.0)
                .px(10.0)
                .shrink()
                .min_w(0.0)
                .radius(14.0)
                .fill(Color::WHITE.alpha(0.09))
                .border(1.0, Color::WHITE.alpha(0.18))
                .center_y()
                .role("status")
                .label("Bypassed for this track (mono / unsupported)")
                .child(
                    text(bypass_text)
                        .font(theme::TINY)
                        .color(Color::WHITE.alpha(0.76))
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
        }))
        .child_opt((active && !bypassed).then(|| {
            row()
                .key("fs-sing-along-controls")
                .h(28.0)
                .px(11.0)
                .radius(14.0)
                .fill(Color::WHITE.alpha(0.10))
                .border(1.0, Color::WHITE.alpha(0.16))
                .center_y()
                .gap(8.0)
                .child(kit::label("Vocals", theme::SMALL, Color::WHITE.alpha(0.76)))
                .child(compact_vocal_slider(
                    "fs-sing-along-slider",
                    s.sing_along.vocal_level,
                    slider_w,
                    true,
                    accent,
                    dark_theme,
                ))
        }))
        .child(font_pill)
        .child(pill)
}

#[derive(Clone)]
struct LyricsMeta {
    fp: u64,
    has_words: Arc<[bool]>,
    has_bg: Arc<[bool]>,
    ends_right: Option<Arc<[bool]>>,
}

#[derive(Clone)]
struct ColumnMemo {
    key: u64,
    heights: Arc<[f32]>,
    tops: Arc<[f32]>,
}

#[derive(Clone, Copy)]
struct SweepGeometry {
    key: u64,
    a: usize,
    b: usize,
    x: f32,
    width: f32,
    block_min: f32,
    left: f32,
    right: f32,
}

thread_local! {
    static META_MEMO: RefCell<[Option<LyricsMeta>; 2]> = const { RefCell::new([None, None]) };
    static COLUMN_MEMO: RefCell<[Option<ColumnMemo>; 2]> = const { RefCell::new([None, None]) };
    static SWEEP_MEMO: RefCell<[Option<SweepGeometry>; 2]> = const { RefCell::new([None, None]) };
}

fn lru2_get<T: Clone>(
    slot: &'static std::thread::LocalKey<RefCell<[Option<T>; 2]>>,
    pred: impl Fn(&T) -> bool,
) -> Option<T> {
    slot.with(|m| {
        m.borrow()
            .iter()
            .find_map(|s| s.as_ref().filter(|v| pred(v)).cloned())
    })
}

fn lru2_put<T>(slot: &'static std::thread::LocalKey<RefCell<[Option<T>; 2]>>, val: T) {
    slot.with(|m| {
        let mut m = m.borrow_mut();
        m.swap(0, 1);
        m[0] = Some(val);
    });
}

fn mix_u64(acc: u64, v: u64) -> u64 {
    acc.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(v)
}

fn mix_bytes(mut acc: u64, bytes: &[u8]) -> u64 {
    acc = mix_u64(acc, bytes.len() as u64);
    for chunk in bytes.chunks(8) {
        let mut word = 0u64;
        for (j, &b) in chunk.iter().enumerate() {
            word |= u64::from(b) << (j * 8);
        }
        acc = mix_u64(acc, word);
    }
    acc
}

fn lyrics_fingerprint(ly: &Lyrics) -> u64 {
    let mut fp = mix_u64(ly.lines.len() as u64, u64::from(ly.synced));
    for line in &ly.lines {
        fp = mix_u64(fp, line.start_ms);
        fp = mix_u64(fp, line.end_ms);
        fp = mix_bytes(fp, line.text.as_bytes());
        match line.agent.as_deref() {
            Some(agent) => {
                fp = mix_u64(fp, 1);
                fp = mix_bytes(fp, agent.as_bytes());
            }
            None => fp = mix_u64(fp, 0),
        }
        fp = mix_u64(fp, line.words.len() as u64);
        for word in &line.words {
            fp = mix_u64(fp, word.start_ms);
            fp = mix_u64(fp, word.end_ms);
            fp = mix_u64(fp, u64::from(word.background));
            fp = mix_bytes(fp, word.text.as_bytes());
        }
    }
    fp
}

fn lyrics_meta(ly: &Lyrics, fp: u64) -> LyricsMeta {
    if let Some(hit) = lru2_get(&META_MEMO, |m| m.fp == fp) {
        return hit;
    }
    let meta = LyricsMeta {
        fp,
        has_words: ly.lines.iter().map(has_words).collect::<Vec<_>>().into(),
        has_bg: ly
            .lines
            .iter()
            .map(|l| l.words.iter().any(|w| w.background))
            .collect::<Vec<_>>()
            .into(),
        ends_right: ends_right_opt(&ly.lines).map(Arc::from),
    };
    lru2_put(&META_MEMO, meta.clone());
    meta
}

fn style_hash(style: rune::TextStyle) -> u64 {
    let mut h = DefaultHasher::new();
    style.hash(&mut h);
    h.finish()
}

fn column_layout(
    ly: &Lyrics,
    fp: u64,
    style: rune::TextStyle,
    w: f32,
    gap: f32,
    blank_h: f32,
    synced: bool,
) -> (Arc<[f32]>, Arc<[f32]>) {
    let key = [
        fp,
        w.to_bits() as u64,
        blank_h.to_bits() as u64,
        style_hash(style),
        gap.to_bits() as u64,
        u64::from(synced),
    ]
    .into_iter()
    .fold(0u64, mix_u64);
    if let Some(hit) = lru2_get(&COLUMN_MEMO, |c| c.key == key) {
        return (hit.heights, hit.tops);
    }
    let heights: Arc<[f32]> = ly
        .lines
        .iter()
        .map(|l| {
            if l.text.trim().is_empty() {
                blank_h
            } else {
                rune::text::measure(&l.text, &[], style, Some(w))
                    .1
                    .max(style.line_height)
            }
        })
        .collect::<Vec<_>>()
        .into();
    let tops: Arc<[f32]> = column_tops(&ly.lines, &heights, gap, blank_h, synced).into();
    lru2_put(
        &COLUMN_MEMO,
        ColumnMemo {
            key,
            heights: Arc::clone(&heights),
            tops: Arc::clone(&tops),
        },
    );
    (heights, tops)
}

#[cfg(test)]
pub fn line_heights(ly: &Lyrics, style: rune::TextStyle, w: f32, blank_h: f32) -> Arc<[f32]> {
    let fp = lyrics_fingerprint(ly);
    column_layout(ly, fp, style, w, BIG_GAP, blank_h, ly.synced).0
}

pub fn drawer_blank_h() -> f32 {
    DRAWER_DOT * 2.2
}

pub fn big_blank_h() -> f32 {
    BIG_DOT * 2.2
}

/// Clock of the last hand-moved lyric scroller. Auto-follow waits [`HOLD_SECS`] after it.
#[derive(Clone)]
pub struct HandScroll {
    at: Rc<Cell<f64>>,
}

impl HandScroll {
    pub fn new() -> Self {
        Self {
            at: Rc::new(Cell::new(f64::NEG_INFINITY)),
        }
    }

    pub fn note(&self, by_hand: bool, now: f64) {
        if by_hand {
            self.at.set(now);
        }
    }

    pub fn clear(&self) {
        self.at.set(f64::NEG_INFINITY);
    }

    pub fn held(&self, now: f64) -> bool {
        now - self.at.get() < HOLD_SECS
    }
}

pub fn note_scroll(hand: &HandScroll, pos: rune::ScrollPos) {
    let (_, _, now) = rune::scroll_watch_state();
    let by_hand = matches!(
        pos.source,
        rune::ScrollSource::Direct | rune::ScrollSource::Momentum
    );
    hand.note(by_hand, now);
}

pub fn instrumental_gap(prev: &LyricLine, next: &LyricLine) -> bool {
    !prev.text.trim().is_empty()
        && !next.text.trim().is_empty()
        && next.start_ms.saturating_sub(prev.end_ms) >= GAP_MS
}

pub fn gap_before(lines: &[LyricLine], i: usize, synced: bool) -> bool {
    i > 0 && synced && instrumental_gap(&lines[i - 1], &lines[i])
}

pub fn column_tops(
    lines: &[LyricLine],
    heights: &[f32],
    gap: f32,
    dot_h: f32,
    synced: bool,
) -> Vec<f32> {
    let mut tops = Vec::with_capacity(heights.len());
    let mut y = 0.0;
    for i in 0..heights.len() {
        if i > 0 {
            y += gap;
            if gap_before(lines, i, synced) {
                y += dot_h + gap;
            }
        }
        tops.push(y);
        y += heights.get(i).copied().unwrap_or(0.0);
    }
    tops
}

pub fn lead_pad(heights: &[f32], anchor: f32) -> f32 {
    (anchor - heights.first().copied().unwrap_or(0.0) * 0.5).max(0.0)
}

fn fs_metrics(w: f32, h: f32, font: theme::LyricsFont) -> (rune::TextStyle, f32, f32) {
    let compact = h < 360.0 || w < 440.0;
    if compact {
        (font.fullscreen_style(true), 16.0, 0.42)
    } else {
        (font.fullscreen_style(false), BIG_GAP, BIG_ANCHOR)
    }
}

pub fn fs_scroll_y(ly: &Lyrics, w: f32, h: f32, i: usize, font: theme::LyricsFont) -> f32 {
    let (style, gap, _) = fs_metrics(w, h, font);
    let fp = lyrics_fingerprint(ly);
    let (heights, tops) = column_layout(ly, fp, style, w, gap, big_blank_h(), true);
    centered_scroll(&tops, &heights, i)
}

pub fn drawer_scroll_y(ly: &Lyrics, w: f32, h: f32, i: usize, font: theme::LyricsFont) -> f32 {
    let fp = lyrics_fingerprint(ly);
    let (_, tops) = column_layout(
        ly,
        fp,
        font.drawer_style(),
        w,
        DRAWER_GAP,
        drawer_blank_h(),
        ly.synced,
    );
    let anchor = if h >= 1.0 {
        DRAWER_ANCHOR.min(0.35 * h)
    } else {
        DRAWER_ANCHOR
    };
    (DRAWER_PAD_Y + tops.get(i).copied().unwrap_or(0.0) - anchor).max(0.0)
}

pub fn centered_scroll(tops: &[f32], heights: &[f32], i: usize) -> f32 {
    let h = heights.get(i).copied().unwrap_or(0.0);
    let top = tops.get(i).copied().unwrap_or(0.0);
    let mid0 = heights.first().copied().unwrap_or(0.0) * 0.5;
    (top + h * 0.5 - mid0).max(0.0)
}

fn ends_right_opt(lines: &[LyricLine]) -> Option<Vec<bool>> {
    let mut order: Vec<&str> = Vec::new();
    for line in lines {
        if let Some(agent) = line.agent.as_deref()
            && !order.contains(&agent)
        {
            order.push(agent);
        }
    }
    if order.len() < 2 {
        return None;
    }
    Some(
        lines
            .iter()
            .map(|l| {
                l.agent
                    .as_deref()
                    .and_then(|a| order.iter().position(|k| *k == a))
                    .is_some_and(|at| at % 2 == 1)
            })
            .collect(),
    )
}

#[cfg(test)]
pub fn ends_right(lines: &[LyricLine]) -> Vec<bool> {
    ends_right_opt(lines).unwrap_or_else(|| vec![false; lines.len()])
}

fn focus(cur: Option<usize>, i: usize, reduced: bool) -> (f32, f32) {
    let Some(current) = cur else {
        return (0.50, 0.0);
    };
    let distance = current.abs_diff(i);
    if distance == 0 {
        return (1.0, 0.0);
    }
    let opacity = if i < current { 0.38 } else { 0.49 };
    let blur = if reduced {
        0.0
    } else {
        match distance {
            1 => 0.65,
            2 => 1.15,
            3..=6 => 1.65,
            _ => 0.0,
        }
    };
    (opacity, blur)
}

fn moving_focus(s: &Lyra, i: usize, reduced: bool, timed: bool) -> (f32, f32) {
    let still = focus(s.lyric_line, i, reduced);
    let Some((from, f)) = s.lyric_transition() else {
        return still;
    };
    let (old_a, old_b) = focus(Some(from), i, reduced);
    let (new_a, new_b) = focus(Some(from + 1), i, reduced);
    let alpha = if timed && i == from + 1 {
        still.0
    } else {
        old_a + (new_a - old_a) * f
    };
    (alpha, old_b + (new_b - old_b) * f)
}

pub fn has_words(l: &LyricLine) -> bool {
    !l.words.is_empty()
        && l.words
            .iter()
            .try_fold(l.text.as_str(), |r, w| r.strip_prefix(w.text.as_str()))
            == Some("")
}

fn voice(span: Span, word: &LyricWord, bg_size: f32) -> Span {
    if word.background {
        span.italic().size(bg_size)
    } else {
        span
    }
}

fn word_spans(l: &LyricLine, pos: f64, lit: Color, dim: Color, bg_size: f32) -> Vec<Span> {
    let mut spans = Vec::with_capacity(l.words.len() + 8);
    let mut at = 0usize;
    for w in &l.words {
        let len = w.text.len();
        let (lit, dim) = if w.background {
            (lit.alpha(lit.a * 0.62), dim.alpha(dim.a * 0.75))
        } else {
            (lit, dim)
        };
        let s = w.start_ms as f64;
        let e = (w.end_ms.max(w.start_ms + 1)) as f64;
        if pos >= e {
            spans.push(voice(Span::new(at, at + len).color(lit), w, bg_size));
        } else if pos <= s {
            spans.push(voice(Span::new(at, at + len).color(dim), w, bg_size));
        } else {
            let f = ((pos - s) / (e - s)) as f32;
            let visible = w.text.trim();
            let lead = w.text.len() - w.text.trim_start().len();
            let n = visible.graphemes(true).count().max(1) as f32;
            let feather = FEATHER.min(n);
            if lead > 0 {
                spans.push(voice(Span::new(at, at + lead).color(lit), w, bg_size));
            }
            for (k, (b, cluster)) in visible.grapheme_indices(true).enumerate() {
                let a = ((f * (n - 1.0 + feather) - k as f32) / feather).clamp(0.0, 1.0);
                let a = a * a * (3.0 - 2.0 * a);
                let start = at + lead + b;
                spans.push(voice(
                    Span::new(start, start + cluster.len()).color(dim.mix(lit, a)),
                    w,
                    bg_size,
                ));
            }
            let tail = lead + visible.len();
            if tail < len {
                spans.push(voice(Span::new(at + tail, at + len).color(dim), w, bg_size));
            }
        }
        at += len;
    }
    spans
}

fn emphasis(progress: f32, duration_ms: f32) -> f32 {
    let sustain = ((duration_ms - 160.0) / 750.0).clamp(0.0, 1.0);
    let env = (std::f32::consts::PI * progress).sin().max(0.0);
    env * env * (0.12 + 0.88 * sustain)
}

struct Ink {
    fp: u64,
    line_idx: usize,
    lit: Color,
    dim: Color,
    style: rune::TextStyle,
    width: f32,
    end: bool,
}

impl Ink {
    fn base(&self, l: &LyricLine) -> El {
        text(l.text.as_str())
            .font(self.style)
            .w(self.width)
            .wrap()
            .align(if self.end {
                rune::Align::End
            } else {
                rune::Align::Start
            })
    }

    fn sweep_geometry(
        &self,
        l: &LyricLine,
        word_idx: usize,
        byte: usize,
        active: &LyricWord,
    ) -> Option<SweepGeometry> {
        let syllable = active.text.trim();
        if syllable.is_empty() {
            return None;
        }
        let start = byte + active.text.len() - active.text.trim_start().len();
        let stop = start + syllable.len();
        let key = [
            self.fp,
            self.line_idx as u64,
            word_idx as u64,
            self.width.to_bits() as u64,
            style_hash(self.style),
            u64::from(self.end),
        ]
        .into_iter()
        .fold(0u64, mix_u64);
        if let Some(hit) = lru2_get(&SWEEP_MEMO, |g| g.key == key) {
            return Some(hit);
        }
        let a = l.text[..start]
            .trim_end_matches(|c: char| !c.is_whitespace())
            .len();
        let b = stop
            + l.text[stop..]
                .find(char::is_whitespace)
                .unwrap_or(l.text.len() - stop);
        let word = &l.text[a..b];
        let rows = rune::text::measure_line_metrics(&l.text, self.style, Some(self.width));
        let row = rows
            .iter()
            .find(|r| r.range.start <= a && b <= r.range.end)?;
        let row_text = l.text[row.range.clone()].trim_end();
        let caret =
            |s: &str, i| rune::text::measure_byte_x_with(s, i, self.style, Default::default());
        let inset = if self.end {
            (self.width - rune::text::advance(row_text, self.style)).max(0.0)
        } else {
            0.0
        };
        let x = inset + caret(row_text, a - row.range.start);
        let width = rune::text::advance(word, self.style);
        if width < 1.0 || x + width > self.width + 2.0 {
            return None;
        }
        let left = caret(word, start - a);
        let right = if stop == b {
            width
        } else {
            caret(word, stop - a)
        };
        let geom = SweepGeometry {
            key,
            a,
            b,
            x,
            width,
            block_min: row.block_min,
            left,
            right,
        };
        lru2_put(&SWEEP_MEMO, geom);
        Some(geom)
    }

    fn sweep(&self, l: &LyricLine, pos: f64, has_bg: bool) -> Option<El> {
        if has_bg
            || l.text
                .chars()
                .any(|c| matches!(c as u32, 0x590..=0x8ff | 0xfb1d..=0xfeff))
        {
            return None;
        }
        let mut byte = 0;
        let (word_idx, active) = l.words.iter().enumerate().find(|(_, w)| {
            if w.start_ms as f64 <= pos && pos < w.end_ms as f64 {
                return true;
            }
            byte += w.text.len();
            false
        })?;
        let g = self.sweep_geometry(l, word_idx, byte, active)?;
        let syllable = active.text.trim();
        let start = byte + active.text.len() - active.text.trim_start().len();
        let stop = start + syllable.len();
        let duration = (active.end_ms - active.start_ms) as f32;
        let progress = (pos - active.start_ms as f64) as f32 / duration;
        let feather = (self.style.size * 0.44).min(g.width * 0.45);
        let from = if g.a == start { -feather } else { g.left };
        let to = if g.b == stop {
            g.width + feather
        } else {
            g.right
        };
        let edge = from + (to - from) * progress;
        let ink_at = |x: f32| {
            self.dim.mix(
                self.lit,
                ((edge + feather - x) / (2.0 * feather)).clamp(0.0, 1.0),
            )
        };
        let lo = (edge - feather).max(0.0);
        let hi = (edge + feather).min(g.width);
        let gradient = rune::Gradient::linear(
            std::f32::consts::FRAC_PI_2,
            [(lo / g.width, ink_at(lo)), (hi / g.width, ink_at(hi))],
        );
        let strength = emphasis(progress, duration);
        let front = text(&l.text[g.a..g.b])
            .key(format!("sung-{}", g.a))
            .font(self.style)
            .color(self.lit)
            .w(g.width)
            .pin(Some(g.x), Some(g.block_min), None, None)
            .text_gradient(gradient)
            .origin(0.5, 0.75)
            .scale(1.0 + (0.042_f32).min(4.0 / g.width) * strength)
            .scale_motion(rune::Anim::INSTANT)
            .offset(0.0, -(self.style.size * 0.085 * strength))
            .offset_motion(rune::Anim::INSTANT)
            .text_shadow(
                0.0,
                0.0,
                self.style.size * 0.42,
                self.lit.alpha(0.58 * strength),
            )
            .a11y_hidden();
        let mut spans = Vec::with_capacity(2);
        if g.a > 0 {
            spans.push(Span::new(0, g.a).color(self.lit));
        }
        spans.push(Span::new(g.a, g.b).color(self.lit.alpha(0.0)));
        Some(
            el().w(self.width)
                .child(self.base(l).color(self.dim).spans(spans))
                .child(front),
        )
    }

    fn render(&self, s: &Lyra, l: &LyricLine, on: bool, timed: bool, has_bg: bool, bg: f32) -> El {
        if on
            && !s.reduce_motion
            && timed
            && let Some(pos) = s.lyric_fill_ms
            && let Some(swept) = self.sweep(l, pos, has_bg)
        {
            return swept;
        }
        let base = self.base(l);
        if timed {
            if on && let Some(pos) = s.lyric_fill_ms {
                return base
                    .color(self.dim)
                    .spans(word_spans(l, pos, self.lit, self.dim, bg));
            }
            if !on && has_bg {
                return base
                    .color(self.dim)
                    .spans(word_spans(l, -1.0, self.lit, self.dim, bg));
            }
        }
        base.color(if on { self.lit } else { self.dim })
    }
}

fn seek_on_press(el: El, start: f64) -> El {
    el.role("button")
        .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
            s.lyric_hand.clear();
            s.seek_ms(start);
            s.follow_lyrics(tx);
        })
}

fn is_end(meta: &LyricsMeta, i: usize) -> bool {
    meta.ends_right
        .as_deref()
        .and_then(|r| r.get(i).copied())
        .unwrap_or(false)
}

fn maybe_memo<H: std::hash::Hash>(key: String, on: bool, ver: H, build: impl FnOnce() -> El) -> El {
    if on {
        build().key(key)
    } else {
        memo(key, ver, build)
    }
}

// ── Drawer ───────────────────────────────────────────────────────────────────

pub fn drawer(s: &Lyra, w: f32, t: Theme) -> El {
    let Some(ly) = s.current_lyrics() else {
        return kit::empty_state(
            "no-lyrics",
            &icons::LYRICS,
            "No lyrics available",
            "Play a song with synced lyrics to follow along here.",
            t,
        );
    };
    let (cur, pos, animate) = (
        s.lyric_line,
        s.progress.position_ms(s.clock),
        s.is_playing() && !s.reduce_motion,
    );
    let drawer_style = s.lyrics_font.drawer_style();
    let fp = lyrics_fingerprint(ly);
    let meta = lyrics_meta(ly, fp);
    let mut c = col()
        .key("lyrics-compact")
        .w_full()
        .px(DRAWER_PAD_X)
        .pt(DRAWER_PAD_Y)
        .pb(DRAWER_PAD_Y + 16.0)
        .gap(DRAWER_GAP);
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, ly.synced) {
            let in_gap = pos >= ly.lines[i - 1].end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(breath_dots(
                &format!("g{i}"),
                DRAWER_DOT,
                in_gap,
                in_gap && animate,
                if in_gap { t.text } else { t.text3 },
            ));
        }
        let on = cur == Some(i);
        if l.text.trim().is_empty() {
            c = c.child(breath_dots(
                &format!("l{i}"),
                DRAWER_DOT,
                on,
                on && animate,
                if on { t.text } else { t.text3 },
            ));
            continue;
        }
        if !ly.synced {
            c = c.child(memo(
                format!("l{i}"),
                (fp, i, w.to_bits(), s.lyrics_font, kit::color_bits(t.text2)),
                || {
                    text(l.text.as_str())
                        .font(drawer_style)
                        .color(t.text2)
                        .w(w)
                        .wrap()
                        .selectable(true)
                },
            ));
            continue;
        }
        let (timed, has_bg, end) = (meta.has_words[i], meta.has_bg[i], is_end(&meta, i));
        let dim = match s.lyric_transition() {
            Some((from, f)) if i == from && !on => t.text.mix(t.text3, f),
            Some((from, f)) if i == from + 1 && !on && !timed => t.text3.mix(t.text, f),
            _ => t.text3,
        };
        c = c.child(maybe_memo(
            format!("l{i}"),
            on,
            (
                fp,
                i,
                w.to_bits(),
                s.lyrics_font,
                end,
                kit::color_bits(dim),
                kit::color_bits(t.text),
            ),
            || {
                let ink = Ink {
                    fp,
                    line_idx: i,
                    lit: t.text,
                    dim,
                    style: drawer_style,
                    width: w,
                    end,
                };
                seek_on_press(
                    ink.render(s, l, on, timed, has_bg, BG_DRAWER)
                        .label(l.text.as_str())
                        .motion(theme::GLIDE)
                        .hover_brightness(1.25),
                    l.start_ms as f64,
                )
            },
        ));
    }
    c
}

// ── Full screen ──────────────────────────────────────────────────────────────

pub fn big(s: &Lyra, w: f32, h: f32, reduced: bool) -> El {
    let body_h = (h - FS_CONTROLS_H).max(0.0);
    let body = big_body(s, w, body_h, reduced).grow(1.0).min_h(0.0);
    col()
        .key("fs-lyrics-wrap")
        .w(w)
        .h(h)
        .min_h(0.0)
        .child(fs_sing_along_bar(s, w))
        .child(body)
}

fn big_body(s: &Lyra, w: f32, h: f32, reduced: bool) -> El {
    let Some(ly) = s.current_lyrics() else {
        return el()
            .key("fs-lyrics")
            .w(w)
            .h(h)
            .center()
            .child(kit::dark_empty_state(
                Some(&icons::LYRICS),
                "No lyrics available",
                "Lyrics will appear here when provided for this song.",
            ));
    };
    let (style, big_gap, anchor_frac) = fs_metrics(w, h, s.lyrics_font);
    let fp = lyrics_fingerprint(ly);
    if !ly.synced {
        let mut c = col().key("lyric-col").w(w).gap(big_gap).py(h * 0.12);
        for (i, l) in ly.lines.iter().enumerate() {
            c = c.child(memo(
                format!("L{i}"),
                (fp, i, w.to_bits(), s.lyrics_font, style.size.to_bits()),
                || {
                    if l.text.trim().is_empty() {
                        el().h(style.line_height * 0.5)
                    } else {
                        text(l.text.as_str())
                            .font(style)
                            .color(Color::WHITE.alpha(0.82))
                            .w(w)
                            .wrap()
                            .selectable(true)
                    }
                },
            ));
        }
        return el()
            .key("fs-lyrics")
            .w(w)
            .h(h)
            .clip_rounded(0.0)
            .child(kit::scroll_col("fs-lyrics-plain", 48.0).h_full().child(c));
    }

    let (cur, pos, animate) = (
        s.lyric_line,
        s.progress.position_ms(s.clock),
        s.is_playing() && !reduced,
    );
    let meta = lyrics_meta(ly, fp);
    let (heights, _) = column_layout(ly, fp, style, w, big_gap, big_blank_h(), true);
    let anchor = h * anchor_frac;
    let sharp = reduced || s.lyric_hand.held(s.clock);
    let mut c = col()
        .key("lyric-col")
        .w(w)
        .gap(big_gap)
        .pt(lead_pad(&heights, anchor))
        .pb((h - anchor).max(0.0));
    let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.48));
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, true) {
            let in_gap = pos >= ly.lines[i - 1].end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(breath_dots(
                &format!("G{i}"),
                BIG_DOT,
                in_gap,
                in_gap && animate,
                Color::WHITE,
            ));
        }
        let on = cur == Some(i);
        if l.text.trim().is_empty() {
            c = c.child(
                breath_dots(&format!("L{i}"), BIG_DOT, on, on && animate, Color::WHITE)
                    .h(heights[i]),
            );
            continue;
        }
        let (timed, has_bg, end) = (meta.has_words[i], meta.has_bg[i], is_end(&meta, i));
        let (opacity, blur) = moving_focus(s, i, sharp, timed);
        let near_focus = cur.is_none_or(|c| c.abs_diff(i) <= 7);
        c = c.child(maybe_memo(
            format!("L{i}"),
            on,
            (
                fp,
                i,
                w.to_bits(),
                s.lyrics_font,
                style.size.to_bits(),
                opacity.to_bits(),
                blur.to_bits(),
                near_focus,
                end,
            ),
            || {
                let ink = Ink {
                    fp,
                    line_idx: i,
                    lit,
                    dim: if on { dim } else { lit },
                    style,
                    width: w,
                    end,
                };
                let mut el = ink
                    .render(s, l, on, timed, has_bg, BG_BIG)
                    .label(l.text.as_str())
                    .opacity(opacity)
                    .opacity_motion(rune::Anim::INSTANT)
                    .hover_brightness(1.12);
                if blur > 0.0 || near_focus {
                    el = el.blur(blur).blur_motion(rune::Anim::INSTANT);
                }
                seek_on_press(el, l.start_ms as f64)
            },
        ));
    }
    let hand = s.lyric_hand.clone();
    col()
        .key(FS_SCROLL)
        .w(w)
        .h(h)
        .min_h(0.0)
        .clip_rounded(0.0)
        .mask_fade_y(0.16, 0.22)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(move |pos| note_scroll(&hand, pos))
        .on_layout_tx(|app: &mut Lyra, rect, tx| app.note_fs_lyric_box(rect[2], rect[3], tx))
        .child(c)
}

static BREATH: [Beat; 3] = [
    Beat::new(0.0).scale(0.75).opacity(0.35),
    Beat::new(0.9).scale(1.12).opacity(1.0),
    Beat::new(1.8).scale(0.75).opacity(0.35),
];

fn breath_dots(key: &str, size: f32, lit: bool, animate: bool, color: Color) -> El {
    let mut r = row()
        .key(key)
        .gap(size * 0.75)
        .h(size * 2.2)
        .center_y()
        .label("Instrumental");
    for i in 0..3 {
        let d = el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(color.alpha(if lit { 0.95 } else { 0.35 }));
        r = r.child(if animate {
            d.looping(LoopSpec::sequence(
                Sequence::new(&BREATH).repeating().delay(0.28 * i as f64),
            ))
        } else {
            d
        });
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Start;
    use lyra_core::LyricWord;

    fn line() -> LyricLine {
        let words = ["Hold ", "the ", "signal"];
        let mut t = 0;
        LyricLine {
            start_ms: 0,
            end_ms: 3000,
            text: words.concat(),
            agent: None,
            words: words
                .iter()
                .map(|w| {
                    t += 1000;
                    LyricWord {
                        start_ms: t - 1000,
                        end_ms: t,
                        text: w.to_string(),
                        background: false,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn spans_cover_line_and_sweep() {
        let l = line();
        assert!(has_words(&l));
        let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.3));
        let sp = word_spans(&l, 1500.0, lit, dim, BG_BIG);
        assert_eq!(sp.first().unwrap().start, 0);
        assert_eq!(sp.last().unwrap().end as usize, l.text.len());
        assert_eq!(sp[0].color, Some(lit));
        assert_eq!(sp.last().unwrap().color, Some(dim));
        let mid: Vec<_> = sp.iter().filter(|s| s.start >= 5 && s.end <= 9).collect();
        assert!(mid.len() > 1);
        assert_ne!(mid.first().unwrap().color, mid.last().unwrap().color);
    }

    #[test]
    fn a_single_grapheme_uses_the_entire_word_duration() {
        let mut l = line();
        l.words.truncate(1);
        l.text = "e\u{301}  ".into();
        l.words[0].text = l.text.clone();
        let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.4));
        let mid = word_spans(&l, 500.0, lit, dim, BG_BIG);
        assert_eq!(mid[0].end, 3);
        assert_eq!(mid[0].color, Some(dim.mix(lit, 0.5)));
        assert_eq!(mid.last().unwrap().end as usize, l.text.len());
        assert_ne!(word_spans(&l, 850.0, lit, dim, BG_BIG)[0].color, Some(lit));
    }

    #[test]
    fn emphasis_is_continuous_and_settles_at_word_boundaries() {
        assert_eq!(emphasis(0.0, 1200.0), 0.0);
        assert_eq!(emphasis(1.0, 1200.0), 0.0);
        assert!(emphasis(0.5, 1200.0) > emphasis(0.5, 220.0));
        assert_eq!(focus(Some(3), 3, false), (1.0, 0.0));
        assert_eq!(focus(Some(3), 5, true).1, 0.0);
    }

    #[test]
    fn mismatched_words_fall_back() {
        let mut l = line();
        l.words[0].text = "Cold ".into();
        assert!(!has_words(&l));
        l.words.pop();
        assert!(!has_words(&l));
    }

    #[test]
    fn background_words_stay_smaller_and_italic() {
        let mut l = line();
        l.words[2].background = true;
        let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.3));
        let sp = word_spans(&l, 4_000.0, lit, dim, BG_BIG);
        let bg = sp.last().unwrap();
        assert!(bg.italic);
        assert_eq!(bg.size, Some(BG_BIG));
        assert_eq!(bg.color, Some(lit.alpha(0.62)));
        assert!(!sp[0].italic);
    }

    #[test]
    fn a_second_singer_aligns_to_the_end() {
        let mut a = line();
        let mut b = line();
        a.agent = Some("v1".into());
        b.agent = Some("v2".into());
        let lines = vec![a.clone(), b, a];
        assert_eq!(ends_right(&lines), vec![false, true, false]);
        assert_eq!(ends_right(&lines[..1]), vec![false]);
    }

    #[test]
    fn a_long_gap_inserts_room_for_the_dots() {
        let mut a = line();
        let mut b = line();
        a.end_ms = 1_000;
        b.start_ms = 8_000;
        b.end_ms = 9_000;
        let lines = [a, b];
        let heights = [20.0, 30.0];
        let tops = column_tops(&lines, &heights, 10.0, 12.0, true);
        assert_eq!(tops, vec![0.0, 20.0 + 10.0 + 12.0 + 10.0]);
        assert!((centered_scroll(&tops, &heights, 0) - 0.0).abs() < 0.01);
        assert!((centered_scroll(&tops, &heights, 1) - (tops[1] + 15.0 - 10.0)).abs() < 0.01);
    }

    #[test]
    fn a_hand_scroll_holds_follow_and_programmatic_scrolls_do_not() {
        let hand = HandScroll::new();
        hand.note(false, 5.0);
        assert!(!hand.held(5.0), "programmatic scroll counted as the user");
        hand.note(true, 10.0);
        assert!(hand.held(14.0));
        assert!(!hand.held(16.0));
        hand.note(false, 20.0);
        assert!(!hand.held(20.0));
        hand.note(true, 22.0);
        assert!(hand.held(22.0));
        hand.clear();
        assert!(!hand.held(22.0));
    }

    #[test]
    fn measuring_the_same_column_again_reuses_the_heights() {
        let lines: Vec<_> = (0..80)
            .map(|i| {
                let mut l = line();
                l.text = format!("line {i} holds a few words of a verse");
                l.start_ms = i * 1000;
                l
            })
            .collect();
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let style = theme::LYRIC;
        let first = line_heights(&ly, style, 420.0, 24.0);
        for _ in 0..30 {
            let cached = line_heights(&ly, style, 420.0, 24.0);
            assert!(
                Arc::ptr_eq(&cached, &first),
                "identical column measurement must reuse the cached Arc<[f32]>"
            );
        }
        let resized = line_heights(&ly, style, 480.0, 24.0);
        assert!(
            !Arc::ptr_eq(&resized, &first),
            "different width must compute a separate column layout"
        );
    }

    #[test]
    fn fullscreen_lyrics_can_scroll_by_wheel() {
        use crate::app::{Load, Panel, Saved};
        use crate::backend::Backend;
        use rune::{Env, Runtime, WheelEvent};

        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.boot();
        s.fullscreen = true;
        s.fs_panel = Panel::Lyrics;
        let track = lyra_core::Track {
            id: "t1".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        s.play_tracks(vec![track], Start::Track(0));
        let lines: Vec<LyricLine> = (0..40)
            .map(|i| LyricLine {
                start_ms: i * 4000,
                end_ms: i * 4000 + 3500,
                text: format!("Line {i} of synced fullscreen lyrics that wraps nicely"),
                agent: None,
                words: Vec::new(),
            })
            .collect();
        s.lyrics.insert(
            "t1".into(),
            Load::Ready(Lyrics {
                synced: true,
                lines,
            }),
        );
        s.lyric_line = Some(0);

        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.016);
        let max = rt.scroll_max_f64(FS_SCROLL);
        let off0 = rt.scroll_offset_f64(FS_SCROLL);
        assert!(
            max.map(|m| m.1).unwrap_or(0.0) > 500.0,
            "no vertical scroll range: {max:?}"
        );
        assert!(!rt.state.lyric_hand.held(0.016));
        rt.wheel_event(WheelEvent::new(0.0, -180.0).at(900.0, 400.0));
        for _ in 0..20 {
            rt.frame(0.016);
        }
        let off1 = rt.scroll_offset_f64(FS_SCROLL);
        assert!(
            off1.map(|o| o.1).unwrap_or(0.0) > 20.0,
            "off0={off0:?} off1={off1:?}"
        );
        assert!(rt.state.lyric_hand.held(0.35));
    }

    #[test]
    fn lyrics_fingerprint_distinguishes_text_agent_and_word_changes() {
        let base = line();
        let fp = |l: LyricLine| {
            lyrics_fingerprint(&Lyrics {
                synced: true,
                lines: vec![l],
            })
        };
        let base_fp = fp(base.clone());

        let mut text_diff = base.clone();
        text_diff.text = "Fold the signal".into();
        assert_ne!(base_fp, fp(text_diff));

        let mut agent_diff = base.clone();
        agent_diff.agent = Some("v2".into());
        assert_ne!(base_fp, fp(agent_diff));

        let mut bg_diff = base.clone();
        bg_diff.words[0].background = true;
        assert_ne!(base_fp, fp(bg_diff));

        let mut timing_diff = base.clone();
        timing_diff.words[0].end_ms += 50;
        assert_ne!(base_fp, fp(timing_diff));

        let mut word_diff = base;
        word_diff.words[0].text = "Cold ".into();
        assert_ne!(base_fp, fp(word_diff));
    }

    #[test]
    fn sing_along_controls_work_in_lyrics_drawer_and_fullscreen() {
        use std::sync::Arc;

        use lyra_core::mock::MockPlayback;
        use rune::{Env, Runtime};

        use crate::app::{Load, Panel, Saved};
        use crate::backend::Backend;

        let mock_pb = Arc::new(MockPlayback::default());
        let mut s = Lyra::new(Backend::with_playback(mock_pb.clone()), Saved::default());
        s.sync = true;
        s.boot();
        let track = lyra_core::Track {
            id: "sing-t1".into(),
            title: "Vocal Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        s.play_tracks(vec![track], Start::Track(0));
        s.lyrics.insert(
            "sing-t1".into(),
            Load::Ready(Lyrics {
                synced: true,
                lines: vec![line()],
            }),
        );
        s.panel = Panel::Lyrics;

        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        // Lyrics drawer: toggle Sing-Along on -> compact vocal slider appears.
        assert!(rt.find("drawer-sing-along-toggle").is_some());
        assert!(rt.find("drawer-sing-along-slider").is_none());
        rt.click("drawer-sing-along-toggle");
        rt.frame(0.1);
        assert!(rt.state.sing_along.enabled);
        assert!(mock_pb.sing_along().enabled);
        assert!(rt.find("drawer-sing-along-slider").is_some());

        // Regression: drawer font pill and vocal slider row must never overlap when Sing-Along is ON.
        let font_rect = rt.presented("drawer-lyrics-font").unwrap().0;
        let level_rect = rt.presented("drawer-sing-along-level-row").unwrap().0;
        let separated_y = font_rect[1] + font_rect[3] <= level_rect[1] + 0.5
            || level_rect[1] + level_rect[3] <= font_rect[1] + 0.5;
        let separated_x = font_rect[0] + font_rect[2] <= level_rect[0] + 0.5
            || level_rect[0] + level_rect[2] <= font_rect[0] + 0.5;
        assert!(
            separated_y || separated_x,
            "drawer-lyrics-font ({font_rect:?}) overlapped drawer-sing-along-level-row ({level_rect:?})"
        );

        // Switch to full-screen lyrics via the playbar trigger: Sing-Along toggle & slider stay in sync.
        rt.click("bar-meta");
        rt.frame(0.1);
        assert!(rt.state.fullscreen);
        assert!(rt.find("fs-sing-along-toggle").is_some());
        assert!(rt.find("fs-sing-along-slider").is_some());

        // Toggle off from full-screen lyrics -> hides slider and disables on backend.
        rt.click("fs-sing-along-toggle");
        rt.frame(0.1);
        assert!(!rt.state.sing_along.enabled);
        assert!(!mock_pb.sing_along().enabled);
        assert!(rt.find("fs-sing-along-slider").is_none());

        // Quick lyrics font switcher cycles cleanly in both full-screen and drawer.
        assert_eq!(rt.state.lyrics_font, theme::LyricsFont::Sans);
        assert!(rt.find("fs-lyrics-font").is_some());
        rt.click("fs-lyrics-font");
        rt.frame(0.1);
        assert_eq!(rt.state.lyrics_font, theme::LyricsFont::Serif);
        rt.update(|s, _| s.fullscreen = false);
        rt.frame(0.1);
        assert!(rt.find("drawer-lyrics-font").is_some());
        rt.click("drawer-lyrics-font");
        rt.frame(0.1);
        assert_eq!(rt.state.lyrics_font, theme::LyricsFont::Italic);

        // Beta badges show on drawer toggle (when off) and fullscreen toggle.
        assert!(rt.find("drawer-sing-along-beta").is_some());

        // Bypassed Sing-Along dims the pill and displays the bypass note instead of staying lit.
        rt.update(|s, _| {
            s.sing_along.enabled = true;
            s.status.sing_along_bypassed = true;
        });
        rt.frame(0.1);
        assert!(rt.find("drawer-sing-along-bypassed").is_some());
        assert!(rt.find("drawer-sing-along-slider").is_none());

        rt.update(|s, _| s.fullscreen = true);
        rt.frame(0.1);
        assert!(rt.find("fs-sing-along-beta").is_some());
        assert!(rt.find("fs-sing-along-bypassed").is_some());
        assert!(rt.find("fs-sing-along-slider").is_none());
    }

    #[test]
    fn drawer_lyrics_anchor_caps_for_short_miniplayer_drawer() {
        let lines: Vec<LyricLine> = (0..12)
            .map(|i| LyricLine {
                start_ms: i * 3000,
                end_ms: i * 3000 + 2500,
                text: format!("Short lyric line {i}"),
                agent: None,
                words: Vec::new(),
            })
            .collect();
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let tall = drawer_scroll_y(&ly, 260.0, 500.0, 4, theme::LyricsFont::Sans);
        let short = drawer_scroll_y(&ly, 260.0, 180.0, 4, theme::LyricsFont::Sans);
        // With height=180 (0.35*180=63 < 96), active line anchors higher so scroll_y is larger.
        assert!(
            short > tall + 25.0,
            "expected short drawer scroll_y ({short}) > tall ({tall}) due to capped anchor"
        );
    }
}
