//! Look-ahead peak limiter gain for the equalizer.
//!
//! [`LimiterGain`] turns the peak of every frame into the gain that frame needs to stay under
//! the ceiling, known `lookahead` frames before the frame is due. That head start lets the gain
//! slide down ahead of a peak, so the waveform is scaled and never cut:
//!
//! 1. A sliding minimum keeps the gain down for the look-ahead plus [`HOLD_SECS`], longer than
//!    half a cycle of the lowest bass, so the gain does not follow the waveform itself.
//! 2. The envelope drops at once and recovers over [`RELEASE_SECS`], but only up to a slow
//!    average of the reduction. A single drum hit recovers quickly; a master that is hot
//!    throughout settles at a steady level and does not pump.
//! 3. Two moving averages, together one look-ahead long, turn the drops into smooth ramps.
//!    Every value they average already allows for the frame that is due, so the average does too.
//!
//! The averages are integer sums, so a limiter with nothing to do returns exactly 1.0.

/// How long the gain stays down after a peak: half a cycle at about 17 Hz.
const HOLD_SECS: f64 = 0.030;
/// Recovery after an isolated peak.
const RELEASE_SECS: f64 = 0.150;
/// Recovery while the equalizer is being switched off.
const RELAX_SECS: f64 = 0.020;
/// How fast the slow average follows sustained reduction down, and back up.
const SUSTAIN_ATTACK_SECS: f64 = 0.250;
const SUSTAIN_RELEASE_SECS: f64 = 3.0;
/// Gains this close to 1.0 become exactly 1.0.
const SETTLED: f64 = 1e-6;
/// Fixed-point 1.0 for the envelope. Rounding is towards more reduction.
const ONE: u32 = 1 << 31;

/// Per-frame coefficient of a one-pole smoother with time constant `secs`.
pub(crate) fn smoothing(rate: f64, secs: f64) -> f64 {
    1.0 - (-1.0 / (rate * secs)).exp()
}

/// Smallest of the last `window` values, in constant amortized time.
#[derive(Debug)]
struct SlidingMin {
    /// `(time, value)` with rising values: each entry is the minimum once the earlier ones expire.
    ring: Vec<(u32, u32)>,
    head: usize,
    len: usize,
    window: u32,
    now: u32,
}

impl SlidingMin {
    fn new(window: usize) -> Self {
        Self {
            ring: vec![(0, ONE); window.next_power_of_two()],
            head: 0,
            len: 0,
            window: window as u32,
            now: 0,
        }
    }

    #[inline(always)]
    fn push(&mut self, value: u32) -> u32 {
        let mask = self.ring.len() - 1;
        self.now = self.now.wrapping_add(1);
        if self.len > 0 && self.now.wrapping_sub(self.ring[self.head & mask].0) >= self.window {
            self.head = self.head.wrapping_add(1);
            self.len -= 1;
        }
        while self.len > 0 && self.ring[(self.head + self.len - 1) & mask].1 >= value {
            self.len -= 1;
        }
        self.ring[(self.head + self.len) & mask] = (self.now, value);
        self.len += 1;
        self.ring[self.head & mask].1
    }
}

#[derive(Debug)]
struct MovingSum {
    ring: Vec<u64>,
    at: usize,
    sum: u64,
}

impl MovingSum {
    fn new(len: usize, value: u64) -> Self {
        Self {
            ring: vec![value; len],
            at: 0,
            sum: value * len as u64,
        }
    }

    #[inline(always)]
    fn push(&mut self, value: u64) -> u64 {
        self.sum = self.sum + value - std::mem::replace(&mut self.ring[self.at], value);
        self.at += 1;
        if self.at == self.ring.len() {
            self.at = 0;
        }
        self.sum
    }
}

#[derive(Debug)]
pub(crate) struct LimiterGain {
    lowest: SlidingMin,
    envelope: f64,
    sustained: f64,
    ramps: [MovingSum; 2],
    /// Sum of the second ramp when nothing is reduced.
    unity: u64,
    release: f64,
    relax: f64,
    sustain_attack: f64,
    sustain_release: f64,
}

impl LimiterGain {
    pub fn new(rate: u32, lookahead: usize) -> Self {
        let rate = f64::from(rate);
        // Averages of `a` and `b` values reach back over `a + b - 1` frames in total.
        let first = lookahead / 2 + 1;
        let second = lookahead + 2 - first;
        let one = u64::from(ONE);
        Self {
            lowest: SlidingMin::new(lookahead + 1 + (rate * HOLD_SECS) as usize),
            envelope: 1.0,
            sustained: 1.0,
            ramps: [
                MovingSum::new(first, one),
                MovingSum::new(second, one * first as u64),
            ],
            unity: one * (first * second) as u64,
            release: smoothing(rate, RELEASE_SECS),
            relax: smoothing(rate, RELAX_SECS),
            sustain_attack: smoothing(rate, SUSTAIN_ATTACK_SECS),
            sustain_release: smoothing(rate, SUSTAIN_RELEASE_SECS),
        }
    }

    /// Takes the highest gain (at most 1.0) the newest frame can play at, and returns the gain
    /// for the frame `lookahead` frames before it. `relax` lets go quickly.
    #[inline(always)]
    pub fn push(&mut self, allowed: f64, relax: bool) -> f64 {
        let lowest = self.lowest.push((allowed * f64::from(ONE)) as u32);
        let lowest = f64::from(lowest) / f64::from(ONE);
        let (towards, speed) = if relax {
            self.sustained = 1.0;
            (lowest, self.relax)
        } else {
            let speed = if lowest < self.sustained {
                self.sustain_attack
            } else {
                self.sustain_release
            };
            self.sustained = settle(self.sustained + (lowest - self.sustained) * speed);
            (lowest.min(self.sustained), self.release)
        };
        if lowest < self.envelope {
            self.envelope = lowest;
        } else if towards > self.envelope {
            self.envelope = settle(self.envelope + (towards - self.envelope) * speed);
        }
        let mut sum = (self.envelope * f64::from(ONE)) as u64;
        for ramp in &mut self.ramps {
            sum = ramp.push(sum);
        }
        if sum == self.unity {
            1.0
        } else {
            sum as f64 / self.unity as f64
        }
    }

    /// Forgets how much the audio needed so far, for example because the curve changed.
    pub fn forget_sustained(&mut self) {
        self.sustained = 1.0;
    }

    /// True once every gain still to come is 1.0, as long as nothing louder arrives.
    pub fn is_unity(&self) -> bool {
        self.envelope == 1.0 && self.ramps[1].sum == self.unity
    }
}

#[inline(always)]
fn settle(gain: f64) -> f64 {
    if 1.0 - gain < SETTLED { 1.0 } else { gain }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_minimum_matches_a_plain_search() {
        for window in [1, 2, 7, 64, 100] {
            let mut min = SlidingMin::new(window);
            let values: Vec<u32> = (0..2_000u32)
                .map(|i| i.wrapping_mul(2_654_435_761) >> 20)
                .collect();
            for (i, &value) in values.iter().enumerate() {
                let recent = &values[(i + 1).saturating_sub(window)..=i];
                assert_eq!(
                    min.push(value),
                    *recent.iter().min().unwrap(),
                    "{window} {i}"
                );
            }
        }
    }

    #[test]
    fn gain_never_exceeds_what_the_frame_allows_and_never_steps() {
        const LOOKAHEAD: usize = 240;
        let mut limiter = LimiterGain::new(48_000, LOOKAHEAD);
        // Silence, sparse single-frame peaks, a dense loud part, silence.
        let mut seed = 1u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f64::from(seed) / f64::from(u32::MAX)
        };
        let allowed: Vec<f64> = (0..48_000 * 4)
            .map(|i| match i / 48_000 {
                1 if i % 5_003 == 0 => 0.2 + 0.8 * random(),
                2 => 0.3 + 0.7 * random(),
                _ => 1.0,
            })
            .collect();
        let gains: Vec<f64> = allowed.iter().map(|&a| limiter.push(a, false)).collect();
        for (frame, &gain) in gains[LOOKAHEAD..].iter().enumerate() {
            assert!(gain <= allowed[frame] + 1e-6, "{frame}: {gain}");
        }
        for pair in gains.windows(2) {
            assert!((pair[1] - pair[0]).abs() < 2.0 / LOOKAHEAD as f64);
        }
    }

    #[test]
    fn idle_limiter_is_exactly_unity_and_returns_to_it() {
        let mut limiter = LimiterGain::new(44_100, 220);
        for _ in 0..10_000 {
            assert_eq!(limiter.push(1.0, false), 1.0);
        }
        limiter.push(0.25, false);
        assert!(!limiter.is_unity());
        let frames = (0..44_100).take_while(|_| {
            limiter.push(1.0, true);
            !limiter.is_unity()
        });
        assert!(frames.count() < 44_100 / 2);
        assert_eq!(limiter.push(1.0, true), 1.0);
    }

    #[test]
    fn sustained_reduction_settles_and_an_isolated_peak_recovers_fast() {
        let rate = 48_000;
        // A kick on every beat: the gain moves by less than 1.5 dB between beats.
        let mut limiter = LimiterGain::new(rate, 240);
        let beat = 24_000;
        let gains: Vec<f64> = (0..beat * 20)
            .map(|i| limiter.push(if i % beat < 6_000 { 0.5 } else { 1.0 }, false))
            .collect();
        let settled = &gains[beat * 10..];
        let swing = settled.iter().fold(0.0f64, |m, &g| m.max(g)) / 0.5;
        assert!(20.0 * swing.log10() < 1.5, "{swing}");

        // One peak in quiet audio: back within 1 dB after half a second.
        let mut limiter = LimiterGain::new(rate, 240);
        limiter.push(0.5, false);
        let after = (0..rate / 2)
            .map(|_| limiter.push(1.0, false))
            .last()
            .unwrap();
        assert!(20.0 * after.log10() > -1.0, "{after}");
    }
}
