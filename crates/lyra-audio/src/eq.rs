//! Ten-band graphic equalizer: a preamp, peaking filters on f64 and a look-ahead peak limiter.
//!
//! Neighbouring boosts add up, so a preset lifts parts of the spectrum by more than its highest
//! slider (Dance: +7 dB on the slider, +8.7 dB at 63 Hz), and most masters already peak at full
//! scale. The limiter lowers all channels together by as much as the audio really needs. Quiet
//! audio, or audio that Sound Check or a negative preamp has already turned down, passes with
//! exactly the gains on the sliders.

use crate::limiter::{LimiterGain, smoothing};
use crate::loudness::CEILING_LINEAR;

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
const FULL_SCALE: f64 = 2_147_483_648.0;
/// How far the limiter sees a peak coming.
const LOOKAHEAD_SECS: f64 = 0.005;
/// Time constant of every change to the sliders, the preamp and the on/off switch.
const GLIDE_SECS: f64 = 0.020;
/// Glides this close to their target, relatively, land on it.
const SETTLED: f64 = 1e-7;
/// Filter states below this are inaudible. Zeroing them keeps silence from decaying into
/// denormals, which are slow to compute with.
const TINY: f64 = 1e-20;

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

/// A value that moves exponentially to its target.
#[derive(Clone, Copy, Debug)]
struct Glide {
    now: f64,
    target: f64,
}

impl Glide {
    fn at(value: f64) -> Self {
        Self {
            now: value,
            target: value,
        }
    }

    fn settled(&self) -> bool {
        self.now == self.target
    }

    #[inline(always)]
    fn step(&mut self, speed: f64) {
        self.now += (self.target - self.now) * speed;
        if (self.target - self.now).abs() <= self.target * SETTLED {
            self.now = self.target;
        }
    }
}

/// Peaking filter with the response of the RBJ cookbook one, as a trapezoidal state-variable
/// filter (Simper, "Linear Trapezoidal Integrated SVF"). Its two states stay valid while the gain
/// moves, so the gain can change on every sample. At 0 dB the output is the input, bit for bit.
#[derive(Clone, Copy, Debug)]
struct Band {
    /// `tan(pi * frequency / rate)`. 0.0 for a band the rate cannot carry.
    g: f64,
    /// Square root of the linear gain.
    amp: Glide,
    a1: f64,
    a2: f64,
    a3: f64,
    mix: f64,
    state: [[f64; MAX_CHANNELS]; 2],
}

impl Band {
    fn new(rate: u32, freq: f64) -> Self {
        let rate = f64::from(rate);
        let mut band = Self {
            g: if freq * 2.0 < rate {
                (std::f64::consts::PI * freq / rate).tan()
            } else {
                0.0
            },
            amp: Glide::at(1.0),
            a1: 0.0,
            a2: 0.0,
            a3: 0.0,
            mix: 0.0,
            state: [[0.0; MAX_CHANNELS]; 2],
        };
        band.tune();
        band
    }

    fn set_target(&mut self, gain_db: f64) {
        self.amp.target = if self.g > 0.0 {
            10f64.powf(gain_db / 40.0)
        } else {
            1.0
        };
    }

    fn is_identity(&self) -> bool {
        self.amp.now == 1.0 && self.amp.target == 1.0
    }

    #[inline(always)]
    fn tune(&mut self) {
        let k = 1.0 / (Q * self.amp.now);
        self.a1 = 1.0 / (1.0 + self.g * (self.g + k));
        self.a2 = self.g * self.a1;
        self.a3 = self.g * self.a2;
        self.mix = k * (self.amp.now * self.amp.now - 1.0);
    }

    #[inline(always)]
    fn step(&mut self, frame: &mut [f64]) {
        let [s1, s2] = &mut self.state;
        for ((x, s1), s2) in frame.iter_mut().zip(s1).zip(s2) {
            let v3 = *x - *s2;
            let v1 = self.a1 * *s1 + self.a2 * v3;
            let v2 = *s2 + self.a2 * *s1 + self.a3 * v3;
            *s1 = 2.0 * v1 - *s1;
            *s2 = 2.0 * v2 - *s2;
            *x += self.mix * v1;
        }
    }
}

#[inline(always)]
fn round_i32(x: f64) -> i32 {
    // Inline branchless round-half-away-from-zero with Rust's saturating float-to-int cast
    // avoids libm `round@PLT` calls on baseline x86_64 while clamping to [i32::MIN, i32::MAX].
    (x + 0.5_f64.copysign(x)) as i32
}

/// Equalizer for one interleaved stream of up to 7.1 channels at a fixed rate.
///
/// The limiter looks ahead by reading ahead: `push` takes frames early and `pop` returns them in
/// step with the source, so switching the equalizer on or off neither skips nor repeats audio.
/// Every change glides, and a flat or disabled equalizer ends up as an exact bypass that takes
/// no frames at all.
#[derive(Debug)]
pub struct EqFilter {
    lookahead: usize,
    speed: f64,
    preamp: Glide,
    /// Highest level the limiter lets through. Rises to full scale to let go for a bypass.
    ceiling: Glide,
    bands: [Band; 10],
    /// Bands that are not at 0 dB, first `active_len` entries.
    active: [u8; 10],
    active_len: usize,
    gliding: bool,
    limiter: LimiterGain,
    /// Whether frames go through the filter, as opposed to around it.
    open: bool,
    /// Frames read ahead: `ready` finished ones from `head`, then `waiting` for their gain.
    frames: Vec<[f64; MAX_CHANNELS]>,
    head: usize,
    ready: usize,
    waiting: usize,
    /// Limiter steps since the oldest waiting frame arrived.
    seen: usize,
    until_sweep: usize,
}

impl EqFilter {
    /// Most frames to [`push`](Self::push) at once.
    pub(crate) const BLOCK: usize = 64;

    /// Frames an active filter reads ahead of the ones it returns.
    pub(crate) fn lookahead_frames(rate: u32) -> usize {
        (f64::from(rate) * LOOKAHEAD_SECS) as usize
    }

    /// A bypassed filter.
    pub fn new(rate: u32) -> Self {
        let lookahead = Self::lookahead_frames(rate);
        Self {
            lookahead,
            speed: smoothing(f64::from(rate), GLIDE_SECS),
            preamp: Glide::at(1.0),
            ceiling: Glide::at(FULL_SCALE),
            bands: EQ_BANDS_HZ.map(|freq| Band::new(rate, freq)),
            active: [0; 10],
            active_len: 0,
            gliding: false,
            limiter: LimiterGain::new(rate, lookahead),
            open: false,
            frames: vec![[0.0; MAX_CHANNELS]; (lookahead + Self::BLOCK).next_power_of_two()],
            head: 0,
            ready: 0,
            waiting: 0,
            seen: 0,
            until_sweep: Self::BLOCK,
        }
    }

    /// A filter that has these settings from the first frame on.
    pub fn with_settings(rate: u32, eq: Option<&Equalizer>) -> Self {
        let mut filter = Self::new(rate);
        filter.set(eq);
        filter.preamp.now = filter.preamp.target;
        filter.ceiling.now = filter.ceiling.target;
        for band in &mut filter.bands {
            band.amp.now = band.amp.target;
            band.tune();
        }
        filter
    }

    /// Moves to new settings without a click. None, or a flat equalizer, moves to an exact
    /// bypass.
    pub fn set(&mut self, eq: Option<&Equalizer>) {
        let eq = eq.copied().unwrap_or_default();
        self.preamp.target = 10f64.powf(db(eq.preamp_db) / 20.0);
        self.active_len = 0;
        for (i, (band, &gain)) in self.bands.iter_mut().zip(&eq.bands_db).enumerate() {
            if band.is_identity() {
                band.state = [[0.0; MAX_CHANNELS]; 2];
            }
            band.set_target(db(gain));
            if !band.is_identity() {
                self.active[self.active_len] = i as u8;
                self.active_len += 1;
            }
        }
        self.ceiling.target = if self.is_target_flat() {
            FULL_SCALE
        } else {
            CEILING_LINEAR * FULL_SCALE
        };
        self.gliding = true;
        self.limiter.forget_sustained();
        self.reopen();
    }

    fn is_target_flat(&self) -> bool {
        self.preamp.target == 1.0 && self.bands.iter().all(|band| band.amp.target == 1.0)
    }

    /// Starts or stops taking frames. Frames already taken come out before a stopped filter
    /// starts again.
    fn reopen(&mut self) {
        if self.open {
            self.open = !(self.is_target_flat()
                && self.active_len == 0
                && self.preamp.settled()
                && self.ceiling.settled()
                && self.limiter.is_unity());
        } else if self.held_frames() == 0 {
            self.open = !self.is_target_flat();
        }
    }

    /// True when frames go straight past the filter.
    pub fn is_bypassed(&self) -> bool {
        !self.open && self.held_frames() == 0
    }

    /// Frames taken from the source and not returned yet.
    pub(crate) fn held_frames(&self) -> usize {
        self.ready + self.waiting
    }

    /// Source frames that must be available to be sure of `count` frames of output.
    pub(crate) fn frames_needed(&self, count: usize) -> usize {
        if self.is_bypassed() {
            count
        } else {
            (count + self.lookahead).saturating_sub(self.held_frames())
        }
    }

    /// Source frames to [`push`](Self::push) next, towards `count` frames of output.
    pub(crate) fn frames_wanted(&self, count: usize) -> usize {
        if self.open {
            self.frames_needed(count).min(Self::BLOCK)
        } else {
            0
        }
    }

    /// Takes the next [`frames_wanted`](Self::frames_wanted) interleaved frames, or fewer.
    pub(crate) fn push(&mut self, samples: impl Iterator<Item = i32>, channels: usize) {
        if channels == 2 {
            self.push_frames(samples, 2);
        } else {
            self.push_frames(samples, channels);
        }
        self.reopen();
    }

    #[inline(always)]
    fn push_frames(&mut self, mut samples: impl Iterator<Item = i32>, channels: usize) {
        let mask = self.frames.len() - 1;
        let relax = self.ceiling.target == FULL_SCALE;
        'frames: loop {
            let mut frame = [0.0; MAX_CHANNELS];
            for x in &mut frame[..channels] {
                let Some(sample) = samples.next() else {
                    break 'frames;
                };
                *x = f64::from(sample);
            }
            if self.gliding {
                self.glide();
            }
            for x in &mut frame[..channels] {
                *x *= self.preamp.now;
            }
            for &band in &self.active[..self.active_len] {
                self.bands[usize::from(band)].step(&mut frame[..channels]);
            }
            let peak = frame[..channels]
                .iter()
                .fold(0.0, |m: f64, x| m.max(x.abs()));
            let allowed = if peak > self.ceiling.now {
                self.ceiling.now / peak
            } else {
                1.0
            };
            debug_assert!(self.held_frames() < self.frames.len());
            let tail = self.head + self.held_frames();
            self.frames[tail & mask] = frame;
            self.waiting += 1;
            self.advance_limiter(allowed, relax, channels);
            self.until_sweep -= 1;
            if self.until_sweep == 0 {
                self.sweep();
            }
        }
    }

    /// Gives the oldest waiting frame its gain once the limiter has seen its whole look-ahead.
    #[inline(always)]
    fn advance_limiter(&mut self, allowed: f64, relax: bool, channels: usize) {
        let gain = self.limiter.push(allowed, relax);
        self.seen += 1;
        if self.seen > self.lookahead {
            let mask = self.frames.len() - 1;
            for x in &mut self.frames[(self.head + self.ready) & mask][..channels] {
                *x *= gain;
            }
            self.ready += 1;
            self.waiting -= 1;
            self.seen = if self.waiting == 0 { 0 } else { self.seen - 1 };
        }
    }

    /// Returns the oldest frame if it is finished. `ended` means that no more frames will be
    /// pushed before the held ones are out.
    #[inline(always)]
    pub(crate) fn pop(&mut self, ended: bool, channels: usize) -> Option<[i32; MAX_CHANNELS]> {
        while self.ready == 0 {
            if self.waiting == 0 || !(ended || !self.open) {
                return None;
            }
            self.advance_limiter(1.0, !self.open, channels);
        }
        let frame = self.frames[self.head & (self.frames.len() - 1)];
        self.head = self.head.wrapping_add(1);
        self.ready -= 1;
        if self.held_frames() == 0 {
            self.reopen();
        }
        let mut out = [0; MAX_CHANNELS];
        for (out, x) in out[..channels].iter_mut().zip(frame) {
            *out = round_i32(x);
        }
        Some(out)
    }

    #[cold]
    #[inline(never)]
    fn glide(&mut self) {
        self.preamp.step(self.speed);
        self.ceiling.step(self.speed);
        let mut settled = self.preamp.settled() && self.ceiling.settled();
        for &i in &self.active[..self.active_len] {
            let band = &mut self.bands[usize::from(i)];
            band.amp.step(self.speed);
            band.tune();
            settled &= band.amp.settled();
        }
        if settled {
            self.gliding = false;
            let mut kept = 0;
            for slot in 0..self.active_len {
                let i = self.active[slot];
                if !self.bands[usize::from(i)].is_identity() {
                    self.active[kept] = i;
                    kept += 1;
                }
            }
            self.active_len = kept;
        }
    }

    #[cold]
    #[inline(never)]
    fn sweep(&mut self) {
        self.until_sweep = Self::BLOCK;
        for state in self
            .bands
            .iter_mut()
            .flat_map(|b| b.state.as_flattened_mut())
        {
            if state.abs() < TINY {
                *state = 0.0;
            }
        }
    }

    /// Filters a complete passage of interleaved stereo full-scale i32 samples in place.
    pub fn process(&mut self, samples: &mut [i32]) {
        self.process_channels(samples, 2);
    }

    /// Filters a complete passage of interleaved full-scale i32 samples with `channels` (1..=8)
    /// per frame in place. The limiter cannot see past the end of `samples`. A bypassed filter
    /// does not touch them.
    pub fn process_channels(&mut self, samples: &mut [i32], channels: usize) {
        if channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        let total = samples.len() / channels;
        let (mut read, mut written) = (0, 0);
        while written < total && !self.is_bypassed() {
            let count = self.frames_wanted(total - written).min(total - read);
            let block = &samples[read * channels..(read + count) * channels];
            self.push(block.iter().copied(), channels);
            read += count;
            while let Some(frame) = self.pop(read == total, channels) {
                samples[written * channels..(written + 1) * channels]
                    .copy_from_slice(&frame[..channels]);
                written += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::EqualizerPreset;

    fn preset(preset: EqualizerPreset) -> Equalizer {
        Equalizer {
            preamp_db: 0.0,
            bands_db: preset.bands(),
        }
    }

    /// Plays `source` in blocks, as the output does. `before` runs ahead of every frame that is
    /// a multiple of 1024.
    fn stream(
        filter: &mut EqFilter,
        source: &[i32],
        channels: usize,
        mut before: impl FnMut(usize, &mut EqFilter),
    ) -> Vec<i32> {
        let total = source.len() / channels;
        let mut out = Vec::with_capacity(source.len());
        let mut read = 0;
        while out.len() < source.len() {
            let written = out.len() / channels;
            let quantum = 1024 - written % 1024;
            if quantum == 1024 {
                before(written, filter);
            }
            if filter.is_bypassed() {
                let end = (written + quantum).min(total);
                out.extend_from_slice(&source[written * channels..end * channels]);
                read = end;
                continue;
            }
            let count = filter.frames_wanted(quantum).min(total - read);
            let block = &source[read * channels..(read + count) * channels];
            filter.push(block.iter().copied(), channels);
            read += count;
            for _ in 0..quantum {
                let Some(frame) = filter.pop(read == total, channels) else {
                    break;
                };
                out.extend_from_slice(&frame[..channels]);
            }
        }
        out
    }

    fn tone(rate: u32, freq: f64, amplitude: f64, frames: usize, channels: usize) -> Vec<i32> {
        (0..frames)
            .flat_map(|i| {
                let phase = 2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate);
                let s = round_i32(phase.sin() * amplitude * FULL_SCALE);
                std::iter::repeat_n(s, channels)
            })
            .collect()
    }

    #[test]
    fn switching_presets_live_makes_no_clicks() {
        // A click bends the waveform. The second difference of a 60 Hz tone is tiny, so any
        // bend stands out: applying presets at once measures above 0.4 times the amplitude.
        for (rate, channels) in [(44_100, 2), (48_000, 6), (96_000, 8)] {
            for amplitude in [0.1, 1.0] {
                let source = tone(rate, 60.0, amplitude, rate as usize * 3 / 2, channels);
                let mut filter = EqFilter::new(rate);
                let mut next = 0;
                let out = stream(&mut filter, &source, channels, |frame, filter| {
                    // Often enough to interrupt glides half way.
                    if frame % 3072 == 0 {
                        next += 1;
                        let to = EqualizerPreset::ALL[next * 5 % 13];
                        filter.set((next % 4 != 0).then_some(&preset(to)));
                    }
                });
                let left: Vec<f64> = out
                    .chunks_exact(channels)
                    .map(|frame| {
                        assert!(frame.iter().all(|&s| s == frame[0]));
                        f64::from(frame[0]) / FULL_SCALE
                    })
                    .collect();
                let bend = left
                    .windows(3)
                    .fold(0.0f64, |m, w| m.max((w[2] - 2.0 * w[1] + w[0]).abs()));
                assert!(bend < 0.005 * amplitude, "{rate} Hz {amplitude}: {bend}");
                assert!(left.iter().all(|x| x.abs() <= 1.0));
            }
        }
    }

    #[test]
    fn channels_share_one_gain_so_the_image_stays_put() {
        for channels in [2usize, 6, 8] {
            let level = |c: usize| 1.0 / (c + 1) as f64;
            let mono = tone(48_000, 62.5, 1.0, 48_000, 1);
            let source: Vec<i32> = mono
                .iter()
                .flat_map(|&s| (0..channels).map(move |c| round_i32(f64::from(s) * level(c))))
                .collect();
            let mut filter = EqFilter::with_settings(48_000, Some(&preset(EqualizerPreset::Dance)));
            let out = stream(&mut filter, &source, channels, |_, _| {});
            for frame in out.chunks_exact(channels) {
                for (c, &s) in frame.iter().enumerate() {
                    let want = f64::from(frame[0]) * level(c);
                    assert!(
                        (f64::from(s) - want).abs() <= 8.0,
                        "channel {c}: {s} {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn long_silence_leaves_no_denormals_behind() {
        let rate = 44_100;
        let all = Equalizer {
            preamp_db: 0.0,
            bands_db: [
                12.0, -12.0, 12.0, -12.0, 12.0, -12.0, 12.0, -12.0, 12.0, -12.0,
            ],
        };
        let mut filter = EqFilter::with_settings(rate, Some(&all));
        let mut source = tone(rate, 440.0, 1.0, rate as usize / 10, 2);
        source.resize(source.len() + rate as usize * 2 * 3, 0);
        stream(&mut filter, &source, 2, |_, filter| {
            let states = filter.bands.iter().flat_map(|b| b.state.as_flattened());
            assert!(states.into_iter().all(|s| *s == 0.0 || s.is_normal()));
        });
        let mut states = filter.bands.iter().flat_map(|b| b.state.as_flattened());
        assert!(states.all(|&s| s == 0.0));
    }

    #[test]
    fn settings_from_the_start_apply_to_the_first_frame() {
        let quieter = Equalizer {
            preamp_db: -6.020_6,
            ..Equalizer::default()
        };
        let mut filter = EqFilter::with_settings(48_000, Some(&quieter));
        let mut samples = [1 << 30; 200];
        filter.process(&mut samples);
        assert!(samples.iter().all(|s| (s - (1 << 29)).abs() < 1000));
    }
}
