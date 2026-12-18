//! Ten-band graphic equalizer: a preamp and RBJ peaking biquads on f64.

/// Centre frequencies of the ISO octave bands, in Hz.
pub const EQ_BANDS_HZ: [f64; 10] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// One octave wide at the -3 dB points of the boost.
const Q: f64 = std::f64::consts::SQRT_2;
/// Gains are clamped to ±24 dB; non-finite values count as 0 dB.
const MAX_DB: f32 = 24.0;
/// Full scale of the signed 32-bit samples. A power of two, so scaling is exact.
const SCALE: f64 = 2_147_483_648.0;
/// Maximum interleaved channels processed by one equalizer instance (up to 7.1).
const MAX_CHANNELS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Equalizer {
    pub preamp_db: f32,
    /// Gains for [`EQ_BANDS_HZ`], in dB.
    pub bands_db: [f32; 10],
}

impl Equalizer {
    /// True when every gain is 0 dB; such an equalizer leaves samples untouched.
    pub fn is_flat(&self) -> bool {
        db(self.preamp_db) == 0.0 && self.bands_db.iter().all(|&g| db(g) == 0.0)
    }
}

fn db(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value.clamp(-MAX_DB, MAX_DB))
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    /// Transposed direct form II state, per channel.
    state: [[f64; 2]; MAX_CHANNELS],
}

impl Biquad {
    /// RBJ Audio EQ Cookbook peaking filter. At 0 dB the numerator equals the
    /// denominator, so the filter is an exact identity even in floating point.
    fn peaking(rate: u32, freq: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
        let alpha = w0.sin() / (2.0 * Q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: -2.0 * cos / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha / a) / a0,
            state: [[0.0; 2]; MAX_CHANNELS],
        }
    }

    #[inline]
    fn run(&mut self, channel: usize, x: f64) -> f64 {
        let s = &mut self.state[channel];
        let y = self.b0 * x + s[0];
        s[0] = self.b1 * x - self.a1 * y + s[1];
        s[1] = self.b2 * x - self.a2 * y;
        y
    }
}

/// Filter state for one interleaved stereo stream at a fixed rate.
/// Changing the settings keeps the state of bands that stay active, so live
/// adjustments do not click.
#[derive(Debug)]
pub struct EqFilter {
    rate: u32,
    preamp: f64,
    bands: [Biquad; 10],
    active: [bool; 10],
    enabled: bool,
}

impl EqFilter {
    /// A bypassed filter.
    pub fn new(rate: u32) -> Self {
        Self {
            rate,
            preamp: 1.0,
            bands: [Biquad::default(); 10],
            active: [false; 10],
            enabled: false,
        }
    }

    /// Applies new settings. None, or a flat equalizer, is an exact bypass.
    pub fn set(&mut self, eq: Option<&Equalizer>) {
        let Some(eq) = eq.filter(|eq| !eq.is_flat()) else {
            self.enabled = false;
            return;
        };
        let was_enabled = self.enabled;
        self.enabled = true;
        self.preamp = 10f64.powf(db(eq.preamp_db) / 20.0);
        for (i, (&freq, &gain)) in EQ_BANDS_HZ.iter().zip(&eq.bands_db).enumerate() {
            let gain = db(gain);
            // Skip 0 dB bands and bands at or above Nyquist (low sample rates).
            let active = gain != 0.0 && freq * 2.0 < f64::from(self.rate);
            let state = if was_enabled && self.active[i] {
                self.bands[i].state
            } else {
                [[0.0; 2]; MAX_CHANNELS]
            };
            if active {
                self.bands[i] = Biquad {
                    state,
                    ..Biquad::peaking(self.rate, freq, gain)
                };
            }
            self.active[i] = active;
        }
    }

    pub fn is_bypassed(&self) -> bool {
        !self.enabled
    }

    /// Filters interleaved stereo full-scale i32 samples in place, clipping
    /// at full scale. A bypassed filter does not touch the samples.
    pub fn process(&mut self, samples: &mut [i32]) {
        self.process_channels(samples, 2);
    }

    /// Filters interleaved full-scale i32 samples with `channels` (1..=8) per
    /// frame in place, clipping at full scale.
    pub fn process_channels(&mut self, samples: &mut [i32], channels: usize) {
        if !self.enabled || channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        for frame in samples.chunks_exact_mut(channels) {
            for (channel, sample) in frame.iter_mut().enumerate() {
                let mut x = f64::from(*sample) / SCALE * self.preamp;
                for (band, _) in self.bands.iter_mut().zip(self.active).filter(|(_, a)| *a) {
                    x = band.run(channel, x);
                }
                *sample = (x * SCALE)
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                    as i32;
            }
        }
    }
}
