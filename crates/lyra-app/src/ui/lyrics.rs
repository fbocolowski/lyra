//! Synced lyrics: the inspector drawer and full-screen Now Playing.
//!
//! Lines are laid out from measured wrapped heights (not character estimates), so the active
//! line rests at a steady anchor however long its neighbours wrap. Lines with word timing fill
//! word by word: sung words full ink, the word being sung sweeps across its glyphs with a soft
//! feathered edge, words still to come stay dim. Untimed lyrics are a plain scrollable column.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use lyra_core::{LyricLine, LyricWord, Lyrics};
use rune::text::Span;
use rune::{Beat, Color, El, LoopSpec, Sequence, col, el, row, text};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::Lyra;
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::ic;

/// Drawer geometry, shared with the tick's follow-scroll so both agree to the point.
pub const DRAWER_PAD_X: f32 = 20.0;
pub const DRAWER_PAD_Y: f32 = 16.0;
pub const DRAWER_GAP: f32 = 12.0;
const DRAWER_DOT: f32 = 6.0;
/// Where the drawer rests the active line's top, from the top of its viewport.
pub const DRAWER_ANCHOR: f32 = 96.0;

const BIG_GAP: f32 = 22.0;
const BIG_DOT: f32 = 11.0;
/// The active line's centre rests this far down the full-screen panel.
const BIG_ANCHOR: f32 = 0.36;
/// Glyphs over which the word fill's edge fades from lit to dim.
const FEATHER: f32 = 1.8;
/// How long a hand-scroll keeps auto-follow from pulling the active line back.
pub const HOLD_SECS: f64 = 5.0;
pub const FS_SCROLL: &str = "fs-lyric-scroll";
/// Silence between two sung lines that draws the instrumental dots.
pub const GAP_MS: u64 = 5_000;
const BG_BIG: f32 = 22.0;
const BG_DRAWER: f32 = 13.0;

struct HeightMemo {
    key: u64,
    heights: Arc<[f32]>,
}

thread_local! {
    static HEIGHT_MEMO: RefCell<[Option<HeightMemo>; 2]> = const { RefCell::new([None, None]) };
}

/// Laid-out height of every line at `w` points, as the runtime will wrap it.
/// Repeated calls for the same lyrics and width reuse the last measurement: the fullscreen
/// column asks again on every word-fill frame.
pub fn line_heights(ly: &Lyrics, style: rune::TextStyle, w: f32, blank_h: f32) -> Arc<[f32]> {
    let key = height_key(ly, w, blank_h, style.line_height);
    if let Some(hit) = HEIGHT_MEMO.with(|memo| {
        memo.borrow().iter().find_map(|slot| {
            slot.as_ref()
                .filter(|s| s.key == key)
                .map(|s| Arc::clone(&s.heights))
        })
    }) {
        return hit;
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
    HEIGHT_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        memo.swap(0, 1);
        memo[0] = Some(HeightMemo {
            key,
            heights: Arc::clone(&heights),
        });
    });
    heights
}

fn height_key(ly: &Lyrics, w: f32, blank_h: f32, line_h: f32) -> u64 {
    let mut key = (w.to_bits() as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(blank_h.to_bits() as u64);
    key = key
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(line_h.to_bits() as u64)
        .wrapping_add(u64::from(ly.synced));
    for line in &ly.lines {
        key = key
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(line.text.len() as u64)
            .wrapping_add(line.start_ms);
    }
    key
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

    /// Records a hand-driven scroll (`Direct` / `Momentum`) at `now`. Programmatic scrolls
    /// pass `by_hand = false` and leave the hold clock alone.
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

/// A long silence between two sung lines, where the instrumental dots sit.
pub fn instrumental_gap(prev: &LyricLine, next: &LyricLine) -> bool {
    !prev.text.trim().is_empty()
        && !next.text.trim().is_empty()
        && next.start_ms.saturating_sub(prev.end_ms) >= GAP_MS
}

pub fn gap_before(lines: &[LyricLine], i: usize, synced: bool) -> bool {
    i > 0 && synced && instrumental_gap(&lines[i - 1], &lines[i])
}

/// Top of each line. A long instrumental gap inserts a dot row (and the column's gap around it).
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

/// Padding that rests line 0's centre on `anchor` when the scroll offset is 0.
pub fn lead_pad(heights: &[f32], anchor: f32) -> f32 {
    let mid0 = heights.first().copied().unwrap_or(0.0) * 0.5;
    (anchor - mid0).max(0.0)
}

/// Full-screen lyric type, line gap and anchor (fraction of height). Small or narrow windows
/// get a compact size so a line still fits; layout and scrolling must agree on this.
fn fs_metrics(w: f32, h: f32) -> (rune::TextStyle, f32, f32) {
    if h < 360.0 || w < 440.0 {
        let style = rune::tok::TextStyle::new(24.0, 750.0)
            .tracking(-0.4)
            .lh(32.0);
        (style, 16.0, 0.42)
    } else {
        (theme::LYRIC, BIG_GAP, BIG_ANCHOR)
    }
}

/// Scroll offset for the full-screen column, so line `i`'s centre meets the anchor.
pub fn fs_scroll_y(ly: &Lyrics, w: f32, h: f32, i: usize) -> f32 {
    let (style, gap, _) = fs_metrics(w, h);
    let heights = line_heights(ly, style, w, big_blank_h());
    let tops = column_tops(&ly.lines, &heights, gap, big_blank_h(), true);
    centered_scroll(&tops, &heights, i)
}

/// Scroll offset for the drawer, so line `i`'s top rests on [`DRAWER_ANCHOR`].
pub fn drawer_scroll_y(ly: &Lyrics, w: f32, i: usize) -> f32 {
    let heights = line_heights(ly, crate::theme::LYRIC_DRAWER, w, drawer_blank_h());
    let tops = column_tops(&ly.lines, &heights, DRAWER_GAP, drawer_blank_h(), ly.synced);
    (DRAWER_PAD_Y + tops.get(i).copied().unwrap_or(0.0) - DRAWER_ANCHOR).max(0.0)
}

/// Scroll offset that puts line `i`'s centre on the anchor, matching [`lead_pad`].
pub fn centered_scroll(tops: &[f32], heights: &[f32], i: usize) -> f32 {
    let h = heights.get(i).copied().unwrap_or(0.0);
    let top = tops.get(i).copied().unwrap_or(0.0);
    let mid0 = heights.first().copied().unwrap_or(0.0) * 0.5;
    (top + h * 0.5 - mid0).max(0.0)
}

/// Second (and later odd) singers align to the end. Returns `None` when fewer than two
/// distinct singers appear so single-singer tracks skip allocating a `Vec<bool>` every frame.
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
            .map(|line| {
                line.agent.as_deref().is_some_and(|agent| {
                    order
                        .iter()
                        .position(|known| *known == agent)
                        .is_some_and(|at| at % 2 == 1)
                })
            })
            .collect(),
    )
}

/// Second (and later odd) singers align to the end. One singer, or none, stays at the start.
#[cfg(test)]
pub fn ends_right(lines: &[LyricLine]) -> Vec<bool> {
    ends_right_opt(lines).unwrap_or_else(|| vec![false; lines.len()])
}

/// Resting opacity and soft focus, relative to the singer’s current line.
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

/// Interpolate focus along the same path as the scroll. In timed lines, let
/// the incoming word sweep own the brightness rather than fading it twice.
fn moving_focus(s: &Lyra, i: usize, reduced: bool, timed: bool) -> (f32, f32) {
    let still = focus(s.lyric_line, i, reduced);
    let Some((from, f)) = s.lyric_transition() else {
        return still;
    };
    let (old_alpha, old_blur) = focus(Some(from), i, reduced);
    let (new_alpha, new_blur) = focus(Some(from + 1), i, reduced);
    let alpha = if timed && i == from + 1 {
        still.0
    } else {
        old_alpha + (new_alpha - old_alpha) * f
    };
    (alpha, old_blur + (new_blur - old_blur) * f)
}

/// Whether a line carries usable word timing (its words spell out the line exactly).
pub fn has_words(l: &LyricLine) -> bool {
    !l.words.is_empty()
        && l.words.iter().try_fold(l.text.as_str(), |rest, w| {
            rest.strip_prefix(w.text.as_str())
        }) == Some("")
}

fn voice(span: Span, word: &LyricWord, bg_size: f32) -> Span {
    if word.background {
        span.italic().size(bg_size)
    } else {
        span
    }
}

/// Colour spans for a line being sung at `pos` ms: sung words `lit`, the current word swept
/// glyph by glyph with a soft feathered edge, the rest `dim`. Background vocals stay smaller
/// and italic, and never reach full ink.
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
            // Spaces carry no ink. Keep the full duration for the sung text,
            // including one-letter syllables, and never split a grapheme.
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

/// Word paint for `l`: the fill sweep when it is active, or quieter background vocals on a
/// line that is waiting.
fn line_spans(
    s: &Lyra,
    l: &LyricLine,
    on: bool,
    lit: Color,
    dim: Color,
    bg_size: f32,
) -> Option<Vec<Span>> {
    if !has_words(l) {
        return None;
    }
    if on {
        let pos = s.lyric_fill_ms?;
        return Some(word_spans(l, pos, lit, dim, bg_size));
    }
    l.words
        .iter()
        .any(|w| w.background)
        .then(|| word_spans(l, -1.0, lit, dim, bg_size))
}

/// Short syllables barely move. A held note rises once and eases back to
/// the baseline. Sampling the playhead also freezes the effect on pause.
fn emphasis(progress: f32, duration_ms: f32) -> f32 {
    let sustain = ((duration_ms - 160.0) / 750.0).clamp(0.0, 1.0);
    let envelope = (std::f32::consts::PI * progress).sin().max(0.0);
    envelope * envelope * (0.12 + 0.88 * sustain)
}

struct Ink {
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

    /// Lay out the complete sentence once. Only the sung word is painted
    /// separately, at its shaped caret, so the lift never moves its neighbours.
    /// Mixed voices and bidirectional lines keep Rune's full shaping and spans.
    fn sweep(&self, l: &LyricLine, pos: f64) -> Option<El> {
        if l.words.iter().any(|w| w.background)
            || l.text
                .chars()
                .any(|c| matches!(c as u32, 0x590..=0x8ff | 0xfb1d..=0xfeff))
        {
            return None;
        }
        let mut byte = 0;
        let active = l.words.iter().find(|w| {
            if w.start_ms as f64 <= pos && pos < w.end_ms as f64 {
                return true;
            }
            byte += w.text.len();
            false
        })?;
        let syllable = active.text.trim();
        if syllable.is_empty() {
            return None;
        }
        let start = byte + active.text.len() - active.text.trim_start().len();
        let stop = start + syllable.len();
        // Multiple timed syllables in one printed word share a single baseline.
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

        let duration = (active.end_ms - active.start_ms) as f32;
        let progress = (pos - active.start_ms as f64) as f32 / duration;
        let left = caret(word, start - a);
        let right = if stop == b {
            width
        } else {
            caret(word, stop - a)
        };
        let feather = (self.style.size * 0.44).min(width * 0.45);
        let from = if a == start { -feather } else { left };
        let to = if b == stop { width + feather } else { right };
        let edge = from + (to - from) * progress;
        let ink_at = |x: f32| {
            self.dim.mix(
                self.lit,
                ((edge + feather - x) / (2.0 * feather)).clamp(0.0, 1.0),
            )
        };
        let lo = (edge - feather).max(0.0);
        let hi = (edge + feather).min(width);
        let gradient = rune::Gradient::linear(
            std::f32::consts::FRAC_PI_2,
            [(lo / width, ink_at(lo)), (hi / width, ink_at(hi))],
        );
        let strength = emphasis(progress, duration);
        let lift = self.style.size * 0.085 * strength;
        let grow = (0.042_f32).min(4.0 / width) * strength;
        let front = text(word)
            .key(format!("sung-{a}"))
            .font(self.style)
            .color(self.lit)
            .w(width)
            .pin(Some(x), Some(row.block_min), None, None)
            .text_gradient(gradient)
            .origin(0.5, 0.75)
            .scale(1.0 + grow)
            .scale_motion(rune::Anim::INSTANT)
            .offset(0.0, -lift)
            .offset_motion(rune::Anim::INSTANT)
            .text_shadow(
                0.0,
                0.0,
                self.style.size * 0.42,
                self.lit.alpha(0.58 * strength),
            )
            .a11y_hidden();
        let mut spans = Vec::with_capacity(2);
        if a > 0 {
            spans.push(Span::new(0, a).color(self.lit));
        }
        spans.push(Span::new(a, b).color(self.lit.alpha(0.0)));
        Some(
            el().w(self.width)
                .child(self.base(l).color(self.dim).spans(spans))
                .child(front),
        )
    }

    fn render(&self, s: &Lyra, l: &LyricLine, on: bool, bg: f32) -> El {
        if on
            && !s.reduce_motion
            && has_words(l)
            && let Some(pos) = s.lyric_fill_ms
            && let Some(swept) = self.sweep(l, pos)
        {
            return swept;
        }
        let base = self.base(l);
        if let Some(sp) = line_spans(s, l, on, self.lit, self.dim, bg) {
            return base.color(self.dim).spans(sp);
        }
        base.color(if on { self.lit } else { self.dim })
    }
}

// ── Drawer ───────────────────────────────────────────────────────────────────

pub fn drawer(s: &Lyra, w: f32, t: Theme) -> El {
    let Some(ly) = s.current_lyrics() else {
        return crate::ui::kit::empty_state(
            "no-lyrics",
            &icons::LYRICS,
            "No lyrics available",
            "Play a song with synced lyrics to follow along here.",
            t,
        );
    };
    let cur = s.lyric_line;
    let right = ends_right_opt(&ly.lines);
    let pos = s.progress.position_ms(s.clock);
    let mut c = col()
        .key("lyrics-compact")
        .w_full()
        .px(DRAWER_PAD_X)
        .pt(DRAWER_PAD_Y)
        .pb(DRAWER_PAD_Y + 16.0)
        .gap(DRAWER_GAP);
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, ly.synced) {
            let prev = &ly.lines[i - 1];
            let in_gap = pos >= prev.end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(breath_dots(
                &format!("g{i}"),
                DRAWER_DOT,
                in_gap,
                if in_gap { t.text } else { t.text3 },
                s.reduce_motion,
            ));
        }
        let on = cur == Some(i);
        if l.text.trim().is_empty() {
            c = c.child(breath_dots(
                &format!("l{i}"),
                DRAWER_DOT,
                on,
                if on { t.text } else { t.text3 },
                s.reduce_motion,
            ));
            continue;
        }
        if !ly.synced {
            c = c.child(
                text(l.text.as_str())
                    .key(format!("l{i}"))
                    .font(theme::LYRIC_DRAWER)
                    .color(t.text2)
                    .w(w)
                    .wrap()
                    .selectable(true),
            );
            continue;
        }
        let start = l.start_ms as f64;
        let dim = match s.lyric_transition() {
            Some((from, f)) if i == from && !on => t.text.mix(t.text3, f),
            Some((from, f)) if i == from + 1 && !on && !has_words(l) => t.text3.mix(t.text, f),
            _ => t.text3,
        };
        let end = right
            .as_deref()
            .and_then(|r| r.get(i).copied())
            .unwrap_or(false);
        let ink = Ink {
            lit: t.text,
            dim,
            style: theme::LYRIC_DRAWER,
            width: w,
            end,
        };
        let line = ink
            .render(s, l, on, BG_DRAWER)
            .key(format!("l{i}"))
            .label(l.text.as_str())
            .motion(theme::GLIDE)
            .hover_brightness(1.25)
            .role("button")
            .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
                s.lyric_hand.clear();
                s.seek_ms(start);
                s.follow_lyrics(tx);
            });
        c = c.child(line);
    }
    c
}

// ── Full screen ──────────────────────────────────────────────────────────────

/// The active lyric stays in focus above centre. Hand scrolling makes the
/// rest of the lyrics sharp again while the listener looks for a line.
pub fn big(s: &Lyra, w: f32, h: f32, reduced: bool) -> El {
    let Some(ly) = s.current_lyrics() else {
        return el().key("fs-lyrics").w(w).h(h).center().child(
            col()
                .gap(8.0)
                .items_center()
                .child(ic(&icons::LYRICS, 28.0, Color::WHITE.alpha(0.45)))
                .child(
                    text("No lyrics available")
                        .font(theme::H3)
                        .color(Color::WHITE.alpha(0.85)),
                )
                .child(
                    text("Lyrics will appear here when provided for this song.")
                        .font(theme::BODY)
                        .color(Color::WHITE.alpha(0.50)),
                ),
        );
    };
    let (style, big_gap, anchor_frac) = fs_metrics(w, h);
    let line_h = style.line_height;
    if !ly.synced {
        let mut c = col().key("lyric-col").w(w).gap(big_gap).py(h * 0.12);
        for (i, l) in ly.lines.iter().enumerate() {
            c = c.child(if l.text.trim().is_empty() {
                el().key(format!("L{i}")).h(line_h * 0.5)
            } else {
                text(l.text.as_str())
                    .key(format!("L{i}"))
                    .font(style)
                    .color(Color::WHITE.alpha(0.82))
                    .w(w)
                    .wrap()
                    .selectable(true)
            });
        }
        return el().key("fs-lyrics").w(w).h(h).clip_rounded(0.0).child(
            col()
                .w_full()
                .h_full()
                .min_h(0.0)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(48.0)
                .child(c),
        );
    }

    let cur = s.lyric_line;
    let heights = line_heights(ly, style, w, big_blank_h());
    let anchor = h * anchor_frac;
    let right = ends_right_opt(&ly.lines);
    let pos = s.progress.position_ms(s.clock);
    let mut c = col()
        .key("lyric-col")
        .w(w)
        .gap(big_gap)
        .pt(lead_pad(&heights, anchor))
        .pb((h - anchor).max(0.0));

    let lit = Color::WHITE;
    // Unsung words on the active line stay legible over bright artwork while giving
    // the word-by-word sweep clear contrast against full white.
    let dim = Color::WHITE.alpha(0.48);
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, true) {
            let prev = &ly.lines[i - 1];
            let in_gap = pos >= prev.end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(breath_dots(
                &format!("G{i}"),
                BIG_DOT,
                in_gap,
                Color::WHITE,
                reduced,
            ));
        }
        let on = cur == Some(i);
        let start = l.start_ms as f64;
        if l.text.trim().is_empty() {
            c = c.child(
                breath_dots(&format!("L{i}"), BIG_DOT, on, Color::WHITE, reduced).h(heights[i]),
            );
            continue;
        }
        let (opacity, blur) =
            moving_focus(s, i, reduced || s.lyric_hand.held(s.clock), has_words(l));
        let end = right
            .as_deref()
            .and_then(|r| r.get(i).copied())
            .unwrap_or(false);
        let ink = Ink {
            lit,
            dim: if on { dim } else { lit },
            style,
            width: w,
            end,
        };
        let line = ink
            .render(s, l, on, BG_BIG)
            .key(format!("L{i}"))
            .label(l.text.as_str())
            .opacity(opacity)
            .opacity_motion(rune::Anim::INSTANT)
            .blur(blur)
            .blur_motion(rune::Anim::INSTANT)
            .hover_brightness(1.12)
            .role("button")
            .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
                s.lyric_hand.clear();
                s.seek_ms(start);
                s.follow_lyrics(tx);
            });
        c = c.child(line);
    }
    let hand = s.lyric_hand.clone();
    col()
        .key(FS_SCROLL)
        .w(w)
        .h(h)
        .min_h(0.0)
        .clip_rounded(0.0)
        .mask_fade_y(0.22, 0.24)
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

/// Instrumental break indicator: three subtle breathing dots.
fn breath_dots(key: &str, size: f32, lit: bool, color: Color, reduced: bool) -> El {
    let mut r = row()
        .key(key)
        .gap(size * 0.75)
        .h(size * 2.2)
        .center_y()
        .label("Instrumental");
    for i in 0..3 {
        let mut d = el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(color.alpha(if lit { 0.95 } else { 0.35 }));
        if lit && !reduced {
            d = d.looping(LoopSpec::sequence(
                Sequence::new(&BREATH).repeating().delay(0.28 * i as f64),
            ));
        }
        r = r.child(d);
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
        // The word being sung is lit at its start and dim at its end.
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
        let lit = Color::WHITE;
        let dim = lit.alpha(0.4);
        let mid = word_spans(&l, 500.0, lit, dim, BG_BIG);
        assert_eq!(mid[0].end, 3);
        assert_eq!(mid[0].color, Some(dim.mix(lit, 0.5)));
        assert_eq!(mid.last().unwrap().end as usize, l.text.len());
        let late = word_spans(&l, 850.0, lit, dim, BG_BIG);
        assert_ne!(late[0].color, Some(lit));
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
        let y = centered_scroll(&tops, &heights, 1);
        assert!((y - (tops[1] + 15.0 - 10.0)).abs() < 0.01);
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
        let mut lines = Vec::new();
        for i in 0..80 {
            let mut l = line();
            l.text = format!("line {i} holds a few words of a verse");
            l.start_ms = i * 1000;
            lines.push(l);
        }
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let style = theme::LYRIC;
        let cold = std::time::Instant::now();
        let first = line_heights(&ly, style, 420.0, 24.0);
        let cold = cold.elapsed();
        let warm = std::time::Instant::now();
        for _ in 0..30 {
            assert_eq!(line_heights(&ly, style, 420.0, 24.0), first);
        }
        let warm = warm.elapsed();
        eprintln!(
            "lyric heights: cold {}µs, 30 cached {}µs",
            cold.as_micros(),
            warm.as_micros()
        );
        assert!(
            warm < cold || warm.as_millis() < 40,
            "cached measures took {warm:?}, first pass {cold:?}"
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
            "fullscreen lyrics viewport has no vertical scroll range: {max:?}"
        );
        assert!(
            !rt.state.lyric_hand.held(0.016),
            "initial layout should not count as a hand scroll"
        );
        // Wheel over the right-hand lyrics panel (x=900, y=400).
        rt.wheel_event(WheelEvent::new(0.0, -180.0).at(900.0, 400.0));
        for _ in 0..20 {
            rt.frame(0.016);
        }
        let off1 = rt.scroll_offset_f64(FS_SCROLL);
        assert!(
            off1.map(|o| o.1).unwrap_or(0.0) > 20.0,
            "wheel did not scroll fullscreen lyrics: off0={off0:?} off1={off1:?}"
        );
        assert!(
            rt.state.lyric_hand.held(0.35),
            "wheel scroll should hold auto-follow"
        );
    }
}
