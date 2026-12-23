//! What a crossfade or AutoMix overlap looks like. Over its whole length the incoming cover passes across the
//! outgoing one behind a soft edge, on every surface that shows the cover. The title changes
//! halfway, where the incoming song takes over the transport. Until an AutoMix overlap ends, "Mixing"
//! stands in for the audio quality in full screen, and for the line under the title in the player
//! bar and the MiniPlayer.

use std::f32::consts::FRAC_PI_2;

use rune::tok::TextStyle;
use rune::{Color, El, LoopSpec, col, el, row};

use crate::app::Lyra;
use crate::automix::Mix;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, pin_fill};

/// Width of the soft edge, as a fraction of the cover.
const EDGE: f32 = 0.7;
/// Smoothstep across the soft edge, so neither side of it shows a line.
const EDGE_STOPS: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.15, 0.06),
    (0.33, 0.25),
    (0.5, 0.5),
    (0.67, 0.75),
    (0.85, 0.94),
    (1.0, 1.0),
];
/// How long text takes to fade, and the pause before the next text fades in. In seconds, so the
/// handover has the same pace in a three-second overlap and a ten-second one.
const TEXT_FADE: f64 = 0.4;
const TEXT_REST: f64 = 0.08;

/// The light that passes over "Mixing", as brightness across a band as wide as the word.
const LIGHT: [(f32, f32); 5] = [(0.0, 0.0), (0.25, 0.5), (0.5, 1.0), (0.75, 0.5), (1.0, 0.0)];
/// One pass of the light, in seconds.
const LIGHT_SECS: f64 = 1.8;

/// The playing song's cover, with the incoming one passing over it during an overlap.
pub fn cover(s: &Lyra, w: f32, h: f32, radius: f32, bordered: bool, t: Theme) -> El {
    let now = s.now.as_ref().and_then(|tr| tr.artwork.as_ref());
    let Some(mix) = s.mix.as_ref().filter(|m| m.from.artwork != m.to.artwork) else {
        return kit::artwork_surface(s, now, w, h, radius, bordered, t);
    };
    let incoming = kit::artwork_surface(s, mix.to.artwork.as_ref(), w, h, 0.0, false, t);
    let layer = if t.reduced_motion {
        mix.fade(incoming.absolute(0.0, 0.0), 0.0, 1.0, s.clock)
    } else {
        // The mask travels from the trailing side while the cover inside it stays put.
        let end = -w * EDGE;
        let edge = EDGE / (1.0 + EDGE);
        let mask = el()
            .absolute(0.0, 0.0)
            .size(w * (1.0 + EDGE), h)
            .mask_linear(FRAC_PI_2, EDGE_STOPS.map(|(at, a)| (at * edge, a)));
        mix.slide_x(mask, w, end, s.clock).child(mix.slide_x(
            incoming.absolute(0.0, 0.0),
            -w,
            -end,
            s.clock,
        ))
    };
    let base = kit::artwork_surface(s, mix.from.artwork.as_ref(), w, h, radius, false, t)
        .child(layer.key("mix-cover").a11y_hidden());
    if bordered {
        base.child(kit::artwork_border(radius, t))
    } else {
        base
    }
}

/// Fades a layer in over the whole overlap.
pub fn arrive(s: &Lyra, layer: El) -> El {
    match s.mix.as_ref() {
        Some(mix) => mix.fade(layer, 0.0, 1.0, s.clock),
        None => layer,
    }
}

/// Fades text about the playing song out before the overlap's midpoint and the next song's in
/// after it.
pub fn handover(s: &Lyra, text: El) -> El {
    let Some(mix) = s.mix.as_ref() else {
        return text;
    };
    let (fade, rest) = text_pace(mix);
    let (at_start, at_end) = if mix.handed_over {
        line(0.5 + rest, 0.5 + rest + fade)
    } else {
        line(0.5 - rest, 0.5 - rest - fade)
    };
    mix.fade(text, at_start, at_end, s.clock)
}

/// The line under the title. Reads "Mixing" while AutoMix blends, in the same box. In a crossfade
/// it changes with the title.
pub fn subtitle(s: &Lyra, sub: El, font: TextStyle, color: Color) -> El {
    let line_box = col().w_full().min_w(0.0);
    let Some(mix) = s.mix.as_ref() else {
        return line_box.child(sub);
    };
    if !mix.automix {
        return line_box.child(handover(s, sub));
    }
    line_box
        .child(make_way(s, mix, sub))
        .child(notice(s, mix, font, color).pin(Some(0.0), Some(0.0), Some(0.0), None))
}

/// The audio quality in full screen. Reads "Mixing" while AutoMix blends, in the same place.
pub fn quality(s: &Lyra, badge: Option<El>, font: TextStyle) -> El {
    let slot = pin_fill(row()).center();
    let Some(mix) = s.mix.as_ref().filter(|m| m.automix) else {
        return slot.child_opt(badge);
    };
    let notice = notice(s, mix, font, Color::WHITE.alpha(0.92));
    slot.child_opt(badge.map(|badge| make_way(s, mix, badge)))
        .child(pin_fill(row()).center().inert().child(notice))
}

/// Fades what "Mixing" stands in for out as the overlap starts and back in as it ends. It cannot
/// be clicked while it is out of sight.
fn make_way(s: &Lyra, mix: &Mix, e: El) -> El {
    let (fade, _) = text_pace(mix);
    let (at_start, at_end) = if mix.handed_over {
        line(1.0 - fade, 1.0)
    } else {
        line(fade, 0.0)
    };
    mix.fade(e.inert(), at_start, at_end, s.clock)
}

/// "Mixing" on the MiniPlayer's bare cover, which shows no text of its own.
pub fn cover_notice(s: &Lyra) -> Option<El> {
    let mix = s.mix.as_ref().filter(|m| m.automix)?;
    Some(
        el().key("mix-caption")
            .pin(Some(0.0), None, Some(0.0), Some(0.0))
            .h(64.0)
            .inert()
            .linear_gradient(
                0.0,
                [
                    (0.0, Color::BLACK.alpha(0.50)),
                    (1.0, Color::BLACK.alpha(0.0)),
                ],
            )
            .child(
                notice(s, mix, theme::SMALL_STRONG, Color::WHITE.alpha(0.92)).pin(
                    Some(14.0),
                    None,
                    Some(14.0),
                    Some(12.0),
                ),
            ),
    )
}

/// Fades in as the overlap starts and out as it ends.
fn notice(s: &Lyra, mix: &Mix, font: TextStyle, color: Color) -> El {
    let (fade, _) = text_pace(mix);
    let (in_start, in_end) = line(fade, 2.0 * fade);
    let (out_start, out_end) = line(1.0 - fade, 1.0 - 2.0 * fade);
    let label = mix.fade(
        mixing(font, color, mix.playing() && !s.reduce_motion),
        out_start,
        out_end,
        s.clock,
    );
    mix.fade(row().key("mix-notice"), in_start, in_end, s.clock)
        .child(label)
}

/// "Mixing", with a soft light that keeps passing over the letters while `moving`.
fn mixing(font: TextStyle, color: Color, moving: bool) -> El {
    const TEXT: &str = "Mixing";
    if !moving {
        return kit::label(TEXT, font, color);
    }
    let pass = |from: f32| LoopSpec::slide(LIGHT_SECS, [from, 0.0], [-from, 0.0]);
    // The light's shape travels while the bright letters inside it stay put.
    let light = pin_fill(el())
        .mask_linear(FRAC_PI_2, LIGHT)
        .looping(pass(-1.0))
        .child(
            pin_fill(el())
                .looping(pass(1.0))
                .child(kit::label(TEXT, font, color)),
        );
    el().child(kit::label(TEXT, font, color.alpha(color.a * 0.42)))
        .child(light.a11y_hidden())
}

/// The fade and rest as fractions of this overlap.
fn text_pace(mix: &Mix) -> (f32, f32) {
    let len = mix.length_secs();
    (
        (TEXT_FADE / len).min(0.2) as f32,
        (TEXT_REST / len).min(0.04) as f32,
    )
}

/// Opacity at the start and end of the overlap of the line that is 0 at progress `clear` and 1 at
/// `solid`. Outside that span the renderer's clamp holds it.
fn line(clear: f32, solid: f32) -> (f32, f32) {
    let slope = 1.0 / (solid - clear);
    (-clear * slope, (1.0 - clear) * slope)
}
