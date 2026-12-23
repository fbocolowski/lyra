//! The crossfade or AutoMix overlap being heard, as the UI animates it.
//!
//! The engine reports how far the overlap has played. Each animated property is a straight line
//! over that progress, bound as a render-time [`Tween`], so the renderer follows the audio on its
//! own clock and nothing redraws the view between status polls. A poll re-anchors the lines only
//! on drift, pause or resume. Paused, they are plain [`Live`] values.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lyra_core::{Blend, Track, TransitionMode};
use rune::{El, Live, Tween};

/// How far the engine may be from the local clock before the animation is re-anchored.
const DRIFT_SECS: f64 = 0.35;

pub struct Mix {
    pub from: Track,
    pub to: Track,
    /// The incoming song is the active track, and the one in the transport.
    pub handed_over: bool,
    /// AutoMix chose this overlap. Otherwise it is a crossfade.
    pub automix: bool,
    transition: u64,
    /// Length of the overlap in seconds.
    length: f64,
    /// Progress at `anchor_t` on the app clock.
    anchor: f64,
    anchor_t: f64,
    playing: bool,
    /// Changes whenever the lines below are replaced, for memoised views that bind them.
    rev: u64,
    lines: RefCell<Vec<Line>>,
}

/// A property that runs from `at_start` to `at_end` over the whole overlap.
struct Line {
    at_start: f32,
    at_end: f32,
    value: Value,
}

enum Value {
    Fade(Live<f32>),
    FadeRun(Tween<f32>),
    Slide(Live<[f32; 2]>),
    SlideRun(Tween<[f32; 2]>),
}

fn next_rev() -> u64 {
    static REV: AtomicU64 = AtomicU64::new(1);
    REV.fetch_add(1, Ordering::Relaxed)
}

impl Mix {
    pub fn new(
        from: Track,
        to: Track,
        blend: &Blend,
        handed_over: bool,
        playing: bool,
        t: f64,
    ) -> Self {
        Self {
            from,
            to,
            handed_over,
            automix: blend.mode == TransitionMode::AutoMix,
            transition: blend.transition_seq,
            length: blend.length.as_secs_f64().max(0.001),
            anchor: f64::from(blend.progress()),
            anchor_t: t,
            playing,
            rev: next_rev(),
            lines: RefCell::default(),
        }
    }

    /// Whether `blend` is the overlap this animates.
    pub fn is(&self, blend: &Blend) -> bool {
        self.transition == blend.transition_seq
            && self.from.id == blend.from_id
            && self.to.id == blend.to_id
    }

    pub fn length_secs(&self) -> f64 {
        self.length
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn progress(&self, t: f64) -> f64 {
        if !self.playing {
            return self.anchor;
        }
        (self.anchor + (t - self.anchor_t).max(0.0) / self.length).clamp(0.0, 1.0)
    }

    /// The engine's progress. Returns whether the view must commit new bindings.
    pub fn sync(&mut self, progress: f64, playing: bool, t: f64) -> bool {
        let drift = (progress - self.progress(t)).abs() * self.length;
        if playing == self.playing && drift < DRIFT_SECS {
            return false;
        }
        self.anchor = progress.clamp(0.0, 1.0);
        self.anchor_t = t;
        self.playing = playing;
        self.rev = next_rev();
        self.lines.borrow_mut().clear();
        true
    }

    /// Freezes or resumes in place, ahead of the engine's answer.
    pub fn set_playing(&mut self, playing: bool, t: f64) {
        self.sync(self.progress(t), playing, t);
    }

    /// Binds opacity to the line through `at_start` and `at_end`. The renderer clamps opacity, so
    /// a line that leaves `0.0..=1.0` holds, fades within part of the overlap and holds again.
    pub fn fade(&self, e: El, at_start: f32, at_end: f32, t: f64) -> El {
        self.bind(at_start, at_end, false, t, |value| match value {
            Value::Fade(v) => e.live_opacity(v),
            Value::FadeRun(v) => e.live_opacity(v),
            Value::Slide(_) | Value::SlideRun(_) => e,
        })
    }

    /// Binds a horizontal offset, in points, to the line through `at_start` and `at_end`.
    pub fn slide_x(&self, e: El, at_start: f32, at_end: f32, t: f64) -> El {
        self.bind(at_start, at_end, true, t, |value| match value {
            Value::Slide(v) => e.live_offset(v),
            Value::SlideRun(v) => e.live_offset(v),
            Value::Fade(_) | Value::FadeRun(_) => e,
        })
    }

    /// Lines are kept so a view commit during the overlap reuses the running tween.
    fn bind(
        &self,
        at_start: f32,
        at_end: f32,
        slide: bool,
        t: f64,
        apply: impl FnOnce(&Value) -> El,
    ) -> El {
        let mut lines = self.lines.borrow_mut();
        let found = lines.iter().position(|l| {
            l.at_start == at_start
                && l.at_end == at_end
                && matches!(l.value, Value::Slide(_) | Value::SlideRun(_)) == slide
        });
        let at = found.unwrap_or_else(|| {
            // A window being resized asks for a new distance on every commit.
            if lines.len() >= 64 {
                lines.clear();
            }
            let p = self.progress(t);
            let now = (f64::from(at_start) + f64::from(at_end - at_start) * p) as f32;
            let run =
                (self.playing && p < 1.0).then(|| Duration::from_secs_f64((1.0 - p) * self.length));
            let value = match (slide, run) {
                (false, None) => Value::Fade(Live::new(now)),
                (false, Some(left)) => Value::FadeRun(Tween::linear(now, at_end, left)),
                (true, None) => Value::Slide(Live::new([now, 0.0])),
                (true, Some(left)) => {
                    Value::SlideRun(Tween::linear([now, 0.0], [at_end, 0.0], left))
                }
            };
            lines.push(Line {
                at_start,
                at_end,
                value,
            });
            lines.len() - 1
        });
        apply(&lines[at].value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mix(progress: f32, playing: bool) -> Mix {
        let blend = Blend {
            from_id: "a".into(),
            to_id: "b".into(),
            mode: TransitionMode::AutoMix,
            elapsed: Duration::from_secs_f32(10.0 * progress),
            length: Duration::from_secs(10),
            transition_seq: 1,
        };
        Mix::new(
            Track::default(),
            Track::default(),
            &blend,
            false,
            playing,
            100.0,
        )
    }

    #[test]
    fn progress_runs_on_the_local_clock_between_polls() {
        let mut m = mix(0.2, true);
        assert!((m.progress(103.0) - 0.5).abs() < 1e-6);
        assert_eq!(m.progress(200.0), 1.0);
        let rev = m.rev();
        assert!(!m.sync(0.51, true, 103.0), "a poll that agrees is a no-op");
        assert_eq!(m.rev(), rev);
        assert!(m.sync(0.4, true, 103.0), "an underrun moved the audio back");
        assert!((m.progress(104.0) - 0.5).abs() < 1e-6);
        assert_ne!(m.rev(), rev);
    }

    #[test]
    fn pause_holds_progress_until_resumed() {
        let mut m = mix(0.2, true);
        m.set_playing(false, 102.0);
        assert!((m.progress(150.0) - 0.4).abs() < 1e-6);
        m.set_playing(true, 150.0);
        assert!((m.progress(151.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn commits_reuse_a_line_and_resizing_does_not_pile_them_up() {
        let m = mix(0.2, true);
        for _ in 0..3 {
            let _ = m.fade(rune::el(), 0.0, 1.0, 101.0);
        }
        assert_eq!(m.lines.borrow().len(), 1);
        for w in 0..500 {
            let _ = m.slide_x(rune::el(), w as f32, 0.0, 101.0);
        }
        assert!(m.lines.borrow().len() <= 64);
    }
}
