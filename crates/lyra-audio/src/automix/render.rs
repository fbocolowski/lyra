//! Renders an AutoMix blend: both songs on one beat, the bass changing hands on a bar line, and
//! the untouched songs joining on at both ends.

use std::f64::consts::{FRAC_PI_2, PI, SQRT_2};

use super::plan::{MixPlan, Moment};
use super::stretch::stretch;

const FULL_SCALE: f64 = 2_147_483_648.0;
/// Below this the bass changes hands instead of fading.
const BASS_HZ: f64 = 170.0;
/// The next song has bass of its own once it has this much of the first one's power.
const BASS_SHARE: f64 = 0.1;
/// The next song is up by this share of the blend, and the first one starts to go at the rest.
const OVERLAP: f64 = 0.72;
/// Highest peak a blend may reach.
const CEILING: f32 = 0.999;
/// How fast the level gives way to a peak.
const DUCK_SECS: f64 = 0.004;
/// Fade that keeps a song from clicking in.
const ENTER_SECS: f64 = 0.008;
/// How far Apple's beats may sit from the sound, and how clearly a better place has to stand out.
const NUDGE_SECS: f64 = 0.045;
const NUDGE_CLEAR: f64 = 1.25;
const NUDGE_STEP_SECS: f64 = 0.003;
/// The most silence skipped at the start of the next song.
pub const MAX_SILENCE_SECS: f64 = 4.0;

/// The two songs around a blend, interleaved, at one rate.
pub struct Songs<'a> {
    /// From the blend's start on.
    pub from: &'a [i32],
    /// From the song's own start on.
    pub to: &'a [i32],
    pub channels: usize,
    pub rate: u32,
    /// Level of each, so that both are equally loud with Sound Check on.
    pub from_gain: f64,
    pub to_gain: f64,
}

pub struct Blend {
    pub samples: Vec<i32>,
    /// The frame of the second song that follows.
    pub to_frame: usize,
}

/// `None` when the songs are shorter than the plan needs.
pub fn render(plan: &MixPlan, songs: &Songs<'_>) -> Option<Blend> {
    let rate = f64::from(songs.rate);
    let ch = songs.channels;
    let frames = (plan.length() * rate).round() as usize;
    let first = plan.first();
    let nudge = if plan.beats {
        nudge(plan, songs)
    } else {
        silence(songs.to, ch, songs.rate, first.to)
    };

    log::debug!(
        "blend of {:.2} s from {:.2} s into {:.2} s, moved by {:.0} ms, on the beat: {}",
        plan.length(),
        first.from,
        first.to,
        nudge * 1000.0,
        plan.beats
    );
    let to_start = ((first.to + nudge) * rate).round().max(0.0) as usize;
    let to_end = ((plan.last().to + nudge) * rate).round() as usize;
    let from_end = ((plan.last().from - first.from) * rate).round() as usize;
    if to_end * ch > songs.to.len() || from_end * ch > songs.from.len() || frames == 0 {
        return None;
    }
    // A little more than the plan covers, for the places where a jump looks ahead.
    let spare = (rate * 0.05) as usize;
    let to_src = floats(songs.to, ch, to_start, to_end + spare, songs.to_gain);
    let from_src = floats(songs.from, ch, 0, from_end + spare, songs.from_gain);
    let mut from = stretch(&from_src, ch, songs.rate, frames, from_end, |f| {
        (along(&plan.grid, f / rate, |m| m.from) - first.from) * rate
    });
    let mut to = stretch(&to_src, ch, songs.rate, frames, to_end - to_start, |f| {
        (along(&plan.grid, f / rate, |m| m.to) + nudge) * rate - to_start as f64
    });

    let mut out = if plan.beats {
        let beat = plan.length() / (plan.grid.len() - 1) as f64;
        let from_low = low_band(&from, ch, rate);
        let to_low = low_band(&to, ch, rate);
        let swap = (swap_at(plan, &from_low, &to_low, ch, rate) - beat) * rate;
        for f in 0..frames {
            let t = (f as f64 + 0.5) / frames as f64;
            let (_, to_high) = fade(t / OVERLAP);
            let (from_high, _) = fade((t - (1.0 - OVERLAP)) / OVERLAP);
            let (from_bass, to_bass) = fade((f as f64 - swap) / (beat * rate));
            for i in f * ch..(f + 1) * ch {
                let low = from_low[i] * from_bass as f32 + to_low[i] * to_bass as f32;
                let high = (from[i] - from_low[i]) * from_high as f32
                    + (to[i] - to_low[i]) * to_high as f32;
                from[i] = low + high;
            }
        }
        from
    } else if plan.fade_in {
        for f in 0..frames {
            let t = (f as f64 + 0.5) / frames as f64;
            let (leaving, entering) = fade(t);
            for i in f * ch..(f + 1) * ch {
                to[i] = from[i] * leaving as f32 + to[i] * entering as f32;
            }
        }
        to
    } else {
        for f in 0..frames {
            let t = (f as f64 + 0.5) / frames as f64;
            let (leaving, _) = fade((t - 0.4) / 0.6);
            let entering = (f as f64 / (ENTER_SECS * rate)).min(1.0);
            for i in f * ch..(f + 1) * ch {
                to[i] = from[i] * leaving as f32 + to[i] * entering as f32;
            }
        }
        to
    };
    duck(&mut out, ch, (DUCK_SECS * rate) as usize);
    Some(Blend {
        samples: out
            .into_iter()
            .map(|x| (f64::from(x) * FULL_SCALE).round() as i32)
            .collect(),
        to_frame: to_end,
    })
}

/// The bar line where the bass changes hands, in seconds since the blend's start: the middle one,
/// or a later one when the second song's bass is not there yet. A blend without bass sags.
fn swap_at(plan: &MixPlan, from_low: &[f32], to_low: &[f32], ch: usize, rate: f64) -> f64 {
    let last = plan.grid.len() - 1;
    let power = |low: &[f32], bar: usize| {
        let at = |k: usize| ((plan.grid[k.min(last)].at * rate) as usize * ch).min(low.len());
        let part = &low[at(bar)..at(bar + 4)];
        part.iter().map(|x| f64::from(x * x)).sum::<f64>()
    };
    let bar = (last / 2..last)
        .step_by(4)
        .find(|&bar| power(to_low, bar) >= power(from_low, bar) * BASS_SHARE)
        .unwrap_or(last);
    plan.grid[bar].at
}

/// Equal-power gains of the leaving and the entering song.
fn fade(t: f64) -> (f64, f64) {
    let angle = t.clamp(0.0, 1.0) * FRAC_PI_2;
    (angle.cos(), angle.sin())
}

fn along(grid: &[Moment], at: f64, of: fn(&Moment) -> f64) -> f64 {
    let next = grid
        .partition_point(|m| m.at <= at)
        .clamp(1, grid.len() - 1);
    let (a, b) = (&grid[next - 1], &grid[next]);
    of(a) + (of(b) - of(a)) * (at - a.at) / (b.at - a.at)
}

fn floats(pcm: &[i32], ch: usize, from: usize, to: usize, gain: f64) -> Vec<f32> {
    let to = (to * ch).min(pcm.len());
    pcm[(from * ch).min(to)..to]
        .iter()
        .map(|&s| (f64::from(s) / FULL_SCALE * gain) as f32)
        .collect()
}

/// What lies below [`BASS_HZ`]. Filtered forwards and backwards, so it is not shifted in time and
/// the rest of the song is exactly what is left when it is taken away.
fn low_band(pcm: &[f32], ch: usize, rate: f64) -> Vec<f32> {
    let k = (PI * BASS_HZ / rate).tan();
    let norm = 1.0 / (1.0 + SQRT_2 * k + k * k);
    let b0 = k * k * norm;
    let (a1, a2) = (
        2.0 * (k * k - 1.0) * norm,
        (1.0 - SQRT_2 * k + k * k) * norm,
    );
    let mut out = pcm.to_vec();
    let frames = pcm.len() / ch;
    for c in 0..ch {
        for backwards in [false, true] {
            let at = |i: usize| (if backwards { frames - 1 - i } else { i }) * ch + c;
            // As if the first sample had been playing all along.
            let rest = if frames > 0 {
                f64::from(out[at(0)])
            } else {
                0.0
            };
            let (mut z1, mut z2) = (rest * (1.0 - b0), rest * (b0 - a2));
            for i in 0..frames {
                let x = f64::from(out[at(i)]);
                let y = b0 * x + z1;
                z1 = 2.0 * b0 * x - a1 * y + z2;
                z2 = b0 * x - a2 * y;
                out[at(i)] = y as f32;
            }
        }
    }
    out
}

/// Turns the level down smoothly around peaks two loud songs add up to.
fn duck(pcm: &mut [f32], ch: usize, reach: usize) {
    let frames = pcm.len() / ch;
    let reach = reach.max(1);
    let need: Vec<f32> = pcm
        .chunks_exact(ch)
        .map(|frame| {
            let peak = frame.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            if peak > CEILING { CEILING / peak } else { 1.0 }
        })
        .collect();
    if need.iter().all(|&g| g == 1.0) {
        return;
    }
    // The lowest level needed within reach, then the average of that over the same reach.
    let mut lowest = vec![1.0f32; frames];
    let mut queue = std::collections::VecDeque::new();
    for f in 0..frames + reach {
        if f < frames {
            while queue.back().is_some_and(|&b: &usize| need[b] >= need[f]) {
                queue.pop_back();
            }
            queue.push_back(f);
        }
        if f >= reach {
            let centre = f - reach;
            while queue.front().is_some_and(|&b| b + reach < centre) {
                queue.pop_front();
            }
            lowest[centre] = queue.front().map_or(1.0, |&b| need[b]);
        }
    }
    let mut sum = vec![0.0f64; frames + 1];
    for f in 0..frames {
        sum[f + 1] = sum[f] + f64::from(lowest[f]);
    }
    for (f, frame) in pcm.chunks_exact_mut(ch).enumerate() {
        let (lo, hi) = (f.saturating_sub(reach), (f + reach + 1).min(frames));
        let gain = ((sum[hi] - sum[lo]) / (hi - lo) as f64) as f32;
        for x in frame {
            *x = (*x * gain).clamp(-1.0, CEILING);
        }
    }
}

/// Fades out the end of a song that is followed without overlap.
pub fn fade_away(pcm: &mut [i32], ch: usize) {
    let frames = pcm.len() / ch;
    for (f, frame) in pcm.chunks_exact_mut(ch).enumerate() {
        let (gain, _) = fade(((f as f64 + 0.5) / frames as f64 - 0.4) / 0.6);
        for x in frame {
            *x = (f64::from(*x) * gain).round() as i32;
        }
    }
}

/// Digital silence before a song is heard, in seconds from `start`.
pub fn silence(pcm: &[i32], ch: usize, rate: u32, start: f64) -> f64 {
    const QUIET: f64 = 0.003;
    let rate = f64::from(rate);
    let from = (start * rate) as usize * ch;
    let most = (MAX_SILENCE_SECS * rate) as usize * ch;
    let pcm = pcm.get(from..).unwrap_or_default();
    let heard = pcm[..pcm.len().min(most)]
        .iter()
        .position(|&s| (f64::from(s) / FULL_SCALE).abs() > QUIET);
    let at = heard.unwrap_or(0) / ch;
    (at as f64 / rate - 0.015).max(0.0)
}

/// How much later the second song has to come in, in seconds, for its beats to be heard on the
/// first one's. Apple's beats can sit a few milliseconds off the sound, differently per song.
fn nudge(plan: &MixPlan, songs: &Songs<'_>) -> f64 {
    let start = plan.first().from;
    let from: Vec<f64> = plan.grid.iter().map(|m| m.from - start).collect();
    let to: Vec<f64> = plan.grid.iter().map(|m| m.to).collect();
    let off = |pcm: &[i32], beats: &[f64]| beat_offset(pcm, songs.channels, songs.rate, beats);
    match (off(songs.from, &from), off(songs.to, &to)) {
        // Closer than this, nobody hears two beats.
        (Some(a), Some(b)) if (b - a).abs() > 0.004 => b - a,
        _ => 0.0,
    }
}

/// Where the sound's attacks sit relative to `beats`, in seconds, if they agree on one place.
fn beat_offset(pcm: &[i32], ch: usize, rate: u32, beats: &[f64]) -> Option<f64> {
    let hop = (NUDGE_STEP_SECS * f64::from(rate)) as usize;
    let step = hop as f64 / f64::from(rate);
    let until = (beats.last()? + 0.2) * f64::from(rate);
    let frames = (pcm.len() / ch).min(until as usize);
    let level: Vec<f64> = pcm[..frames * ch]
        .chunks_exact(hop * ch)
        .map(|part| {
            let power: f64 = part
                .iter()
                .map(|&s| (f64::from(s) / FULL_SCALE).powi(2))
                .sum();
            (power / part.len() as f64 + 1e-7).ln()
        })
        .collect();
    let rise = |i: usize| {
        let before = level.get(i.wrapping_sub(2)).copied()?;
        Some((level.get(i)? - before).max(0.0))
    };
    let reach = (NUDGE_SECS / step) as i64;
    let score = |shift: i64| -> f64 {
        beats
            .iter()
            .map(|&t| {
                let at = (t / step).round() as i64 + shift;
                let near = [at - 1, at, at + 1];
                let rises = near.map(|i| usize::try_from(i).ok().and_then(rise).unwrap_or(0.0));
                rises.iter().sum::<f64>()
            })
            .sum()
    };
    let scores: Vec<(i64, f64)> = (-reach..=reach).map(|s| (s, score(s))).collect();
    let usual = scores.iter().map(|s| s.1).sum::<f64>() / scores.len() as f64;
    let (shift, top) = scores.into_iter().max_by(|x, y| x.1.total_cmp(&y.1))?;
    (top > usual * NUDGE_CLEAR && shift.abs() < reach).then_some(shift as f64 * step)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// A kick on every beat, `late` seconds behind it, with a chord over it.
    fn song(bpm: f64, secs: f64, late: f64, hz: f64) -> Vec<i32> {
        let rate = f64::from(RATE);
        let beat = 60.0 / bpm;
        (0..(secs * rate) as usize)
            .flat_map(|f| {
                let t = f as f64 / rate;
                let since = (t - late).rem_euclid(beat);
                let kick = (2.0 * PI * 60.0 * since).sin() * (-since * 18.0).exp();
                let chord = (2.0 * PI * hz * t).sin() * 0.12;
                let x = ((kick * 0.6 + chord) * FULL_SCALE * 0.9) as i32;
                [x, x]
            })
            .collect()
    }

    fn grid(from_bpm: f64, to_bpm: f64, start: f64, beats: usize) -> MixPlan {
        let (a, b) = (60.0 / from_bpm, 60.0 / to_bpm);
        let mut at = 0.0;
        let grid = (0..=beats)
            .map(|k| {
                let m = Moment {
                    at,
                    from: start + k as f64 * a,
                    to: k as f64 * b,
                };
                let share = (k as f64 + 0.5) / beats as f64;
                at += a * (1.0 - share) + b * share;
                m
            })
            .collect();
        MixPlan {
            grid,
            beats: true,
            fade_in: false,
        }
    }

    fn songs<'a>(from: &'a [i32], to: &'a [i32]) -> Songs<'a> {
        Songs {
            from,
            to,
            channels: 2,
            rate: RATE,
            from_gain: 1.0,
            to_gain: 1.0,
        }
    }

    #[test]
    fn a_blend_joins_both_untouched_songs_without_a_step() {
        let plan = grid(120.0, 126.0, 0.0, 16);
        let (a, b) = (song(120.0, 12.0, 0.0, 440.0), song(126.0, 12.0, 0.0, 550.0));
        let blend = render(&plan, &songs(&a, &b)).unwrap();
        let near = |x: i32, y: i32| (f64::from(x) - f64::from(y)).abs() / FULL_SCALE;
        // The first frames are the first song's and the last ones lead into the second's.
        for (mixed, dry) in blend.samples.iter().zip(&a).take(40) {
            assert!(near(*mixed, *dry) < 0.003);
        }
        let n = blend.samples.len();
        let end = blend.to_frame * 2;
        for i in 1..=40 {
            assert!(near(blend.samples[n - i], b[end - i]) < 0.003);
        }
        assert_eq!(n / 2, (plan.length() * f64::from(RATE)).round() as usize);
        assert!(render(&plan, &songs(&a[..1_000], &b)).is_none());
    }

    #[test]
    fn the_beats_fall_together_even_when_one_song_is_marked_late() {
        let plan = grid(120.0, 125.0, 0.0, 16);
        let (a, b) = (
            song(120.0, 12.0, 0.0, 440.0),
            song(125.0, 12.0, 0.030, 550.0),
        );
        let late = nudge(&plan, &songs(&a, &b));
        assert!((late - 0.030).abs() < 0.005, "{late}");
        let same = song(125.0, 12.0, 0.0, 550.0);
        assert!(nudge(&plan, &songs(&a, &same)).abs() < 0.005);
    }

    #[test]
    fn only_one_song_has_bass_at_a_time() {
        let plan = grid(120.0, 120.0, 0.0, 16);
        let rate = f64::from(RATE);
        // Steady low tones a third apart, so their levels can be told apart.
        let low = |hz: f64| -> Vec<i32> {
            (0..(10.0 * rate) as usize)
                .flat_map(|f| {
                    let x = (2.0 * PI * hz * f as f64 / rate).sin() * 0.4;
                    [(x * FULL_SCALE) as i32; 2]
                })
                .collect()
        };
        let (a, b) = (low(50.0), low(80.0));
        let blend = render(&plan, &songs(&a, &b)).unwrap();
        let level = |hz: f64, from: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            let n = rate as usize;
            for i in 0..n {
                let x = f64::from(blend.samples[((from * rate) as usize + i) * 2]) / FULL_SCALE;
                let w = 2.0 * PI * hz * i as f64 / rate;
                re += x * w.cos();
                im += x * w.sin();
            }
            2.0 * (re * re + im * im).sqrt() / n as f64
        };
        assert!(level(50.0, 1.5) > 0.35 && level(80.0, 1.5) < 0.06);
        assert!(level(80.0, 5.5) > 0.35 && level(50.0, 5.5) < 0.06);
    }

    #[test]
    fn the_bass_stays_until_the_next_song_has_its_own() {
        let plan = grid(120.0, 120.0, 0.0, 16);
        let frames = 8 * RATE as usize;
        let from = vec![0.5f32; frames * 2];
        // The second song's bass comes in at its third or fourth bar, or after the blend.
        for (secs, bar) in [(0.0, 8), (4.0, 8), (6.0, 12), (9.0, 16)] {
            let quiet = ((secs * f64::from(RATE)) as usize * 2).min(frames * 2);
            let mut to = vec![0.4f32; frames * 2];
            to[..quiet].fill(0.01);
            let at = swap_at(&plan, &from, &to, 2, f64::from(RATE));
            assert_eq!(at, plan.grid[bar].at, "bass from {secs} s");
        }
    }

    #[test]
    fn two_loud_songs_never_clip() {
        let plan = grid(120.0, 120.0, 0.0, 16);
        let loud: Vec<i32> = song(120.0, 10.0, 0.0, 440.0)
            .iter()
            .map(|&s| ((f64::from(s) / FULL_SCALE * 1.6).clamp(-1.0, 0.999) * FULL_SCALE) as i32)
            .collect();
        let blend = render(&plan, &songs(&loud, &loud)).unwrap();
        let middle = &blend.samples[blend.samples.len() / 4..blend.samples.len() * 3 / 4];
        let peak = middle
            .iter()
            .map(|s| f64::from(*s).abs())
            .fold(0.0, f64::max)
            / FULL_SCALE;
        assert!(peak <= 0.9991 && peak > 0.8, "{peak}");
    }

    #[test]
    fn a_dying_ending_leaves_the_next_song_untouched() {
        let silence = vec![0i32; 2 * 4 * RATE as usize];
        let b = song(100.0, 8.0, 0.0, 330.0);
        let plan = MixPlan {
            grid: vec![
                Moment {
                    at: 0.0,
                    from: 190.0,
                    to: 0.5,
                },
                Moment {
                    at: 3.0,
                    from: 193.0,
                    to: 3.5,
                },
            ],
            beats: false,
            fade_in: false,
        };
        let blend = render(&plan, &songs(&silence, &b)).unwrap();
        let start = RATE as usize / 2 * 2;
        let settled = 1_000;
        for i in (settled..blend.samples.len()).step_by(97) {
            assert!((blend.samples[i] - b[start + i]).abs() < 512);
        }
    }

    #[test]
    fn an_abrupt_ending_crossfades_smoothly_without_jumping() {
        let a = song(100.0, 6.0, 0.0, 220.0);
        let b = song(140.0, 6.0, 0.0, 440.0);
        let plan = MixPlan {
            grid: vec![
                Moment {
                    at: 0.0,
                    from: 190.0,
                    to: 0.0,
                },
                Moment {
                    at: 3.5,
                    from: 193.5,
                    to: 3.5,
                },
            ],
            beats: false,
            fade_in: true,
        };
        let blend = render(&plan, &songs(&a, &b)).unwrap();
        let near = |x: i32, y: i32| (f64::from(x) - f64::from(y)).abs() / FULL_SCALE;
        for (mixed, dry) in blend.samples.iter().zip(&a).take(32) {
            assert!(near(*mixed, *dry) < 0.02);
        }
        let n = blend.samples.len();
        let end = blend.to_frame * 2;
        for i in 1..=32 {
            assert!(near(blend.samples[n - i], b[end - i]) < 0.02);
        }
    }
}
