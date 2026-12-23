//! Sing-Along and lyrics text controls, kept out of the lyrics behind one button in the header.

use rune::{Align, Color, Drag, El, Phase, Side, Tx, col, el, row};

use crate::app::{Lyra, Panel};
use crate::icons;
use crate::theme::{self, LyricsSize, Theme};
use crate::ui::kit::{self, ChildOpt};
use crate::ui::settings::switch;

const POPOVER_W: f32 = 272.0;
const ROW_W: f32 = POPOVER_W - 2.0 * PAD_X;
const PAD_X: f32 = 14.0;

/// Key of the options button on the lyrics view that is showing, if one is.
fn anchor(s: &Lyra) -> Option<&'static str> {
    if s.mini.active {
        (s.mini.panel == Panel::Lyrics).then_some("mini-lyrics-options")
    } else if s.fullscreen {
        (s.fs_panel == Panel::Lyrics && s.now.is_some()).then_some("fs-lyrics-options")
    } else {
        (s.panel == Panel::Lyrics).then_some("lyrics-options")
    }
}

/// Opens the options. While Sing-Along is lowering the vocals, it shows a lit microphone.
pub fn button(key: &str, s: &Lyra, ink: Color, lit: Color, t: Theme) -> El {
    let singing = s.sing_along.enabled && !s.status.sing_along_bypassed;
    let (icon, color) = if singing {
        (&icons::MIC, lit)
    } else {
        (&icons::SLIDERS, ink)
    };
    kit::icon_btn(key, icon, 14.5, color, "Sing-Along and lyrics options", t)
        .radius(14.0)
        .checked(s.lyrics_options_open)
        .on_press(|s: &mut Lyra| s.lyrics_options_open = !s.lyrics_options_open)
}

pub fn popover(s: &Lyra, t: Theme) -> Option<El> {
    if !s.lyrics_options_open {
        return None;
    }
    let anchor = anchor(s)?;
    let body = col()
        .w(POPOVER_W)
        .px(PAD_X)
        .py(12.0)
        .gap(10.0)
        .child(sing_along(s, t))
        .child(kit::divider_subtle(t))
        .child(stepper(
            "lyrics-font",
            "Font",
            s.lyrics_font.label(),
            [true, true],
            t,
            |s, step, tx| s.cycle_lyrics_font(step, tx),
        ))
        .child(stepper(
            "lyrics-size",
            "Size",
            s.lyrics_size.label(),
            [
                s.lyrics_size != LyricsSize::Small,
                s.lyrics_size != LyricsSize::Larger,
            ],
            t,
            |s, step, tx| s.set_lyrics_size(s.lyrics_size.step(step), tx),
        ));
    Some(kit::anchored_popover(
        body,
        "lyrics-options-popover",
        Some("Sing-Along and lyrics options"),
        14.0,
        anchor.to_string(),
        Side::Bottom,
        Align::End,
        8.0,
        Some((0.06, 0.95)),
        t,
        |s| s.lyrics_options_open = false,
    ))
}

fn sing_along(s: &Lyra, t: Theme) -> El {
    let on = s.sing_along.enabled;
    let bypassed = on && s.status.sing_along_bypassed;
    col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .h(28.0)
                .gap(6.0)
                .center_y()
                .child(kit::label("Sing-Along", theme::BODY_STRONG, t.text))
                .child(kit::beta_badge("sing-along-options-beta", t))
                .child(el().grow(1.0))
                .child(
                    switch("sing-along-toggle", "Sing-Along", on, t)
                        .on_press(Lyra::toggle_sing_along),
                ),
        )
        .child_opt(bypassed.then(|| {
            kit::label_wrap(
                "Not available for this song. It needs stereo or surround sound.",
                theme::SMALL,
                t.text2,
            )
            .key("sing-along-unavailable")
        }))
        .child_opt((on && !bypassed).then(|| vocals_slider(s.sing_along.vocal_level, t)))
}

fn vocals_slider(level: f32, t: Theme) -> El {
    let level = level.clamp(0.0, 1.0);
    let pct = (level * 100.0).round() as u32;
    let thumb = 14.0;
    col()
        .w_full()
        .gap(2.0)
        .child(
            row()
                .w_full()
                .child(kit::label("Vocals", theme::SMALL, t.text2))
                .child(el().grow(1.0))
                .child(kit::label(format!("{pct}%"), theme::NUM, t.text2)),
        )
        .child(
            el().key("sing-along-slider")
                .size(ROW_W, 22.0)
                .center_y()
                .role("slider")
                .label("Vocals")
                .range_value(f64::from(pct), 0.0, 100.0)
                .focusable(true)
                .on_step(|s: &mut Lyra, delta: i32, _tx: &mut Tx| {
                    s.set_sing_along_vocal_level(s.sing_along.vocal_level + delta as f32 * 0.05);
                })
                .on_step_limit(|s: &mut Lyra, max: bool, _tx: &mut Tx| {
                    s.set_sing_along_vocal_level(if max { 1.0 } else { 0.0 });
                })
                .on_drag(|s: &mut Lyra, d: &mut Drag, _tx: &mut Tx| {
                    let f = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
                    if d.phase == Phase::Up {
                        s.set_sing_along_vocal_level(f);
                    } else {
                        s.set_sing_along_vocal_level_preview(f);
                    }
                })
                .child(
                    el().size(ROW_W, 4.0)
                        .radius(2.0)
                        .fill(t.track)
                        .a11y_hidden()
                        .child(el().size(ROW_W * level, 4.0).radius(2.0).fill(t.accent)),
                )
                .child(
                    el().absolute((ROW_W - thumb) * level, (22.0 - thumb) / 2.0)
                        .size(thumb, thumb)
                        .radius(thumb / 2.0)
                        .fill(Color::WHITE)
                        .border(0.75, Color::BLACK.alpha(0.22))
                        .shadow(1.0, 2.0, Color::BLACK.alpha(0.24))
                        .a11y_hidden(),
                ),
        )
}

/// A named value between a button for the previous one and a button for the next. `enabled` is
/// whether there is a previous one and a next one.
fn stepper(
    key: &str,
    name: &str,
    value: &str,
    enabled: [bool; 2],
    t: Theme,
    step: fn(&mut Lyra, isize, &mut Tx),
) -> El {
    let arrow = |dir: &str, icon, by: isize, on: bool| {
        let b = kit::icon_btn(
            &format!("{key}-{dir}"),
            icon,
            12.0,
            if on { t.text2 } else { t.text3.alpha(0.4) },
            &format!(
                "{} {}",
                if by < 0 { "Previous" } else { "Next" },
                name.to_lowercase()
            ),
            t,
        )
        .disabled(!on);
        if on {
            b.on_press(move |s: &mut Lyra, tx: &mut Tx| step(s, by, tx))
        } else {
            b
        }
    };
    row()
        .w_full()
        .h(28.0)
        .center_y()
        .child(kit::label(name, theme::BODY, t.text))
        .child(el().grow(1.0))
        .child(arrow("prev", &icons::BACK, -1, enabled[0]))
        .child(
            el().w(110.0).center().child(
                kit::label(value, theme::SMALL_STRONG, t.text)
                    .max_w(106.0)
                    .truncate(),
            ),
        )
        .child(arrow("next", &icons::FORWARD, 1, enabled[1]))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lyra_core::mock::MockPlayback;
    use rune::{Env, Runtime};

    use super::*;
    use crate::app::{Load, Saved};
    use crate::backend::Backend;
    use crate::queue::Start;

    fn playing_with_lyrics(pb: Arc<MockPlayback>) -> Lyra {
        let mut s = Lyra::new(Backend::with_playback(pb), Saved::default());
        s.sync = true;
        s.boot();
        let track = lyra_core::Track {
            id: "t1".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        s.play_tracks(vec![track], Start::Track(0));
        let line = lyra_core::LyricLine {
            start_ms: 0,
            end_ms: 5_000,
            text: "A line".into(),
            agent: None,
            words: Vec::new(),
        };
        s.lyrics.insert(
            "t1".into(),
            Load::Ready(lyra_core::Lyrics {
                synced: true,
                lines: vec![line],
            }),
        );
        s.panel = Panel::Lyrics;
        s
    }

    #[test]
    fn one_button_opens_sing_along_and_text_options_in_the_drawer_and_fullscreen() {
        let pb = Arc::new(MockPlayback::default());
        let s = playing_with_lyrics(pb.clone());
        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.1);

        assert!(rt.find("sing-along-toggle").is_none());
        rt.click("lyrics-options");
        rt.frame(0.1);
        assert!(rt.find("sing-along-slider").is_none());
        rt.click("sing-along-toggle");
        rt.frame(0.1);
        assert!(pb.sing_along().enabled);
        assert!(rt.find("sing-along-slider").is_some());

        rt.click("lyrics-font-next");
        rt.frame(0.1);
        assert_eq!(rt.state.lyrics_font, theme::LyricsFont::Serif);
        rt.click("lyrics-font-prev");
        rt.click("lyrics-size-next");
        rt.frame(0.1);
        assert_eq!(rt.state.lyrics_font, theme::LyricsFont::Sans);
        assert_eq!(rt.state.lyrics_size, LyricsSize::Large);

        // Songs Sing-Along cannot work on say so in place of the slider.
        rt.update(|s, _| s.status.sing_along_bypassed = true);
        rt.frame(0.1);
        assert!(rt.find("sing-along-unavailable").is_some());
        assert!(rt.find("sing-along-slider").is_none());

        rt.update(|s, _| {
            s.lyrics_options_open = false;
            s.status.sing_along_bypassed = false;
        });
        rt.frame(0.1);
        rt.click("bar-meta");
        rt.frame(0.1);
        assert!(rt.state.fullscreen);
        rt.click("fs-lyrics-options");
        rt.frame(0.1);
        rt.click("sing-along-toggle");
        rt.frame(0.1);
        assert!(!pb.sing_along().enabled);

        // Leaving the lyrics takes the options along.
        rt.update(|s, _| s.set_fs_panel(Panel::Queue));
        rt.frame(0.5);
        assert!(!rt.state.lyrics_options_open);
        assert!(rt.find("fs-lyrics-options").is_none());
    }
}
