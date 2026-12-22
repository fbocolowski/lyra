//! Real-time vocal reduction ("Sing-Along" mode) for stereo and discrete 5.1/7.1 surround.
//!
//! - **Stereo (`channels == 2`)**: Splits `(L, R)` into `Mid = 0.5 * (L + R)` and
//!   `Side = 0.5 * (L - R)`, leaving `Side` completely untouched (`0 dB`, `0°` phase shift) and
//!   processing `Mid` through a constant-pole 4th-order Cytomic SVF band-cut (2 cascaded low-shelf
//!   stages at 180 Hz + 2 cascaded high-shelf stages at 4500 Hz). Because the poles stay fixed and
//!   the output taps converge smoothly to exact unity at `vocal_level == 1.0`, there is:
//!   - **zero toggle-transition notch** at 180 Hz / 4.5 kHz,
//!   - **true bit-exact dry bypass** (zero phase shift, zero peak inflation) when disabled or when
//!     `vocal_level >= 0.995`, and
//!   - **automatic mono / near-mono detection** (`L ≈ R` over a ~150 ms rolling window with
//!     hysteresis) that smoothly fades to transparent dry bypass and reports `is_bypassed() == true`.
//! - **Discrete 5.1 / 7.1 surround (`channels == 6 || channels == 8`)**: Smoothly attenuates the
//!   discrete center channel (SMPTE index 2: `FC`) by `vocal_level` while leaving all other
//!   channels bit-exact, reporting `bypassed = false`.
//! - **Unsupported channel layouts** (`channels` not in `{2, 6, 8}`): Bit-exact pass-through,
//!   reporting `bypassed = true` when Sing-Along is enabled.

use lyra_core::SingAlongSettings;

use crate::mixer::soft_clip_to_i32;

const FULL_SCALE: f64 = 2_147_483_648.0;
const LOW_CROSSOVER_HZ: f64 = 180.0;
const HIGH_CROSSOVER_HZ: f64 = 4_500.0;
/// Exponential parameter-smoothing time constant (~20 ms) for click-free slider drags and toggles.
const SMOOTH_TAU_SECS: f64 = 0.020;
/// Vocal level at or above which stereo/multichannel processing blends smoothly to true dry bypass.
const TRUE_BYPASS_VOCAL_LEVEL: f64 = 0.995;
/// Minimum vocal-band floor linear gain (~ -36.5 dB) when `vocal_level == 0.0` so the constant-pole
/// 4th-order high-shelf compensation stays finite and numerically exact in `f64`.
const VOCAL_FLOOR: f64 = 0.015;
/// Rolling energy detector time constant (~50 ms) paired with a 150 ms hold window for mono detection.
const MONO_ENERGY_TAU_SECS: f64 = 0.050;
/// Consecutive mono frames required before latching mono bypass (~150 ms).
const MONO_ENTER_HOLD_SECS: f64 = 0.150;
/// Consecutive stereo frames required to release mono bypass (~30 ms).
const MONO_EXIT_HOLD_SECS: f64 = 0.030;
/// Enter mono bypass when `side_rms / mid_rms < 0.03` (-30.5 dB).
const MONO_ENTER_RATIO_SQ: f64 = 0.03 * 0.03;
/// Exit mono bypass (hysteresis) when `side_rms / mid_rms > 0.06` (-24.4 dB).
const MONO_EXIT_RATIO_SQ: f64 = 0.06 * 0.06;
/// Minimum total energy (`mid^2 + side^2`, ~ -60 dBFS) before updating mono/stereo classification
/// so silence does not falsely flip detector state.
const SILENCE_ENERGY_FLOOR: f64 = 1e-6;
/// Denormal flush threshold for filter states and smoothed parameters.
const DENORMAL_FLOOR: f64 = 1e-20;
/// SMPTE channel index for the discrete center (`FC`) channel in 5.1 / 7.1 surround.
const CENTER_CHANNEL_INDEX: usize = 2;

#[inline(always)]
fn snap_denormal(v: f64) -> f64 {
    if v.abs() < DENORMAL_FLOOR { 0.0 } else { v }
}

/// Constant-pole 2nd-order Cytomic TPT State-Variable Filter (Butterworth Q = 1/√2).
///
/// Implements the exact bilinear transform of:
/// `H(s) = (1 + √2·m·s + m²·s²) / (1 + √2·s + s²)`
/// where `s = j · tan(π f / fs) / tan(π fc / fs)`.
///
/// - Poles are fixed (`a1, a2, a3` never mutate), making sample-by-sample modulation of `m`
///   unconditionally stable and click-free.
/// - At `m == 1.0`, `y == x` identically (`0.0 dB`, `0.0°` phase shift) regardless of state.
#[derive(Clone, Copy, Debug, Default)]
struct ConstPoleSvf {
    a1: f64,
    a2: f64,
    a3: f64,
    ic1: f64,
    ic2: f64,
}

impl ConstPoleSvf {
    fn new(rate: f64, cutoff_hz: f64) -> Self {
        let g = (std::f64::consts::PI * cutoff_hz / rate).tan();
        let k = std::f64::consts::SQRT_2;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self {
            a1,
            a2,
            a3,
            ic1: 0.0,
            ic2: 0.0,
        }
    }

    #[inline(always)]
    fn step(&mut self, x: f64, m: f64) -> f64 {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = snap_denormal(2.0 * v1 - self.ic1);
        self.ic2 = snap_denormal(2.0 * v2 - self.ic2);
        let m2 = m * m;
        m2 * x + std::f64::consts::SQRT_2 * m * (1.0 - m) * v1 + (1.0 - m2) * v2
    }

    fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

/// Real-time stereo Mid/Side & 5.1/7.1 center-channel vocal reducer for Sing-Along mode.
#[derive(Clone, Debug)]
pub struct VocalReducer {
    enabled: bool,
    /// User-requested vocal level (`0.0..=1.0`).
    user_vocal_level: f64,
    /// Smoothed effective vocal gain (`0.0..=1.0`; `1.0` = transparent dry bypass).
    current_vocal_gain: f64,
    smooth_coeff: f64,
    /// Constant-pole 4th-order low-shelf stages (180 Hz) on `Mid`.
    mid_low: [ConstPoleSvf; 2],
    /// Constant-pole 4th-order high-shelf stages (4500 Hz) on `Mid`.
    mid_high: [ConstPoleSvf; 2],
    /// Mono / near-mono detector state on 2-channel audio.
    mono_coeff: f64,
    mono_enter_frames: u32,
    mono_exit_frames: u32,
    mid_energy: f64,
    side_energy: f64,
    mono_hold: u32,
    stereo_hold: u32,
    mono_detected: bool,
    /// Last channel layout processed (defaults to stereo until `process_channels` observes another).
    last_channels: usize,
}

impl VocalReducer {
    /// Whether `channels` supports Sing-Along vocal reduction (stereo, 5.1, or 7.1).
    #[inline]
    pub const fn supports_channels(channels: usize) -> bool {
        matches!(channels, 2 | 6 | 8)
    }

    /// Constructs a vocal reducer tuned for `rate` with initial [`SingAlongSettings`].
    pub fn new(rate: u32, initial: SingAlongSettings) -> Self {
        let initial = initial.normalized();
        let fs = f64::from(rate.max(8_000));
        let high_hz = HIGH_CROSSOVER_HZ.min(fs * 0.42);
        let low_hz = LOW_CROSSOVER_HZ.min(high_hz * 0.4);
        let smooth_coeff = (1.0 - (-1.0 / (fs * SMOOTH_TAU_SECS)).exp()).clamp(1e-6, 1.0);
        let mono_coeff = (1.0 - (-1.0 / (fs * MONO_ENERGY_TAU_SECS)).exp()).clamp(1e-6, 1.0);
        let mono_enter_frames = (fs * MONO_ENTER_HOLD_SECS).round().max(1.0) as u32;
        let mono_exit_frames = (fs * MONO_EXIT_HOLD_SECS).round().max(1.0) as u32;
        let user_vocal_level = f64::from(initial.vocal_level);
        let initial_gain = if initial.enabled && user_vocal_level < TRUE_BYPASS_VOCAL_LEVEL {
            user_vocal_level
        } else {
            1.0
        };
        Self {
            enabled: initial.enabled,
            user_vocal_level,
            current_vocal_gain: initial_gain,
            smooth_coeff,
            mid_low: [ConstPoleSvf::new(fs, low_hz), ConstPoleSvf::new(fs, low_hz)],
            mid_high: [
                ConstPoleSvf::new(fs, high_hz),
                ConstPoleSvf::new(fs, high_hz),
            ],
            mono_coeff,
            mono_enter_frames,
            mono_exit_frames,
            mid_energy: 0.0,
            side_energy: 0.0,
            mono_hold: 0,
            stereo_hold: 0,
            mono_detected: false,
            last_channels: 2,
        }
    }

    /// Updates Sing-Along enable state and vocal level with click-free smoothing.
    pub fn set(&mut self, settings: SingAlongSettings) {
        let settings = settings.normalized();
        let was_disabled_bypass = !self.enabled && self.settled_dry();
        self.enabled = settings.enabled;
        self.user_vocal_level = f64::from(settings.vocal_level);
        if settings.enabled && was_disabled_bypass {
            // Start from clean zero filter state at unity gain (`m = 1.0`, zero click) and
            // ramp smoothly down toward the requested vocal level.
            self.reset_filter_state();
            self.current_vocal_gain = 1.0;
        }
    }

    #[inline]
    fn settled_dry(&self) -> bool {
        (1.0 - self.current_vocal_gain).abs() < 5e-4
    }

    /// Effective vocal gain target accounting for enable state, true-bypass threshold (`>= 0.995`),
    /// and mono detection (for 2-channel streams).
    #[inline]
    fn target_gain_for(&self, channels: usize) -> f64 {
        if !self.enabled
            || self.user_vocal_level >= TRUE_BYPASS_VOCAL_LEVEL
            || !Self::supports_channels(channels)
            || (channels == 2 && self.mono_detected)
        {
            1.0
        } else {
            self.user_vocal_level
        }
    }

    /// True when the audio path is currently bypassed: disabled & settled, `vocal_level >= 0.995`
    /// & settled, detected mono on 2-channel stereo, or an unsupported channel layout.
    #[inline]
    pub fn is_bypassed(&self) -> bool {
        if !Self::supports_channels(self.last_channels) {
            return true;
        }
        if self.last_channels == 2 && self.mono_detected {
            return true;
        }
        self.target_gain_for(self.last_channels) >= 1.0 && self.settled_dry()
    }

    /// True when Sing-Along is enabled by the user, yet currently bypassed because the active
    /// stream is mono/near-mono or an unsupported channel layout (for `PlayerStatus::sing_along_bypassed`).
    #[inline]
    pub fn is_source_bypassed(&self, channels: usize) -> bool {
        if !self.enabled {
            return false;
        }
        !Self::supports_channels(channels) || (channels == 2 && self.mono_detected)
    }

    /// True when the 2-channel mono / near-mono detector is currently latched.
    #[inline]
    pub fn is_mono_detected(&self) -> bool {
        self.mono_detected
    }

    /// True when the RT audio loop needs to invoke this processor for `channels` (either to
    /// actively filter/ramp audio or to keep the 2-channel mono detector live while enabled).
    #[inline]
    pub(crate) fn needs_processing(&self, channels: usize) -> bool {
        if !Self::supports_channels(channels) {
            return false;
        }
        if self.enabled {
            return channels == 2 || !(self.target_gain_for(channels) >= 1.0 && self.settled_dry());
        }
        !self.settled_dry()
    }

    fn reset_filter_state(&mut self) {
        for s in &mut self.mid_low {
            s.reset();
        }
        for s in &mut self.mid_high {
            s.reset();
        }
    }

    /// Updates the rolling mid/side RMS mono detector with one stereo frame.
    #[inline(always)]
    fn update_mono_detector(&mut self, mid: f64, side: f64) {
        let m2 = mid * mid;
        let s2 = side * side;
        self.mid_energy = snap_denormal(self.mid_energy + (m2 - self.mid_energy) * self.mono_coeff);
        self.side_energy =
            snap_denormal(self.side_energy + (s2 - self.side_energy) * self.mono_coeff);

        if self.mid_energy + self.side_energy <= SILENCE_ENERGY_FLOOR {
            return;
        }

        if !self.mono_detected {
            if self.side_energy < self.mid_energy * MONO_ENTER_RATIO_SQ {
                self.mono_hold = self.mono_hold.saturating_add(1);
                if self.mono_hold >= self.mono_enter_frames {
                    self.mono_detected = true;
                    self.stereo_hold = 0;
                }
            } else {
                self.mono_hold = 0;
            }
        } else if self.side_energy > self.mid_energy * MONO_EXIT_RATIO_SQ {
            self.stereo_hold = self.stereo_hold.saturating_add(1);
            if self.stereo_hold >= self.mono_exit_frames {
                self.mono_detected = false;
                self.mono_hold = 0;
            }
        } else {
            self.stereo_hold = 0;
        }
    }

    #[inline(always)]
    fn advance_vocal_gain(&mut self, target: f64) -> f64 {
        let diff = target - self.current_vocal_gain;
        if diff.abs() < DENORMAL_FLOOR {
            self.current_vocal_gain = target;
        } else {
            self.current_vocal_gain =
                snap_denormal(self.current_vocal_gain + diff * self.smooth_coeff);
        }
        if target >= 1.0 && (1.0 - self.current_vocal_gain).abs() < 5e-4 {
            self.current_vocal_gain = 1.0;
        }
        self.current_vocal_gain
    }

    /// Processes a single stereo frame `[L, R]` on the real-time audio path.
    #[inline(always)]
    pub fn process_stereo_frame(&mut self, frame: [i32; 2]) -> [i32; 2] {
        self.last_channels = 2;
        let l = f64::from(frame[0]) / FULL_SCALE;
        let r = f64::from(frame[1]) / FULL_SCALE;
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);

        if self.enabled {
            self.update_mono_detector(mid, side);
        }

        let target = self.target_gain_for(2);
        let v = self.advance_vocal_gain(target);

        // True bit-exact dry bypass (zero phase shift, zero peak inflation, zero soft-clipper).
        if target >= 1.0 && v >= 1.0 {
            self.reset_filter_state();
            return frame;
        }

        let v_eff = VOCAL_FLOOR + (1.0 - VOCAL_FLOOR) * v;
        let high_gain = 0.85 + 0.15 * v;
        // Two cascaded 2nd-order stages per corner: each takes the 4th root of its band gain.
        let low_m = v_eff.sqrt().sqrt();
        let high_m = (high_gain / v_eff).sqrt().sqrt();

        let y0 = self.mid_low[0].step(mid, low_m);
        let y1 = self.mid_low[1].step(y0, low_m);
        let y2 = self.mid_high[0].step(y1, high_m);
        let mid_out = self.mid_high[1].step(y2, high_m);

        // Side stays completely untouched (0 dB, 0° phase shift).
        let out_l = mid_out + side;
        let out_r = mid_out - side;

        [soft_clip_to_i32(out_l), soft_clip_to_i32(out_r)]
    }

    /// Processes interleaved stereo full-scale `i32` samples in place.
    pub fn process(&mut self, samples: &mut [i32]) {
        self.process_channels(samples, 2);
    }

    /// Processes interleaved full-scale `i32` PCM in place.
    /// - Stereo (`channels == 2`): Mid/Side constant-pole 4th-order vocal cut + mono detection.
    /// - 5.1 / 7.1 Atmos (`channels == 6 || channels == 8`): smooth discrete center-channel (`FC`)
    ///   attenuation leaving all other channels bit-exact.
    /// - Unsupported channel counts: exact bit-for-bit pass-through.
    pub fn process_channels(&mut self, samples: &mut [i32], channels: usize) {
        self.last_channels = channels;
        if channels == 2 {
            if !self.needs_processing(2) {
                return;
            }
            for frame in samples.as_chunks_mut::<2>().0 {
                *frame = self.process_stereo_frame(*frame);
            }
            return;
        }

        // Non-stereo stream: clear 2ch mono detector state.
        self.mono_detected = false;
        self.mono_hold = 0;
        self.stereo_hold = 0;

        if !matches!(channels, 6 | 8) || !self.needs_processing(channels) {
            return;
        }

        let target = self.target_gain_for(channels);
        for frame in samples.chunks_exact_mut(channels) {
            let g = self.advance_vocal_gain(target);
            if target >= 1.0 && g >= 1.0 {
                continue;
            }
            let c = (f64::from(frame[CENTER_CHANNEL_INDEX]) * g)
                .round()
                .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            frame[CENTER_CHANNEL_INDEX] = c;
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

    fn mid_side_rms_dbfs(samples: &[i32], skip_frames: usize) -> (f64, f64) {
        let slice = &samples[skip_frames * 2..];
        let mut mid_sq = 0.0;
        let mut side_sq = 0.0;
        let frames = slice.len() / 2;
        for f in slice.as_chunks::<2>().0 {
            let l = f64::from(f[0]) / FULL_SCALE;
            let r = f64::from(f[1]) / FULL_SCALE;
            let m = 0.5 * (l + r);
            let s = 0.5 * (l - r);
            mid_sq += m * m;
            side_sq += s * s;
        }
        let n = frames.max(1) as f64;
        (
            10.0 * (mid_sq / n).max(1e-20).log10(),
            10.0 * (side_sq / n).max(1e-20).log10(),
        )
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

    /// Generates a real stereo mix: center-panned `mid_freq` + hard stereo side `side_freq`.
    fn stereo_mix(
        rate: u32,
        mid_freq: f64,
        mid_amp: f64,
        side_freq: f64,
        side_amp: f64,
        secs: f64,
    ) -> Vec<i32> {
        let frames = (f64::from(rate) * secs).round() as usize;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / f64::from(rate);
            let m = (2.0 * std::f64::consts::PI * mid_freq * t).sin() * mid_amp;
            let s = (2.0 * std::f64::consts::PI * side_freq * t).sin() * side_amp;
            out.push(((m + s) * FULL_SCALE).round() as i32);
            out.push(((m - s) * FULL_SCALE).round() as i32);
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

        // 1. Stereo mix with center-panned 1 kHz vocal + stereo side accompaniment:
        //    center 1 kHz Mid must be strongly attenuated (> 25 dB) while Side is untouched.
        let mut mix = stereo_mix(rate, 1_000.0, 0.35, 330.0, 0.25, 0.5);
        let (in_mid_db, in_side_db) = mid_side_rms_dbfs(&mix, 4_800);
        let mut vr = VocalReducer::new(rate, settings);
        vr.process(&mut mix);
        assert!(!vr.is_mono_detected());
        assert!(!vr.is_bypassed());
        assert!(!vr.is_source_bypassed(2));
        let (out_mid_db, out_side_db) = mid_side_rms_dbfs(&mix, 4_800);
        let reduction_db = in_mid_db - out_mid_db;
        assert!(
            reduction_db > 25.0,
            "expected strong center 1 kHz vocal reduction, got {reduction_db:.2} dB (in={in_mid_db:.2}, out={out_mid_db:.2})"
        );
        assert!(
            (out_side_db - in_side_db).abs() < 0.05,
            "stereo side content altered by {:.3} dB",
            out_side_db - in_side_db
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

        // 3. Center-panned 80 Hz bass (< 180 Hz) inside a stereo mix must remain preserved (< 1 dB loss).
        let mut bass = stereo_mix(rate, 80.0, 0.35, 330.0, 0.25, 0.5);
        let (bass_in_db, _) = mid_side_rms_dbfs(&bass, 9_600);
        let mut vr_bass = VocalReducer::new(rate, settings);
        vr_bass.process(&mut bass);
        let (bass_out_db, _) = mid_side_rms_dbfs(&bass, 9_600);
        assert!(
            (bass_out_db - bass_in_db).abs() < 1.0,
            "80 Hz center bass altered by {:.2} dB (in={bass_in_db:.2}, out={bass_out_db:.2})",
            bass_out_db - bass_in_db
        );

        // 4. Full vocals (vocal_level = 1.0) is true bit-exact dry bypass (zero phase shift, zero peak inflation).
        let orig_full = stereo_mix(rate, 1_000.0, 0.45, 330.0, 0.45, 0.5);
        let mut full = orig_full.clone();
        let mut vr_full = VocalReducer::new(
            rate,
            SingAlongSettings {
                enabled: true,
                vocal_level: 1.0,
            },
        );
        assert!(vr_full.is_bypassed());
        assert!(!vr_full.is_source_bypassed(2));
        vr_full.process(&mut full);
        assert_eq!(
            full, orig_full,
            "vocal_level=1.0 must be bit-exact dry bypass"
        );
    }

    #[test]
    fn mono_lr_stereo_detects_mono_smoothly_bypasses_and_recovers_on_stereo() {
        let rate = 48_000;
        let settings = SingAlongSettings {
            enabled: true,
            vocal_level: 0.0,
        };
        let mut vr = VocalReducer::new(rate, settings);

        // Feed 0.6 s of L == R upmixed mono 1 kHz audio: detector latches after ~150 ms and
        // smoothly crossfades to bit-exact dry bypass.
        let mono_orig = stereo_tone(rate, 1_000.0, 0.5, 0.6, false);
        let mut mono = mono_orig.clone();
        vr.process(&mut mono);

        assert!(
            vr.is_mono_detected(),
            "L==R stereo must be detected as mono"
        );
        assert!(vr.is_bypassed(), "detected mono must report is_bypassed()");
        assert!(
            vr.is_source_bypassed(2),
            "enabled Sing-Along on detected mono must report source bypassed"
        );
        // Final 100 ms of the mono buffer must be exact bit-for-bit dry pass-through!
        let tail_start = (rate as usize / 2) * 2;
        assert_eq!(
            &mono[tail_start..],
            &mono_orig[tail_start..],
            "settled mono bypass must be exact transparent pass-through"
        );

        // When stereo content arrives after a mono intro, detector recovers and reduces vocals again.
        let mut stereo_after = stereo_mix(rate, 1_000.0, 0.35, 330.0, 0.25, 0.4);
        let (in_mid, _) = mid_side_rms_dbfs(&stereo_after, 9_600);
        vr.process(&mut stereo_after);
        assert!(!vr.is_mono_detected(), "stereo audio must clear mono latch");
        assert!(!vr.is_bypassed());
        let (out_mid, _) = mid_side_rms_dbfs(&stereo_after, 9_600);
        assert!(
            in_mid - out_mid > 25.0,
            "vocals should reduce again after stereo returns (delta={:.2} dB)",
            in_mid - out_mid
        );
    }

    #[test]
    fn true_bypass_at_vocal_level_near_unity_eliminates_phase_shift_and_peak_inflation() {
        let rate = 48_000;
        let mut vr = VocalReducer::new(
            rate,
            SingAlongSettings {
                enabled: true,
                vocal_level: 0.15,
            },
        );
        // Warm up at active vocal reduction, then drag slider to 0.996 (>= 0.995).
        let mut warmup = stereo_mix(rate, 1_000.0, 0.4, 330.0, 0.3, 0.1);
        vr.process(&mut warmup);
        assert!(!vr.is_bypassed());

        vr.set(SingAlongSettings {
            enabled: true,
            vocal_level: 0.996,
        });
        let settle_orig = stereo_mix(rate, 180.0, 0.48, 4_500.0, 0.48, 0.3);
        let mut settle = settle_orig.clone();
        vr.process(&mut settle);
        assert!(
            vr.is_bypassed(),
            "vocal_level >= 0.995 must settle to bypass"
        );
        assert!(
            !vr.is_source_bypassed(2),
            "100% vocal level on stereo is user-selected, not source-bypassed"
        );

        // Subsequent buffer is 100% bit-exact dry pass-through (zero phase shift, zero peak inflation).
        let probe_orig = stereo_mix(rate, 180.0, 0.49, 4_500.0, 0.49, 0.1);
        let mut probe = probe_orig.clone();
        vr.process(&mut probe);
        assert_eq!(probe, probe_orig);
    }

    #[test]
    fn toggle_and_vocal_level_sweep_have_no_crossover_notch_at_180hz_or_4500hz() {
        let rate = 48_000;
        // Measure short 25 ms windows across toggle transitions (OFF->ON, ON->OFF) and vocal_level
        // sweeps at both crossover frequencies (180 Hz and 4500 Hz) in a stereo mix.
        for &freq in &[180.0, 4_500.0] {
            // 1. Toggle OFF -> ON at vocal_level = 1.0 and vocal_level = 0.5:
            //    old dry/wet LR4 created a -25 dB notch mid-fade!
            for &target_v in &[1.0_f32, 0.5] {
                let mut vr = VocalReducer::new(rate, SingAlongSettings::default());
                let full = stereo_mix(rate, freq, 0.35, 900.0, 0.25, 0.4);
                let mut buf = full.clone();
                let split = (rate as usize / 10) * 2; // toggle at 100 ms
                vr.process(&mut buf[..split]);
                vr.set(SingAlongSettings {
                    enabled: true,
                    vocal_level: target_v,
                });
                vr.process(&mut buf[split..]);

                // Inspect 25 ms slices through the transition (100 ms .. 300 ms).
                let win = rate as usize / 40; // 25 ms
                let (in_mid_db, _) = mid_side_rms_dbfs(&full[..win * 2], 0);
                let mut min_delta = f64::INFINITY;
                for start_frame in (rate as usize / 10..rate as usize * 3 / 10).step_by(win) {
                    let slice = &buf[start_frame * 2..(start_frame + win) * 2];
                    let (out_mid_db, _) = mid_side_rms_dbfs(slice, 0);
                    min_delta = min_delta.min(out_mid_db - in_mid_db);
                }
                let max_expected_drop = if target_v >= 0.995 { -0.2 } else { -4.5 };
                assert!(
                    min_delta > max_expected_drop,
                    "freq={freq} Hz target_v={target_v}: unexpected notch during toggle-on (min delta {min_delta:.2} dB)"
                );
            }

            // 2. Toggle ON (vocal_level = 0.0) -> OFF: mid-fade must rise monotonically without a ~25 dB dip!
            let mut vr = VocalReducer::new(
                rate,
                SingAlongSettings {
                    enabled: true,
                    vocal_level: 0.0,
                },
            );
            let full = stereo_mix(rate, freq, 0.35, 900.0, 0.25, 0.4);
            let mut buf = full.clone();
            let split = (rate as usize / 10) * 2;
            vr.process(&mut buf[..split]);
            vr.set(SingAlongSettings {
                enabled: false,
                vocal_level: 0.0,
            });
            vr.process(&mut buf[split..]);

            let win = rate as usize / 40;
            let (in_mid_db, _) = mid_side_rms_dbfs(&full[..win * 2], 0);
            let mut min_delta = f64::INFINITY;
            for start_frame in (rate as usize / 10..rate as usize * 3 / 10).step_by(win) {
                let slice = &buf[start_frame * 2..(start_frame + win) * 2];
                let (out_mid_db, _) = mid_side_rms_dbfs(slice, 0);
                min_delta = min_delta.min(out_mid_db - in_mid_db);
            }
            // At v=0.0 steady state, 180 Hz is -5.9 dB and 4500 Hz is -7.3 dB; during fade to OFF
            // it must NEVER dip anywhere near -25 dB (must stay above -9 dB).
            assert!(
                min_delta > -9.0,
                "freq={freq} Hz: unexpected notch during toggle-off (min delta {min_delta:.2} dB)"
            );
        }
    }

    #[test]
    fn six_and_eight_channel_atmos_scales_center_channel_only_and_reports_not_bypassed() {
        let rate = 48_000;
        let frames = rate as usize / 2; // 0.5 s
        for &ch in &[6usize, 8] {
            let mut buf = Vec::with_capacity(frames * ch);
            for i in 0..frames {
                let t = i as f64 / f64::from(rate);
                let tone = ((2.0 * std::f64::consts::PI * 1_000.0 * t).sin() * 0.5 * FULL_SCALE)
                    .round() as i32;
                for c in 0..ch {
                    // Distinct deterministic signal on each channel.
                    let s = if c == CENTER_CHANNEL_INDEX {
                        tone
                    } else {
                        ((i as i32).wrapping_mul(131 + c as i32) ^ 0x0102_0304) >> 2
                    };
                    buf.push(s);
                }
            }
            let orig = buf.clone();

            let mut vr = VocalReducer::new(
                rate,
                SingAlongSettings {
                    enabled: true,
                    vocal_level: 0.25,
                },
            );
            vr.process_channels(&mut buf, ch);
            assert!(!vr.is_bypassed(), "channels={ch} should not be bypassed");
            assert!(
                !vr.is_source_bypassed(ch),
                "channels={ch} should not report source bypassed"
            );

            // Non-center channels must be 100% bit-for-bit untouched.
            for f in 0..frames {
                for c in 0..ch {
                    if c != CENTER_CHANNEL_INDEX {
                        assert_eq!(
                            buf[f * ch + c],
                            orig[f * ch + c],
                            "ch={ch} non-center channel {c} modified at frame {f}"
                        );
                    }
                }
            }

            // Center channel (index 2) must be attenuated by ~ -12.04 dB (0.25 linear).
            let c_in: Vec<i32> = orig
                .chunks_exact(ch)
                .map(|f| f[CENTER_CHANNEL_INDEX])
                .collect();
            let c_out: Vec<i32> = buf
                .chunks_exact(ch)
                .map(|f| f[CENTER_CHANNEL_INDEX])
                .collect();
            let delta = rms_dbfs(&c_out, 4_800, 1) - rms_dbfs(&c_in, 4_800, 1);
            assert!(
                (delta - (-12.04)).abs() < 0.2,
                "ch={ch} center channel attenuation expected ~ -12.04 dB, got {delta:.2} dB"
            );
        }
    }

    #[test]
    fn bypasses_cleanly_when_disabled_or_unsupported_channel_layout() {
        let rate = 48_000;

        // Disabled -> exact bit-for-bit pass-through.
        let orig = stereo_tone(rate, 1_000.0, 0.5, 0.05, false);
        let mut buf = orig.clone();
        let mut disabled = VocalReducer::new(rate, SingAlongSettings::default());
        assert!(disabled.is_bypassed());
        assert!(!disabled.is_source_bypassed(2));
        disabled.process(&mut buf);
        assert_eq!(buf, orig);

        // Unsupported channel counts (1, 4, 5, 7) -> exact pass-through and report bypassed = true.
        let enabled = SingAlongSettings {
            enabled: true,
            vocal_level: 0.0,
        };
        for &ch in &[1usize, 4, 5, 7] {
            let mut pcm: Vec<i32> = (0..(128 * ch))
                .map(|i| ((i as i32).wrapping_mul(123_457)) ^ 0x1020_3040)
                .collect();
            let expected = pcm.clone();
            let mut vr = VocalReducer::new(rate, enabled);
            vr.process_channels(&mut pcm, ch);
            assert_eq!(pcm, expected, "channels={ch} must bypass untouched");
            assert!(vr.is_bypassed(), "channels={ch} must report is_bypassed()");
            assert!(
                vr.is_source_bypassed(ch),
                "channels={ch} must report source bypassed when enabled"
            );
        }
    }

    #[test]
    fn filter_states_snap_denormals_to_zero_on_silence() {
        let mut vr = VocalReducer::new(
            48_000,
            SingAlongSettings {
                enabled: true,
                vocal_level: 0.1,
            },
        );
        // Excite filters with a tiny impulse, then feed silence until decayed.
        let _ = vr.process_stereo_frame([1000, 1000]);
        for _ in 0..48_000 {
            let _ = vr.process_stereo_frame([0, 0]);
        }
        for s in vr.mid_low.iter().chain(vr.mid_high.iter()) {
            assert!(s.ic1 == 0.0 || s.ic1.abs() >= DENORMAL_FLOOR);
            assert!(s.ic2 == 0.0 || s.ic2.abs() >= DENORMAL_FLOOR);
        }
    }
}
