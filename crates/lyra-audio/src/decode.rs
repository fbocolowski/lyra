use crate::{
    Error, Result,
    eac3::{ChannelLayout, Eac3Decoder},
};
use std::{
    fs::File,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration as Elapsed,
};
use symphonia::core::{
    codecs::audio::{
        AudioCodecParameters, AudioDecoder,
        well_known::{CODEC_ID_AAC, CODEC_ID_ALAC, CODEC_ID_MP3},
    },
    errors::{Error as SymphoniaError, SeekErrorKind},
    formats::{FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream},
    packet::Packet,
    units::{Duration, Time, TimeBase, Timestamp},
};
use symphonia::default::codecs::{AacDecoder, AlacDecoder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub codec: &'static str,
    pub rate: u32,
    pub channels: u8,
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
        time_base: Option<TimeBase>,
    },
    Source(Box<dyn PacketSource>),
}

impl Packets {
    fn next(&mut self) -> Result<Option<Packet>> {
        match self {
            Packets::File { reader, track, .. } => {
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

enum CodecBackend {
    Symphonia(Box<dyn AudioDecoder>),
    Eac3(Box<Eac3Decoder>),
}

pub struct Decoder {
    packets: Packets,
    decoder: CodecBackend,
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
    damage: FileDamage,
}

/// One block of decoded audio.
pub struct Block<'a> {
    /// The rate of these samples. It changes only when a [`Handoff`] brings a source at
    /// another rate.
    pub rate: u32,
    /// Number of interleaved channels per frame (2 for stereo, 6 for 5.1, 8 for 7.1).
    pub channels: u8,
    /// Interleaved full-scale signed 32-bit PCM.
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
    /// Fast lock-free check so `next_pcm` skips locking `next` when no offer is queued.
    has_offer: AtomicBool,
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
        let mut slot = self.slot();
        *slot = Some((next, starts_at));
        self.0.has_offer.store(true, Ordering::Release);
    }

    /// Drops an offer not taken yet. Whether there was one.
    pub fn withdraw(&self) -> bool {
        let mut slot = self.slot();
        let had = slot.take().is_some();
        self.0.has_offer.store(false, Ordering::Release);
        had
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
        Self::media(Box::new(file), start, false)
    }

    /// Decodes an audio file in any supported container, from `start`.
    pub(crate) fn media(
        source: Box<dyn MediaSource>,
        start: Elapsed,
        remote: bool,
    ) -> Result<Self> {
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
            let target = || SeekTo::Time {
                time,
                track_id: Some(track),
            };
            // Exact seeking in a raw MP3 scans packets from the beginning.
            // Over the network, start at its estimated byte position when possible.
            let seeked = if remote && params.codec == CODEC_ID_MP3 {
                match reader.seek(SeekMode::Coarse, target()) {
                    Err(SymphoniaError::SeekError(
                        SeekErrorKind::Unseekable | SeekErrorKind::OutOfRange,
                    )) => reader.seek(SeekMode::Accurate, target()),
                    result => result,
                }
            } else {
                reader.seek(SeekMode::Accurate, target())
            }?;
            // A seek lands on the packet before `start`.
            let units = seeked.required_ts.get() - seeked.actual_ts.get();
            early = time_base
                .and_then(|base| base.calc_time(Timestamp::new(units.max(0))))
                .and_then(|time| Elapsed::try_from_secs_f64(time.as_secs_f64()).ok())
                .unwrap_or_default();
        }
        let mut decoder = Self::new(
            Packets::File {
                reader,
                track,
                time_base,
            },
            decoder,
        )?;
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
        Self::stereo_source(
            Box::new(AlacDecoder::try_new(&params, &Default::default())?),
            source,
        )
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
        Self::stereo_source(
            Box::new(AacDecoder::try_new(&params, &Default::default())?),
            source,
        )
    }

    fn stereo_source(
        decoder: Box<dyn AudioDecoder>,
        source: Box<dyn PacketSource>,
    ) -> Result<Self> {
        if decoder.codec_params().channels.as_ref().map(|c| c.count()) != Some(2) {
            return Err(Error::Source("expected stereo at a constant sample rate"));
        }
        Self::new(Packets::Source(source), decoder)
    }

    /// Decodes raw E-AC-3 / Dolby Atmos JOC access units from `source`. `dec3` is
    /// the MP4 'dec3' (`EC3SpecificBox`) payload (or empty for 48 kHz default).
    pub fn eac3(dec3: &[u8], layout: ChannelLayout, source: Box<dyn PacketSource>) -> Result<Self> {
        let eac3 = Eac3Decoder::new(dec3, layout)?;
        let format = Format {
            codec: "atmos",
            rate: eac3.rate(),
            channels: eac3.channels(),
        };
        Ok(Self {
            packets: Packets::Source(source),
            decoder: CodecBackend::Eac3(Box::new(eac3)),
            format,
            samples: Vec::new(),
            discard: None,
            skip: 0,
            frames: 0,
            base: Elapsed::ZERO,
            handoff: None,
            damage: FileDamage::default(),
        })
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
            channels: 2,
        };
        Ok(Self {
            packets,
            decoder: CodecBackend::Symphonia(decoder),
            format,
            samples: Vec::new(),
            discard: None,
            skip: 0,
            frames: 0,
            base: Elapsed::ZERO,
            handoff: None,
            damage: FileDamage::default(),
        })
    }

    /// The format of the source playing now (see [`Handoff`]).
    pub fn format(&self) -> Format {
        self.format
    }

    /// ALAC's source precision, from the magic cookie accepted by the decoder.
    pub fn alac_bit_depth(&self) -> Option<u32> {
        let CodecBackend::Symphonia(decoder) = &self.decoder else {
            return None;
        };
        let params = decoder.codec_params();
        if params.codec != CODEC_ID_ALAC {
            return None;
        }
        let mut cookie = params.extra_data.as_deref()?;
        for header in [b"frma", b"alac"] {
            if cookie.get(4..8) == Some(header) {
                cookie = cookie.get(12..)?;
            }
        }
        cookie.get(5).copied().map(u32::from)
    }

    /// The handle to swap this decoder's source from another thread.
    pub fn handoff(&mut self) -> Handoff {
        self.handoff.get_or_insert_with(Handoff::default).clone()
    }

    /// The audio output so far.
    pub fn decoded(&self) -> Elapsed {
        self.base + crate::frames_time(self.frames, self.format.rate)
    }

    /// Takes a [`Handoff`] offer due at the decoded position. Whether it did.
    fn take_handoff(&mut self) -> bool {
        let Some(handoff) = &self.handoff else {
            return false;
        };
        if !handoff.0.has_offer.load(Ordering::Acquire) {
            return false;
        }
        let decoded = self.decoded();
        let (next, starts_at) = {
            let mut slot = handoff.slot();
            if !matches!(&*slot, Some((_, at)) if *at <= decoded) {
                return false;
            }
            let Some(offer) = slot.take() else {
                return false;
            };
            handoff.0.has_offer.store(false, Ordering::Release);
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
        self.damage = next.damage;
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

    /// [`next_block`](Self::next_block) with the block's rate and channel count, which a [`Handoff`] can change.
    pub fn next_pcm(&mut self) -> Result<Option<Block<'_>>> {
        loop {
            self.take_handoff();
            let packet = match self.packets.next() {
                Ok(Some(packet)) => Some(packet),
                Ok(None) => None,
                // The source failed, maybe cancelled for the offer waiting to replace it.
                Err(e) => {
                    if self.take_handoff() {
                        continue;
                    }
                    return Err(e);
                }
            };
            let frames = match packet {
                None => {
                    self.damage.check_eof()?;
                    let CodecBackend::Eac3(eac3) = &mut self.decoder else {
                        return Ok(None);
                    };
                    let drained = eac3.drain(&mut self.samples)?;
                    if drained == 0 {
                        return Ok(None);
                    }
                    drained
                }
                Some(packet) => {
                    if self.discard.is_none() {
                        let own = match &self.packets {
                            Packets::Source(source) => source.discard_frames(),
                            Packets::File { .. } => 0,
                        };
                        self.discard = Some(own.saturating_add(std::mem::take(&mut self.skip)));
                    }
                    match &mut self.decoder {
                        CodecBackend::Eac3(eac3) => {
                            let frames = eac3.decode(&packet.data, &mut self.samples)?;
                            if frames == 0 {
                                continue;
                            }
                            frames
                        }
                        CodecBackend::Symphonia(decoder) => {
                            let is_file = matches!(self.packets, Packets::File { .. });
                            let decoded = decoder.decode(&packet).and_then(|buf| {
                                if is_file && buf.frames() == 0 && packet.dur.get() != 0 {
                                    return Err(SymphoniaError::DecodeError("empty audio packet"));
                                }
                                Ok(buf)
                            });
                            match decoded {
                                Ok(buf) => {
                                    let channels = buf.spec().channels().count();
                                    let mono = channels == 1 && is_file;
                                    if buf.spec().rate() != self.format.rate
                                        || (channels != 2 && !mono)
                                    {
                                        return Err(Error::Source(
                                            "expected stereo at a constant sample rate",
                                        ));
                                    }
                                    let frames = buf.frames();
                                    self.damage.decoded(frames);
                                    self.samples.resize(buf.samples_interleaved(), 0);
                                    buf.copy_to_slice_interleaved(&mut self.samples);
                                    if mono {
                                        stereo_from_mono(&mut self.samples);
                                    }
                                    frames
                                }
                                Err(e)
                                    if let Packets::File { time_base, .. } = self.packets
                                        && damaged_packet(&e) =>
                                {
                                    let frames = self.damage.silence(
                                        packet.dur,
                                        time_base,
                                        self.format.rate,
                                    )?;
                                    log::debug!(
                                        "concealing a damaged packet with {frames} silent frames: {e}"
                                    );
                                    self.samples.clear();
                                    self.samples.resize(frames * 2, 0);
                                    frames
                                }
                                Err(e) => return Err(e.into()),
                            }
                        }
                    }
                }
            };
            let channels = usize::from(self.format.channels);
            let drop = self.discard.unwrap_or(0).min(frames as u64) as usize;
            self.discard = self.discard.map(|d| d - drop as u64);
            if frames == drop {
                continue;
            }
            self.frames += (frames - drop) as u64;
            if let Some(handoff) = &self.handoff {
                let nanos = u64::try_from(self.decoded().as_nanos()).unwrap_or(u64::MAX);
                handoff.0.decoded.store(nanos, Ordering::Release);
            }
            return Ok(Some(Block {
                rate: self.format.rate,
                channels: self.format.channels,
                samples: &self.samples[drop * channels..],
            }));
        }
    }
}

fn damaged_packet(error: &SymphoniaError) -> bool {
    matches!(error, SymphoniaError::DecodeError(_))
        || matches!(error, SymphoniaError::IoError(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
}

fn stereo_from_mono(samples: &mut Vec<i32>) {
    let frames = samples.len();
    samples.resize(frames * 2, 0);
    for at in (0..frames).rev() {
        let sample = samples[at];
        samples[at * 2] = sample;
        samples[at * 2 + 1] = sample;
    }
}

// Eight consecutive packets cover roughly 0.2 s of AAC/MP3 or 0.74 s of
// typical CD-rate ALAC. Conceal isolated damage and fail on sustained corruption.
const MAX_DAMAGED_PACKETS: u8 = 8;

#[derive(Default)]
struct FileDamage {
    consecutive: u8,
    decoded_audio: bool,
}

impl FileDamage {
    fn decoded(&mut self, frames: usize) {
        if frames > 0 {
            self.consecutive = 0;
            self.decoded_audio = true;
        }
    }

    fn check_eof(&self) -> Result<()> {
        if self.consecutive != 0 && !self.decoded_audio {
            return Err(SymphoniaError::DecodeError("audio file has no decodable packets").into());
        }
        Ok(())
    }

    fn silence(
        &mut self,
        duration: Duration,
        time_base: Option<TimeBase>,
        rate: u32,
    ) -> Result<usize> {
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive >= MAX_DAMAGED_PACKETS {
            return Err(
                SymphoniaError::DecodeError("too many damaged audio packets in a row").into(),
            );
        }
        // Packet duration excludes any trim, and uses container timebase units.
        let base = time_base.ok_or(SymphoniaError::DecodeError(
            "damaged packet has no timebase",
        ))?;
        let samples = u128::from(duration.get()) * u128::from(base.numer.get()) * u128::from(rate);
        let scale = u128::from(base.denom.get());
        let frames = (samples + scale / 2) / scale;
        // Fits any supported ALAC frame, while bounding allocations from corrupt metadata.
        if frames > u128::from(rate) * 10 {
            return Err(SymphoniaError::DecodeError("invalid damaged packet duration").into());
        }
        Ok(frames as usize)
    }
}

fn time_to_frames(time: Elapsed, rate: u32) -> u64 {
    // Nearest frame: `decoded` was floored to whole nanoseconds.
    let frames = (time.as_nanos() * u128::from(rate) + 500_000_000) / 1_000_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const FILE: &[u8] = include_bytes!("../tests/fixtures/44100-16.m4a");

    fn file_decoder(bytes: Vec<u8>) -> Decoder {
        Decoder::media(Box::new(Cursor::new(bytes)), Elapsed::ZERO, false).unwrap()
    }

    fn corrupt_alac_packets(count: usize) -> Vec<u8> {
        let mut bytes = FILE.to_vec();
        let index = |name: &[u8]| FILE.windows(4).position(|window| window == name).unwrap();
        let mut packet = index(b"mdat") + 4;
        let sizes = index(b"stsz") + 16;
        for size in FILE[sizes..].as_chunks::<4>().0.iter().take(count) {
            // Set the ALAC element tag to the unsupported CCE tag.
            bytes[packet] = 0b0100_0000;
            packet += u32::from_be_bytes(*size) as usize;
        }
        bytes
    }

    #[test]
    fn damaged_file_packet_emits_silence_and_keeps_its_place() {
        let mut original = file_decoder(FILE.to_vec());
        let count = original.next_block().unwrap().unwrap().len();
        let mut damaged = file_decoder(corrupt_alac_packets(1));
        let samples = damaged.next_block().unwrap().unwrap();
        assert_eq!(samples.len(), count);
        assert!(samples.iter().all(|&sample| sample == 0));
        assert_eq!(damaged.decoded(), original.decoded());
        assert_eq!(
            damaged.next_block().unwrap(),
            original.next_block().unwrap()
        );
        assert!(damaged.next_block().unwrap().is_none());
    }

    #[test]
    fn a_short_fully_corrupt_file_fails_instead_of_ending() {
        let mut damaged = file_decoder(corrupt_alac_packets(2));
        for _ in 0..2 {
            assert!(damaged.next_block().unwrap().is_some());
        }
        assert!(
            damaged
                .next_block()
                .unwrap_err()
                .to_string()
                .contains("no decodable packets")
        );
    }

    #[test]
    fn eight_consecutive_failures_are_fatal_and_a_good_packet_resets_the_count() {
        let mut damage = FileDamage::default();
        let base = TimeBase::try_new(1, 1000);
        for _ in 1..MAX_DAMAGED_PACKETS {
            assert_eq!(
                damage.silence(Duration::new(25), base, 48_000).unwrap(),
                1200
            );
        }
        damage.decoded(1);
        for _ in 1..MAX_DAMAGED_PACKETS {
            assert!(damage.silence(Duration::new(25), base, 48_000).is_ok());
        }
        assert!(damage.silence(Duration::new(25), base, 48_000).is_err());
    }

    #[test]
    fn stream_errors_do_not_turn_into_silence() {
        struct FailingStream;

        impl PacketSource for FailingStream {
            fn next_packet(
                &mut self,
            ) -> std::result::Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>>
            {
                Err(lyra_stream::Error::Decrypt("test key rejected".into()).into())
            }
        }

        let mut decoder = Decoder::aac(&[0x12, 0x10], Box::new(FailingStream)).unwrap();
        let Err(Error::Stream(error)) = decoder.next_block() else {
            panic!("stream error was replaced");
        };
        assert!(matches!(
            error.downcast_ref::<lyra_stream::Error>(),
            Some(lyra_stream::Error::Decrypt(message)) if message == "test key rejected"
        ));
    }
}
