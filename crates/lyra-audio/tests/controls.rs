//! Equalizer and volume mapping, without a sound server.
use lyra_audio::{EQ_BANDS_HZ, EqFilter, Equalizer, Output, volume_gain};
use lyra_core::EqualizerPreset;

const FULL_SCALE: f64 = 2_147_483_648.0;
/// The limiter's ceiling, -1 dBFS, plus one unit of rounding.
const CEILING: f64 = 0.891_250_939;

fn sine(rate: u32, freq: f64, amplitude: f64, frames: usize) -> Vec<i32> {
    (0..frames)
        .flat_map(|i| {
            let x = (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin();
            let s = (x * amplitude * 2_147_483_648.0).round() as i32;
            [s, -s]
        })
        .collect()
}

/// RMS of each channel over the second half (after the filter settles), in dB.
fn rms_db(samples: &[i32]) -> [f64; 2] {
    let tail = &samples[samples.len() / 2..];
    [0, 1].map(|c| {
        let n = tail.len() / 2;
        let sum: f64 = tail
            .iter()
            .skip(c)
            .step_by(2)
            .map(|&s| (f64::from(s) / 2_147_483_648.0).powi(2))
            .sum();
        10.0 * (sum / n as f64).log10()
    })
}

fn ramp() -> Vec<i32> {
    // Full-scale extremes included: the bypass must not clip or round them.
    let mut v: Vec<i32> = (0..20_000)
        .map(|i: i64| ((i * 7_919_993) % (1 << 32) - (1 << 31)) as i32)
        .collect();
    v.extend([i32::MIN, i32::MAX, 0, -1]);
    v
}

#[test]
fn none_and_flat_are_exact_bypasses() {
    for eq in [None, Some(Equalizer::default())] {
        let mut filter = EqFilter::new(44100);
        filter.set(eq.as_ref());
        assert!(filter.is_bypassed());
        let mut samples = ramp();
        filter.process(&mut samples);
        assert_eq!(samples, ramp());
    }
    // Back to bypass after an active setting.
    let mut filter = EqFilter::new(48000);
    let mut loud = Equalizer::default();
    loud.bands_db[3] = 6.0;
    filter.set(Some(&loud));
    assert!(!filter.is_bypassed());
    filter.set(None);
    let mut samples = ramp();
    filter.process(&mut samples);
    assert_eq!(samples, ramp());
}

#[test]
fn band_boost_raises_its_frequency_by_its_gain() {
    for (rate, band) in [(44100, 0), (48000, 5), (96000, 9), (192000, 2)] {
        let freq = EQ_BANDS_HZ[band];
        let mut eq = Equalizer::default();
        eq.bands_db[band] = 6.0;
        let mut filter = EqFilter::new(rate);
        filter.set(Some(&eq));
        let dry = sine(rate, freq, 0.1, rate as usize);
        let mut wet = dry.clone();
        filter.process(&mut wet);
        let [l0, r0] = rms_db(&dry);
        let [l1, r1] = rms_db(&wet);
        assert!(
            (l1 - l0 - 6.0).abs() < 0.1,
            "{rate} Hz band {band}: {}",
            l1 - l0
        );
        assert!(
            (r1 - r0 - 6.0).abs() < 0.1,
            "{rate} Hz band {band}: {}",
            r1 - r0
        );
    }
}

#[test]
fn boost_leaves_distant_frequencies_alone() {
    let mut eq = Equalizer::default();
    eq.bands_db[0] = 12.0;
    let mut filter = EqFilter::new(48000);
    filter.set(Some(&eq));
    let dry = sine(48000, 4000.0, 0.1, 48000);
    let mut wet = dry.clone();
    filter.process(&mut wet);
    assert!((rms_db(&wet)[0] - rms_db(&dry)[0]).abs() < 0.05);
}

#[test]
fn preamp_scales_and_stays_under_the_ceiling() {
    let eq = Equalizer {
        preamp_db: -6.020_6,
        bands_db: [0.0; 10],
    };
    let mut filter = EqFilter::with_settings(44100, Some(&eq));
    let mut samples = vec![1 << 30, -(1 << 30)];
    filter.process(&mut samples);
    assert!((samples[0] - (1 << 29)).abs() < 1000, "{}", samples[0]);

    let boost = Equalizer {
        preamp_db: 12.0,
        bands_db: [0.0; 10],
    };
    filter.set(Some(&boost));
    let mut samples = sine(44100, 1000.0, 1.0, 44100);
    filter.process(&mut samples);
    assert!(peak(&samples) <= CEILING, "{}", peak(&samples));
    assert!(distortion_db(&samples, 44100, &[1000.0]) < -100.0);
}

fn peak(samples: &[i32]) -> f64 {
    samples
        .iter()
        .fold(0.0, |m: f64, &s| m.max(f64::from(s).abs()))
        / FULL_SCALE
}

/// Everything in the last quarter second that is not one of `freqs`, relative to those tones.
/// Each tone may drift evenly in level, as it does while the limiter lets go.
fn distortion_db(samples: &[i32], rate: u32, freqs: &[f64]) -> f64 {
    let frames = samples.len() / 2;
    let mut rest: Vec<f64> = samples
        .iter()
        .step_by(2)
        .skip(frames - rate as usize / 4)
        .map(|&s| f64::from(s) / FULL_SCALE)
        .collect();
    let len = rest.len() as f64;
    let total: f64 = rest.iter().map(|x| x * x).sum();
    // Subtract the projection on every tone, steady and drifting. A quarter second holds a whole
    // number of cycles of the frequencies used here, so they barely overlap and this converges.
    for _ in 0..2 {
        for freq in freqs {
            for drifting in [false, true] {
                let w = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
                let wave = |i: usize| {
                    let (sin, cos) = (w * i as f64).sin_cos();
                    let level = if drifting {
                        (i as f64 / len - 0.5) * 12f64.sqrt()
                    } else {
                        1.0
                    };
                    (level * sin, level * cos)
                };
                let (mut s, mut c) = (0.0, 0.0);
                for (i, x) in rest.iter().enumerate() {
                    let (sin, cos) = wave(i);
                    s += x * sin;
                    c += x * cos;
                }
                for (i, x) in rest.iter_mut().enumerate() {
                    let (sin, cos) = wave(i);
                    *x -= 2.0 / len * (s * sin + c * cos);
                }
            }
        }
    }
    let error: f64 = rest.iter().map(|x| x * x).sum();
    10.0 * (error / total).max(1e-24).log10()
}

fn mix(rate: u32, tones: &[(f64, f64)], secs: f64) -> Vec<i32> {
    (0..(f64::from(rate) * secs) as usize)
        .flat_map(|i| {
            let t = i as f64 / f64::from(rate);
            let x: f64 = tones
                .iter()
                .map(|(freq, amplitude)| amplitude * (2.0 * std::f64::consts::PI * freq * t).sin())
                .sum();
            [(x * FULL_SCALE) as i32; 2]
        })
        .collect()
}

/// White noise driven far into clipping: as loud as a signal gets, at every frequency.
fn crushed_noise(frames: usize) -> Vec<i32> {
    let mut seed = 0x9e37_79b9_u32;
    (0..frames * 2)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as i32).saturating_mul(4)
        })
        .collect()
}

#[test]
fn every_preset_plays_full_scale_audio_without_distortion_at_44_1_khz() {
    every_preset_is_clean(44_100);
}

#[test]
fn every_preset_plays_full_scale_audio_without_distortion_at_48_khz() {
    every_preset_is_clean(48_000);
}

#[test]
fn every_preset_plays_full_scale_audio_without_distortion_at_96_khz() {
    every_preset_is_clean(96_000);
}

fn every_preset_is_clean(rate: u32) {
    // Long enough for the gain to settle after the onset; distortion is measured at the end.
    let sines = [40.0, 64.0, 2000.0].map(|freq| (freq, mix(rate, &[(freq, 1.0)], 1.5)));
    // Bass, mids and treble that reach full scale together.
    let tones = [(60.0, 0.5), (1000.0, 0.3), (8000.0, 0.2)];
    let chord = mix(rate, &tones, 2.0);
    let noise = crushed_noise(rate as usize / 10);
    std::thread::scope(|scope| {
        for preset in EqualizerPreset::ALL {
            let (sines, chord, noise) = (&sines, &chord, &noise);
            scope.spawn(move || {
                let eq = Equalizer {
                    preamp_db: 0.0,
                    bands_db: preset.bands(),
                };
                // Flat is a bypass: full scale stays full scale.
                let ceiling = if eq.is_flat() { 1.0 } else { CEILING };
                let play = |samples: &[i32]| {
                    let mut samples = samples.to_vec();
                    EqFilter::with_settings(rate, Some(&eq)).process(&mut samples);
                    let peak = peak(&samples);
                    assert!(peak <= ceiling, "{preset:?} {rate} Hz: {peak}");
                    samples
                };
                for (freq, sine) in sines {
                    let distortion = distortion_db(&play(sine), rate, &[*freq]);
                    assert!(
                        distortion < -80.0,
                        "{preset:?} {rate} Hz, {freq} Hz: {distortion:.1} dB"
                    );
                }
                let distortion = distortion_db(&play(chord), rate, &tones.map(|(freq, _)| freq));
                assert!(
                    distortion < -75.0,
                    "{preset:?} {rate} Hz, three tones: {distortion:.1} dB"
                );
                play(noise);
            });
        }
    });
}

#[test]
fn audio_with_headroom_gets_the_exact_curve() {
    // The same music 24 dB down, where no preset can reach the ceiling, scales exactly. That
    // covers Sound Check and a negative preamp too: both lower the level before the limiter.
    for preset in EqualizerPreset::ALL {
        let play = |amplitude: f64, preamp_db: f32| {
            let mut filter = EqFilter::new(48_000);
            filter.set(Some(&Equalizer {
                preamp_db,
                bands_db: preset.bands(),
            }));
            let tones = [(60.0, 0.5), (1000.0, 0.3), (8000.0, 0.2)];
            let mut samples = mix(48_000, &tones.map(|(f, a)| (f, a * amplitude)), 0.5);
            filter.process(&mut samples);
            samples
        };
        let quiet = play(1.0 / 16.0, 0.0);
        let half = play(1.0 / 32.0, 0.0);
        for (&q, &h) in quiet.iter().zip(&half) {
            assert!((q - 2 * h).abs() <= 64, "{preset:?}: {q} {h}");
        }
        // The workaround from issue #41 keeps its level.
        let turned_down = play(1.0, -12.0);
        let reference = 20.0 * (16.0f64).log10() - 12.0;
        let level = rms_db(&turned_down)[0] - rms_db(&quiet)[0];
        assert!((level - reference).abs() < 0.01, "{preset:?}: {level}");
    }
}

#[test]
fn bands_above_nyquist_are_skipped() {
    let mut eq = Equalizer::default();
    eq.bands_db[9] = 12.0; // 16 kHz at an 8 kHz rate
    let mut filter = EqFilter::new(8000);
    filter.set(Some(&eq));
    let mut samples = ramp();
    filter.process(&mut samples);
    assert_eq!(samples, ramp());
}

#[test]
fn live_changes_keep_the_filter_stable() {
    let mut filter = EqFilter::new(44100);
    let mut samples = sine(44100, 1000.0, 0.5, 44100);
    for (i, chunk) in samples.chunks_mut(2048).enumerate() {
        let eq = Equalizer {
            preamp_db: 0.0,
            bands_db: [(i % 25) as f32 - 12.0; 10],
        };
        filter.set(Some(&eq));
        filter.process(chunk);
    }
    // No blow-up: still a bounded, non-silent signal.
    let [l, _] = rms_db(&samples);
    assert!(l.is_finite() && l > -40.0 && l < 20.0, "{l}");
}

#[test]
fn volume_is_cubic_and_untouched_at_full() {
    assert_eq!(volume_gain(1.0), 1.0);
    assert_eq!(volume_gain(0.0), 0.0);
    assert_eq!(volume_gain(0.5), 0.125);
    assert!((20.0 * f64::from(volume_gain(0.5)).log10() + 18.06).abs() < 0.01);
    assert_eq!(volume_gain(2.0), 1.0);
    assert_eq!(volume_gain(-1.0), 0.0);
    let mut last = 0.0;
    for i in 1..=100 {
        let g = volume_gain(i as f32 / 100.0);
        assert!(g > last);
        last = g;
    }
}

#[test]
fn output_defaults_are_bit_perfect() {
    let output = Output::default();
    assert_eq!(output.volume, 1.0);
    assert_eq!(output.equalizer, None);
}
