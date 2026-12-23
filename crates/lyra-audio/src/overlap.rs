//! When a mixed overlap between two songs is heard, in frames of the current PipeWire segment.
//!
//! The decode thread mixes an overlap up to four seconds before it plays, so it registers where
//! the overlap sits and the played frame count decides whether it is audible.

use std::collections::VecDeque;

use crate::{Blend, TransitionMode, frames_time};

/// One mixed overlap, `start..end` in segment frames.
pub(crate) struct Overlap {
    pub start: u64,
    pub end: u64,
    pub from_id: String,
    pub to_id: String,
    pub mode: TransitionMode,
    /// Transitions completed once the incoming song is the active one.
    pub transition: u64,
}

/// Overlaps that have not finished playing, in playing order.
#[derive(Default)]
pub(crate) struct Overlaps(VecDeque<Overlap>);

impl Overlaps {
    pub(crate) fn push(&mut self, overlap: Overlap) {
        self.0.push_back(overlap);
    }

    /// Forgets every overlap. True when one had not been seen to finish.
    pub(crate) fn clear(&mut self) -> bool {
        let any = !self.0.is_empty();
        self.0.clear();
        any
    }

    /// Drops finished overlaps and returns the frame where the next one starts or ends
    /// (`u64::MAX` when none is left).
    pub(crate) fn next_edge(&mut self, frames: u64) -> u64 {
        while self.0.front().is_some_and(|o| frames >= o.end) {
            self.0.pop_front();
        }
        self.0
            .front()
            .map_or(u64::MAX, |o| if frames < o.start { o.start } else { o.end })
    }

    /// The overlap audible once `frames` have played.
    pub(crate) fn heard(&self, frames: u64, rate: u32) -> Option<Blend> {
        let o = self.0.iter().find(|o| frames < o.end)?;
        let played = frames.checked_sub(o.start)?;
        Some(Blend {
            from_id: o.from_id.clone(),
            to_id: o.to_id.clone(),
            mode: o.mode,
            elapsed: frames_time(played, rate),
            length: frames_time(o.end - o.start, rate),
            transition_seq: o.transition,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::{Controls, Format, Output, TrackBoundary};

    const RATE: u64 = 48_000;

    fn format(rate: u32) -> Format {
        Format {
            codec: "alac",
            rate,
            channels: 2,
        }
    }

    fn controls() -> (Controls, Arc<AtomicU64>) {
        let notified = Arc::new(AtomicU64::new(0));
        let count = notified.clone();
        let controls = Controls {
            notify: Box::new(move || {
                count.fetch_add(1, Ordering::AcqRel);
            }),
            ..Controls::new(
                &Output::default(),
                format(RATE as u32),
                Some("a".into()),
                None,
            )
        };
        (controls, notified)
    }

    /// Queues `from` mixing into `to` over `start..end` seconds, as `feed` does.
    fn mix(c: &Controls, from: &str, to: &str, start: u64, end: u64, transition: u64) {
        let (start, end) = (start * RATE, end * RATE);
        c.push_overlap(Overlap {
            start,
            end,
            from_id: from.into(),
            to_id: to.into(),
            mode: TransitionMode::AutoMix,
            transition,
        });
        c.push_boundary(TrackBoundary {
            at_frame: (start + end) / 2,
            b_offset: Duration::from_secs((end - start) / RATE / 2),
            track_id: to.into(),
            format: format(RATE as u32),
            duration: None,
            loudness_gain_db: None,
            overlap_end_frame: end,
            rt_gain_scheduled: true,
        });
    }

    /// The output loop reporting `ms` of audio played.
    fn play_to(c: &Controls, ms: u64) {
        let frames = ms * RATE / 1_000;
        c.submitted.store(frames, Ordering::Release);
        if c.advance_boundaries(frames) {
            (c.notify)();
        }
        c.announce_overlap(frames);
    }

    #[test]
    fn progress_follows_the_frames_played_from_start_to_end() {
        let (c, notified) = controls();
        // Mixed ahead of time: nothing is heard yet.
        mix(&c, "a", "b", 10, 14, 1);
        play_to(&c, 9_990);
        assert_eq!(c.blend(), None);
        assert_eq!(notified.load(Ordering::Acquire), 0);

        play_to(&c, 10_000);
        let start = c.blend().expect("starts on its first frame");
        assert_eq!((start.from_id.as_str(), start.to_id.as_str()), ("a", "b"));
        assert_eq!(start.mode, TransitionMode::AutoMix);
        assert_eq!(
            (start.elapsed, start.length),
            (Duration::ZERO, Duration::from_secs(4))
        );
        assert_eq!(notified.load(Ordering::Acquire), 1, "the start notifies");

        play_to(&c, 11_000);
        let first_half = c.blend().unwrap();
        assert!((first_half.progress() - 0.25).abs() < 1e-3);
        assert!(c.transition_seq() < first_half.transition_seq);
        assert_eq!(c.active_track_id().as_deref(), Some("a"));

        // Halfway the active track flips and the same overlap carries on.
        play_to(&c, 13_000);
        let second_half = c.blend().unwrap();
        assert!((second_half.progress() - 0.75).abs() < 1e-3);
        assert_eq!(c.transition_seq(), second_half.transition_seq);
        assert_eq!(c.active_track_id().as_deref(), Some("b"));

        play_to(&c, 14_000);
        assert_eq!(c.blend(), None);
        assert_eq!(
            notified.load(Ordering::Acquire),
            3,
            "start, track change and end each notify once"
        );
        play_to(&c, 20_000);
        assert_eq!(notified.load(Ordering::Acquire), 3);
    }

    #[test]
    fn pause_freezes_and_stop_ends_it() {
        let (c, _) = controls();
        mix(&c, "a", "b", 0, 4, 1);
        play_to(&c, 1_000);
        c.paused.store(true, Ordering::Release);
        let paused = c.blend();
        assert!(paused.is_some());
        play_to(&c, 1_000);
        assert_eq!(c.blend(), paused);
        // A skip, seek or output change drops the player, which stops it first.
        c.stopped.store(true, Ordering::Release);
        assert_eq!(c.blend(), None);
    }

    #[test]
    fn a_removed_queue_entry_keeps_an_overlap_already_mixed() {
        let (c, _) = controls();
        mix(&c, "a", "b", 0, 4, 1);
        play_to(&c, 1_000);
        assert!(!c.clear_next(), "the decode thread already took it");
        assert!(c.blend().is_some());
    }

    #[test]
    fn repeats_of_one_track_are_told_apart_by_transition() {
        let (c, _) = controls();
        mix(&c, "a", "a", 0, 4, 1);
        mix(&c, "a", "a", 8, 12, 2);
        play_to(&c, 3_000);
        let first = c.blend().unwrap();
        assert_eq!((first.transition_seq, c.transition_seq()), (1, 1));
        play_to(&c, 6_000);
        assert_eq!(c.blend(), None);
        play_to(&c, 9_000);
        let second = c.blend().unwrap();
        assert_eq!((second.transition_seq, c.transition_seq()), (2, 1));
    }

    #[test]
    fn gapless_boundaries_and_new_segments_have_no_overlap() {
        let (c, notified) = controls();
        c.push_boundary(TrackBoundary {
            at_frame: RATE,
            b_offset: Duration::ZERO,
            track_id: "b".into(),
            format: format(RATE as u32),
            duration: None,
            loudness_gain_db: None,
            overlap_end_frame: 0,
            rt_gain_scheduled: true,
        });
        play_to(&c, 1_500);
        assert_eq!(c.active_track_id().as_deref(), Some("b"));
        assert_eq!(c.blend(), None);

        // The output reopens at another rate as an overlap ends: its frames mean nothing in the
        // new segment, and the app still hears that it is over.
        mix(&c, "b", "c", 2, 6, 2);
        play_to(&c, 5_999);
        assert!(c.blend().is_some());
        let before = notified.load(Ordering::Acquire);
        c.next_segment(96_000, 2);
        assert_eq!(c.blend(), None);
        assert_eq!(notified.load(Ordering::Acquire), before + 1);
        play_to(&c, 3_000);
        assert_eq!(c.blend(), None);
    }
}
