//! EBU R128 / ITU-R BS.1770-4 loudness metering and real-time Sound Check gain normalisation.
//!
//! - [`LoudnessMeter`] implements sample-rate adaptive K-weighting (Stage 1: +4 dB high-shelf at
//!   ~1682 Hz; Stage 2: RLB high-pass at ~38 Hz), 400 ms momentary blocks with 75% overlap (100 ms
//!   hop), two-stage gating (-70 LUFS absolute, -10 LU relative), and sample peak tracking.
//! - [`GainNormalizer`] runs on the real-time PipeWire render path with exponential per-sample
//!   gain smoothing (click-free enable/disable and track transitions) and a soft-knee `-1.0 dBFS`
//!   headroom guard so positive gain never hard-clips `i32` PCM.

use lyra_core::LoudnessSettings;

const FULL_SCALE: f64 = 2_147_483_648.0;
const MAX_CHANNELS: usize = 8;
/// Minimum allowed Sound Check / normalisation gain in dB.
pub const MIN_GAIN_DB: f32 = -18.0;
/// Maximum allowed Sound Check / normalisation gain in dB.
pub const MAX_GAIN_DB: f32 = 12.0;
/// Headroom ceiling in dBFS (-1.0 dBFS ≈ 0.89125 linear).
const CEILING_DBFS: f64 = -1.0;
/// Linear ceiling corresponding to `-1.0 dBFS`.
pub const CEILING_LINEAR: f64 = 0.891_250_938_133_745_6;
/// Soft-knee onset (~-2.16 dBFS): linear pass-through below this level, C1 tanh knee above.
const SOFT_KNEE_START: f64 = 0.78;
/// Absolute loudness gate threshold in LUFS (ITU-R BS.1770-4).
const ABSOLUTE_GATE_LUFS: f64 = -70.0;
/// Relative loudness gate offset below ungated mean loudness (ITU-R BS.1770-4).
const RELATIVE_GATE_OFFSET_LU: f64 = -10.0;
/// Histogram range and resolution for O(1)-memory exact relative gating on arbitrarily long tracks.
const HIST_MIN_LUFS: f64 = -70.0;
const HIST_MAX_LUFS: f64 = 20.0;
const HIST_STEP_LU: f64 = 0.05;
const HIST_BINS: usize = 1800; // (20 - (-70)) / 0.05
/// Per-sample gain smoothing time constant in seconds (~25 ms).
const SMOOTH_TAU_SECS: f64 = 0.025;

#[inline(always)]
fn round_i32(x: f64) -> i32 {
    (x + 0.5_f64.copysign(x)).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Computes the recommended Sound Check / loudness normalisation gain in dB for a track with
/// `measured_lufs` and optional linear `peak` amplitude (`1.0` = 0 dBFS), targeting `target_lufs`.
///
/// Positive boost is headroom-clamped so the known peak does not exceed `-1.0 dBFS` (without ever
/// attenuating a quiet track purely due to its peak).
pub fn compute_gain_db(measured_lufs: f32, peak: Option<f32>, target_lufs: f32) -> f32 {
    if !measured_lufs.is_finite() {
        return 0.0;
    }
    let target = LoudnessSettings::clamp_target_lufs(target_lufs);
    let mut gain_db = (target - measured_lufs).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
    if gain_db > 0.0
        && let Some(pk) = peak
        && pk.is_finite()
        && pk > 1e-6
    {
        let max_boost = (CEILING_DBFS as f32) - 20.0 * pk.log10();
        gain_db = gain_db.min(max_boost.max(0.0));
    }
    gain_db
}

#[derive(Clone, Copy, Debug, Default)]
struct KWeightBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    neg_a1: f64,
    neg_a2: f64,
    state: [[f64; MAX_CHANNELS]; 2],
}

impl KWeightBiquad {
    /// Stage 1 ITU-R BS.1770-4 pre-filter: +4 dB high-shelf at ~1681.97 Hz, bilinear-mapped for `rate`.
    fn pre_shelf(rate: u32) -> Self {
        let fs = f64::from(rate.max(8_000));
        let f0 = 1_681.974_450_955_533;
        let g_db = 3.999_843_853_973_347;
        let q = 0.707_175_236_955_419_6;
        let k = (std::f64::consts::PI * f0 / fs).tan();
        let vh = 10.0_f64.powf(g_db / 20.0);
        let vb = vh.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        Self {
            b0: (vh + vb * k / q + k * k) / a0,
            b1: 2.0 * (k * k - vh) / a0,
            b2: (vh - vb * k / q + k * k) / a0,
            neg_a1: -2.0 * (k * k - 1.0) / a0,
            neg_a2: -(1.0 - k / q + k * k) / a0,
            state: [[0.0; MAX_CHANNELS]; 2],
        }
    }

    /// Stage 2 ITU-R BS.1770-4 RLB high-pass filter at ~38.14 Hz, bilinear-mapped for `rate`.
    fn rlb_highpass(rate: u32) -> Self {
        let fs = f64::from(rate.max(8_000));
        let f0 = 38.135_470_876_024_44;
        let q = 0.500_327_037_323_877_3;
        let k = (std::f64::consts::PI * f0 / fs).tan();
        let a0 = 1.0 + k / q + k * k;
        Self {
            b0: 1.0 / a0,
            b1: -2.0 / a0,
            b2: 1.0 / a0,
            neg_a1: -2.0 * (k * k - 1.0) / a0,
            neg_a2: -(1.0 - k / q + k * k) / a0,
            state: [[0.0; MAX_CHANNELS]; 2],
        }
    }

    #[inline(always)]
    fn step(&mut self, channel: usize, x: f64) -> f64 {
        let z0 = self.state[0][channel];
        let z1 = self.state[1][channel];
        let y = self.b0 * x + z0;
        self.state[0][channel] = self.b1 * x + self.neg_a1 * y + z1;
        self.state[1][channel] = self.b2 * x + self.neg_a2 * y;
        y
    }
}

/// ITU-R BS.1770-4 channel weighting factors `G_i`.
/// - Mono / Stereo: 1.0 per channel.
/// - 5.1 / 7.1 (`FL, FR, FC, LFE, RL/SL, RR/SR, ...`): L/R/C = 1.0, LFE = 0.0, surrounds = +1.5 dB (~1.4125).
fn channel_weights(channels: usize) -> [f64; MAX_CHANNELS] {
    let mut w = [1.0; MAX_CHANNELS];
    if channels >= 6 {
        w[3] = 0.0; // LFE excluded by BS.1770-4
        for slot in &mut w[4..channels.min(MAX_CHANNELS)] {
            *slot = 1.412_537_544_622_754_4; // 10^(1.5 / 10)
        }
    }
    w
}

/// Online EBU R128 / ITU-R BS.1770-4 loudness meter with 400 ms momentary blocks (75% overlap),
/// two-stage loudness gating (-70 LUFS absolute, -10 LU relative), and sample peak tracking.
#[derive(Clone, Debug)]
pub struct LoudnessMeter {
    rate: u32,
    channels: usize,
    weights: [f64; MAX_CHANNELS],
    stage1: KWeightBiquad,
    stage2: KWeightBiquad,
    /// Frames per 100 ms hop (4 hops = 400 ms momentary block with 75% overlap).
    step_frames: usize,
    /// Frames accumulated in the current 100 ms sub-block.
    in_step: usize,
    /// Weighted K-filtered energy sum in the current 100 ms sub-block.
    cur_step_energy: f64,
    /// Ring of last 4 sub-block mean-square energies (400 ms momentary window).
    momentary_ring: [f64; 4],
    momentary_pos: usize,
    steps_completed: u64,
    /// Ring of last 30 sub-block energies (3.0 s short-term window).
    short_ring: [f64; 30],
    short_pos: usize,
    /// Latest 400 ms momentary loudness in LUFS.
    last_momentary_lufs: Option<f32>,
    /// Latest 3.0 s short-term loudness in LUFS.
    last_short_term_lufs: Option<f32>,
    /// Fixed-size 0.05 LU histogram over `[-70.0, +20.0)` LUFS storing `(block_count, energy_sum)`.
    hist: Vec<(u64, f64)>,
    abs_gated_count: u64,
    abs_gated_energy: f64,
    /// Maximum absolute normalized sample peak observed across all channels (`1.0` = 0 dBFS).
    peak: f64,
    total_frames: u64,
}

impl LoudnessMeter {
    pub fn new(rate: u32, channels: u8) -> Self {
        let rate = rate.max(8_000);
        let ch = usize::from(channels).clamp(1, MAX_CHANNELS);
        let step_frames = ((u64::from(rate) + 5) / 10).max(1) as usize;
        Self {
            rate,
            channels: ch,
            weights: channel_weights(ch),
            stage1: KWeightBiquad::pre_shelf(rate),
            stage2: KWeightBiquad::rlb_highpass(rate),
            step_frames,
            in_step: 0,
            cur_step_energy: 0.0,
            momentary_ring: [0.0; 4],
            momentary_pos: 0,
            steps_completed: 0,
            short_ring: [0.0; 30],
            short_pos: 0,
            last_momentary_lufs: None,
            last_short_term_lufs: None,
            hist: vec![(0, 0.0); HIST_BINS],
            abs_gated_count: 0,
            abs_gated_energy: 0.0,
            peak: 0.0,
            total_frames: 0,
        }
    }

    /// Feeds interleaved full-scale `i32` PCM frames into the meter.
    pub fn add_frames(&mut self, samples: &[i32]) {
        let ch = self.channels;
        for frame in samples.chunks_exact(ch) {
            let mut frame_energy = 0.0;
            for (c, &raw) in frame.iter().enumerate() {
                let x = f64::from(raw) / FULL_SCALE;
                let abs = x.abs();
                if abs > self.peak {
                    self.peak = abs;
                }
                let w = self.weights[c];
                if w > 0.0 {
                    let k1 = self.stage1.step(c, x);
                    let k2 = self.stage2.step(c, k1);
                    frame_energy += w * k2 * k2;
                }
            }
            self.push_frame_energy(frame_energy);
        }
    }

    /// Feeds interleaved normalized `f64` (`±1.0` = full scale) frames into the meter.
    pub fn add_f64_frames(&mut self, samples: &[f64]) {
        let ch = self.channels;
        for frame in samples.chunks_exact(ch) {
            let mut frame_energy = 0.0;
            for (c, &raw) in frame.iter().enumerate() {
                let x = if raw.is_finite() { raw } else { 0.0 };
                let abs = x.abs();
                if abs > self.peak {
                    self.peak = abs;
                }
                let w = self.weights[c];
                if w > 0.0 {
                    let k1 = self.stage1.step(c, x);
                    let k2 = self.stage2.step(c, k1);
                    frame_energy += w * k2 * k2;
                }
            }
            self.push_frame_energy(frame_energy);
        }
    }

    #[inline]
    fn push_frame_energy(&mut self, frame_energy: f64) {
        self.cur_step_energy += frame_energy;
        self.in_step += 1;
        self.total_frames += 1;
        if self.in_step >= self.step_frames {
            let step_mean = self.cur_step_energy / (self.in_step as f64);
            self.cur_step_energy = 0.0;
            self.in_step = 0;
            self.commit_step(step_mean);
        }
    }

    fn commit_step(&mut self, step_mean: f64) {
        self.momentary_ring[self.momentary_pos] = step_mean;
        self.momentary_pos = (self.momentary_pos + 1) % 4;
        self.short_ring[self.short_pos] = step_mean;
        self.short_pos = (self.short_pos + 1) % 30;
        self.steps_completed += 1;

        if self.steps_completed >= 4 {
            let z_m = 0.25 * self.momentary_ring.iter().sum::<f64>();
            if z_m > 0.0 {
                let l_m = -0.691 + 10.0 * z_m.log10();
                self.last_momentary_lufs = Some(l_m as f32);
                if l_m > ABSOLUTE_GATE_LUFS {
                    self.abs_gated_count += 1;
                    self.abs_gated_energy += z_m;
                    let idx = (((l_m - HIST_MIN_LUFS) / HIST_STEP_LU).floor() as isize)
                        .clamp(0, (HIST_BINS - 1) as isize) as usize;
                    let bin = &mut self.hist[idx];
                    bin.0 += 1;
                    bin.1 += z_m;
                }
            } else {
                self.last_momentary_lufs = Some(f32::NEG_INFINITY);
            }
        }

        if self.steps_completed >= 30 {
            let z_s = self.short_ring.iter().sum::<f64>() / 30.0;
            self.last_short_term_lufs = if z_s > 0.0 {
                Some((-0.691 + 10.0 * z_s.log10()) as f32)
            } else {
                Some(f32::NEG_INFINITY)
            };
        }
    }

    /// Latest 400 ms momentary loudness in LUFS, if at least 400 ms has elapsed.
    pub fn momentary_lufs(&self) -> Option<f32> {
        self.last_momentary_lufs.filter(|v| v.is_finite())
    }

    /// Latest 3.0 s short-term loudness in LUFS, if at least 3.0 s has elapsed.
    pub fn short_term_lufs(&self) -> Option<f32> {
        self.last_short_term_lufs.filter(|v| v.is_finite())
    }

    /// EBU R128 integrated loudness in LUFS after absolute (-70 LUFS) and relative (-10 LU) gating.
    /// Returns `None` if no 400 ms blocks exceeded the -70 LUFS absolute gate.
    pub fn integrated_lufs(&self) -> Option<f32> {
        if self.abs_gated_count == 0 || self.abs_gated_energy <= 0.0 {
            return None;
        }
        let mean_abs = self.abs_gated_energy / (self.abs_gated_count as f64);
        let ungated_lufs = -0.691 + 10.0 * mean_abs.log10();
        let rel_threshold = ungated_lufs + RELATIVE_GATE_OFFSET_LU;

        let start_bin = if rel_threshold <= HIST_MIN_LUFS {
            0
        } else if rel_threshold >= HIST_MAX_LUFS {
            HIST_BINS
        } else {
            (((rel_threshold - HIST_MIN_LUFS) / HIST_STEP_LU).floor() as usize).min(HIST_BINS)
        };

        let mut count = 0u64;
        let mut energy = 0.0;
        for (idx, &(c, e)) in self.hist.iter().enumerate().skip(start_bin) {
            if c == 0 {
                continue;
            }
            let bin_center = HIST_MIN_LUFS + (idx as f64 + 0.5) * HIST_STEP_LU;
            if bin_center > rel_threshold {
                count += c;
                energy += e;
            }
        }
        if count == 0 || energy <= 0.0 {
            return Some(ungated_lufs as f32);
        }
        Some((-0.691 + 10.0 * (energy / (count as f64)).log10()) as f32)
    }

    /// Maximum sample peak observed so far (`1.0` = full scale `i32`).
    pub fn peak(&self) -> f32 {
        self.peak as f32
    }

    /// Total source frames fed to this meter.
    pub fn measured_frames(&self) -> u64 {
        self.total_frames
    }

    /// Total duration fed to this meter in seconds.
    pub fn measured_secs(&self) -> f32 {
        self.total_frames as f32 / (self.rate as f32)
    }

    /// Number of 400 ms momentary blocks that exceeded the -70 LUFS absolute gate.
    pub fn gated_blocks(&self) -> u64 {
        self.abs_gated_count
    }
}

/// Real-time gain normalizer with click-free exponential gain smoothing and soft-knee
/// `-1.0 dBFS` headroom protection when applying positive gain.
#[derive(Clone, Debug)]
pub struct GainNormalizer {
    enabled: bool,
    current_gain: f64,
    target_gain: f64,
    smooth_coeff: f64,
}

impl GainNormalizer {
    /// Creates a normalizer for `rate`, initializing directly at the starting gain so frame 0
    /// plays at the right loudness without an initial jump.
    pub fn new(rate: u32, enabled: bool, initial_gain_db: f32) -> Self {
        let rate = f64::from(rate.max(8_000));
        let smooth_coeff = (1.0 - (-1.0 / (rate * SMOOTH_TAU_SECS)).exp()).clamp(1e-6, 1.0);
        let gain = if enabled {
            db_to_linear(initial_gain_db)
        } else {
            1.0
        };
        Self {
            enabled,
            current_gain: gain,
            target_gain: gain,
            smooth_coeff,
        }
    }

    /// Smoothly updates the normalizer target (zero clicks on toggle, target LUFS change, or
    /// track boundary).
    pub fn set(&mut self, enabled: bool, gain_db: f32) {
        self.enabled = enabled;
        self.target_gain = if enabled { db_to_linear(gain_db) } else { 1.0 };
    }

    /// Updates the track gain in dB for a frame-accurate RT boundary transition while keeping the
    /// current `enabled` state. When `snap` is `true` (entering/leaving a crossfade overlap whose
    /// PCM already carries the exact complementary attenuation), updates `current_gain` on the
    /// exact boundary frame so total output gain stays sample-accurately continuous.
    pub fn set_track_gain(&mut self, gain_db: f32, snap: bool) {
        if !self.enabled {
            return;
        }
        let linear = db_to_linear(gain_db);
        self.target_gain = linear;
        if snap {
            self.current_gain = linear;
        }
    }

    /// Whether loudness normalisation is currently enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// True when disabled and the gain smoother has settled back to unity (`1.0`).
    #[inline]
    pub fn is_bypassed(&self) -> bool {
        !self.enabled && (self.current_gain - 1.0).abs() < 1e-5
    }

    /// Current smoothed linear gain factor.
    pub fn current_gain(&self) -> f64 {
        self.current_gain
    }

    #[inline(always)]
    fn advance_gain(&mut self) -> f64 {
        let diff = self.target_gain - self.current_gain;
        if diff.abs() < 1e-7 {
            self.current_gain = self.target_gain;
        } else {
            self.current_gain += diff * self.smooth_coeff;
        }
        self.current_gain
    }

    #[inline(always)]
    fn shape_sample(x: f64, gain: f64) -> i32 {
        let y = x * gain;
        let shaped = if gain > 1.0 + 1e-6 {
            soft_limit_ceiling(y)
        } else {
            y.clamp(-1.0, 1.0)
        };
        round_i32(shaped * FULL_SCALE)
    }

    /// Processes a single stereo frame `[L, R]` on the real-time audio path.
    #[inline(always)]
    pub fn process_stereo_frame(&mut self, frame: [i32; 2]) -> [i32; 2] {
        let g = self.advance_gain();
        let l = f64::from(frame[0]) / FULL_SCALE;
        let r = f64::from(frame[1]) / FULL_SCALE;
        [Self::shape_sample(l, g), Self::shape_sample(r, g)]
    }

    /// Processes interleaved stereo full-scale `i32` samples in place.
    pub fn process(&mut self, samples: &mut [i32]) {
        self.process_channels(samples, 2);
    }

    /// Processes interleaved `channels` (1..=8) full-scale `i32` samples in place, applying the
    /// same smoothed gain across all channels to preserve stereo/surround spatial balance.
    pub fn process_channels(&mut self, samples: &mut [i32], channels: usize) {
        if self.is_bypassed() || channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        if channels == 2 {
            for frame in samples.as_chunks_mut::<2>().0 {
                *frame = self.process_stereo_frame(*frame);
            }
            return;
        }
        for frame in samples.chunks_exact_mut(channels) {
            let g = self.advance_gain();
            for sample in frame.iter_mut() {
                let x = f64::from(*sample) / FULL_SCALE;
                *sample = Self::shape_sample(x, g);
            }
        }
    }
}

#[inline]
fn db_to_linear(gain_db: f32) -> f64 {
    if !gain_db.is_finite() {
        return 1.0;
    }
    let clamped = f64::from(gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB));
    10.0_f64.powf(clamped / 20.0)
}

/// Transparent linear pass-through below [`SOFT_KNEE_START`], smooth C1 `tanh` soft-knee above,
/// asymptotically bounded strictly below [`CEILING_LINEAR`] (`-1.0 dBFS`).
#[inline(always)]
fn soft_limit_ceiling(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let abs = x.abs();
    if abs <= SOFT_KNEE_START {
        x
    } else {
        let headroom = CEILING_LINEAR - SOFT_KNEE_START;
        let over = (abs - SOFT_KNEE_START) / headroom;
        x.signum() * (SOFT_KNEE_START + headroom * over.tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo_sine(rate: u32, freq_hz: f64, peak_dbfs: f64, secs: f64) -> Vec<i32> {
        let frames = (f64::from(rate) * secs).round() as usize;
        let amp = 10.0_f64.powf(peak_dbfs / 20.0) * FULL_SCALE;
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f64 / f64::from(rate);
            let s = round_i32((2.0 * std::f64::consts::PI * freq_hz * t).sin() * amp);
            pcm.push(s);
            pcm.push(s);
        }
        pcm
    }

    #[test]
    fn ebu_r128_k_weighting_reads_1khz_stereo_sine_accurately_across_sample_rates() {
        // EBU Tech 3341 reference: a stereo 1 kHz sine wave at peak -18 dBFS measures ~ -18.0 LUFS
        // (and at -23 dBFS measures ~ -23.0 LUFS) across all supported sample rates.
        for &rate in &[44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000] {
            let pcm = stereo_sine(rate, 1_000.0, -18.0, 2.0);
            let mut meter = LoudnessMeter::new(rate, 2);
            meter.add_frames(&pcm);
            let lufs = meter
                .integrated_lufs()
                .expect("1 kHz -18 dBFS sine produces integrated LUFS");
            assert!(
                (lufs - (-18.0)).abs() <= 0.5,
                "rate={rate} Hz measured {lufs:.3} LUFS, expected -18.0 ± 0.5"
            );
            let expected_peak = 10.0_f32.powf(-18.0 / 20.0);
            assert!(
                (meter.peak() - expected_peak).abs() < 0.01,
                "rate={rate} Hz peak={} expected={expected_peak}",
                meter.peak()
            );
        }
    }

    #[test]
    fn ebu_r128_absolute_gate_ignores_silence_and_quiet_noise_below_minus_70_lufs() {
        let rate = 48_000;
        let quiet = stereo_sine(rate, 1_000.0, -78.0, 2.0);
        let mut meter = LoudnessMeter::new(rate, 2);
        meter.add_frames(&quiet);
        assert_eq!(meter.gated_blocks(), 0);
        assert_eq!(meter.integrated_lufs(), None);

        // Relative gate: 2 s of -14 dBFS audio + 4 s of -35 dBFS quiet tail (-21 LU below)
        // must remain close to -14 LUFS because the -35 dBFS tail falls below the -10 LU relative gate.
        let loud = stereo_sine(rate, 1_000.0, -14.0, 2.0);
        let tail = stereo_sine(rate, 1_000.0, -35.0, 4.0);
        let mut gated = LoudnessMeter::new(rate, 2);
        gated.add_frames(&loud);
        gated.add_frames(&tail);
        let lufs = gated.integrated_lufs().expect("loud + quiet gated reading");
        assert!(
            (lufs - (-14.0)).abs() <= 0.6,
            "relative gate failed: measured {lufs:.2} LUFS (expected ~ -14.0 LUFS)"
        );
    }

    #[test]
    fn gain_normalizer_ramps_smoothly_and_enforces_minus_1_dbfs_headroom() {
        let rate = 48_000;
        let mut norm = GainNormalizer::new(rate, false, 0.0);
        assert!(norm.is_bypassed());

        // Step change from 0 dB -> +12 dB ramps smoothly without a hard discontinuity.
        norm.set(true, 12.0);
        assert!(!norm.is_bypassed());
        let mut gains = Vec::new();
        for _ in 0..4_800 {
            let _ = norm.process_stereo_frame([10_000, 10_000]);
            gains.push(norm.current_gain());
        }
        // First sample stays very close to 1.0 (no sudden click step).
        assert!(
            (gains[0] - 1.0).abs() < 0.02,
            "initial step too abrupt: {}",
            gains[0]
        );
        // Monotonically approaches +12 dB (~3.981 linear) after ~100 ms.
        for pair in gains.windows(2) {
            assert!(pair[1] >= pair[0] - 1e-12, "non-monotonic ramp");
        }
        let target = 10.0_f64.powf(12.0 / 20.0);
        assert!(
            (*gains.last().unwrap() - target).abs() < 0.1,
            "settled gain {} vs target {target}",
            gains.last().unwrap()
        );

        // Positive boost on hot -3 dBFS audio must NEVER hard-clip and stays <= -1.0 dBFS ceiling.
        let mut hot = stereo_sine(rate, 1_000.0, -3.0, 0.25);
        let mut hot_norm = GainNormalizer::new(rate, true, 12.0);
        hot_norm.process(&mut hot);
        let ceiling_i32 = (CEILING_LINEAR * FULL_SCALE).ceil() as i32;
        for &s in &hot {
            assert!(
                s.abs() <= ceiling_i32 + 1,
                "sample {s} exceeded -1.0 dBFS ceiling ({ceiling_i32})"
            );
        }

        // Disabling ramps smoothly back to unity and then bypasses.
        hot_norm.set(false, 12.0);
        for _ in 0..24_000 {
            let _ = hot_norm.process_stereo_frame([0, 0]);
        }
        assert!(hot_norm.is_bypassed());
    }

    #[test]
    fn compute_gain_db_respects_peak_headroom_and_bounds() {
        // Loud -10 LUFS track targeting -16 LUFS -> -6 dB attenuation.
        assert!((compute_gain_db(-10.0, Some(0.99), -16.0) - (-6.0)).abs() < 0.01);
        // Quiet -22 LUFS track with peak 0.8 (-1.94 dBFS) targeting -16 LUFS (+6 dB wanted)
        // is headroom-clamped so peak does not exceed -1.0 dBFS (~+0.94 dB max boost).
        let clamped = compute_gain_db(-22.0, Some(0.8), -16.0);
        assert!(clamped > 0.5 && clamped < 1.0, "clamped={clamped}");
        // Quiet track with tiny peak 0.1 (-20 dBFS) gets full +6 dB boost.
        assert!((compute_gain_db(-22.0, Some(0.1), -16.0) - 6.0).abs() < 0.01);
        // Very quiet track with full-scale peak (1.0) gets 0 dB (no boost, no extra attenuation).
        assert_eq!(compute_gain_db(-22.0, Some(1.0), -16.0), 0.0);
    }
}
