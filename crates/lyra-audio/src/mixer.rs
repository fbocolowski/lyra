//! Track transition mixing: equal-power crossfades, linear overlap resampling,
//! bass-swap low-shelf crossover for AutoMix, and testable PCM stitching.

#[cfg(test)]
use crate::Format;
use crate::{Decoder, LoudnessMeter, Result, automix, frames_time};
use lyra_core::TransitionMode;
use std::time::Duration;

const FULL_SCALE: f64 = 2_147_483_648.0;
const SOFT_KNEE: f64 = 0.95;
const MAX_CHANNELS: usize = 8;
/// Crossover frequency for AutoMix low-end bass-swap (Hz).
const BASS_SWAP_HZ: f64 = 150.0;

/// Converts a normalized `f64` sample (`±1.0` = full-scale `i32`) back to `i32` PCM
/// with transparent linear pass-through below ±0.95 and smooth `tanh` soft-clipping
/// above ±0.95 to prevent hard-clipping distortion when overlapping two loud masters.
#[inline]
pub fn soft_clip_to_i32(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    let abs = x.abs();
    let shaped = if abs <= SOFT_KNEE {
        x
    } else {
        let headroom = 1.0 - SOFT_KNEE;
        let over = (abs - SOFT_KNEE) / headroom;
        x.signum() * (SOFT_KNEE + headroom * over.tanh())
    };
    let scaled = shaped * FULL_SCALE;
    (scaled + 0.5_f64.copysign(scaled)).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Equal-power crossfade gains `(gain_a, gain_b)` for progress `t` in `0.0..=1.0`.
/// Satisfies `gain_a^2 + gain_b^2 == 1.0` everywhere.
#[inline]
pub fn equal_power_gains(t: f64) -> (f64, f64) {
    let angle = t.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Complementary 1-pole low-pass / high-pass split filter for click-free, unconditionally
/// stable bass-swap transitions (`low + high == x` identically at every sample).
#[derive(Clone, Debug)]
pub struct BassSwapFilter {
    alpha: f64,
    low_state: [f64; MAX_CHANNELS],
}

impl BassSwapFilter {
    /// Constructs a crossover at `cutoff_hz` for `sample_rate`.
    pub fn new(sample_rate: u32, cutoff_hz: f64) -> Self {
        let rate = f64::from(sample_rate.max(1));
        let fc = cutoff_hz.clamp(20.0, rate * 0.45);
        let alpha = (1.0 - (-2.0 * std::f64::consts::PI * fc / rate).exp()).clamp(1e-6, 0.999_999);
        Self {
            alpha,
            low_state: [0.0; MAX_CHANNELS],
        }
    }

    /// Splits one sample on `channel` into `(low, high)` where `low + high == x`.
    #[inline]
    pub fn split(&mut self, channel: usize, x: f64) -> (f64, f64) {
        let state = &mut self.low_state[channel];
        let low = *state + self.alpha * (x - *state);
        *state = low;
        (low, x - low)
    }
}

/// Result of mixing an overlap region between Track A and Track B.
#[derive(Clone, Debug)]
pub struct MixedOverlap {
    /// Interleaved mixed PCM at Track A's sample rate and channel count.
    pub samples: Vec<i32>,
    /// Exact number of frames consumed from Track B starting at `b_start_frame` (in `rate_b`).
    pub consumed_b_frames: usize,
}

/// Reads an interpolated frame from Track B at fractional frame index `src_pos` for `channel`.
#[inline]
fn sample_b_linear(
    head_b: &[i32],
    channels: usize,
    total_b_frames: usize,
    src_pos: f64,
    channel: usize,
) -> f64 {
    if total_b_frames == 0 {
        return 0.0;
    }
    let idx0 = (src_pos.floor() as usize).min(total_b_frames - 1);
    let idx1 = (idx0 + 1).min(total_b_frames - 1);
    let frac = (src_pos - src_pos.floor()).clamp(0.0, 1.0);
    let s0 = f64::from(head_b[idx0 * channels + channel]) / FULL_SCALE;
    let s1 = f64::from(head_b[idx1 * channels + channel]) / FULL_SCALE;
    s0 + (s1 - s0) * frac
}

/// Mixes `tail_a_overlap` (at `rate_a`) with Track B (`head_b`, starting at `b_start_frame`,
/// at `rate_b`) over `overlap_frames_a` output frames.
///
/// - When `rate_a != rate_b`, Track B is linearly resampled to `rate_a` for the overlap.
/// - When `bass_swap` is `true`, high frequencies crossfade smoothly over `[0, 1]` while
///   low frequencies (<150 Hz) swap cleanly over the central `[0.25, 0.75]` window.
#[allow(clippy::too_many_arguments)]
pub fn mix_overlap(
    tail_a_overlap: &[i32],
    rate_a: u32,
    head_b: &[i32],
    rate_b: u32,
    b_start_frame: usize,
    channels: usize,
    overlap_frames_a: usize,
    bass_swap: bool,
) -> MixedOverlap {
    mix_overlap_with_gains(
        tail_a_overlap,
        rate_a,
        head_b,
        rate_b,
        b_start_frame,
        channels,
        overlap_frames_a,
        bass_swap,
        0.0,
        0.0,
    )
}

/// Like [`mix_overlap`], also compensating for distinct per-track loudness normalisation gains
/// (`gain_a_db`, `gain_b_db`) across the overlap so Track A and Track B match loudness smoothly
/// while the RT normalizer transitions from Track A's gain to Track B's gain at the midpoint.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mix_overlap_with_gains(
    tail_a_overlap: &[i32],
    rate_a: u32,
    head_b: &[i32],
    rate_b: u32,
    b_start_frame: usize,
    channels: usize,
    overlap_frames_a: usize,
    bass_swap: bool,
    gain_a_db: f32,
    gain_b_db: f32,
) -> MixedOverlap {
    if overlap_frames_a == 0 || channels == 0 || channels > MAX_CHANNELS {
        return MixedOverlap {
            samples: Vec::new(),
            consumed_b_frames: 0,
        };
    }
    let a_frames = tail_a_overlap.len() / channels;
    let b_total_frames = head_b.len() / channels;
    let b_avail = b_total_frames.saturating_sub(b_start_frame);
    let same_rate = rate_a == rate_b;
    let ratio = f64::from(rate_b) / f64::from(rate_a.max(1));

    let frames = if same_rate {
        overlap_frames_a.min(a_frames).min(b_avail)
    } else {
        let max_from_b = if ratio > 0.0 {
            ((b_avail as f64) / ratio).floor() as usize
        } else {
            0
        };
        overlap_frames_a.min(a_frames).min(max_from_b)
    };
    if frames == 0 {
        return MixedOverlap {
            samples: Vec::new(),
            consumed_b_frames: 0,
        };
    }

    let mut out = Vec::with_capacity(frames * channels);
    let denom = frames.max(1) as f64;
    let mut filter_a = bass_swap.then(|| BassSwapFilter::new(rate_a, BASS_SWAP_HZ));
    let mut filter_b = bass_swap.then(|| BassSwapFilter::new(rate_a, BASS_SWAP_HZ));
    let ga_db = if gain_a_db.is_finite() {
        f64::from(gain_a_db.clamp(-18.0, 12.0))
    } else {
        0.0
    };
    let gb_db = if gain_b_db.is_finite() {
        f64::from(gain_b_db.clamp(-18.0, 12.0))
    } else {
        0.0
    };
    let match_loudness = (ga_db - gb_db).abs() > 0.05;
    let flip = frames / 2;
    let ramp_frames = ((f64::from(rate_a) * 0.025).round() as usize).max(1);

    for i in 0..frames {
        // Center sample `i + 0.5` in `[0, frames]` so the first frame starts right near 0
        // and the last frame finishes right near 1 without duplicate endpoint weights.
        let t = (i as f64 + 0.5) / denom;
        let (ga_hi, gb_hi) = equal_power_gains(t);
        let (ga_lo, gb_lo) = if bass_swap {
            let u = ((t - 0.25) / 0.50).clamp(0.0, 1.0);
            equal_power_gains(u)
        } else {
            (ga_hi, gb_hi)
        };
        let (norm_a, norm_b) = if match_loudness {
            let ref_db = if i < flip {
                ga_db
            } else {
                let frac = ((i - flip) as f64 / ramp_frames as f64).clamp(0.0, 1.0);
                ga_db + (gb_db - ga_db) * frac
            };
            (
                10.0_f64.powf((ga_db - ref_db).clamp(-18.0, 12.0) / 20.0),
                10.0_f64.powf((gb_db - ref_db).clamp(-18.0, 12.0) / 20.0),
            )
        } else {
            (1.0, 1.0)
        };

        let a_base = i * channels;
        let b_pos = b_start_frame as f64 + (i as f64) * ratio;

        for c in 0..channels {
            let sa = (f64::from(tail_a_overlap[a_base + c]) / FULL_SCALE) * norm_a;
            let sb = if same_rate {
                (f64::from(head_b[(b_start_frame + i) * channels + c]) / FULL_SCALE) * norm_b
            } else {
                sample_b_linear(head_b, channels, b_total_frames, b_pos, c) * norm_b
            };
            let mixed = if let (Some(fa), Some(fb)) = (filter_a.as_mut(), filter_b.as_mut()) {
                let (la, ha) = fa.split(c, sa);
                let (lb, hb) = fb.split(c, sb);
                (la * ga_lo + lb * gb_lo) + (ha * ga_hi + hb * gb_hi)
            } else {
                sa * ga_hi + sb * gb_hi
            };
            out.push(soft_clip_to_i32(mixed));
        }
    }

    let consumed_b_frames = if same_rate {
        frames
    } else {
        ((frames as f64) * ratio).round() as usize
    }
    .min(b_avail);

    MixedOverlap {
        samples: out,
        consumed_b_frames,
    }
}

/// Computes the lookahead tail window in seconds required by `(mode, same_album, ch_a, ch_b)`.
/// Returns `0.0` when the transition is purely gapless (no lookahead buffering needed).
pub(crate) fn lookahead_secs(
    mode: TransitionMode,
    same_album: bool,
    channels_a: u8,
    channels_b: u8,
) -> f64 {
    if channels_a != channels_b || channels_a == 0 || usize::from(channels_a) > MAX_CHANNELS {
        return 0.0;
    }
    match mode.normalized() {
        TransitionMode::Gapless => 0.0,
        TransitionMode::Crossfade {
            secs,
            preserve_albums,
        } => {
            if preserve_albums && same_album {
                0.0
            } else {
                f64::from(secs)
            }
        }
        TransitionMode::AutoMix => automix::AUTOMIX_ANALYSIS_SECS,
    }
}

/// Resolved PCM transition ready to push to PipeWire's ring buffer.
pub(crate) struct PreparedTransition {
    /// Dry trailing frames from Track A before the overlap starts (at `rate_a`).
    pub a_prefix: Vec<i32>,
    /// Mixed overlap frames (at `rate_a`). Empty for pure gapless.
    pub overlap: Vec<i32>,
    /// Number of frames into `overlap` where Track B becomes the active track (midpoint).
    pub flip_offset_in_overlap: usize,
    /// Elapsed duration inside Track B at the exact flip point.
    pub b_offset_at_flip: Duration,
    /// Remaining unconsumed frames of Track B already decoded into memory (at `rate_b`).
    pub b_remainder: Vec<i32>,
}

/// Pre-decodes up to `target_frames` of Track B from `decoder_b`, stopping on EOF or format
/// change. Returns `(pcm, hit_eof)`.
pub(crate) fn predecode_head(
    decoder_b: &mut Decoder,
    target_frames: usize,
) -> Result<(Vec<i32>, bool)> {
    let fmt = decoder_b.format();
    let ch = usize::from(fmt.channels).max(1);
    let mut pcm = Vec::with_capacity(target_frames.min(fmt.rate as usize * 15) * ch);
    while pcm.len() / ch < target_frames {
        match decoder_b.next_pcm()? {
            Some(block) => {
                if block.rate != fmt.rate || block.channels != fmt.channels {
                    // Format changed mid-predecode; stop here with what we have.
                    return Ok((pcm, false));
                }
                pcm.extend_from_slice(block.samples);
            }
            None => return Ok((pcm, true)),
        }
    }
    Ok((pcm, false))
}

/// Prepares the complete transition between `tail_a` (Track A's buffered tail) and `decoder_b`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_transition(
    tail_a: &[i32],
    rate_a: u32,
    channels_a: u8,
    total_a_frames: usize,
    decoder_b: &mut Decoder,
    b_duration: Option<Duration>,
    mode: TransitionMode,
    same_album: bool,
    gain_a_db: f32,
    gain_b_db: f32,
    meter_b: Option<&mut LoudnessMeter>,
) -> Result<PreparedTransition> {
    let fmt_b = decoder_b.format();
    let ch = usize::from(channels_a).max(1);
    let mode = mode.normalized();

    // Channel mismatch or pure gapless: flush Track A unmodified and start Track B at frame 0.
    if fmt_b.channels != channels_a
        || lookahead_secs(mode, same_album, channels_a, fmt_b.channels) == 0.0
    {
        return Ok(PreparedTransition {
            a_prefix: tail_a.to_vec(),
            overlap: Vec::new(),
            flip_offset_in_overlap: 0,
            b_offset_at_flip: Duration::ZERO,
            b_remainder: Vec::new(),
        });
    }

    let rate_b = fmt_b.rate;
    let tail_frames = tail_a.len() / ch;
    let b_known_frames = b_duration
        .filter(|d| !d.is_zero())
        .map(|d| (d.as_secs_f64() * f64::from(rate_b)).round() as usize);

    match mode {
        TransitionMode::Gapless => Ok(PreparedTransition {
            a_prefix: tail_a.to_vec(),
            overlap: Vec::new(),
            flip_offset_in_overlap: 0,
            b_offset_at_flip: Duration::ZERO,
            b_remainder: Vec::new(),
        }),
        TransitionMode::Crossfade { secs, .. } => {
            let req_frames_a = (f64::from(secs) * f64::from(rate_a)).round() as usize;
            let max_a = (total_a_frames / 2).min(tail_frames);
            let mut target_a = req_frames_a.min(max_a);
            if let Some(total_b) = b_known_frames {
                let half_b_at_a = ((total_b as f64 * 0.5) * f64::from(rate_a)
                    / f64::from(rate_b.max(1)))
                .floor() as usize;
                target_a = target_a.min(half_b_at_a);
            }
            if target_a == 0 {
                return Ok(PreparedTransition {
                    a_prefix: tail_a.to_vec(),
                    overlap: Vec::new(),
                    flip_offset_in_overlap: 0,
                    b_offset_at_flip: Duration::ZERO,
                    b_remainder: Vec::new(),
                });
            }

            // Pre-decode enough of Track B to cover `target_a` (with tiny interpolation margin).
            let need_b = ((target_a as f64) * f64::from(rate_b) / f64::from(rate_a.max(1))).ceil()
                as usize
                + 4;
            let (head_b, b_eof) = predecode_head(decoder_b, need_b)?;
            if let Some(m) = meter_b {
                m.add_frames(&head_b);
            }
            let head_b_frames = head_b.len() / ch;
            let effective_b_total = if b_eof {
                Some(head_b_frames)
            } else {
                b_known_frames
            };
            let overlap_frames_a = {
                let mut f = target_a;
                if let Some(total_b) = effective_b_total {
                    let half_b_at_a = ((total_b as f64 * 0.5) * f64::from(rate_a)
                        / f64::from(rate_b.max(1)))
                    .floor() as usize;
                    f = f.min(half_b_at_a);
                }
                let avail_b_at_a = ((head_b_frames as f64) * f64::from(rate_a)
                    / f64::from(rate_b.max(1)))
                .floor() as usize;
                f.min(avail_b_at_a)
            };

            let split = tail_frames.saturating_sub(overlap_frames_a);
            let mixed = mix_overlap_with_gains(
                &tail_a[split * ch..],
                rate_a,
                &head_b,
                rate_b,
                0,
                ch,
                overlap_frames_a,
                false,
                gain_a_db,
                gain_b_db,
            );
            let actual_overlap_frames = mixed.samples.len() / ch;
            let flip_offset = actual_overlap_frames / 2;
            let b_remainder = head_b[mixed.consumed_b_frames * ch..].to_vec();

            Ok(PreparedTransition {
                a_prefix: tail_a[..split * ch].to_vec(),
                overlap: mixed.samples,
                flip_offset_in_overlap: flip_offset,
                b_offset_at_flip: frames_time(flip_offset as u64, rate_a),
                b_remainder,
            })
        }
        TransitionMode::AutoMix => {
            let need_b = (automix::AUTOMIX_ANALYSIS_SECS * f64::from(rate_b)).ceil() as usize + 4;
            let (head_b, b_eof) = predecode_head(decoder_b, need_b)?;
            if let Some(m) = meter_b {
                m.add_frames(&head_b);
            }
            let head_b_frames = head_b.len() / ch;
            let effective_b_total = if b_eof {
                Some(head_b_frames)
            } else {
                b_known_frames
            };
            let plan = automix::plan_transition(
                tail_a,
                rate_a,
                total_a_frames,
                &head_b,
                rate_b,
                effective_b_total,
                ch,
                same_album,
            );

            let prefix_end = plan.a_fade_start_in_tail.min(tail_frames);
            let a_prefix = tail_a[..prefix_end * ch].to_vec();
            let fade_end = (prefix_end + plan.overlap_frames_a).min(tail_frames);
            let actual_a_len = fade_end.saturating_sub(prefix_end);
            let mixed = mix_overlap_with_gains(
                &tail_a[prefix_end * ch..fade_end * ch],
                rate_a,
                &head_b,
                rate_b,
                plan.b_intro_skip_frames,
                ch,
                actual_a_len,
                plan.bass_swap,
                gain_a_db,
                gain_b_db,
            );
            let actual_overlap_frames = mixed.samples.len() / ch;
            let flip_offset = actual_overlap_frames / 2;
            let b_consumed_total =
                (plan.b_intro_skip_frames + mixed.consumed_b_frames).min(head_b_frames);
            let b_offset_at_flip = frames_time(plan.b_intro_skip_frames as u64, rate_b)
                + frames_time(flip_offset as u64, rate_a);
            let b_remainder = head_b[b_consumed_total * ch..].to_vec();

            Ok(PreparedTransition {
                a_prefix,
                overlap: mixed.samples,
                flip_offset_in_overlap: flip_offset,
                b_offset_at_flip,
                b_remainder,
            })
        }
    }
}

/// Output of [`stitch_decoders`] for headless unit testing of the transition pipeline.
#[cfg(test)]
pub(crate) struct StitchedOutput {
    /// Segment 1 PCM at Track A's format (includes Track B too if rates & channels matched).
    pub segment_a: Vec<i32>,
    /// Segment 2 PCM at Track B's format, only populated when Track B had a different rate/channels.
    pub segment_b: Vec<i32>,
    /// Frame index in `segment_a` where Track B becomes active (or `segment_a.len() / ch`
    /// when Track B starts in `segment_b`).
    pub flip_frame_in_a: usize,
    pub format_a: Format,
    pub format_b: Format,
}

/// Headless driver exercising the exact same rolling-tail + [`prepare_transition`] pipeline
/// that `output::feed` runs on the decode thread.
#[cfg(test)]
pub(crate) fn stitch_decoders(
    mut decoder_a: Decoder,
    mut decoder_b: Decoder,
    mode: TransitionMode,
    same_album: bool,
    b_duration: Option<Duration>,
) -> Result<StitchedOutput> {
    let format_a = decoder_a.format();
    let format_b = decoder_b.format();
    let ch_a = usize::from(format_a.channels).max(1);
    let lookahead = lookahead_secs(mode, same_album, format_a.channels, format_b.channels);
    let max_tail_samples = (lookahead * f64::from(format_a.rate)).round() as usize * ch_a;

    let mut segment_a = Vec::new();
    let mut tail_a: Vec<i32> = Vec::new();
    let mut total_a_frames = 0usize;

    while let Some(block) = decoder_a.next_pcm()? {
        total_a_frames += block.samples.len() / ch_a;
        if max_tail_samples == 0 {
            segment_a.extend_from_slice(block.samples);
        } else {
            tail_a.extend_from_slice(block.samples);
            if tail_a.len() > max_tail_samples {
                let excess = tail_a.len() - max_tail_samples;
                segment_a.extend_from_slice(&tail_a[..excess]);
                tail_a.drain(..excess);
            }
        }
    }

    let prepared = prepare_transition(
        &tail_a,
        format_a.rate,
        format_a.channels,
        total_a_frames,
        &mut decoder_b,
        b_duration,
        mode,
        same_album,
        0.0,
        0.0,
        None,
    )?;

    segment_a.extend_from_slice(&prepared.a_prefix);
    let overlap_start_frame = segment_a.len() / ch_a;
    segment_a.extend_from_slice(&prepared.overlap);
    let flip_frame_in_a = overlap_start_frame + prepared.flip_offset_in_overlap;

    let mut segment_b = Vec::new();
    if format_a.rate == format_b.rate && format_a.channels == format_b.channels {
        segment_a.extend_from_slice(&prepared.b_remainder);
        while let Some(block) = decoder_b.next_pcm()? {
            segment_a.extend_from_slice(block.samples);
        }
    } else {
        segment_b.extend_from_slice(&prepared.b_remainder);
        while let Some(block) = decoder_b.next_pcm()? {
            segment_b.extend_from_slice(block.samples);
        }
    }

    Ok(StitchedOutput {
        segment_a,
        segment_b,
        flip_frame_in_a,
        format_a,
        format_b,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const ALAC_44100: &[u8] = include_bytes!("../tests/fixtures/44100-16.m4a");
    const ALAC_192000: &[u8] = include_bytes!("../tests/fixtures/192000-24.m4a");

    fn alac_decoder(bytes: &'static [u8]) -> Decoder {
        Decoder::media(Box::new(Cursor::new(bytes)), Duration::ZERO, false).unwrap()
    }

    fn drain_all(mut d: Decoder) -> Vec<i32> {
        let mut out = Vec::new();
        while let Some(b) = d.next_pcm().unwrap() {
            out.extend_from_slice(b.samples);
        }
        out
    }

    /// Creates a valid 32-bit signed PCM WAV container in memory for any sample rate & length.
    fn wav_32bit_stereo(rate: u32, samples: &[i32]) -> Vec<u8> {
        let data_bytes = (samples.len() * 4) as u32;
        let riff_size = 36 + data_bytes;
        let byte_rate = rate * 2 * 4;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // stereo
        buf.extend_from_slice(&rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&8u16.to_le_bytes()); // block align
        buf.extend_from_slice(&32u16.to_le_bytes()); // bits per sample
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in samples {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        buf
    }

    fn wav_decoder(rate: u32, samples: &[i32]) -> Decoder {
        let bytes = wav_32bit_stereo(rate, samples);
        Decoder::media(Box::new(Cursor::new(bytes)), Duration::ZERO, false).unwrap()
    }

    fn sine_stereo(rate: u32, freq: f64, amp: f64, frames: usize) -> Vec<i32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let x = (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin();
            let s = soft_clip_to_i32(x * amp);
            out.push(s);
            out.push(s);
        }
        out
    }

    #[test]
    fn gapless_stitching_is_bit_exact_with_zero_dropped_or_silent_frames() {
        let expected_a = drain_all(alac_decoder(ALAC_44100));
        let expected_b = drain_all(alac_decoder(ALAC_44100));
        let mut expected = expected_a.clone();
        expected.extend_from_slice(&expected_b);

        let stitched = stitch_decoders(
            alac_decoder(ALAC_44100),
            alac_decoder(ALAC_44100),
            TransitionMode::Gapless,
            false,
            None,
        )
        .unwrap();

        assert!(stitched.segment_b.is_empty());
        assert_eq!(stitched.flip_frame_in_a, expected_a.len() / 2);
        assert_eq!(stitched.segment_a.len(), expected.len());
        assert_eq!(stitched.segment_a, expected);

        // Crossfade with preserve_albums = true on same_album = true must also be bit-exact gapless.
        let preserved = stitch_decoders(
            alac_decoder(ALAC_44100),
            alac_decoder(ALAC_44100),
            TransitionMode::crossfade(4.0, true),
            true,
            None,
        )
        .unwrap();
        assert_eq!(preserved.segment_a, expected);
        assert_eq!(preserved.flip_frame_in_a, expected_a.len() / 2);
    }

    #[test]
    fn gapless_mismatched_rates_preserve_both_tracks_bit_exact() {
        let expected_a = drain_all(alac_decoder(ALAC_44100));
        let expected_b = drain_all(alac_decoder(ALAC_192000));

        let stitched = stitch_decoders(
            alac_decoder(ALAC_44100),
            alac_decoder(ALAC_192000),
            TransitionMode::Gapless,
            false,
            None,
        )
        .unwrap();

        assert_eq!(stitched.format_a.rate, 44_100);
        assert_eq!(stitched.format_b.rate, 192_000);
        assert_eq!(stitched.segment_a, expected_a);
        assert_eq!(stitched.segment_b, expected_b);
    }

    #[test]
    fn equal_power_crossfade_preserves_rms_energy_across_uncorrelated_signals() {
        // Orthogonal frequencies (440 Hz and 731 Hz) at equal RMS amplitude 0.4:
        // equal-power cos/sin curves must keep total RMS constant across every window of the fade.
        let rate = 44_100;
        let frames = rate as usize * 4;
        let a = sine_stereo(rate, 440.0, 0.4, frames);
        let b = sine_stereo(rate, 731.0, 0.4, frames);

        let mixed = mix_overlap(&a, rate, &b, rate, 0, 2, frames, false);
        assert_eq!(mixed.consumed_b_frames, frames);
        assert_eq!(mixed.samples.len(), frames * 2);

        let ref_rms = 0.4 / std::f64::consts::SQRT_2;
        // Measure RMS across 8 slices spanning the whole crossfade.
        let chunk_frames = frames / 8;
        for slice in 0..8 {
            let lo = slice * chunk_frames * 2;
            let hi = (slice + 1) * chunk_frames * 2;
            let sum_sq: f64 = mixed.samples[lo..hi]
                .iter()
                .map(|&s| (f64::from(s) / FULL_SCALE).powi(2))
                .sum();
            let rms = (sum_sq / (hi - lo) as f64).sqrt();
            assert!(
                (rms - ref_rms).abs() < 0.015,
                "slice {slice}: RMS {rms:.4} deviated from equal-power {ref_rms:.4}"
            );
        }

        // Verify soft-clip protection on extreme hot sums (two full-scale peaks).
        let clipped = soft_clip_to_i32(1.8);
        assert!(clipped > (0.95 * FULL_SCALE) as i32);
        assert_eq!(soft_clip_to_i32(f64::NAN), 0);
        assert_eq!(soft_clip_to_i32(-1.02), -soft_clip_to_i32(1.02));
        assert!(soft_clip_to_i32(-2.0) < -(0.95 * FULL_SCALE) as i32);
    }

    #[test]
    fn crossfade_with_mismatched_sample_rates_resamples_overlap_and_switches_cleanly() {
        // Track A: 6 seconds at 44.1 kHz; Track B: 6 seconds at 96 kHz.
        // Crossfade 2 seconds: Track B is linearly resampled to 44.1 kHz for the 2s overlap,
        // and the remaining ~4 seconds play natively at 96 kHz in `segment_b`.
        let rate_a = 44_100;
        let rate_b = 96_000;
        let a_pcm = sine_stereo(rate_a, 300.0, 0.35, rate_a as usize * 6);
        let b_pcm = sine_stereo(rate_b, 600.0, 0.35, rate_b as usize * 6);

        let stitched = stitch_decoders(
            wav_decoder(rate_a, &a_pcm),
            wav_decoder(rate_b, &b_pcm),
            TransitionMode::crossfade(2.0, false),
            false,
            Some(Duration::from_secs(6)),
        )
        .unwrap();

        // Segment A should contain exactly 6 seconds at 44.1 kHz (4s dry A + 2s mixed overlap).
        assert_eq!(stitched.segment_a.len() / 2, rate_a as usize * 6);
        // Flip happens at midpoint of the 2s overlap -> 5.0 seconds into Track A.
        assert_eq!(stitched.flip_frame_in_a, rate_a as usize * 5);
        // Segment B should contain the remaining ~4 seconds of Track B at 96 kHz.
        let b_rem_frames = stitched.segment_b.len() / 2;
        assert!(
            (b_rem_frames as isize - (rate_b as isize * 4)).abs() <= 4,
            "expected ~4s remaining at 96 kHz, got {b_rem_frames} frames"
        );
        // Verify segment_b matches the exact unconsumed tail of Track B!
        let b_offset = rate_b as usize * 6 - b_rem_frames;
        assert_eq!(stitched.segment_b, b_pcm[b_offset * 2..]);
    }

    #[test]
    fn bass_swap_filter_is_all_pass_identity_and_unconditionally_stable() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            let mut filter = BassSwapFilter::new(rate, BASS_SWAP_HZ);
            let input = sine_stereo(rate, 80.0, 0.5, rate as usize);
            let mut max_err = 0.0_f64;
            let mut low_energy = 0.0_f64;
            let mut high_energy = 0.0_f64;
            for (idx, &s) in input.iter().enumerate() {
                let x = f64::from(s) / FULL_SCALE;
                let (lo, hi) = filter.split(idx % 2, x);
                assert!(lo.is_finite() && hi.is_finite());
                max_err = max_err.max((lo + hi - x).abs());
                low_energy += lo * lo;
                high_energy += hi * hi;
            }
            assert!(
                max_err < 1e-12,
                "rate {rate}: low + high != x (err = {max_err})"
            );
            // 80 Hz is below the 150 Hz crossover, so the low band must dominate.
            assert!(
                low_energy > high_energy,
                "rate {rate}: expected 80 Hz energy mostly in low band ({low_energy} vs {high_energy})"
            );
        }

        // Mix two tracks with bass_swap = true and verify finite, bounded, smooth output.
        let rate = 48_000;
        let frames = rate as usize * 4;
        let a = sine_stereo(rate, 60.0, 0.5, frames);
        let b = sine_stereo(rate, 1000.0, 0.5, frames);
        let mixed = mix_overlap(&a, rate, &b, rate, 0, 2, frames, true);
        assert_eq!(mixed.samples.len(), frames * 2);
        assert!(mixed.samples.iter().any(|&s| s != 0));
    }
}
