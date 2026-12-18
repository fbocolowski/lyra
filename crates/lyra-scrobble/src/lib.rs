//! Optional Last.fm scrobbling for Lyra.
//!
//! Blocking [`ureq`] client for API 2.0 (no async runtime). The user supplies their own Last.fm
//! API account via [`ScrobbleConfig`]. Auth is `auth.getToken`, a browser allow step, then
//! `auth.getSession`. Plays are counted from status ticks and queued in
//! `~/.local/state/lyra/scrobble-queue.json` until [`Scrobbler::flush`] submits them.
//!
//! The session key, API secret, and request signatures are never written to logs.
//!
//! # Wiring
//!
//! Call [`Scrobbler::tick`] on every playback status poll (it does not block). Call
//! [`Scrobbler::now_playing`] when the track changes. Call [`Scrobbler::flush`] on a worker
//! thread — it performs the HTTP submission and is the retry path for the offline queue.
#![forbid(unsafe_code)]

mod client;
mod clock;
mod error;
mod play;
mod queue;
mod sign;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use lyra_core::{PlayerStatus, Track};

pub use error::ScrobbleError;

use client::{Client, NowPlaying};
use clock::{Clock, SystemClock};
use queue::QueueFile;

/// How often a repeated [`Scrobbler::now_playing`] for the same track may hit the network.
const NOW_PLAYING_RETRY_SECS: u64 = 30;

/// The caller's Last.fm API account. Create one at <https://www.last.fm/api/account/create>.
///
/// `Debug` redacts both fields. The secret is never logged.
#[derive(Clone)]
pub struct ScrobbleConfig {
    pub api_key: String,
    pub api_secret: String,
}

impl std::fmt::Debug for ScrobbleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrobbleConfig")
            .field("api_key", &redact(&self.api_key))
            .field("api_secret", &"<redacted>")
            .finish()
    }
}

/// Last.fm scrobbler. Clone is cheap (`Arc` inside); share one handle across the UI and workers.
///
/// `Debug` reports whether a session is stored and how many scrobbles are queued. It does not
/// print the session key, the API secret, or any signature.
#[derive(Clone)]
pub struct Scrobbler {
    inner: Arc<Inner>,
}

struct Inner {
    config: ScrobbleConfig,
    session: Mutex<Option<String>>,
    client: Client,
    queue_path: PathBuf,
    clock: Arc<dyn Clock>,
    runtime: Mutex<Runtime>,
    /// Serialises [`Scrobbler::flush`] so two workers cannot submit the same batch.
    flush_lock: Mutex<()>,
}

struct Runtime {
    play: lyra_core::play::PlayTracker,
    queue: QueueFile,
    /// Set on error 9. Cleared by [`Scrobbler::finish_auth`]. Not persisted: a new process
    /// (possibly with a new key) may try once.
    session_invalid: bool,
    now_playing_key: Option<String>,
    now_playing_unix: u64,
}

pub(crate) struct BuildOptions {
    pub api_base: String,
    pub queue_path: PathBuf,
    pub clock: Arc<dyn Clock>,
}

/// When the app owns a shared tracker, consume its events instead of calling
/// `tick` a second time. Standalone users can keep calling `Scrobbler::tick`.
impl lyra_core::play::PlaySink for Scrobbler {
    fn on_play_events(
        &mut self,
        track: &Track,
        _: &PlayerStatus,
        _: u64,
        events: &[lyra_core::play::PlayEvent],
    ) {
        if let Some(item) = play::from_events(track, events) {
            self.enqueue(&mut lock(&self.inner.runtime), item);
        }
    }
}

impl Scrobbler {
    /// `session_key` is the value previously returned by [`Self::finish_auth`], if the user has
    /// already authorised. An empty string is treated as signed out. Scrobbles are still queued
    /// while signed out and submitted on the next successful [`Self::flush`].
    pub fn new(cfg: ScrobbleConfig, session_key: Option<String>) -> Self {
        Self::with_options(
            cfg,
            session_key,
            BuildOptions {
                api_base: client::DEFAULT_API_BASE.to_string(),
                queue_path: default_queue_path(),
                clock: Arc::new(SystemClock),
            },
        )
    }

    pub(crate) fn with_options(
        cfg: ScrobbleConfig,
        session_key: Option<String>,
        opts: BuildOptions,
    ) -> Self {
        let session = session_key.filter(|key| !key.is_empty());
        let queue = queue::load(&opts.queue_path);
        let client = Client::new(opts.api_base, cfg.api_key.clone(), cfg.api_secret.clone());
        Self {
            inner: Arc::new(Inner {
                config: cfg,
                session: Mutex::new(session),
                client,
                queue_path: opts.queue_path,
                clock: opts.clock,
                runtime: Mutex::new(Runtime {
                    play: Default::default(),
                    queue,
                    session_invalid: false,
                    now_playing_key: None,
                    now_playing_unix: 0,
                }),
                flush_lock: Mutex::new(()),
            }),
        }
    }

    /// `auth.getToken`, then the browser URL the user must open to authorise.
    ///
    /// Returns `(url, token)`. Pass `token` to [`Self::finish_auth`] after the user allows the
    /// application. The URL is `https://www.last.fm/api/auth/?api_key=…&token=…`.
    pub fn begin_auth(&self) -> Result<(String, String), ScrobbleError> {
        let token = self.inner.client.get_token()?;
        let url = client::auth_url(&self.inner.config.api_key, &token);
        Ok((url, token))
    }

    /// `auth.getSession`. Stores the session key on this handle and returns it for the caller to
    /// persist (Lyra settings, not the scrobble queue). Clears an invalid-session hold so a
    /// following [`Self::flush`] can submit the queue.
    ///
    /// The key is never logged.
    pub fn finish_auth(&self, token: &str) -> Result<String, ScrobbleError> {
        if token.is_empty() {
            return Err(ScrobbleError::Other("missing auth token".into()));
        }
        let key = self.inner.client.get_session(token)?;
        *lock(&self.inner.session) = Some(key.clone());
        {
            let mut runtime = lock(&self.inner.runtime);
            runtime.session_invalid = false;
            let backoff_dirty = runtime.queue.attempt != 0 || runtime.queue.next_attempt_unix != 0;
            runtime.queue.attempt = 0;
            runtime.queue.next_attempt_unix = 0;
            if backoff_dirty && let Err(err) = queue::save(&self.inner.queue_path, &runtime.queue) {
                log::warn!("scrobble queue save failed: {err}");
            }
        }
        Ok(key)
    }

    /// Tell Last.fm what is playing. Fire-and-forget: the HTTP call runs on its own thread.
    ///
    /// Repeated calls for the same track are debounced (at most once per 30 s), so this is safe
    /// to call from the status poll. No-op when signed out or the title/artist is empty. A
    /// failure is logged and not retried until the next call after the debounce window — now
    /// playing is ephemeral, unlike the scrobble queue.
    pub fn now_playing(&self, track: &Track) {
        let artist = track.artist.trim();
        let title = track.title.trim();
        if artist.is_empty() || title.is_empty() {
            return;
        }
        let Some(session) = lock(&self.inner.session)
            .clone()
            .filter(|key| !key.is_empty())
        else {
            log::debug!("now playing skipped: not signed in");
            return;
        };
        let now = self.inner.clock.unix_secs();
        {
            let mut runtime = lock(&self.inner.runtime);
            if runtime.session_invalid {
                return;
            }
            let same = runtime
                .now_playing_key
                .as_deref()
                .is_some_and(|prev| play::track_matches_key(track, prev));
            if same && now.saturating_sub(runtime.now_playing_unix) < NOW_PLAYING_RETRY_SECS {
                return;
            }
            runtime.now_playing_key = Some(play::track_key(track));
            runtime.now_playing_unix = now;
        }
        let payload = NowPlaying {
            artist: artist.to_string(),
            track: title.to_string(),
            album: track.album.trim().to_string(),
            duration_secs: u32::try_from(track.duration_ms / 1_000).unwrap_or(u32::MAX),
            track_number: track.track_number,
        };
        let this = self.clone();
        if let Err(err) = thread::Builder::new()
            .name("lyra-scrobble".into())
            .spawn(move || {
                if let Err(err) = this.inner.client.update_now_playing(&session, &payload) {
                    log::warn!("now playing update failed: {err}");
                }
            })
        {
            log::warn!("now playing thread failed to start: {err}");
        }
    }

    /// Feed every playback status poll. Does not block and does not touch the network.
    ///
    /// A play is queued when the track is longer than 30 seconds and the listened time has
    /// reached half the duration or 4 minutes, whichever comes first. Listened time follows the
    /// position while `Playing`: a pause adds nothing, a forward seek does not count the skipped
    /// stretch, and seeking back over audio already heard does not count it again. Repeat-one
    /// (the position returns to the start after the track reached its end) starts a new play
    /// that can count again. The scrobble timestamp is when playback of that play started.
    pub fn tick(&self, track: Option<&Track>, status: &PlayerStatus) {
        let now = self.inner.clock.instant();
        let unix = self.inner.clock.unix_secs();
        let mut runtime = lock(&self.inner.runtime);
        let fresh = play::observe(&mut runtime.play, track, status, now, unix);
        if let Some(item) = fresh {
            self.enqueue(&mut runtime, item);
        }
    }

    fn enqueue(&self, runtime: &mut Runtime, item: queue::QueuedScrobble) {
        if queue::push(&mut runtime.queue, item) {
            log::debug!(
                "queued a scrobble ({} waiting)",
                runtime.queue.scrobbles.len()
            );
            if let Err(err) = queue::save(&self.inner.queue_path, &runtime.queue) {
                log::warn!("scrobble queue save failed: {err}");
            }
        }
    }

    /// Submit queued scrobbles, up to 50 per request, and retry failures with exponential backoff.
    ///
    /// Blocking. Call it on a worker, not the UI thread. Errors are logged (without the session
    /// key or signature) and the queue is kept. No-op when signed out, when the backoff window
    /// has not elapsed, or when the session was rejected (until [`Self::finish_auth`]).
    /// Scrobbles older than 14 days are dropped; Last.fm would ignore them.
    pub fn flush(&self) {
        let _guard = lock(&self.inner.flush_lock);
        while self.flush_batch() {}
    }

    /// Returns whether another batch may be waiting after a successful submit.
    fn flush_batch(&self) -> bool {
        let Some(session) = lock(&self.inner.session)
            .clone()
            .filter(|key| !key.is_empty())
        else {
            log::debug!("scrobble flush skipped: not signed in");
            return false;
        };
        let now = self.inner.clock.unix_secs();
        let (batch, expired) = {
            let mut runtime = lock(&self.inner.runtime);
            if runtime.session_invalid {
                return false;
            }
            let expired = queue::drop_expired(&mut runtime.queue, now);
            if runtime.queue.next_attempt_unix > now || runtime.queue.scrobbles.is_empty() {
                if expired && let Err(err) = queue::save(&self.inner.queue_path, &runtime.queue) {
                    log::warn!("scrobble queue save failed: {err}");
                }
                return false;
            }
            let batch = runtime
                .queue
                .scrobbles
                .iter()
                .take(queue::BATCH)
                .cloned()
                .collect::<Vec<_>>();
            (batch, expired)
        };
        match self.inner.client.scrobble(&session, &batch) {
            Ok(()) => self.commit_batch(&batch),
            Err(err) => {
                log::warn!("scrobble submit failed: {err}");
                self.note_failure(&err, expired);
                false
            }
        }
    }

    fn commit_batch(&self, batch: &[queue::QueuedScrobble]) -> bool {
        let mut runtime = lock(&self.inner.runtime);
        let keys: std::collections::HashSet<&str> =
            batch.iter().map(|item| item.key.as_str()).collect();
        runtime
            .queue
            .scrobbles
            .retain(|item| !keys.contains(item.key.as_str()));
        runtime.queue.attempt = 0;
        runtime.queue.next_attempt_unix = 0;
        runtime.session_invalid = false;
        let more = !runtime.queue.scrobbles.is_empty();
        if let Err(err) = queue::save(&self.inner.queue_path, &runtime.queue) {
            log::warn!("scrobble queue save failed: {err}");
        }
        more
    }

    fn note_failure(&self, err: &ScrobbleError, expired: bool) {
        let mut runtime = lock(&self.inner.runtime);
        match err {
            ScrobbleError::InvalidSession => {
                // Hold in this process until re-auth. Do not persist the hold, so a restart
                // with a replacement key can flush.
                runtime.session_invalid = true;
                if expired
                    && let Err(save_err) = queue::save(&self.inner.queue_path, &runtime.queue)
                {
                    log::warn!("scrobble queue save failed: {save_err}");
                }
            }
            other => {
                let now = self.inner.clock.unix_secs();
                let wait =
                    queue::backoff_secs(runtime.queue.attempt, error::is_rate_limited(other));
                runtime.queue.attempt = runtime.queue.attempt.saturating_add(1);
                runtime.queue.next_attempt_unix = now.saturating_add(wait);
                if let Err(save_err) = queue::save(&self.inner.queue_path, &runtime.queue) {
                    log::warn!("scrobble queue save failed: {save_err}");
                }
            }
        }
    }
}

impl std::fmt::Debug for Scrobbler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let signed_in = lock(&self.inner.session)
            .as_ref()
            .is_some_and(|key| !key.is_empty());
        let queued = lock(&self.inner.runtime).queue.scrobbles.len();
        f.debug_struct("Scrobbler")
            .field("signed_in", &signed_in)
            .field("queued", &queued)
            .finish()
    }
}

pub(crate) fn default_queue_path() -> PathBuf {
    let base = dirs::state_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    base.join("lyra").join("scrobble-queue.json")
}

fn redact(value: &str) -> &'static str {
    if value.is_empty() {
        "<empty>"
    } else {
        "<redacted>"
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
