//! Where and how AutoMix blends two songs, decided from Apple's analysis of both.
//!
//! Songs with a steady pulse and tempos in reach are blended bar on bar: the tempo moves from the
//! first song's to the second's over the blend, and the bass changes hands on a bar line.
//! Any other pair keeps its ending: the next song comes in as the first one dies away.

use lyra_core::{LOUDNESS_STEP, SongAnalysis};

/// Furthest apart two tempos may be. At the middle of a blend each song is stretched half of it.
const MAX_TEMPO_GAP: f64 = 0.16;
/// How far one beat may be from the usual length in the stretch that is blended.
const MAX_BEAT_WOBBLE: f64 = 0.15;
/// Blend lengths in bars, longest first.
const BARS: [usize; 3] = [8, 4, 2];
const MIN_SECS: f64 = 4.0;
const MAX_SECS: f64 = 16.0;
/// The most of a song's ending a blend may leave out.
const MAX_CUT_SECS: f64 = 12.0;
/// How far a blend moves back to start with a phrase, and the most of the next song's opening it
/// skips so that the two songs do not sing over each other.
const PHRASE_REACH_SECS: f64 = 8.0;
/// A song has died away this far below its usual level.
const FADED_DB: f32 = 12.0;
const SILENT_DB: f32 = 30.0;
/// Longest the next song plays over a dying ending.
const MAX_ENDING_SECS: f64 = 6.0;
const MIN_ENDING_SECS: f64 = 0.5;
/// Shortest natural fade-out that counts as a dying ending; shorter endings crossfade smoothly.
const DYING_ENDING_SECS: f64 = 2.0;
/// Target equal-power blend length when tempos do not match and Track A ends abruptly.
const ABRUPT_ENDING_SECS: f64 = 3.5;
const MIN_ABRUPT_ENDING_SECS: f64 = 2.0;
/// Share of a blend in which both songs may sing before a shorter one is better.
const MAX_CLASH: f64 = 0.35;

/// One moment of a blend, in seconds: since its start, in the first song and in the second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    pub at: f64,
    pub from: f64,
    pub to: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixPlan {
    /// The blend's start, every beat in it, and its end.
    pub grid: Vec<Moment>,
    /// Bar on bar. Otherwise the next song comes in over the ending.
    pub beats: bool,
    /// When `beats` is false: fade the incoming song in smoothly (abrupt loud ending) instead of
    /// entering immediately at full level over a quiet dying outro.
    pub fade_in: bool,
}

impl MixPlan {
    pub fn length(&self) -> f64 {
        self.last().at
    }

    pub fn first(&self) -> Moment {
        self.grid[0]
    }

    pub fn last(&self) -> Moment {
        self.grid[self.grid.len() - 1]
    }
}

/// What to do between two analysed songs.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// Apple asks for one of the songs to be left whole.
    LeaveWhole,
    Mix(MixPlan),
    /// The analysis does not say enough, or the song is already past the point.
    Unknown,
}

/// `earliest` is the first second of `a` a blend can still start at. `apart` asks for a plan that
/// works without playing both songs at once.
pub fn decide(a: &SongAnalysis, b: &SongAnalysis, earliest: f64, apart: bool) -> Decision {
    if !a.mixable || !b.mixable {
        return Decision::LeaveWhole;
    }
    let on_the_beat = (!apart).then(|| blend(a, b, earliest)).flatten();
    let mix = on_the_beat.or_else(|| ending(a, b, earliest));
    mix.map_or(Decision::Unknown, Decision::Mix)
}

fn blend(a: &SongAnalysis, b: &SongAnalysis, earliest: f64) -> Option<MixPlan> {
    let end = faded_at(a)?;
    let opening = b.bars.iter().position(|&bar| bar >= starts_at(b) - 0.05)?;
    let keys_fit = match (a.key_end, b.key_start) {
        (Some(x), Some(y)) => x.fits(y),
        _ => true,
    };
    let mut best: Option<(f64, MixPlan)> = None;
    for bars in BARS {
        // Over clashing keys, a long blend is a long dissonance.
        if !keys_fit && bars > 4 {
            continue;
        }
        let Some(grid) = aligned(a, b, b.bars[opening], bars, earliest, end) else {
            continue;
        };
        let start = grid[0].from;
        let length = grid[grid.len() - 1].at;
        if !(MIN_SECS..=MAX_SECS).contains(&length) {
            continue;
        }
        // The next song's opening, or a bar soon after it that keeps the voices apart.
        let mut pick = (clash(a, b, &grid), grid);
        for &entry in &b.bars[opening + 1..] {
            if pick.0 < 0.05 || entry > b.bars[opening] + PHRASE_REACH_SECS {
                break;
            }
            if let Some(grid) = aligned(a, b, entry, bars, start - 0.01, end)
                && grid[0].from == start
            {
                let voices = clash(a, b, &grid);
                if voices < pick.0 - 0.1 {
                    pick = (voices, grid);
                }
            }
        }
        let (voices, grid) = pick;
        let better = best.as_ref().is_none_or(|(v, _)| voices < v - 0.1);
        if better {
            best = Some((
                voices,
                MixPlan {
                    grid,
                    beats: true,
                    fade_in: false,
                },
            ));
        }
        if voices <= MAX_CLASH {
            break;
        }
    }
    best.map(|(_, plan)| plan)
}

/// `bars` bars of `a` ending by `end`, laid beat on beat over `b` from `entry`.
fn aligned(
    a: &SongAnalysis,
    b: &SongAnalysis,
    entry: f64,
    bars: usize,
    earliest: f64,
    end: f64,
) -> Option<Vec<Moment>> {
    let b_from = b.beats.iter().position(|&t| (t - entry).abs() < 0.03)?;
    let b_beat = usual_gap(&b.beats[b_from..], 32)?;
    let a_until = a.beats.partition_point(|&t| t <= end);
    let a_beat = usual_gap(&a.beats[a_until.saturating_sub(32)..a_until], 32)?;
    // One song may count twice as fast as the other for the same pulse.
    let (a_step, b_step) = [(1, 1), (2, 1), (1, 2)]
        .into_iter()
        .map(|(x, y)| ((x as f64 * a_beat / (y as f64 * b_beat)).ln().abs(), (x, y)))
        .min_by(|x, y| x.0.total_cmp(&y.0))
        .filter(|(gap, _)| *gap <= MAX_TEMPO_GAP)?
        .1;
    let beats = bars * 4;
    let to: Vec<f64> = (0..=beats)
        .map(|k| b.beats.get(b_from + k * b_step).copied())
        .collect::<Option<_>>()?;

    let span = beats as f64 * a_step as f64 * a_beat;
    let latest = end - span;
    let floor = earliest.max(latest - MAX_CUT_SECS);
    let last_in = |marks: &[f64], from: f64| {
        let until = marks.partition_point(|&t| t <= latest + a_beat / 2.0);
        marks[..until].last().copied().filter(|&t| t >= from)
    };
    let start = last_in(&a.phrases, floor.max(latest - PHRASE_REACH_SECS))
        .or_else(|| last_in(&a.bars, floor))?;
    let a_from = a.beats.iter().position(|&t| (t - start).abs() < 0.03)?;
    let from: Vec<f64> = (0..=beats)
        .map(|k| {
            let i = a_from + k * a_step;
            // Apple stops counting where a fade gets too quiet. The pulse goes on.
            let past = (i + 1).saturating_sub(a.beats.len()) as f64;
            let known = a.beats[i.min(a.beats.len() - 1)];
            let t = known + past * a_beat;
            (t <= a.duration).then_some(t)
        })
        .collect::<Option<_>>()?;
    if !steady(&from) || !steady(&to) {
        return None;
    }

    // Each beat lasts a little less like the first song's and a little more like the second's.
    let mut grid = vec![Moment {
        at: 0.0,
        from: from[0],
        to: to[0],
    }];
    let mut at = 0.0;
    for k in 0..beats {
        let share = (k as f64 + 0.5) / beats as f64;
        at += (from[k + 1] - from[k]) * (1.0 - share) + (to[k + 1] - to[k]) * share;
        grid.push(Moment {
            at,
            from: from[k + 1],
            to: to[k + 1],
        });
    }
    Some(grid)
}

/// The next song under the first one's dying seconds, or a smooth equal-power blend across the
/// closing seconds when the first song ends loud without a natural fade-out.
fn ending(a: &SongAnalysis, b: &SongAnalysis, earliest: f64) -> Option<MixPlan> {
    let silent = silent_at(a)?;
    let faded = faded_at(a)?;
    let to = starts_at(b).min(b.bars.first().copied().unwrap_or(f64::MAX));
    let dying_span = silent - faded;

    let (start, fade_in) = if dying_span >= DYING_ENDING_SECS {
        let target = faded.max(silent - MAX_ENDING_SECS);
        let beat = a
            .beats
            .iter()
            .copied()
            .filter(|&t| {
                (t - target).abs() < 0.35
                    && t <= silent - MIN_ENDING_SECS
                    && t >= silent - MAX_ENDING_SECS
            })
            .min_by(|x, y| (x - target).abs().total_cmp(&(y - target).abs()));
        let start = beat.unwrap_or(target);
        if start < earliest {
            return None;
        }
        (start, false)
    } else {
        let target = (silent - ABRUPT_ENDING_SECS).max(0.0);
        let beat = a
            .beats
            .iter()
            .copied()
            .filter(|&t| {
                (t - target).abs() < 0.5
                    && t <= silent - MIN_ABRUPT_ENDING_SECS
                    && t >= silent - MAX_ENDING_SECS
            })
            .min_by(|x, y| (x - target).abs().total_cmp(&(y - target).abs()));
        let mut start = beat.unwrap_or(target).max(silent - MAX_ENDING_SECS);
        if start < earliest {
            if silent - earliest >= MIN_ABRUPT_ENDING_SECS {
                start = earliest;
            } else {
                return None;
            }
        }
        (start, true)
    };

    let length = silent - start;
    if length < MIN_ENDING_SECS || (b.duration > 0.0 && to + length > b.duration) {
        return None;
    }
    Some(MixPlan {
        grid: vec![
            Moment {
                at: 0.0,
                from: start,
                to,
            },
            Moment {
                at: length,
                from: silent,
                to: to + length,
            },
        ],
        beats: false,
        fade_in,
    })
}

/// The level a song usually plays at.
fn usual_level(song: &SongAnalysis) -> Option<f32> {
    let mut levels = song.loudness.clone();
    levels.sort_by(f32::total_cmp);
    levels.get(levels.len() * 6 / 10).copied()
}

/// Where the song stays `below` its usual level until the end.
fn quiet_from(song: &SongAnalysis, below: f32) -> Option<f64> {
    let level = usual_level(song)? - below;
    let last = song.loudness.iter().rposition(|&db| db >= level)?;
    // A value covers the second it starts.
    Some(((last + 2) as f64 * LOUDNESS_STEP).min(song.duration))
}

fn faded_at(song: &SongAnalysis) -> Option<f64> {
    quiet_from(song, FADED_DB)
}

fn silent_at(song: &SongAnalysis) -> Option<f64> {
    quiet_from(song, SILENT_DB)
}

/// Where the song can first be heard.
fn starts_at(song: &SongAnalysis) -> f64 {
    let first = usual_level(song).and_then(|level| {
        let heard = |&db: &f32| db >= level - SILENT_DB;
        song.loudness.iter().position(heard)
    });
    first.unwrap_or(0) as f64 * LOUDNESS_STEP
}

/// The median gap over at most `count` beats.
fn usual_gap(beats: &[f64], count: usize) -> Option<f64> {
    let mut gaps: Vec<f64> = beats.windows(2).take(count).map(|w| w[1] - w[0]).collect();
    if gaps.len() < 7 {
        return None;
    }
    gaps.sort_by(f64::total_cmp);
    Some(gaps[gaps.len() / 2]).filter(|gap| *gap > 0.2)
}

fn steady(beats: &[f64]) -> bool {
    let Some(usual) = usual_gap(beats, beats.len()) else {
        return false;
    };
    beats
        .windows(2)
        .all(|w| ((w[1] - w[0]) / usual - 1.0).abs() <= MAX_BEAT_WOBBLE)
}

/// The share of the blend in which both songs sing.
fn clash(a: &SongAnalysis, b: &SongAnalysis, grid: &[Moment]) -> f64 {
    let sings = |song: &SongAnalysis, from: f64, to: f64| {
        let sung: f64 = song
            .vocals
            .iter()
            .map(|&(start, end)| (end.min(to) - start.max(from)).max(0.0))
            .sum();
        sung > (to - from) * 0.3
    };
    let both = grid
        .windows(2)
        .filter(|w| sings(a, w[0].from, w[1].from) && sings(b, w[0].to, w[1].to))
        .count();
    both as f64 / (grid.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::MusicalKey;

    /// A steady song in four-four with a phrase every four bars, fading over its last `fade` seconds.
    fn song(bpm: f64, secs: f64, fade: f64) -> SongAnalysis {
        let beat = 60.0 / bpm;
        let beats: Vec<f64> = (0..)
            .map(|k| k as f64 * beat)
            .take_while(|t| *t < secs)
            .collect();
        let bars: Vec<f64> = beats.iter().copied().step_by(4).collect();
        let phrases = bars.iter().copied().step_by(4).collect();
        let loudness = (0..(secs / LOUDNESS_STEP) as usize)
            .map(|i| {
                let left = secs - i as f64 * LOUDNESS_STEP;
                if left < fade {
                    (-10.0 - 40.0 * (1.0 - left / fade)) as f32
                } else {
                    -10.0
                }
            })
            .collect();
        SongAnalysis {
            mixable: true,
            duration: secs,
            beats,
            bars,
            phrases,
            loudness,
            fade_out: (fade > 0.0).then_some((secs - fade, secs)),
            ..SongAnalysis::default()
        }
    }

    fn mix(a: &SongAnalysis, b: &SongAnalysis, earliest: f64) -> MixPlan {
        match decide(a, b, earliest, false) {
            Decision::Mix(plan) => plan,
            other => panic!("{other:?}"),
        }
    }

    fn on(marks: &[f64], t: f64) -> bool {
        marks.iter().any(|m| (m - t).abs() < 1e-6)
    }

    #[test]
    fn close_tempos_meet_bar_on_bar_from_a_phrase() {
        let (a, b) = (song(120.0, 200.0, 10.0), song(126.0, 200.0, 10.0));
        let plan = mix(&a, &b, 100.0);
        assert!(plan.beats);
        assert_eq!(plan.grid.len(), 33, "eight bars");
        assert!(on(&a.phrases, plan.first().from));
        assert_eq!(plan.first().to, 0.0);
        assert!(plan.last().from <= faded_at(&a).unwrap() + 0.3);
        // The first beat lasts as long as the first song's and the last as long as the second's.
        let gap = |k: usize| plan.grid[k + 1].at - plan.grid[k].at;
        assert!((gap(0) - 0.5).abs() < 1e-3);
        assert!((gap(31) - 60.0 / 126.0).abs() < 1e-3);
        assert!(plan.grid.windows(2).all(|w| w[1].at > w[0].at));
        // The bass can change hands in the middle, on a bar line of both songs.
        let middle = plan.grid[16];
        assert!(on(&a.bars, middle.from) && on(&b.bars, middle.to));
    }

    #[test]
    fn half_time_counts_as_the_same_pulse() {
        let plan = mix(&song(172.0, 200.0, 0.0), &song(86.0, 200.0, 0.0), 100.0);
        assert!(plan.beats);
        let step = plan.grid[1];
        assert!((step.from - plan.first().from - 2.0 * 60.0 / 172.0).abs() < 1e-6);
        assert!((step.to - 60.0 / 86.0).abs() < 1e-6);
    }

    #[test]
    fn tempos_out_of_reach_keep_the_ending() {
        let (a, b) = (song(90.0, 200.0, 12.0), song(128.0, 200.0, 0.0));
        let plan = mix(&a, &b, 100.0);
        assert!(!plan.beats);
        assert!(!plan.fade_in, "natural dying fade keeps incoming song dry");
        let faded = faded_at(&a).unwrap();
        assert!((plan.first().from - faded).abs() < 0.4);
        assert!(plan.length() <= MAX_ENDING_SECS && plan.length() >= DYING_ENDING_SECS);
        // A song that ends loud without fading gets a smooth multi-second crossfade instead of a blink.
        let plan = mix(&song(90.0, 200.0, 0.0), &b, 100.0);
        assert!(!plan.beats);
        assert!(plan.fade_in);
        assert!(
            (MIN_ABRUPT_ENDING_SECS..=MAX_ENDING_SECS).contains(&plan.length()),
            "unexpected abrupt ending length: {}",
            plan.length()
        );
        assert!(plan.last().from > 199.0);
    }

    #[test]
    fn moderate_tempo_gaps_up_to_sixteen_percent_still_beat_match() {
        // 108 BPM into 122 BPM (~12.2% apart) stretches cleanly without pitch shift.
        let (a, b) = (song(108.0, 200.0, 8.0), song(122.0, 200.0, 8.0));
        let plan = mix(&a, &b, 100.0);
        assert!(plan.beats);
        assert!(!plan.fade_in);
    }

    #[test]
    fn a_song_that_loses_its_pulse_is_not_beat_matched() {
        let mut a = song(120.0, 200.0, 0.0);
        for (k, beat) in a.beats.iter_mut().enumerate() {
            *beat += if k % 2 == 0 { 0.1 } else { 0.0 };
        }
        a.bars = a.beats.iter().copied().step_by(4).collect();
        assert!(!mix(&a, &song(120.0, 200.0, 0.0), 100.0).beats);
    }

    #[test]
    fn clashing_keys_shorten_the_blend() {
        let (mut a, mut b) = (song(124.0, 200.0, 0.0), song(124.0, 200.0, 0.0));
        a.key_end = MusicalKey::parse("C", "major");
        b.key_start = MusicalKey::parse("G", "major");
        assert_eq!(mix(&a, &b, 100.0).grid.len(), 33);
        b.key_start = MusicalKey::parse("F#", "major");
        assert_eq!(mix(&a, &b, 100.0).grid.len(), 17);
    }

    #[test]
    fn the_voices_are_kept_apart_when_a_bar_nearby_allows_it() {
        let (mut a, mut b) = (song(120.0, 200.0, 0.0), song(120.0, 200.0, 0.0));
        a.vocals = vec![(0.0, 200.0)];
        // Sings for its first two bars, then plays on alone.
        b.vocals = vec![(0.0, 4.0), (60.0, 90.0)];
        let plan = mix(&a, &b, 100.0);
        assert_eq!(clash(&a, &b, &plan.grid), 0.0);
        assert_eq!(plan.first().to, 4.0);
    }

    #[test]
    fn songs_apple_protects_stay_whole_and_late_plans_are_refused() {
        let (mut a, b) = (song(120.0, 200.0, 0.0), song(120.0, 200.0, 0.0));
        assert_eq!(decide(&a, &b, 199.9, false), Decision::Unknown);
        a.mixable = false;
        assert_eq!(decide(&a, &b, 0.0, false), Decision::LeaveWhole);
        let unmeasured = SongAnalysis {
            mixable: true,
            ..SongAnalysis::default()
        };
        assert_eq!(decide(&unmeasured, &b, 0.0, false), Decision::Unknown);
    }

    #[test]
    fn a_blend_that_can_no_longer_start_early_starts_later() {
        let (a, b) = (song(120.0, 200.0, 0.0), song(120.0, 200.0, 0.0));
        let plan = mix(&a, &b, 189.0);
        assert!(plan.beats && plan.first().from >= 189.0);
    }
}
