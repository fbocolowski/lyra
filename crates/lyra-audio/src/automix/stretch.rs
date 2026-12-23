//! Plays a song faster or slower without changing its pitch.
//!
//! The song is copied sample for sample. When it has drifted from where it should be, it jumps a
//! few milliseconds to a place where the waveform continues the same way, under a short crossfade.
//! A blend needs one or two jumps a second.

/// How far the song may drift before it jumps, and how far around the wanted place it looks.
const DRIFT_SECS: f64 = 0.006;
const REACH_SECS: f64 = 0.010;
/// Length of the crossfade at a jump.
const SPLICE_SECS: f64 = 0.024;
/// How far ahead of a jump the best moment for it is looked for, and in what steps.
const HOP_SECS: f64 = 0.060;
const STEP_SECS: f64 = 0.006;
/// The last jump has to land exactly, so it gets more moments to choose from.
const LANDING_SECS: f64 = 0.400;
/// Rate the waveforms are first compared at.
const COARSE_HZ: u32 = 11_025;

/// `frames` frames of `src`, starting at its first one and ending at `src_end`. `at` gives the
/// place in `src`, in frames, that belongs at each output frame.
pub fn stretch(
    src: &[f32],
    channels: usize,
    rate: u32,
    frames: usize,
    src_end: usize,
    at: impl Fn(f64) -> f64,
) -> Vec<f32> {
    let secs = |s: f64| (s * f64::from(rate)).round() as usize;
    let (hop, step, splice) = (
        secs(HOP_SECS),
        secs(STEP_SECS).max(1),
        secs(SPLICE_SECS).max(1),
    );
    let total = src.len() / channels;
    let wave = Wave::new(src, channels, rate);
    let landing = src_end as i64 - frames as i64;
    let reach = secs(REACH_SECS) as i64;

    let mut out = Vec::with_capacity(frames * channels);
    // The song plays from `offset` frames ahead of the output.
    let mut offset = 0i64;
    let mut done = 0usize;
    while done < frames {
        let left = frames - done;
        let last = left <= secs(LANDING_SECS);
        let ahead = (done + hop).min(frames);
        let want = if last {
            landing
        } else {
            (at(ahead as f64) - ahead as f64).round() as i64
        };
        let settled = if last {
            want == offset
        } else {
            (want - offset).abs() <= secs(DRIFT_SECS) as i64
        };
        if settled || left < splice {
            let until = if last { frames } else { ahead };
            copy(src, channels, total, offset, done, until, &mut out);
            done = until;
            continue;
        }
        let window = if last { left - splice } else { hop };
        let moments = (done..=done + window).step_by(step);
        let reach = if last { 0 } else { reach };
        let jump = wave.best_jump(moments, offset, want, reach, splice);
        copy(src, channels, total, offset, done, jump.at, &mut out);
        // Alike waveforms add up in amplitude, unrelated ones in power.
        let alike = jump.alike.clamp(0.0, 1.0);
        for i in 0..splice {
            let x = (i as f64 + 0.5) / splice as f64;
            let fade_in = 0.5 - 0.5 * (std::f64::consts::PI * x).cos();
            let fade_out = 1.0 - fade_in;
            let level =
                (fade_in * fade_in + fade_out * fade_out + 2.0 * alike * fade_in * fade_out).sqrt();
            let (old, new) = (frame(jump.at + i, offset, total), {
                frame(jump.at + i, jump.offset, total)
            });
            for c in 0..channels {
                let sample = |f: Option<usize>| f.map_or(0.0, |f| f64::from(src[f * channels + c]));
                let mixed = sample(old) * fade_out + sample(new) * fade_in;
                out.push((mixed / level) as f32);
            }
        }
        offset = jump.offset;
        done = jump.at + splice;
    }
    out
}

fn frame(at: usize, offset: i64, total: usize) -> Option<usize> {
    usize::try_from(at as i64 + offset)
        .ok()
        .filter(|&f| f < total)
}

fn copy(
    src: &[f32],
    channels: usize,
    total: usize,
    offset: i64,
    from: usize,
    to: usize,
    out: &mut Vec<f32>,
) {
    for at in from..to {
        match frame(at, offset, total) {
            Some(f) => out.extend_from_slice(&src[f * channels..(f + 1) * channels]),
            None => out.extend(std::iter::repeat_n(0.0, channels)),
        }
    }
}

struct Jump {
    at: usize,
    offset: i64,
    /// Correlation of the two waveforms under the crossfade.
    alike: f64,
}

/// The song in mono, at full rate and at a low one for searching.
struct Wave {
    full: Vec<f32>,
    coarse: Vec<f32>,
    /// Full-rate frames per coarse frame.
    ratio: usize,
}

impl Wave {
    fn new(src: &[f32], channels: usize, rate: u32) -> Self {
        let full: Vec<f32> = src
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect();
        let ratio = (rate / COARSE_HZ).max(1) as usize;
        let coarse = full
            .chunks(ratio)
            .map(|c| c.iter().sum::<f32>() / c.len() as f32)
            .collect();
        Self {
            full,
            coarse,
            ratio,
        }
    }

    /// The moment and offset, within `reach` of `want`, that hide a jump from `offset` best.
    fn best_jump(
        &self,
        moments: impl Iterator<Item = usize>,
        offset: i64,
        want: i64,
        reach: i64,
        splice: usize,
    ) -> Jump {
        let ratio = self.ratio as i64;
        let steps = reach / ratio;
        let mut best = (f64::MIN, 0, want);
        for at in moments {
            let old = at as i64 + offset;
            for k in -steps..=steps {
                let new_offset = want + k * ratio;
                let new = at as i64 + new_offset;
                let alike =
                    correlation(&self.coarse, old / ratio, new / ratio, splice / self.ratio);
                // Between equals, the closer one keeps better time.
                let score = alike - 0.08 * (k as f64 / steps.max(1) as f64).abs();
                if score > best.0 {
                    best = (score, at, new_offset);
                }
            }
        }
        let (_, at, coarse_offset) = best;
        let fine = if reach == 0 { 0 } else { ratio };
        let (alike, offset) = (-fine..=fine)
            .map(|k| {
                let new = at as i64 + coarse_offset + k;
                let alike = correlation(&self.full, at as i64 + offset, new, splice);
                (alike, coarse_offset + k)
            })
            .max_by(|x, y| x.0.total_cmp(&y.0))
            .unwrap_or((0.0, want));
        Jump { at, offset, alike }
    }
}

/// How alike `len` samples from `a` and from `b` are, `-1.0..=1.0`. Zero where the song has none.
fn correlation(wave: &[f32], a: i64, b: i64, len: usize) -> f64 {
    let slice = |from: i64| {
        let from = usize::try_from(from).ok()?;
        wave.get(from..from + len)
    };
    let (Some(a), Some(b)) = (slice(a), slice(b)) else {
        return 0.0;
    };
    let (mut ab, mut aa, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    let power = f64::from(aa) * f64::from(bb);
    // Silence hides any jump.
    if power < 1e-14 {
        return 1.0;
    }
    f64::from(ab) / power.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const RATE: u32 = 44_100;

    fn tone(hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let x = (TAU * hz * i as f64 / f64::from(RATE)).sin() as f32 * 0.5;
                [x, x]
            })
            .collect()
    }

    /// Four seconds of `src` played in the time of `frames`.
    fn squeeze(src: &[f32], frames: usize) -> Vec<f32> {
        let end = src.len() / 2;
        let slope = end as f64 / frames as f64;
        stretch(src, 2, RATE, frames, end, |t| t * slope)
    }

    fn crossings(pcm: &[f32]) -> usize {
        let left: Vec<f32> = pcm.iter().copied().step_by(2).collect();
        left.windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count()
    }

    #[test]
    fn at_the_same_tempo_it_is_a_copy() {
        let src = tone(440.0, RATE as usize);
        assert!(squeeze(&src, RATE as usize) == src);
    }

    #[test]
    fn the_length_changes_and_the_pitch_and_level_do_not() {
        let src = tone(330.0, 4 * RATE as usize);
        for frames in [180_000usize, 172_000, 164_000] {
            let out = squeeze(&src, frames);
            assert_eq!(out.len(), frames * 2);
            let hz = crossings(&out) as f64 * f64::from(RATE) / frames as f64;
            assert!((hz - 330.0).abs() < 1.5, "{hz} Hz in {frames} frames");
            // No jump shows as a step or a dip.
            let step = out
                .windows(4)
                .map(|w| (w[2] - w[0]).abs())
                .fold(0.0, f32::max);
            assert!(step < 0.027, "a step of {step}");
            for part in out.as_chunks::<4_410>().0 {
                let peak = part.iter().fold(0.0f32, |m, x| m.max(x.abs()));
                assert!((0.45..0.55).contains(&peak), "a level of {peak}");
            }
        }
    }

    #[test]
    fn it_starts_and_lands_on_the_exact_samples() {
        // Noise has no two alike places, so any slip would show.
        let mut x = 1u32;
        let src: Vec<f32> = (0..2 * 4 * RATE as usize)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x as i32 as f32) / i32::MAX as f32 * 0.5
            })
            .collect();
        let out = squeeze(&src, 170_000);
        assert_eq!(out[..200], src[..200]);
        assert_eq!(out[out.len() - 200..], src[src.len() - 200..]);
    }

    #[test]
    fn beats_stay_where_they_belong() {
        // Clicks half a second apart, moved to 0.47 s.
        let mut src = vec![0.0f32; 2 * 4 * RATE as usize];
        for k in 0..8 {
            let at = k * RATE as usize / 2 + 2_000;
            for i in 0..400 {
                let x = (1.0 - i as f32 / 400.0) * (i as f32 * 0.4).sin() * 0.8;
                src[(at + i) * 2] = x;
                src[(at + i) * 2 + 1] = x;
            }
        }
        let frames = (4.0 * 0.94 * f64::from(RATE)) as usize;
        let out = squeeze(&src, frames);
        for k in 0..8 {
            let expected = (k as f64 * f64::from(RATE) / 2.0 + 2_000.0) * 0.94;
            let around = expected as usize - 1_500..expected as usize + 1_500;
            let click = around.clone().find(|&f| out[f * 2].abs() > 0.2);
            let off = click.expect("the click is there") as f64 - expected;
            assert!(
                off.abs() < 0.017 * f64::from(RATE),
                "beat {k} is {off} frames off"
            );
        }
    }
}
