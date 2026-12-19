//! Ten-band graphic equalizer: a preamp and RBJ peaking biquads on f64.

/// Centre frequencies of the ISO octave bands, in Hz.
pub const EQ_BANDS_HZ: [f64; 10] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// One octave wide at the -3 dB points of the boost.
const Q: f64 = std::f64::consts::SQRT_2;
/// Gains are clamped to ±24 dB; non-finite values count as 0 dB.
const MAX_DB: f32 = 24.0;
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
    neg_a1: f64,
    neg_a2: f64,
    /// Transposed direct form II state stored as `[z0, z1]` across up to 8 channels
    /// so L/R states are contiguous for the stereo fast path.
    state: [[f64; MAX_CHANNELS]; 2],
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
            neg_a1: 2.0 * cos / a0,
            neg_a2: -(1.0 - alpha / a) / a0,
            state: [[0.0; MAX_CHANNELS]; 2],
        }
    }

    #[inline(always)]
    fn step_stereo(&mut self, [x0, x1]: [f64; 2]) -> [f64; 2] {
        let (z00, z01) = (self.state[0][0], self.state[0][1]);
        let (z10, z11) = (self.state[1][0], self.state[1][1]);
        let (y0, y1) = (self.b0 * x0 + z00, self.b0 * x1 + z01);
        self.state[0][0] = self.b1 * x0 + self.neg_a1 * y0 + z10;
        self.state[0][1] = self.b1 * x1 + self.neg_a1 * y1 + z11;
        self.state[1][0] = self.b2 * x0 + self.neg_a2 * y0;
        self.state[1][1] = self.b2 * x1 + self.neg_a2 * y1;
        [y0, y1]
    }

    #[inline(always)]
    fn step_channel(&mut self, channel: usize, x: f64) -> f64 {
        let z0 = self.state[0][channel];
        let z1 = self.state[1][channel];
        let y = self.b0 * x + z0;
        self.state[0][channel] = self.b1 * x + self.neg_a1 * y + z1;
        self.state[1][channel] = self.b2 * x + self.neg_a2 * y;
        y
    }
}

#[inline(always)]
fn round_i32(x: f64) -> i32 {
    // Inline branchless round-half-away-from-zero with Rust's saturating float-to-int cast
    // avoids libm `round@PLT` calls on baseline x86_64 while clamping to [i32::MIN, i32::MAX].
    (x + 0.5_f64.copysign(x)) as i32
}

/// Filter state for one interleaved stereo stream at a fixed rate.
/// Changing the settings keeps the state of bands that stay active, so live
/// adjustments do not click.
#[derive(Debug)]
pub struct EqFilter {
    rate: u32,
    preamp: f64,
    active_bands: [Biquad; 10],
    band_index: [u8; 10],
    active_len: usize,
    enabled: bool,
}

impl EqFilter {
    /// A bypassed filter.
    pub fn new(rate: u32) -> Self {
        Self {
            rate,
            preamp: 1.0,
            active_bands: [Biquad::default(); 10],
            band_index: [0; 10],
            active_len: 0,
            enabled: false,
        }
    }

    /// Applies new settings. None, or a flat equalizer, is an exact bypass.
    pub fn set(&mut self, eq: Option<&Equalizer>) {
        let Some(eq) = eq.filter(|eq| !eq.is_flat()) else {
            self.enabled = false;
            self.active_len = 0;
            return;
        };
        let mut prev_state = [[[0.0; MAX_CHANNELS]; 2]; 10];
        if self.enabled {
            for slot in 0..self.active_len {
                prev_state[usize::from(self.band_index[slot])] = self.active_bands[slot].state;
            }
        }
        let preamp = 10f64.powf(db(eq.preamp_db) / 20.0);
        let mut count = 0usize;
        for (i, (&freq, &gain)) in EQ_BANDS_HZ.iter().zip(&eq.bands_db).enumerate() {
            let gain = db(gain);
            // Skip 0 dB bands and bands at or above Nyquist (low sample rates).
            if gain != 0.0 && freq * 2.0 < f64::from(self.rate) {
                self.active_bands[count] = Biquad {
                    state: prev_state[i],
                    ..Biquad::peaking(self.rate, freq, gain)
                };
                self.band_index[count] = i as u8;
                count += 1;
            }
        }
        self.preamp = preamp;
        self.active_len = count;
        self.enabled = preamp != 1.0 || count > 0;
    }

    pub fn is_bypassed(&self) -> bool {
        !self.enabled
    }

    #[inline(always)]
    pub(crate) fn filter_frame(&mut self, frame: [i32; 2]) -> [i32; 2] {
        let mut x = [
            f64::from(frame[0]) * self.preamp,
            f64::from(frame[1]) * self.preamp,
        ];
        for band in &mut self.active_bands[..self.active_len] {
            x = band.step_stereo(x);
        }
        [round_i32(x[0]), round_i32(x[1])]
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
        if channels == 2 {
            for frame in samples.as_chunks_mut::<2>().0 {
                *frame = self.filter_frame(*frame);
            }
            return;
        }
        for frame in samples.chunks_exact_mut(channels) {
            for (channel, sample) in frame.iter_mut().enumerate() {
                let mut x = f64::from(*sample) * self.preamp;
                for band in &mut self.active_bands[..self.active_len] {
                    x = band.step_channel(channel, x);
                }
                *sample = round_i32(x);
            }
        }
    }

    /// Filters stereo frames directly into packed S32LE output slots on the RT path.
    pub(crate) fn process_to_le_bytes(&mut self, frames: &[[i32; 2]], out: &mut [[u8; 8]]) {
        debug_assert_eq!(frames.len(), out.len());
        for (&frame, slot) in frames.iter().zip(out) {
            let [l, r] = self.filter_frame(frame);
            *slot = (u64::from(l as u32) | (u64::from(r as u32) << 32)).to_le_bytes();
        }
    }
}
