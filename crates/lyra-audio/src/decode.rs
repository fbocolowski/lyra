use crate::{Error, Result};
use std::{
    fs::File,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration as Elapsed,
};
use symphonia::core::{
    codecs::audio::{
        AudioCodecParameters, AudioDecoder,
        well_known::{CODEC_ID_AAC, CODEC_ID_ALAC},
    },
    errors::Error as SymphoniaError,
    formats::{FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream},
    packet::Packet,
    units::{Duration, Time, Timestamp},
};
use symphonia::default::codecs::{AacDecoder, AlacDecoder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub codec: &'static str,
    pub rate: u32,
}

/// Compressed packets from outside a container file, e.g. a decrypted Apple Music stream.
pub trait PacketSource: Send {
    /// Next compressed packet (one ALAC frame / AAC access unit / mp4 sample). Ok(None) at end.
    fn next_packet(
        &mut self,
    ) -> std::result::Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>>;

    /// PCM frames to drop from the start of the decoded output (AAC encoder
    /// delay or seek pre-roll). Read once, right after the first packet.
    fn discard_frames(&self) -> u64 {
        0
    }
}

enum Packets {
    File {
        reader: Box<dyn FormatReader>,
        track: u32,
    },
    Source(Box<dyn PacketSource>),
}

impl Packets {
    fn next(&mut self) -> Result<Option<Packet>> {
        match self {
            Packets::File { reader, track } => {
                while let Some(packet) = reader.next_packet()? {
                    if packet.track_id == *track {
                        return Ok(Some(packet));
                    }
                }
                Ok(None)
            }
            // Neither codec needs packet timing: ALAC frames carry their length,
            // AAC-LC access units are 1024 frames.
            Packets::Source(source) => Ok(source
                .next_packet()
                .map_err(Error::Stream)?
                .map(|data| Packet::new(0, Timestamp::new(0), Duration::new(0), data))),
        }
    }
}

pub struct Decoder {
    packets: Packets,
    decoder: Box<dyn AudioDecoder>,
    format: Format,
    samples: Vec<i32>,
    /// Frames still to drop; None until the source was asked after its first packet.
    discard: Option<u64>,
    /// Frames to drop on top of the source's own, once it is asked (a handoff's overlap).
    skip: u64,
    /// Frames output at the current rate.
    frames: u64,
    /// Audio output before the current rate began.
    base: Elapsed,
    handoff: Option<Handoff>,
}

/// One block of decoded audio.
pub struct Block<'a> {
    /// The rate of these samples. It changes only when a [`Handoff`] brings a source at
    /// another rate.
    pub rate: u32,
    /// Interleaved stereo, full-scale signed 32-bit PCM.
    pub samples: &'a [i32],
}

/// Lets another thread replace a playing decoder's source mid-track, e.g. to change
/// quality with the network. Times are decoder time: the audio this decoder has output,
/// from its first frame.
#[derive(Clone, Default)]
pub struct Handoff(Arc<HandoffShared>);

#[derive(Default)]
struct HandoffShared {
    /// Nanoseconds of audio output so far.
    decoded: AtomicU64,
    next: Mutex<Option<(Decoder, Elapsed)>>,
    switches: AtomicU64,
}

impl Handoff {
    /// The audio the decoder has output so far. Playback trails it by what is buffered.
    pub fn decoded(&self) -> Elapsed {
        Elapsed::from_nanos(self.0.decoded.load(Ordering::Acquire))
    }

    /// Continues from `next` at the first block boundary at or after `starts_at`. `next`
    /// must begin exactly at `starts_at`; whatever the old source already output past that
    /// is decoded from `next` and dropped. It is also taken when the old source fails at or
    /// after `starts_at`, so cancelling a stalled source hands over at once. Replaces an
    /// offer not yet taken. A `next` at another sample rate restarts the output: a short gap.
    pub fn offer(&self, next: Decoder, starts_at: Elapsed) {
        *self.slot() = Some((next, starts_at));
    }

    /// Drops an offer not taken yet. Whether there was one.
    pub fn withdraw(&self) -> bool {
        self.slot().take().is_some()
    }

    /// Offers taken so far.
    pub fn switches(&self) -> u64 {
        self.0.switches.load(Ordering::Acquire)
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<(Decoder, Elapsed)>> {
        self.0.next.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Decoder {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_at(path, Elapsed::ZERO)
    }

    /// [`open`](Self::open), starting at `start`.
    pub fn open_at(path: impl AsRef<Path>, start: Elapsed) -> Result<Self> {
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Source("expected a regular audio file"));
        }
        Self::media(Box::new(file), start)
    }

    /// Decodes an audio file in any supported container, from `start`.
    pub(crate) fn media(source: Box<dyn MediaSource>, start: Elapsed) -> Result<Self> {
        let input = MediaSourceStream::new(source, Default::default());
        let mut reader = symphonia::default::get_probe().probe(
            &Hint::new(),
            input,
            Default::default(),
            Default::default(),
        )?;
        let audio = reader
            .default_track(TrackType::Audio)
            .ok_or(Error::Source("no audio track"))?;
        let params = audio
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or(Error::Source("no audio codec"))?;
        let decoder =
            symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?;
        let track = audio.id;
        let time_base = audio.time_base;
        let mut early = Elapsed::ZERO;
        if !start.is_zero() {
            let time = i64::try_from(start.as_secs())
                .ok()
                .and_then(|secs| Time::try_new(secs, start.subsec_nanos()))
                .ok_or(Error::Source("invalid start position"))?;
            let seeked = reader.seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(track),
                },
            )?;
            // A seek lands on the packet before `start`.
            let units = seeked.required_ts.get() - seeked.actual_ts.get();
            early = time_base
                .and_then(|base| base.calc_time(Timestamp::new(units.max(0))))
                .and_then(|time| Elapsed::try_from_secs_f64(time.as_secs_f64()).ok())
                .unwrap_or_default();
        }
        let mut decoder = Self::new(Packets::File { reader, track }, decoder)?;
        decoder.skip = time_to_frames(early, decoder.format.rate);
        Ok(decoder)
    }

    /// Decodes ALAC packets from `source`. `cookie` is the ALACSpecificConfig: the 24-byte
    /// magic cookie (48 with a channel layout), optionally still inside its 12-byte 'alac'
    /// box header, exactly as Symphonia's MP4 reader passes it as extra data.
    pub fn alac(cookie: &[u8], source: Box<dyn PacketSource>) -> Result<Self> {
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_ALAC)
            .with_extra_data(cookie.into());
        // The decoder takes the rate and channels from the cookie.
        let decoder = AlacDecoder::try_new(&params, &Default::default())?;
        if decoder.codec_params().channels.as_ref().map(|c| c.count()) != Some(2) {
            return Err(Error::Source("expected stereo at a constant sample rate"));
        }
        Self::new(Packets::Source(source), Box::new(decoder))
    }

    /// Decodes raw AAC-LC access units (no ADTS headers) from `source`. `asc` is
    /// the AudioSpecificConfig from the MP4 'esds' (Symphonia's extra data);
    /// it gives the rate and channels. HE-AAC is rejected. Output is the
    /// decoder's f32 converted to full-scale i32, clamped at ±1.0.
    pub fn aac(asc: &[u8], source: Box<dyn PacketSource>) -> Result<Self> {
        if asc.len() < 2 {
            return Err(Error::Source("AudioSpecificConfig shorter than 2 bytes"));
        }
        let mut params = AudioCodecParameters::new();
        params.for_codec(CODEC_ID_AAC).with_extra_data(asc.into());
        let decoder = AacDecoder::try_new(&params, &Default::default())?;
        if decoder.codec_params().channels.as_ref().map(|c| c.count()) != Some(2) {
            return Err(Error::Source("expected stereo at a constant sample rate"));
        }
        Self::new(Packets::Source(source), Box::new(decoder))
    }

    fn new(packets: Packets, decoder: Box<dyn AudioDecoder>) -> Result<Self> {
        // The ALAC cookie has the real rate, even when the MP4 sample entry
        // cannot represent rates above 65535 Hz.
        let rate = decoder
            .codec_params()
            .sample_rate
            .filter(|rate| (8000..=384000).contains(rate))
            .ok_or(Error::Source("unknown or unsupported sample rate"))?;
        let format = Format {
            codec: decoder.codec_info().short_name,
            rate,
        };
        Ok(Self {
            packets,
            decoder,
            format,
            samples: Vec::new(),
            discard: None,
            skip: 0,
            frames: 0,
            base: Elapsed::ZERO,
            handoff: None,
        })
    }

    /// The format of the source playing now (see [`Handoff`]).
    pub fn format(&self) -> Format {
        self.format
    }

    /// The handle to swap this decoder's source from another thread.
    pub fn handoff(&mut self) -> Handoff {
        self.handoff.get_or_insert_with(Handoff::default).clone()
    }

    /// The audio output so far.
    pub fn decoded(&self) -> Elapsed {
        self.base + frames_to_time(self.frames, self.format.rate)
    }

    /// Takes a [`Handoff`] offer due at the decoded position. Whether it did.
    fn take_handoff(&mut self) -> bool {
        let Some(handoff) = &self.handoff else {
            return false;
        };
        let decoded = self.decoded();
        let (next, starts_at) = {
            let mut slot = handoff.slot();
            if !matches!(&*slot, Some((_, at)) if *at <= decoded) {
                return false;
            }
            let Some(offer) = slot.take() else {
                return false;
            };
            offer
        };
        let handoff = handoff.clone();
        let rate = next.format.rate;
        if rate != self.format.rate {
            self.base = decoded;
            self.frames = 0;
        }
        self.format = next.format;
        self.skip = time_to_frames(decoded - starts_at, rate);
        // Drops the old source (and its download) here, on the decoding thread.
        self.packets = next.packets;
        self.decoder = next.decoder;
        self.discard = None;
        handoff.0.switches.fetch_add(1, Ordering::AcqRel);
        log::info!(
            "lyra-audio: switched source to {} at {:.1} s",
            self.format.codec,
            decoded.as_secs_f64()
        );
        true
    }

    /// Interleaved stereo, full-scale signed 32-bit PCM. Integer ALAC never
    /// passes through a float mixer here; AAC's f32 is scaled by 2^31 and
    /// clamped (Symphonia's f32 → i32 conversion). Reject layout changes
    /// instead of remixing.
    pub fn next_block(&mut self) -> Result<Option<&[i32]>> {
        Ok(self.next_pcm()?.map(|block| block.samples))
    }

    /// [`next_block`](Self::next_block) with the block's rate, which a [`Handoff`] can change.
    pub fn next_pcm(&mut self) -> Result<Option<Block<'_>>> {
        loop {
            self.take_handoff();
            let packet = match self.packets.next() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                // The source failed, maybe cancelled for the offer waiting to replace it.
                Err(e) => {
                    if self.take_handoff() {
                        continue;
                    }
                    return Err(e);
                }
            };
            if self.discard.is_none() {
                let own = match &self.packets {
                    Packets::Source(source) => source.discard_frames(),
                    Packets::File { .. } => 0,
                };
                self.discard = Some(own.saturating_add(std::mem::take(&mut self.skip)));
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                // One damaged frame in somebody's own file should not end the song.
                Err(SymphoniaError::DecodeError(e))
                    if matches!(self.packets, Packets::File { .. }) =>
                {
                    log::debug!("skipping a damaged packet: {e}");
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let channels = buf.spec().channels().count();
            // Apple's streams are always stereo; people's own files can be mono.
            let mono = channels == 1 && matches!(self.packets, Packets::File { .. });
            if buf.spec().rate() != self.format.rate || (channels != 2 && !mono) {
                return Err(Error::Source("expected stereo at a constant sample rate"));
            }
            let frames = buf.frames();
            let drop = self.discard.unwrap_or(0).min(frames as u64) as usize;
            self.discard = self.discard.map(|d| d - drop as u64);
            if frames == drop {
                continue;
            }
            self.samples.resize(buf.samples_interleaved(), 0);
            buf.copy_to_slice_interleaved(&mut self.samples);
            if mono {
                self.samples = self.samples.iter().flat_map(|&s| [s, s]).collect();
            }
            if drop > 0 {
                self.samples.drain(..drop * 2);
            }
            self.frames += (frames - drop) as u64;
            if let Some(handoff) = &self.handoff {
                let nanos = u64::try_from(self.decoded().as_nanos()).unwrap_or(u64::MAX);
                handoff.0.decoded.store(nanos, Ordering::Release);
            }
            return Ok(Some(Block {
                rate: self.format.rate,
                samples: &self.samples,
            }));
        }
    }
}

fn frames_to_time(frames: u64, rate: u32) -> Elapsed {
    let nanos = u128::from(frames) * 1_000_000_000 / u128::from(rate.max(1));
    Elapsed::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

fn time_to_frames(time: Elapsed, rate: u32) -> u64 {
    // Nearest frame: `decoded` was floored to whole nanoseconds.
    let frames = (time.as_nanos() * u128::from(rate) + 500_000_000) / 1_000_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}
