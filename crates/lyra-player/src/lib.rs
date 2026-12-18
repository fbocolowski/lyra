//! Lyra's playback service, entirely in this process: [`lyra_core::Playback`] over
//! `lyra-stream` (catalog, HLS, fMP4, CBCS), `lyra-fairplay` (keys and the Apple ID
//! session) and `lyra-audio` (decoding and PipeWire).
//!
//! FairPlay's native libraries cannot run their exit handlers cleanly, so the app ends
//! with [`exit`] instead of returning from `main`.
#![forbid(unsafe_code)]

mod adapt;
mod downloads;
mod prebuffer;
mod recent;

use adapt::{Live, Renditions, Supervisor};
pub use downloads::{download_store, media_cache};
use lyra_audio::{ChannelLayout, Decoder, Equalizer, Output, Player, PlayerState as AudioState};
use lyra_core::{
    AudioOutputDevice, Credentials, DrmAccount, DrmAuthStep, EqualizerSettings, Error,
    LosslessStatus, OutputKind, Playback, PlaybackPref, PlayerState, PlayerStatus, QualityPref,
    Result, SpatialMode, StreamQuality, Track,
};
use lyra_fairplay::{Account, Decryptor, FairPlay, Paths};
use lyra_stream::{
    library::{LibraryReader, is_library_id},
    meter::Meter,
    stream::{AudioStream, Canceller, Codec, Track as StreamTrack, Want, WeakCanceller},
};
use prebuffer::Prebuffer;
use recent::Recent;
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// End the process without running the FairPlay libraries' exit handlers.
pub fn exit(code: i32) -> ! {
    lyra_fairplay::exit(code)
}

/// How long `play` waits for a saved session that is still starting. FairPlay
/// usually starts in ~3 s but can take 25 s or more on a lossy network.
const RESTORE_WAIT: Duration = Duration::from_secs(60);
/// Resolved upcoming tracks kept for a quick start.
const PREFETCH_TRACKS: usize = 3;
/// How often work waiting on a worker or a retiring player checks for a newer command.
const POLL: Duration = Duration::from_millis(20);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends a track's waits on the network and on FairPlay key retries when it stops or is
/// dropped, so its threads exit at once rather than after a stall timeout or retry budget.
struct Cancel {
    keys: lyra_fairplay::Canceller,
    /// Set once the stream opened. Weak, so a retired stream's buffer is freed with it.
    download: Option<WeakCanceller>,
}

impl Cancel {
    fn cancel(&self) {
        self.keys.cancel();
        if let Some(download) = &self.download {
            download.cancel();
        }
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The [`Cancel`]s of every stream one player opened: its own, and those its supervisor
/// opened to switch renditions. Cancelling also stops the supervisor.
#[derive(Default)]
struct Cancels {
    stopped: AtomicBool,
    list: Mutex<Vec<Cancel>>,
}

impl Cancels {
    fn with(cancel: Cancel) -> Arc<Self> {
        let cancels = Arc::new(Self::default());
        cancels.add(cancel);
        cancels
    }

    /// Keeps `cancel` for [`cancel`](Self::cancel), or cancels it at once after that.
    /// Entries whose stream is gone are dropped, so a long track that switches renditions
    /// many times keeps only the live ones.
    fn add(&self, cancel: Cancel) {
        let mut list = lock(&self.list);
        if self.is_stopped() {
            cancel.cancel();
            return;
        }
        list.retain(|c| !c.download.as_ref().is_some_and(WeakCanceller::is_gone));
        list.push(cancel);
    }

    fn cancel(&self) {
        let list = lock(&self.list);
        self.stopped.store(true, Ordering::Release);
        for cancel in list.iter() {
            cancel.cancel();
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

/// Cancels a player's streams when dropped.
struct CancelOnDrop(Arc<Cancels>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Current {
    id: String,
    /// The rendition playing, which the supervisor may change.
    live: Arc<Mutex<Live>>,
    /// Declared before `player` so it drops first: dropping the player joins its decode
    /// thread, which may be waiting on a stalled download or retrying a key.
    cancel: CancelOnDrop,
    player: Player,
    /// Where this player's first frame sits in the track.
    offset: Duration,
    duration: Duration,
}

impl Current {
    /// Stops the player and ends its decode thread's waits (see [`Cancel`]).
    fn stop(&self) {
        self.player.stop();
        self.cancel.0.cancel();
    }

    fn position(&self) -> Duration {
        (self.offset + self.player.position()).min(self.duration)
    }

    fn quality(&self) -> StreamQuality {
        lock(&self.live).quality.clone()
    }
}

/// A track whose stream is currently opening (after `play` resolved it, a seek, or a
/// device change). Kept so `status()` shows Loading at the
/// target position rather than flashing Idle at 0, and so `pause`/`resume` or a
/// follow-up `seek` still knows the track and desired pause state.
struct Opening {
    id: String,
    renditions: Renditions,
    offset: Duration,
    quality: StreamQuality,
    duration: Duration,
    paused: bool,
}

impl Opening {
    fn status(&self) -> PlayerStatus {
        PlayerStatus {
            state: if self.paused {
                PlayerState::Paused
            } else {
                PlayerState::Loading
            },
            position: self.offset,
            duration: self.duration,
            disconnected_output: None,
            quality: Some(self.quality.clone()),
        }
    }
}

enum PlaybackState {
    Idle,
    /// `play` is looking the track up. A seek meanwhile moves `status.position`, where
    /// the stream then opens.
    Resolving {
        status: PlayerStatus,
    },
    Opening(Opening),
    Ended(Opening),
    Active(Current),
}

impl PlaybackState {
    fn status(&self) -> PlayerStatus {
        match self {
            PlaybackState::Idle => PlayerStatus::default(),
            PlaybackState::Resolving { status, .. } => status.clone(),
            PlaybackState::Opening(o) => o.status(),
            PlaybackState::Ended(o) => PlayerStatus {
                state: if o.paused {
                    PlayerState::Paused
                } else {
                    PlayerState::Ended
                },
                position: o.duration,
                ..o.status()
            },
            PlaybackState::Active(c) => {
                let state = match c.player.state() {
                    _ if c.player.is_stopped() => PlayerState::Loading,
                    AudioState::Starting => PlayerState::Loading,
                    AudioState::Playing => PlayerState::Playing,
                    AudioState::Paused => PlayerState::Paused,
                    AudioState::Finished => PlayerState::Ended,
                    AudioState::Failed(e) => {
                        log::warn!("playback failed: {e}");
                        PlayerState::Error
                    }
                };
                let position = if state == PlayerState::Ended {
                    c.duration
                } else {
                    c.position()
                };
                PlayerStatus {
                    state,
                    position,
                    duration: c.duration,
                    disconnected_output: if state == PlayerState::Paused {
                        c.player.disconnected_output()
                    } else {
                        None
                    },
                    quality: Some(c.quality()),
                }
            }
        }
    }

    fn pause(&mut self) {
        match self {
            PlaybackState::Idle => {}
            PlaybackState::Resolving { status, .. } => status.state = PlayerState::Paused,
            PlaybackState::Opening(o) | PlaybackState::Ended(o) => o.paused = true,
            PlaybackState::Active(c) => c.player.pause(),
        }
    }

    fn resume(&mut self) {
        match self {
            PlaybackState::Idle => {}
            PlaybackState::Resolving { status, .. } => status.state = PlayerState::Loading,
            PlaybackState::Opening(o) | PlaybackState::Ended(o) => o.paused = false,
            PlaybackState::Active(c) => c.player.resume(),
        }
    }

    fn signal_stop(&self) {
        if let PlaybackState::Active(c) = self {
            c.stop();
        }
    }

    fn is_paused(&self) -> bool {
        match self {
            Self::Idle => false,
            Self::Resolving { status, .. } => status.state == PlayerState::Paused,
            Self::Opening(o) | Self::Ended(o) => o.paused,
            Self::Active(c) => c.player.is_paused(),
        }
    }
}

/// Upcoming tracks resolved ahead of time.
#[derive(Default)]
struct Prefetched {
    /// Bumped by every prefetch and whenever the account or credentials change. A
    /// prefetch stores its tracks only if nothing bumped it after it started.
    generation: u64,
    tracks: HashMap<(String, PlaybackPref), StreamTrack>,
    /// The track the newest prefetch said plays next.
    next: Option<String>,
    /// Its opening, downloading while the current track plays.
    head: Option<prebuffer::Head>,
}

#[derive(Default)]
struct Settings {
    volume: f32,
    equalizer: Option<Equalizer>,
    device: Option<String>,
    end_waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Players shutting down on their own threads (see [`NativePlayback::retire`]).
#[derive(Default)]
struct Retiring {
    count: Mutex<usize>,
    done: Condvar,
}

/// A player on its way out. Dropping it drops the player, then counts it as gone.
struct Retiree {
    current: Option<Current>,
    retiring: Arc<Retiring>,
}

impl Drop for Retiree {
    fn drop(&mut self) {
        drop(self.current.take());
        *lock(&self.retiring.count) -= 1;
        self.retiring.done.notify_all();
    }
}

/// A track ready to play, before its player starts.
struct Opened {
    decoder: Decoder,
    quality: StreamQuality,
    want: Want,
    track: StreamTrack,
    renditions: Renditions,
    cancels: Arc<Cancels>,
    /// What a [`Supervisor`] needs. None when the track has one rendition.
    supervised: Option<(Arc<FairPlay>, Canceller, ChannelLayout)>,
}

/// Transport commands never wait on the work they replace. Each bumps `track_gen` and/or
/// `seek_gen` under the `state` lock and returns; slow catalog, FairPlay and stream work
/// runs without a lock held, and an opener whose stamp is superseded gives up instead of
/// installing a player. Only the newest opener can start a player, and only after every
/// retired one has shut down: one PipeWire stream and one decrypting thread at a time.
pub struct NativePlayback {
    account: Arc<Mutex<Option<Arc<Account>>>>,
    agent: lyra_stream::Agent,
    creds: Mutex<Credentials>,
    state: Mutex<PlaybackState>,
    retiring: Arc<Retiring>,
    /// Incremented on `play`, `stop`, and `drm_sign_out` to cancel older track opens.
    track_gen: AtomicU64,
    /// Incremented on `play`, `seek`, `set_output_device`, `stop`, and `drm_sign_out`
    /// to skip superseded stream opens during rapid scrubbing.
    seek_gen: AtomicU64,
    settings: Mutex<Settings>,
    resolved: Arc<Mutex<Prefetched>>,
    recent: Arc<Mutex<Recent>>,
}

impl Default for NativePlayback {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
struct OpenStamp {
    track: u64,
    seek: u64,
}

impl NativePlayback {
    fn is_superseded(&self, stamp: OpenStamp) -> bool {
        self.track_gen.load(Ordering::Acquire) != stamp.track
            || self.seek_gen.load(Ordering::Acquire) != stamp.seek
    }

    /// Finds the installed FairPlay files and starts restoring a saved session in the
    /// background. Cheap; never blocks on the network.
    pub fn new() -> Self {
        let account = Paths::discover().map(Account::new);
        if let Some(account) = &account {
            account.restore();
        }
        Self::with_account(account)
    }

    fn with_account(account: Option<Arc<Account>>) -> Self {
        Self {
            account: Arc::new(Mutex::new(account)),
            agent: lyra_stream::agent(),
            creds: Mutex::new(Credentials::default()),
            state: Mutex::new(PlaybackState::Idle),
            retiring: Arc::default(),
            track_gen: AtomicU64::new(0),
            seek_gen: AtomicU64::new(0),
            settings: Mutex::new(Settings {
                volume: 1.0,
                ..Settings::default()
            }),
            resolved: Arc::default(),
            recent: Arc::default(),
        }
    }

    fn account_opt(&self) -> Option<Arc<Account>> {
        discover_account(&self.account)
    }

    fn account(&self) -> Result<Arc<Account>> {
        installed(self.account_opt())
    }

    /// Developer token, media-user token and two-letter storefront for catalog calls.
    fn tokens(&self) -> Result<(String, String, String)> {
        let creds = lock(&self.creds).clone();
        tokens(creds, &self.account)
    }

    /// A catalog lookup that can run off the caller's thread.
    fn resolver(&self) -> Resolver {
        let creds = lock(&self.creds);
        Resolver {
            agent: self.agent.clone(),
            creds: creds.clone(),
            generation: lock(&self.recent).generation,
            recent: self.recent.clone(),
            account: self.account.clone(),
            resolved: self.resolved.clone(),
        }
    }

    /// Wake the UI to check status when output drains, fails or disconnects.
    pub fn set_end_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        lock(&self.settings).end_waker = Some(Arc::new(wake));
    }

    fn output(&self) -> Output {
        let s = lock(&self.settings);
        Output {
            target: s.device.clone(),
            volume: s.volume,
            equalizer: s.equalizer,
            ..Output::default()
        }
    }

    /// Hands the player in `old`, if any, to its own thread to shut down: dropping a player
    /// joins its decode thread, which may be inside FairPlay or waiting on a stalled
    /// download. Call with the `state` lock held, so a starting player cannot miss it.
    fn retire(&self, old: PlaybackState) {
        let PlaybackState::Active(current) = old else {
            return;
        };
        current.stop();
        *lock(&self.retiring.count) += 1;
        let retiree = Retiree {
            current: Some(current),
            retiring: self.retiring.clone(),
        };
        // If no thread can start, the closure and the player drop here instead.
        let _ = thread::Builder::new()
            .name("lyra-player-retire".into())
            .spawn(move || drop(retiree));
    }

    /// Opens `renditions` at `start` and replaces whatever was playing. When `play`
    /// resolved the track, the start and seek generation come from the `Resolving` state
    /// instead, so a seek made meanwhile is honoured.
    fn open(
        &self,
        id: &str,
        renditions: Renditions,
        start: Duration,
        stamp: OpenStamp,
        replay: Option<Resolver>,
    ) -> Result<StreamQuality> {
        let duration = Duration::from_millis(renditions.track.duration_ms());
        let estimated = track_quality(&renditions.track);
        let mut state = lock(&self.state);
        let (start, stamp) = match &*state {
            PlaybackState::Resolving { status }
                if self.track_gen.load(Ordering::Acquire) == stamp.track =>
            {
                let seek = self.seek_gen.load(Ordering::Acquire);
                (status.position, OpenStamp { seek, ..stamp })
            }
            // A newer play, stop, seek or device change owns the state.
            _ if self.is_superseded(stamp) => return Ok(estimated),
            _ => (start, stamp),
        };
        let at_end = renditions.track.is_at_end(start.as_secs_f64());
        let opening = Opening {
            id: id.to_owned(),
            renditions: renditions.clone(),
            offset: start.min(duration),
            quality: estimated.clone(),
            duration,
            paused: state.is_paused(),
        };
        // Move into Opening and retire any old player before opening the next stream:
        // one PipeWire stream and one decrypting thread at a time.
        let old = std::mem::replace(
            &mut *state,
            if at_end {
                PlaybackState::Ended(opening)
            } else {
                PlaybackState::Opening(opening)
            },
        );
        self.retire(old);
        drop(state);

        if at_end {
            return Ok(estimated);
        }
        let superseded = || self.is_superseded(stamp);
        let needs_devices =
            lock(&self.settings).device.is_some() || renditions.track.codec() == Some(Codec::Atmos);
        let mut device_check =
            DeviceCheck::start(needs_devices, || lyra_audio::output_devices().ok());
        let mut devices: Option<CheckedDevices> = None;
        let replay_generation = replay.as_ref().map(|r| r.generation);
        let opened = if renditions.track.is_library_file() {
            self.open_library_file(id, renditions, start, stamp, replay)
        } else {
            self.open_stream(
                id,
                renditions,
                start,
                stamp,
                replay,
                &mut device_check,
                &mut devices,
            )
        };
        let Opened {
            mut decoder,
            quality,
            want,
            track,
            renditions,
            cancels,
            supervised,
        } = match opened {
            None => return Ok(estimated),
            Some(Ok(opened)) => opened,
            Some(Err(e)) => {
                self.clear_opening(stamp);
                return Err(e);
            }
        };
        // Start only once every retired player is gone. New players retire only under the
        // state lock, so none can start retiring while this one starts.
        let (mut state, output) = loop {
            let state = lock(&self.state);
            if superseded() {
                return Ok(quality);
            }
            let retiring = lock(&self.retiring.count);
            if *retiring != 0 {
                drop(state);
                drop(self.retiring.done.wait_timeout(retiring, POLL));
                continue;
            }
            drop(retiring);
            let mut output = self.output();
            if output.target.is_some() || decoder.format().channels > 2 || devices.is_some() {
                // Settings can change during startup, including default → selected.
                // Never wait for PipeWire under the transport lock.
                let Some(checked) = &devices else {
                    drop(state);
                    let check = device_check.take().unwrap_or_else(|| {
                        DeviceCheck::spawn(|| lyra_audio::output_devices().ok())
                    });
                    devices = Some(check.wait(superseded));
                    continue;
                };
                checked.apply(&mut output);
            }
            break (state, output);
        };
        // A token change can happen while the cached stream or decoder is opening.
        if replay_generation.is_some_and(|generation| lock(&self.recent).generation != generation) {
            *state = PlaybackState::Idle;
            return Err(Error::Unauthorized);
        }
        let handoff = decoder.handoff();
        let wake = lock(&self.settings).end_waker.clone();
        let player = match Player::open_notifying(decoder, output, state.is_paused(), move || {
            if let Some(wake) = &wake {
                wake();
            }
        }) {
            Ok(p) => p,
            Err(e) => {
                *state = PlaybackState::Idle;
                return Err(audio_err(e));
            }
        };
        let live = Arc::new(Mutex::new(Live {
            want,
            track,
            quality: quality.clone(),
            renditions,
            download: supervised.as_ref().map(|(_, download, _)| download.clone()),
        }));
        let fairplay = supervised.as_ref().map(|(fairplay, _, _)| fairplay.clone());
        if let Some((fairplay, download, layout)) = supervised {
            Supervisor {
                agent: self.agent.clone(),
                fairplay,
                live: live.clone(),
                handoff: handoff.clone(),
                cancels: cancels.clone(),
                offset: start,
                duration,
                download,
                layout,
            }
            .spawn();
        }
        Prebuffer {
            resolver: self.resolver(),
            fairplay,
            live: live.clone(),
            decoded: handoff,
            cancels: cancels.clone(),
            remaining: duration.saturating_sub(start),
        }
        .spawn();
        *state = PlaybackState::Active(Current {
            id: id.to_owned(),
            live,
            cancel: CancelOnDrop(cancels),
            player,
            offset: start,
            duration,
        });
        Ok(quality)
    }

    /// Opens an encrypted Apple Music stream at `start`. None once superseded.
    #[allow(clippy::too_many_arguments)]
    fn open_stream(
        &self,
        id: &str,
        renditions: Renditions,
        start: Duration,
        stamp: OpenStamp,
        replay: Option<Resolver>,
        device_check: &mut Option<DeviceCheck>,
        devices: &mut Option<CheckedDevices>,
    ) -> Option<Result<Opened>> {
        let superseded = || self.is_superseded(stamp);
        let fairplay = match self.account().and_then(|a| wait_fairplay(&a, superseded)) {
            Ok(Some(fp)) => fp,
            Ok(None) => return None,
            Err(e) => {
                return Some(Err(if renditions.track.is_downloaded() {
                    stream_err(lyra_stream::Error::DownloadKey)
                } else {
                    playback_open_error(e)
                }));
            }
        };
        let start_secs = start.as_secs_f64();
        // A fresh resolution must never reuse the rejected prebuffer.
        let mut head = start
            .is_zero()
            .then(|| prebuffer::take_head(&self.resolved, id, renditions.desired))
            .flatten();
        let attempt = |renditions: Renditions| {
            let agent = self.agent.clone();
            let decryptor = fairplay.decryptor();
            // Dropping this cancels key warm-ups even on a rejected first attempt.
            let cancel = Cancel {
                keys: decryptor.canceller(),
                download: None,
            };
            let head = head.take();
            let opened = off_thread(
                "lyra-stream-open",
                Some(lyra_fairplay::FFI_STACK_SIZE),
                superseded,
                move |_| {
                    let (want, track, renditions, head) = match head {
                        Some(h) => (h.want, h.track, h.renditions, Some(h.download)),
                        None => {
                            let mut renditions = renditions;
                            let (want, track) =
                                renditions.pick_start(&agent, Meter::global().estimate());
                            (want, track, renditions, None)
                        }
                    };
                    AudioStream::open_with(&agent, &track, decryptor, start_secs, head)
                        .map(|stream| (want, track, renditions, stream))
                },
            )?;
            Some(match opened {
                Ok(result) => result.map(|out| (out, cancel)),
                Err(e) => Err(lyra_stream::Error::Io(std::io::Error::other(e))),
            })
        };
        let opened = open_with_refresh(
            id,
            renditions,
            replay,
            superseded,
            Resolver::lookup_pref,
            attempt,
        )?;
        let ((want, track, renditions, stream), mut cancel) = match opened {
            Ok(opened) => opened,
            Err(e) => return Some(Err(e)),
        };
        let layout = if stream.codec() == Codec::Atmos || renditions.want == Want::Atmos {
            let checked = devices.get_or_insert_with(|| {
                let check = device_check
                    .take()
                    .unwrap_or_else(|| DeviceCheck::spawn(|| lyra_audio::output_devices().ok()));
                check.wait(superseded)
            });
            let target = lock(&self.settings).device.clone();
            checked.atmos_layout(target.as_deref(), renditions.desired.spatial)
        } else {
            ChannelLayout::Stereo
        };
        let quality = stream_quality(&track, &stream, layout);
        let download = stream.canceller();
        cancel.download = Some(download.downgrade());
        if superseded() {
            return None;
        }
        let decoder = match Decoder::apple_with_layout(stream, layout) {
            Ok(d) => d,
            Err(e) => return Some(Err(audio_err(e))),
        };
        Some(Ok(Opened {
            decoder,
            quality,
            want,
            track,
            renditions,
            cancels: Cancels::with(cancel),
            supervised: Some((fairplay, download, layout)),
        }))
    }

    /// Opens a library song Apple serves as a plain file: no FairPlay, one rendition, and
    /// nothing for a [`Supervisor`] to switch. None once superseded.
    fn open_library_file(
        &self,
        id: &str,
        renditions: Renditions,
        start: Duration,
        stamp: OpenStamp,
        replay: Option<Resolver>,
    ) -> Option<Result<Opened>> {
        let superseded = || self.is_superseded(stamp);
        // The reader handles rejected URLs during both probing and playback.
        // Retrying the entire open here would refresh a rejected URL twice.
        let resolver = replay.unwrap_or_else(|| self.resolver());
        let cancels = Arc::<Cancels>::default();
        let reader_cancels = cancels.clone();
        let opened = off_thread("lyra-library-open", None, superseded, move |abandoned| {
            let abandoned = abandoned.clone();
            let reader =
                resolver.library_reader(&renditions.track, renditions.desired, move || {
                    abandoned.load(Ordering::Acquire) || reader_cancels.is_stopped()
                })?;
            let decoder = Decoder::library(reader, start).map_err(library_open_error)?;
            Ok((decoder, renditions))
        })?;
        let (decoder, renditions) = match opened
            .map_err(Error::Engine)
            .and_then(|r| r.map_err(stream_err))
        {
            Ok(opened) => opened,
            Err(e) => return Some(Err(e)),
        };
        let format = decoder.format();
        log::info!("library file {id}: {} at {} Hz", format.codec, format.rate);
        Some(Ok(Opened {
            quality: StreamQuality {
                codec: format.codec.into(),
                sample_rate: Some(format.rate),
                bit_depth: decoder.alac_bit_depth(),
                bitrate_kbps: None,
                channels: Some(format.channels),
                spatial: false,
            },
            decoder,
            want: renditions.want,
            track: renditions.track.clone(),
            renditions,
            cancels,
            supervised: None,
        }))
    }

    fn clear_opening(&self, stamp: OpenStamp) {
        let mut state = lock(&self.state);
        if !self.is_superseded(stamp) && matches!(*state, PlaybackState::Opening(_)) {
            *state = PlaybackState::Idle;
        }
    }

    /// Reopens the current track at `at` for seek generation `seek`, keeping its pause
    /// state (seek, device change). Takes the `state` lock the caller bumped `seek` under,
    /// so the track and the stamp match.
    fn reopen(&self, state: MutexGuard<'_, PlaybackState>, at: Duration, seek: u64) -> Result<()> {
        let stamp = OpenStamp {
            track: self.track_gen.load(Ordering::Acquire),
            seek,
        };
        let (id, renditions) = match &*state {
            PlaybackState::Active(c) => (c.id.clone(), lock(&c.live).renditions.clone()),
            PlaybackState::Opening(o) | PlaybackState::Ended(o) => {
                (o.id.clone(), o.renditions.clone())
            }
            PlaybackState::Idle | PlaybackState::Resolving { .. } => {
                return Err(Error::Engine("nothing is playing".into()));
            }
        };
        drop(state);
        let replay = renditions.track.is_library_file().then(|| self.resolver());
        self.open(&id, renditions, at, stamp, replay).map(|_| ())
    }
}

/// Everything a catalog lookup needs, owned so it can run on its own thread.
#[derive(Clone)]
struct Resolver {
    agent: lyra_stream::Agent,
    creds: Credentials,
    account: Arc<Mutex<Option<Arc<Account>>>>,
    resolved: Arc<Mutex<Prefetched>>,
    recent: Arc<Mutex<Recent>>,
    generation: u64,
}

impl Resolver {
    fn recent(&self) -> Result<MutexGuard<'_, Recent>> {
        let cache = lock(&self.recent);
        if cache.generation != self.generation {
            return Err(Error::Unauthorized);
        }
        Ok(cache)
    }

    /// Pinned tracks take precedence. Only a reused URL merits a fresh lookup on rejection.
    fn resolve(
        &self,
        id: &str,
        pref: PlaybackPref,
        lookup: impl FnOnce() -> Result<StreamTrack>,
    ) -> Result<(StreamTrack, bool)> {
        if let Some(track) = downloads::pinned_track(id)? {
            return Ok((track, false));
        }
        let key = (id.to_owned(), pref);
        let prefetched = {
            let mut recent = self.recent()?;
            let prefetched = lock(&self.resolved).tracks.remove(&key);
            if prefetched.is_none()
                && let Some(track) = recent.get(&key, SystemTime::now())
            {
                return Ok((track, true));
            }
            prefetched
        };
        let (track, cached) = match prefetched {
            Some(t) if t.is_downloaded() => return Ok((t, false)),
            Some(t) => (t, true),
            None => (lookup()?, false),
        };
        self.recent()?.insert(key, &track, SystemTime::now());
        Ok((track, cached))
    }

    fn library_reader(
        self,
        track: &StreamTrack,
        pref: PlaybackPref,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> lyra_stream::Result<LibraryReader> {
        LibraryReader::open_with_refresh(self.agent.clone(), track, cancelled, move |agent, id| {
            let unauthorized = |_| lyra_stream::Error::Status(401);
            self.recent()
                .map_err(unauthorized)?
                .remove(&(id.to_owned(), pref));
            let (dev, user, _) = tokens(self.creds.clone(), &self.account).map_err(unauthorized)?;
            let url = lyra_stream::library::lookup_url(agent, &dev, &user, id)?;
            drop(self.recent().map_err(unauthorized)?);
            Ok(url)
        })
    }

    fn lookup(&self, id: &str, want: Want, abandoned: &AtomicBool) -> Result<StreamTrack> {
        let (dev, mut_, storefront) = tokens(self.creds.clone(), &self.account)?;
        StreamTrack::resolve_with_device_hls(
            &self.agent,
            &dev,
            &mut_,
            &storefront,
            id,
            want,
            |song_id| {
                let account = discover_account(&self.account)?;
                wait_fairplay(&account, || abandoned.load(Ordering::Acquire))
                    .ok()??
                    .hls_url(song_id)
            },
        )
        .map_err(stream_err)
    }

    /// Resolves `id` with preference fallback (Atmos → Lossless → AAC).
    fn lookup_pref(
        &self,
        id: &str,
        pref: PlaybackPref,
        abandoned: &AtomicBool,
    ) -> Result<StreamTrack> {
        lookup_with_fallback(id, pref, abandoned, |want| self.lookup(id, want, abandoned))
    }
}

/// Tries every [`Want`] in `wants_for(pref)` in order until one succeeds.
/// Auth failures, missing catalog songs, library uploads, and cancellations stop immediately.
fn lookup_with_fallback(
    id: &str,
    pref: PlaybackPref,
    abandoned: &AtomicBool,
    mut lookup: impl FnMut(Want) -> Result<StreamTrack>,
) -> Result<StreamTrack> {
    let wants = wants_for(pref);
    let mut last_err = None;
    for (idx, &want) in wants.iter().enumerate() {
        match lookup(want) {
            Ok(track) => return Ok(track),
            Err(e)
                if idx + 1 < wants.len()
                    && !is_library_id(id)
                    && !matches!(e, Error::Unauthorized | Error::SongUnavailable)
                    && !abandoned.load(Ordering::Acquire) =>
            {
                log::info!("{want:?} unavailable for {id} ({e}); trying fallback");
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| Error::Engine("no supported stream rendition".into())))
}

/// Retry only a rejected cached URL, once, with a new catalog and playlist lookup.
/// Keep the same transport stamp throughout so a newer play or seek always wins.
fn open_with_refresh<T>(
    id: &str,
    renditions: Renditions,
    replay: Option<Resolver>,
    superseded: impl Fn() -> bool,
    lookup: impl FnOnce(&Resolver, &str, PlaybackPref, &AtomicBool) -> Result<StreamTrack>
    + Send
    + 'static,
    mut open: impl FnMut(Renditions) -> Option<lyra_stream::Result<T>>,
) -> Option<Result<T>> {
    let desired = renditions.desired;
    let (resolver, error) = match (replay, open(renditions)?) {
        (Some(resolver), Err(e)) if e.is_url_rejected() => (resolver, e),
        (_, result) => return Some(result.map_err(stream_err)),
    };
    log::debug!("refreshing rejected cached track {id} ({error})");
    let key = (id.to_owned(), desired);
    if let Ok(mut cache) = resolver.recent() {
        cache.remove(&key);
    } else {
        return Some(Err(Error::Unauthorized));
    }
    if superseded() {
        return None;
    }
    let refreshed = off_thread("lyra-resolve", None, &superseded, move |abandoned| {
        let track = lookup(&resolver, &key.0, desired, abandoned)?;
        drop(resolver.recent()?);
        Ok((resolver, key, track))
    })?;
    let (resolver, key, track) = match refreshed.map_err(Error::Engine).and_then(|r| r) {
        Ok(out) => out,
        Err(e) => return Some(Err(e)),
    };
    if superseded() {
        return None;
    }
    let resolved_want = track_want(&track, desired);
    let fresh = Renditions::new(desired, resolved_want, track.clone());
    let result = open(fresh)?.map_err(stream_err);
    if result.is_ok()
        && let Ok(mut cache) = resolver.recent()
    {
        cache.insert(key, &track, SystemTime::now());
    }
    Some(result)
}

fn discover_account(slot: &Mutex<Option<Arc<Account>>>) -> Option<Arc<Account>> {
    let mut slot = lock(slot);
    if slot.is_none()
        && let Some(paths) = Paths::discover()
    {
        let account = Account::new(paths);
        account.restore();
        *slot = Some(account);
    }
    slot.clone()
}

fn installed(account: Option<Arc<Account>>) -> Result<Arc<Account>> {
    account.ok_or_else(|| {
        Error::Engine("Lyra's FairPlay files are not installed; reinstall Lyra".into())
    })
}

/// FairPlay, waiting for a saved session that is still starting. None once `cancelled`.
fn wait_fairplay(account: &Account, cancelled: impl Fn() -> bool) -> Result<Option<Arc<FairPlay>>> {
    let started = Instant::now();
    loop {
        if let Some(fairplay) = account.fairplay() {
            return Ok(Some(fairplay));
        }
        if cancelled() {
            return Ok(None);
        }
        let status = account.status();
        if !status.restoring || started.elapsed() > RESTORE_WAIT {
            return Err(Error::Unauthorized);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Developer token, media-user token and two-letter storefront for catalog calls.
fn tokens(
    creds: Credentials,
    account: &Mutex<Option<Arc<Account>>>,
) -> Result<(String, String, String)> {
    let mut media_user_token = creds.media_user_token;
    if media_user_token.is_empty() {
        media_user_token = installed(discover_account(account))?
            .account()
            .map(|a| a.media_user_token)
            .map_err(|_| Error::Unauthorized)?;
    }
    if creds.developer_token.is_empty() {
        return Err(Error::Unauthorized);
    }
    let storefront = if creds.storefront.is_empty() {
        "us".to_owned()
    } else {
        creds.storefront
    };
    Ok((creds.developer_token, media_user_token, storefront))
}

/// Runs `job` on its own thread and waits for it until `superseded()`. A superseded wait
/// returns None at once instead of joining: the worker sees `abandoned` set, finishes the
/// network or native call it is in, and drops its result when it returns. Err if the
/// thread could not start or panicked.
fn off_thread<T: Send + 'static>(
    name: &str,
    stack_size: Option<usize>,
    superseded: impl Fn() -> bool,
    job: impl FnOnce(&Arc<AtomicBool>) -> T + Send + 'static,
) -> Option<std::result::Result<T, String>> {
    let (tx, rx) = mpsc::sync_channel(1);
    let abandoned = Arc::new(AtomicBool::new(false));
    let flag = abandoned.clone();
    let mut builder = thread::Builder::new().name(name.into());
    if let Some(size) = stack_size {
        builder = builder.stack_size(size);
    }
    if let Err(e) = builder.spawn(move || {
        let _ = tx.send(job(&flag));
    }) {
        return Some(Err(format!("{name}: {e}")));
    }
    loop {
        match rx.recv_timeout(POLL) {
            Ok(out) => return Some(Ok(out)),
            Err(RecvTimeoutError::Disconnected) => return Some(Err(format!("{name} panicked"))),
            Err(RecvTimeoutError::Timeout) if superseded() => {
                abandoned.store(true, Ordering::Release);
                return None;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn track_quality(track: &StreamTrack) -> StreamQuality {
    let Some(f) = track.format() else {
        return StreamQuality::default();
    };
    StreamQuality {
        codec: f.codec.as_str().into(),
        sample_rate: f.sample_rate,
        bit_depth: f.bits.map(u32::from),
        bitrate_kbps: f.bitrate_kbps,
        channels: None,
        spatial: false,
    }
}

fn stream_quality(
    track: &StreamTrack,
    stream: &AudioStream<Decryptor>,
    layout: ChannelLayout,
) -> StreamQuality {
    let codec = stream.codec();
    StreamQuality {
        codec: codec.as_str().into(),
        sample_rate: Some(stream.init().sample_rate),
        bit_depth: match codec {
            Codec::Alac => Some(u32::from(stream.init().bits)),
            Codec::Aac | Codec::Atmos => None,
        },
        bitrate_kbps: track
            .format()
            .and_then(|format| format.bitrate_kbps)
            .or_else(|| {
                (codec == Codec::Atmos)
                    .then(|| lyra_stream::fmp4::ec3_bitrate_kbps(&stream.init().codec_config))
                    .flatten()
            }),
        channels: Some(match codec {
            Codec::Atmos => layout.channels(),
            Codec::Alac | Codec::Aac => 2,
        }),
        spatial: codec == Codec::Atmos && layout.is_binaural(),
    }
}

fn want_for(quality: QualityPref) -> Want {
    match quality {
        QualityPref::High => Want::Aac,
        QualityPref::Lossless => Want::Alac { hi_res: false },
        QualityPref::HiResLossless => Want::Alac { hi_res: true },
    }
}

/// Ordered rendition preference list for `pref`, from most preferred to AAC fallback.
pub(crate) fn wants_for(pref: PlaybackPref) -> Vec<Want> {
    let stereo = want_for(pref.quality);
    let mut wants = Vec::with_capacity(3);
    if pref.dolby_atmos {
        wants.push(Want::Atmos);
    }
    wants.push(stereo);
    if stereo != Want::Aac {
        wants.push(Want::Aac);
    }
    wants
}

/// Concrete [`Want`] represented by an already-resolved track under `pref`.
pub(crate) fn track_want(track: &StreamTrack, pref: PlaybackPref) -> Want {
    match track.codec() {
        Some(Codec::Atmos) => Want::Atmos,
        Some(Codec::Alac) => Want::Alac {
            hi_res: matches!(pref.quality, QualityPref::HiResLossless),
        },
        Some(Codec::Aac) => Want::Aac,
        None => want_for(pref.quality),
    }
}

fn stream_err(e: lyra_stream::Error) -> Error {
    match e {
        lyra_stream::Error::Status(401 | 403) => Error::Unauthorized,
        lyra_stream::Error::DownloadKey => Error::DownloadKey,
        lyra_stream::Error::SongUnavailable(_) => Error::SongUnavailable,
        lyra_stream::Error::Unavailable(m) => Error::Engine(m),
        e => Error::Engine(e.to_string()),
    }
}

fn library_open_error(e: lyra_audio::Error) -> lyra_stream::Error {
    match e {
        lyra_audio::Error::Io(e) => match e.downcast::<lyra_stream::Error>() {
            Ok(error) => error,
            Err(e) => lyra_stream::Error::Io(e),
        },
        e => lyra_stream::Error::Unavailable(e.to_string()),
    }
}

fn audio_err(e: lyra_audio::Error) -> Error {
    Error::Engine(e.to_string())
}

/// Playback needs FairPlay keys even for AAC, so a library session alone cannot start a
/// stream. Say what to do instead of the generic "not signed in" error.
fn playback_open_error(e: Error) -> Error {
    match e {
        Error::Unauthorized => {
            Error::Other("Sign in with your Apple ID in Settings to play music.".into())
        }
        e => e,
    }
}

/// Same slider law as the app's other platforms: linear 0–100 in, PipeWire's cubic curve applied by lyra-audio.
fn volume_of(volume: u8) -> f32 {
    f32::from(volume.min(100)) / 100.0
}

fn equalizer_of(eq: &EqualizerSettings) -> Option<Equalizer> {
    eq.enabled.then_some(Equalizer {
        preamp_db: eq.preamp,
        bands_db: eq.bands,
    })
}

/// The sinks that can play. The active one is the chosen sink, or the system default when
/// none is chosen or the chosen one is unplugged or gone (playback falls back the same way).
fn map_output_devices(
    devices: Vec<lyra_audio::OutputDevice>,
    chosen: Option<&str>,
) -> Vec<AudioOutputDevice> {
    let playing_on = chosen
        .filter(|c| target_playable(c, Some(&devices)))
        .map(str::to_owned)
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.is_default && d.available)
                .map(|d| d.node_name.clone())
        });
    devices
        .into_iter()
        .filter(|d| d.available)
        .map(|d| AudioOutputDevice {
            active: playing_on.as_deref() == Some(d.node_name.as_str()),
            kind: output_kind(d.kind),
            system_default: d.is_default,
            id: d.node_name,
            name: d.description,
            detail: String::new(),
        })
        .collect()
}

fn output_kind(kind: lyra_audio::DeviceKind) -> OutputKind {
    match kind {
        lyra_audio::DeviceKind::Speaker => OutputKind::Speaker,
        lyra_audio::DeviceKind::Headphones => OutputKind::Headphones,
        lyra_audio::DeviceKind::Display => OutputKind::Display,
        lyra_audio::DeviceKind::Usb => OutputKind::Usb,
        lyra_audio::DeviceKind::Bluetooth => OutputKind::Bluetooth,
    }
}

/// A single snapshot works even if the chosen sink changes while the stream opens.
/// Dropping the receiver abandons the check. Only the bounded PipeWire query remains
/// on the worker, with no player state and no blocking send.
struct DeviceCheck(mpsc::Receiver<CheckedDevices>);

struct CheckedDevices(Option<Vec<lyra_audio::OutputDevice>>);

impl DeviceCheck {
    fn start(
        selected: bool,
        query: impl FnOnce() -> Option<Vec<lyra_audio::OutputDevice>> + Send + 'static,
    ) -> Option<Self> {
        selected.then(|| Self::spawn(query))
    }

    fn spawn(
        query: impl FnOnce() -> Option<Vec<lyra_audio::OutputDevice>> + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        if let Err(e) = thread::Builder::new()
            .name("lyra-output-check".into())
            .spawn(move || {
                let _ = tx.send(CheckedDevices(query()));
            })
        {
            log::warn!("could not check audio outputs: {e}");
        }
        Self(rx)
    }

    fn wait(self, superseded: impl Fn() -> bool) -> CheckedDevices {
        while !superseded() {
            match self.0.recv_timeout(POLL) {
                Ok(devices) => return devices,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        CheckedDevices(None)
    }
}

impl CheckedDevices {
    fn active_sink(&self, target: Option<&str>) -> Option<&lyra_audio::OutputDevice> {
        let devices = self.0.as_deref()?;
        target
            .and_then(|t| devices.iter().find(|d| d.node_name == t && d.available))
            .or_else(|| devices.iter().find(|d| d.is_default && d.available))
    }

    fn atmos_layout(&self, target: Option<&str>, spatial: SpatialMode) -> ChannelLayout {
        match self.active_sink(target) {
            Some(sink) => ChannelLayout::from_sink(sink.channels, sink.kind, spatial),
            None if spatial == SpatialMode::On => ChannelLayout::Binaural,
            None => ChannelLayout::Stereo,
        }
    }

    fn apply(&self, output: &mut Output) {
        if let Some(target) = &output.target
            && !target_playable(target, self.0.as_deref())
        {
            log::warn!("audio output {target} is not connected; playing on the system default");
            output.target = None;
        }
        if let Some(sink) = self.active_sink(output.target.as_deref()) {
            output.surround_rear_51 = sink.surround_rear_51;
        }
    }
}

/// Whether a stream sent to `target` can play: it exists and something is plugged into it.
/// Unknown (PipeWire did not answer) counts as playable.
fn target_playable(target: &str, devices: Option<&[lyra_audio::OutputDevice]>) -> bool {
    devices.is_none_or(|devices| devices.iter().any(|d| d.node_name == target && d.available))
}

impl NativePlayback {
    /// `play` with the catalog lookup injected. `resolve` runs on its own thread; a newer
    /// play, stop or sign-out abandons it (a seek only moves the start).
    fn play_resolving(
        &self,
        track: &Track,
        pref: PlaybackPref,
        start_ms: u64,
        lookup: impl Fn(&Resolver, &str, Want, &AtomicBool) -> Result<StreamTrack> + Send + 'static,
    ) -> Result<StreamQuality> {
        let stamp = {
            let mut state = lock(&self.state);
            let stamp = OpenStamp {
                track: self.track_gen.fetch_add(1, Ordering::AcqRel) + 1,
                seek: self.seek_gen.fetch_add(1, Ordering::AcqRel) + 1,
            };
            let old = std::mem::replace(
                &mut *state,
                PlaybackState::Resolving {
                    status: PlayerStatus {
                        state: PlayerState::Loading,
                        position: Duration::from_millis(start_ms),
                        duration: Duration::from_millis(track.duration_ms),
                        disconnected_output: None,
                        quality: None,
                    },
                },
            );
            self.retire(old);
            stamp
        };
        let id = track.id.clone();
        let resolver = self.resolver();
        let resolved = off_thread(
            "lyra-resolve",
            None,
            || self.track_gen.load(Ordering::Acquire) != stamp.track,
            move |abandoned| {
                let (track, cached) = resolver.resolve(&id, pref, || {
                    lookup_with_fallback(&id, pref, abandoned, |want| {
                        lookup(&resolver, &id, want, abandoned)
                    })
                })?;
                let want = track_want(&track, pref);
                Ok((want, track, cached.then_some(resolver)))
            },
        );
        let (want, resolved, replay) =
            match resolved.map(|r| r.map_err(Error::Engine).and_then(|r| r)) {
                None => return Ok(StreamQuality::default()),
                Some(Ok(resolved)) => resolved,
                Some(Err(e)) => {
                    let mut state = lock(&self.state);
                    if self.track_gen.load(Ordering::Acquire) == stamp.track {
                        *state = PlaybackState::Idle;
                    }
                    return Err(e);
                }
            };
        let mut resolved = resolved;
        if resolved.is_library_file() {
            // Only the library says how long its files are.
            resolved.song.duration_ms = track.duration_ms;
        }
        let renditions = Renditions::new(pref, want, resolved);
        self.open(
            &track.id,
            renditions,
            Duration::from_millis(start_ms),
            stamp,
            replay,
        )
    }

    /// `prefetch` with the catalog lookup injected.
    #[cfg(test)]
    fn prefetch_with(
        &self,
        upcoming: &[Track],
        pref: PlaybackPref,
        resolve: impl Fn(&str, PlaybackPref) -> Result<StreamTrack> + Send + 'static,
    ) -> Result<()> {
        let claim = self.claim_prefetch();
        self.spawn_prefetch(claim, upcoming, pref, resolve)
    }

    /// Supersedes every earlier prefetch: only the newest one stores its tracks.
    fn claim_prefetch(&self) -> u64 {
        let mut cache = lock(&self.resolved);
        cache.generation += 1;
        cache.generation
    }

    /// Resolves `upcoming` on its own thread and replaces the prefetched tracks with them,
    /// unless prefetch `claim` was superseded meanwhile.
    fn spawn_prefetch(
        &self,
        claim: u64,
        upcoming: &[Track],
        pref: PlaybackPref,
        resolve: impl Fn(&str, PlaybackPref) -> Result<StreamTrack> + Send + 'static,
    ) -> Result<()> {
        let ids: Vec<String> = upcoming
            .iter()
            .filter(|t| !t.id.is_empty() && !t.is_music_video)
            .take(PREFETCH_TRACKS)
            .map(|t| t.id.clone())
            .collect();
        {
            let mut cache = lock(&self.resolved);
            if cache.generation != claim {
                return Ok(());
            }
            cache.next = ids.first().cloned();
            cache
                .tracks
                .retain(|(id, quality), _| *quality == pref && ids.contains(id));
            if cache
                .head
                .as_ref()
                .is_some_and(|h| cache.next.as_ref() != Some(&h.id) || h.desired != pref)
            {
                cache.head = None;
            }
            if ids
                .iter()
                .all(|id| cache.tracks.contains_key(&(id.clone(), pref)))
            {
                return Ok(());
            }
        }
        let resolved = self.resolved.clone();
        thread::Builder::new()
            .name("lyra-prefetch".into())
            .spawn(move || {
                for id in ids {
                    let key = (id.clone(), pref);
                    {
                        let cache = lock(&resolved);
                        if cache.generation != claim {
                            return;
                        }
                        if cache.tracks.contains_key(&key) {
                            continue;
                        }
                    }
                    match resolve(&id, pref) {
                        Ok(t) => {
                            // A skip can consume this result while later lookups are
                            // still on the network. Never put consumed tracks back.
                            let mut cache = lock(&resolved);
                            if cache.generation != claim {
                                return;
                            }
                            cache.tracks.insert(key, t);
                        }
                        Err(e) => log::debug!("prefetch {id}: {e}"),
                    }
                }
            })
            .map_err(|e| Error::Engine(e.to_string()))?;
        Ok(())
    }

    /// Invalidate both caches and all lookups started under the previous credentials.
    fn forget_resolved(&self) {
        let mut recent = lock(&self.recent);
        recent.clear();
        let mut cache = lock(&self.resolved);
        cache.generation += 1;
        cache.tracks.clear();
        cache.next = None;
        cache.head = None;
    }
}

impl Playback for NativePlayback {
    fn play(&self, track: &Track, pref: PlaybackPref, start_ms: u64) -> Result<StreamQuality> {
        self.play_resolving(track, pref, start_ms, Resolver::lookup)
    }

    fn pause(&self) -> Result<()> {
        lock(&self.state).pause();
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        lock(&self.state).resume();
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        let mut state = lock(&self.state);
        self.seek_gen.fetch_add(1, Ordering::AcqRel);
        self.track_gen.fetch_add(1, Ordering::AcqRel);
        let old = std::mem::replace(&mut *state, PlaybackState::Idle);
        self.retire(old);
        Ok(())
    }

    fn seek(&self, position_ms: u64) -> Result<()> {
        let at = Duration::from_millis(position_ms);
        let mut state = lock(&self.state);
        state.signal_stop();
        let seek = self.seek_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let PlaybackState::Resolving { status } = &mut *state {
            // `play` opens here once the track is resolved.
            status.position = at;
            return Ok(());
        }
        self.reopen(state, at, seek)
    }

    fn set_volume(&self, volume: u8) -> Result<()> {
        let volume = volume_of(volume);
        let state = lock(&self.state);
        lock(&self.settings).volume = volume;
        if let PlaybackState::Active(current) = &*state {
            current.player.set_volume(volume);
        }
        Ok(())
    }

    fn status(&self) -> Result<PlayerStatus> {
        let state = lock(&self.state);
        if let PlaybackState::Active(current) = &*state
            && lock(&current.live).track.is_downloaded()
            && let AudioState::Failed(message) = current.player.state()
            && message.contains(lyra_core::downloads::KEY_MESSAGE)
        {
            return Err(Error::DownloadKey);
        }
        Ok(state.status())
    }

    fn prefetch(&self, upcoming: &[Track], pref: PlaybackPref) -> Result<()> {
        // Claim before reading the tokens, so changing them later supersedes this prefetch.
        let claim = self.claim_prefetch();
        let Ok((dev, mut_, storefront)) = self.tokens() else {
            return Ok(());
        };
        let agent = self.agent.clone();
        let fairplay = self.account_opt().and_then(|a| a.fairplay());
        self.spawn_prefetch(claim, upcoming, pref, move |id, pref| {
            if let Some(track) = downloads::pinned_track(id)? {
                return Ok(track);
            }
            let never = AtomicBool::new(false);
            lookup_with_fallback(id, pref, &never, |want| {
                StreamTrack::resolve_with_device_hls(
                    &agent,
                    &dev,
                    &mut_,
                    &storefront,
                    id,
                    want,
                    |song_id| fairplay.as_ref().and_then(|fp| fp.hls_url(song_id)),
                )
                .map_err(stream_err)
            })
        })
    }

    fn lossless_status(&self) -> Result<LosslessStatus> {
        Ok(match self.account_opt() {
            Some(account) => account.status(),
            None => LosslessStatus {
                detail: "Lyra's FairPlay files are not installed".into(),
                ..LosslessStatus::default()
            },
        })
    }

    fn drm_sign_in(&self, apple_id: &str, password: &str) -> Result<DrmAuthStep> {
        // Apple's native sign-in has not been exercised alongside live decryption.
        self.stop()?;
        // Tracks resolved for another account must not play after this one signs in.
        self.forget_resolved();
        Ok(self.account()?.sign_in(apple_id, password))
    }

    fn drm_submit_code(&self, code: &str) -> Result<DrmAuthStep> {
        Ok(self.account()?.submit_code(code))
    }

    fn drm_resend_code(&self) -> Result<DrmAuthStep> {
        Ok(self.account()?.resend_code())
    }

    fn drm_cancel_sign_in(&self) -> Result<()> {
        self.account()?.cancel_sign_in();
        Ok(())
    }

    fn drm_sign_out(&self) -> Result<()> {
        self.stop()?;
        self.forget_resolved();
        let signed_out = self.account()?.sign_out();
        // Also cancel anything played or prefetched while the account was signing out.
        self.stop()?;
        self.forget_resolved();
        signed_out
    }

    fn drm_account(&self) -> Result<DrmAccount> {
        self.account()?.account()
    }

    fn set_credentials(&self, creds: &Credentials) -> Result<()> {
        let mut current = lock(&self.creds);
        if *current == *creds {
            return Ok(());
        }
        *current = creds.clone();
        // Tracks resolved with other tokens or for another storefront must not come back.
        self.forget_resolved();
        Ok(())
    }

    fn output_devices(&self) -> Result<Vec<AudioOutputDevice>> {
        let chosen = lock(&self.settings).device.clone();
        let devices = lyra_audio::output_devices().map_err(audio_err)?;
        Ok(map_output_devices(devices, chosen.as_deref()))
    }

    fn set_output_device(&self, device_id: &str) -> Result<()> {
        let device = (!device_id.is_empty()).then(|| device_id.to_owned());
        let state = lock(&self.state);
        {
            let mut settings = lock(&self.settings);
            if settings.device == device {
                return Ok(());
            }
            settings.device = device;
        }
        // Pending opens read the latest target before starting the player.
        // An active stream keeps its target and needs to move.
        let PlaybackState::Active(c) = &*state else {
            return Ok(());
        };
        if c.player.is_stopped() || c.player.state() == AudioState::Finished {
            return Ok(());
        }
        let at = c.position();
        c.stop();
        let seek = self.seek_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.reopen(state, at, seek)
    }

    fn set_equalizer(&self, eq: &EqualizerSettings) -> Result<()> {
        let equalizer = equalizer_of(eq);
        let state = lock(&self.state);
        lock(&self.settings).equalizer = equalizer;
        if let PlaybackState::Active(current) = &*state {
            current.player.set_equalizer(equalizer);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_during_catalog_resolution_is_carried_to_stream_open() {
        let playback = Arc::new(NativePlayback::with_account(None));
        let p = playback.clone();
        // Opening past the end exercises the handoff without FairPlay or PipeWire.
        let result = playback.play_resolving(
            &song(),
            QualityPref::High.into(),
            130_000,
            move |_, _, _, _| {
                assert_eq!(p.status().unwrap().state, PlayerState::Loading);
                p.pause().unwrap();
                assert_eq!(p.status().unwrap().state, PlayerState::Paused);
                p.resume().unwrap();
                assert_eq!(p.status().unwrap().state, PlayerState::Loading);
                p.pause().unwrap();
                Ok(resolved_track())
            },
        );
        assert!(result.is_ok());
        assert!(matches!(&*lock(&playback.state), PlaybackState::Ended(o) if o.paused));
        let status = playback.status().unwrap();
        assert_eq!(status.state, PlayerState::Paused);
        assert_eq!(status.position, Duration::from_secs(120));
    }

    #[test]
    fn upload_stays_loading_until_its_head_arrives() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/upload", listener.local_addr().unwrap());
        let mut playback = NativePlayback::with_account(None);
        playback.agent = lyra_stream::Agent::new_with_defaults();
        let playback = Arc::new(playback);
        let player = playback.clone();
        let worker = thread::spawn(move || {
            let upload = Track {
                id: "i.upload".into(),
                ..song()
            };
            player.play_resolving(&upload, QualityPref::High.into(), 0, move |_, id, _, _| {
                let mut track = resolved_track();
                track.song.id = id.to_owned();
                track.variant = lyra_stream::stream::Selected::File { url: url.clone() };
                track.media = None;
                Ok(track)
            })
        });
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < PROMPT =>
                {
                    thread::sleep(POLL)
                }
                Err(e) => panic!("missing upload request: {e}"),
            }
        };
        socket.set_read_timeout(Some(PROMPT)).unwrap();
        let mut lines = BufReader::new(&socket).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "GET /upload HTTP/1.1");
        assert_eq!(playback.status().unwrap().state, PlayerState::Loading);
        // Finish without needing a real audio output.
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        assert!(worker.join().unwrap().is_err());
        assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
    }

    #[test]
    fn catalog_failure_clears_the_loading_state() {
        let playback = NativePlayback::with_account(None);
        let result = playback.play_resolving(
            &Track::default(),
            QualityPref::High.into(),
            0,
            |_, _, _, _| Err(Error::Engine("catalog failed".into())),
        );
        assert!(result.is_err());
        assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
    }

    #[test]
    fn unauthorized_lossless_does_not_retry_as_aac() {
        let playback = NativePlayback::with_account(None);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        let result = playback.play_resolving(
            &song(),
            QualityPref::HiResLossless.into(),
            130_000,
            move |_, _, want, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                assert_eq!(want, Want::Alac { hi_res: true });
                Err(Error::Unauthorized)
            },
        );
        assert!(matches!(result, Err(Error::Unauthorized)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn missing_catalog_song_does_not_retry_as_aac() {
        let playback = NativePlayback::with_account(None);
        let result =
            playback.play_resolving(&song(), QualityPref::Lossless.into(), 0, |_, _, want, _| {
                assert_ne!(want, Want::Aac);
                Err(stream_err(lyra_stream::Error::SongUnavailable(
                    "removed".into(),
                )))
            });
        assert!(matches!(result, Err(Error::SongUnavailable)));
    }

    #[test]
    fn unavailable_lossless_still_retries_as_aac() {
        let playback = NativePlayback::with_account(None);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        let result = playback.play_resolving(
            &song(),
            QualityPref::HiResLossless.into(),
            130_000,
            move |_, _, want, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                match want {
                    Want::Aac => Ok(resolved_track()),
                    _ => Err(Error::Engine("no lossless version".into())),
                }
            },
        );
        assert!(result.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn atmos_falls_back_through_preferred_stereo_quality_then_aac() {
        let playback = NativePlayback::with_account(None);
        let tried = Arc::new(Mutex::new(Vec::new()));
        let seen = tried.clone();
        let pref = PlaybackPref::new(QualityPref::HiResLossless, true);
        let result = playback.play_resolving(&song(), pref, 130_000, move |_, _, want, _| {
            lock(&seen).push(want);
            match want {
                Want::Aac => Ok(resolved_track()),
                _ => Err(Error::Engine("missing".into())),
            }
        });
        assert!(result.is_ok());
        assert_eq!(
            *lock(&tried),
            vec![Want::Atmos, Want::Alac { hi_res: true }, Want::Aac]
        );
    }

    #[test]
    fn atmos_falls_back_directly_to_aac_when_stereo_quality_is_high() {
        let playback = NativePlayback::with_account(None);
        let tried = Arc::new(Mutex::new(Vec::new()));
        let seen = tried.clone();
        let pref = PlaybackPref::new(QualityPref::High, true);
        let result = playback.play_resolving(&song(), pref, 130_000, move |_, _, want, _| {
            lock(&seen).push(want);
            match want {
                Want::Aac => Ok(resolved_track()),
                _ => Err(Error::Engine("no atmos".into())),
            }
        });
        assert!(result.is_ok());
        assert_eq!(*lock(&tried), vec![Want::Atmos, Want::Aac]);
    }

    #[test]
    fn unauthorized_or_missing_atmos_does_not_retry() {
        for err in [
            Error::Unauthorized,
            stream_err(lyra_stream::Error::SongUnavailable("removed".into())),
        ] {
            let playback = NativePlayback::with_account(None);
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = calls.clone();
            let pref = PlaybackPref::new(QualityPref::Lossless, true);
            let err_is_auth = matches!(err, Error::Unauthorized);
            let result = playback.play_resolving(&song(), pref, 130_000, move |_, _, want, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                assert_eq!(want, Want::Atmos);
                if err_is_auth {
                    Err(Error::Unauthorized)
                } else {
                    Err(Error::SongUnavailable)
                }
            });
            if err_is_auth {
                assert!(matches!(result, Err(Error::Unauthorized)));
            } else {
                assert!(matches!(result, Err(Error::SongUnavailable)));
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }

    fn signed_out_playback() -> (NativePlayback, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "lyra-player-test-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let account = Account::new(Paths {
            library: dir.join("libhybris-core.so"),
            linker_dir: dir.clone(),
            lib64_dir: dir.clone(),
            base_dir: dir.clone(),
        });
        let playback = NativePlayback::with_account(Some(account));
        (playback, dir)
    }

    #[test]
    fn signed_out_account_points_to_apple_id_sign_in() {
        let (playback, dir) = signed_out_playback();
        let result = playback.play_resolving(&song(), QualityPref::High.into(), 0, |_, _, _, _| {
            Ok(resolved_track())
        });
        let _ = std::fs::remove_dir_all(&dir);
        match result {
            Err(Error::Other(msg)) => {
                assert!(msg.contains("Apple ID in Settings"), "{msg}");
            }
            other => panic!("expected a sign-in hint, got {other:?}"),
        }
        assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
    }

    #[test]
    fn quality_pref_maps_to_stream_want() {
        assert_eq!(want_for(QualityPref::High), Want::Aac);
        assert_eq!(
            want_for(QualityPref::Lossless),
            Want::Alac { hi_res: false }
        );
        assert_eq!(
            want_for(QualityPref::HiResLossless),
            Want::Alac { hi_res: true }
        );
        assert_eq!(wants_for(QualityPref::High.into()), vec![Want::Aac]);
        assert_eq!(
            wants_for(QualityPref::Lossless.into()),
            vec![Want::Alac { hi_res: false }, Want::Aac]
        );
        assert_eq!(
            wants_for(QualityPref::HiResLossless.into()),
            vec![Want::Alac { hi_res: true }, Want::Aac]
        );
        assert_eq!(
            wants_for(PlaybackPref::new(QualityPref::High, true)),
            vec![Want::Atmos, Want::Aac]
        );
        assert_eq!(
            wants_for(PlaybackPref::new(QualityPref::Lossless, true)),
            vec![Want::Atmos, Want::Alac { hi_res: false }, Want::Aac]
        );
        assert_eq!(
            wants_for(PlaybackPref::new(QualityPref::HiResLossless, true)),
            vec![Want::Atmos, Want::Alac { hi_res: true }, Want::Aac]
        );
    }

    #[test]
    fn volume_and_equalizer_conversion() {
        assert_eq!(volume_of(0), 0.0);
        assert_eq!(volume_of(50), 0.5);
        assert_eq!(volume_of(100), 1.0);
        assert_eq!(volume_of(200), 1.0);

        let off = EqualizerSettings {
            enabled: false,
            preamp: 3.0,
            bands: [2.0; 10],
            ..EqualizerSettings::default()
        };
        assert_eq!(equalizer_of(&off), None);
        let on = EqualizerSettings {
            enabled: true,
            ..off
        };
        assert_eq!(
            equalizer_of(&on),
            Some(Equalizer {
                preamp_db: 3.0,
                bands_db: [2.0; 10],
            })
        );
    }

    #[test]
    fn stream_auth_errors_map_to_unauthorized() {
        assert!(matches!(
            stream_err(lyra_stream::Error::Status(401)),
            Error::Unauthorized
        ));
        assert!(matches!(
            stream_err(lyra_stream::Error::Status(403)),
            Error::Unauthorized
        ));
        assert!(matches!(
            stream_err(lyra_stream::Error::Status(500)),
            Error::Engine(_)
        ));
        assert!(matches!(
            stream_err(lyra_stream::Error::Unavailable("none".into())),
            Error::Engine(_)
        ));
    }

    fn resolved_track() -> StreamTrack {
        StreamTrack {
            song: lyra_stream::catalog::Song {
                id: "1".into(),
                name: "Song".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                duration_ms: 120_000,
                audio_traits: vec!["lossless".into()],
                enhanced_hls: None,
            },
            variant: lyra_stream::stream::Selected::Alac(lyra_stream::hls::AlacVariant {
                url: String::new(),
                rate: 96_000,
                bits: 24,
            }),
            media: Some(lyra_stream::hls::CbcsMedia {
                file_url: String::new(),
                init_range: None,
                ranges: Vec::new(),
                durations: Vec::new(),
                key_uris: Vec::new(),
            }),
            aac: None,
        }
    }

    #[test]
    fn opening_state_reports_loading_and_tracks_pause() {
        let track = resolved_track();
        let mut state = PlaybackState::Opening(Opening {
            id: "1".into(),
            renditions: Renditions::new(
                QualityPref::HiResLossless.into(),
                Want::Alac { hi_res: true },
                track,
            ),
            offset: Duration::from_secs(42),
            quality: StreamQuality {
                codec: "alac".into(),
                sample_rate: Some(96_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            },
            duration: Duration::from_secs(120),
            paused: false,
        });
        let st = state.status();
        assert_eq!(st.state, PlayerState::Loading);
        assert_eq!(st.position, Duration::from_secs(42));
        assert_eq!(st.duration, Duration::from_secs(120));
        assert_eq!(st.quality.as_ref().unwrap().sample_rate, Some(96_000));

        state.pause();
        assert!(matches!(&state, PlaybackState::Opening(o) if o.paused));
        state.resume();
        assert!(matches!(&state, PlaybackState::Opening(o) if !o.paused));
    }

    #[test]
    fn previous_and_repeat_reuse_both_prefetched_and_fresh_tracks() {
        let playback = NativePlayback::with_account(None);
        let tracks = queue(&["a", "b"]);
        let high = PlaybackPref::from(QualityPref::High);
        lock(&playback.resolved)
            .tracks
            .insert(("a".into(), high), resolved_track());
        // Open past the end to exercise the real resolve path without a device or account.
        playback.play(&tracks[0], high, 130_000).unwrap();
        assert!(cached(&playback).is_empty());
        playback
            .play_resolving(&tracks[1], high, 130_000, |_, _, _, _| Ok(resolved_track()))
            .unwrap();
        playback
            .prefetch_with(&[], high, |_, _| unreachable!())
            .unwrap();
        for i in [0, 0, 1] {
            playback
                .play_resolving(&tracks[i], high, 130_000, |_, _, _, _| {
                    panic!("unexpected lookup")
                })
                .unwrap();
        }
        let resolver = playback.resolver();
        let (_, cached) = resolver
            .resolve("a", QualityPref::HiResLossless.into(), || {
                Ok(resolved_track())
            })
            .unwrap();
        assert!(!cached, "another quality needs its own lookup");
    }

    #[test]
    fn recent_tracks_expire_before_the_first_url_and_never_extend_the_fallback_ttl() {
        let mut recent = Recent::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let key = ("a".to_owned(), PlaybackPref::from(QualityPref::High));
        let mut track = resolved_track();
        recent.insert(key.clone(), &track, now);
        let at = |seconds| now + Duration::from_secs(seconds);
        assert!(recent.get(&key, at(299)).is_some());
        assert!(recent.get(&key, at(300)).is_none());
        track.song.enhanced_hls = Some("https://cdn.test/master?Expires=3000".into());
        track.media.as_mut().unwrap().file_url =
            "https://cdn.test/media?hdnea=exp=2000~hmac=hash".into();
        track.aac = Some(lyra_stream::hls::AacVariant {
            url: "https://cdn.test/alternate?exp=1500".into(),
            bitrate_kbps: 256,
        });
        recent.insert(key.clone(), &track, now);
        assert!(recent.get(&key, at(379)).is_some());
        assert!(recent.get(&key, at(380)).is_none());
        recent.insert(key.clone(), &track, at(400));
        assert!(recent.get(&key, at(400)).is_none());
    }

    #[test]
    fn recent_tracks_evict_the_least_recently_used_and_skip_pins() {
        let mut recent = Recent::default();
        let now = SystemTime::now();
        let key = |i: usize| (i.to_string(), PlaybackPref::from(QualityPref::High));
        let mut track = resolved_track();
        for i in 0..8 {
            recent.insert(key(i), &track, now);
        }
        assert!(recent.get(&key(0), now).is_some());
        recent.insert(key(8), &track, now);
        assert!(recent.get(&key(0), now).is_some());
        assert!(recent.get(&key(1), now).is_none());
        track.media.as_mut().unwrap().file_url = "file:///pinned".into();
        recent.insert(key(9), &track, now);
        assert!(recent.get(&key(9), now).is_none());
    }

    #[test]
    fn sign_out_and_token_changes_invalidate_recent_and_in_flight_tracks() {
        let (playback, dir) = signed_out_playback();
        let high = PlaybackPref::from(QualityPref::High);
        let seed = || {
            let resolver = playback.resolver();
            let (_, cached) = resolver
                .resolve("a", high, || Ok(resolved_track()))
                .unwrap();
            assert!(!cached);
            resolver
        };
        let old = seed();
        playback.drm_sign_out().unwrap();
        assert!(old.recent().is_err());
        let old = seed();
        let result = old.resolve("b", high, || {
            playback.set_credentials(&Credentials {
                developer_token: "new".into(),
                ..Credentials::default()
            })?;
            Ok(resolved_track())
        });
        assert!(matches!(result, Err(Error::Unauthorized)));
        let new = seed();
        assert!(!new.resolve("b", high, || Ok(resolved_track())).unwrap().1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cached_url_rejections_refresh_once_and_evict_a_failed_retry() {
        for status in [401, 403, 410, 500] {
            let playback = NativePlayback::with_account(None);
            let resolver = playback.resolver();
            let pref = PlaybackPref::from(QualityPref::HiResLossless);
            let want = Want::Alac { hi_res: true };
            let (track, _) = resolver
                .resolve("a", pref, || Ok(resolved_track()))
                .unwrap();
            let mut attempts = 0;
            let result = open_with_refresh(
                "a",
                Renditions::new(pref, want, track),
                Some(resolver),
                || false,
                move |resolver, id, quality, _| {
                    assert_eq!((id, quality), ("a", pref));
                    assert!(
                        resolver
                            .recent()?
                            .get(&(id.into(), quality), SystemTime::now())
                            .is_none()
                    );
                    let mut fresh = resolved_track();
                    fresh.media.as_mut().unwrap().file_url = "https://cdn.test/new".into();
                    Ok(fresh)
                },
                |r| {
                    attempts += 1;
                    if attempts == 1 || status == 410 {
                        Some(Err(lyra_stream::Error::Status(status)))
                    } else {
                        Some(Ok(r.track.media.unwrap().file_url))
                    }
                },
            )
            .unwrap();
            assert_eq!(attempts, if status == 500 { 1 } else { 2 });
            let cached = lock(&playback.recent).get(&("a".into(), pref), SystemTime::now());
            match status {
                410 => assert!(result.is_err() && cached.is_none()),
                500 => assert!(result.is_err() && cached.is_some()),
                _ => {
                    assert_eq!(result.unwrap(), "https://cdn.test/new");
                    assert_eq!(
                        cached.unwrap().media.unwrap().file_url,
                        "https://cdn.test/new"
                    );
                }
            }
        }
    }

    #[test]
    fn seeking_to_the_end_finishes_without_a_stream() {
        let playback = NativePlayback::with_account(None);
        let lossless = PlaybackPref::from(QualityPref::Lossless);
        lock(&playback.resolved)
            .tracks
            .insert(("1".to_owned(), lossless), resolved_track());
        let track = Track {
            id: "1".into(),
            ..Track::default()
        };
        playback.play(&track, lossless, 130_000).unwrap();
        let ended = playback.status().unwrap();
        assert_eq!(ended.position, Duration::from_secs(120));
        assert_eq!(ended.state, PlayerState::Ended);
        playback.pause().unwrap();
        playback.seek(120_000).unwrap();
        assert_eq!(playback.status().unwrap().state, PlayerState::Paused);
        playback.resume().unwrap();
        assert_eq!(playback.status().unwrap().state, PlayerState::Ended);
    }

    /// How long a transport command may take while older work is stuck.
    const PROMPT: Duration = Duration::from_secs(2);

    /// Runs `f` on its own thread; its result if it finishes within [`PROMPT`].
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(PROMPT).ok()
    }

    fn song() -> Track {
        Track {
            id: "1".into(),
            duration_ms: 120_000,
            ..Track::default()
        }
    }

    /// A catalog resolve that hangs until released, as on a lossy network.
    struct SlowResolve {
        started: std::sync::mpsc::Receiver<()>,
        release: std::sync::mpsc::Sender<()>,
        /// Held by the resolve closure: the count drops back to 1 once it is gone.
        alive: Arc<()>,
    }

    impl SlowResolve {
        /// Starts `play_resolving` at `start_ms` on its own thread with a hanging resolve
        /// and waits until the resolve is running.
        fn play(
            playback: &Arc<NativePlayback>,
            start_ms: u64,
        ) -> (
            SlowResolve,
            std::sync::mpsc::Receiver<Result<StreamQuality>>,
        ) {
            let (started_tx, started) = std::sync::mpsc::channel();
            let (release, release_rx) = std::sync::mpsc::channel::<()>();
            let alive = Arc::new(());
            let held = alive.clone();
            let resolve = move |_: &Resolver, _: &str, _: Want, _: &AtomicBool| {
                let _held = &held;
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(resolved_track())
            };
            let (done_tx, done) = std::sync::mpsc::channel();
            let p = playback.clone();
            thread::spawn(move || {
                let _ = done_tx.send(p.play_resolving(
                    &song(),
                    QualityPref::High.into(),
                    start_ms,
                    resolve,
                ));
            });
            started.recv_timeout(PROMPT).expect("resolve started");
            (
                SlowResolve {
                    started,
                    release,
                    alive,
                },
                done,
            )
        }

        /// Lets the resolve finish and waits until its closure has been dropped.
        fn finish(self) {
            let _ = self.release.send(());
            drop(self.started);
            let deadline = Instant::now() + PROMPT;
            while Arc::strong_count(&self.alive) > 1 {
                assert!(
                    Instant::now() < deadline,
                    "the abandoned resolve never exited"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn stop_does_not_wait_for_a_slow_resolve() {
        let playback = Arc::new(NativePlayback::with_account(None));
        let (slow, old_play) = SlowResolve::play(&playback, 0);
        let p = playback.clone();
        let stopped = within(move || p.stop());
        assert!(
            matches!(stopped, Some(Ok(()))),
            "stop waited for the resolve"
        );
        assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
        assert!(
            matches!(old_play.recv_timeout(PROMPT), Ok(Ok(_))),
            "the superseded play kept waiting for its resolve"
        );
        slow.finish();
        // The late resolve result is dropped, not opened.
        assert_eq!(playback.status().unwrap().state, PlayerState::Idle);
    }

    #[test]
    fn newer_play_does_not_wait_for_an_older_resolve() {
        let playback = Arc::new(NativePlayback::with_account(None));
        let (slow, old_play) = SlowResolve::play(&playback, 0);
        let p = playback.clone();
        // Starting past the end finishes without FairPlay or PipeWire.
        let newer = within(move || {
            p.play_resolving(&song(), QualityPref::High.into(), 130_000, |_, _, _, _| {
                Ok(resolved_track())
            })
        });
        assert!(
            matches!(newer, Some(Ok(_))),
            "the newer play waited for the older resolve"
        );
        assert_eq!(playback.status().unwrap().state, PlayerState::Ended);
        assert!(
            matches!(old_play.recv_timeout(PROMPT), Ok(Ok(_))),
            "the superseded play kept waiting for its resolve"
        );
        slow.finish();
        let status = playback.status().unwrap();
        assert_eq!(status.state, PlayerState::Ended);
        assert_eq!(status.position, Duration::from_secs(120));
    }

    #[test]
    fn seek_during_a_slow_resolve_moves_the_start() {
        let playback = Arc::new(NativePlayback::with_account(None));
        let (slow, play) = SlowResolve::play(&playback, 0);
        let p = playback.clone();
        let sought = within(move || p.seek(130_000));
        assert!(
            matches!(sought, Some(Ok(()))),
            "seek waited for the resolve"
        );
        let status = playback.status().unwrap();
        assert_eq!(status.state, PlayerState::Loading);
        assert_eq!(status.position, Duration::from_secs(130));
        slow.finish();
        assert!(matches!(play.recv_timeout(PROMPT), Ok(Ok(_))));
        // The play opened at the sought position: past the end, so it finished.
        let status = playback.status().unwrap();
        assert_eq!(status.state, PlayerState::Ended);
        assert_eq!(status.position, Duration::from_secs(120));
    }

    #[test]
    fn superseded_wait_abandons_the_worker_which_drops_its_result() {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = dropped.clone();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let (saw_tx, saw) = std::sync::mpsc::channel();
        let started = Instant::now();
        // Stands in for AudioStream::open stuck in FFI or on the network.
        let out = off_thread(
            "lyra-test",
            None,
            || true,
            move |abandoned| {
                let _ = gate.recv();
                let _ = saw_tx.send(abandoned.load(Ordering::Acquire));
                Dropped(flag)
            },
        );
        assert!(out.is_none());
        assert!(started.elapsed() < PROMPT);
        assert!(!dropped.load(Ordering::Acquire));
        release.send(()).unwrap();
        assert_eq!(saw.recv_timeout(PROMPT), Ok(true));
        let deadline = Instant::now() + PROMPT;
        while !dropped.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "the late result was never dropped"
            );
            thread::sleep(Duration::from_millis(10));
        }

        let done = off_thread("lyra-test", None, || false, |_| 7);
        assert!(matches!(done, Some(Ok(7))));
    }

    /// Controls for a [`gated_resolve`].
    struct Gate {
        started: std::sync::mpsc::Receiver<()>,
        release: std::sync::mpsc::Sender<()>,
        /// Held by the lookup closure: the count drops back to 1 once it is gone.
        alive: Arc<()>,
    }

    /// A prefetch lookup that hangs until released.
    fn gated_resolve() -> (
        impl Fn(&str, PlaybackPref) -> Result<StreamTrack> + Send + 'static,
        Gate,
    ) {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let alive = Arc::new(());
        let held = alive.clone();
        let resolve = move |_: &str, _: PlaybackPref| {
            let _held = &held;
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            Ok(resolved_track())
        };
        (
            resolve,
            Gate {
                started,
                release,
                alive,
            },
        )
    }

    /// Waits until the worker closure counted by `alive` is gone.
    fn wait_finished(alive: &Arc<()>) {
        let deadline = Instant::now() + PROMPT;
        while Arc::strong_count(alive) > 1 {
            assert!(Instant::now() < deadline, "the worker never finished");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn queue(ids: &[&str]) -> Vec<Track> {
        ids.iter()
            .map(|id| Track {
                id: (*id).into(),
                ..Track::default()
            })
            .collect()
    }

    fn cached(playback: &NativePlayback) -> Vec<(String, PlaybackPref)> {
        let mut keys: Vec<_> = lock(&playback.resolved).tracks.keys().cloned().collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        keys
    }

    #[test]
    fn a_skip_can_use_the_first_track_while_the_second_is_resolving() {
        let playback = NativePlayback::with_account(None);
        let (slow, gate) = gated_resolve();
        let high = PlaybackPref::from(QualityPref::High);
        playback
            .prefetch_with(&queue(&["a", "b"]), high, move |id, pref| {
                if id == "a" {
                    Ok(resolved_track())
                } else {
                    slow(id, pref)
                }
            })
            .unwrap();
        gate.started.recv_timeout(PROMPT).unwrap();
        assert!(
            lock(&playback.resolved)
                .tracks
                .remove(&("a".into(), high))
                .is_some()
        );
        gate.release.send(()).unwrap();
        wait_finished(&gate.alive);
        assert_eq!(cached(&playback), [("b".into(), high)]);
    }

    #[test]
    fn prebuffer_waits_for_resolution_and_rearms_on_queue_change() {
        let mut cache = Prefetched {
            next: Some("a".into()),
            ..Default::default()
        };
        let high = PlaybackPref::from(QualityPref::High);
        assert!(prebuffer::next_to_buffer(&cache, high, None).is_none());
        cache.tracks.insert(("a".into(), high), resolved_track());
        let (generation, id, _) = prebuffer::next_to_buffer(&cache, high, None).unwrap();
        assert_eq!(id, "a");
        assert!(prebuffer::next_to_buffer(&cache, high, Some(generation)).is_none());
        cache.generation += 1;
        cache.next = Some("b".into());
        cache.tracks.insert(("b".into(), high), resolved_track());
        assert_eq!(
            prebuffer::next_to_buffer(&cache, high, Some(generation))
                .unwrap()
                .1,
            "b"
        );
    }

    #[test]
    fn plain_play_prebuffers_the_next_stream_without_fairplay() {
        use lyra_stream::stream::Selected;
        use std::io::Read;

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../lyra-audio/tests/fixtures/44100-16.m4a");
        let mut next = resolved_track();
        next.media.as_mut().unwrap().file_url = format!("file://{}", path.display());
        let mut upload = resolved_track();
        upload.song.id = "i.Uploaded".into();
        upload.variant = Selected::File {
            url: "https://example.com/upload.m4a".into(),
        };
        upload.media = None;
        assert_eq!(track_quality(&upload), StreamQuality::default());

        let high = PlaybackPref::from(QualityPref::High);
        let mut decoder = Decoder::open(path).unwrap();
        let resolver = NativePlayback::with_account(None).resolver();
        *lock(&resolver.resolved) = Prefetched {
            next: Some(next.song.id.clone()),
            tracks: [((next.song.id.clone(), high), next)].into(),
            ..Default::default()
        };
        let task = Prebuffer {
            resolver,
            fairplay: None,
            live: Arc::new(Mutex::new(Live {
                want: Want::Aac,
                quality: track_quality(&upload),
                renditions: Renditions::new(high, Want::Aac, upload.clone()),
                track: upload,
                download: None,
            })),
            decoded: decoder.handoff(),
            cancels: Arc::default(),
            remaining: Duration::from_millis(1),
        };
        let mut attempted = None;
        task.prepare_next(&mut attempted);
        assert!(attempted.is_none(), "the active player needs a head start");
        decoder.next_block().unwrap().unwrap();
        task.prepare_next(&mut attempted);
        let mut head = prebuffer::take_head(&task.resolver.resolved, "1", high).unwrap();
        let mut bytes = [0; 8];
        head.download.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes[4..], b"ftyp");
        task.prepare_next(&mut attempted);
        assert!(
            lock(&task.resolver.resolved).head.is_none(),
            "prepared once per queue generation"
        );
    }

    #[test]
    fn late_prefetch_claim_cannot_change_the_next_track() {
        let playback = NativePlayback::with_account(None);
        let old = playback.claim_prefetch();
        let high = PlaybackPref::from(QualityPref::High);
        playback
            .prefetch_with(&queue(&["new"]), high, |_, _| Ok(resolved_track()))
            .unwrap();
        playback
            .spawn_prefetch(old, &queue(&["old"]), high, |_, _| unreachable!())
            .unwrap();
        assert_eq!(lock(&playback.resolved).next.as_deref(), Some("new"));
    }

    #[test]
    fn prefetch_finishing_after_sign_out_leaves_the_cache_empty() {
        let playback = NativePlayback::with_account(None);
        let (resolve, gate) = gated_resolve();
        playback
            .prefetch_with(&queue(&["a"]), QualityPref::High.into(), resolve)
            .unwrap();
        gate.started.recv_timeout(PROMPT).unwrap();
        // What drm_sign_out does to the cache (without touching a real FairPlay session).
        playback.forget_resolved();
        gate.release.send(()).unwrap();
        wait_finished(&gate.alive);
        assert!(cached(&playback).is_empty(), "stale prefetch came back");
    }

    #[test]
    fn prefetch_finishing_after_new_credentials_is_dropped() {
        let playback = NativePlayback::with_account(None);
        let old = Credentials {
            developer_token: "dev".into(),
            media_user_token: "old account".into(),
            storefront: "us".into(),
        };
        playback.set_credentials(&old).unwrap();
        let (resolve, gate) = gated_resolve();
        playback
            .prefetch_with(&queue(&["a"]), QualityPref::High.into(), resolve)
            .unwrap();
        gate.started.recv_timeout(PROMPT).unwrap();
        playback
            .set_credentials(&Credentials {
                media_user_token: "new account".into(),
                ..old.clone()
            })
            .unwrap();
        gate.release.send(()).unwrap();
        wait_finished(&gate.alive);
        assert!(cached(&playback).is_empty(), "stale prefetch came back");
    }

    #[test]
    fn unchanged_credentials_keep_the_prefetched_tracks() {
        let playback = NativePlayback::with_account(None);
        let creds = Credentials {
            developer_token: "dev".into(),
            media_user_token: "mut".into(),
            storefront: "us".into(),
        };
        let high = PlaybackPref::from(QualityPref::High);
        playback.set_credentials(&creds).unwrap();
        lock(&playback.resolved)
            .tracks
            .insert(("a".into(), high), resolved_track());
        playback.set_credentials(&creds).unwrap();
        assert_eq!(cached(&playback), [("a".to_owned(), high)]);
    }

    #[test]
    fn newer_prefetch_wins_over_an_older_one() {
        let playback = NativePlayback::with_account(None);
        let (slow, gate) = gated_resolve();
        playback
            .prefetch_with(&queue(&["a"]), QualityPref::High.into(), slow)
            .unwrap();
        gate.started.recv_timeout(PROMPT).unwrap();
        // The quality changed: the newer prefetch looks up lossless and finishes first.
        let new_alive = Arc::new(());
        let held = new_alive.clone();
        let lossless = PlaybackPref::from(QualityPref::Lossless);
        playback
            .prefetch_with(&queue(&["b"]), lossless, move |_, _| {
                let _held = &held;
                Ok(resolved_track())
            })
            .unwrap();
        wait_finished(&new_alive);
        let newer = [("b".to_owned(), lossless)];
        assert_eq!(cached(&playback), newer);
        gate.release.send(()).unwrap();
        wait_finished(&gate.alive);
        assert_eq!(cached(&playback), newer);
    }

    #[test]
    fn device_check_overlaps_startup_and_falls_back_only_for_a_missing_sink() {
        assert!(DeviceCheck::start(false, || panic!("no device selected")).is_none());
        let (started, running) = mpsc::channel();
        let (release, stream_ready) = mpsc::channel();
        let check = DeviceCheck::start(true, move || {
            started.send(()).unwrap();
            stream_ready.recv_timeout(PROMPT).unwrap();
            Some(Vec::new())
        })
        .unwrap();
        // The query is already running before the caller finishes opening the stream.
        running.recv_timeout(PROMPT).unwrap();
        let mut output = Output {
            target: Some("sink.dac".into()),
            ..Output::default()
        };
        release.send(()).unwrap();
        check.wait(|| false).apply(&mut output);
        assert!(output.target.is_none());

        output.target = Some("sink.dac".into());
        DeviceCheck::spawn(|| None)
            .wait(|| false)
            .apply(&mut output);
        assert_eq!(
            output.target.as_deref(),
            Some("sink.dac"),
            "unknown is playable"
        );
    }

    #[test]
    fn a_superseded_open_abandons_a_running_device_check() {
        let (release, blocked) = mpsc::channel();
        let alive = Arc::new(());
        let held = alive.clone();
        let check = DeviceCheck::spawn(move || {
            let _held = held;
            let _ = blocked.recv();
            Some(Vec::new())
        });
        let superseded = AtomicBool::new(false);
        // First poll starts the wait. The next poll observes cancellation.
        let result = within(move || check.wait(|| superseded.swap(true, Ordering::AcqRel)));
        assert!(result.is_some(), "waited for the blocked PipeWire query");
        release.send(()).unwrap();
        wait_finished(&alive);
    }

    #[test]
    fn output_devices_list_playable_sinks() {
        let sink =
            |name: &str, description: &str, kind, available, is_default| lyra_audio::OutputDevice {
                node_name: name.into(),
                description: description.into(),
                is_default,
                kind,
                available,
                channels: 2,
                surround_rear_51: true,
            };
        let raw = vec![
            sink(
                "sink.speakers",
                "Built-in Speaker",
                lyra_audio::DeviceKind::Speaker,
                true,
                true,
            ),
            sink(
                "sink.dac",
                "USB DAC",
                lyra_audio::DeviceKind::Usb,
                true,
                false,
            ),
            sink(
                "sink.hdmi",
                "HDMI / DisplayPort 1",
                lyra_audio::DeviceKind::Display,
                false,
                false,
            ),
        ];
        let def = map_output_devices(raw.clone(), None);
        let ids: Vec<_> = def.iter().map(|d| d.id.as_str()).collect();
        // The unplugged HDMI port is left out.
        assert_eq!(ids, ["sink.speakers", "sink.dac"]);
        assert!(def[0].system_default && def[0].active);
        assert_eq!(def[0].kind, OutputKind::Speaker);
        assert!(!def[1].system_default && !def[1].active);
        assert_eq!(def[1].kind, OutputKind::Usb);

        let pinned = map_output_devices(raw.clone(), Some("sink.dac"));
        assert!(!pinned[0].active);
        assert!(pinned[1].active);

        // A chosen device that is unplugged or gone plays on, and shows, the default.
        for gone in ["sink.hdmi", "sink.gone"] {
            let fallback = map_output_devices(raw.clone(), Some(gone));
            assert_eq!(fallback.len(), 2);
            assert!(fallback[0].active && !fallback[1].active);
        }

        assert!(target_playable("sink.dac", Some(&raw)));
        assert!(!target_playable("sink.hdmi", Some(&raw)));
        assert!(!target_playable("sink.gone", Some(&raw)));
        assert!(target_playable("sink.gone", None));
    }

    #[test]
    fn checked_devices_selects_atmos_layout_and_surround_positions_for_active_sink() {
        let mk = |name: &str,
                  kind: lyra_audio::DeviceKind,
                  channels: u8,
                  surround_rear_51: bool,
                  is_default: bool| {
            lyra_audio::OutputDevice {
                node_name: name.into(),
                description: name.into(),
                is_default,
                kind,
                available: true,
                channels,
                surround_rear_51,
            }
        };
        let checked = CheckedDevices(Some(vec![
            mk(
                "sink.stereo",
                lyra_audio::DeviceKind::Speaker,
                2,
                true,
                true,
            ),
            mk(
                "sink.headphones",
                lyra_audio::DeviceKind::Headphones,
                2,
                true,
                false,
            ),
            mk(
                "sink.bluetooth",
                lyra_audio::DeviceKind::Bluetooth,
                2,
                true,
                false,
            ),
            mk("sink.usb", lyra_audio::DeviceKind::Usb, 2, true, false),
            mk(
                "sink.avr51",
                lyra_audio::DeviceKind::Display,
                6,
                false,
                false,
            ),
            mk(
                "sink.avr71",
                lyra_audio::DeviceKind::Display,
                8,
                true,
                false,
            ),
        ]));
        // Auto: binaural on headphones, Bluetooth & USB DACs, stereo on speakers, discrete on 5.1/7.1.
        assert_eq!(
            checked.atmos_layout(None, SpatialMode::Auto),
            ChannelLayout::Stereo
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.headphones"), SpatialMode::Auto),
            ChannelLayout::Binaural
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.bluetooth"), SpatialMode::Auto),
            ChannelLayout::Binaural
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.usb"), SpatialMode::Auto),
            ChannelLayout::Binaural
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.avr51"), SpatialMode::Auto),
            ChannelLayout::Surround51
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.avr71"), SpatialMode::Auto),
            ChannelLayout::Surround71
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.gone"), SpatialMode::Auto),
            ChannelLayout::Stereo
        );
        // On forces binaural on 2ch speakers, but keeps discrete surround on 5.1/7.1.
        assert_eq!(
            checked.atmos_layout(None, SpatialMode::On),
            ChannelLayout::Binaural
        );
        assert_eq!(
            checked.atmos_layout(Some("sink.avr51"), SpatialMode::On),
            ChannelLayout::Surround51
        );
        // Off uses plain stereo downmix even on headphones.
        assert_eq!(
            checked.atmos_layout(Some("sink.headphones"), SpatialMode::Off),
            ChannelLayout::Stereo
        );
        // Unknown device list honors SpatialMode::On.
        assert_eq!(
            CheckedDevices(None).atmos_layout(None, SpatialMode::On),
            ChannelLayout::Binaural
        );
        assert_eq!(
            CheckedDevices(None).atmos_layout(None, SpatialMode::Auto),
            ChannelLayout::Stereo
        );

        let mut out = Output {
            target: Some("sink.avr51".into()),
            ..Output::default()
        };
        checked.apply(&mut out);
        assert_eq!(out.target.as_deref(), Some("sink.avr51"));
        assert!(!out.surround_rear_51);

        let mut out_missing = Output {
            target: Some("sink.gone".into()),
            surround_rear_51: false,
            ..Output::default()
        };
        checked.apply(&mut out_missing);
        assert!(out_missing.target.is_none());
        assert!(out_missing.surround_rear_51);
    }
}
