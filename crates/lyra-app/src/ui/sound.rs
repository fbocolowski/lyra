//! Audio output device picker (playbar popover + Settings), Settings → Playback card,
//! and the compact Tahoe-style 10-band Equalizer sheet.

use std::borrow::Cow;

use lyra_core::{
    AudioOutputDevice, EQ_BAND_LABELS, EqualizerPreset, MAX_CROSSFADE_SECS, MIN_CROSSFADE_SECS,
    OutputKind, QualityPref, StreamQuality, TransitionMode,
};
use rune::{Align, Color, Cursor, Drag, El, Phase, ScrollSpec, Side, Tx, col, el, row};

use crate::app::{Load, Lyra};
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt, flex_col, ic, icon_btn, secondary_btn, toggle_btn};
use crate::ui::settings::{card_head, settings_card, switch};

pub fn output_button(s: &Lyra, t: Theme) -> El {
    toggle_btn(
        "output-toggle",
        &icons::AIRPLAY,
        15.5,
        s.output_picker_open,
        "Audio output",
        t,
    )
    .on_press(|s: &mut Lyra| s.toggle_output_picker())
}

fn kind_icon(kind: OutputKind) -> &'static rune::Icon {
    match kind {
        OutputKind::Speaker => &icons::SPEAKER,
        OutputKind::Headphones => &icons::HEADPHONES,
        OutputKind::Display => &icons::DISPLAY,
        OutputKind::Usb => &icons::DAC,
        OutputKind::Bluetooth => &icons::BLUETOOTH,
    }
}

fn device_row(key: String, dev: &AudioOutputDevice, on_glass: bool, t: Theme) -> El {
    let id = if dev.system_default {
        String::new()
    } else {
        dev.id.clone()
    };
    let active = dev.active;
    let (badge, glyph) = if active {
        (t.accent, Color::WHITE)
    } else {
        (t.control, t.text2)
    };
    let names = flex_col()
        .gap(1.0)
        .child(kit::label_trunc(
            dev.name.as_str(),
            if active {
                theme::BODY_STRONG
            } else {
                theme::BODY
            },
            t.text,
        ))
        .child_opt(
            dev.system_default
                .then(|| kit::label_trunc("System default", theme::SMALL, t.text3)),
        );
    let label: Cow<'_, str> = if dev.system_default {
        Cow::Owned(format!("{}, System default", dev.name))
    } else {
        Cow::Borrowed(dev.name.as_str())
    };
    let item = row()
        .key(key)
        .w_full()
        .min_h(42.0)
        .px(8.0)
        .py(5.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .role(if on_glass { "menuitemradio" } else { "radio" })
        .label(label.as_ref())
        .checked(active)
        .focusable(true)
        .hover(if on_glass { t.glass.hover } else { t.hover })
        .press(t.press)
        .on_press(move |s: &mut Lyra| s.select_output_device(id.clone()))
        .child(
            el().size(28.0, 28.0)
                .radius(14.0)
                .fill(badge)
                .center()
                .child(ic(kind_icon(dev.kind), 15.0, glyph)),
        )
        .child(names);
    if active {
        item.fill(if on_glass { t.glass.sel } else { t.hover })
    } else {
        item
    }
}

pub fn output_popover(s: &Lyra, t: Theme) -> El {
    let mut body = col()
        .key("output-popover-body")
        .w(300.0)
        .px(6.0)
        .py(8.0)
        .gap(2.0)
        .child(el().w_full().px(10.0).pb(4.0).child(kit::label(
            "Audio Output",
            theme::SMALL_STRONG,
            t.text2,
        )));
    match &s.output_devices {
        Load::Ready(devices) if !devices.is_empty() => {
            let mut list = col()
                .key("output-dev-scroll")
                .w_full()
                .max_h(280.0)
                .gap(2.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(12.0);
            for (idx, dev) in devices.iter().enumerate() {
                list = list.child(device_row(format!("out-dev-{idx}"), dev, true, t));
            }
            body = body.child(list);
        }
        Load::Ready(_) => {
            body = body.child(el().px(10.0).py(10.0).child(kit::label(
                "No audio outputs found.",
                theme::SMALL,
                t.text3,
            )))
        }
        Load::Failed(msg) => {
            body = body.child(el().px(10.0).py(8.0).child(kit::label_wrap(
                msg.as_str(),
                theme::SMALL,
                t.red,
            )))
        }
        Load::Idle | Load::Loading => {
            body = body.child(el().px(10.0).py(10.0).child(kit::label(
                "Looking for audio outputs…",
                theme::SMALL,
                t.text3,
            )))
        }
    }
    let (eq_val, eq_color) = if s.equalizer.enabled {
        (s.equalizer.preset.label(), t.accent_text)
    } else {
        ("Off", t.text3)
    };
    body = body
        .child_opt(s.output_error.as_deref().map(|err| {
            el().px(10.0)
                .pt(4.0)
                .child(kit::label_wrap(err, theme::SMALL, t.red))
        }))
        .child(kit::padded_divider(8.0, 4.0, t.sep_subtle, t))
        .child(
            row()
                .key("out-open-eq")
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(10.0)
                .center_y()
                .radius(7.0)
                .role("menuitem")
                .label("Equalizer")
                .focusable(true)
                .hover(t.glass.hover)
                .press(t.press)
                .on_press(|s: &mut Lyra| s.open_equalizer())
                .child(
                    el().size(28.0, 16.0)
                        .center()
                        .child(ic(&icons::SLIDERS, 14.0, t.text2)),
                )
                .child(kit::label("Equalizer…", theme::BODY, t.text).grow(1.0))
                .child(kit::label(eq_val, theme::SMALL, eq_color)),
        );
    kit::anchored_popover(
        body,
        "output-popover",
        None,
        14.0,
        "output-toggle".to_string(),
        Side::Top,
        Align::End,
        10.0,
        Some((0.06, 0.95)),
        t,
        Lyra::close_output_picker,
    )
}

fn quality_tier_label(q: &StreamQuality) -> Cow<'static, str> {
    if q.is_lossless() {
        if q.sample_rate.is_some_and(|r| r > 48_000) {
            Cow::Borrowed("Hi-Res Lossless")
        } else {
            Cow::Borrowed("Lossless")
        }
    } else if q.is_atmos() {
        Cow::Borrowed("Dolby Atmos")
    } else if q.codec.eq_ignore_ascii_case("aac") {
        Cow::Borrowed("High Quality")
    } else if q.codec.is_empty() {
        Cow::Borrowed("Audio Quality")
    } else {
        Cow::Owned(q.codec.to_ascii_uppercase())
    }
}

fn quality_codec_label(q: &StreamQuality) -> Cow<'static, str> {
    if q.is_lossless() {
        Cow::Borrowed("ALAC (Apple Lossless)")
    } else if q.is_atmos() {
        Cow::Borrowed("Dolby Digital Plus JOC")
    } else if q.codec.eq_ignore_ascii_case("aac") {
        Cow::Borrowed("AAC")
    } else if q.codec.is_empty() {
        Cow::Borrowed("Unknown")
    } else {
        Cow::Owned(q.codec.to_ascii_uppercase())
    }
}

fn quality_pref_short(pref: QualityPref, atmos: bool, q: &StreamQuality) -> &'static str {
    if atmos && q.is_atmos() {
        return "Atmos";
    }
    match pref {
        QualityPref::HiResLossless => "Hi-Res",
        QualityPref::Lossless => "Lossless",
        QualityPref::High => "High",
    }
}

fn quality_spec_row(key: &str, name: &str, value: impl rune::IntoTextStr, t: Theme) -> El {
    row()
        .key(key)
        .w_full()
        .gap(12.0)
        .center_y()
        .child(kit::label(name, theme::SMALL, t.text3).grow(1.0))
        .child(
            kit::label(value, theme::NUM, t.text)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

/// Apple Music-style stream quality popover anchored to the ALAC/Atmos/AAC badge.
pub fn quality_popover(s: &Lyra, t: Theme) -> El {
    let Some(q) = s.quality.as_ref() else {
        return el().key("quality-popover-empty");
    };
    let tier = quality_tier_label(q);
    let summary = kit::format_stream_quality(q);
    let (badge_icon, accented) = if q.is_lossless() {
        (&icons::WAVE, true)
    } else if q.is_atmos() {
        (&icons::DOLBY, true)
    } else {
        (&icons::NOTE, false)
    };
    let badge = el()
        .size(32.0, 32.0)
        .radius(8.0)
        .continuous_corners()
        .fill(if accented {
            t.accent.alpha(if t.dark { 0.16 } else { 0.11 })
        } else {
            t.control
        })
        .border(
            t.hair,
            if accented {
                t.accent.alpha(if t.dark { 0.28 } else { 0.20 })
            } else {
                t.sep_subtle
            },
        )
        .center()
        .child(ic(
            badge_icon,
            15.0,
            if accented { t.accent_text } else { t.text2 },
        ));

    let header = row()
        .key("quality-popover-head")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(10.0)
        .center_y()
        .child(badge)
        .child(
            flex_col()
                .gap(1.0)
                .child(kit::label_trunc(tier.as_ref(), theme::BODY_STRONG, t.text))
                .child(kit::label_trunc(summary.as_str(), theme::SMALL, t.text2)),
        );

    let active_output = s
        .output_devices
        .ready()
        .and_then(|devs| devs.iter().find(|d| d.active))
        .map(|d| d.name.as_str());

    let specs = col()
        .key("quality-popover-specs")
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(5.0)
        .radius(9.0)
        .continuous_corners()
        .fill(if t.dark {
            Color::WHITE.alpha(0.05)
        } else {
            Color::BLACK.alpha(0.035)
        })
        .border(t.hair, t.sep_subtle)
        .child(quality_spec_row(
            "qp-codec",
            "Codec",
            quality_codec_label(q).as_ref(),
            t,
        ))
        .child_opt(
            q.bit_depth
                .map(|b| quality_spec_row("qp-depth", "Bit Depth", format!("{b}-bit"), t)),
        )
        .child_opt(
            q.sample_rate
                .map(|r| quality_spec_row("qp-rate", "Sample Rate", kit::format_khz(r), t)),
        )
        .child_opt(
            q.bitrate_kbps
                .map(|k| quality_spec_row("qp-bitrate", "Bitrate", format!("{k} kbps"), t)),
        )
        .child_opt(
            q.channels_label()
                .map(|ch| quality_spec_row("qp-channels", "Channels", ch, t)),
        )
        .child_opt(active_output.map(|name| quality_spec_row("qp-output", "Output", name, t)));

    let pref_val = quality_pref_short(s.pref, s.dolby_atmos, q);
    let body = col()
        .key("quality-popover-body")
        .w(284.0)
        .px(6.0)
        .py(8.0)
        .gap(4.0)
        .child(header)
        .child(el().w_full().px(6.0).py(2.0).child(specs))
        .child(kit::padded_divider(8.0, 4.0, t.sep_subtle, t))
        .child(
            row()
                .key("quality-open-settings")
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(10.0)
                .center_y()
                .radius(7.0)
                .role("menuitem")
                .label("Audio Quality Settings")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover(t.glass.hover)
                .press(t.press)
                .on_press(|s: &mut Lyra| s.open_audio_quality_settings())
                .child(
                    el().size(20.0, 16.0)
                        .center()
                        .child(ic(&icons::SETTINGS, 14.0, t.text2)),
                )
                .child(kit::label("Audio Quality…", theme::BODY, t.text).grow(1.0))
                .child(kit::label(pref_val, theme::SMALL, t.text3)),
        );

    let (anchor, side, align, gap) = if s.fullscreen {
        ("fs-quality".to_string(), Side::Bottom, Align::Start, 8.0)
    } else {
        ("bar-quality".to_string(), Side::Top, Align::Center, 10.0)
    };

    kit::anchored_popover(
        body,
        "quality-popover",
        Some("Audio quality"),
        14.0,
        anchor,
        side,
        align,
        gap,
        Some((0.06, 0.95)),
        t,
        Lyra::close_quality_popover,
    )
}

fn toggle_eq(s: &mut Lyra) {
    s.set_equalizer_enabled(!s.equalizer.enabled);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransitionChoice {
    Gapless,
    Crossfade,
    AutoMix,
}

fn transition_segmented(s: &Lyra, t: Theme) -> El {
    const OPTIONS: [(TransitionChoice, &str); 3] = [
        (TransitionChoice::Gapless, "Gapless"),
        (TransitionChoice::Crossfade, "Crossfade"),
        (TransitionChoice::AutoMix, "AutoMix"),
    ];
    let active = match s.transition_mode {
        TransitionMode::Gapless => TransitionChoice::Gapless,
        TransitionMode::Crossfade { .. } => TransitionChoice::Crossfade,
        TransitionMode::AutoMix => TransitionChoice::AutoMix,
    };
    let (width, seg_h, pad) = (252.0, 32.0, 2.0);
    let each = (width - pad * 2.0) / 3.0;
    let idx = OPTIONS.iter().position(|(c, _)| *c == active).unwrap_or(0);
    let mut segs = row().key("transition-mode-segs");
    for (i, (choice, lbl)) in OPTIONS.into_iter().enumerate() {
        let on = i == idx;
        segs = segs.child(
            el().key(format!("transition-mode-{lbl}"))
                .size(each, seg_h - pad * 2.0)
                .center()
                .radius(6.0)
                .hover(if on { Color::TRANSPARENT } else { t.hover })
                .role("segment")
                .label(lbl)
                .checked(on)
                .focusable(true)
                .on_press(move |s: &mut Lyra| {
                    let mode = match choice {
                        TransitionChoice::Gapless => TransitionMode::Gapless,
                        TransitionChoice::Crossfade => {
                            TransitionMode::crossfade(s.crossfade_secs, s.crossfade_preserve_albums)
                        }
                        TransitionChoice::AutoMix => TransitionMode::AutoMix,
                    };
                    s.set_transition_mode(mode);
                })
                .child(kit::label(
                    lbl,
                    if on {
                        theme::SMALL_STRONG
                    } else {
                        theme::SMALL
                    },
                    if on { t.text } else { t.text2 },
                )),
        );
    }
    el().key("transition-mode-segmented")
        .role("segmented")
        .size(width, seg_h)
        .padding(pad)
        .radius(8.0)
        .fill(t.surface_alt)
        .border(1.0, t.sep)
        .motion(theme::SNAP)
        .child(
            el().key("transition-mode-indicator")
                .size(each, seg_h - pad * 2.0)
                .absolute(pad + idx as f32 * each, pad)
                .radius(6.0)
                .fill(t.seg_active)
                .shadow(0.5, 2.0, t.shadow_soft)
                .motion(theme::SNAP)
                .a11y_hidden(),
        )
        .child(segs)
}

fn crossfade_slider(secs: f32, t: Theme) -> El {
    let span = MAX_CROSSFADE_SECS - MIN_CROSSFADE_SECS;
    let clamped = TransitionMode::clamp_crossfade_secs(secs);
    let frac = ((clamped - MIN_CROSSFADE_SECS) / span).clamp(0.0, 1.0);
    let (w, thumb): (f32, f32) = (172.0, 14.0);
    let thumb_x = ((w - thumb) * frac).clamp(0.0, w - thumb);
    let value_lbl = if (clamped.fract()).abs() < 0.05 {
        format!("{clamped:.0} s")
    } else {
        format!("{clamped:.1} s")
    };
    row()
        .key("crossfade-length-row")
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(
            flex_col()
                .gap(1.0)
                .child(kit::label("Crossfade length", theme::BODY, t.text))
                .child(kit::label(
                    "Overlap duration between tracks (1–12 s).",
                    theme::SMALL,
                    t.text3,
                )),
        )
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(kit::label("1 s", theme::NUM_TINY, t.text3))
                .child(
                    el().key("crossfade-length-slider")
                        .size(w, 22.0)
                        .center_y()
                        .role("slider")
                        .label("Crossfade length")
                        .range_value(
                            f64::from(clamped),
                            f64::from(MIN_CROSSFADE_SECS),
                            f64::from(MAX_CROSSFADE_SECS),
                        )
                        .focusable(true)
                        .on_step(|s: &mut Lyra, delta: i32, _tx: &mut Tx| {
                            let next =
                                ((s.crossfade_secs + delta as f32 * 0.5) * 2.0).round() / 2.0;
                            s.set_crossfade_secs(next);
                        })
                        .on_step_limit(|s: &mut Lyra, max: bool, _tx: &mut Tx| {
                            s.set_crossfade_secs(if max {
                                MAX_CROSSFADE_SECS
                            } else {
                                MIN_CROSSFADE_SECS
                            });
                        })
                        .on_drag(move |s: &mut Lyra, d: &mut Drag, _tx: &mut Tx| {
                            let f = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
                            let raw = MIN_CROSSFADE_SECS + f * span;
                            let snapped = (raw * 2.0).round() / 2.0;
                            if d.phase == Phase::Up {
                                s.set_crossfade_secs(snapped);
                            } else {
                                s.set_crossfade_secs_preview(snapped);
                            }
                        })
                        .child(
                            el().size(w, 4.0)
                                .radius(2.0)
                                .fill(t.track)
                                .a11y_hidden()
                                .child(el().size(w * frac, 4.0).radius(2.0).fill(t.accent)),
                        )
                        .child(
                            el().absolute(thumb_x, (22.0 - thumb) / 2.0)
                                .size(thumb, thumb)
                                .radius(thumb / 2.0)
                                .fill(if t.dark {
                                    Color::srgb(0xE5E5EA)
                                } else {
                                    Color::WHITE
                                })
                                .border(0.75, Color::BLACK.alpha(if t.dark { 0.25 } else { 0.20 }))
                                .shadow(1.0, 2.5, Color::BLACK.alpha(0.24))
                                .a11y_hidden(),
                        ),
                )
                .child(kit::label("12 s", theme::NUM_TINY, t.text3))
                .child(
                    el().w(38.0)
                        .items_end()
                        .child(kit::label(value_lbl, theme::NUM, t.text2)),
                ),
        )
}

fn transitions_section(s: &Lyra, t: Theme) -> El {
    let is_automix = matches!(s.transition_mode, TransitionMode::AutoMix);
    let subtitle = match s.transition_mode {
        TransitionMode::Gapless => "No gap between tracks.",
        TransitionMode::Crossfade { .. } => "Smooth equal-power blend between consecutive songs.",
        TransitionMode::AutoMix => {
            "Picks a transition point and blends the bass. Results vary by song."
        }
    };
    let title_el = if is_automix {
        row()
            .gap(6.0)
            .center_y()
            .flex_wrap()
            .child(kit::label("Playback transitions", theme::BODY, t.text))
            .child(kit::beta_badge("automix-beta", t))
    } else {
        kit::label("Playback transitions", theme::BODY, t.text)
    };
    let mut section = col().key("settings-transitions").w_full().gap(10.0).child(
        row()
            .w_full()
            .flex_wrap()
            .center_y()
            .gap(12.0)
            .child(flex_col().gap(2.0).child(title_el).child(kit::label_wrap(
                subtitle,
                theme::SMALL,
                t.text3,
            )))
            .child(transition_segmented(s, t)),
    );
    match s.transition_mode {
        TransitionMode::Gapless => {}
        TransitionMode::Crossfade {
            secs,
            preserve_albums,
        } => {
            section = section.child(
                col()
                    .key("settings-crossfade-details")
                    .w_full()
                    .px(14.0)
                    .py(12.0)
                    .gap(10.0)
                    .radius(10.0)
                    .fill(t.surface_alt)
                    .border(1.0, t.sep_subtle)
                    .child(crossfade_slider(secs, t))
                    .child(kit::divider_subtle(t))
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(12.0)
                            .child(
                                flex_col()
                                    .gap(1.0)
                                    .child(kit::label(
                                        "Keep album transitions gapless",
                                        theme::BODY,
                                        t.text,
                                    ))
                                    .child(kit::label_wrap(
                                        "Skip crossfading between sequential tracks from the same album.",
                                        theme::SMALL,
                                        t.text3,
                                    )),
                            )
                            .child(
                                switch(
                                    "transition-preserve-albums",
                                    "Keep album transitions gapless",
                                    preserve_albums,
                                    t,
                                )
                                .on_press(|s: &mut Lyra| s.toggle_crossfade_preserve_albums()),
                            ),
                    ),
            );
        }
        TransitionMode::AutoMix => {
            section = section.child(
                el().key("settings-automix-note")
                    .w_full()
                    .px(14.0)
                    .py(11.0)
                    .radius(10.0)
                    .fill(t.surface_alt)
                    .border(1.0, t.sep_subtle)
                    .child(kit::label_wrap(
                        "Picks a transition point and blends the bass over 3–10 s, falling back to a smooth crossfade when tracks diverge. Results vary by song.",
                        theme::SMALL,
                        t.text3,
                    )),
            );
        }
    }
    section
}

fn loudness_target_segmented(target_lufs: f32, t: Theme) -> El {
    const OPTIONS: [(f32, &str, &str); 3] = [
        (-18.0, "-18 LUFS", "loudness-target-18"),
        (-16.0, "-16 LUFS", "loudness-target-16"),
        (-14.0, "-14 LUFS", "loudness-target-14"),
    ];
    let idx = OPTIONS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (a.0 - target_lufs)
                .abs()
                .total_cmp(&(b.0 - target_lufs).abs())
        })
        .map_or(1, |(i, _)| i);
    let (width, seg_h, pad) = (252.0, 32.0, 2.0);
    let each = (width - pad * 2.0) / 3.0;
    let mut segs = row().key("loudness-target-segs");
    for (i, (lufs, lbl, key)) in OPTIONS.into_iter().enumerate() {
        let on = i == idx;
        segs = segs.child(
            el().key(key)
                .size(each, seg_h - pad * 2.0)
                .center()
                .radius(6.0)
                .hover(if on { Color::TRANSPARENT } else { t.hover })
                .role("segment")
                .label(lbl)
                .checked(on)
                .focusable(true)
                .on_step(|s: &mut Lyra, delta: i32, _tx: &mut Tx| {
                    let presets = [-18.0_f32, -16.0, -14.0];
                    let cur = presets
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| {
                            (**a - s.loudness_norm.target_lufs)
                                .abs()
                                .total_cmp(&(**b - s.loudness_norm.target_lufs).abs())
                        })
                        .map_or(1, |(p, _)| p) as i32;
                    let next = (cur + delta.signum()).clamp(0, 2) as usize;
                    s.set_loudness_target_lufs(presets[next]);
                })
                .on_step_limit(|s: &mut Lyra, max: bool, _tx: &mut Tx| {
                    s.set_loudness_target_lufs(if max { -14.0 } else { -18.0 });
                })
                .on_press(move |s: &mut Lyra| s.set_loudness_target_lufs(lufs))
                .child(kit::label(
                    lbl,
                    if on {
                        theme::SMALL_STRONG
                    } else {
                        theme::SMALL
                    },
                    if on { t.text } else { t.text2 },
                )),
        );
    }
    el().key("loudness-target-segmented")
        .role("segmented")
        .size(width, seg_h)
        .padding(pad)
        .radius(8.0)
        .fill(t.surface_alt)
        .border(1.0, t.sep)
        .motion(theme::SNAP)
        .child(
            el().key("loudness-target-indicator")
                .size(each, seg_h - pad * 2.0)
                .absolute(pad + idx as f32 * each, pad)
                .radius(6.0)
                .fill(t.seg_active)
                .shadow(0.5, 2.0, t.shadow_soft)
                .motion(theme::SNAP)
                .a11y_hidden(),
        )
        .child(segs)
}

fn loudness_section(s: &Lyra, t: Theme) -> El {
    let ln = s.loudness_norm;
    let sub: Cow<'_, str> = if ln.enabled {
        Cow::Owned(format!("On · Target {:.0} LUFS", ln.target_lufs))
    } else {
        Cow::Borrowed("Adjusts playback loudness so songs play at a consistent volume.")
    };
    let mut section = col().key("settings-loudness").w_full().gap(10.0).child(
        row()
            .w_full()
            .center_y()
            .gap(12.0)
            .child(
                flex_col()
                    .gap(2.0)
                    .child(kit::label("Sound Check", theme::BODY, t.text))
                    .child(kit::label_wrap(
                        sub.as_ref(),
                        theme::SMALL,
                        if ln.enabled { t.accent_text } else { t.text3 },
                    )),
            )
            .child(
                switch("settings-loudness-switch", "Sound Check", ln.enabled, t)
                    .on_press(Lyra::toggle_loudness_norm),
            ),
    );
    if ln.enabled {
        let preset_note = if (ln.target_lufs - (-14.0)).abs() < 0.5 {
            "Streaming (-14 LUFS) — slightly louder playback suited for noisy environments."
        } else if (ln.target_lufs - (-18.0)).abs() < 0.5 {
            "Quiet (-18 LUFS) — preserves extra dynamic headroom for relaxed listening."
        } else {
            "Apple Music (-16 LUFS) — balanced loudness matching Apple Sound Check."
        };
        section = section.child(
            col()
                .key("settings-loudness-details")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(10.0)
                .radius(10.0)
                .fill(t.surface_alt)
                .border(1.0, t.sep_subtle)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .center_y()
                        .gap(10.0)
                        .child(
                            flex_col()
                                .gap(1.0)
                                .child(kit::label("Target loudness", theme::BODY, t.text))
                                .child(kit::label(
                                    "Quiet (-18) · Apple Music (-16) · Streaming (-14)",
                                    theme::SMALL,
                                    t.text3,
                                )),
                        )
                        .child(loudness_target_segmented(ln.target_lufs, t)),
                )
                .child(kit::label_wrap(preset_note, theme::SMALL, t.text3)),
        );
    }
    section
}

fn sing_along_slider(level: f32, t: Theme) -> El {
    let clamped = level.clamp(0.0, 1.0);
    let pct = (clamped * 100.0).round() as u32;
    let (w, thumb): (f32, f32) = (172.0, 14.0);
    let thumb_x = ((w - thumb) * clamped).clamp(0.0, w - thumb);
    row()
        .key("sing-along-level-row")
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(
            flex_col()
                .gap(1.0)
                .child(kit::label("Vocal level", theme::BODY, t.text))
                .child(kit::label(
                    "0% maximum reduction · 100% full vocals",
                    theme::SMALL,
                    t.text3,
                )),
        )
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(kit::label("0%", theme::NUM_TINY, t.text3))
                .child(
                    el().key("settings-sing-along-slider")
                        .size(w, 22.0)
                        .center_y()
                        .role("slider")
                        .label("Vocal level")
                        .range_value(f64::from(pct), 0.0, 100.0)
                        .focusable(true)
                        .on_step(|s: &mut Lyra, delta: i32, _tx: &mut Tx| {
                            s.set_sing_along_vocal_level(
                                s.sing_along.vocal_level + delta as f32 * 0.05,
                            );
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
                            el().size(w, 4.0)
                                .radius(2.0)
                                .fill(t.track)
                                .a11y_hidden()
                                .child(el().size(w * clamped, 4.0).radius(2.0).fill(t.accent)),
                        )
                        .child(
                            el().absolute(thumb_x, (22.0 - thumb) / 2.0)
                                .size(thumb, thumb)
                                .radius(thumb / 2.0)
                                .fill(if t.dark {
                                    Color::srgb(0xE5E5EA)
                                } else {
                                    Color::WHITE
                                })
                                .border(0.75, Color::BLACK.alpha(if t.dark { 0.25 } else { 0.20 }))
                                .shadow(1.0, 2.5, Color::BLACK.alpha(0.24))
                                .a11y_hidden(),
                        ),
                )
                .child(kit::label("100%", theme::NUM_TINY, t.text3))
                .child(el().w(38.0).items_end().child(kit::label(
                    format!("{pct}%"),
                    theme::NUM,
                    t.text2,
                ))),
        )
}

fn sing_along_section(s: &Lyra, t: Theme) -> El {
    let sa = s.sing_along;
    let bypassed = sa.enabled && s.status.sing_along_bypassed;
    let pct = (sa.vocal_level.clamp(0.0, 1.0) * 100.0).round() as u32;
    let sub: Cow<'_, str> = if bypassed {
        Cow::Borrowed("On · Bypassed for this track (mono / unsupported)")
    } else if sa.enabled {
        Cow::Owned(format!("On · Vocal level {pct}%"))
    } else {
        Cow::Borrowed("Reduces center-panned vocals in stereo mixes. Results vary by track.")
    };
    let sub_color = if bypassed {
        t.amber
    } else if sa.enabled {
        t.accent_text
    } else {
        t.text3
    };
    let mut section = col().key("settings-sing-along").w_full().gap(10.0).child(
        row()
            .w_full()
            .center_y()
            .gap(12.0)
            .child(
                flex_col()
                    .gap(2.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .flex_wrap()
                            .child(kit::label("Sing-Along", theme::BODY, t.text))
                            .child(kit::beta_badge("sing-along-beta", t)),
                    )
                    .child(kit::label_wrap(sub.as_ref(), theme::SMALL, sub_color)),
            )
            .child(
                switch("settings-sing-along-switch", "Sing-Along", sa.enabled, t)
                    .on_press(Lyra::toggle_sing_along),
            ),
    );
    if sa.enabled {
        section = section.child(
            col()
                .key("settings-sing-along-details")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(10.0)
                .radius(10.0)
                .fill(t.surface_alt)
                .border(1.0, t.sep_subtle)
                .child(sing_along_slider(sa.vocal_level, t))
                .child_opt(bypassed.then(|| {
                    kit::label_wrap(
                        "Bypassed for this track (mono / unsupported).",
                        theme::SMALL_STRONG,
                        t.amber,
                    )
                    .key("settings-sing-along-bypassed")
                }))
                .child(kit::label_wrap(
                    "Reduces center-panned vocals in stereo mixes while keeping bass and stereo instruments intact. Results vary by track; automatically bypasses mono and surround (5.1/7.1) audio.",
                    theme::SMALL,
                    t.text3,
                )),
        );
    }
    section
}

pub fn playback_card(s: &Lyra, t: Theme) -> El {
    let mut out_col =
        col()
            .w_full()
            .gap(6.0)
            .child(kit::label("Audio output", theme::BODY, t.text));
    if let Load::Failed(msg) = &s.output_devices {
        out_col = out_col.child(kit::label_wrap(msg.as_str(), theme::SMALL, t.red));
    }
    if let Some(devices) = s.output_devices.ready()
        && !devices.is_empty()
    {
        let mut list = col()
            .key("settings-output-list")
            .w_full()
            .padding(6.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.surface_alt)
            .border(1.0, t.sep_subtle)
            .role("radiogroup")
            .label("Audio output device");
        for (i, dev) in devices.iter().enumerate() {
            list = list.child(device_row(format!("settings-out-{i}"), dev, false, t));
        }
        out_col = out_col.child(list);
    }
    let eq_sub: Cow<'_, str> = if s.equalizer.enabled {
        Cow::Owned(format!("On · {}", s.equalizer.preset.label()))
    } else {
        Cow::Borrowed("Off · 10-band graphic equalizer")
    };
    let card = settings_card("playback", t)
        .child(card_head(
            "Playback",
            "Choose where Lyra plays, how tracks transition, and shape the sound with Sound Check, Sing-Along, and the equalizer.",
            t,
        ))
        .child(out_col)
        .child(kit::divider_subtle(t))
        .child(transitions_section(s, t))
        .child(kit::divider_subtle(t))
        .child(loudness_section(s, t))
        .child(kit::divider_subtle(t))
        .child(sing_along_section(s, t))
        .child(kit::divider_subtle(t))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    flex_col()
                        .gap(2.0)
                        .child(kit::label("Equalizer", theme::BODY, t.text))
                        .child(kit::label(
                            eq_sub.as_ref(),
                            theme::SMALL,
                            if s.equalizer.enabled {
                                t.accent_text
                            } else {
                                t.text3
                            },
                        )),
                )
                .child(
                    secondary_btn("settings-eq-open", Some(&icons::SLIDERS), "Equalizer…", t)
                        .h(32.0)
                        .px(13.0)
                        .radius(8.0)
                        .on_press(|s: &mut Lyra| s.open_equalizer()),
                )
                .child(
                    switch("settings-eq-switch", "Equalizer", s.equalizer.enabled, t)
                        .on_press(toggle_eq),
                ),
        );
    if s.be.mock {
        card
    } else {
        card.child(kit::divider_subtle(t))
            .child(super::downloads::cache_settings(s, t))
    }
}

pub fn equalizer_sheet(s: &Lyra, win_w: f32, win_h: f32, t: Theme) -> El {
    let sheet_w = (win_w - 48.0).clamp(320.0, 628.0);
    let eq = &s.equalizer;
    let header = row()
        .key("eq-header")
        .w_full()
        .center_y()
        .gap(10.0)
        .child(ic(&icons::SLIDERS, 16.0, t.accent_text))
        .child(kit::label("Equalizer", theme::H3, t.text).grow(1.0))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(kit::label(
                    if eq.enabled { "On" } else { "Off" },
                    theme::SMALL_STRONG,
                    if eq.enabled { t.text } else { t.text3 },
                ))
                .child(switch("eq-switch", "Enable Equalizer", eq.enabled, t).on_press(toggle_eq)),
        )
        .child(
            icon_btn("eq-close", &icons::CLOSE, 13.5, t.text2, "Close", t)
                .on_press(|s: &mut Lyra| s.close_equalizer()),
        );
    let preset_btn = row()
        .key("eq-preset-btn")
        .h(32.0)
        .w(196.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(if t.dark { t.surface_alt } else { t.bg })
        .border(1.0, t.sep)
        .role("button")
        .label("Equalizer preset")
        .focusable(true)
        .hover(t.hover)
        .press(t.press)
        .on_press(|s: &mut Lyra| s.eq_preset_menu_open = !s.eq_preset_menu_open)
        .child(
            kit::label(eq.preset.label(), theme::BODY_STRONG, t.text)
                .grow(1.0)
                .truncate(),
        )
        .child(ic(&icons::CHEVRON_DOWN, 12.0, t.text2));
    let preset_row = row()
        .key("eq-preset-row")
        .w_full()
        .h(32.0)
        .center_y()
        .gap(10.0)
        .child(kit::label("Preset", theme::SMALL_STRONG, t.text2))
        .child(preset_btn)
        .child(el().grow(1.0))
        .child(
            secondary_btn("eq-reset", None, "Reset", t)
                .h(32.0)
                .px(14.0)
                .radius(8.0)
                .on_press(|s: &mut Lyra| s.reset_equalizer()),
        );
    let track_h = (win_h - 280.0).clamp(100.0, 156.0);
    let mid_y = track_h / 2.0;
    let fader_w = ((sheet_w - 44.0 - 28.0 - 44.0 - 12.0 - 24.0) / 11.0).clamp(24.0, 40.0);
    let zero_line_c = if t.dark {
        Color::WHITE.alpha(0.15)
    } else {
        Color::BLACK.alpha(0.16)
    };
    let scale_col = col()
        .key("eq-scale")
        .w(42.0)
        .h(track_h)
        .pr(4.0)
        .items_end()
        .child(kit::label("+12 dB", theme::NUM_TINY, t.text3))
        .child(el().grow(1.0))
        .child(kit::label("0 dB", theme::NUM_TINY, t.text2))
        .child(el().grow(1.0))
        .child(kit::label("-12 dB", theme::NUM_TINY, t.text3));
    let mut faders = row()
        .key("eq-fader-row")
        .w_full()
        .gap(2.0)
        .items_start()
        .child(eq_fader(
            "eq-preamp",
            "Pre",
            EqTarget::Preamp,
            eq.preamp,
            eq.enabled,
            track_h,
            fader_w,
            t,
        ))
        .child(
            el().w(12.0)
                .h(track_h)
                .center()
                .child(kit::v_sep(track_h - 14.0, t.sep, t)),
        );
    for (i, lbl) in EQ_BAND_LABELS.iter().enumerate() {
        faders = faders.child(eq_fader(
            &format!("eq-band-{i}"),
            lbl,
            EqTarget::Band(i),
            eq.bands[i],
            eq.enabled,
            track_h,
            fader_w,
            t,
        ));
    }
    let fader_stage = el()
        .key("eq-fader-stage")
        .grow(1.0)
        .min_w(0.0)
        .child(
            el().key("eq-max-line")
                .pin(Some(6.0), Some(7.0), Some(6.0), None)
                .h(t.hair)
                .fill(t.sep_subtle)
                .a11y_hidden(),
        )
        .child(
            el().key("eq-zero-line")
                .pin(Some(2.0), Some(mid_y - 0.5), Some(4.0), None)
                .h(1.0)
                .fill(zero_line_c)
                .a11y_hidden(),
        )
        .child(
            el().key("eq-min-line")
                .pin(Some(6.0), Some(track_h - 7.0), Some(6.0), None)
                .h(t.hair)
                .fill(t.sep_subtle)
                .a11y_hidden(),
        )
        .child(faders);
    let sliders = row()
        .key("eq-sliders")
        .w_full()
        .gap(2.0)
        .items_start()
        .child(col().w(42.0).gap(6.0).child(scale_col).child(el().h(28.0)))
        .child(fader_stage);
    let inner = col()
        .key("eq-sheet-inner")
        .w(sheet_w)
        .padding(22.0)
        .gap(16.0)
        .child(header)
        .child(kit::divider_subtle(t))
        .child(preset_row)
        .child(
            el().key("eq-deck")
                .w_full()
                .px(14.0)
                .py(16.0)
                .radius(12.0)
                .fill(t.surface_alt)
                .border(1.0, t.sep)
                .opacity(if eq.enabled { 1.0 } else { 0.62 })
                .child(sliders),
        );
    kit::modal_sheet(
        inner,
        "eq-overlay",
        "eq-scrim",
        "eq-sheet",
        "Equalizer",
        win_h,
        t,
        |s| {
            if s.eq_preset_menu_open {
                s.eq_preset_menu_open = false
            } else {
                s.close_equalizer()
            }
        },
    )
    .child_opt(s.eq_preset_menu_open.then(|| eq_preset_popover(s, t)))
}

fn eq_preset_popover(s: &Lyra, t: Theme) -> El {
    let mut list = col().key("eq-preset-list").w(204.0).padding(5.0).gap(1.0);
    for preset in EqualizerPreset::ALL {
        let on = s.equalizer.preset == preset;
        let r = row()
            .key(format!("eq-p-{preset:?}"))
            .w_full()
            .h(26.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .role("menuitemradio")
            .label(preset.label())
            .checked(on)
            .focusable(true)
            .hover(t.glass.hover)
            .press(t.press)
            .on_press(move |s: &mut Lyra| s.select_equalizer_preset(preset))
            .child(el().size(13.0, 13.0).center().child(if on {
                ic(&icons::CHECK, 12.0, t.accent_text)
            } else {
                el().size(12.0, 12.0)
            }))
            .child(kit::label(
                preset.label(),
                if on {
                    theme::SMALL_STRONG
                } else {
                    theme::SMALL
                },
                if on { t.text } else { t.text2 },
            ));
        list = list.child(if on { r.fill(t.glass.sel) } else { r });
    }
    kit::anchored_popover(
        list,
        "eq-preset-menu",
        None,
        10.0,
        "eq-preset-btn".to_string(),
        Side::Bottom,
        Align::Start,
        4.0,
        Some((0.08, 0.97)),
        t,
        |s| s.eq_preset_menu_open = false,
    )
}

#[derive(Clone, Copy)]
enum EqTarget {
    Preamp,
    Band(usize),
}

impl EqTarget {
    fn get(self, s: &Lyra) -> f32 {
        match self {
            Self::Preamp => s.equalizer.preamp,
            Self::Band(i) => s.equalizer.bands[i],
        }
    }

    fn apply(self, s: &mut Lyra, db: f32, commit: bool) {
        match self {
            Self::Preamp => s.set_equalizer_preamp_preview(db),
            Self::Band(i) => s.set_equalizer_band_preview(i, db),
        }
        if commit {
            s.equalizer.enabled = true;
            s.commit_equalizer();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn eq_fader(
    key: &str,
    lbl: &str,
    target: EqTarget,
    db: f32,
    enabled: bool,
    track_h: f32,
    col_w: f32,
    t: Theme,
) -> El {
    let clamped = db.clamp(-12.0, 12.0);
    let thumb = 14.0;
    let thumb_y = (((12.0 - clamped) / 24.0) * (track_h - thumb)).clamp(0.0, track_h - thumb);
    let mid_y = track_h / 2.0;
    let knob_c = thumb_y + thumb / 2.0;
    let track_x = (col_w - 4.0) / 2.0;
    let a11y_label = match target {
        EqTarget::Preamp => Cow::Borrowed("Preamp"),
        EqTarget::Band(_) => Cow::Owned(format!("{lbl} Hz")),
    };
    let slider = el()
        .key(key)
        .size(col_w, track_h)
        .role("slider")
        .label(a11y_label.as_ref())
        .range_value(f64::from(clamped), -12.0, 12.0)
        .focusable(true)
        .on_step(move |s: &mut Lyra, delta: i32, _tx: &mut Tx| {
            let next = target.get(s) + delta as f32 * 0.5;
            target.apply(s, next, true);
        })
        .on_step_limit(move |s: &mut Lyra, max: bool, _tx: &mut Tx| {
            target.apply(s, if max { 12.0 } else { -12.0 }, true);
        })
        .on_drag(move |s: &mut Lyra, d: &mut Drag, _tx: &mut Tx| {
            target.apply(
                s,
                12.0 - (d.y / d.h.max(1.0)).clamp(0.0, 1.0) * 24.0,
                d.phase == Phase::Up,
            );
        })
        .child(
            el().absolute(track_x, 0.0)
                .size(4.0, track_h)
                .radius(2.0)
                .fill(t.track)
                .a11y_hidden(),
        )
        .child(
            el().absolute(track_x, knob_c.min(mid_y))
                .size(4.0, (knob_c - mid_y).abs())
                .radius(2.0)
                .fill(if enabled { t.accent } else { t.text3 })
                .a11y_hidden(),
        )
        .child(
            el().absolute((col_w - thumb) / 2.0, thumb_y)
                .size(thumb, thumb)
                .radius(thumb / 2.0)
                .fill(if t.dark {
                    Color::srgb(0xF5F5F7)
                } else {
                    Color::WHITE
                })
                .border(1.0, Color::BLACK.alpha(if t.dark { 0.34 } else { 0.20 }))
                .shadow(
                    1.5,
                    4.0,
                    Color::BLACK.alpha(if t.dark { 0.38 } else { 0.22 }),
                )
                .a11y_hidden(),
        );
    let non_zero = clamped.abs() >= 0.05;
    let db_str: Cow<'static, str> = if !non_zero {
        Cow::Borrowed("0")
    } else if clamped > 0.0 {
        Cow::Owned(format!("+{clamped:.1}"))
    } else {
        Cow::Owned(format!("{clamped:.1}"))
    };
    col()
        .grow(1.0)
        .items_center()
        .gap(5.0)
        .child(slider)
        .child(kit::label(lbl, theme::NUM_TINY, t.text2))
        .child(kit::label(
            db_str.as_ref(),
            theme::NUM_TINY,
            if enabled && non_zero {
                t.text2
            } else {
                t.text3
            },
        ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lyra_core::mock::MockPlayback;
    use rune::{Env, Runtime};

    use crate::app::{Lyra, Page, Saved};
    use crate::backend::Backend;

    #[test]
    fn playback_card_toggles_sound_check_and_sing_along_controls() {
        let mock_pb = Arc::new(MockPlayback::default());
        let mut app = Lyra::new(Backend::with_playback(mock_pb.clone()), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Settings);

        let mut rt = Runtime::new(app, crate::ui::view, (1060.0, 2400.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.5);

        // Initially disabled: switches exist, detail drawers stay collapsed.
        assert!(rt.find("settings-loudness-switch").is_some());
        assert!(rt.find("settings-loudness-details").is_none());
        assert!(rt.find("settings-sing-along-switch").is_some());
        assert!(rt.find("settings-sing-along-details").is_none());

        // Enable Sound Check -> target loudness segments appear and forward to backend.
        rt.click("settings-loudness-switch");
        rt.frame(0.2);
        assert!(rt.state.loudness_norm.enabled);
        assert!(mock_pb.loudness_norm().enabled);
        assert!(rt.find("loudness-target-16").is_some());
        assert!(rt.find("loudness-target-14").is_some());
        assert!(rt.find("loudness-target-18").is_some());

        rt.click("loudness-target-14");
        rt.frame(0.2);
        assert_eq!(rt.state.loudness_norm.target_lufs, -14.0);
        assert_eq!(mock_pb.loudness_norm().target_lufs, -14.0);

        rt.click("loudness-target-18");
        rt.frame(0.2);
        assert_eq!(rt.state.loudness_norm.target_lufs, -18.0);
        assert_eq!(mock_pb.loudness_norm().target_lufs, -18.0);

        // Enable Sing-Along -> Vocal level slider appears and forwards to backend.
        rt.click("settings-sing-along-switch");
        rt.frame(0.2);
        assert!(rt.state.sing_along.enabled);
        assert!(mock_pb.sing_along().enabled);
        assert!(rt.find("settings-sing-along-slider").is_some());

        rt.click("settings-sing-along-switch");
        rt.frame(0.2);
        assert!(!rt.state.sing_along.enabled);
        assert!(!mock_pb.sing_along().enabled);
        assert!(rt.find("settings-sing-along-slider").is_none());
    }

    #[test]
    fn clicking_bar_quality_badge_opens_stream_popover_and_navigates_to_settings() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.load_album("album-0");
        app.play_album("album-0", crate::queue::Start::Track(1));
        app.quality = Some(lyra_core::StreamQuality {
            codec: "alac".into(),
            bit_depth: Some(24),
            sample_rate: Some(192_000),
            bitrate_kbps: None,
            channels: Some(2),
            spatial: false,
        });

        let mut rt = Runtime::new(app, crate::ui::view, (1440.0, 900.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.3);

        assert!(rt.find("bar-quality").is_some());
        assert!(rt.find("quality-popover").is_none());

        rt.click("bar-quality");
        rt.frame(0.2);
        assert!(rt.state.quality_popover_open);
        assert!(rt.find("quality-popover").is_some());
        assert!(rt.find("qp-codec").is_some());
        assert!(rt.find("qp-depth").is_some());
        assert!(rt.find("qp-rate").is_some());
        assert!(rt.find("qp-channels").is_some());
        assert!(rt.find("quality-open-settings").is_some());

        // Clicking Audio Quality… closes the popover and opens Settings.
        rt.click("quality-open-settings");
        rt.frame(0.2);
        assert!(!rt.state.quality_popover_open);
        assert!(rt.find("quality-popover").is_none());
        assert_eq!(rt.state.page, Page::Settings);
    }

    #[test]
    fn eq_preamp_label_keyboard_sliders_automix_beta_and_sing_along_bypass() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app.boot();
        app.go(Page::Settings);
        app.set_transition_mode(lyra_core::TransitionMode::AutoMix);
        app.sing_along.enabled = true;
        app.status.sing_along_bypassed = true;
        app.open_equalizer();

        let mut rt = Runtime::new(app, crate::ui::view, (1060.0, 2400.0), Env::default());
        rt.on_key = Some(crate::keys::on_key);
        rt.frame(0.0);
        rt.frame(0.2);

        // Preamp has accessible label "Preamp" (never "Pre Hz") and responds to keyboard stepping.
        let preamp = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("eq-preamp"))
            .expect("eq-preamp");
        assert_eq!(preamp.label.as_deref(), Some("Preamp"));

        rt.update(|s, tx| {
            tx.focus("eq-preamp", true);
            let _ = s;
        });
        rt.frame(0.05);
        rt.key(rune::KeyEvent {
            key: rune::Key::Right,
            mods: rune::Mods::default(),
        });
        rt.frame(0.05);
        assert!((rt.state.equalizer.preamp - 0.5).abs() < 1e-4);
        rt.key(rune::KeyEvent {
            key: rune::Key::End,
            mods: rune::Mods::default(),
        });
        rt.frame(0.05);
        assert!((rt.state.equalizer.preamp - 12.0).abs() < 1e-4);
        rt.key(rune::KeyEvent {
            key: rune::Key::Home,
            mods: rune::Mods::default(),
        });
        rt.frame(0.05);
        assert!((rt.state.equalizer.preamp - (-12.0)).abs() < 1e-4);

        // Close EQ and check Settings playback Beta badges & Sing-Along bypass note.
        rt.update(|s, _| s.close_equalizer());
        rt.frame(0.1);
        assert!(rt.find("automix-beta").is_some());
        assert!(rt.find("sing-along-beta").is_some());
        assert!(rt.find("settings-sing-along-bypassed").is_some());
        assert!(rt.find("offline-beta").is_some());
        assert!(rt.find("lastfm-beta").is_some());
    }
}
