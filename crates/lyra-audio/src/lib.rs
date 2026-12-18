//! Native stereo playback. Decoding and PipeWire each have their own worker.
//! No Apple account, playback service, or desktop event loop is required.
#![forbid(unsafe_code)]

mod decode;
mod devices;
mod eac3;
mod eq;
mod output;
mod volume;

pub use decode::{Block, Decoder, Format, Handoff, PacketSource};
pub use devices::{DeviceKind, OutputDevice, output_devices, output_devices_cached};
pub use eac3::ChannelLayout;
pub use eq::{EQ_BANDS_HZ, EqFilter, Equalizer};
pub use volume::volume_gain;

impl<D: lyra_stream::SampleDecryptor + Send> PacketSource for lyra_stream::stream::AudioStream<D> {
    fn next_packet(
        &mut self,
    ) -> std::result::Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(lyra_stream::stream::AudioStream::next_packet(self)?)
    }

    fn discard_frames(&self) -> u64 {
        lyra_stream::stream::AudioStream::discard_frames(self)
    }
}

impl Decoder {
    /// Decode a decrypted Apple Music stream (ALAC, AAC, or Dolby Atmos in stereo).
    pub fn apple<D: lyra_stream::SampleDecryptor + Send + 'static>(
        stream: lyra_stream::stream::AudioStream<D>,
    ) -> Result<Self> {
        Self::apple_with_layout(stream, ChannelLayout::Stereo)
    }

    /// Decode a decrypted Apple Music stream, rendering Dolby Atmos (`ec-3`) to `layout`.
    pub fn apple_with_layout<D: lyra_stream::SampleDecryptor + Send + 'static>(
        stream: lyra_stream::stream::AudioStream<D>,
        layout: ChannelLayout,
    ) -> Result<Self> {
        let config = stream.init().codec_config.clone();
        match stream.codec() {
            lyra_stream::stream::Codec::Atmos => Decoder::eac3(&config, layout, Box::new(stream)),
            lyra_stream::stream::Codec::Alac => Decoder::alac(&config, Box::new(stream)),
            lyra_stream::stream::Codec::Aac => Decoder::aac(&config, Box::new(stream)),
        }
    }

    /// Decodes a file from the user's library, from `start`.
    pub fn library(
        reader: lyra_stream::library::LibraryReader,
        start: std::time::Duration,
    ) -> Result<Self> {
        Decoder::media(Box::new(LibrarySource(reader)), start, true).map_err(|e| match e {
            Error::Decode(symphonia::core::errors::Error::IoError(e)) => Error::Io(e),
            other => other,
        })
    }
}

struct LibrarySource(lyra_stream::library::LibraryReader);

impl std::io::Read for LibrarySource {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(out)
    }
}

impl std::io::Seek for LibrarySource {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

impl symphonia::core::io::MediaSource for LibrarySource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.0.file_len())
    }
}

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("file: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] symphonia::core::errors::Error),
    #[error("eac3: {0}")]
    Eac3(String),
    #[error("unsupported source: {0}")]
    Source(&'static str),
    #[error("PipeWire: {0}")]
    PipeWire(#[from] pipewire::Error),
    #[error("output: {0}")]
    Output(String),
    #[error("audio worker panicked")]
    Worker,
    /// The [`PacketSource`] failed (network, decryption, container).
    #[error("stream: {0}")]
    Stream(Box<dyn std::error::Error + Send + Sync>),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn frames_time(frames: u64, rate: u32) -> std::time::Duration {
    let nanos = u128::from(frames) * 1_000_000_000 / u128::from(rate.max(1));
    std::time::Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone)]
pub struct Output {
    /// PipeWire node name ([`OutputDevice::node_name`]) or object serial.
    /// None follows the system default throughout playback.
    pub target: Option<String>,
    /// Request an exclusive link. Implies `strict_rate`. Neither this nor matching
    /// rates proves bit identity.
    pub exclusive: bool,
    /// Disable PipeWire stream resampling and fail if the graph clock rate differs
    /// from the source rate. When false (the default), the stream still requests
    /// the native `node.rate` so capable sinks switch cleanly without resampling,
    /// while fixed-rate devices (e.g. 48 kHz laptop speakers) or shared sinks fall
    /// back to resampling instead of refusing playback.
    pub strict_rate: bool,
    /// Initial volume slider position, 0.0..=1.0 (see [`volume_gain`]).
    /// 1.0, the default, leaves samples untouched.
    pub volume: f32,
    /// Initial equalizer. None, the default, is an exact bypass.
    pub equalizer: Option<Equalizer>,
    /// For 5.1 output: label the surround pair `RL`/`RR` instead of `SL`/`SR`
    /// to match standard Linux ALSA/PipeWire `surround51` sinks.
    pub surround_rear_51: bool,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            target: None,
            exclusive: false,
            strict_rate: false,
            volume: 1.0,
            equalizer: None,
            surround_rear_51: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayerState {
    /// Buffering and connecting; nothing has reached PipeWire yet.
    Starting,
    Playing,
    /// Paused by the user or because the playing output disappeared.
    Paused,
    /// The workers ended without error: the track drained to the device, or
    /// [`Player::stop`] was called.
    Finished,
    Failed(String),
}

const RUNNING: u8 = 0;
const FINISHED: u8 = 1;
const FAILED: u8 = 2;

/// Shared between the handle, the PipeWire thread and the decode thread.
/// Locks for settings and disconnects are only taken off the realtime thread.
struct Controls {
    paused: AtomicBool,
    disconnected: Mutex<Option<String>>,
    notify: Box<dyn Fn() + Send + Sync>,
    stopped: AtomicBool,
    waiting: AtomicBool,
    submitted: AtomicU64,
    /// f32 bits of the volume slider.
    volume: AtomicU32,
    equalizer: Mutex<Option<Equalizer>>,
    equalizer_version: AtomicU64,
    outcome: AtomicU8,
    failure: Mutex<Option<String>>,
    /// Audio played at earlier rates (a handoff to another rate restarts `submitted`).
    played_before: Mutex<std::time::Duration>,
    /// The rate `submitted` counts at.
    rate: AtomicU32,
    /// PipeWire main-loop wakeup channel for instant control response (stop/pause/volume/EQ).
    wake_tx: Mutex<Option<pipewire::channel::Sender<()>>>,
    /// Active decode thread, unparked on resume/stop instead of waiting out a park timeout.
    decode_thread: Mutex<Option<thread::Thread>>,
}

impl Controls {
    fn new(output: &Output) -> Self {
        Self {
            paused: AtomicBool::new(false),
            disconnected: Mutex::new(None),
            notify: Box::new(|| {}),
            stopped: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            submitted: AtomicU64::new(0),
            volume: AtomicU32::new(volume::slider(output.volume).unwrap_or(1.0).to_bits()),
            equalizer: Mutex::new(output.equalizer),
            equalizer_version: AtomicU64::new(0),
            outcome: AtomicU8::new(RUNNING),
            failure: Mutex::new(None),
            played_before: Mutex::new(std::time::Duration::ZERO),
            rate: AtomicU32::new(0),
            wake_tx: Mutex::new(None),
            decode_thread: Mutex::new(None),
        }
    }

    pub(crate) fn wake(&self) {
        if let Some(tx) = lock(&self.wake_tx).as_ref() {
            let _ = tx.send(());
        }
        if let Some(t) = lock(&self.decode_thread).as_ref() {
            t.unpark();
        }
    }

    /// Folds the frames played so far into the earlier audio before the output reopens
    /// at `rate`.
    fn next_segment(&self, rate: u32) {
        let mut before = lock(&self.played_before);
        let frames = self.submitted.swap(0, Ordering::AcqRel);
        let old = self.rate.swap(rate, Ordering::AcqRel);
        *before += frames_time(frames, old);
    }

    /// Audio handed to PipeWire so far, across rates.
    fn played(&self) -> std::time::Duration {
        *lock(&self.played_before)
            + frames_time(
                self.submitted.load(Ordering::Acquire),
                self.rate.load(Ordering::Acquire),
            )
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    fn equalizer(&self) -> Option<Equalizer> {
        *lock(&self.equalizer)
    }

    fn finish(&self, result: &Result<()>) {
        match result {
            Ok(()) => self.outcome.store(FINISHED, Ordering::Release),
            Err(e) => {
                *lock(&self.failure) = Some(e.to_string());
                self.outcome.store(FAILED, Ordering::Release);
            }
        }
    }
}

/// Owns a single track. Dropping the handle cancels playback and joins both workers.
/// Every method may be called from any thread while the track plays.
pub struct Player {
    pub format: Format,
    controls: Arc<Controls>,
    worker: Option<JoinHandle<Result<()>>>,
}

impl Player {
    pub fn open(path: impl AsRef<Path>, output: Output) -> Result<Self> {
        Self::open_decoder(Decoder::open(path)?, output)
    }

    /// Plays an already opened decoder, such as [`Decoder::alac`] over a stream.
    pub fn open_decoder(decoder: Decoder, output: Output) -> Result<Self> {
        Self::open_decoder_with_pause(decoder, output, false)
    }

    /// Applies the initial pause before the audio worker can submit samples.
    pub fn open_decoder_with_pause(decoder: Decoder, output: Output, paused: bool) -> Result<Self> {
        Self::open_notifying(decoder, output, paused, || {})
    }

    /// Like [`Self::open_decoder_with_pause`], notifying the caller when the
    /// output worker pauses on device loss, finishes naturally or fails. The callback runs off the
    /// realtime thread, after publishing the outcome. It must not join the player.
    pub fn open_notifying(
        decoder: Decoder,
        output: Output,
        paused: bool,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let format = decoder.format();
        let controls = Arc::new(Controls {
            notify: Box::new(notify),
            ..Controls::new(&output)
        });
        controls.paused.store(paused, Ordering::Relaxed);
        controls.rate.store(format.rate, Ordering::Relaxed);
        let state = controls.clone();
        let worker = thread::Builder::new()
            .name("lyra-pipewire".into())
            .spawn(move || {
                let result = output::play(decoder, output, &state);
                state.finish(&result);
                if !state.stopped.load(Ordering::Acquire) {
                    (state.notify)();
                }
                result
            })?;
        Ok(Self {
            format,
            controls,
            worker: Some(worker),
        })
    }

    pub fn pause(&self) {
        self.controls.paused.store(true, Ordering::Release);
        self.controls.wake();
    }

    /// The description of the lost output until the user resumes playback.
    pub fn disconnected_output(&self) -> Option<String> {
        lock(&self.controls.disconnected).clone()
    }

    fn wake_worker(&self) {
        self.controls.wake();
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    pub fn resume(&self) {
        *lock(&self.controls.disconnected) = None;
        self.controls.paused.store(false, Ordering::Release);
        self.wake_worker();
    }

    pub fn is_paused(&self) -> bool {
        self.controls.paused.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.controls.stopped.store(true, Ordering::Release);
        self.wake_worker();
    }

    /// Whether a stop was requested, even if the workers are still exiting.
    pub fn is_stopped(&self) -> bool {
        self.controls.stopped.load(Ordering::Acquire)
    }

    /// Volume slider position, 0.0..=1.0, applied as the PipeWire stream's
    /// channel volumes through [`volume_gain`] within one loop cycle (≤ 20 ms).
    /// Out-of-range values are clamped; NaN and infinities are ignored.
    pub fn set_volume(&self, volume: f32) {
        if let Some(volume) = volume::slider(volume) {
            self.controls
                .volume
                .store(volume.to_bits(), Ordering::Relaxed);
            self.controls.wake();
        }
    }

    pub fn volume(&self) -> f32 {
        self.controls.volume()
    }

    /// Takes effect from the next PipeWire buffer. None (or a flat equalizer)
    /// is an exact bypass.
    pub fn set_equalizer(&self, eq: Option<Equalizer>) {
        *lock(&self.controls.equalizer) = eq;
        self.controls
            .equalizer_version
            .fetch_add(1, Ordering::Release);
        self.controls.wake();
    }

    /// Source frames handed to PipeWire since open. Updated once per graph
    /// cycle; it leads what is audible by the device latency (a quantum or two).
    /// Frozen while paused. Equals the track's frames once finished.
    pub fn position_frames(&self) -> u64 {
        self.controls.submitted.load(Ordering::Relaxed)
    }

    /// Same as [`Player::position_frames`].
    pub fn submitted_frames(&self) -> u64 {
        self.position_frames()
    }

    /// Audio handed to PipeWire since open, across the rates a [`Handoff`] may switch
    /// between ([`Player::position_frames`] counts at the current rate only). Leads what is
    /// audible by the device latency.
    pub fn position(&self) -> std::time::Duration {
        self.controls.played()
    }

    pub fn state(&self) -> PlayerState {
        // Checked before the outcome: a worker records it before exiting.
        let exited = self.worker.as_ref().is_none_or(|w| w.is_finished());
        match self.controls.outcome.load(Ordering::Acquire) {
            FINISHED => PlayerState::Finished,
            FAILED => PlayerState::Failed(lock(&self.controls.failure).clone().unwrap_or_default()),
            // A panicking worker never records an outcome.
            _ if exited => PlayerState::Failed(Error::Worker.to_string()),
            _ if self.is_paused() => PlayerState::Paused,
            _ if self.position_frames() > 0 => PlayerState::Playing,
            _ => PlayerState::Starting,
        }
    }

    /// Consume the controls. On output loss there is no one left to resume,
    /// so return the number of frames submitted before the pause.
    pub fn wait(mut self) -> Result<u64> {
        self.controls.waiting.store(true, Ordering::Release);
        self.wake_worker();
        self.join()?;
        Ok(self.submitted_frames())
    }

    fn join(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| Error::Worker)??;
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
        let _ = self.join();
    }
}
