//! Real-time stereo Mid/Side band-split vocal reduction ("Sing-Along" mode).
//!
//! Splits stereo `(L, R)` into `Mid = 0.5 * (L + R)` and `Side = 0.5 * (L - R)`, then divides
//! `Mid` into three phase-aligned bands using 4th-order Linkwitz-Riley (LR4 = cascaded 2nd-order
//! Butterworth) crossovers at 180 Hz and 4500 Hz with matching 2nd-order all-pass alignment on
//! `Low` and `Side`:
//! - Low (`< 180 Hz`): preserved 100% (keeps kick drum and bass tight and centered).
//! - Vocal band (`180 Hz – 4500 Hz`): attenuated smoothly toward `vocal_level` (`0.0..=1.0`).
//! - High (`> 4500 Hz`): mostly preserved (keeps cymbals and air natural).
//!
//! Bypasses with zero cost when `enabled == false` (after smooth ramp-out) OR on mono /
//! multichannel surround (`channels != 2`) streams.

use lyra_core::SingAlongSettings;

use crate::mixer::soft_clip_to_i32;

const FULL_SCALE: f64 = 2_147_483_648.0;
const LOW_CROSSOVER_HZ: f64 = 180.0;
const HIGH_CROSSOVER_HZ: f64 = 4_500.0;
/// Exponential parameter-smoothing time constant (~20 ms) for click-free slider drags and toggles.
const SMOOTH_TAU_SECS: f64 = 0.020;

#[derive(Clone, Copy, Debug, Default)]
struct ScalarBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    neg_a1: f64,
    neg_a2: f64,
    z0: f64,
    z1: f64,
}

impl ScalarBiquad {
    /// 2nd-order Butterworth low-pass (two cascaded = LR4 low-pass).
    fn butterworth_lp2(rate: f64, cutoff_hz: f64) -> Self {
        let k = (std::f64::consts::PI * cutoff_hz / rate).tan();
        let k2 = k * k;
        let sqrt2_k = std::f64::consts::SQRT_2 * k;
        let a0 = 1.0 + sqrt2_k + k2;
        Self {
            b0: k2 / a0,
            b1: 2.0 * k2 / a0,
            b2: k2 / a0,
            neg_a1: -2.0 * (k2 - 1.0) / a0,
            neg_a2: -(1.0 - sqrt2_k + k2) / a0,
            z0: 0.0,
            z1: 0.0,
        }
    }

    /// 2nd-order Butterworth high-pass (two cascaded = LR4 high-pass).
    fn butterworth_hp2(rate: f64, cutoff_hz: f64) -> Self {
        let k = (std::f64::consts::PI * cutoff_hz / rate).tan();
        let k2 = k * k;
        let sqrt2_k = std::f64::consts::SQRT_2 * k;
        let a0 = 1.0 + sqrt2_k + k2;
        Self {
            b0: 1.0 / a0,
            b1: -2.0 / a0,
            b2: 1.0 / a0,
            neg_a1: -2.0 * (k2 - 1.0) / a0,
            neg_a2: -(1.0 - sqrt2_k + k2) / a0,
            z0: 0.0,
            z1: 0.0,
        }
    }

    /// Exact discrete-time 2nd-order Butterworth all-pass matching `LP4(z) + HP4(z)`.
    /// Has flat unity magnitude `|H(e^{jw})| == 1.0` at every frequency.
    fn butterworth_ap2(rate: f64, cutoff_hz: f64) -> Self {
        let k = (std::f64::consts::PI * cutoff_hz / rate).tan();
        let k2 = k * k;
        let sqrt2_k = std::f64::consts::SQRT_2 * k;
        let a0 = 1.0 + sqrt2_k + k2;
        let a1 = 2.0 * (k2 - 1.0) / a0;
        let a2 = (1.0 - sqrt2_k + k2) / a0;
        Self {
            b0: a2,
            b1: a1,
            b2: 1.0,
            neg_a1: -a1,
            neg_a2: -a2,
            z0: 0.0,
            z1: 0.0,
        }
    }

    #[inline(always)]
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z0;
        self.z0 = self.b1 * x + self.neg_a1 * y + self.z1;
        self.z1 = self.b2 * x + self.neg_a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z0 = 0.0;
        self.z1 = 0.0;
    }
}

/// Real-time stereo Mid/Side vocal reducer for Sing-Along mode.
#[derive(Clone, Debug)]
pub struct VocalReducer {
    enabled: bool,
    target_vocal_gain: f64,
    current_vocal_gain: f64,
    target_mix: f64,
    current_mix: f64,
    smooth_coeff: f64,
    mid_lp_low: [ScalarBiquad; 2],
    mid_hp_low: [ScalarBiquad; 2],
    mid_lp_high: [ScalarBiquad; 2],
    mid_hp_high: [ScalarBiquad; 2],
    low_ap_high: ScalarBiquad,
    side_ap_low: ScalarBiquad,
    side_ap_high: ScalarBiquad,
}

impl VocalReducer {
    /// Constructs a vocal reducer tuned for `rate` with initial [`SingAlongSettings`].
    pub fn new(rate: u32, initial: SingAlongSettings) -> Self {
        let initial = initial.normalized();
        let fs = f64::from(rate.max(8_000));
        let high_hz = HIGH_CROSSOVER_HZ.min(fs * 0.42);
        let low_hz = LOW_CROSSOVER_HZ.min(high_hz * 0.4);
        let smooth_coeff = (1.0 - (-1.0 / (fs * SMOOTH_TAU_SECS)).exp()).clamp(1e-6, 1.0);
        let vocal = f64::from(initial.vocal_level);
        let mix = if initial.enabled { 1.0 } else { 0.0 };
        Self {
            enabled: initial.enabled,
            target_vocal_gain: if initial.enabled { vocal } else { 1.0 },
            current_vocal_gain: if initial.enabled { vocal } else { 1.0 },
            target_mix: mix,
            current_mix: mix,
            smooth_coeff,
            mid_lp_low: [
                ScalarBiquad::butterworth_lp2(fs, low_hz),
                ScalarBiquad::butterworth_lp2(fs, low_hz),
            ],
            mid_hp_low: [
                ScalarBiquad::butterworth_hp2(fs, low_hz),
                ScalarBiquad::butterworth_hp2(fs, low_hz),
            ],
            mid_lp_high: [
                ScalarBiquad::butterworth_lp2(fs, high_hz),
                ScalarBiquad::butterworth_lp2(fs, high_hz),
            ],
            mid_hp_high: [
                ScalarBiquad::butterworth_hp2(fs, high_hz),
                ScalarBiquad::butterworth_hp2(fs, high_hz),
            ],
            low_ap_high: ScalarBiquad::butterworth_ap2(fs, high_hz),
            side_ap_low: ScalarBiquad::butterworth_ap2(fs, low_hz),
            side_ap_high: ScalarBiquad::butterworth_ap2(fs, high_hz),
        }
    }

    /// Updates Sing-Along enable state and vocal level with click-free smoothing.
    pub fn set(&mut self, settings: SingAlongSettings) {
        let settings = settings.normalized();
        let was_bypassed = self.is_bypassed();
        self.enabled = settings.enabled;
        if settings.enabled {
            let v = f64::from(settings.vocal_level);
            self.target_vocal_gain = v;
            if was_bypassed {
                // Start fresh filter states and fade wet mix smoothly from 0 -> 1 at the chosen level.
                self.reset_state();
                self.current_vocal_gain = v;
            }
            self.target_mix = 1.0;
        } else {
            self.target_vocal_gain = 1.0;
            self.target_mix = 0.0;
        }
    }

    /// True when disabled and wet crossfade has settled completely to dry pass-through.
    #[inline]
    pub fn is_bypassed(&self) -> bool {
        !self.enabled && self.current_mix < 1e-5
    }

    fn reset_state(&mut self) {
        for b in &mut self.mid_lp_low {
            b.reset();
        }
        for b in &mut self.mid_hp_low {
            b.reset();
        }
        for b in &mut self.mid_lp_high {
            b.reset();
        }
        for b in &mut self.mid_hp_high {
            b.reset();
        }
        self.low_ap_high.reset();
        self.side_ap_low.reset();
        self.side_ap_high.reset();
    }

    /// Processes a single stereo frame `[L, R]` on the real-time audio path.
    #[inline(always)]
    pub fn process_stereo_frame(&mut self, frame: [i32; 2]) -> [i32; 2] {
        self.current_vocal_gain +=
            (self.target_vocal_gain - self.current_vocal_gain) * self.smooth_coeff;
        self.current_mix += (self.target_mix - self.current_mix) * self.smooth_coeff;
        if !self.enabled && self.current_mix < 1e-5 {
            self.current_mix = 0.0;
            self.reset_state();
            return frame;
        }

        let l = f64::from(frame[0]) / FULL_SCALE;
        let r = f64::from(frame[1]) / FULL_SCALE;
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);

        let low0 = self.mid_lp_low[0].step(mid);
        let low = self.mid_lp_low[1].step(low0);
        let rest0 = self.mid_hp_low[0].step(mid);
        let rest = self.mid_hp_low[1].step(rest0);
        let vocal0 = self.mid_lp_high[0].step(rest);
        let vocal = self.mid_lp_high[1].step(vocal0);
        let high0 = self.mid_hp_high[0].step(rest);
        let high = self.mid_hp_high[1].step(high0);
        let low_aligned = self.low_ap_high.step(low);
        let side0 = self.side_ap_low.step(side);
        let side_aligned = self.side_ap_high.step(side0);

        let v = self.current_vocal_gain;
        // Preserve bass (<180 Hz) 100%, scale center vocal band (180–4500 Hz) by `vocal_level`,
        // and keep high air/cymbals (>4500 Hz) mostly intact with slight sibilance taming.
        let high_gain = 0.85 + 0.15 * v;
        let mid_out = low_aligned + v * vocal + high_gain * high;

        let wet_l = mid_out + side_aligned;
        let wet_r = mid_out - side_aligned;

        let mix = self.current_mix;
        let out_l = l + (wet_l - l) * mix;
        let out_r = r + (wet_r - r) * mix;

        [soft_clip_to_i32(out_l), soft_clip_to_i32(out_r)]
    }

    /// Processes interleaved stereo full-scale `i32` samples in place.
    pub fn process(&mut self, samples: &mut [i32]) {
        self.process_channels(samples, 2);
    }

    /// Processes interleaved full-scale `i32` PCM in place.
    /// Gracefully bypasses (exact pass-through) when disabled, mono (`channels == 1`), or
    /// multichannel surround (`channels > 2`, e.g. 5.1/7.1 Atmos).
    pub fn process_channels(&mut self, samples: &mut [i32], channels: usize) {
        if channels != 2 || self.is_bypassed() {
            return;
        }
        for frame in samples.as_chunks_mut::<2>().0 {
            *frame = self.process_stereo_frame(*frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_dbfs(samples: &[i32], skip_frames: usize, channels: usize) -> f64 {
        let start = skip_frames * channels;
        let slice = &samples[start..];
        let sum_sq: f64 = slice
            .iter()
            .map(|&s| {
                let x = f64::from(s) / FULL_SCALE;
                x * x
            })
            .sum();
        let mean_sq = sum_sq / (slice.len().max(1) as f64);
        10.0 * mean_sq.max(1e-20).log10()
    }

    fn stereo_tone(rate: u32, freq_hz: f64, amp: f64, secs: f64, invert_right: bool) -> Vec<i32> {
        let frames = (f64::from(rate) * secs).round() as usize;
        let scale = amp * FULL_SCALE;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / f64::from(rate);
            let v = ((2.0 * std::f64::consts::PI * freq_hz * t).sin() * scale) as i32;
            out.push(v);
            out.push(if invert_right { v.saturating_neg() } else { v });
        }
        out
    }

    #[test]
    fn attenuates_center_vocals_while_preserving_bass_and_stereo_sides() {
        let rate = 48_000;
        let settings = SingAlongSettings {
            enabled: true,
            vocal_level: 0.0,
        };

        // 1. Center-panned 1 kHz vocal tone (L == R) must be strongly attenuated (> 25 dB).
        let mut vocal = stereo_tone(rate, 1_000.0, 0.5, 0.5, false);
        let in_db = rms_dbfs(&vocal, 4_800, 2);
        let mut vr = VocalReducer::new(rate, settings);
        vr.process(&mut vocal);
        let out_db = rms_dbfs(&vocal, 4_800, 2);
        let reduction_db = in_db - out_db;
        assert!(
            reduction_db > 25.0,
            "expected strong center 1 kHz vocal reduction, got {reduction_db:.2} dB (in={in_db:.2}, out={out_db:.2})"
        );

        // 2. Hard-panned stereo side content (L == -R, 1 kHz) must remain preserved (~0 dB change).
        let mut side = stereo_tone(rate, 1_000.0, 0.5, 0.5, true);
        let side_in_db = rms_dbfs(&side, 4_800, 2);
        let mut vr_side = VocalReducer::new(rate, settings);
        vr_side.process(&mut side);
        let side_out_db = rms_dbfs(&side, 4_800, 2);
        assert!(
            (side_out_db - side_in_db).abs() < 0.2,
            "stereo side content altered by {:.2} dB",
            side_out_db - side_in_db
        );

        // 3. Center-panned 80 Hz bass tone (L == R, < 180 Hz) must remain largely preserved (< 1 dB loss).
        let mut bass = stereo_tone(rate, 80.0, 0.5, 0.5, false);
        let bass_in_db = rms_dbfs(&bass, 9_600, 2);
        let mut vr_bass = VocalReducer::new(rate, settings);
        vr_bass.process(&mut bass);
        let bass_out_db = rms_dbfs(&bass, 9_600, 2);
        assert!(
            (bass_out_db - bass_in_db).abs() < 1.0,
            "80 Hz center bass altered by {:.2} dB (in={bass_in_db:.2}, out={bass_out_db:.2})",
            bass_out_db - bass_in_db
        );

        // 4. Full vocals (vocal_level = 1.0) preserves center 1 kHz tone within ±0.1 dB.
        let mut full = stereo_tone(rate, 1_000.0, 0.5, 0.5, false);
        let full_in_db = rms_dbfs(&full, 4_800, 2);
        let mut vr_full = VocalReducer::new(
            rate,
            SingAlongSettings {
                enabled: true,
                vocal_level: 1.0,
            },
        );
        vr_full.process(&mut full);
        let full_out_db = rms_dbfs(&full, 4_800, 2);
        assert!(
            (full_out_db - full_in_db).abs() < 0.1,
            "vocal_level=1.0 should be flat unity magnitude, delta={:.3} dB",
            full_out_db - full_in_db
        );
    }

    #[test]
    fn bypasses_cleanly_when_disabled_mono_or_multichannel() {
        let rate = 48_000;

        // Disabled -> exact bit-for-bit pass-through.
        let orig = stereo_tone(rate, 1_000.0, 0.5, 0.05, false);
        let mut buf = orig.clone();
        let mut disabled = VocalReducer::new(rate, SingAlongSettings::default());
        assert!(disabled.is_bypassed());
        disabled.process(&mut buf);
        assert_eq!(buf, orig);

        // Mono (1 ch) and 5.1 / 7.1 surround (6 / 8 ch) -> exact bit-for-bit pass-through even when enabled.
        let enabled = SingAlongSettings {
            enabled: true,
            vocal_level: 0.0,
        };
        for &ch in &[1usize, 6, 8] {
            let mut surround: Vec<i32> = (0..(128 * ch))
                .map(|i| ((i as i32).wrapping_mul(123_457)) ^ 0x1020_3040)
                .collect();
            let expected = surround.clone();
            let mut vr = VocalReducer::new(rate, enabled);
            vr.process_channels(&mut surround, ch);
            assert_eq!(surround, expected, "channels={ch} must bypass untouched");
        }
    }
}
